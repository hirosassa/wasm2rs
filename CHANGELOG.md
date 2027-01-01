# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `--simd-intrinsics` also covers the float lane ops LLVM leaves scalar: `f32x4`/`f64x2` min and max (NEON and SSE2), `f64x2.sqrt` (NEON) and `ceil`/`floor`/`trunc`/`nearest` (SSE2, only in builds without SSE4.1). Results are bit-identical and the default output is unchanged (`docs/float-simd.md`).
- Element segment items may be GC constant expressions (`ref.i31`, `struct.new*`, `array.new*`, `global.get`, ...), in active and passive segments, and `array.new_elem` / `array.init_elem` work on arrays of GC references (#547).
- A global or GC-typed table initializer may use `ref.i31`, `struct.new*` and `array.new*`, and a global one also `extern.convert_any` and `any.convert_extern` (#547). Each initializer is evaluated once, so `global.get` of a reference global is the same object.
- `--func-names` / `TranspileOptions::func_names`: the defined functions are named `func{N}__{name}` after their `name` section entry (with the same `_tc` / `_part{K}` suffixes), so a sampling profiler or a backtrace shows what runs. The name is made a snake_case identifier and cut to 64 bytes; unnamed functions stay `func{N}`. It renames the `inst.func{N}` methods (`--named-exports` gives stable names). `--hot-funcs` reads the new identifiers. Off by default; the output without it is unchanged.
- A table of a GC reference type (`anyref`, `eqref`, `i31ref`, `structref`, `arrayref`, `(ref null $t)` of a struct or array) transpiles; its slots hold `GcRef`s and a host lends an imported one as `Vec<GcRef>` (#547).
- With typed traps (the default), the generated code defines `wasm2rs_catch(f) -> Result<R, Wasm2RsError>`, which returns a `Wasm2RsTrap` or an uncaught wasm exception as `Err`. Export signatures are unchanged and `--no-typed-traps` output has no helper. `Wasm2RsTrap` is now defined in every typed output, and an export named `wasm2rs_catch` is renamed `wasm2rs_catch_` (with `--no-typed-traps` too, so that names do not depend on the flag). See "Handling traps" in `docs/library-api.md`.

### Fixed
- More deeply nested (flattened) functions transpile to Rust that compiles: the result of an atomic load, `rmw` or `cmpxchg` and of a `resume` can be used past a block boundary (#694), a `resume` handler `(on $tag $label)` branches to a dispatch state instead of an undeclared label (#695), and a `loop` parameter taken from a GC reference no longer moves it (#696). They also build without warnings: with `--split-dispatch` only the parts that continue are labelled (#692), and `extern.convert_any` is not assigned a braced block.
- A deeply nested (flattened) function transpiles to Rust that compiles when it holds GC references or arguments of a `resume`, or discards the entry of a `call_indirect` that can only trap (#676): the declarations hoisted above the dispatch were bound to `0` whatever their type, and `let _` was hoisted too. With `--split-dispatch` the state struct no longer relies on `Default` for GC references and arrays longer than 32.
- The WASI preview1 path functions answer the errnos Linux does in three cases (#707): an empty path or `path_symlink` target is ENOENT (an empty path was read as the preopen, and macOS made the link to an empty target); a final `/.` in `path_unlink_file` is EISDIR and in the new name of `path_symlink` / `path_link` EEXIST, once the directory before it is there (ENOTDIR or ENOENT otherwise); and in those three places and in `path_create_directory`, `path_remove_directory` and `path_rename`, a final `/.` on a directory without search permission is EACCES.
- A final `/.` on a directory without search permission is EACCES in the WASI preview1 `path_filestat_get`, `path_filestat_set_times` (which set the times), `path_readlink` and the old path of `path_link` too (#715). `path_rename` finishes looking up the old path, including the search permission on the directory holding its name, before it looks at the new one, as Linux does: `rename("sub/.", "locked/x")` is EACCES rather than EBUSY, and an error of the old path is no longer hidden by one of the new.
- The WASI preview1 `path_open` of a final `/.` on a directory without search permission is EACCES (#717): a read-only open succeeded and a write open was EISDIR. `path_link` finds a missing or unsearchable old path (ENOENT, EACCES) before it looks at the new one (#718), where an error of the new path was reported instead.
- The start functions of a linked component run in the order it instantiates its core modules (#702). When no segment forces module-by-module instantiation, the program's start ran before the starts of modules instantiated earlier.
- A dropped `f32`/`f64` `min`, `max`, rounding or demote/promote result no longer leaves its helper function (`f32_min`, `quiet_f64`, ...) in the output (#709), where it was a `dead_code` warning that failed a build denying warnings. The same holds for the typed-traps division and remainder helpers (`i32_div_u`, ...) when a division by a constant is dropped. A function whose name only ends in a helper's (`my_f32_min`) no longer keeps that helper. Output with no such operation is unchanged.
- A SIMD operation whose result is dropped no longer leaves its helper function in the output (#706), where it was a `dead_code` warning that failed a build denying warnings. Output with no such operation is unchanged.
- The WASI preview1 `path_create_directory`, `path_remove_directory` and `path_rename` refuse a final `/.` (#704) instead of dropping it: `path_remove_directory("sub/.")` no longer removes `sub`. The directory before it must be there (else ENOENT or ENOTDIR); then `path_create_directory` answers EEXIST, `path_remove_directory` EINVAL and `path_rename` EBUSY. A bare `.` is answered the same way on every host (`path_rename(".")` was EINVAL on macOS).
- The WASI preview1 `path_unlink_file`, `path_rename`, `path_symlink`, `path_readlink` and the new path of `path_link` honour a trailing `/` (#699) instead of dropping it: `path_unlink_file("f/")` no longer deletes the file `f`. Nothing but a directory is accepted through such a name (else ENOTDIR): it is renamed, while `path_unlink_file` answers EISDIR and `path_readlink` EINVAL. Nothing is created under such a name (EEXIST if it is taken, else ENOENT).
- The WASI preview1 `path_open`, `path_filestat_get`, `path_filestat_set_times` and `path_link` answer EINVAL for an undefined `lookupflags` bit (#700), as wasmtime does, instead of ignoring it.
- The WASI preview1 `path_filestat_get` honours its `flags` (#693): without `SYMLINK_FOLLOW` a final symlink is reported itself (filetype `symbolic_link`, sized as its target path) instead of its target. In `path_filestat_get`, `path_filestat_set_times` and the old path of `path_link`, a trailing `/` follows a final symlink and refuses anything but a directory (ENOTDIR). A guest that stats a symlink with `flags` 0 now sees the link.
- The WASI preview1 `path_open` honours its `oflags` and `dirflags`: `DIRECTORY` or a trailing `/` refuses anything but a directory (ENOTDIR; with `CREAT` it is EINVAL) (#685), a final symlink is followed only with `SYMLINK_FOLLOW` or a trailing `/`, never with `CREAT|EXCL`, and is ELOOP otherwise (ENOTDIR on some hosts with `DIRECTORY`) (#686), `EXCL` without `CREAT` no longer creates the file (#687), and an undefined `oflags` bit is ENOTSUP (#688). A guest that opened a symlink with `dirflags` 0 now gets ELOOP.
- The WASI preview1 `path_open` answers ENOTSUP for an undefined `fdflags` bit (#680), as `fd_fdstat_set_flags` does, instead of ignoring it and opening the file.
- Linked core modules run each module's start function right after its own segments and before the next module's (#690), as the spec does: a trap in one module's start is reported before a later module's segments are applied, and a later data segment overwrites what an earlier start wrote. A linked component's modules go in the order it instantiates them. A linked component whose module calls into a not-yet-filled table from its start function now traps. Only a program where the difference can be seen is generated differently.
- `--link` initialises the modules' segments one module after another, as the spec does (#683): the element segments of a later module no longer run before the data segments of an earlier one, so the memory trap is reported first and a host memory holds the earlier data. Only a program where the difference can be seen is generated differently.
- The WASI preview1 `fd_fdstat_get` reports the descriptor flags of stdio (#658), e.g. `APPEND` when stdout is redirected with `>>`. The descriptor is shared with whoever started the program, so `fd_fdstat_set_flags` does not change it: it accepts the flags already set and answers ENOTSUP otherwise (including an attempt to clear one). Only on Linux (x86, Arm, RISC-V) and macOS; elsewhere no flags are reported.
- `Instance::new` applies active element segments before active data segments, as the spec does (#611): a module with both out of bounds now reports the table trap rather than the memory trap, and a host-owned table holds its elements when a data segment traps. This changes the `--no-typed-traps` output too.
- The WASI preview1 `path_open` applies the `DSYNC`, `RSYNC` and `SYNC` fdflags (#657) instead of dropping them and reporting success. `fd_fdstat_get` reports what the descriptor has (Linux's `O_RSYNC` is `O_SYNC`, so `RSYNC` reads back as `SYNC`), and macOS, which has no `O_RSYNC`, answers `RSYNC` with ENOTSUP. `fd_fdstat_set_flags` cannot change these flags: it accepts the ones the descriptor already has and answers ENOTSUP otherwise. Unix output only.
- On a 32-bit host with overflow checks on, a memory or table access near `usize::MAX` traps instead of panicking with `attempt to add with overflow` (#609): the effective address of a load or store and the operands of the bulk memory and table instructions are clamped to `isize::MAX`. The clamp compiles away on a 64-bit host. An active data segment whose constant offset range ends past 4 GiB no longer makes the generated code fail to compile there (`literal out of range for usize`); it traps at instantiation.
- `array.new_data`, `array.new_elem`, `array.init_data` and `array.init_elem` on an active or declared segment transpile (#654): such a segment is dropped at instantiation, so it reads as empty and only a non-empty range traps, as for `memory.init` and `table.init`. They were rejected with `segment N is not passive`.
- With typed traps, `emscripten_call_start` raises `Wasm2RsTrap::IndirectCallTypeMismatch` for a null or wrong-type start routine instead of a string panic (#610). A start routine that can suspend now runs, and raises `UnhandledSuspendTag` only if it does suspend; it was reported as not being a `(i32) -> i32` function (#674). `--no-typed-traps` output is unchanged.
- `cont.new` accepts a funcref that is not the `ref.func` right before it (#607): one from a local, a global, a table, a parameter, an import or the host no longer panics with `cont.new: not a continuation function`, and a body that suspends is no longer rejected for being passed around. A module that does so emits `cont_new_t{ti}` per function type instead of `cont_new`, and a body that never suspends runs as an ordinary call. Such a module is rejected if a body that suspends can also be called indirectly or is the start function, and an inner suspension that only an outer `resume` handles traps as an unhandled tag when it leaves a body that never suspends itself. Modules where every `cont.new` follows its `ref.func` keep their methods.
- A module that resumes, binds or creates from a null continuation reference but has no continuation body transpiles to Rust that compiles, with `--split-crates` too (#667): the continuation runtime was not emitted.
- The WASI preview1 `poll_oneoff` waits on an opened file's descriptor instead of reporting it ready at once (#646), so polling a non-blocking FIFO no longer spins until data arrives, and a clock subscription beside it can time out. The wait is `poll` (Linux) or `select` (macOS, whose `poll` misses a FIFO whose writer closed), and `--epoch` interrupts it. Stdio and the preopen are still reported ready at once. Unix output only.
- `--split-crates` output compiles for a wasi-threads or Emscripten-pthread module (#649): the imports that start a thread or set up the main one are reached through `Funcs`, and the `Clone + Send + 'static` host bound of a thread-spawning module is understood.
- The WASI preview1 `path_open` honours the `APPEND` fdflag (#645): writes went to the cursor, so appending to an existing file overwrote it from the start. `fd_fdstat_get` reports the flag and `fd_fdstat_set_flags` can set and clear it on an opened file. As on the host, `fd_pwrite` on such a descriptor appends on Linux and writes at the offset on macOS. Unix output only.
- `--split-crates` keeps the attributes of each function in the part crates (#633): with `--hot-funcs`, a build with `--cfg wasm2rs_cold_opt` again optimizes the unlisted functions for size.
- `ref.cast`, `ref.as_non_null`, `br_on_cast*`, `br_on_null` and `br_on_non_null` applied directly to a `global.get` or `local.get` of a GC reference, and a `return` of one out of a `try_table` body, produced Rust that did not compile (the global or local was moved: E0507, E0382).
- The WASI preview1 path functions work below a search-only (not readable) directory, including a search-only preopen (#628): the walk opens directories with `O_PATH` (Linux) or `O_SEARCH` (macOS) instead of for reading, still with `O_NOFOLLOW` on every component. Unix output only.
- `--split-crates` output compiles for a module with continuations (#631): the step functions and `cont_step` are reached through `Funcs`, the fields of the continuation structs are `pub`, and a step function is no longer cut at a loop's closing brace (its lines are now all indented).
- `--named-exports`: an export name with a `__` inside it (`a__b`, or a setter `set__x` of a global `_x`) no longer makes the generated code warn `non_snake_case`, which failed a `-D warnings` build (#627). Such a method gets `#[allow(non_snake_case)]`; the names are unchanged.
- The WASI preview1 `path_open` honours the `NONBLOCK` fdflag (#614), so a non-blocking open of a FIFO no longer blocks the host until the other end appears. `fd_fdstat_get` reports the flag, `fd_fdstat_set_flags` can set and clear it on an opened file, and a read or write that would block is `EAGAIN` instead of `EIO`. Unix output only.
- `ref.test`, `ref.cast` and `br_on_cast*` treat equivalent struct and array types (the same type under another index) as one (#629): an object of `$a` failed a cast to an identical `$b`.
- `wasm2rs-wasi`: three gaps in `set-times` / `set-times-at` on Unix (#625). `now` is the OS's `UTIME_NOW`, so a guest may set both times to it on a file it can write but does not own (except `set-times` on a descriptor on macOS, whose `futimens` refuses that). The times of a directory the host may not read are set without opening it. A symlink loop in an intermediate component is `loop` instead of `io`, in these and every other preview2 filesystem call.
- A `resume` that traps because no handler takes the suspend or switch tag frees the parked continuation's handle-table slot (#618): it was never recycled, so a host that catches the trap and reuses the instance grew the table on every one. A reference to that continuation now traps as consumed.
- A continuation reference consumed by a `resume` that suspended or switched now traps as a consumed continuation when used again (#619): the handle was reused for the new reference, so the old one kept working. Each suspend/switch mints the next handle. Limits (see `docs/library-api.md`): a continuation's own old handle is accepted again after a whole generation cycle (at least 1024 parks), never another continuation's; and suspensions now use up the handle table as completions do, so it lasts at least about 2^30 of them in total (returns alone had about 2^31).
- `cont.bind` consumes its source continuation reference (#632): the generated code returned the same handle, so the source one kept working. It now returns a new handle, and using the consumed one traps as a consumed continuation. A bind uses up the handle table and counts toward the generation cycle as a suspension does.
- A `switch` that traps before its target runs (a consumed or null target, or a `--fuel` / `--epoch` checkpoint at the target's entry) frees the parked switcher's handle-table slot (#640): it was never recycled, so a host that catches the trap and reuses the instance grew the table. A trap after the target has run still keeps the slot, as the target may have stored the reference to the switcher.
- `any.convert_extern` of a host-supplied `externref` no longer traps `invalid externref`, nor returns an unrelated object that `extern.convert_any` had boxed under the same number (#615). It gives an `anyref` of no kind but `any` (the new `GcRef::Host`), and `extern.convert_any` gives the host's handle back. The `externref` of a boxed reference is now its index tagged with `0x8000_0000`; a host handle equal to such a value in use is still taken for the boxed reference. The unreachable `Wasm2RsTrap::InvalidExternRef` variant is gone.
- The WASI preview1 `path_filestat_get` no longer fails with `EACCES` on macOS for a file or directory the host may not read (#616): it stats by name on the parent directory handle (`fstatat`) instead of opening. Linux (`O_PATH`) is unchanged.
- With typed traps (the default), an out-of-range pointer handed to a native WASI preview1 import is `Wasm2RsTrap::OutOfBoundsMemoryAccess` instead of a plain Rust panic (a slice index, or the `panic!` of `wasi_span` / `wasi_usize`). The `--no-typed-traps` output is unchanged.
- With typed traps, an active data or element segment that does not fit at instantiation (`Instance::new`) is `OutOfBoundsMemoryAccess` / `OutOfBoundsTableAccess` instead of a plain Rust panic.
- `wasm2rs-wasi`: `set-times-at` no longer opens the file on Unix (#613). It no longer blocks the host on a FIFO with no writer, and no longer fails with `access` on a file the host may not read but owns. A symlink loop in the last component is now `loop` instead of `io`.
- The WASI preview1 `path_filestat_set_times` sets the times with `utimensat` on the parent directory handle instead of opening the file (#601). It no longer blocks the host on a FIFO with no writer, and no longer fails with `EACCES` on a file the host may not read but owns. The `*_NOW` flags use `UTIME_NOW`. Unix output only.
- A trap, or an exception, leaving a resumed continuation returns its handle-table slot without `--fuel`/`--epoch` too (#604): the slot was never recycled, so a guest that catches exceptions around `resume`, or a host that catches traps and reuses the instance, grew the table on every one until `cont.new` trapped with a full table. The step is now always run under `catch_unwind`, as metered builds already did; no run-time cost was measurable.

### Changed
- On a shared memory, `rmw.add/sub/and/or/xor/xchg` (every width) use `fetch_add` / `fetch_sub` / `fetch_and` / `fetch_or` / `fetch_xor` / `swap` instead of a `compare_exchange_weak` loop (#595 measured the gap). Same results and wrap-around; `cmpxchg` and non-shared memories are unchanged, and only the runtime template differs (the generated function code is the same). On aarch64 with LSE (`ldadd`/`swp` instead of `casal` retries) a tight loop is 57% faster with one thread and 49-85% faster with 2-8 threads on one address; without LSE there is no difference. x86_64 is not measured.

## [0.8.1] - 2026-12-26

### Fixed
- The WASI preview1 shims that `wasm2rs` generates compile for Windows (`x86_64-pc-windows-msvc`) again (hirosassa/googlesql-rs#239): the generated code used `std::os::unix` and `std::os::fd`. The preopen name is read with `OsStr::as_encoded_bytes` (unchanged on Unix; WTF-8 on Windows). `fd_pread`/`fd_pwrite` have a Windows implementation (`seek_read`/`seek_write`, the descriptor's cursor put back afterwards) that is only reachable once Windows can open files; today no descriptor can be opened there. The `openat`-based path functions (`path_open`, `path_create_directory`, ...) remain Unix-only: on Windows they return `ENOTSUP`, as on any target whose open-flag values are not listed. Unix output is unchanged except for the new `cfg`-gated helpers. A new CI job cross type-checks a generated module for `x86_64-pc-windows-msvc`.
- A symlink with an absolute target below a preopen is followed again (#585): since #575 the generated preview1 path functions refused it with `ENOTCAPABLE`, so on macOS a guest could not read tzdata through a `/` preopen (`/usr/share/zoneinfo -> /var/db/timezone/...`). The target is now read against the preopen root (chroot-like): the walk restarts at the preopen handle, so `..` in it still cannot climb out, nothing outside the preopen is reachable, and the loop limit and `O_NOFOLLOW` confinement of #575 are unchanged. A target that names a host path is now looked up inside the preopen (usually `ENOENT`) instead of failing with `ENOTCAPABLE`.

### Changed
- `--split-crates=N` deals the functions out by estimated cost (longest-processing-time first) instead of `1/N` of the lines each (#582): a few huge functions made one part several times slower and bigger than the rest. On the GoogleSQL module the critical path of an `opt-level=0` build goes from 58.8 s to 49.7 s. Which part a function lives in changes; the output is still a function of the input only.
- `wasm2rs-wasi` 0.2.2: the release that carries the epoch support of #497/#509 (`WasiHostBuilder::interrupt_on_epoch`, `WasiHost::set_epoch_deadline` and `WasiTrap::EpochDeadline`, additive on a `#[non_exhaustive]` enum). `wasm2rs` and `wasm2rs-macros` 0.8.0 were released with `wasm2rs-wasi` 0.2.1, which does not have them; 0.2.2 is published separately.

## [0.8.0] - 2026-12-20

### Added
- A module may import a memory at index > 0 (multi-memory import; the last open part of #556). The host lends each non-shared imported memory `i` through `Imports::memory{i}`/`memory{i}_mut` (memory 0 keeps `memory`/`memory_mut`), and `memory.grow` is bounded by `Imports::memory{i}_max_pages` (default: the maximum this module declares). Active data segments are written into the lent buffers at instantiation, in module order. A module that was rejected with `unsupported: imported non-zero memory` now transpiles; one that imports a single memory is unchanged. An imported *shared* memory next to another memory is still rejected. `memory{N}`, `memory{N}_mut` and `memory{N}_max_pages` are now reserved import names for `named_imports`.
- The wide-arithmetic proposal: `i64.add128`, `i64.sub128`, `i64.mul_wide_s` and `i64.mul_wide_u` (#541). Each is one call of a small runtime helper (`i64_add128`, ...) that works in `u128`/`i128` (add and sub wrap modulo 2^128, the wide multiplies are exact) and returns the `(lo, hi)` pair, so the helper is emitted only for the operators a module uses and every other module's output is unchanged. `--dump` lists `wide-arithmetic` among the proposals in use. The official `wide-arithmetic.wast` is vendored and replayed (107 assertions; the harness now replays multi-value results), and `fuzz-diff` has a `wide-arithmetic` profile (300 seeds, all agree with wasmtime). A linked module (`--link`) that uses these operators is still rejected as unsupported.
- The `name` section's function names are shown in the output (#532): a named function gets a `// funcN /* $name */` line above it, and a `--profile-funcs` dump lists `N  # $name` (the `--hot-funcs` reader skips the `#` part). Control and bidirectional-control characters in a name become `?`; a malformed `name` section is ignored. The output is the same for every `--jobs`, and a module without names is unchanged.
- `--split-crates=N` / `wasm2rs::split_crates` (#512): the functions of a `--cgu` output in `N` crates (`wasm2rs_core`, `wasm2rs_part0..`, `wasm2rs_top`), so that no `rustc` process holds the front end of the whole module. Calls between crates go through a trait (`Funcs`, implemented by `Top`), so the call graph needs no order and every call stays static. JS component at `opt-level=1`: 12.0 GB -> 7.4 GB (-38%), Python 6.5 GB -> 4.3 GB, run time unchanged. Opt-in; the default output is unchanged. The CLI writes one `.rs` per crate and a `build.sh`. See `docs/rustc-memory.md`. `fuzz-diff` takes `FUZZ_SPLIT_CRATES=N`.
- `--profile-funcs` / `TranspileOptions::profile_funcs` (#500): collect the `--hot-funcs` list without a sampling profiler. Every defined function sets a flag in a module-level `static` on entry (one relaxed byte store; no measurable cost on a 433 M-call `fib`), and the generated `wasm2rs_profile_hot_funcs()` returns the functions that ran as a `--hot-funcs` file. `wasip2_run` writes it to `$WASM2RS_PROFILE_OUT` when the process ends, including `proc_exit` and a trap. Cannot be combined with `--hot-funcs`; output without it is unchanged. See `docs/hot-cold-split.md`.
- `--epoch` now interrupts blocking host calls (#497): native `poll_oneoff` sleeps and `memory.atomic.wait32/64` park in slices of at most 10 ms and trap with `EpochDeadline` once the deadline is reached (output without `--epoch` is unchanged). `wasm2rs-wasi`: `WasiHostBuilder::interrupt_on_epoch(epoch, deadline)` and `WasiHost::set_epoch_deadline` do the same for `poll`, `pollable.block` and blocking reads, raising the new `WasiTrap::EpochDeadline`. A blocked stdin `fd_read` (#506) is interrupted too (a helper thread does the read; a read the trap abandoned answers the next `fd_read`). Socket flush waits and HTTP body waits are not interrupted.
- `--outline=N` / `TranspileOptions::outline` (#499): runs of sibling statements of a function body longer than `N` lines move into immediately-called closures, so `rustc` borrow-checks several small bodies instead of one with a locals-by-blocks dataflow state. A Python component's `rustc` peak drops by 24% in analysis (8.94 -> 6.78 GB), 18% at `-C opt-level=0` and 7% at `opt-level=1`, with no measured run-time cost; the JS component does not gain. Branches and `return`s out of a closure go back through its result. Opt in (`--outline=1000` recommended); the output without it is unchanged. Where the memory is, and what is left: `docs/rustc-memory.md`.
- `--epoch` / `TranspileOptions::epoch` (#497): opt-in epoch interruption. Each loop iteration and each entry of a function with a loop or a call compares a shared `AtomicU64` with the instance deadline and traps with `Wasm2RsTrap::EpochDeadline` once `epoch >= deadline`; the host bumps it from any thread (`Instance::epoch`, `bump_epoch`, `set_epoch_deadline`). A `wasi-threads` thread shares the counter, so one bump interrupts all threads. Combinable with `--fuel`. Off by default (output unchanged); see `docs/fuel-design.md`.
- `--fuel` / `TranspileOptions::fuel` (#495): an opt-in instruction budget. Each loop iteration and each entry of a function with a loop or a call consumes one unit of a `u64` on the `Instance`; running out traps with `Wasm2RsTrap::OutOfFuel` (`all fuel consumed`). The `Instance` gains `set_fuel`, `add_fuel` and `fuel`. A wasi-threads child takes half of its parent's remaining budget. Off by default, with byte-identical output. Design and overhead in `docs/fuel-design.md`; epoch-style interruption is designed there but not implemented.
- `--hot-funcs=<file>` / `TranspileOptions::hot_funcs` (#494): functions outside the list are emitted with `#[cfg_attr(wasm2rs_cold_opt, optimize(size))]`, so a nightly build with `--cfg wasm2rs_cold_opt` spends less LLVM time on them (a Python component at `-C opt-level=1`: -42%, no run-time cost measured). Opt in; the output without it is unchanged. See `docs/hot-cold-split.md`.
- The native WASI preview1 shims now serve a memory64 module (#451). A `wasi_snapshot_preview1` import typed with `i64` for every guest address and `size_t` (the wasm64 C ABI, e.g. `fd_write (i32 i64 i64 i64)`) is generated natively instead of falling to the host trait. In such a module an `iovec` is 16 bytes (`{ buf: u64, buf_len: u64 }`), a `size_t` out-parameter (`nwritten`, `argc`, `bufused`, `nevents`, ...) is 8 bytes, `argv`/`environ` hold 8-byte pointers, and `fd_prestat_get` writes a 16-byte `prestat`; addresses are not truncated to 32 bits, so one above 4 GiB is a real address. Fixed-width values (descriptors, flags, offsets, timestamps, `dirent`, `filestat`) are unchanged. An import typed for the other width than the module's memory (`i32` pointers over a 64-bit memory, or the reverse) still goes to the host trait. A memory32 module behaves as before.
- The static linker (`--link`) shares exception tags across modules: an imported tag resolves to the providing module's merged index, and `try_table`/`throw` (exceptions) and tail calls are accepted in a linked module's body (#556, #568). `try_table.wast` now replays all 60 assertions. The error for an unlinkable operator lists every linkable proposal (#573).
- `wasip2_serve` writes the `--profile-funcs` profile to `$WASM2RS_PROFILE_OUT` on SIGINT/SIGTERM and exits `128 + signal` (Unix only; without the variable it is unchanged) (#514, #552).
- `--time` prints per-phase transpile timings to stderr (read, parse/validate, codegen with its consume split and per-function cost, finish, `split_crates`, write). Off by default at the cost of one relaxed atomic load per probe; the output is byte-identical with and without it (#525, #528, #530). See `docs/transpile-timing.md`.

### Changed
- The overlap check that decides which active data segments may skip their zero edges is `O(log n)` per segment instead of a scan of every earlier one: a module with many segments spent most of the serial codegen finish phase in it. googlesql.wasm (13.9 MB, 12 935 data segments): finish 44 ms -> 14 ms, `total` 190 ms -> 160 ms (one file) and 324 ms -> 281 ms (`--split-crates=4`), median of 11 runs; the output is byte-identical.
- The whole-module validation checks the function bodies on up to `--jobs` threads (`0` = auto, as for code generation): the module-level sections are validated first, then the bodies, which are independent, in parallel. The error is the one a serial validation reports (module-level first, then the first failing function). googlesql.wasm (13.9 MB) validate 44.5 ms -> 15 ms, `total` 260 ms -> 222 ms (one file) and 378 ms -> 336 ms (`--split-crates=8`); the output is byte-identical.
- `--split-crates` renders its crates in parallel: the line scan, the core, each part and the top crate (and its `Funcs` methods) are built on separate threads. `split_crates` on googlesql.wasm (13.9 MB, `--split-crates=8`): 269 ms -> 58 ms, on a componentize-py component 150 ms -> 29 ms; the output is byte-identical.
- `--fuel`/`--epoch`: the entry checkpoint of a function that starts with call-free `block`/`if` constructs (the LLVM form of a recursive base case, `block; br_if; return; end; ..calls..`) moves behind them, so a path leaving from inside costs nothing (#507). `fib(42)` written that way: fuel 2.18x -> 1.21x, epoch 1.31x -> 1.23x. Fewer units are consumed, never more; output without the options is byte-identical. `fuzz-diff` takes `FUZZ_FUEL=1`. See `docs/fuel-design.md`.
- `--split-crates`: each part is written as `mod cgu_j` blocks (re-exported by `pub use`) of about 25 000 lines, and `build.sh` builds the top crate with `-C codegen-units=64` (`TOP_OPT`) (#520). The top crate's units were one per part, so its peak did not move with `-C codegen-units`. JS component at `opt-level=1`: top crate 7.6 GB -> 4.2 GB, 96 s -> 30 s, run time unchanged.
- `--fuel` / `--epoch` (#507): in a function shaped `<plain code> if .. [else ..] end` where exactly one arm calls or loops, the entry checkpoint moves to the start of that arm, so the call-free arm (e.g. the base case of a recursion) is not charged. Fewer units are consumed, never more; `OutOfFuel` / `EpochDeadline` is raised at the arm instead of at the entry, and the loop and recursion bound is unchanged. `fib(40)`: fuel 2.07x -> 1.03x, epoch 1.10x -> 1.02x. Output without `--fuel`/`--epoch` is unchanged. See `docs/fuel-design.md`.
- `--fuel` / `--epoch` now accept modules with stack-switching continuations (#497) instead of refusing them. Loop headers inside step functions were already checkpoints; this adds one charge per resume step (`cont_step`) and one per trip of the `switch` trampoline, and treats a function with a `resume` as non-leaf. A continuation that traps is not resumable (as for any trap), and a resume step is charged once per drive rather than once per frame; see `docs/fuel-design.md`.
- `--fuel` / `--epoch` (#497): the entry checkpoint is skipped for a function with no `loop` and no call (`call`, `call_indirect`, `call_ref`, `return_call*`). Such a function runs a bounded number of steps and every route into it passes a charged caller, so the budget still bounds every execution; only the count changes (a small helper costs nothing instead of one unit per call). On a recursive `fib(40)` whose adds go through a leaf helper, `--fuel` falls from 3.0x to 2.0x and `--epoch` from 1.3x to 1.08x; a plain recursive `fib` is unchanged (it calls itself). See `docs/fuel-design.md`.
- `ComponentOptions::default()` and the CLI's `--component` now set `split_dispatch` to `DEFAULT_SPLIT_DISPATCH` (512): a flattened dispatch past 512 arms is emitted as sibling part functions, as `--split-dispatch=512` did. LLVM at `-C opt-level=1` did not finish the 13.9 MB jco (JavaScript) component whole (more than 80 minutes, #331); with the default it builds in 345 s (11.5 GB peak RSS) and runs. The Python component (`componentize-py`) builds in 207 s instead of 337 s. A dispatch of 512 arms or fewer is unchanged, so most components generate the same code. `--split-dispatch=0` (CLI) or `TranspileOptions::with_split_dispatch(0)` in `ComponentOptions::transpile` keeps every function whole.
- The transpiler's automatic `--jobs` cap is 12 (was 8) and the codegen window is 768 functions per job (was 256). googlesql.wasm, 16 cores, single file: `total` 222.5 ms -> 186.0 ms (-16%, median of 15) from the cap, and a further ~7% from the window; the output is byte-identical (#528, #530).

### Breaking
- `TranspileError::Unsupported` now holds an `UnsupportedInfo` (`#[non_exhaustive]`: `feature: String`, `func_idx: Option<usize>`, `offset: Option<u64>`) instead of a `String` (#531). Code that matched `Unsupported(msg)` reads `info.feature` instead; build one with `TranspileError::unsupported(feature)`. A rejection raised while lowering a function body carries the function's index (imports included) and the wasm byte offset of the operator, relative to the core module being transpiled; module-level rejections (parse, link) carry neither. `Display` keeps the `unsupported: ...` text and appends ` (function N, wasm offset 0x..)` when the location is known.

### Fixed
- The native WASI preview1 preopen check is no longer check-then-use: every path function resolves the guest path below the preopen directory handle with per-component `openat(O_NOFOLLOW)` (symlinks inside the preopen are still followed, never out of it) and acts on the final name with an `*at` call, so a sibling wasi-threads thread or a host process swapping a component for a symlink cannot escape the preopen. `fd_readdir` lists the open directory descriptor instead of re-resolving its path. 64-bit Linux (x86_64, aarch64, riscv64) and arm64 macOS; other targets return `ENOTSUP` from the path functions and `fd_readdir`. The known limitation in `docs/cli-reference.md` is removed (#225).
- A segment offset may read a defined global initialised from an imported one (`(global $g2 i32 (global.get $g0))`, then `(data (global.get $g2) ..)`); it was `Unsupported` (#556).
- `memory.grow` on a memory imported by the module is bounded by the *exporter's* maximum, as the spec says, not the one the importer declares (#556). The `Imports` trait of such a module gains `fn memory_max_pages(&self) -> Option<u64>`; its default returns the maximum this module declares, so an existing host behaves as before and one that shares a memory can return the real one. A `--import-memory` memory (the module's own) keeps its declared maximum.
- A trapping numeric op (`div`/`rem`, the non-saturating `trunc`, a `select` operand), the GC allocating ops, `br_on_null`/`br_on_non_null`/`br_on_cast*`, `v128.bitselect` and `cont.new` no longer run before an earlier deferred operand that can also trap (#540). `(i32.load OOB) (i64.div_u 1 0)` now traps with the out-of-bounds access, as wasm does, instead of the divide by zero. Only a deferred operand that can trap is bound to a temporary, so a module without such a pair is unchanged (a 128 KB wasip1 module transpiles to the same bytes).
- `call_indirect` with an out-of-range index traps as an undefined element (bounds) instead of `IndirectCallTypeMismatch` when no function has the called type and the module has no host (#561, #564).
- `return_call`, `return_call_indirect` and `return_call_ref` run earlier deferred trapping operands before their arguments, so `(i32.load OOB)` followed by a tail call whose argument traps reports the first trap, as wasm does (the #540 ordering, which the tail forms missed) (#560, #563).
- `br_on_cast` and `br_on_cast_fail` again reject a target type that is not a subtype of the input type: the module is validated without the `custom_descriptors` feature, which relaxed the rule to "same heap-type hierarchy" (#548, #553).

## [0.7.0] - 2026-11-24

`wasm2rs` and `wasm2rs-macros` 0.7.0, `wasm2rs-wasi` 0.2.1. `wasm2rs-macros` has no API or code change; its version follows `wasm2rs`. `wasm2rs` 0.7.0 makes the WIT types `WitFunc` and `WitType` `#[non_exhaustive]` (see Breaking), so the minor bump (a breaking one for a 0.x crate) is deliberate. `wasm2rs-wasi` 0.2.1 adds `Http1Client` (feature `http-client`) (a new type; no existing API changes, and `cargo-semver-checks` passes as a patch release).

### Breaking
- `WitFunc` and `WitType` are now `#[non_exhaustive]` (#445), so a field or a variant can be added without another breaking release, as for `WitExport`. Code outside the crate can no longer build a `WitFunc` with a struct literal, and must keep a `_` arm when matching on a `WitType`; read the values `wit_functions` and `wit_exports` return, and bind with `WitFunc { name, .. }`.

### Added
- `Transpiler` and `ComponentTranspiler`, builders that replace the product of `transpile*` function names: `Transpiler::new(opts).with_split(..).with_data_files(..).run(&wasm, sink)` (plus `transpile` / `transpile_pieces` for one source). The existing `transpile*` functions stay, as thin wrappers with byte-identical output. `SplitOptions` gains `Default`/`Debug`/`Clone`, `SourcePieces` `Debug`/`Clone`.
- `wasm2rs::build::run_to_out_dir` / `run_to_dir` and `run_component_to_out_dir` / `run_component_to_dir`: build-script entry points that take a `Transpiler` / `ComponentTranspiler`, so a `build.rs` can write split output and `data_{n}.bin` side files into `$OUT_DIR/{name}/` and `include!` its `lib.rs`. The existing `build` helpers are unchanged.
- `wasm2rs-wasi`: `Http1Client` (feature `http-client`), an `HttpClient` over `std::net` that sends and receives request and response trailers. Plain `http://` only (no TLS); `UreqClient` stays the client for `https` and cannot carry trailers.
- A component that defines and exports a `resource` builds and runs: the glue serves the guest's `canon resource.new`, `resource.rep` and `resource.drop` (A4). The host holds such a resource as `ResourceN(rep)`, `Exports` gains `drop_<resource>`, and `Glue` of such a component has a handle table, so it is made with `Glue::new(host)`. See `docs/component-exports-design.md`.
- `fuzz-diff`: a `threads` profile (wasm-smith atomics and shared memories) and a table-driven differential test that runs every atomic access family (loads, stores, all rmw operations, cmpxchg, wait, notify, fence) on an unshared memory, 32-bit and memory64, against wasmtime, at the harness's wild addresses and at fixed aligned, misaligned and out-of-bounds cells; a second test checks that every family returns a value and traps. The harness now reads a shared memory on both sides and enables wasmtime's shared memory. 3300 seeds of the profile agree with wasmtime.

### Changed
- `call_depth_limit` no longer counts every defined function: only the nodes a recursion must pass through carry the counter, found by a call-graph analysis (a function on a direct cycle, or the `call_ref_t{ti}` dispatch method of a function type whose indirect calls can close a cycle). Leaf and acyclic functions are unguarded, and a guarded dispatch method is a thin wrapper around the unchanged `match`, so its arms keep their tail calls. On a 2.6M-line C++ guest this takes the guard from +114% to about +6% latency on a full analysis (+47% to +2% on parsing), the release cdylib from +33% to +4% in size, and the build from 81 to 22 minutes. A trap still fires exactly when the counted depth reaches the limit, but the counted depth is now smaller than the number of frames: the native stack bound is `limit` times the longest run of uncounted frames between two counted ones, so the same `N` allows a deeper stack than before. Re-calibrate `N` for your stack size. `Some(0)` traps on the first call of a counted function only. Output is unchanged when the option is off.
- The CLI's split output (`funcs_per_file` / `max_bytes_per_file`) now writes data segments of 4 KiB or more to `data_{n}.bin` side files by default, as `--data-files` did; `lib.rs` loads them with `include_bytes!`, so copy every file in the output directory. `--no-data-files` restores the inline output, `--data-files` is still accepted, and a single-file output is unchanged. The generated code's behavior is the same, and the library's `transpile_split*` functions are unchanged.
- The `unsafe_memory` documentation and the header comment of its output now say that a `memory.copy` between two different memories stays checked; it never was unchecked.
- The widening v128 loads (`v128.load8x8_s/u`, `load16x4_s/u`, `load32x2_s/u`) check the 8-byte range once instead of once per lane (#453). An out-of-bounds load traps as before.
- The `Cargo.toml` that split output (and `cargo_manifest`) writes sets `debug = 0` in `[profile.release]` and adds `[profile.dev] debug = 0`, so a plain `cargo build` of a very large generated crate no longer makes rustc generate full debuginfo and run out of memory (#456).
- A data segment is borrowed from the input wasm instead of copied into the IR (#463). On a 64 MiB-data module the peak RSS of a split-output transpile drops from 205 MB to 138 MB (-33%), and that of a single-file output from 730 MB to 663 MB. Generated output is byte-identical.

### Fixed
- `memory.atomic.wait32` / `wait64` on a memory that is not shared now always traps, as the threads proposal requires (wasmtime does the same). It used to return 1 ("not equal") when the expected value differed from the cell, and trapped only on a match. The address is still validated first, so a misaligned or out-of-bounds wait keeps its own trap. With typed traps the new trap is the variant `Wasm2RsTrap::AtomicWaitOnUnsharedMemory` (message `atomic wait on non-shared memory`); the code after such a wait is dead. A wait on a shared memory is unchanged. A module that relied on the old return value of 1 on an unshared memory now traps.
- The native WASI preview1 functions of the generated code map an I/O error to the WASI errno through one helper that prefers the OS errno (`raw_os_error`, on Unix) over the `ErrorKind`, so the cases the kind could not tell apart get their own errno (#452). `fd_read` / `fd_write` / `fd_pread` / `fd_pwrite` share transfer loops: reading a directory gives `EISDIR` (writing one stays `EBADF`), a failure stores 0 as the count, a failure after a partial transfer reports the short count, an `iovs_len` above 2^20 gives `EFAULT`, and every iovec is validated before any I/O starts, so a bad one no longer follows a partial transfer.
- An export named like an emscripten import bridge method (`emscripten_get_now`, `emscripten_noop0` to `2`, `emscripten_resize_heap`, `emscripten_init_main_thread_js`, `emscripten_pthread_create_js`) now gets a suffix, as an export named like a WASI method does. It used to redefine the `Instance` method and fail to compile (E0592) (#476).
- An active element segment written to a host-owned table (an imported table) is now range-checked as a whole before any slot is written, as the spec requires (#478). A segment that runs past the end of the table used to write the slots before the end and then trap, leaving them in the host's table. It now panics (the slice range check; not a typed trap) with the table untouched. A defined table is unchanged: it is a local that the trap discards.

## [0.6.0] - 2026-11-15

`wasm2rs` and `wasm2rs-macros` 0.6.0, `wasm2rs-wasi` 0.2.0. `wasm2rs-macros` has no API or code change; its version follows `wasm2rs`, and the code its macro expands to changes with `wasm2rs` (typed traps are now the default). `wasm2rs-wasi` 0.2.0 adds the typed `WasiTrap`, `WasiHostBuilder::typed_traps` (off by default) and `HttpClientErrorKind`; `cargo-semver-checks` finds no incompatible change against 0.1.1, so the minor bump (a breaking one for a 0.x crate) is a deliberate choice: the output of `wasm2rs` 0.6.0 downcasts `wasm2rs_wasi::WasiTrap` by default, so it needs this version or later.

### Breaking
- Typed traps are now the default (#391, final stage). `TranspileOptions::default().typed_traps` and `WitOptions::default().typed_traps` are `true`, and the CLI types the traps unless given `--no-typed-traps`. A host that caught a trap with `catch_unwind` and downcast the payload to `&str` / `String` now gets a `Box<Wasm2RsTrap>` (the glue's canonical-ABI traps: `Wasm2RsGlueTrap`): downcast that instead (`payload.downcast::<Wasm2RsTrap>()`; its `Display` is the old message, so `to_string()` keeps a log line working). Typed traps use `resume_unwind`, so **the panic hook no longer prints them to stderr**: report them from the payload. To keep the previous behaviour, pass `--no-typed-traps` or `TranspileOptions::with_typed_traps(false)` (and `WitOptions { typed_traps: false, .. }`); that output is byte-identical to what the default produced before. `--wit-host --glue` now accepts `--typed-traps` / `--no-typed-traps`. Cost, measured on googlesql (13.9 MB): transpile time unchanged (0.24 s vs 0.25 s), generated source +0.41%, rustc build at `-O0` 99 s vs 102 s; small modules gain ~1 KB of source for the trap type; execution speed within noise (`docs/bounds-check-bench.md`). `WasiHostBuilder::typed_traps` stays off by default.
- `WitExport::utf8: bool` is replaced by `WitExport::encoding: WitStringEncoding` (`Utf8` or `Utf16`).
- WASI 0.3 async groundwork widened the public WIT types: `WitFunc` has a new public field `is_async: bool`, `WitType` has new variants `Future(Option<Arc<WitType>>)` and `Stream(Option<Arc<WitType>>)`, and `WitExport` has a new field `async_abi: Option<WitAsyncAbi>` (`WitAsyncAbi`, `Callback { callback }` or `Stackful`, is new and re-exported at the crate root). A struct literal of `WitFunc` or an exhaustive `match` on `WitType` outside the crate no longer compiles.
- `WitExport` is now `#[non_exhaustive]` (#374), so a field can be added without another breaking release. Code outside the crate can no longer build one with a struct literal or match it without `..`; read the values `wit_exports` and `transpile_component` return, and bind with `WitExport { func, .. }`.

### Added
- `--component` / `transpile_component`: the generated wasi-threads / emscripten spawn wrappers also print a `wasm2rs_wasi::WasiTrap` (raised by a host built with `WasiHostBuilder::typed_traps`) that unwinds out of a spawned thread, as they do a `Wasm2RsTrap` and a `Wasm2RsGlueTrap` (Fixes #433, part of #391). The downcast is added only when the output's external types library is `wasm2rs_wasi` (the default); with `--external-types=<other path>` (not known to declare `WasiTrap`) or without external types the output is byte-identical.
- `--no-typed-traps` (#391): the CLI opt-out of `--typed-traps`, so a script keeps string-panic traps now that typed traps are the default (see Breaking); giving it together with `--typed-traps` is an error. The library already has `TranspileOptions::with_typed_traps(false)`.
- Typed guest traps, stage 4b-1 (#391): with `WitOptions::typed_traps` (set from `TranspileOptions::typed_traps` / `--typed-traps` by `transpile_component`), the canonical-ABI traps of the component glue unwind with a typed `Wasm2RsGlueTrap` payload (`resume_unwind`, so the panic hook prints nothing) instead of a string panic. The glue defines the enum (a `Send + 'static` type with `Display`, the message the string panic carried, and `std::error::Error`; only the variants it raises): `ComponentPointerOutOfBounds` (a guest pointer, return pointer or `cabi_realloc` result outside memory), `ComponentUnalignedPointer`, `InvalidUtf8`, `InvalidUtf16`, `InvalidChar`, `InvalidDiscriminant`, `LiftedDataTooLarge` (a call lifting more than the memory could hold), `LoweredDataTooLarge` (a host `list` result beyond 4 GiB) and `InvalidCallbackCode` (an unknown async callback code). It is a separate type from `Wasm2RsTrap` because the glue is text appended to a core module that may define that enum with other variants or not at all. Internal invariants, the async scaffolding (`async runtime not implemented`) and a default `Host` method stay panics. The glue with the option off is byte-identical.
- `wasm2rs-wasi`: typed host traps, stage 4b-2 (#391). `WasiHostBuilder::typed_traps(true)` (or `WasiHost::with_typed_traps`) makes the traps the host raises unwind with a public `#[non_exhaustive]` `WasiTrap` payload (`resume_unwind`, so the panic hook stays quiet) instead of a message string; `WasiTrap` is `Display` (the text the panic had) and `std::error::Error`. Variants: `InvalidResourceHandle { resource }` (a handle the guest never got or already dropped; about 20 call sites over streams, sockets, `wasi:http` resources and the resolve stream), `HandleTableExhausted`, `RandomSourceMissing` and `RandomSourceFailed { message }`. Off by default: behavior, panic messages and hook output are unchanged. A broken internal invariant, a poisoned lock, a preopen error, a system clock before the epoch and a guest contract violation (a length over a limit, an empty poll list) stay string panics. `examples/wasip2_run` reports a `WasiTrap` as well as a `Wasm2RsTrap`. The generated code is unchanged.
- Typed guest traps, stage 4a (#391): with `typed_traps` / `--typed-traps`, the continuation (stack switching) traps unwind with a `Wasm2RsTrap` payload too. Three new variants: `ConsumedContinuation` (a `resume`, `resume_throw` or `cont.bind` of a handle whose continuation already returned or was resumed away, or whose slot was recycled; one variant since the host reacts the same way), `UnhandledSuspendTag` (a `suspend` or `switch` whose tag no enclosing `resume` handles) and `ContinuationTableExhausted` (`cont.new` once the handle table is full). A null `cont.new` funcref or null continuation handle is `NullReference`, like `call_ref` on null. Internal invariants of the continuation backend stay panics. The output with the option off is byte-identical. Component glue and `wasm2rs-wasi` keep their string panics.
- Typed guest traps, stage 3b (#391): with `typed_traps` / `--typed-traps`, the GC and `exnref` traps unwind with a `Wasm2RsTrap` payload too. Three new variants: `NullReference` (a null `struct.get/set`, `array.get/set/len/fill/copy/init_*`, `ref.as_non_null`, `i31.get_*` and `throw_ref` of a null `exnref` — the same meaning, so one variant), `CastFailure` (`ref.cast`) and `OutOfBoundsArrayAccess` (an array index or range outside the array). An `array.new_data`/`init_data` overrun of the data segment is the existing `OutOfBoundsMemoryAccess`, and an `array.new_elem`/`init_elem` overrun of the element segment the existing `OutOfBoundsTableAccess`, since they report the same failure as `memory.init`/`table.init`. A trap in a wasi-threads child is printed by the spawn wrapper. Continuations and component glue keep their string panics. The output with the option off is byte-identical.
- `wasm2rs-wasi`: `HttpClientError` has a `#[non_exhaustive]` `HttpClientErrorKind` (`with_kind`, `kind()`); the host reports it to the guest as the matching `wasi:http` `error-code` instead of `internal-error` (`new` stays `Other`), and `UreqClient` classifies `ureq`'s errors. Generated output is unchanged.
- Typed guest traps, stage 3a (#391): with `typed_traps` / `--typed-traps`, a shared memory's traps now unwind with a `Wasm2RsTrap` payload too. A misaligned atomic access (`i32.atomic.load`, `store`, `rmw`, `cmpxchg`, `memory.atomic.wait*`) is the new variant `UnalignedAtomicAccess`; an out-of-bounds atomic access and an out-of-bounds plain load/store/`memory.fill/copy/init` (destination and segment) on a shared memory are `OutOfBoundsMemoryAccess`, the same trap as on an unshared memory (so the message of a typed atomic out-of-bounds trap is `out of bounds memory access`, not `out of bounds atomic access`). A trap in a wasi-threads child is printed by the spawn wrapper. The output with the option off is byte-identical.
- Typed guest traps, stage 2 (#391): with `typed_traps` / `--typed-traps`, integer division and remainder (`IntegerDivideByZero`; `MIN / -1` is `IntegerOverflow`), linear-memory out-of-bounds (`OutOfBoundsMemoryAccess`: loads, stores, `memory.fill/copy/init`) and table out-of-bounds (`OutOfBoundsTableAccess`: `table.get/set/copy/fill/init`, `call_indirect` index) now unwind with a `Wasm2RsTrap` payload too. They are explicit checks in place of Rust's `/` and slice indexing; the output with the option off is byte-identical. `unsafe_memory` keeps the memory accesses unchecked (division and tables stay typed); a shared memory's accesses are not typed yet. `examples/bench_memory` now also times a typed build and a division workload; results in `docs/bounds-check-bench.md`.
- Opt-in typed guest traps (M6 stage 1): `TranspileOptions::typed_traps` / `--typed-traps` raises `unreachable`, an indirect-call type mismatch, `call stack exhausted` and the two float-to-integer conversion traps as a `Wasm2RsTrap` payload (`resume_unwind`, like a thrown exception) instead of a message string, so a host can classify a trap by type. `resume_unwind` skips the panic hook, so these traps no longer print to stderr. Off by default (generated code unchanged); other traps stay string panics.
- Split output can keep large data segments in side files (R1(c)): `--data-files` writes each data segment of 4 KiB or more to `data_{n}.bin` next to `lib.rs`, which includes it with `include_bytes!`. Library: `transpile_split_files`, `transpile_split_files_with_options` and `transpile_component_split_files` hand `OutputFile { name, content: FileContent }` values (text or bytes) to the sink; the existing `transpile_split*` keep the inline output.
- `--component` supports the `utf16` canonical string encoding for lifted exports (MoonBit components with string exports, #344): the glue transcodes between a Rust `String` and UTF-16 guest memory at the boundary. An unpaired surrogate or an unaligned pointer traps (a panic) instead of being replaced.
- Typed traps are reported where they were silent (#391). `examples/wasip2_run` and `examples/wasip2_serve` print the cause of every typed payload (`Wasm2RsTrap`, `Wasm2RsGlueTrap`, `WasiTrap`; only the types the program defines are named): a canonical-ABI trap of the glue used to end `wasip2_run` with exit 134 and no cause, and `wasip2_serve` answered 500 without a word. `wasip2_serve` is now transpiled with `typed_traps` for it. The generated wasi-threads / emscripten spawn wrappers print a `Wasm2RsGlueTrap` as they do a `Wasm2RsTrap` when the appended glue defines the type (output without the type is byte-identical).
- `--component` supports the `utf16` canonical string encoding for lowered imports too (#351): the strings a guest passes to a host import are read as UTF-16, and the strings the host returns are written as UTF-16 code units. An unpaired surrogate or an unaligned pointer traps instead of being replaced.

### Changed
- A memory with a custom page size (`(memory 1 (pagesize 1))`, defined or imported, any of memory64/shared) is now rejected as `Unsupported` ("custom page sizes") instead of being silently treated as 64KiB pages (#369). Supporting custom page sizes is not implemented; the explicit default `(pagesize 65536)` is still accepted.
- The test suite builds faster: the `wasip2_run`/`wasip2_serve` example tests share one `wasm2rs-wasi` build and cache the programs they build under `$TMPDIR/wasm2rs-testcache` (the examples take `WASM2RS_EXAMPLE_WASI_TARGET` and `WASM2RS_EXAMPLE_CACHE_DIR`, both opt-in; unset, they build as before), and that cache is pruned at the start of a test run (entries unused for 14 days or beyond 10 GiB, leftover `work-*` directories; `WASM2RS_TESTCACHE_MAX_AGE_DAYS` / `WASM2RS_TESTCACHE_MAX_GIB`). `examples/wasip2_run` passes argv[0] to the program at run time instead of embedding it in the source.
- Test cache (#386, #364): worktrees keep sharing the content-addressed entries under `$TMPDIR/wasm2rs-testcache` (so they reuse each other's compiles), but what a checkout writes in place now lives in its own `checkout-<id>/` directory there (the `wasm2rs-wasi` build, the example build and its lock); `compile_run_split` now builds in a unique `work-*` directory instead of a fixed `$TMPDIR/wasm2rs_<name>` that concurrent runs overwrote. The pruning at the start of a test run removes a `checkout-*` directory (and the `wasi-target-*` / `example-wasi-target-*` directories and `.lock` files of the earlier layout) once none of its files was touched for 14 days.
- `--component`: a core module importing a WASI 0.3 canonical built-in (`task.return`, `context.*`, `waitable-set.*`, `subtask.*`, `stream.*`, `future.*`, `error-context.*`, `thread.*`) is now an `Unsupported` error naming the feature (it needs the M2 runtime), instead of becoming a flat `Imports` method that nothing implements (#358).
- An import lowered with `compact-utf16`, or with both `utf8` and `utf16`, whose signature holds a string is now an `Unsupported` error naming it; its strings used to be read as UTF-8 without any error. `compact-utf16` lifts stay unsupported, with a message naming the encoding.

### Fixed
- An emscripten pthread (`env.__pthread_create_js`) now gets its own stack before its start-up code runs (#430). The child instance used to keep the module's initial `__stack_pointer`, the parent's live stack, so the child's calls could overwrite the parent's frames; an `-sSTANDALONE_WASM` four-thread counter failed about 1 run in 1000 under load, when `pthread_join` saw a clobbered `pthread_t`. The child now does what a Worker's `establishStackSpace` does (stack top and size from the pthread struct, `emscripten_stack_set_limits`, `_emscripten_stack_restore`) when the module exports both stack functions, as emscripten's always do. Output for other modules is unchanged.
- `table.fill` and `table.copy` on a `table64`, a cross-table copy (including a 32-bit/64-bit mix) and a same-table `copy_within` no longer overflow `d + n` for an `i64` operand: a negative or huge operand is clamped to `isize::MAX`, so it reaches the bounds check — an `OutOfBoundsTableAccess` trap under `typed_traps`, a range-out-of-bounds panic otherwise — instead of an untyped `attempt to add with overflow` panic (or a silent wrap into range in a release build) (#425). This includes a 64-bit `exnref` table; a 32-bit `exnref` table cannot overflow and is unchanged. Only the output of these instructions on a 64-bit table changes.
- `memory.init` and `table.init` (including the GC `exnref` table) read their `i32` operands (`d`, `s`, `n`) as unsigned: a negative operand is a huge offset and now reaches the bounds check, an `OutOfBoundsMemoryAccess` / `OutOfBoundsTableAccess` trap under `typed_traps`, instead of sign-extending and overflowing `d + n` into an untyped panic (#418). A 64-bit destination (`memory64` / `table64`) is clamped to `isize::MAX`. The same fix applies to the `i32` operands of a cross-memory `memory.copy` (multi-memory), which had the same sign extension. Only the output of these instructions changes.
- GC `array.get`, `array.set`, `array.fill`, `array.init_data`, `array.init_elem` and `struct.set` now evaluate every operand before null-checking the ref, as wasm does, so an inline operand that traps on its own (an out-of-bounds `i32.load`, a null `i31.get`, ...) is reported instead of the null-reference trap (#420, typed and untyped). `array.copy` already did this (#415). Only the output for these six instructions changes.
- GC `array.new` and `array.fill` now evaluate `init` / `value` before `size`, as wasm does, so when both are inline trapping values the first one's trap is reported (#419, typed and untyped). Only the output for these two instructions changes.
- GC `array.set`, `array.fill`, `array.copy`, `array.init_data` and `array.init_elem` no longer panic with `RefCell already mutably borrowed` when an operand (index, size, value, offset) reads the same array, e.g. `array.len` of it (#412, typed and untyped): the operands are now bound before the array is borrowed, as `array.get` does. Only the output for these five instructions changes.
- `array.copy` now null-checks both the source and the destination before any range check, so a null destination with an out-of-range source is a null-reference trap (`NullReference` under `typed_traps`) instead of an out-of-bounds one (#415).
- `i31.get_s` / `i31.get_u` of a null reference now traps even when the result is discarded (`(drop (i31.get_u ..))`), and the trap is no longer reordered past a later side effect (#413). Output changes only where the read result is unused or deferred.
- `array.new` / `array.new_default` widen the size operand as an unsigned i32 (`as u32 as usize`) like every other GC length, instead of sign-extending it (#414). A size of `-1` no longer reaches `Vec` as `usize::MAX` (std "capacity overflow" panic). An allocation that is too large still aborts in the allocator; a dedicated trap for it is not part of this change.
- `call_ref` / `return_call_ref` on a null funcref now trap as a null reference, as the GC proposal requires, instead of an indirect call type mismatch (#416). Under `typed_traps` it is the existing `NullReference` variant (same meaning as the other null dereferences); untyped it is a `null function reference` panic. `call_indirect` keeps its type-mismatch trap. The only output change is one added null check before each `call_ref`.
- `any.convert_extern` of an externref that `extern.convert_any` did not produce (a host-supplied one) is now an explicit trap instead of an implicit index panic (#416). Under `typed_traps` it is the new variant `InvalidExternRef` (`invalid externref`); untyped it is an `invalid externref` panic.
- Atomic accesses (`i32/i64.atomic.load/store/rmw/cmpxchg`, every width) on an unshared memory (32- or 64-bit addressing) now trap when misaligned, as the threads proposal requires, instead of behaving like a plain access (#408). Under `typed_traps` the trap is `UnalignedAtomicAccess`. Byte-wide accesses cannot be misaligned and the output for them is unchanged; the other output changes only around the wider atomics of an unshared memory (one added alignment check).
- A shared memory's atomic address (`atomic.*`, `wait`, `notify`) is now carried as a `u64` effective address instead of `usize::try_from(..).unwrap_or(usize::MAX)`, so on a 32-bit host a sum past `u32::MAX` is reported as out of bounds rather than misreported as an unaligned access (#408).
- `memory.atomic.notify` now traps on a misaligned or out-of-bounds address (#406), as the threads proposal requires: on a shared memory (`SharedMemory::notify`) and on an unshared one (where it still returns 0 otherwise). On an unshared memory `memory.atomic.wait*` also checks alignment now. The `addr + offset` of `wait`/`notify` is summed in `u64` like the other atomics, so a sum past `u32` traps instead of panicking on overflow in debug and wrapping in release. Under `typed_traps` the alignment trap is `UnalignedAtomicAccess`. Output changes only around these instructions.

## [0.5.0] - 2026-11-14

`wasm2rs` and `wasm2rs-macros` 0.5.0, `wasm2rs-wasi` 0.1.1 (a `Host` method with a default implementation was added; compatible with 0.1.0). `wasm2rs-macros` has no code change; its version follows `wasm2rs`.

### Highlights
- Component support now covers real toolchain output: components made with a preview1 adapter (Rust, wasi-sdk C/C++; Go transpiles but runs only with an empty environment) and dynamically linked ones (`componentize-py`, CPython as 14 linked core modules) are transpiled by linking their core modules into one `Instance`.
- Type-checking (`rustc` metadata) of large components is about 5 to 10 times faster: dropping redundant parentheses from generated code removes `rustc`'s quadratic `unused_parens` pass (124 MB JS component: about 587 s to about 55 s; Go component: 66 s to 12 s).
- Verified end to end with real toolchains: Rust, Python (`componentize-py`), JavaScript, TinyGo, wasi-sdk C and C++, and `cargo-component`; real `wasi:http` handlers (Rust, JS, Python) are served.
- `wasm2rs-wasi` gains `wasi:cli/exit`'s `exit-with-code` through a WIT overlay on 0.2.0.

### Changed
- The generated source no longer wraps call/method arguments, assigned values and block tails in redundant parentheses (`self.w32((a + b), v)` is now `self.w32(a + b, v)`). `rustc`'s `unused_parens` early lint copies the rest of the file for every such site, which is quadratic on very large modules: the 124 MB JS component core goes from about 587 s to about 55 s (metadata) and the Go component from 66 s to 12 s. Behaviour and machine code are unchanged (F4-1, #316).

### Added
- Real-toolchain components are pinned by ignored end-to-end tests: JavaScript (`js-hello`, #330), `wasi:http` handlers from Rust, JS and Python served through `wasip2_serve` (#332), TinyGo, wasi-sdk C and `cargo-component` (#340), plus a test pinning the linker's refusals of unfoldable library shapes (#338). The `wasm2rs-wasi` sockets test no longer flakes on Windows from loopback port reuse (#337). Codecov reports per-crate coverage targets (#319).
- wasi-sdk C++ components (`clang++ --target=wasm32-wasip2`, `std::cout`) build and run. They import `wasi:cli/exit@0.2.12`'s `exit-with-code`, which the 0.2.0 WIT `wasm2rs-wasi`'s `Host` trait is generated from lacks (`rustc` failed with E0599). `tests/wasi_p2_wit/overlay/` now holds the additions to the 0.2.0 WIT that toolchains import (only `exit-with-code`; the other 0.2.1 to 0.2.12 differences are listed in `docs/wasi-post-0.2.0-additions.md`), `Host` gains `wasi_cli_exit_exit_with_code` and `WasiHost` exits with `status-code`. Output for components that do not import it is unchanged. Pinned by the ignored test `a_real_wasi_sdk_cpp_component_prints_hello` (`WASM2RS_WASISDK_CPP_HELLO_COMPONENT`) (#339).
- `WASM2RS_EXAMPLE_OPT_LEVEL` selects the `rustc -C opt-level` of `examples/wasip2_run` and `wasip2_serve` (default 1): the 125 MB JS component builds at 0 in about 90 s but LLVM did not finish at 1 in 80 minutes (#331).
- `componentize-py` components (CPython as dynamically linked libraries, 14 core modules) transpile, build and run: `py-hello.wasm` prints `hello from python` (122 MB source, about 5.5 minutes and 7.5 GB for `rustc -C opt-level=1`). Pinned by the ignored test `a_real_componentize_py_component_prints_hello` (`WASM2RS_PY_HELLO_COMPONENT`) (F2-5).
- Linked core modules (dylink-style components): an appended module may use the saturating float-to-int operators (`i32.trunc_sat_f64_s`, ...), and an element or data segment whose offset reads an imported global (`__table_base`, `__memory_base`) is placed at the constant the providing module defines (an immutable integer global with a constant initializer; any other provider is refused with an error naming the offset). Single-module output is unchanged (F2-3, #318).
- A linked component whose lowered imports allocate through different `realloc` functions (an adapter's, `libc`'s and a binding library's, as in a dylink component) is no longer refused: each lowered import allocates its string and list results through its own `realloc`, exported from the unit as `cabi_import_realloc`, `cabi_import_realloc_1`, ... A component with one import `realloc` generates the same code as before (F2-2, #318).
- A lift's `memory` option may name the memory a linked library imports from the program (a dylink-style component: `main` defines and exports the memory, the lifted module imports `env.memory`). It was refused as "not an export of the same core instance". A memory the lifted module does not use is still refused. Single-module components are unchanged (F2-1, #318).
- `transpile_component` / `--component` now transpile components made with a preview1 adapter (`wasm-tools component new --adapt`, wasi-sdk, Go): the program, the adapter and `wit-component`'s shim and fixup modules are linked into one `Instance`, the adapter's `wasi_snapshot_preview1` functions become internal calls, and the host sees only the WIT functions the adapter calls (`wasi:cli/*`, `wasi:io/*`, ...). Exports lifted from several core modules are linked the same way instead of being refused. Every component that transpiled before takes the unchanged single-module path, so its output is byte-identical.

### Fixed
- `transpile_component`: a component whose exports are all lifted from one core module no longer drops the other instantiated modules' initialization. An instantiated sibling with a start function, or with an active data or element segment in a memory or table it shares with the lifted module (a dylink library filling the table `main` calls through), now takes the linked path; before, its segments and start function were silently ignored. Components without such a sibling, including `wit-component`'s shim/fixup (whose table is its own), keep the unchanged single-module path (#325).
- `transpile_component` with the default options (`external_types = wasm2rs_wasi`): a record, variant, enum, flags or resource that no WASI interface defines (a component's own export types) that only the component's exports use (so the library cannot have declared it) is now declared in the glue instead of being named as `wasm2rs_wasi::component::RecordN`, which does not exist (`E0433`). The types the imports use are still taken from the library (a WASI type that only an export uses is therefore a separate, local type). Output for components whose exports use only the imports' types is unchanged (F2-4, #317).
- `transpile_component`: a component whose program has no host import at all (so `Instance` takes no host and there is no `Imports` trait) now gets glue over plain `Instance` (`Exports` for `Instance`, no `Glue`), instead of an `impl Imports` for a trait that does not exist (#323).
- Exports lifted from several core modules no longer fail when the modules use the same core export name (`run`, `cabi_realloc`, `post-return`, ...) (#185, #186). A linked unit exports only what the component lifts plus the `realloc` and `post-return` they name, under names taken from the lifts' WIT names (`interface#name`, `cabi_post_...`), so the `Exports` method names do not depend on the core modules' own names (a linked component's method is named after the lift, e.g. `ea` for `(export "ea" ...)`, not the core export, which was never released); the modules' other (internal wiring) exports are dropped. Limit: lifts that allocate through *different* `realloc` functions of several modules are refused with an error naming the lift and module (#314). Single-module output is unchanged.
- Linked modules that declare the same function signature now share one canonical type, so a `call_indirect` through a table filled by another appended module (the shim/fixup trampolines) reaches its target instead of trapping with `indirect call type mismatch`.
- A string or list that a lowered import returns is allocated through the `realloc` the component names for that lowering (an adapter's `cabi_import_realloc`) instead of the lifts' `cabi_realloc` (#184).
- `transpile_component`: the generated `Glue` now implements exactly the `Imports` methods of the program module, one per core import in import order, delegating to the `Host` method of the WIT function it lowers. A module that names an interface by another compatible version than the component's own import (`@0.2.0` vs `@0.2.12`), or imports one function under several versions, no longer fails to build for the missing `Imports` methods. `wit_host_glue` (no module at hand) is unchanged.
- `examples/wasip2_run` accepts `wasi:cli/run` exported at a newer patch version than `0.2.0`: a component made with the preview1 adapter exports `wasi:cli/run@0.2.3`, which was reported as "does not export `wasi:cli/run@0.2.0#run`". A real Rust `wasm32-wasip1` + adapter component now runs.
- `examples/wasip2_serve` serves a `wasi:http/incoming-handler` exported at any `0.2.x` patch version (the `wasi` 0.14 crate exports `@0.2.12`): the generated `Exports` method name follows the exported version instead of being fixed to `@0.2.0`. Real Rust, `jco` (JS) and `componentize-py` handlers now answer over HTTP (#332).

## [0.4.0] - 2026-11-12

`wasm2rs`, `wasm2rs-macros` and (first publication) `wasm2rs-wasi` 0.1.0.

### Added
- Opt-in `TranspileOptions::simd_intrinsics` (CLI `--simd-intrinsics`, `include_wasm!` option `simd_intrinsics`) — improvement item A10: the integer SIMD lane helpers (add/sub/mul/neg/abs, saturating add/sub, `avgr_u`, integer compares) emit `core::arch` NEON (aarch64) / SSE2 (x86_64) bodies with the scalar loop kept as the `cfg` fallback. About 1.6x on a mixed integer-lane kernel at `-O3` (up to ~9x on `u8` saturating add in a microbenchmark). Bit-identical to the scalar loop (differential test `tests/it/simd_intrinsics.rs`); adds `unsafe` to the generated code, so it is off by default and default output is byte-identical.
- Opt-in call-depth limit (`TranspileOptions::call_depth_limit`, CLI `--call-depth-limit=N`): unbounded guest recursion traps with `panic!("call stack exhausted")` instead of exhausting the native stack and aborting the host. A per-thread RAII counter; `return_call*` chains stay at one activation. Off by default, so existing output is byte-identical. The spec harness now replays `assert_exhaustion` as a trap.

### Changed
- Generated continuation code no longer threads the unused continuation type argument: `cont_new`/`cont_alloc`/`cont_handle`/`cont_bind` lose their `__ty` parameter and `StepResult::Switch` its `ty` field (#284). Only continuation modules' output changes, and only by this removal.

### Fixed
- The `Cargo.toml` emitted with split output (`cargo_manifest`) no longer sets `panic = "abort"`, which made every Wasm exception and host-caught trap abort the process in release builds.

### Changed
- **Breaking:** `TranspileOptions` is now `#[non_exhaustive]`, so adding an option no longer breaks callers (same release as the `TranspileError` change below). A struct literal (even with `..Default::default()`) no longer compiles outside the crate: start from `TranspileOptions::default()` and assign fields or chain the new `with_*` methods (`TranspileOptions::default().with_named_exports(true)`). Generated code is byte-identical. Internally, the `reentrant_imports` contradiction checks run right after parsing, before any function body is generated (a module that is wrong both that way and in `entry_exports` now reports the `reentrant_imports` error first), and codegen reads the options directly instead of a hand-copied subset. The `transpile*`/`*_with_options` entry points are kept as they are; folding them together is left for a later breaking release.
- **Breaking:** `TranspileError` is now `#[non_exhaustive]` and gained `InvalidOptions` (contradictory
  options, e.g. `reentrant_imports` with an imported memory, or an unknown `entry_exports` name),
  `InvalidInput` (a component given to `transpile`, or a component with no usable core module) and
  `Internal` (transpiler invariants, formerly `Unsupported`), plus `InFunction { index, source }`,
  which wraps any error raised while generating a function body. Matching `Unsupported` directly no
  longer sees those cases: add a wildcard arm and use the new `TranspileError::root()` to look
  through `InFunction`. `Unsupported` messages are unchanged and generated code is byte-identical.
- `transpile` validates the input wasm first (`wasmparser::Validator::validate_all`, all features) and rejects an invalid module with `TranspileError::Parse` instead of generating wrong Rust for it. The spec harness now replays `assert_invalid` and binary `assert_malformed` as "must be rejected".

### Added
- `transpile_component_with_exports`: `transpile_component` that also returns the lifted `Vec<WitExport>`, so a caller checking the exports no longer runs a second `wit_exports` pass (`transpile_component` is now a wrapper). `examples/common::transpile_exporting` uses it.
- `transpile_component` and `ComponentOptions` (#198): a component in, one Rust source out (the program core module picked by the exports' `canon lift`, then the `Glue` for `wasm2rs-wasi` and the typed `Exports`); `named_imports`, `named_exports` and `reentrant_imports` are forced on. The CLI gets `--component` (#200), `wasm2rs::build::transpile_component_to_out_dir` / `transpile_component_to_dir` write `$OUT_DIR/{stem}.rs` for a build script (#201), and `wasm2rs_macros::include_component!("stem")` includes it (a name ending in `.wasm` is a compile error, #203).
- `wit_exports` and `WitExport` decode the `canon lift` side of a component (#182), and `WitOptions::exports` generates a typed `Exports` trait with one method per exported WIT function, implemented for `Instance<Glue<H>>` (#183). `examples/wasip2_run.rs` calls the typed `wasi:cli/run` through it (#187).
- `WitNaming::Qualified` (types in one module per defining interface), `WitOptions::external_types` and the CLI flag `--wit-host --glue --external-types=<path>`: the glue refers to a library's `Host` and types instead of declaring them (#175).
- `wasm2rs-wasi`: `WasiHost::builder()` (`WasiHostBuilder`) with several preopens (`Access`), a `NetworkPolicy`, injectable `Clock` and `RandomSource` (the OS CSPRNG by default, feature `os-random`) and injectable stdin, stdout and stderr (#178 to #180).
- `wasm2rs-wasi`: the six `wasi:filesystem/types` items that were missing (`get-type`, `read`, `write`, `advise`, `is-same-object`, `filesystem-error-code`, #170) and small gaps in io/poll, clocks, cli/environment and TCP (`address-family`) (#172); `tests/it/wasip2_wit_regression.rs` checks the host against the official 0.2.0 WIT (#171).
- `wasm2rs-wasi`: `wasi:http` client side: `outgoing-handler.handle`, request and response bodies, `future-trailers`, and the `HttpClient` trait with `UreqClient` behind the feature `http-client` (#190 to #193).
- `examples/wasip2_serve.rs`: serves a component exporting `wasi:http/incoming-handler` over TCP (#196).
- `wasm2rs-wasi`: response streaming and incoming-side trailers. **Breaking:** `ServedResponse::body` is a `ServedBody` (`io::Read`, follows the guest's `outgoing-body`; an open body no longer fails `take_response`) and `IncomingRequestParts` has a `trailers` field (delivered by `future-trailers.get`); a response body may finish with trailers (`ServedBody::trailers`). `examples/wasip2_serve` sends such bodies chunked (`--body-timeout`).
- `wasm2rs-wasi`: client-side trailers (#211). **Breaking:** `HttpRequest` has a `trailers` field (what `outgoing-body.finish` was given, checked like headers) and `HttpResponse` has a `trailers: Option<ResponseTrailers>` reader called after the body, delivered by `future-trailers.get`. `UreqClient` refuses a request with trailers (explicit `HttpClientError`) and never receives any.
- `wasm2rs-wasi`: `response-outparam` handles are never reused, so a stale one can no longer write into another call's answer; pollables (`Wait::Tcp*`/`Http*`/`Udp*`) carry the slot's epoch and no longer follow a resource that took the slot of a dropped one; `outgoing-response.set-status-code` accepts `100..=999` (wasmtime's range).
- `wasm2rs-wasi` (new crate, version 0.1.0): the typed WASI 0.2.0 host as a library. `Host`
  declares all 199 methods of the official 0.2.0 WIT, each defaulting to a trap, with the types in
  one module per interface; `WasiHost` is the former `examples/wasip2_host/typed.rs` (`TypedHost`),
  behaviour unchanged. A component's glue is generated with `--wit-host --glue
  --external-types=wasm2rs_wasi` and linked against the library; no host source is spliced and
  compiled per program any more.
- `WitOptions::default_trap`: every method of the generated `Host` trait gets a default body that
  panics naming the method.

- `wasm2rs-wasi`: `wasi:http/types` `fields`, `request-options` and the parts of `outgoing-request`
  (method, path-with-query, scheme, authority, headers), and the `HttpClient` trait with
  `WasiHostBuilder::http_client` (the first step; `outgoing-handler.handle` and bodies followed, see above).
- `wasm2rs-wasi`: the incoming side of `wasi:http` (a guest exporting `incoming-handler#handle`):
  `incoming-request`, `outgoing-response` and `response-outparam`, with `WasiHost::new_incoming_request`,
  `new_response_outparam` and `take_response` (the answer as `ServedResponse`, read once `handle`
  returns; streaming and trailers followed, see above). `WasiHost` now overrides every method of the WASI 0.2.0 surface.

### Changed
- `examples/wasip2_run.rs` links the `wasm2rs-wasi` rlib instead of embedding the host source; a
  component importing a function the host lacks (`wasi:http`) now builds and traps at the call
  instead of failing with E0046.
- The generated doc comments of the `Host` trait escape `[` and `]` (no rustdoc link warnings).

### Fixed
- `wasm2rs-wasi`: a preopen can no longer be escaped by swapping a path component for a symlink
  after a check: paths are resolved below directory handles (`cap-std`, `openat` with `O_NOFOLLOW`
  per component) in one step (#204).
- `wit_exports`: an imported core module takes a slot in the module index space (as in
  `transpile_component`), so the modules after it are no longer off by one.
- `wasm2rs-wasi`: `pollable.drop` frees the pollable's slot for reuse (a subscribe/drop loop no
  longer grows the table), and the stdin thread ends after the host is dropped (once its pending
  read returns).

### Removed
- `examples/wasip2_host/typed.rs` and `filter.rs` (`keep_declared_methods`, `type_aliases`, the
  `// optional:` markers) and the allowlist of `tests/it/wasip2_wit_regression.rs`.

## [0.3.1] - 2026-11-08

Only `wasm2rs-macros` is released as 0.3.1; `wasm2rs` stays at 0.3.0.

### Added

- `wasip2_serve` writes the `--profile-funcs` profile (#514): with `WASM2RS_PROFILE_OUT=<file>` the served program is built with the flag and, on SIGINT or SIGTERM (a server ends on a signal, so `atexit` never runs), writes the functions that ran as a `--hot-funcs` list and exits 128 + the signal. The profile accumulates over every request served; no new dependency. See `docs/hot-cold-split.md`.
- `wasm2rs-macros` has a README, so its crates.io page is no longer empty.

## [0.3.0] - 2026-11-08

### Migrating from 0.2.0

- `TranspileOptions` gained the public fields `named_exports`, `named_imports`, `import_memory` and
  `reentrant_imports` (all `false` by default, so the default output is unchanged). A struct literal
  that lists every field no longer compiles: add `..Default::default()`.
- A Component Model binary is rejected with `TranspileError::InvalidInput` (`Unsupported` before the error classification) instead of generating
  its inner modules. Use `--extract-core` / `extract_core_modules` first.
- `memory.grow` now fails (returns -1) past the declared maximum of a memory.
- `--dump` rejects code-generation flags and extra arguments instead of ignoring them; `--glue` is
  only valid with `--wit-host`.
- `examples/wasip2_run.rs` takes a `wasm32-wasip2` component (see Changed); the hand-written
  `P2Host` is removed (see Removed).
- Several code-generation semantics were corrected towards the specification (segment init/drop,
  negative `i64` offsets, data/element application order, imported and shared memory/table
  combinations); see Fixed.
- No public API was removed. The new `wasm2rs-macros` crate provides `include_wasm!`.

### Added

- `CONTRIBUTING.md` (build, test and release procedure, changelog rule).
- `fuzz-diff/`, a differential fuzzer that compares generated code with wasmtime, with feature
  profiles (simd, tail-call, extended-const, exceptions); see `docs/differential-fuzzing.md`.
- `examples/wasip2_host/typed.rs`: a TCP output stream has a host-side send queue (64 KiB). `write`
  appends to it and moves what the non-blocking socket takes, never waiting; `check-write` drains
  the queue first and returns `min(4096, room)` (0 when full), and a `write` or `write-zeroes` over
  that traps; the output-stream `subscribe` is ready while the queue has room (or the connection
  failed). `blocking-write-and-flush`, `blocking-write-zeroes-and-flush`, and `blocking-flush` empty
  the queue first (waiting for the peer, so the bytes stay in order); `splice` and `blocking-splice`
  stay within the permit (see Fixed); `flush` only drains as far as the socket takes. Dropping the
  output stream or `shutdown` of the send side flushes the queue first (waiting for a peer that is
  alive but not reading; a dead peer discards it); `exit` and dropping the host (`wasip2_run` does
  so before it exits) do the same for every connection, waiting up to 5 seconds in all. After a
  `flush` that left bytes queued, `check-write` is 0 and the pollable not ready until they are sent.
  stdout, stderr and files still permit 4096. Tests in `tests/it/wasip2_typed_send_queue.rs`.
- `examples/wasip2_host/typed.rs`: `output-stream.splice` and `blocking-splice`, the last
  `wasi:io/streams` methods: they move at most `min(len, 4096)` bytes from an input stream
  (a file, a connection or stdin) to the output stream and return the count. `splice` does not
  wait for the source (`ok(0)` while an open source has nothing yet, `closed` at its end; a
  zero `len` is ok while both streams are open); `blocking-splice` waits for at least one
  byte. A dropped output is `closed` before anything is read. Known limitation:
  the bytes already read from the source are lost if the write then fails. Tests in
  `tests/it/wasip2_typed_splice.rs`.
- `examples/wasip2_host/typed.rs`: the TCP socket options (`is-listening`, `set-listen-backlog-size`,
  keep-alive enabled/idle-time/interval/count, `hop-limit`, `receive-buffer-size`,
  `send-buffer-size`) are recorded per socket with default values, validated (zero is
  `invalid-argument`), read back and inherited by accepted sockets, but not applied to the OS
  socket. The backlog size is not recorded: it is only validated (`invalid-argument` for zero,
  `invalid-state` once a connection is started or made) and ignored. A real `std::net` TCP program now builds.

- `examples/wasip2_host/typed.rs`: a WASI preview2 host written against the generated typed `Host`
  trait (no canonical-ABI code): stdout/stderr, the environment, exit, output streams,
  pollables, `poll`, and the terminal queries, enough for a real
  `wasm32-wasip2` `println!` program (checked by hand with one, and by tests that declare the
  imports in a component). It also serves the arguments (`TypedHost::with_arguments`), the
  clocks (monotonic `now`, `subscribe-duration` and `subscribe-instant`, wall-clock `now`) and the
  real process stdin (a reader thread fills a buffer, `read` never blocks and ends with `closed`,
  the stdin pollable wakes on data and at the end of the input; tests in
  `tests/it/wasip2_typed_cli.rs`, `tests/it/wasip2_typed_clocks.rs` and
  `tests/it/wasip2_typed_stdin.rs`). It also serves `wasi:random` and `wasi:filesystem`
  (`TypedHost::with_preopen`, read-only: `get-directories`, `open-at`, `read-via-stream`, `stat`,
  `stat-at`, `get-flags`, `read-directory`, `readlink-at`, `metadata-hash`, file
  `input-stream.read`; `TypedHost::with_writable_preopen` adds `open-at` with create/exclusive/
  truncate/write, `write-via-stream`, `append-via-stream`, file `output-stream` writes,
  `create-directory-at`, `remove-directory-at`, `unlink-file-at`, `rename-at`, `symlink-at`,
  `link-at`, `set-size`, `sync`, `sync-data`, `set-times` and `set-times-at`; tests in `tests/it/wasip2_typed_fs.rs` and
  `tests/it/wasip2_typed_fs_write.rs`). TCP over loopback too (`create-tcp-socket`, bind, listen, connect, accept, addresses,
  `subscribe`, `shutdown` and the connection streams; `TypedHost::with_external_network` lifts the
  loopback limit; tests in `tests/it/wasip2_typed_sockets.rs`). A component may import both
  filesystem and socket interfaces: the second of their two `error-code` enums gets a numeric suffix
  (`ErrorCode2`) in the generated trait, depending on import order, so the host names them through `FsErrorCode` / `NetErrorCode` aliases that
  `type_aliases` (`filter.rs`) emits (test in `tests/it/wasip2_typed_both.rs`).
- `examples/wasip2_host/typed.rs`: UDP over loopback (`udp-create-socket`, `udp-socket`
  bind, `stream`, addresses, `subscribe`; `incoming-datagram-stream.receive` and
  `outgoing-datagram-stream.check-send`/`send`, which never block; a stream made with a remote
  address drops other senders' datagrams) and `ip-name-lookup` (`localhost` and numeric
  addresses resolve locally; other names only with `with_external_network`, else
  `permanent-resolver-failure`). The UDP socket options answer `not-supported`. `type_aliases`
  (`filter.rs`) now finds `NetErrorCode` from udp or ip-name-lookup too. Tests in
  `tests/it/wasip2_typed_udp.rs` and `tests/it/wasip2_typed_name_lookup.rs`.
- `examples/wasip2_host/typed.rs`: the remaining `wasi:io/streams` methods except `splice` and
  `blocking-splice`: `input-stream.blocking-read`, `skip` and `blocking-skip` (the blocking ones
  wait on stdin or a connection like the stream's `subscribe` pollable; a file never waits; at
  most 4096 bytes per call), and `output-stream.flush`, `blocking-write-and-flush`,
  `write-zeroes` and `blocking-write-zeroes-and-flush` (more than 4096 bytes, what `check-write`
  returns, traps). (At this point a write to a connection waited for room in the socket's send
  buffer; the send queue entry above replaced that: `write` never waits; the blocking
  writes and flushes, dropping the output stream, `shutdown` of the send side and
  `blocking-splice` to a connection still wait for the peer to read.) Tests in `tests/it/wasip2_typed_stdin.rs`,
  `tests/it/wasip2_typed_sockets.rs`, `tests/it/wasip2_typed_fs_write.rs` and
  `tests/it/wasip2_typed_streams.rs`.
- The `// optional: a | b` marker of the host sources (`filter.rs`) keeps a block if the generated
  trait declares any of the listed methods.
- `wit_host_glue` and `--wit-host --glue`: the glue from the typed `Host` trait to the flat
  reentrant `Imports` trait of the core module (`pub struct Glue<H: Host>(pub H)` with
  `impl<H: Host> Imports for Glue<H>`; each method has the name of the `Host` method it
  forwards to, lifts the core parameters, calls the host and lowers the result). New
  canonical ABI model (size, alignment, flattened types with `join`, `MAX_FLAT_PARAMS` 16 /
  `MAX_FLAT_RESULTS` 1). Covers every type of the typed `Host` trait: integers, floats,
  `bool`, `char`, `string` (UTF-8), `list`, `option`, `result`, `tuple`, `record`, `variant`,
  `enum`, `flags` and resource handles (with `[resource-drop]`), nested to any depth, lifted
  from the flat parameters or from guest memory and lowered to the flat result or to memory.
  Parameters of more than 16 flat values arrive as one pointer to a record, a result of more
  than one flat value is written through a trailing return pointer, and a `string`/`list`
  result is allocated with the guest's `cabi_realloc(0, 0, align, size)` (transpile with
  `named_exports`). Lifting is lenient like the canonical ABI (non-zero `bool` is true, narrow
  integers keep their low bits, undeclared flag bits are ignored); an invalid `char`,
  discriminant or UTF-8 string, an out-of-range pointer or a misaligned pointer panics (a
  trap), and so does a call that lifts more data (string/list bytes plus element counts) than
  the guest's memory length (`lifted data too large`), which stops aliased descriptors from
  amplifying host allocation. A real `wasm32-wasip2` hello world gets its glue and runs (`hello` prints).
- `wit_host_trait` and `--wit-host <component.wasm> [output]`: read the types of a WebAssembly
  component's imports (type section, instance types, aliases, imports; `wasmparser` only) and
  generate a typed `pub trait Host` with one method per function of every imported interface,
  named like the `named_imports` method of the core import that lowers it. Integers, floats,
  `bool`, `char`, `string`, `list`, `option`, `result`, `tuple` and `record` map to std types
  (a record is one struct, emitted once); resources become one `Copy` newtype each
  (`pub struct Pollable(pub u32);`, shared across interfaces; `own` and `borrow` are both the
  handle) with `[method]`/`[static]`/`[constructor]` functions as methods and a
  `<module>_resource_drop_<r>` method for the core import `[resource-drop]<r>`; a `variant` is a
  Rust `enum` with payload cases (`Case(T)`), an `enum` a fieldless `Copy` enum, and `flags` a
  `pub struct F(pub u8|u16|u32)` (the canonical ABI width; flag `i` is bit `i`) with one associated
  constant per flag plus `contains`/`union` (all emitted once, in the namespace shared with records
  and resources; `WitType::Variant`/`Enum`/`Flags`). `future`, `stream` and `error-context`
  are an `Unsupported` error naming the type. `wit_functions` returns the decoded `WitFunc`/`WitType` list. (The glue came with `wit_host_glue`, above.)
- `ref.test`, `ref.cast` and `br_on_cast` against a concrete function type: a non-null funcref
  matches when its function's declared type is the target or a declared subtype of it
  (`sub` chains, final vs. open types and equivalent types across rec groups included; the
  relation comes from validating the type section). Null follows the target's nullability.
  A module with a host is rejected (an external funcref carries no declared type).
  `call_indirect`/`call_ref` dispatch follows the same
  relation, so a function of a declared subtype is callable through its supertype.
- `ref.test`, `ref.cast` and `br_on_cast` against a concrete continuation type: the instance
  records each continuation's declared type (`cont.new`, `cont.bind`, and the type a `resume`
  handler block gives a suspended continuation, and the self-reference type a `switch` gives
  the parked switcher) and a test matches the target or a declared subtype of it. In such a
  module `cont.bind`, a `resume` handler and `switch` move the continuation to a new handle, so
  a reference kept from before keeps its own type.
- The abstract `contref` type and `ref.null cont`: a `u32` handle like a concrete continuation
  reference.
- `ref.null nocont` / `nullcontref`: the bottom of the continuation hierarchy lowers to the same
  `u32` handle as a concrete continuation reference.
- `ref.test`, `ref.cast` and `br_on_cast` accept the func/extern/exn hierarchies (and their bottom
  types) as targets: a top type matches every non-null value, a bottom type only null. A test
  against a concrete function type is covered separately below.
- A module may import several tables: each is host-owned and lent through its own accessor pair
  (`table`/`table_mut` for table 0, `table1`/`table1_mut`, ... for the others). Active element
  segments are copied in module order after construction. An imported `table i64` is supported.
  Only an imported *shared* table remains unsupported.
- The bottom reference types `nullfuncref`, `nullexternref` and `nullexnref` (and `ref.null nofunc`/`noextern`/`noexn`)
  are supported as value, global and table-element types; they lower like their top types.
- A module may define tables next to an imported table: the imported table 0 stays host-owned
  (`Imports::table`/`table_mut`), the defined ones are `table1`, `table2`, ... fields of the
  instance.
- `named_exports` / `--named-exports` also emits a getter `pub fn <name>(&self) -> T` for each
  exported numeric (`i32`/`i64`/`f32`/`f64`) global, e.g. `inst.stack_pointer()`, returning its
  current value (an imported global is read through the host). Reference-typed and `v128`
  globals get none. A mutable one also gets a setter `pub fn set_<name>(&mut self, v: T)`, e.g.
  `inst.set_stack_pointer(1024)` (an imported global is written through the host's `set_global{k}`).
  Names share one namespace with the function wrappers; a setter yields to an existing name.
- The WASI preview2 host example can let a program write files (first through `P2Host::with_writable_preopen`, since removed; the typed host provides the same):
  (`$WASIP2_PREOPEN_WRITABLE=1` in `wasip2_run`) supports `open-at` with `create`,
  `exclusive` and `truncate`, `write-via-stream` and `append-via-stream`; the preopen is
  read-only by default. It also supports `create-directory-at`, `unlink-file-at`,
  `remove-directory-at` and `rename-at` (a symlink is removed or moved itself, never
  followed). `set-size`, `sync`, `sync-data` and `set-times` work too (`std::fs`'s
  `set_len`, `sync_all`, `sync_data` and `set_times`). `set-times-at` follows a symlink only
  with `symlink-follow` (`unsupported` for a symlink itself, which `std` cannot set), and
  `readlink-at` returns the target of a symlink unless it is absolute or has a `..`
  (`not-permitted`, so no host path leaks). `symlink-at` makes only such links, and `link-at`
  makes hard links (a symlink is followed with `symlink-follow`, else `unsupported`; a
  directory is `not-permitted`).
  A file descriptor now holds the open file, so it stays on the file it opened when
  the path is unlinked, renamed over or reused; a directory descriptor's path is checked
  again on every use.
- The WASI preview2 host example supports TCP sockets over loopback: `create-tcp-socket`,
  `start-bind`/`finish-bind`, `start-listen`/`finish-listen`, `start-connect`/`finish-connect`,
  `accept`, `local-address`, `remote-address`, `subscribe` and `shutdown`, with the connection's
  streams and pollables working like the others. An address outside 127.0.0.0/8 and `::1` is
  `access-denied` unless the host calls `P2Host::with_external_network`. UDP, `ip-name-lookup`
  and the socket options (keep-alive, buffer sizes, hop limit, backlog) were not implemented then (they are recorded or validated now, see above).
- `wasm2rs_macros::include_wasm!` accepts `named_imports`, `import_memory` and
  `reentrant_imports` (the `TranspileOptions` of the same name), so a host such as the
  WASI preview2 example can embed a module without a build script.
- `TranspileOptions::reentrant_imports` / `--reentrant-imports`: every `Imports` method also
  receives the `Instance`, so a host can call guest functions and read or write guest
  memory while an import runs (needed for `cabi_realloc` in a WASI preview2 host). The host
  is lent out for the call; a nested import call traps. Off by default.
- `TranspileOptions::import_memory` / `--import-memory`: treat the module's own memory 0 as
  host-owned, like an imported memory, so the host's `Imports` methods can read and
  write guest memory (needed for the lowered imports of a WASI preview2 component).
  Off by default.
- Support for `try_table` with `catch $tag $label` and `catch_all $label` clauses
  (the exception-handling proposal's structured form), lowered through the legacy
  `try`/`catch` machinery. The spec harness replays `assert_exception`, and
  `throw.wast` and `try_table.wast` are vendored.
- Support for `exnref`: the `catch_ref` / `catch_all_ref` clauses of `try_table`,
  `throw_ref`, `ref.null exn`, and `exnref` locals, parameters, results, globals and
  tables. An `exnref` is a `u32` handle into a per-thread store of captured
  exceptions (entries are never freed, and a handle is only valid on the thread
  that captured it); `throw_ref` of a null reference traps. `throw_ref.wast` is
  vendored.
- Exception payloads may hold a `funcref`, `externref`, `exnref` or typed function
  reference. A GC-reference or `v128` payload is still rejected.
- A `br_table` inside a legacy `try` body may have arms that leave the body (it was
  rejected with "br_table out of a try region"). Such a table is lowered to a chain of
  conditional branches; tables that stay inside the body are unchanged.
- Support for `ref.null` items in element segments (funcref and externref) and for a
  table initializer expression (`(table 2 funcref (ref.func $f))` fills the initial
  entries with `$f`; `(ref.null func)` is the null default).
- `global.get` of an earlier immutable *defined* global in a constant expression: a
  global initializer, a table initializer or an element segment item (for a
  reference global). A *global* initializer may also read an immutable *imported*
  global: the value is the host's (`get_global{k}`), read when the instance is
  built. A table initializer (`(table 2 funcref (global.get $imported))`) and an
  item of an *active* element segment may read an immutable imported reference
  global the same way. An item of a passive segment (its items live in a static)
  is still rejected.
- A data or element segment offset may `global.get` an earlier immutable defined
  integer global (also inside extended-const arithmetic, and `i64` for memory64 and
  table64). An *immutable imported* global may be read too: the offset is then
  evaluated from the host when the instance is built, and a segment that does not
  fit traps there, as with a constant offset.
- Support for 64-bit tables (`table i64`): indices, sizes and lengths are `i64` in
  `call_indirect` and the `table.*` instructions, and an element segment offset may
  be an `i64`. An index above `u32::MAX` traps. An imported or shared table64 is
  still rejected.
- Support for a `v128.const` global initializer. Previously, transpiling a module
  that declared a `v128` global failed with an `Unsupported` error.
- `extract_core_modules` and `--extract-core`: pull the core modules out of a
  WebAssembly component as plain module binaries (nested components included), so
  `wasm-tools component unbundle` is no longer needed for that step.
- `named_imports` option (`--named-imports`): the `Imports` trait methods are named
  after the import (`env_log`) instead of its index (`import0`). Off by default.
- `examples/bench_memory.rs` and `benches/memory/*.wat`: a benchmark of the cost of
  bounds checks (default vs `unsafe_memory`) on memory-heavy workloads; results in
  `docs/bounds-check-bench.md`. The harness keeps the memory length opaque to the
  optimizer; otherwise LLVM removes every check and the comparison is vacuous. The doc also records a survey of how much static check removal could reach on real modules (and the decision not to pursue it for now).
- New workspace member `wasm2rs-macros` with the `include_wasm!` proc macro, which
  transpiles a `.wasm` file at compile time and expands to the generated Rust
  (options `named_exports` and `unsafe_memory`).
- `wasm2rs::build`: `transpile_to_out_dir` (and `_with_options`, `transpile_to_dir`)
  transpile a `.wasm` file into `OUT_DIR` from a `build.rs`, to be pulled in with
  `include!`. It emits `cargo:rerun-if-changed` for the input.
- Extended constant expressions: `i32`/`i64` `add`, `sub` and `mul` (wrapping, like the
  runtime operators) are now accepted in global initializers and in active data and
  element segment offsets.

- `TranspileOptions::named_exports` / `--named-exports`: emit a method or free function
  named after each exported function, forwarding to `func{N}`, so callers no longer
  need to know function indices. Off by default; output is unchanged unless set.
- Modules may define several tables. Table 0 keeps the `table` field and accessors
  (single-table output is unchanged); table `i > 0` gets `table{i}`. `table.get/set/
  size/grow/fill/copy/init`, `call_indirect` and active element segments address the
  named table. An imported table combined with other tables is still unsupported.
- Tests: a harness that replays vendored WebAssembly spec testsuite `.wast` files
  (`tests/spec/`, `tests/it/spec_wast.rs`). Modules whose only imports are
  `spectest.print*` run against a no-op host; `return_call` and `return_call_indirect`
  are replayed too.
- Tables of a typed function reference (`(table 3 (ref null $ft))`) are supported;
  they are stored like a `funcref` table. Element segments may use `ref.func`
  expression items.

### Changed

- `examples/wasip2_host/typed.rs`: a failed stream operation is `stream-error::last-operation-failed`
  with a live `wasi:io/error` resource, as the spec says, instead of `closed` (guest-visible
  change). It is reported once, by the first operation that finds the failure; after that the
  stream is `closed` for every operation (a zero-length read and `subscribe` readiness included:
  a failed stream stays ready). A connection whose socket failed (a reset, or a send queue that
  could not be flushed), a read error on a connection or a file, and a failed write to stdout,
  stderr or a file are `last-operation-failed`; the end of a stream and a dropped one stay
  `closed`. Every such answer carries a fresh `error` handle that the guest drops
  (`resource-drop`), which frees the host's slot; `[method]error.to-debug-string` (when the world
  imports it) returns the OS message. A failed peer in the send-queue test now answers
  `last-operation-failed` once, then `closed`. A stdin read error is reported once (after the bytes
  read before it) as `last-operation-failed` instead of a plain `closed`; the input is `closed`
  after that.
  Tests in `tests/it/wasip2_typed_io_error.rs`, `wasip2_typed_send_queue.rs`,
  `wasip2_typed_fs_edges.rs` and `wasip2_typed_stdin.rs`.

- **Breaking (example):** `examples/wasip2_run.rs` now takes a `wasm32-wasip2` component
  (`cargo run --release --example wasip2_run -- <component.wasm> [args...]`), not an
  extracted core module. It runs the component's largest core module through the typed host
  `examples/wasip2_host/typed.rs` and the generated glue (`wit_host_glue`) instead of
  the hand-written `examples/wasip2_host/host.rs` (since removed). A component importing
  something `typed.rs` does not implement fails to build with rustc's E0046 errors and a hint
  (exit code 2). Tested end to end in `tests/it/wasip2_run_example.rs`.

- `wasm2rs --dump` and `--extract-core` refuse the flags that only change the generated code
  (`--unsafe-memory`, `--named-exports`, `--named-imports`, `--import-memory`,
  `--reentrant-imports`, `--split-dispatch`, `--jobs`, `--entry-exports`) instead of
  silently ignoring them; `--extract-core` also refuses `--dump`.
- `docs/component-model-poc.md`: what a wasip2 component contains, that its core module
  already transpiles, and how far its preview2 imports are from the preview1 support.

### Removed

- The hand-written WASI preview2 host `examples/wasip2_host/host.rs` (`P2Host`, written against
  the flat `Imports`) and its tests `tests/it/wasip2_host.rs` are removed in favor of the typed
  host `examples/wasip2_host/typed.rs`, generated from WIT. Both hosts map `wasi:cli/exit` to
  the exit codes 0 and 1 (`exit` takes only ok/err).

### Fixed

- `memory.grow` now enforces the memory's declared maximum, not only the wasm32 limit of 65536
  pages: `(memory 1 2)` could grow to three pages; the grow now returns -1 and leaves the size
  unchanged. Each memory uses its own bound (multi-memory, `--import-memory`, an imported memory,
  and memory64); `unsafe_memory` output is unaffected. A shared memory the module defines already
  honoured its maximum through its reservation (an imported shared memory relies on the host's
  reservation). A memory without a declared maximum generates the same code
  as before. Not covered: a maximum the host sets on the `Vec<u8>` it lends, validation of an
  import's limits at instantiation, and allocation failure on a 32-bit memory. Follows up the
  closed PR #7 by Nicolas0315, which reported the bug. Tests in `tests/it/state.rs`,
  `imported_memory.rs`, `multi_memory.rs`, `atomics_threads.rs`, `memory64.rs`, `unsafe_memory.rs`.

- `examples/wasip2_host/typed.rs`: `read-via-stream` on a descriptor opened for writing only
  returns `bad-descriptor` (as wasmtime does) instead of a stream whose reads fail; a descriptor
  with `read`, or with no flags at all, still reads. `get-flags` reports what the descriptor was
  opened for (a write-only one no longer reports `read`). Tests in
  `tests/it/wasip2_typed_fs_edges.rs` and `tests/it/wasip2_typed_fs_write.rs`.

- `examples/wasip2_host/typed.rs`: `open-at` with `create` + `exclusive` on a symlink name returns
  `exist` also with `symlink-follow` (it used to be `not-permitted` for a dangling link, as POSIX
  `O_CREAT | O_EXCL` never follows a link). `shutdown` finds the connection's send queue
  through a slot (and a unique id, so a slot reused by another connection is not mistaken for
  it) kept in `NetState::Connected`, not by matching socket addresses; it no longer flushes (and
  waits on) another connection's queue after the guest dropped the output stream. Tests in
  `tests/it/wasip2_typed_fs_symlink.rs` and `tests/it/wasip2_typed_send_queue.rs`.

- `examples/wasip2_host/typed.rs`: `splice` and `blocking-splice` to a TCP output stream respect
  `check-write`. They used to read `min(len, 4096)` from the source and then wait for the peer
  to read the whole send queue, so a stalled peer hung the guest and the bytes could not be
  taken back. Now a connection takes at most the permit: with a full queue (permit 0) `splice`
  returns `ok(0)` and leaves the source untouched; `blocking-splice` first waits for the queue
  to empty (the peer to read), then moves up to the permit. The bytes are queued like `write`'s
  and neither call waits for the peer afterwards. stdout, stderr and files are unchanged.
  Tests in `tests/it/wasip2_typed_splice_permit.rs`.

- `examples/wasip2_host/typed.rs`: `output-stream.write` of more than 4096 bytes (what `check-write`
  returns) traps, like `blocking-write-and-flush`, `write-zeroes` and
  `blocking-write-zeroes-and-flush` (`wasi:io` 0.2: writing more than `check-write` allows is a trap).
- `examples/wasip2_host/typed.rs`: a zero-length `read`/`blocking-read`/`skip`/`blocking-skip` on
  stdin, a connection or a file succeeds (empty) only while the stream is open and is `closed` at its
  end (as `wasi:io` 0.2 specifies); the host probes without consuming data. The blocking variants
  wait until the stream is readable (data or its end) first, as wasmtime does, then answer the same.
- `examples/wasip2_host/typed.rs`: `descriptor.open-at` honors `symlink-follow`. Without it a symlink
  as the last component is `loop` (like `O_NOFOLLOW`), also with `create` (`exist` with `create` +
  `exclusive`); links earlier in the path
  and paths naming a directory itself resolve as before, and a link out of the preopen is `loop`
  without the flag and `not-permitted` with it.
- `examples/wasip2_host/typed.rs`: `descriptor.stat-at` and `descriptor.metadata-hash-at` honor
  `symlink-follow`. Without it they describe the symlink itself (type `symbolic-link`, the link's own
  metadata hash) instead of its target, and a link that leads out of the preopen is not an error then.
- `wit_host_trait` / `wit_host_glue` / `wit_functions` (and `--wit-host`, `--glue`) declare
  `[resource-drop]<r>` only for resources whose `canon resource.drop` the component lowers (with no
  top-level core module, a nested component that lowers a drop, or an unresolvable drop, every drop is kept). A `wasm32-wasip2` program using
  `std::net` never drops `network`, so its glue no longer fails with E0407 (a method that is
  not a member of `Imports`).
- `examples/wasip2_run.rs`: a panic during the `run` call (a guest trap, or a panic inside a
  host import it calls) exits with code 134 and `wasip2_run: the program trapped` after its
  panic message, instead of a second host-side panic (101); panics outside the call (host
  setup) stay 101. The guest's `argv[0]` is the component path as given on the command
  line (it was `<work dir>/program`).

- A function reachable only through `array.new_elem`/`array.init_elem` was treated as dead when
  `entry_exports` limited the roots.

- A module whose only GC reference values come from types (an `anyref`/`nullref` global, parameter, result,
  local or table element, with no body creating one) now gets the managed `GcRef` model instead of failing
  to compile.
- With an imported memory 0 next to a defined memory, the active data segments are applied after
  construction in module order, and after the active elements, so a trapping segment leaves the
  earlier writes (and the elements) in the host storage as the spec says.
- A module with an imported table and a shared memory never copied its active element
  segments into the host's table (calls through it trapped on null entries). `new` and
  `with_memory` now copy them, before the start function runs.
- Instantiation with a host-owned (imported) memory and table now applies active element
  segments before data segments, as the spec orders them. An element that does not fit
  the host table used to trap only after the data had already been written into the
  host's memory.
- `table.grow` now honors the table's declared maximum: growing past it returns -1 and
  leaves the table unchanged, as the spec requires. It used to grow up to the `u32::MAX`
  implementation limit regardless of the declaration.
- A module with a passive data or element segment but no memory, table or import
  failed to compile when it used `data.drop` or `elem.drop`: the segment is held by the `Instance`, which was not generated.
- `memory.init`, `table.init`, `data.drop` and `elem.drop` on an active or declared segment
  no longer fail to transpile: such a segment is dropped at instantiation, so `*.init` reads
  it as empty and `*.drop` does nothing. An `i32` segment offset is now unsigned, so a
  "negative" one is a huge address, so the segment traps at instantiation when it lies past
  the end of its memory or table, instead of being rejected. An empty active element
  segment placed past the end of its table now traps at instantiation too.
- A "negative" `i64` data offset in a 64-bit memory is likewise a huge address and traps at
  instantiation, instead of being rejected as `negative data offset`.
- A `try_table` inside unreachable code no longer fails the transpile with `operand stack
  underflow`: it is now counted as a nested region, so its `end` no longer closes the
  enclosing live frame. (A reachable `try_table` is still rejected as unsupported.)
- A trapping operand that a `br`, `br_if` or `return` discards (for example an out-of-bounds
  load left on the stack) is now evaluated instead of dropped, so the trap is no longer lost.
- A WebAssembly component (Component Model binary) is now rejected with a clear
  `Unsupported` error by `transpile` and `--dump`. Previously the parser descended
  into its nested core modules and silently emitted code for one of them.
- `return` is now supported inside a continuation body. It is lowered like a branch
  to the function's own label, so such a body goes through the flat state machine
  (and a cross-call checkpoint in it is rejected explicitly).
- A continuation body (`cont.new`/`resume`/`suspend`) can now `br`/`br_if`/`br_table`
  to the function's own label, which returns its results. Such a body is lowered
  through the flat state machine; a cross-call checkpoint in it is rejected with an
  explicit `Unsupported`.
- `ref.as_non_null`, `br_on_null` and `br_on_non_null` on a function or extern
  reference no longer generate code that assumes a managed GC handle.
- `floor` / `ceil` / `trunc` / `nearest` now return a quiet NaN for a NaN input on
  every host. On baseline x86_64 Linux the host's rounding returned a signaling NaN
  unchanged, which the spec forbids (found by the spec testsuite). The results are
  routed through small `quiet_f32` / `quiet_f64` helpers, emitted only when used;
  ordinary values are unaffected.
- A `br` / `br_if` / `br_table` that targets the function's own outermost label
  (equivalent to a `return`) is now supported instead of failing with
  `branch depth out of range`. Only functions that contain such a branch are wrapped
  in an extra region, so other output is unchanged. (Not covered: continuation
  bodies, which have their own lowering.)
- Generated functions that call themselves unconditionally no longer trigger
  rustc's `unconditional_recursion` warning (found by the spec testsuite).
- Constant operands such as `i32.const MIN; i32.const -1; i32.div_s` or a constant
  divisor of zero no longer make rustc reject the generated program
  (`unconditional_panic`); they still trap at run time (found by the spec testsuite).

## [0.2.0] - 2026-11-01

### Fixed

- A trapping load whose value is discarded by `drop` or `select` is still
  evaluated, so the trap is no longer lost.

### Changed

- Updated `wasmparser` / `wat` to 0.263.
- Smaller generated code and fewer allocations while transpiling (no offset-literal
  type suffixes, fewer temporary allocations, cheaper single-file memory).
- **A `shared` memory no longer sits behind a `Mutex`.** Its bytes are reserved once
  (up to the declared maximum) and accessed without a lock, so threads that touch
  disjoint memory now scale instead of serialising (8 threads of load/store work:
  6.4 s -> 19 ms; one thread: 261 ms -> 18 ms). Plain loads/stores are ordinary
  non-atomic accesses (racing on the same bytes gives unspecified values, as in
  wasm); atomic loads/stores/RMW/cmpxchg and `atomic.fence` are real sequentially
  consistent atomics and now trap on a misaligned address; `memory.grow` on a shared
  memory stops at its declared maximum. `SharedMemory::with_max(min, max)` is new;
  `SharedMemory::new(min)` still works and reserves the wasm32 limit.
- **`TranspileOptions` is no longer `Copy`** (it now owns `entry_exports`); it is
  still `Clone` and `Default`. Pass it by reference or `.clone()` it.

### Added

- **Parallel code generation: `--jobs=N` CLI flag and `TranspileOptions::jobs`.**
  Function bodies are generated on several threads and joined in function-index
  order, so the output is byte-identical for every value. `0` (default) picks the
  available parallelism (at most 8); `1` stays on the calling thread.
- **Emscripten pthread and emscripten JS-glue builds** run on native threads
  (see `docs/wasi-threads-e2e.md`).
- **`--entry-exports=a,b` CLI flag and `TranspileOptions::entry_exports`** emit only the
  functions reachable from the chosen exports (plus the start function and the
  entry points the generated code calls itself). Surviving functions keep their
  wasm-index names. Off by default, so existing output is unchanged. On a 40k-function
  C++ module (26k exports) keeping ~25 exports drops 37% of the functions and 24%
  of the source; reachable table reads keep every element-segment function, which
  bounds the saving.
- **`--dump` CLI flag and `wasm2rs::dump` API** print a summary of a module without
  generating code: function counts, each import and how it resolves (native WASI
  or host trait), exports, memory limits, the proposals in use, and whether the
  generated module needs a host `Imports` implementation. It reads the binary
  directly, so it also works for modules the transpiler rejects.
- **Twelve more WASI preview1 functions are generated natively** instead of being
  left to the host trait: `fd_tell`, `fd_sync`, `fd_datasync`, `fd_advise`,
  `fd_allocate`, `fd_filestat_set_size`, `fd_filestat_set_times`,
  `path_filestat_set_times`, `path_readlink`, `fd_fdstat_set_flags`,
  `fd_fdstat_set_rights` and `fd_renumber`. Requests `std` cannot honour (changing
  descriptor flags, renumbering stdio, setting times on a symlink itself) return
  `ENOTSUP` rather than being silently ignored.
- **`poll_oneoff`, `sock_*` and `proc_raise` are generated natively.**
  `poll_oneoff` supports clock subscriptions (relative and absolute, sleeping until
  the earliest) and `fd_read`/`fd_write` subscriptions (stdio and open files are
  always ready, an unopened fd is an `EBADF` event); no memory or fd-table lock is
  held while sleeping. `sock_accept/recv/send/shutdown` return `EBADF` or
  `ENOTSOCK` (no socket descriptors exist), and `proc_raise` returns `EINVAL` or
  `ENOSYS`. A host that implemented any of these through the `Imports` trait no
  longer receives those calls.

## [0.1.1] - 2026-08-17

### Added

- **Opt-in flattened-dispatch splitting** via the `--split-dispatch=<n>` CLI flag
  (and the `TranspileOptions::split_dispatch` library option). A flattened
  `loop { match pc { … } }` dispatch whose surviving arm count exceeds the cap is
  split into several sibling *part* functions over a shared state struct, so a
  pathologically large function is emitted as many smaller ones the Rust backend
  can optimise and codegen-parallelise independently — without changing what it
  computes. `0` (the default) keeps each flattened function whole.
- The generated WASI runtime's **preopen root is now configurable**, so the
  directory advertised to the module no longer has to be hard-coded.

### Changed

- `unreachable` and indirect-call type-mismatch **traps are now emitted as cold,
  out-of-line helpers** instead of being inlined at every trap site, shrinking the
  generated code on the hot path.

### Documentation

- Added crates.io / docs.rs / CI / coverage badges and prebuilt-binary install
  instructions to the README.

## [0.1.0] - 2026-08-08

Initial release. wasm2rs transpiles a WebAssembly binary into standalone, native
Rust source code — no interpreter and no runtime dependency on a WebAssembly
engine, while preserving WebAssembly semantics (wrapping arithmetic, linear-memory
bounds checks, and trap behaviour).

### Added

- **Core transpiler and CLI** producing standalone Rust from a `.wasm` module,
  with output to a single file, to stdout, or split across many chunk files for
  very large modules (with a ready-to-use, size-optimised `Cargo.toml`). The
  binary uses `mimalloc` to keep peak memory down on gigabyte-scale output.
- **Library API**: `transpile_with_options`, `transpile_split_with_options`,
  `TranspileOptions`, and `cargo_manifest`.
- **MVP WebAssembly coverage**: the full numeric instruction set (i32/i64/f32/f64
  arithmetic, division/remainder, shifts/rotates, comparisons, conversions,
  float min/max, trapping float-to-int truncation), linear-memory loads/stores,
  globals, direct and indirect calls, and the `unreachable` operator.
- **Control flow and multi-value**: typed block signatures, block/if parameters,
  parameterized (loop-carried) loops, value-carrying `br_table` targets, and
  multi-value function results.
- **Memory and segments**: active and passive data/element segments (with
  `init`/`drop`), bulk memory operations (`memory.fill`/`memory.copy`,
  `table.copy`), imported memory, and imported tables.
- **Reference types**: `ref.null`/`ref.func`/`ref.is_null`, table instructions
  (`get`/`set`/`size`/`grow`/`fill`), `externref` values and tables.
- **Imports via host traits**: imported functions, globals, memory, and tables
  injected through generated Rust traits, plus static and dynamic cross-instance
  module linking.
- **Native WASI (preview 1)** subset implemented directly in Rust — `proc_exit`,
  `fd_write`/`fd_read`, argv/environ, clocks, `random_get`, stdio `fd` operations,
  and a real-filesystem subset (`path_open`, `fd_readdir`, `path_link`, and other
  path-mutating calls).
- **Advanced proposals**:
  - Multi-threaded **atomics** over shared memory.
  - **Multi-memory** (multiple linear memories).
  - **Tail calls** (`return_call` / `return_call_indirect`).
  - **Garbage collection**: `call_ref`/`return_call_ref`, `i31`, typed funcrefs,
    heap-allocated struct and array objects, `ref.test`/`ref.cast`/`br_on_cast`
    subtyping, `ref.eq`/`ref.as_non_null`/`br_on_null`/`br_on_non_null`, and
    aggregate constructors with bulk array operations.
  - **Typed continuations**: `cont.new`, `resume`, `suspend`, `cont.bind`,
    `resume_throw`, and `switch`.
  - Legacy **exception handling**.
  - **SIMD/v128**: lane arithmetic, width-changing lanes, widening
    multiply/add lanes, and relaxed-SIMD fused-multiply-add and dot products.
- **Opt-in `--unsafe-memory` mode** that emits unchecked linear-memory access for
  faster code on modules trusted to stay in bounds (an out-of-bounds access
  becomes undefined behaviour instead of a wasm trap).

[Unreleased]: https://github.com/hirosassa/wasm2rs/compare/v0.8.1...HEAD
[0.8.1]: https://github.com/hirosassa/wasm2rs/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/hirosassa/wasm2rs/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/hirosassa/wasm2rs/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/hirosassa/wasm2rs/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/hirosassa/wasm2rs/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/hirosassa/wasm2rs/compare/wasm2rs-macros-v0.3.1...v0.4.0
[0.3.1]: https://github.com/hirosassa/wasm2rs/compare/v0.3.0...wasm2rs-macros-v0.3.1
[0.3.0]: https://github.com/hirosassa/wasm2rs/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/hirosassa/wasm2rs/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/hirosassa/wasm2rs/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/hirosassa/wasm2rs/releases/tag/v0.1.0
