# WebAssembly spec testsuite (vendored subset)

`*.wast` files are copied unmodified from <https://github.com/WebAssembly/testsuite>
at commit `63908677d00585fdab4c4eccbf01f781d3a454d5` (Apache-2.0, see `LICENSE`).
They are run by `tests/it/spec_wast.rs`, which reports every directive it cannot
replay (imports, `register`, ...) instead of
dropping it silently. `assert_invalid` and binary `assert_malformed` modules are
replayed as "`transpile` must reject it" (text-format `assert_malformed` is rejected by
the wast parser itself and is skipped).

To add a file: copy it here and add one entry to the `spec_test!` list in
`tests/it/spec_wast.rs`.

The set also covers files from the merged proposals (bulk memory, memory64, multi-memory,
reference types, the `*64.wast` variants). The harness skips what it cannot replay and
reports it: modules importing anything but the standard `spectest` host (`print*`, the
`global_*` constants, a 10-slot `table`, a 1-page `memory`, all replayed with a small
host), `register` and the other modules' instances and GC reference types. A module that grows an imported
`spectest` table or memory is skipped (the host does not enforce their maximums). A
module-level `assert_trap (module ...)` is replayed as "instantiation traps" (a stateless
module has no instantiation, so it is skipped). If a state-changing call is skipped, the rest of
that module's assertions are skipped too, so a skipped call never causes a false failure.

Also vendored: `wide-arithmetic` (from `proposals/wide-arithmetic/` of the same testsuite commit; all 107 assertions, multi-value results included, run).

Also vendored (C9): `float_exprs`, `float_literals`, `float_memory`, `int_exprs`, `local_init`, `func`,
`memory_size`, `table`, `ref_func`, `exports`, `imports`, `binary`, `binary-leb128`, `custom`, `comments`,
`unreached-invalid` and the function-references files `call_ref`, `return_call_ref`, `br_on_null`,
`br_on_non_null`.

Not vendored yet: `type`, `token`, `annotations`, `id`, `obsolete-keywords`, `utf8-invalid-encoding`,
`memory64-imports`, `i32x4_relaxed_trunc` and `linking` (nothing would run: only
`assert_malformed`/`assert_unlinkable`/`register`), `names` (the `wast` parser's confusing-unicode lint
rejects it), `tag` (the stack-switching proposal allows tag results, so its `assert_invalid`
"non-empty tag result type" is intentionally accepted), and the `gc` files that are not vendored (the threads files are
vendored, see below; the GC section lists the rest).

`return_call*`, `switch` and the exception-handling files
(`throw`, `throw_ref`, `try_table`, `unwind`) are vendored. `global`, `elem` and `data` are vendored
but replay only part of their assertions.

`try_table` replays only 2 assertions: its main modules need imports, so the rest are skipped and reported.

## SIMD (`simd_*`)

All `simd_*` files are vendored except `simd_linking` (only `register`/imports) and `simd_memory-multi`
(a single module with no assertion), neither of which would execute anything. A `v128` argument or
result is a `u128` of the vector's little-endian bytes; a float result is checked lane by lane
(including the NaN patterns). The skipped directives are text-format `assert_malformed` (rejected by
the `wast` parser itself, see above). The integer files are replayed a second time with
`--simd-intrinsics` (`simd_intrinsics_spec_*`): the float helpers have no NEON/SSE2 path.

## Also vendored (stage 2)

`memory_grow64`, `load64`, `endianness64`, `float_memory64`, `binary_leb128_64`, `binary0`, `table64`,
`table-sub`, `table_copy_mixed`, `ref`, the `utf8-import-*`/`utf8-custom-section-id` files and the relaxed
SIMD files (`relaxed_*`, `i8x16_relaxed_swizzle`, `i16x8_relaxed_q15mulr_s`). Relaxed-SIMD results that the
spec allows to vary (`either`) are reported as skipped; only the deterministic ones run.

Deliberately not vendored (each would execute nothing, or cannot pass for a stated reason):
- `annotations`, `id`, `obsolete-keywords`, `token`, `type`, `utf8-invalid-encoding`,
  `memory64-imports`, `i32x4_relaxed_trunc`: only text-format `assert_malformed`/`assert_unlinkable`,
  imports or `register`, so no assertion is replayable.
- `names`: the `wast` parser's confusing-unicode lint rejects the file.
- `tag`: see above (the stack-switching proposal allows tag results).
- `skip-stack-guard-page`: it probes an engine's guard page. The leaf function has 1056 `i64` locals,
  so its unoptimized native frame alone overflows the thread stack before `--call-depth-limit` can matter.

## Threads (`threads/`)

`atomic`, `memory`, `imports` and `exports` of `proposals/threads/` (same testsuite commit), under
`tests/spec/threads/` because their names clash with the merged-proposal files. Each is replayed
plain and with `typed_traps` (`spec_threads_*`, `typed_spec_threads_*`): the option changes the shared-memory
misaligned/out-of-bounds atomic traps. `atomic.wast` has no multi-thread directive (the wast format has none), so its 235 assertions
(and 59 bare invokes) run single-threaded; real multi-thread behaviour is covered by `tests/it/atomics_threads.rs`.
`spectest.shared_memory` is replayed as a host-created `SharedMemory`.

Skipped, with the reason reported by the harness:
- `assert_invalid` "multiple memories" / "multiple tables": the files predate multi-memory and reference types,
  where a second memory or table is valid (and supported).
- `imports`: `assert_unlinkable` and `register` (no multi-module linking), text-format `assert_malformed`.
- Shared memory x memory64 and shared x multi-memory (rejected by the transpiler) do not occur in these files.

## GC (`struct`, `array*`, `ref_eq`, `type-*`)

Vendored: `struct`, `array`, `array_copy`, `array_fill`, `array_init_data`, `array_init_elem`, `array_new_data`,
`array_new_elem`, `ref_eq`, `ref_as_non_null`, `type-equivalence`, `type-rec`, `type-subtyping`. A managed
`(ref.i31)`, `(ref.struct)`, `(ref.array)`, `(ref.eq)` or `(ref.any)` result is checked by the object's kind
(a struct and an array are told apart by their type index in the module's type section). The spec files have no
GC *argument* values, so only results need replaying. Each file only partly runs: the harness reports every module
the transpiler cannot build, and the assertions that depend on it are skipped with it. The gaps are
`Unsupported` features, not harness limits:
- a table whose element type is a GC reference (`anyref`, `eqref`, `(ref null $t)` of a struct/array)
- a global initializer that is `ref.i31`, `struct.new*` or `array.new*`
- an element segment item that is not `ref.func`/`ref.null`/`global.get`

Not vendored yet because they would execute nothing today: `i31`, `ref_test`, `ref_cast`, `extern` (each module
needs one of the gaps above), `type-canon` (only `register`/imports), and `br_on_cast`, `br_on_cast_fail`
(besides the gaps above, `transpile` accepts two `assert_invalid` modules the spec rejects with "type mismatch").
