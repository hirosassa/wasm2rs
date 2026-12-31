# WebAssembly spec testsuite (vendored subset)

`*.wast` files are copied unmodified from <https://github.com/WebAssembly/testsuite>
at commit `63908677d00585fdab4c4eccbf01f781d3a454d5` (Apache-2.0, see `LICENSE`).
They are run by `tests/it/spec_wast.rs`, which reports every directive it cannot
replay (see "Skipped" below) instead of dropping it silently. `assert_invalid` and binary `assert_malformed` modules are
replayed as "`transpile` must reject it" (text-format `assert_malformed` is rejected by
the wast parser itself and is skipped).

To add a file: copy it here and add one entry to the `spec_test!` list in
`tests/it/spec_wast.rs`. If the file skips anything, also pin its skip count in `tests/it/spec_wast/skips.rs`: a
vendored file fails when the count differs from the pin in either direction, so a new skip is caught as a regression
and a removed one lowers the pin.

The set also covers files from the merged proposals (bulk memory, memory64, multi-memory,
reference types, the `*64.wast` variants). The harness skips what it cannot replay and
reports it: modules importing anything but the standard `spectest` host (`print*`, the
`global_*` constants, a 10-slot `table`, a 1-page `memory`, all replayed with a small
host) or a module registered earlier in the same file (see "Linking" below) and GC reference types. A module that grows an imported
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
`memory64-imports`, `imports0`, `imports1`, `imports3`, `simd_linking` and `i32x4_relaxed_trunc` (nothing would
run: only `assert_malformed`/`assert_unlinkable` or a table shared between modules), `names` (the `wast` parser's confusing-unicode lint
rejects it) and `tag` (the stack-switching proposal allows tag results, so its `assert_invalid`
"non-empty tag result type" is intentionally accepted). The threads and GC files are vendored, see below.

`return_call*`, `switch` and the exception-handling files
(`throw`, `throw_ref`, `try_table`, `unwind`) are vendored. `global`, `elem` and `data` are vendored
but replay only part of their assertions.

`try_table` imports a tag (and a function that throws it) from a registered module; those modules are replayed by
linking them into one instance (see "Linked replay"), so an exception can cross the module boundary.

## Linking (`register`, several instances)

Every module of a file is a `mod gN` of one generated program; its `Instance` is an `Rc<RefCell<..>>` in `main`,
which runs the directives in `.wast` order. `(register "M" $m)` names an instance, `(invoke $m ..)` and
`(get $m ..)` run on a named one, and a later module's `Host` forwards each import to it
(`tests/it/spec_wast/link.rs`):

- a function import calls the exporter's `func{N}` (an `invoke` of a re-exported import is called on the host);
- a numeric global import reads/writes the exporter's field through accessors added to its `mod`;
- a memory import lends the exporter's own `Vec<u8>` (not shared, not multi-memory).

A skipped module (or call) taints the instances it shares state with, so their later assertions are skipped
instead of replayed against stale state. `assert_unlinkable` is replayed when the module links but traps while
initializing its segments (no vendored file has one yet: the unit tests cover it). Skipped, with the reason reported:

- `assert_unlinkable` "incompatible import type" / "unknown import" (93 in `imports`, 43 in `linking`, 6 in `imports2`, ...): imports are typed Rust trait methods, so a mismatch is a compile-time error of the host, not a run-time link failure;
- a table shared between modules (#556): a slot holds an index into the *owning* module's functions, so it is
  replayed by *linking* (below), not bridged between two instances (an `assert_trap` or `assert_unlinkable`
  module that imports a table is still skipped, and marks its providers as changed);
- a tag import, and a function imported from a module that defines tags: `Wasm2RsException` is a type of each
  generated module, so an exception thrown by another module is not one to the importer. These are replayed by
  *linking* (below), so only a module that also needs the host (`spectest` imports) is skipped;
- a re-exported function or global (an import the exporter did not define), a reference-typed global import, a shared or multi-memory import, a function whose type differs only by GC subtyping;

Vendored for this: `linking`, `imports2`, `imports4`.

### Linked replay (tags and tables)

A module that imports a table or an exception tag, or a function of a module that defines tags, cannot be
bridged between two instances. The harness instead links it with every module it imports from (`src/link.rs`, through
the hidden `wasm2rs::transpile_linked_modules`) into one instance: one function and tag space, so a
`catch` sees what another module threw. The providers are instantiated again inside the linked
instance and later calls on them (and on every module that imports from them) run on it; earlier
assertions ran on the provider's own instance, so state they changed is not carried over: a link is skipped
when an earlier call on one of those modules may have changed state (a store, a table or global update, a call
that reaches one; `linked::mutating_exports`), and the modules that already import from the provider join the
link so they keep sharing it. This is link
semantics, not instance semantics: a module instantiated twice, or a start function that traps after
a provider's side effects, cannot be expressed this way. A linked module cannot import from the host
(`spectest`), `get` of a global of a linked module is skipped, and an `assert_trap` of a module that imports from
a linked one is skipped (the instantiation would trap in the middle of the carrier).

## SIMD (`simd_*`)

All `simd_*` files are vendored except `simd_linking` (only a `v128` global import, no assertion) and `simd_memory-multi`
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

## GC (`i31`, `struct`, `array*`, `ref_*`, `br_on_cast*`, `extern`, `type-*`)

Vendored: `i31`, `ref_test`, `ref_cast`, `extern`, `br_on_cast`, `br_on_cast_fail`, `struct`, `array`,
`array_copy`, `array_fill`, `array_init_data`, `array_init_elem`, `array_new_data`, `array_new_elem`, `ref_eq`,
`ref_as_non_null`, `type-canon`, `type-equivalence`, `type-rec`, `type-subtyping`.

A managed `(ref.i31)`, `(ref.struct)`, `(ref.array)`, `(ref.eq)` or `(ref.any)` result is checked by the object's kind
(a struct and an array are told apart by their type index in the module's type section). A `(ref.null ..)` argument of
an abstract type of the `any` hierarchy is passed as the null managed reference. A `(ref.host N)` argument or result is
skipped: the transpiler has no representation for a host `externref` converted to `anyref` (`any.convert_extern` only
takes back what `extern.convert_any` produced, #615).

Each file only partly runs: the harness reports every module the transpiler cannot build, and the assertions that
depend on it are skipped with it (the counts are pinned in `tests/it/spec_wast/skips.rs`). The gaps are
`Unsupported` features (#547), not harness limits:
- a table whose element type is a GC reference (`anyref`, `eqref`, `(ref null $t)` of a struct/array)
- a global initializer that is `ref.i31`, `struct.new*` or `array.new*`
- an element segment item that is not `ref.func`/`ref.null`/`global.get`

`i31`, `ref_test`, `ref_cast` and `extern` execute nothing today (`spec_known_gap` in `tests/it/spec_wast.rs` pins
the reason), and `br_on_cast*` only run their `assert_invalid` modules. `type-canon` has no assertion: it checks that
its recursive types transpile and compile.
