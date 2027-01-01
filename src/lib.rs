//! wasm2rs: convert a WebAssembly binary into standalone Rust source code.
//!
//! The generated Rust preserves WebAssembly semantics (wrapping arithmetic,
//! bounds-checked linear memory, traps) with no runtime dependency. Supported:
//! the MVP value types (`i32`/`i64`/`f32`/`f64`), SIMD and relaxed SIMD,
//! atomics and shared memory, multi-memory, tail calls, exception handling,
//! GC, stack-switching continuations, and native WASI preview1 /
//! wasi-threads. Entry points: [`transpile`], [`transpile_with_options`],
//! [`transpile_split`] and [`transpile_split_with_options`]; a component goes in through
//! [`transpile_component`]. All of them are thin wrappers over the [`Transpiler`] and
//! [`ComponentTranspiler`] builders.

// Kept in source rather than in `[workspace.lints]`: the lints also reach the tests, which
// panic by design. wasm2rs-wasi denies the same set (and more) in its own `lib.rs`.
#![deny(
    clippy::panic,
    clippy::unwrap_in_result,
    clippy::cast_possible_truncation
)]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::let_underscore_must_use
    )
)]

pub mod build;
mod codegen;
mod component;
mod dump;
mod extract;
mod link;
mod parse;
mod split_crates;
#[doc(hidden)]
pub mod timing;
mod transpiler;
mod wit;
mod wit_abi;

pub use component::{
    ComponentOptions, ComponentTranspiler, DEFAULT_SPLIT_DISPATCH, transpile_component,
    transpile_component_split, transpile_component_split_files, transpile_component_with_exports,
};
pub use dump::{ModuleSummary, dump};
pub use extract::extract_core_modules;
pub use split_crates::{CORE_CRATE, CrateSource, TOP_CRATE, part_crate, split_crates};
pub use transpiler::Transpiler;
pub use wit::{
    WitAsyncAbi, WitExport, WitFunc, WitNaming, WitOptions, WitRecord, WitResource,
    WitStringEncoding, WitType, wit_exports, wit_functions, wit_host_glue,
    wit_host_glue_with_options, wit_host_trait, wit_host_trait_with_options,
};

/// An error that can occur while transpiling a wasm module.
///
/// The enum is `#[non_exhaustive]`: match the kinds you care about and keep a
/// wildcard arm. [`TranspileError::root`] peels the per-function context
/// ([`InFunction`](TranspileError::InFunction)) off to reach the underlying kind.
#[derive(Debug)]
#[non_exhaustive]
pub enum TranspileError {
    /// The wasm binary could not be parsed, or failed validation.
    Parse(wasmparser::BinaryReaderError),
    /// The module used a feature that is not supported yet; see
    /// [`UnsupportedInfo`] for where.
    Unsupported(UnsupportedInfo),
    /// The options passed to the transpiler contradict each other, or the
    /// module (for example `entry_exports` naming a missing export).
    InvalidOptions(String),
    /// The input is not what the entry point expects (for example a component
    /// where a core module is required, or a component with no usable core
    /// module).
    InvalidInput(String),
    /// A transpiler invariant was violated: a bug in wasm2rs, not in the input.
    Internal(String),
    /// `source` happened while transpiling the function at `index` (its index
    /// in the module's function index space, imports included).
    InFunction {
        index: usize,
        source: Box<TranspileError>,
    },
    /// The operand stack was empty when a value was required, indicating a
    /// malformed module (or a bug in the transpiler).
    StackUnderflow,
}

impl std::fmt::Display for TranspileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(e) => write!(f, "failed to parse wasm: {e}"),
            Self::Unsupported(info) => info.fmt_with(f, true),
            Self::InvalidOptions(what) => write!(f, "invalid options: {what}"),
            Self::InvalidInput(what) => write!(f, "invalid input: {what}"),
            Self::Internal(what) => write!(f, "internal error: {what}"),
            Self::InFunction { index, source } => {
                write!(f, "in function {index}: ")?;
                match &**source {
                    // The prefix already names the function.
                    Self::Unsupported(info) if info.func_idx == Some(*index) => {
                        info.fmt_with(f, false)
                    }
                    other => write!(f, "{other}"),
                }
            }
            Self::StackUnderflow => write!(f, "operand stack underflow"),
        }
    }
}

/// Where and why a module was rejected as [`TranspileError::Unsupported`].
///
/// The location is filled in as far as the rejecting code knows it: a rejection
/// raised inside a function body carries that function's index in the module's
/// function index space (imports included) and the byte offset of the offending
/// operator in the wasm binary; module-level rejections carry neither.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnsupportedInfo {
    /// The unsupported feature, proposal or operator, in words.
    pub feature: String,
    /// The function being transpiled, if the rejection came from a function.
    pub func_idx: Option<usize>,
    /// The byte offset of the operator, if known. It is relative to the core module being
    /// transpiled (for a module extracted from a component, not the component file) and is
    /// `None` for synthesized code.
    pub offset: Option<u64>,
}

impl UnsupportedInfo {
    fn fmt_with(&self, f: &mut std::fmt::Formatter<'_>, with_func: bool) -> std::fmt::Result {
        write!(f, "unsupported: {}", self.feature)?;
        match (self.func_idx.filter(|_| with_func), self.offset) {
            (Some(i), Some(o)) => write!(f, " (function {i}, wasm offset {o:#x})"),
            (Some(i), None) => write!(f, " (function {i})"),
            (None, Some(o)) => write!(f, " (wasm offset {o:#x})"),
            (None, None) => Ok(()),
        }
    }
}

impl TranspileError {
    /// An [`Unsupported`](Self::Unsupported) rejection of `feature` with no location yet.
    pub fn unsupported(feature: String) -> Self {
        Self::Unsupported(UnsupportedInfo {
            feature,
            func_idx: None,
            offset: None,
        })
    }

    /// Records the wasm byte offset on an [`Unsupported`](Self::Unsupported) error
    /// that has none yet; other errors pass through unchanged.
    #[must_use]
    pub(crate) fn at_offset(mut self, offset: u64) -> Self {
        if let Self::Unsupported(info) = &mut self {
            info.offset.get_or_insert(offset);
        }
        self
    }

    /// Records the function on an [`Unsupported`](Self::Unsupported) error that has none yet.
    #[must_use]
    pub(crate) fn in_func(mut self, index: usize) -> Self {
        if let Self::Unsupported(info) = &mut self {
            info.func_idx.get_or_insert(index);
        }
        self
    }

    /// The underlying error, with any [`InFunction`](Self::InFunction) context removed.
    pub fn root(&self) -> &TranspileError {
        match self {
            Self::InFunction { source, .. } => source.root(),
            other => other,
        }
    }
}

impl std::error::Error for TranspileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parse(e) => Some(e),
            Self::InFunction { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<wasmparser::BinaryReaderError> for TranspileError {
    fn from(e: wasmparser::BinaryReaderError) -> Self {
        Self::Parse(e)
    }
}

impl From<std::fmt::Error> for TranspileError {
    fn from(_: std::fmt::Error) -> Self {
        // Writing into an in-memory `String` is infallible in practice; this
        // conversion exists only to satisfy `write!`'s `Result` contract.
        Self::Internal("string formatting failed".into())
    }
}

/// One emitted Rust source file of a transpiled module.
///
/// `name` is a file name relative to the output directory (`lib.rs` is the
/// crate root; the chunk files are `funcs_0.rs`, `funcs_1.rs`, ...).
pub struct SourceFile {
    pub name: String,
    pub code: String,
}

/// The content of an [`OutputFile`]: source text, or raw bytes for a side file
/// that the source pulls in with `include_bytes!`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileContent {
    /// Rust source text.
    Text(String),
    /// A binary side file.
    Bytes(Vec<u8>),
}

/// One file of a split output written by [`transpile_split_files`]: the Rust
/// sources of [`SourceFile`] plus the binary side files (`data_{n}.bin`, the
/// bytes of a large data segment) that sit next to `lib.rs`.
///
/// `name` is relative to the output directory, as for [`SourceFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputFile {
    pub name: String,
    pub content: FileContent,
}

impl OutputFile {
    pub(crate) fn text(name: impl Into<String>, code: String) -> Self {
        Self {
            name: name.into(),
            content: FileContent::Text(code),
        }
    }

    pub(crate) fn bytes(name: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            content: FileContent::Bytes(bytes),
        }
    }
}

/// A single-file output as three consecutive pieces: the text before the
/// function bodies, the bodies (the bulk), and the text after them.
#[derive(Debug, Clone)]
pub struct SourcePieces {
    pub head: String,
    pub body: String,
    pub tail: String,
}

impl SourcePieces {
    /// Write `head`, `body` and `tail` in order.
    pub fn write_to(&self, w: &mut (impl std::io::Write + ?Sized)) -> std::io::Result<()> {
        w.write_all(self.head.as_bytes())?;
        w.write_all(self.body.as_bytes())?;
        w.write_all(self.tail.as_bytes())
    }

    /// Join the pieces into one string.
    pub fn into_string(self) -> String {
        // Only for callers that need one string: the join copies the body.
        let mut out = self.head;
        out.reserve(self.body.len() + self.tail.len());
        out.push_str(&self.body);
        out.push_str(&self.tail);
        out
    }
}

/// How to split a module's generated source across files.
///
/// A chunk file is closed once it reaches `funcs_per_file` functions *or*
/// `max_bytes_per_file` bytes, whichever comes first (`0` disables that cap).
/// The byte cap is what bounds peak memory when a module has a few very large
/// functions, where a fixed function count can still produce a huge file.
#[derive(Debug, Clone)]
pub struct SplitOptions {
    /// The maximum number of defined functions per chunk file (`0` = no limit).
    pub funcs_per_file: usize,
    /// The approximate maximum source size per chunk file, in bytes (`0` = no
    /// limit). Enforced at function boundaries, so a single larger function is
    /// still emitted whole.
    pub max_bytes_per_file: usize,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self::single_file()
    }
}

impl SplitOptions {
    /// Emit the whole module as a single `lib.rs`, byte-identical to
    /// [`transpile`].
    pub fn single_file() -> Self {
        Self {
            funcs_per_file: 0,
            max_bytes_per_file: 0,
        }
    }
}

/// Code-generation options that change the emitted Rust (as opposed to how it is
/// split across files, which is [`SplitOptions`]).
///
/// The default is the safe, portable output produced by [`transpile`]; set a
/// field to opt into a faster-but-less-safe lowering.
///
/// The struct is `#[non_exhaustive]`, so a new option is not a breaking change:
/// start from [`TranspileOptions::default`] and either assign fields or chain the
/// `with_*` methods (`TranspileOptions::default().with_named_exports(true)`).
/// A struct literal, even with `..Default::default()`, only works inside this crate.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TranspileOptions {
    /// Emit unchecked (`unsafe`) linear-memory access: every load/store and bulk
    /// `memory.*` drops its Rust slice bounds check and reads/writes through
    /// `get_unchecked`, gaining speed. **An out-of-bounds access then becomes
    /// undefined behaviour instead of a wasm trap**, so this is sound only for
    /// modules you trust to stay in bounds. Off by default. Not applied to a
    /// `shared` memory, nor to a `memory.copy` between two different memories,
    /// which stays checked.
    pub unsafe_memory: bool,

    /// Emit `core::arch` (NEON on aarch64, SSE2 on x86_64) bodies for the
    /// integer SIMD lane helpers (add/sub/mul/neg/abs, saturating add/sub,
    /// `avgr_u`, integer compares) and the float ops LLVM leaves scalar
    /// (`f32x4`/`f64x2` min and max; `f64x2.sqrt` on aarch64; rounding on x86_64
    /// without SSE4.1) instead of the scalar per-lane loop, which
    /// stays as the fallback on every other target. Results are bit-identical;
    /// the generated code gains `unsafe` blocks (a same-size `transmute` and
    /// intrinsic calls whose target feature the `cfg` guarantees), so it is off
    /// by default. Other float, shift and widening lane ops are unchanged.
    pub simd_intrinsics: bool,

    /// Count the activations of the module's defined functions and trap with
    /// `call stack exhausted` (a typed `Wasm2RsTrap` by default, a string panic with
    /// `typed_traps` off) when a call would nest deeper than this
    /// many frames (the `wasm2c` approach). Without it, unbounded guest recursion
    /// exhausts the native stack and aborts the whole host process, which no
    /// `catch_unwind` can intercept.
    ///
    /// Only the places a recursion has to pass through are counted: every
    /// recursion is a cycle in the call graph, so it is enough that each cycle
    /// contains one counted node, either a function or the shared `call_ref_t{ti}`
    /// dispatch method that every `call_indirect`/`call_ref` of a type goes through.
    /// A leaf or otherwise acyclic function carries no counter and costs nothing.
    /// The call graph over-approximates the run-time one (an indirect call may
    /// reach every function of its type that a funcref can name; under
    /// `reentrant_imports` a host import may call back any function), and a module
    /// that uses continuations counts every function.
    ///
    /// So `limit` bounds the *counted* activations, not all frames: between two
    /// counted frames there can be a run of uncounted ones (an acyclic call
    /// chain), and the bound on the native stack is `limit` times the longest such
    /// run plus one, in frames. Pick a limit your thread's stack can hold with that
    /// in mind (the frame size depends on the module and the build profile).
    ///
    /// The counter is per thread and unwinds with the stack, so a trap or a caught
    /// exception leaves it consistent. A `return_call*` does not deepen it: the
    /// trampoline (or self-loop) keeps a tail-calling chain at one activation.
    /// Continuation step functions are not counted. `Some(0)` traps on the first
    /// call of a counted function. `None` (the default) emits no counter, so
    /// existing output is unchanged.
    pub call_depth_limit: Option<u32>,

    /// Opt-in instruction budget ("fuel"). Each loop iteration and each entry of a
    /// defined function that has a loop or a call (a leaf is not charged) consumes
    /// one unit from a `u64` on the `Instance`, as does each resume step of a
    /// continuation (once per drive, not per frame); running out raises the `OutOfFuel` trap (typed under `typed_traps`). The `Instance`
    /// gains `set_fuel`, `add_fuel` (saturating) and `fuel`, and starts with
    /// `u64::MAX`. Fuel counts checkpoints, not exact wasm instructions. A
    /// stateless module becomes stateful. `false` (the default) emits nothing, so
    /// existing output is unchanged. See `docs/fuel-design.md`.
    pub fuel: bool,

    /// Opt-in epoch interruption, a wall-clock bound driven by the host. Each loop iteration and each entry of a
    /// defined function that has a loop or a call compares a shared `AtomicU64` (a relaxed load)
    /// to the instance's deadline and raises the `EpochDeadline` trap (typed under
    /// `typed_traps`) once `epoch >= deadline`. The `Instance` gains `epoch()` (the shared
    /// `Arc<AtomicU64>`, for a timer thread), `bump_epoch`, `set_epoch_deadline` and
    /// `epoch_deadline`; the deadline starts at `u64::MAX` (never). A `wasi-threads` thread
    /// shares the counter and copies the deadline, so one bump interrupts all of them.
    /// Independent of [`fuel`](Self::fuel); a stateless module becomes stateful; a module
    /// with stack-switching continuations is checked at every resume step too. `false`
    /// (the default) emits nothing, so existing output is unchanged. See `docs/fuel-design.md`.
    pub epoch: bool,

    /// Raise the traps of the runtime helpers as a typed payload instead of a message
    /// string, so a host can classify a trap by type: `unreachable`, an indirect-call
    /// type mismatch, `call stack exhausted`, the two float-to-integer conversion
    /// traps, integer division/remainder (divide by zero; `MIN / -1` is the
    /// `IntegerOverflow` of `div_s`), and linear-memory and table out-of-bounds
    /// accesses, and on a shared memory a misaligned atomic access
    /// (`UnalignedAtomicAccess`) or an out-of-bounds atomic or plain access
    /// (`OutOfBoundsMemoryAccess`, the same trap as on an unshared memory), and a
    /// `memory.atomic.wait*` on an unshared memory (`AtomicWaitOnUnsharedMemory`),
    /// and the GC traps: a null reference (`NullReference`: `struct`/`array`/`i31`
    /// dereference, `ref.as_non_null`, `throw_ref`, `call_ref`), a failed `ref.cast`
    /// (`CastFailure`) and an out-of-range array access (`OutOfBoundsArrayAccess`;
    /// an overrun of a data/element segment by `array.new_data` and friends is the
    /// memory/table trap), and the
    /// continuation traps (`ConsumedContinuation`: a `resume`, `resume_throw` or
    /// `cont.bind` of a consumed or stale handle; `UnhandledSuspendTag`: a
    /// `suspend`/`switch` no `resume` handles; `ContinuationTableExhausted`: a full
    /// `cont.new` handle table), `OutOfFuel` under [`fuel`](Self::fuel), and `EpochDeadline` under [`epoch`](Self::epoch). The
    /// generated source then defines `Wasm2RsTrap` (only the variants it uses), a
    /// `Send + 'static` enum implementing `Display` (with the message the string
    /// panic carried) and `std::error::Error`, and each of these traps is a
    /// `resume_unwind(Box::new(Wasm2RsTrap::..))` — the mechanism a thrown wasm
    /// exception already uses. Downcast the `catch_unwind` payload to `Wasm2RsTrap`
    /// to recognise one; `try`/`catch_all` do not catch it.
    ///
    /// The source also defines `wasm2rs_catch(f) -> Result<R, Wasm2RsError>`, which
    /// returns such a trap, or a wasm exception nothing caught, as `Err`; see
    /// "Handling traps" in `docs/library-api.md` for what it does not cover.
    ///
    /// Division and the memory/table accesses become explicit checks in place of
    /// Rust's `/` and slice indexing (whose panics carry no typed payload); see
    /// `docs/bounds-check-bench.md` for what that costs. Under [`unsafe_memory`]
    /// the linear-memory accesses stay unchecked (undefined behaviour, as without
    /// this option) while division and table accesses are still typed.
    ///
    /// `resume_unwind` does not run the panic hook, so these traps print nothing to
    /// stderr; report them from the payload instead. Every other trap is still a
    /// string panic; the component glue's canonical-ABI traps are typed by
    /// [`WitOptions::typed_traps`] (set from this option by `transpile_component`) as a
    /// separate `Wasm2RsGlueTrap`. **On by default**; set it to `false` for the
    /// string panics (and the code generated before typed traps were the default).
    ///
    /// [`unsafe_memory`]: TranspileOptions::unsafe_memory
    pub typed_traps: bool,

    /// Split a flattened `loop { match pc { … } }` dispatch whose surviving arm
    /// count exceeds this cap into several sibling *part* functions over a shared
    /// state struct, so a pathologically large flattened function is emitted as
    /// many smaller ones the Rust backend can optimise (and codegen-parallelise)
    /// independently — without changing what it computes. The value caps the arms
    /// per part; `0` (the default) keeps each flattened function whole.
    /// [`ComponentOptions::default`] sets [`DEFAULT_SPLIT_DISPATCH`] instead; a
    /// `ComponentOptions` built with its own `transpile` field gets only what that field says.
    pub split_dispatch: usize,

    /// Move runs of sibling statements of a function body longer than this many lines into
    /// immediately-called closures of about this size, so `rustc` borrow-checks several small
    /// bodies instead of one whose dataflow state grows with locals times basic blocks: a single
    /// 25 000-line function made up 2.3 of the 8.9 GB peak of `rustc` on the Python component.
    /// A run is outlined only when it declares nothing the code after it uses; a branch out of
    /// it, and a `return`, are passed back through the closure's result. Applies to bodies
    /// emitted as nested Rust (not to flattened dispatches, whose arms are already split by
    /// [`split_dispatch`](TranspileOptions::split_dispatch)), and not to functions with tail
    /// calls or a `try`. `0` (the default) emits exactly what it did before. See
    /// `docs/rustc-memory.md`.
    pub outline: usize,

    /// Emit each function of a stateful module as a free function
    /// `fn funcN<H: Imports>(__inst: &mut Instance<H>, ..)` in a `mod` of this many functions
    /// (in a split output, in its chunk file), and keep `Instance::funcN` as a thin `#[inline]`
    /// forwarder. `rustc` puts a method in the codegen unit of its self type, so every method
    /// of `Instance` shares one unit and LLVM runs on one thread; free functions in several
    /// `mod`s get a codegen unit each. A huge module then builds several times faster (see
    /// `docs/rustc-memory.md`), at the price of calls that no longer inline across units.
    /// `0` (the default) emits exactly what it did before; a module without state (whose
    /// functions are free already) is not changed.
    pub cgu: usize,

    /// Emit only the functions reachable from these exported functions, plus the
    /// start function and the entry points the generated code itself calls
    /// (`wasi_thread_start` and the emscripten thread start-up exports).
    /// Everything else is left out, which shortens the generated source and the
    /// Rust build; surviving functions keep their wasm-index names (`func{N}`, followed by
    /// their name under [`func_names`](TranspileOptions::func_names)).
    ///
    /// `None` (the default) emits every function. `Some(vec![])` keeps no export
    /// as a root. A name that is not an exported function is an error. Reading
    /// the table (`call_indirect`, `table.get/copy/init`) from reachable code
    /// keeps every element-segment function.
    pub entry_exports: Option<Vec<String>>,

    /// Function indices (the `N` of `func{N}`) that stay fully optimized; every other defined
    /// function, with the parts of its split dispatch, is emitted with
    /// `#[cfg_attr(wasm2rs_cold_opt, optimize(size))]` so a build that sets that cfg spends
    /// less LLVM time on it. The cfg is unset on stable, and `optimize` is an unstable
    /// attribute: the saving needs a nightly `rustc`, `--cfg wasm2rs_cold_opt` and
    /// `#![feature(optimize_attribute)]` in the crate root, which the generated source does not
    /// add (it may be a module). `None` (the default) emits exactly what it did before; a
    /// listed index that names no function is ignored. See `docs/hot-cold-split.md`.
    pub hot_funcs: Option<Vec<u32>>,

    /// Record which functions run, to collect the [`hot_funcs`](TranspileOptions::hot_funcs)
    /// list without a sampling profiler. Every defined function sets its flag in a module-level
    /// `static` (one relaxed byte store on entry, shared by all instances and threads), and the
    /// generated `pub fn wasm2rs_profile_hot_funcs() -> String` returns the functions that ran
    /// as a `--hot-funcs` file (one function index per line). The host decides when to call it;
    /// a process that ends through `std::process::exit` needs it from an `atexit` hook. Not
    /// combinable with `hot_funcs`, which is the second step of the same workflow. `false` (the
    /// default) emits exactly what it did before. See `docs/hot-cold-split.md`.
    pub profile_funcs: bool,

    /// How many threads generate function bodies. The output is byte-identical
    /// for every value: the per-function pieces are joined in function-index
    /// order. `1` stays on the calling thread; `0` (the default) picks the
    /// available parallelism (at most 8), but only for modules large enough to
    /// repay the threads. Any other value is used as given (capped at the function
    /// count). Worker threads get a large stack of their own, since lowering
    /// recurses on control-flow nesting.
    pub jobs: usize,

    /// Also emit, for every exported (defined) function, a method or free function
    /// named after the export — `pub fn add(&mut self, a0: i32, a1: i32) -> i32`
    /// — that forwards to `func{N}`. The name is the export name made a snake_case
    /// identifier; a clash with a keyword or a generated member appends `_` (a name
    /// starting with a reserved prefix — `wasi_`, `cont_`, `call_ref_t` — gets
    /// `export_` prepended instead), and a
    /// duplicate appends `_{function index}`. The function itself is kept either way (as
    /// `func{N}`, or as `func{N}__{name}` under [`func_names`](TranspileOptions::func_names),
    /// which also moves an export of that shape aside with `export_`). Off by
    /// default, so existing output is unchanged.
    pub named_exports: bool,

    /// Put the `name` section names in the identifiers of the defined functions, so that a
    /// profiler or a backtrace shows them: `func{N}__{name}` instead of `func{N}` (with the
    /// same `_tc` / `_part{k}` suffixes). `N` stays, so names cannot clash. The name is made a
    /// snake_case identifier like an export name and cut to 64 bytes; a function without a
    /// name (or whose name has no ASCII alphanumeric) stays `func{N}`. This renames the
    /// methods a host may call (`inst.func{N}`): use
    /// [`named_exports`](TranspileOptions::named_exports) for stable names. Off by default,
    /// so existing output is unchanged.
    pub func_names: bool,

    /// Name the `Imports` trait methods after the import — `env_log` for
    /// `(import "env" "log" ...)` — instead of its function index (`import0`).
    /// The name is the module (without a `@version` suffix) and field made
    /// snake_case and joined with `_`; a clash with a keyword or another trait
    /// member appends `_`, and a duplicate appends `_{function index}`. Imports
    /// recognised as WASI preview1 stay native and get no trait method. Off by
    /// default, because renaming the methods breaks existing host implementations.
    pub named_imports: bool,

    /// Treat the module's own (defined, non-shared) memory 0 as host-owned, like an
    /// imported memory: the host lends the buffer through `Imports::memory` and
    /// `memory_mut`, so its own methods can read and write guest memory. Active
    /// data segments are written into that buffer when the instance is built, and
    /// `memory.grow` resizes it. The host must lend at least the declared minimum
    /// number of pages. Needed to implement imports that take pointers into linear
    /// memory (the lowered functions of a WASI preview2 component). No effect on a
    /// shared memory, a module that already imports its memory, or one without
    /// memory. Off by default, since it adds `Imports` methods the host must implement.
    pub import_memory: bool,

    /// Let the host call back into the guest while an import runs. Every `Imports`
    /// method then takes the `Instance` as its second parameter (`g: &mut
    /// Instance<Self>`): the host can call guest functions (`g.func{N}(..)`, for
    /// example a canonical-ABI `cabi_realloc`) and read or write guest memory
    /// (`g.memory()`), so no host-owned memory is needed. The host is lent out for
    /// the duration of the call, so a guest function reached from inside an import
    /// that calls an import again traps ("re-entrant import call"). Not combinable
    /// with `import_memory`, an imported memory, table or global, or the native
    /// `wasi::thread-spawn`. Has no effect on a module without a host function
    /// import. Off by default, since it changes every `Imports` method signature.
    pub reentrant_imports: bool,
}

/// Whether [`TranspileOptions::typed_traps`] and [`WitOptions::typed_traps`] are on by
/// default. The one place the default lives: both `Default` impls read it, and the CLI
/// through `TranspileOptions::default`.
pub(crate) const DEFAULT_TYPED_TRAPS: bool = true;

impl Default for TranspileOptions {
    fn default() -> Self {
        Self {
            unsafe_memory: false,
            simd_intrinsics: false,
            call_depth_limit: None,
            fuel: false,
            epoch: false,
            typed_traps: DEFAULT_TYPED_TRAPS,
            split_dispatch: 0,
            outline: 0,
            cgu: 0,
            entry_exports: None,
            hot_funcs: None,
            profile_funcs: false,
            jobs: 0,
            named_exports: false,
            func_names: false,
            named_imports: false,
            import_memory: false,
            reentrant_imports: false,
        }
    }
}

impl TranspileOptions {
    /// Set [`TranspileOptions::unsafe_memory`].
    #[must_use]
    pub fn with_unsafe_memory(mut self, unsafe_memory: bool) -> Self {
        self.unsafe_memory = unsafe_memory;
        self
    }

    /// Set [`TranspileOptions::typed_traps`].
    #[must_use]
    pub fn with_typed_traps(mut self, typed_traps: bool) -> Self {
        self.typed_traps = typed_traps;
        self
    }

    /// Set [`TranspileOptions::simd_intrinsics`].
    #[must_use]
    pub fn with_simd_intrinsics(mut self, simd_intrinsics: bool) -> Self {
        self.simd_intrinsics = simd_intrinsics;
        self
    }

    /// Set [`TranspileOptions::call_depth_limit`].
    #[must_use]
    pub fn with_call_depth_limit(mut self, call_depth_limit: Option<u32>) -> Self {
        self.call_depth_limit = call_depth_limit;
        self
    }

    /// Set [`TranspileOptions::fuel`].
    #[must_use]
    pub fn with_fuel(mut self, fuel: bool) -> Self {
        self.fuel = fuel;
        self
    }

    /// Set [`TranspileOptions::epoch`].
    #[must_use]
    pub fn with_epoch(mut self, epoch: bool) -> Self {
        self.epoch = epoch;
        self
    }

    /// Set [`TranspileOptions::cgu`].
    #[must_use]
    pub fn with_cgu(mut self, cgu: usize) -> Self {
        self.cgu = cgu;
        self
    }

    /// Set [`TranspileOptions::outline`].
    #[must_use]
    pub fn with_outline(mut self, outline: usize) -> Self {
        self.outline = outline;
        self
    }

    /// Set [`TranspileOptions::split_dispatch`].
    #[must_use]
    pub fn with_split_dispatch(mut self, split_dispatch: usize) -> Self {
        self.split_dispatch = split_dispatch;
        self
    }

    /// Set [`TranspileOptions::hot_funcs`].
    #[must_use]
    pub fn with_hot_funcs(mut self, hot_funcs: Option<Vec<u32>>) -> Self {
        self.hot_funcs = hot_funcs;
        self
    }

    /// Set [`TranspileOptions::profile_funcs`].
    #[must_use]
    pub fn with_profile_funcs(mut self, profile_funcs: bool) -> Self {
        self.profile_funcs = profile_funcs;
        self
    }

    /// Set [`TranspileOptions::entry_exports`].
    #[must_use]
    pub fn with_entry_exports(mut self, entry_exports: Option<Vec<String>>) -> Self {
        self.entry_exports = entry_exports;
        self
    }

    /// Set [`TranspileOptions::jobs`].
    #[must_use]
    pub fn with_jobs(mut self, jobs: usize) -> Self {
        self.jobs = jobs;
        self
    }

    /// Set [`TranspileOptions::func_names`].
    #[must_use]
    pub fn with_func_names(mut self, func_names: bool) -> Self {
        self.func_names = func_names;
        self
    }

    /// Set [`TranspileOptions::named_exports`].
    #[must_use]
    pub fn with_named_exports(mut self, named_exports: bool) -> Self {
        self.named_exports = named_exports;
        self
    }

    /// Set [`TranspileOptions::named_imports`].
    #[must_use]
    pub fn with_named_imports(mut self, named_imports: bool) -> Self {
        self.named_imports = named_imports;
        self
    }

    /// Set [`TranspileOptions::import_memory`].
    #[must_use]
    pub fn with_import_memory(mut self, import_memory: bool) -> Self {
        self.import_memory = import_memory;
        self
    }

    /// Set [`TranspileOptions::reentrant_imports`].
    #[must_use]
    pub fn with_reentrant_imports(mut self, reentrant_imports: bool) -> Self {
        self.reentrant_imports = reentrant_imports;
        self
    }
}

/// The recommended `Cargo.toml` for a split crate, named `package_name`.
///
/// A split module is emitted as a bare `lib.rs` root plus `funcs_{n}.rs` chunks
/// with no build settings of their own, so a consumer who just runs `cargo
/// build --release` would compile at Cargo's defaults and get an inflated
/// binary. This manifest supplies a size-optimized-but-still-fast
/// `[profile.release]`: `opt-level = 3` preserves the flattened-dispatch speed,
/// while thin LTO, a single codegen unit and `strip` shrink the release binary
/// without trading away speed. `[profile.dev]` sets `debug = 0` because a plain
/// `cargo build` defaults to full debuginfo, which on a very large crate drives
/// rustc to SIGBUS / ~12 GB; `[profile.release]` pins the same value so an
/// inherited override cannot reintroduce it. Panics deliberately keep unwinding (no
/// `panic = "abort"`): Wasm exception handling (including exceptions injected
/// by `resume_throw`) is lowered to `catch_unwind`, and hosts contain traps the
/// same way, which an abort profile would turn into a process abort.
/// The `[lib] path` points at the crate-root `lib.rs` this tool writes
/// (not Cargo's default `src/lib.rs`), and the generated code depends only on
/// `std`, so there is no `[dependencies]` section.
#[must_use]
pub fn cargo_manifest(package_name: &str) -> String {
    format!(
        "[package]\n\
         name = \"{package_name}\"\n\
         version = \"0.1.0\"\n\
         edition = \"2024\"\n\
         \n\
         [lib]\n\
         path = \"lib.rs\"\n\
         \n\
         [profile.release]\n\
         opt-level = 3\n\
         lto = \"thin\"\n\
         codegen-units = 1\n\
         strip = true\n\
         debug = 0\n\
         \n\
         [profile.dev]\n\
         debug = 0\n"
    )
}

/// One core module of [`transpile_linked_modules`]: its binary, what provides each of its imports
/// and which of its function exports the linked module keeps (`(its name, the linked name)`).
/// Not a stable API: it exists so the spec harness can replay `.wast` files that share tables
/// and exception tags between modules (see `tests/spec/README.md`).
#[doc(hidden)]
pub struct LinkedModule<'a> {
    pub wasm: &'a [u8],
    pub sources: link::ImportSources,
    pub carried: Vec<(String, String)>,
}

#[doc(hidden)]
pub use link::{ImportSources as LinkImportSources, Source as LinkSource};

/// Link core modules (the first is the main one, see `link.rs`) into one and transpile it.
/// Returns the Rust source and the function exports of the linked module (the main module's and
/// the carried ones) with their function indices. Not a stable API, see [`LinkedModule`].
#[doc(hidden)]
pub fn transpile_linked_modules(
    modules: &[LinkedModule<'_>],
    opts: &TranspileOptions,
) -> Result<(String, Vec<(String, u32)>), TranspileError> {
    let modules = modules
        .iter()
        .map(|m| {
            Ok(link::LinkModule {
                ir: parse::parse_module(m.wasm, opts)?,
                sources: m.sources.clone(),
                carried: m.carried.clone(),
            })
        })
        .collect::<Result<Vec<_>, TranspileError>>()?;
    let rewritten = link::rewrite_bodies(&modules)?;
    let ir = link::link(modules, &rewritten)?;
    let exports = ir
        .exports
        .iter()
        .map(|e| (e.name.clone(), e.func_index))
        .collect();
    Ok((transpile_ir_with_host_imports(ir, opts)?.0, exports))
}

/// Refuse a WebAssembly component: only core modules are transpiled. Without this
/// the parser would descend into a component's nested modules and emit code for
/// one of them as if it were the whole program.
pub(crate) fn reject_component(encoding: wasmparser::Encoding) -> Result<(), TranspileError> {
    match encoding {
        wasmparser::Encoding::Module => Ok(()),
        wasmparser::Encoding::Component => Err(TranspileError::InvalidInput(
            "WebAssembly components are not supported here; give wasm2rs a core module \
             (for example extract it with `wasm2rs --extract-core`), or transpile the \
             component itself with `wasm2rs --component` (library: `transpile_component`)"
                .into(),
        )),
    }
}

/// Transpile a wasm binary into a single Rust source string.
///
/// Convenience wrapper over [`transpile_split`] with [`SplitOptions::single_file`];
/// use `transpile_split` when a module is large enough that one file is
/// impractical to compile.
pub fn transpile(wasm: &[u8]) -> Result<String, TranspileError> {
    Transpiler::default().transpile(wasm)
}

/// Transpile a wasm binary, handing each generated [`SourceFile`] to `sink` as
/// soon as it is complete and then dropping it, so the peak memory stays around
/// one file's worth rather than the whole program.
///
/// With [`SplitOptions::single_file`] (or a `funcs_per_file` at least the
/// function count) exactly one `lib.rs` is emitted, identical to [`transpile`].
/// Otherwise the module is split into a `lib.rs` root plus `funcs_{n}.rs` chunk
/// files that together form one Rust crate.
pub fn transpile_split<F>(wasm: &[u8], opts: &SplitOptions, sink: F) -> Result<(), TranspileError>
where
    F: FnMut(SourceFile) -> Result<(), TranspileError>,
{
    Transpiler::default()
        .with_split(opts.clone())
        .run(wasm, text_sink(sink))
}

/// Transpile a wasm binary with explicit [`TranspileOptions`] into a single Rust
/// source string — like [`transpile`], but able to opt into codegen options such
/// as [`TranspileOptions::unsafe_memory`].
pub fn transpile_with_options(
    wasm: &[u8],
    opts: &TranspileOptions,
) -> Result<String, TranspileError> {
    Transpiler::new(opts.clone()).transpile(wasm)
}

/// [`transpile_with_options`] that also returns the function imports of the module that its
/// `Imports` trait declares (the ones that are not natively implemented WASI functions), with
/// the method name each got. `topts.named_imports` must be on.
pub(crate) fn transpile_with_host_imports(
    wasm: &[u8],
    topts: &TranspileOptions,
) -> Result<(String, Vec<wit::CoreImport>), TranspileError> {
    transpile_ir_with_host_imports(parse::parse_module(wasm, topts)?, topts)
}

/// [`transpile_with_host_imports`] for a module that is already parsed (or linked).
pub(crate) fn transpile_ir_with_host_imports(
    ir: parse::ModuleIr<'_>,
    topts: &TranspileOptions,
) -> Result<(String, Vec<wit::CoreImport>), TranspileError> {
    let single = SplitOptions::single_file();
    let mut code = None;
    let mut imports = Vec::new();
    generate_from_ir(ir, topts, |parts| {
        imports = host_core_imports(parts);
        codegen::generate_module_split(
            parts,
            single.funcs_per_file,
            single.max_bytes_per_file,
            false,
            &mut |file| {
                if let FileContent::Text(text) = file.content {
                    code = Some(text);
                }
                Ok(())
            },
        )
    })?;
    let code = code.ok_or_else(|| TranspileError::Internal("no source emitted".into()))?;
    Ok((code, imports))
}

/// Split-transpile an already parsed (or linked) module, appending the text `glue` builds to
/// the root file (`lib.rs`, always emitted last), so the module is never joined with its glue
/// in memory. `glue` gets the module's host imports and whether it declares an `Imports` trait.
pub(crate) fn transpile_ir_split_with_glue<F>(
    ir: parse::ModuleIr<'_>,
    topts: &TranspileOptions,
    split: &SplitOptions,
    data_files: bool,
    external_types: Option<&str>,
    glue: impl FnOnce(Vec<wit::CoreImport>, bool) -> Result<String, TranspileError>,
    mut sink: F,
) -> Result<(), TranspileError>
where
    F: FnMut(OutputFile) -> Result<(), TranspileError>,
{
    generate_from_ir(ir, topts, |parts| {
        let imports = host_core_imports(parts);
        let glue = glue(imports, codegen::needs_host_trait(parts))?;
        codegen::generate_module_split(
            parts,
            split.funcs_per_file,
            split.max_bytes_per_file,
            data_files,
            &mut |mut file| {
                if file.name == "lib.rs"
                    && let FileContent::Text(code) = &mut file.content
                {
                    wit::report_typed_traps_in_spawn(code, &glue, external_types)?;
                    code.push('\n');
                    code.push_str(&glue);
                }
                sink(file)
            },
        )
    })
}

fn host_core_imports(parts: &codegen::ModuleParts<'_>) -> Vec<wit::CoreImport> {
    parts
        .imports
        .iter()
        .chain(parts.tail_imports)
        .filter(|im| im.is_host())
        .filter_map(|im| {
            Some(wit::CoreImport {
                module: im.module.clone(),
                field: im.field.clone(),
                ident: im.ident.clone()?,
                realloc: None,
            })
        })
        .collect()
}

/// Transpile a wasm binary into a single Rust source, returned in three
/// consecutive pieces instead of one joined string.
///
/// The concatenation of the pieces is byte-identical to
/// [`transpile_with_options`]; writing them one after another (see
/// [`SourcePieces::write_to`]) avoids copying the bulk of a large output into a
/// second contiguous buffer.
pub fn transpile_pieces_with_options(
    wasm: &[u8],
    opts: &TranspileOptions,
) -> Result<SourcePieces, TranspileError> {
    Transpiler::new(opts.clone()).transpile_pieces(wasm)
}

/// Split-transpile a wasm binary with explicit [`TranspileOptions`], handing each
/// [`SourceFile`] to `sink` as it completes (see [`transpile_split`]). Use this
/// when a large module needs both file splitting and codegen options.
pub fn transpile_split_with_options<F>(
    wasm: &[u8],
    split: &SplitOptions,
    opts: &TranspileOptions,
    sink: F,
) -> Result<(), TranspileError>
where
    F: FnMut(SourceFile) -> Result<(), TranspileError>,
{
    Transpiler::new(opts.clone())
        .with_split(split.clone())
        .run(wasm, text_sink(sink))
}

/// [`transpile_split`] that also moves the bytes of each large data segment (4 KiB or more)
/// into a `data_{n}.bin` side file, which `lib.rs` pulls in with `include_bytes!`.
///
/// The side files must be written next to `lib.rs` (the path is relative to it). `rustc`
/// parses the bytes as a raw file instead of a huge string literal, so a data-heavy module
/// compiles faster and its sources stay small. Smaller segments stay inline, and the
/// behaviour of the module is identical to [`transpile_split`]'s.
pub fn transpile_split_files<F>(
    wasm: &[u8],
    opts: &SplitOptions,
    sink: F,
) -> Result<(), TranspileError>
where
    F: FnMut(OutputFile) -> Result<(), TranspileError>,
{
    Transpiler::default()
        .with_split(opts.clone())
        .with_data_files(true)
        .run(wasm, sink)
}

/// [`transpile_split_files`] with explicit [`TranspileOptions`].
pub fn transpile_split_files_with_options<F>(
    wasm: &[u8],
    split: &SplitOptions,
    opts: &TranspileOptions,
    sink: F,
) -> Result<(), TranspileError>
where
    F: FnMut(OutputFile) -> Result<(), TranspileError>,
{
    Transpiler::new(opts.clone())
        .with_split(split.clone())
        .with_data_files(true)
        .run(wasm, sink)
}

/// Adapt a sink of source files to the file-generic one: the inline (no side files)
/// generator only ever emits text.
pub(crate) fn text_sink<F>(mut sink: F) -> impl FnMut(OutputFile) -> Result<(), TranspileError>
where
    F: FnMut(SourceFile) -> Result<(), TranspileError>,
{
    move |file| match file.content {
        FileContent::Text(code) => sink(SourceFile {
            name: file.name,
            code,
        }),
        FileContent::Bytes(_) => Err(TranspileError::Internal(
            "a side file was emitted without side files enabled".into(),
        )),
    }
}

/// Reject option combinations the module contradicts, and report whether
/// `reentrant_imports` takes effect.
///
/// The instance is handed to each host call only when there is a host function
/// import to hand it to; the host is lent out of `imports`, so nothing else may
/// read the host while it runs. These checks need the parsed module (an imported
/// memory only exists once the module is read), so they run right after parsing
/// and before any function body is generated.
fn resolve_reentrant_imports(
    topts: &TranspileOptions,
    ir: &parse::ModuleIr<'_>,
) -> Result<bool, TranspileError> {
    let reentrant_imports = topts.reentrant_imports
        && ir
            .imports
            .iter()
            .chain(&ir.tail_imports)
            .any(codegen::ImportInfo::is_host);
    if reentrant_imports {
        let host_owned = ir.memories.iter().any(|m| m.imported)
            || ir.table.as_ref().is_some_and(|t| t.imported)
            || !ir.imported_globals.is_empty();
        if host_owned {
            return Err(TranspileError::InvalidOptions(
                "reentrant_imports with an imported memory, table or global".into(),
            ));
        }
        if ir
            .imports
            .iter()
            .any(|im| im.wasi.is_some_and(codegen::WasiFn::spawns_threads))
        {
            return Err(TranspileError::InvalidOptions(
                "reentrant_imports with wasi thread-spawn".into(),
            ));
        }
    }
    Ok(reentrant_imports)
}

/// Parse `wasm`, then hand the resolved module to `generate`.
fn transpile_impl<R>(
    wasm: &[u8],
    topts: &TranspileOptions,
    generate: impl FnOnce(&codegen::ModuleParts<'_>) -> Result<R, TranspileError>,
) -> Result<R, TranspileError> {
    generate_from_ir(parse::parse_module(wasm, topts)?, topts, generate)
}

/// Hand an already parsed (or linked) module to `generate`.
fn generate_from_ir<R>(
    mut ir: parse::ModuleIr<'_>,
    topts: &TranspileOptions,
    generate: impl FnOnce(&codegen::ModuleParts<'_>) -> Result<R, TranspileError>,
) -> Result<R, TranspileError> {
    if topts.named_imports {
        // Tail imports follow the defined functions in the function index space.
        let tail_base = ir.imports.len().saturating_add(ir.bodies.len());
        let mut hosted: Vec<(u32, &mut codegen::ImportInfo)> = ir
            .imports
            .iter_mut()
            .enumerate()
            .chain(
                ir.tail_imports
                    .iter_mut()
                    .enumerate()
                    .map(|(k, im)| (tail_base.saturating_add(k), im)),
            )
            .filter(|(_, im)| im.is_host())
            .filter_map(|(i, im)| Some((u32::try_from(i).ok()?, im)))
            .collect();
        let names = codegen::assign_import_names(
            hosted
                .iter()
                .map(|(i, im)| (im.module.as_str(), im.field.as_str(), *i)),
        );
        for ((_, im), name) in hosted.iter_mut().zip(names) {
            im.ident = Some(name);
        }
    }

    let reentrant_imports = resolve_reentrant_imports(topts, &ir)?;

    let funcs = ir.func_inputs()?;
    let live = match &topts.entry_exports {
        Some(entries) => timing::time("live_functions", || {
            codegen::live_functions(
                &codegen::ReachInput {
                    funcs: &funcs,
                    imports: &ir.imports,
                    exports: &ir.exports,
                    elements: &ir.elements,
                    global_funcs: &ir.global_funcs,
                    start: ir.start,
                },
                entries,
            )
        })?,
        None => vec![true; funcs.len()],
    };

    let parts = codegen::ModuleParts {
        imports: &ir.imports,
        tail_imports: &ir.tail_imports,
        imported_globals: &ir.imported_globals,
        funcs: &funcs,
        live: &live,
        types: &ir.type_sigs,
        type_kinds: ir.type_kinds(),
        type_rel: &ir.type_rel,
        globals: &ir.globals,
        memories: &ir.memories,
        data: &ir.data,
        table: ir.table.as_ref(),
        extra_tables: &ir.extra_tables,
        elements: &ir.elements,
        segment_ends: &ir.segment_ends,
        global_funcs: &ir.global_funcs,
        tags: &ir.tags,
        exports: &ir.exports,
        global_exports: &ir.global_exports,
        start: ir.start,
        func_names: &ir.func_names,
        opts: topts,
        reentrant_imports,
    };
    generate(&parts)
}

#[cfg(test)]
mod error_tests {
    use super::*;
    use std::error::Error;

    fn unsupported(func_idx: Option<usize>, offset: Option<u64>) -> TranspileError {
        TranspileError::Unsupported(UnsupportedInfo {
            feature: "thing".to_string(),
            func_idx,
            offset,
        })
    }

    #[test]
    fn unsupported_display_appends_whatever_location_is_known() {
        let shown = |f, o| unsupported(f, o).to_string();
        assert_eq!(shown(None, None), "unsupported: thing");
        assert_eq!(shown(Some(3), None), "unsupported: thing (function 3)");
        assert_eq!(
            shown(None, Some(0x1a)),
            "unsupported: thing (wasm offset 0x1a)"
        );
        assert_eq!(
            shown(Some(3), Some(0x1a)),
            "unsupported: thing (function 3, wasm offset 0x1a)"
        );
    }

    #[test]
    fn in_function_does_not_repeat_its_own_index() {
        let wrap = |index, inner| TranspileError::InFunction {
            index,
            source: Box::new(inner),
        };
        assert_eq!(
            wrap(3, unsupported(Some(3), Some(0x1a))).to_string(),
            "in function 3: unsupported: thing (wasm offset 0x1a)"
        );
        // A different index in the inner error is information the prefix lacks.
        assert_eq!(
            wrap(4, unsupported(Some(3), None)).to_string(),
            "in function 4: unsupported: thing (function 3)"
        );
        assert_eq!(
            wrap(4, TranspileError::StackUnderflow).to_string(),
            "in function 4: operand stack underflow"
        );
    }

    #[test]
    fn the_first_recorded_location_wins() {
        let err = unsupported(None, None)
            .at_offset(5)
            .in_func(1)
            .at_offset(9)
            .in_func(2);
        assert_eq!(
            err.to_string(),
            "unsupported: thing (function 1, wasm offset 0x5)"
        );
        // Other kinds pass through untouched.
        assert!(matches!(
            TranspileError::StackUnderflow.at_offset(1).in_func(1),
            TranspileError::StackUnderflow
        ));
    }

    #[test]
    fn source_chains_through_in_function_to_the_parse_error() {
        let parse = wasmparser::Parser::new(0)
            .parse(b"not wasm", true)
            .map(|_| ())
            .unwrap_err();
        let err = TranspileError::InFunction {
            index: 3,
            source: Box::new(TranspileError::Parse(parse)),
        };
        let inner = err.source().expect("InFunction exposes its cause");
        assert!(inner.to_string().starts_with("failed to parse wasm"));
        let root = inner.source().expect("Parse exposes the parser error");
        assert!(root.source().is_none());
        assert!(matches!(err.root(), TranspileError::Parse(_)));
    }

    #[test]
    fn source_is_none_for_leaf_errors() {
        assert!(TranspileError::StackUnderflow.source().is_none());
        assert!(TranspileError::Internal("x".into()).source().is_none());
    }

    #[test]
    fn into_string_is_head_body_tail_in_order() {
        let pieces = SourcePieces {
            head: "ab".into(),
            body: "cde".into(),
            tail: "f".into(),
        };
        assert_eq!(pieces.into_string(), "abcdef");
        // A body shorter than the tail must not underflow the reserved size.
        let pieces = SourcePieces {
            head: String::new(),
            body: "c".into(),
            tail: "def".into(),
        };
        assert_eq!(pieces.into_string(), "cdef");
    }

    #[test]
    fn into_string_reserves_body_and_tail_in_one_growth() {
        // The head's buffer holds one byte, so the 9 + 1 more must come from the single
        // reserve: sized by the sum it ends exactly full, sized by anything smaller it
        // regrows when the tail is pushed.
        let pieces = SourcePieces {
            head: String::from("a"),
            body: "bcdefghij".into(),
            tail: "k".into(),
        };
        let out = pieces.into_string();
        assert_eq!(out, "abcdefghijk");
        assert_eq!(out.capacity(), out.len());
    }

    #[test]
    fn text_sink_forwards_text_and_refuses_a_side_file() {
        let mut seen = Vec::new();
        let mut sink = text_sink(|f: SourceFile| {
            seen.push((f.name, f.code));
            Ok(())
        });
        sink(OutputFile {
            name: "lib.rs".into(),
            content: FileContent::Text("code".into()),
        })
        .unwrap();
        let err = sink(OutputFile {
            name: "data.bin".into(),
            content: FileContent::Bytes(vec![1, 2]),
        })
        .unwrap_err();
        assert!(
            matches!(&err, TranspileError::Internal(m) if m.contains("side file")),
            "{err:?}"
        );
        drop(sink);
        // The refused file never reached the inner sink.
        assert_eq!(seen, [("lib.rs".to_string(), "code".to_string())]);
    }

    #[test]
    fn root_unwraps_nested_in_function_contexts() {
        let err = TranspileError::InFunction {
            index: 1,
            source: Box::new(TranspileError::InFunction {
                index: 2,
                source: Box::new(TranspileError::StackUnderflow),
            }),
        };
        assert!(matches!(err.root(), TranspileError::StackUnderflow));
    }
}
