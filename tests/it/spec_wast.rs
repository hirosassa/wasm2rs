//! Spec-testsuite (`.wast`) harness.
//!
//! Each `module` directive becomes one `mod gN` of a single generated Rust program per
//! `.wast` file (one `rustc` run): the module is transpiled, and its instance is built and
//! driven by `main`, which runs the directives in `.wast` order as `seg{K}` calls
//! (so `register`ed modules can share state). Directives the harness cannot express yet
//! are skipped *explicitly* and reported, never dropped.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use wasmparser::Operator;
use wast::core::{NanPattern, V128Pattern, WastArgCore, WastRetCore};
use wast::parser::{self, ParseBuffer};
use wast::{QuoteWat, Wast, WastArg, WastDirective, WastExecute, WastInvoke, WastRet};

use crate::common;

mod link;
mod linked;
mod skips;
use link::{Export, ImportCursor, Links};

/// What a `.wast` run did: how many assertions were executed and which
/// directives were skipped (each with the reason).
#[derive(Debug, Default)]
struct Report {
    executed: usize,
    skipped: Vec<String>,
}

impl Report {
    fn skip(&mut self, kind: &str, reason: impl std::fmt::Display) {
        self.skipped.push(format!("{kind}: {reason}"));
    }
}

/// One module of the `.wast` file, transpiled as `mod g{N}` of the generated program.
struct Group {
    wasm: Vec<u8>,
    /// Stateful modules (memory, globals, ...) are an `Instance`; stateless
    /// ones are plain free functions.
    stateful: bool,
    /// The expression building the instance (`None` for a stateless module), written
    /// for `main`, so it names the module's items with its `mod` prefix.
    ctor: Option<String>,
    /// The `Instance` type as written inside the module's `mod`.
    instance_ty: &'static str,
    funcs: HashMap<String, u32>,
    exports: HashMap<String, Export>,
    /// Signature of every function, to check an import against it.
    func_sigs: Vec<String>,
    /// How many functions are imports (an exported one has no `func{N}`).
    func_imports: u32,
    /// The module defines or imports a tag.
    has_tags: bool,
    /// Helpers (`expect_trap`, the `Host`, ...) every segment of the module may use.
    prelude: String,
    /// Accessors other modules call to reach this module's private state, added as
    /// other modules import it.
    bridges: BTreeMap<String, String>,
    /// `<file>.wast:<line>` of the `module` directive, named in the output when
    /// an assertion in this module fails.
    location: String,
    /// For `(assert_trap (module ..))`: the context and `trap_needles` its instantiation
    /// must trap with. Such a group is never the current module and cannot be registered.
    trap: Option<(String, String)>,
    /// A state-changing call was skipped: the module's later assertions would see
    /// stale state, so they are skipped too.
    tainted: bool,
    /// Groups whose exports this module imports: their state is shared, so a skipped call
    /// on one of them taints this module too.
    imports_from: Vec<usize>,
    /// The groups (by import module name) that provided this module's imports when it was
    /// defined; a link of this module takes them along (see `linked`).
    providers: HashMap<String, usize>,
    /// The modules linked into this group's instance, in order (a carrier group only).
    members: Vec<linked::Member>,
    /// The generated code of a carrier group, in place of transpiling `wasm`.
    linked_code: Option<String>,
    /// A module of a carrier group: its calls run on the carrier's instance, as member
    /// `.1`, and `funcs` already holds the linked function indices.
    alias_of: Option<(usize, usize)>,
    /// The exports whose call may change state (see `linked::mutating_exports`).
    mutating: std::collections::HashSet<String>,
    /// A call that may have changed state ran on this module's instance.
    dirty: bool,
}

/// Emitted at the top of every generated `main`: runs `f`, asserts that it traps
/// (panics) and, when `needles` is non-empty, that the panic message contains one
/// of them. The expected panic is silenced while it runs.
const TRAP_HELPER: &str = "#[allow(dead_code)]
pub fn expect_trap<R>(ctx: &str, needles: &[&str], f: impl FnOnce() -> R) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    let payload = match r {
        Err(payload) => payload,
        Ok(_) => panic!(\"expected a trap ({})\", ctx),
    };
    // A typed trap (`typed_traps`) is a `Wasm2RsTrap`, checked before the string forms.
    let msg = typed_trap_message(&*payload)
        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    assert!(
        needles.is_empty() || needles.iter().any(|n| msg.contains(n)),
        \"trap {:?} is not one of {:?} ({})\",
        msg,
        needles,
        ctx
    );
}

#[allow(dead_code)]
fn expect_exception<R>(ctx: &str, f: impl FnOnce() -> R) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    let payload = match r {
        Err(payload) => payload,
        Ok(_) => panic!(\"expected an uncaught exception ({})\", ctx),
    };
    // A trap panics with a message (or a `Wasm2RsTrap`); a thrown exception panics
    // with its own payload.
    assert!(
        typed_trap_message(&*payload).is_none()
            && payload.downcast_ref::<&str>().is_none()
            && payload.downcast_ref::<String>().is_none(),
        \"expected an uncaught exception, got a trap ({})\",
        ctx
    );
}
";

/// Emitted after [`TRAP_HELPER`] for an untyped module, or one that defines no
/// `Wasm2RsTrap`: no payload is a typed trap.
const NO_TYPED_TRAP: &str = "#[allow(dead_code)]
fn typed_trap_message(_: &(dyn std::any::Any + Send)) -> Option<String> { None }
";

/// Emitted after [`TRAP_HELPER`] when the generated module defines `Wasm2RsTrap`:
/// the `Display` message of a typed trap payload.
const TYPED_TRAP: &str = "#[allow(dead_code)]
fn typed_trap_message(p: &(dyn std::any::Any + Send)) -> Option<String> {
    p.downcast_ref::<Wasm2RsTrap>().map(|t| t.to_string())
}
";

thread_local! {
    /// Whether the spec modules replayed on this thread are transpiled with
    /// `typed_traps` (each test runs on its own thread).
    static TYPED_TRAPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Likewise for `simd_intrinsics` (NEON/SSE2 instead of the scalar lane loops).
    static SIMD_INTRINSICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Emitted after [`TRAP_HELPER`]: whether a reference result is null, for the
/// result types the harness cannot name (`u32` handles, and the managed `GcRef`
/// when the generated module defines it).
const NULL_REF_HELPER: &str = "#[allow(dead_code)]
trait NullRef { fn is_null_ref(&self) -> bool; }
impl NullRef for u32 { fn is_null_ref(&self) -> bool { *self == u32::MAX } }
";

/// Emitted when the generated module defines `GcRef`: what a `(ref.struct)`,
/// `(ref.array)`, `(ref.i31)`, `(ref.eq)` or `(ref.any)` expectation accepts. A
/// managed object records its type index, so struct and array are told apart by
/// the module's own type section.
fn gc_kind_helper(struct_types: &[usize], array_types: &[usize]) -> String {
    format!(
        "#[allow(dead_code)]
struct GcKind;
#[allow(dead_code)]
impl GcKind {{
    const STRUCTS: &'static [usize] = &{struct_types:?};
    const ARRAYS: &'static [usize] = &{array_types:?};
    fn is_i31(r: &GcRef) -> bool {{ matches!(r, GcRef::I31(_)) }}
    fn is_struct(r: &GcRef) -> bool {{ matches!(r, GcRef::Obj {{ ty, .. }} if Self::STRUCTS.contains(&(*ty as usize))) }}
    fn is_array(r: &GcRef) -> bool {{ matches!(r, GcRef::Obj {{ ty, .. }} if Self::ARRAYS.contains(&(*ty as usize))) }}
    fn is_eq(r: &GcRef) -> bool {{ Self::is_i31(r) || Self::is_struct(r) || Self::is_array(r) }}
    fn is_any(r: &GcRef) -> bool {{ Self::is_eq(r) || matches!(r, GcRef::Host(_)) }}
}}
"
    )
}

/// Substrings of the generated code's panic message that correspond to a spec
/// trap message. Rust's own panics cover division and out-of-range memory, and
/// an out-of-range or null `call_indirect` slot reports a type mismatch, so those
/// are accepted. An unmapped message is only required to trap.
fn trap_needles(spec_message: &str) -> &'static [&'static str] {
    match spec_message {
        "integer divide by zero" => &["divide by zero", "divisor of zero"],
        "integer overflow" => &["overflow"],
        "invalid conversion to integer" => &["invalid conversion to integer"],
        "unreachable" => &["unreachable"],
        "call stack exhausted" => &["call stack exhausted"],
        // An overflowing `offset + len` bulk range panics in the index arithmetic.
        "out of bounds memory access" => &[
            "out of range for slice",
            "out of bounds",
            "add with overflow",
        ],
        "indirect call type mismatch" => &["indirect call type mismatch"],
        "undefined element" | "uninitialized element" => {
            &["indirect call type mismatch", "out of bounds"]
        }
        _ => &[],
    }
}

fn export_funcs(wasm: &[u8]) -> HashMap<String, u32> {
    let mut funcs = HashMap::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        if let wasmparser::Payload::ExportSection(reader) = payload.expect("valid wasm") {
            for export in reader {
                let export = export.expect("valid export");
                if export.kind == wasmparser::ExternalKind::Func {
                    funcs.insert(export.name.to_string(), export.index);
                }
            }
        }
    }
    funcs
}

/// The leading identifier of a value's `Debug` form, lowercased (`V128(..)` ->
/// `v128`): a short, stable label for a skip reason.
fn variant_name(value: &impl std::fmt::Debug) -> String {
    format!("{value:?}")
        .split(|c: char| !c.is_alphanumeric())
        .find(|part| !part.is_empty() && *part != "Core")
        .unwrap_or("value")
        .to_lowercase()
}

/// Whether a heap type is `func` or `extern`, the two reference types lowered to
/// a plain `u32` handle (a GC reference is a different Rust type).
fn is_func_or_extern(ty: &wast::core::HeapType<'_>) -> bool {
    use wast::core::AbstractHeapType;
    matches!(
        ty,
        wast::core::HeapType::Abstract {
            ty: AbstractHeapType::Func | AbstractHeapType::Extern,
            shared: false
        }
    )
}

/// Whether a heap type is an abstract one of the `any` hierarchy, whose references
/// are the managed `GcRef`. A concrete type index may name a function type, so it
/// is not one of them.
fn is_managed_gc(ty: &wast::core::HeapType<'_>) -> bool {
    use wast::core::AbstractHeapType::{Any, Array, Eq, I31, None, Struct};
    matches!(
        ty,
        wast::core::HeapType::Abstract {
            ty: Any | Eq | I31 | Struct | Array | None,
            shared: false
        }
    )
}

/// Rust expression for a core argument value.
fn arg_expr(arg: &WastArg<'_>) -> Result<String, String> {
    match arg {
        WastArg::Core(WastArgCore::I32(v)) => Ok(format!("{v}i32")),
        WastArg::Core(WastArgCore::I64(v)) => Ok(format!("{v}i64")),
        WastArg::Core(WastArgCore::F32(v)) => Ok(format!("f32::from_bits({}u32)", v.bits)),
        WastArg::Core(WastArgCore::F64(v)) => Ok(format!("f64::from_bits({}u64)", v.bits)),
        // A `funcref`/`externref` is a `u32` handle and `u32::MAX` is null.
        WastArg::Core(WastArgCore::RefNull(ty)) if is_func_or_extern(ty) => {
            Ok("u32::MAX".to_string())
        }
        WastArg::Core(WastArgCore::RefNull(ty)) if is_managed_gc(ty) => {
            Ok("GcRef::Null".to_string())
        }
        WastArg::Core(WastArgCore::RefExtern(n)) => Ok(format!("{n}u32")),
        // A host reference seen as an `anyref`.
        WastArg::Core(WastArgCore::RefHost(n)) => Ok(format!("GcRef::Host({n}u32)")),
        // A `v128` is a `u128` of the vector's little-endian bytes.
        WastArg::Core(WastArgCore::V128(v)) => {
            Ok(format!("{}u128", u128::from_le_bytes(v.to_le_bytes())))
        }
        other => Err(format!("unsupported argument {}", variant_name(other))),
    }
}

/// Statement asserting that `call` (an expression) equals the expected result.
fn return_assertion(call: &str, ret: &WastRet<'_>, ctx: &str) -> Result<String, String> {
    match ret {
        WastRet::Core(WastRetCore::I32(v)) => Ok(format!("assert_eq!({call}, {v}i32, \"{ctx}\");")),
        WastRet::Core(WastRetCore::I64(v)) => Ok(format!("assert_eq!({call}, {v}i64, \"{ctx}\");")),
        WastRet::Core(WastRetCore::F32(pattern)) => Ok(f32_assertion(call, ctx, pattern)),
        WastRet::Core(WastRetCore::F64(pattern)) => Ok(f64_assertion(call, ctx, pattern)),
        // A `(ref.null)`, typed or not, is a null reference: the result is a `u32`
        // handle (`func`/`extern`/`exn` and the bottom types) or a `GcRef`, so ask the
        // `NullRef` helper.
        WastRet::Core(WastRetCore::RefNull(_)) => Ok(format!(
            "assert!(NullRef::is_null_ref(&{call}), \"{ctx}\");"
        )),
        WastRet::Core(WastRetCore::RefExtern(Some(n))) => {
            Ok(format!("assert_eq!({call}, {n}u32, \"{ctx}\");"))
        }
        WastRet::Core(WastRetCore::RefExtern(None)) | WastRet::Core(WastRetCore::RefFunc(None)) => {
            Ok(format!("assert_ne!({call}, u32::MAX, \"{ctx}\");"))
        }
        WastRet::Core(WastRetCore::RefFunc(Some(wast::token::Index::Num(n, _)))) => {
            Ok(format!("assert_eq!({call}, {n}u32, \"{ctx}\");"))
        }
        WastRet::Core(WastRetCore::V128(pattern)) => Ok(v128_assertion(call, pattern, ctx)),
        WastRet::Core(WastRetCore::RefHost(n)) => Ok(format!(
            "assert!(matches!({call}, GcRef::Host({n}u32)), \"{ctx}: expected host {n}\");"
        )),
        // A managed reference is checked by its kind through the `GcKind` helper, which
        // only exists when the generated module defines `GcRef`.
        WastRet::Core(
            gc @ (WastRetCore::RefI31
            | WastRetCore::RefStruct
            | WastRetCore::RefArray
            | WastRetCore::RefEq
            | WastRetCore::RefAny),
        ) => {
            let kind = match gc {
                WastRetCore::RefI31 => "i31",
                WastRetCore::RefStruct => "struct",
                WastRetCore::RefArray => "array",
                WastRetCore::RefEq => "eq",
                _ => "any",
            };
            Ok(format!(
                "assert!(GcKind::is_{kind}(&{call}), \"{ctx}: expected {kind}\");"
            ))
        }
        other => Err(format!(
            "unsupported expected value {}",
            variant_name(other)
        )),
    }
}

/// Assertion for a `v128` result: integer patterns compare the whole `u128`, a
/// float pattern checks each lane against its NaN pattern or exact bits.
fn v128_assertion(call: &str, pattern: &V128Pattern, ctx: &str) -> String {
    let bytes: Vec<u8> = match pattern {
        V128Pattern::I8x16(l) => l.iter().flat_map(|x| x.to_le_bytes()).collect(),
        V128Pattern::I16x8(l) => l.iter().flat_map(|x| x.to_le_bytes()).collect(),
        V128Pattern::I32x4(l) => l.iter().flat_map(|x| x.to_le_bytes()).collect(),
        V128Pattern::I64x2(l) => l.iter().flat_map(|x| x.to_le_bytes()).collect(),
        V128Pattern::F32x4(lanes) => {
            let lanes = lanes.iter().enumerate().map(|(i, p)| {
                let lane = format!("f32::from_bits((v >> {}) as u32)", 32 * i);
                f32_assertion(&lane, ctx, p)
            });
            return format!(
                "{{ let v: u128 = {call};\n{}\n}}",
                lanes.collect::<Vec<_>>().join("\n")
            );
        }
        V128Pattern::F64x2(lanes) => {
            let lanes = lanes.iter().enumerate().map(|(i, p)| {
                let lane = format!("f64::from_bits((v >> {}) as u64)", 64 * i);
                f64_assertion(&lane, ctx, p)
            });
            return format!(
                "{{ let v: u128 = {call};\n{}\n}}",
                lanes.collect::<Vec<_>>().join("\n")
            );
        }
    };
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&bytes);
    let v = u128::from_le_bytes(raw);
    format!("assert_eq!({call}, {v}u128, \"{ctx}\");")
}

fn f32_assertion(call: &str, ctx: &str, pattern: &NanPattern<wast::token::F32>) -> String {
    nan_assertion(
        call,
        ctx,
        "u32",
        "0x7fff_ffff",
        "0x7fc0_0000",
        "0x7fc0_0000",
        pattern,
    )
}

fn f64_assertion(call: &str, ctx: &str, pattern: &NanPattern<wast::token::F64>) -> String {
    nan_assertion(
        call,
        ctx,
        "u64",
        "0x7fff_ffff_ffff_ffff",
        "0x7ff8_0000_0000_0000",
        "0x7ff8_0000_0000_0000",
        pattern,
    )
}

/// Assertion for a NaN pattern: *canonical* is exactly the quiet NaN with a
/// zero payload (either sign); *arithmetic* is any NaN whose quiet bit is set.
/// `Value` patterns are compared bit-for-bit by the caller instead.
fn nan_assertion<T: HasBits>(
    call: &str,
    ctx: &str,
    bits_ty: &str,
    abs_mask: &str,
    canonical: &str,
    quiet: &str,
    pattern: &NanPattern<T>,
) -> String {
    match pattern {
        NanPattern::CanonicalNan => format!(
            "assert_eq!({call}.to_bits() & {abs_mask}{bits_ty}, {canonical}{bits_ty}, \"{ctx}\");"
        ),
        NanPattern::ArithmeticNan => {
            format!("assert_eq!({call}.to_bits() & {quiet}{bits_ty}, {quiet}{bits_ty}, \"{ctx}\");")
        }
        NanPattern::Value(v) => format!(
            "assert_eq!({call}.to_bits(), {}{bits_ty}, \"{ctx}\");",
            v.bits()
        ),
    }
}

/// The raw bit pattern of a parsed float literal.
trait HasBits {
    fn bits(&self) -> u64;
}

impl HasBits for wast::token::F32 {
    fn bits(&self) -> u64 {
        u64::from(self.bits)
    }
}

impl HasBits for wast::token::F64 {
    fn bits(&self) -> u64 {
        self.bits
    }
}

/// Rust expression invoking `invoke` on the current module.
fn call_expr(group: &Group, invoke: &WastInvoke<'_>) -> Result<String, String> {
    let args = invoke
        .args
        .iter()
        .map(arg_expr)
        .collect::<Result<Vec<_>, _>>()?;
    let index = group
        .funcs
        .get(invoke.name)
        .ok_or_else(|| format!("no exported function {:?}", invoke.name))?;
    // A re-exported import is not a method of the instance: call it on the host.
    if *index < group.func_imports {
        return Ok(format!("inst.imports.import{index}({})", args.join(", ")));
    }
    let receiver = if group.stateful { "inst." } else { "" };
    Ok(format!("{receiver}func{index}({})", args.join(", ")))
}

/// Statement for an `assert_return`: a multi-value result is destructured from the
/// returned tuple and each element asserted on its own.
fn return_stmt(
    group: &Group,
    invoke: &WastInvoke<'_>,
    results: &[WastRet<'_>],
    ctx: &str,
) -> Result<String, String> {
    let call = call_expr(group, invoke)?;
    match results {
        [] => Ok(format!("let _ = {call};")),
        [ret] => return_assertion(&call, ret, ctx),
        many => {
            let names: Vec<String> = (0..many.len()).map(|i| format!("r{i}")).collect();
            let asserts = names
                .iter()
                .zip(many)
                .map(|(name, ret)| return_assertion(name, ret, ctx))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!(
                "{{ let ({}) = {call}; {} }}",
                names.join(", "),
                asserts.join(" ")
            ))
        }
    }
}

/// Statement for `(assert_return (get $M "name") ..)`: the exported numeric global is a
/// field of the instance (or, for an imported one, read through the host).
fn get_stmt(
    group: &Group,
    name: &str,
    results: &[WastRet<'_>],
    ctx: &str,
) -> Result<String, String> {
    let Some(&Export::Global {
        index,
        rust_ty: Some(_),
        defined,
        ..
    }) = group.exports.get(name)
    else {
        return Err(format!("no exported numeric global {name:?}"));
    };
    let value = if defined {
        format!("inst.g{index}")
    } else {
        format!("inst.imports.get_global{index}()")
    };
    match results {
        [ret] => return_assertion(&value, ret, ctx),
        _ => Err("a global has one value".into()),
    }
}

/// The host-owned state the `spectest` imports of one module stand for.
#[derive(Default)]
struct SpectestImports {
    /// Rust literal of each imported `spectest` global's value, by `get_global{k}` index.
    globals: HashMap<usize, &'static str>,
    /// The module imports `spectest.table`.
    table: bool,
    /// The module imports `spectest.memory`.
    memory: bool,
    /// The module imports `spectest.shared_memory`. The generated `Instance` takes it as
    /// a `SharedMemory` constructor argument, not through the `Imports` trait.
    shared_memory: bool,
}

impl SpectestImports {
    /// The `Host { .. }` expression matching [`spectest_host`]'s struct, written for `main`:
    /// `module` is the generated `mod` and `links` the imports taken from other modules.
    fn host_init(&self, module: &str, links: &Links) -> String {
        let table = if self.table { SPECTEST_TABLE_LEN } else { 0 };
        let memory = if self.memory {
            SPECTEST_MEMORY_PAGES * WASM_PAGE
        } else {
            0
        };
        let exporters: String = links
            .exporters
            .keys()
            .map(|e| format!(", x{e}: i{e}.clone()"))
            .collect();
        format!(
            "{module}::Host {{ table: vec![u32::MAX; {table}], memory: vec![0; {memory}]{exporters} }}"
        )
    }
}

/// The spec's `spectest` table is `(table 10 20 funcref)` and its memory is
/// `(memory 1 2)`. A module is linked against these actual sizes whatever minimum
/// it declares, and one they do not satisfy (a larger minimum, or a maximum below
/// the actual one) would not link, so it is not replayed.
const SPECTEST_TABLE_LEN: u64 = 10;
const SPECTEST_TABLE_MAX: u64 = 20;
const SPECTEST_MEMORY_PAGES: u64 = 1;
const SPECTEST_MEMORY_MAX: u64 = 2;
const WASM_PAGE: u64 = 65536;

/// The `spectest` import, if it is one the harness can replay: `print*` (no
/// result), the four `global_*` constants, `table` (funcref) and `memory`.
fn replay_spectest_import(
    import: &wasmparser::Import<'_>,
    no_result_types: &[bool],
    global_index: usize,
    out: &mut SpectestImports,
) -> bool {
    use wasmparser::{TypeRef, ValType};
    if import.module != "spectest" {
        return false;
    }
    match import.ty {
        TypeRef::Func(t) => {
            import.name.starts_with("print")
                && no_result_types.get(t as usize).copied() == Some(true)
        }
        TypeRef::Global(g) if !g.mutable => {
            let value = match (import.name, g.content_type) {
                ("global_i32", ValType::I32) => "666",
                ("global_i64", ValType::I64) => "666",
                ("global_f32", ValType::F32) => "666.6",
                ("global_f64", ValType::F64) => "666.6",
                _ => return false,
            };
            out.globals.insert(global_index, value);
            true
        }
        // A module importing the (single) spectest table twice is not replayable.
        TypeRef::Table(t)
            if import.name == "table"
                && !out.table
                && !t.table64
                && t.element_type.is_func_ref()
                && t.initial <= SPECTEST_TABLE_LEN
                && t.maximum.is_none_or(|max| max >= SPECTEST_TABLE_MAX) =>
        {
            out.table = true;
            true
        }
        TypeRef::Memory(m)
            if import.name == "memory"
                && !m.memory64
                && !m.shared
                && m.initial <= SPECTEST_MEMORY_PAGES
                && m.maximum.is_none_or(|max| max >= SPECTEST_MEMORY_MAX) =>
        {
            out.memory = true;
            true
        }
        // Like `spectest.memory` but `shared`: 1 page, maximum 2 (the host-created
        // `SharedMemory` takes its maximum from the importing module).
        TypeRef::Memory(m)
            if import.name == "shared_memory"
                && m.shared
                && !out.shared_memory
                && !m.memory64
                && m.initial <= SPECTEST_MEMORY_PAGES
                && m.maximum.is_some_and(|max| max >= SPECTEST_MEMORY_MAX) =>
        {
            out.shared_memory = true;
            true
        }
        _ => false,
    }
}

/// `struct Host` implementing the generated `Imports` trait: `spectest.print*` do
/// nothing, an imported global reads its `spectest` constant, and the table is a
/// host-owned vector of null slots. An import taken from another module of the file
/// forwards to that module's instance (`links`). Each `fn name(..);` declaration of the
/// trait gets a body accordingly.
fn spectest_host(generated: &str, spectest: &SpectestImports, links: &Links) -> String {
    let start = generated
        .find("pub trait Imports {")
        .expect("Imports trait");
    let trait_body = &generated[start..];
    let end = trait_body.find("\n}").expect("end of Imports trait");
    let methods: String = trait_body[..end]
        .lines()
        .filter(|line| line.trim_end().ends_with(';'))
        .map(|line| {
            let decl = line.trim_end_matches(';');
            let name = decl
                .trim()
                .strip_prefix("fn ")
                .and_then(|r| r.split('(').next())
                .unwrap_or_default();
            let body = if let Some(body) = links.body(name, decl) {
                body
            } else if let Some(k) = name
                .strip_prefix("get_global")
                .and_then(|k| k.parse::<usize>().ok())
            {
                spectest
                    .globals
                    .get(&k)
                    .copied()
                    .unwrap_or_default()
                    .to_string()
            } else if decl.contains("fn table(") {
                "&self.table".into()
            } else if decl.contains("fn table_mut(") {
                "&mut self.table".into()
            } else if decl.contains("fn memory(") {
                "&self.memory".into()
            } else if decl.contains("fn memory_mut(") {
                "&mut self.memory".into()
            } else {
                String::new()
            };
            format!("{decl} {{ {body} }}\n")
        })
        .collect();
    let exporters: String = links
        .exporters
        .iter()
        .map(|(e, ty)| format!(", pub x{e}: std::rc::Rc<std::cell::RefCell<{ty}>>"))
        .collect();
    let memory_max = links.memory_max.map_or_else(String::new, |max| {
        let max = max.map_or_else(|| "None".to_string(), |m| format!("Some({m})"));
        format!("fn memory_max_pages(&self) -> Option<u64> {{ {max} }}\n")
    });
    format!(
        "pub struct Host {{ pub table: Vec<u32>, pub memory: Vec<u8>{exporters} }}\n#[allow(unused_variables)]\nimpl Imports for Host {{\n{methods}{memory_max}}}\n"
    )
}

/// Whether a function body runs `table.grow` / `memory.grow` while the module
/// imports `spectest.table` / `spectest.memory`. The host is a plain vector, so the
/// real maximum (20 slots, 2 pages) is not enforced and the spec's failing grow
/// would not be reproduced.
fn grows_imported_spectest(wasm: &[u8], spectest: &SpectestImports) -> bool {
    all_ops(wasm).any(|op| match op {
        Operator::TableGrow { .. } => spectest.table,
        Operator::MemoryGrow { .. } => spectest.memory || spectest.shared_memory,
        _ => false,
    })
}

/// The operators of every function body of a binary.
fn all_ops(wasm: &[u8]) -> impl Iterator<Item = Operator<'_>> {
    wasmparser::Parser::new(0)
        .parse_all(wasm)
        .filter_map(Result::ok)
        .filter_map(|payload| match payload {
            wasmparser::Payload::CodeSectionEntry(body) => Some(body),
            _ => None,
        })
        .flat_map(|body| {
            body.get_operators_reader()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect::<Vec<_>>()
        })
}

fn encode_module(module: &mut QuoteWat<'_>) -> Result<Vec<u8>, String> {
    module.encode().map_err(|e| format!("encode failed: {e}"))
}

/// The module names a binary imports from.
fn imported_modules(wasm: &[u8]) -> Vec<String> {
    wasmparser::Parser::new(0)
        .parse_all(wasm)
        .filter_map(Result::ok)
        .flat_map(|payload| match payload {
            wasmparser::Payload::ImportSection(reader) => reader
                .into_imports()
                .flatten()
                .map(|import| import.module.to_string())
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// [`start_group_inner`]; a module that is skipped still would have run its segments and
/// start function against the instances it imports from, which are then no longer what
/// later assertions expect.
fn start_group(
    wasm: Vec<u8>,
    module: &str,
    registry: &HashMap<String, usize>,
    groups: &mut [Group],
) -> Result<Group, String> {
    let imports = imported_modules(&wasm);
    let group = start_group_inner(wasm, module, registry, groups);
    if group.is_err() {
        for exporter in imports.iter().filter_map(|name| registry.get(name)) {
            taint(groups, *exporter);
        }
    }
    group
}

fn start_group_inner(
    wasm: Vec<u8>,
    module: &str,
    registry: &HashMap<String, usize>,
    groups: &mut [Group],
) -> Result<Group, String> {
    // The spec's `spectest` host is replayed (see `replay_spectest_import`) and an import
    // from a registered module is forwarded to its instance (see `link`); anything else
    // needs a real host and is skipped.
    let mut spectest = SpectestImports::default();
    let mut links = Links::default();
    let mut unresolved: Option<String> = None;
    // Types whose result list is empty, by type index.
    let mut no_result_types: Vec<bool> = Vec::new();
    // Signature of each type, to check an imported function against its exporter.
    let mut type_sigs: Vec<String> = Vec::new();
    // Type indices of the struct and array types: a managed object records its type.
    let mut struct_types: Vec<usize> = Vec::new();
    let mut array_types: Vec<usize> = Vec::new();
    let mut cursor_funcs = 0;
    let mut cursor_globals = 0;
    let mut memory_imports = 0;
    for payload in wasmparser::Parser::new(0).parse_all(&wasm) {
        match payload {
            Ok(wasmparser::Payload::TypeSection(reader)) => {
                for group in reader.into_iter().flatten() {
                    for ty in group.types() {
                        let index = no_result_types.len();
                        match &ty.composite_type.inner {
                            wasmparser::CompositeInnerType::Struct(_) => struct_types.push(index),
                            wasmparser::CompositeInnerType::Array(_) => array_types.push(index),
                            _ => {}
                        }
                        no_result_types.push(matches!(&ty.composite_type.inner,
                                wasmparser::CompositeInnerType::Func(f) if f.results().is_empty()));
                        type_sigs.push(link::func_sig(ty));
                    }
                }
            }
            Ok(wasmparser::Payload::ImportSection(reader)) => {
                for import in reader.into_imports().flatten() {
                    // The host bridges memory 0 only; a further imported memory is not wired up.
                    if matches!(import.ty, wasmparser::TypeRef::Memory(_)) {
                        memory_imports += 1;
                        if memory_imports > 1 {
                            unresolved.get_or_insert("module imports more than one memory".into());
                            continue;
                        }
                    }
                    let replayed = import.module == "spectest"
                        && replay_spectest_import(
                            &import,
                            &no_result_types,
                            cursor_globals,
                            &mut spectest,
                        );
                    if replayed {
                        match import.ty {
                            wasmparser::TypeRef::Func(_) => cursor_funcs += 1,
                            wasmparser::TypeRef::Global(_) => cursor_globals += 1,
                            _ => {}
                        }
                        continue;
                    }
                    if import.module == "spectest" {
                        unresolved.get_or_insert(format!(
                            "module has imports: unsupported spectest import {}",
                            import.name
                        ));
                        continue;
                    }
                    let mut cursor = ImportCursor {
                        type_sigs: &type_sigs,
                        funcs: cursor_funcs,
                        globals: cursor_globals,
                    };
                    let outcome =
                        link::resolve_import(&import, &mut cursor, registry, groups, &mut links);
                    cursor_funcs = cursor.funcs;
                    cursor_globals = cursor.globals;
                    if let Err(why) = outcome {
                        unresolved.get_or_insert(why);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(why) = unresolved {
        return Err(why);
    }
    if (spectest.table || spectest.memory || spectest.shared_memory)
        && grows_imported_spectest(&wasm, &spectest)
    {
        return Err("grows an imported spectest table or memory: its limit is not enforced".into());
    }
    let generated = transpile_module(&wasm).map_err(|e| format!("transpile failed: {e:?}"))?;
    let stateful = generated.contains("pub struct Instance");
    let has_host = generated.contains("pub trait Imports {");
    let mut prelude = String::from(TRAP_HELPER);
    prelude.push_str(if generated.contains("enum Wasm2RsTrap") {
        TYPED_TRAP
    } else {
        NO_TYPED_TRAP
    });
    prelude.push_str(NULL_REF_HELPER);
    if generated.contains("enum GcRef") {
        prelude.push_str(
            "impl NullRef for GcRef { fn is_null_ref(&self) -> bool { matches!(self, GcRef::Null) } }\n",
        );
        prelude.push_str(&gc_kind_helper(&struct_types, &array_types));
    }
    // The shared memory is the first constructor argument, ahead of the host.
    let mut ctor_args = Vec::new();
    if spectest.shared_memory {
        ctor_args.push(format!(
            "{module}::SharedMemory::new({SPECTEST_MEMORY_PAGES} * {WASM_PAGE})"
        ));
    }
    let ctor = if has_host {
        prelude.push_str(&spectest_host(&generated, &spectest, &links));
        ctor_args.push(spectest.host_init(module, &links));
        Some(format!("{module}::Instance::new({})", ctor_args.join(", ")))
    } else if stateful {
        Some(format!("{module}::Instance::new({})", ctor_args.join(", ")))
    } else {
        None
    };
    let info = link::module_info(&wasm);
    let imports_from: Vec<usize> = links.exporters.keys().copied().collect();
    let providers = linked::providers_of(&wasm, registry);
    let mutating = linked::mutating_exports(&wasm, true, |module, name| {
        providers
            .get(module)
            .and_then(|&g| groups.get(g))
            .is_some_and(|g| g.mutating.contains(name))
    });
    let bridges = std::mem::take(&mut links.bridges);
    for (exporter, name, code) in bridges {
        if let Some(group) = groups.get_mut(exporter) {
            group.bridges.insert(name, code);
        }
    }
    Ok(Group {
        funcs: export_funcs(&wasm),
        wasm,
        stateful,
        ctor,
        instance_ty: if has_host {
            "Instance<Host>"
        } else {
            "Instance"
        },
        exports: info.exports,
        func_sigs: info.func_sigs,
        func_imports: info.func_imports,
        has_tags: info.has_tags,
        prelude,
        bridges: Default::default(),
        location: String::new(),
        trap: None,
        tainted: imports_from
            .iter()
            .any(|&e| groups.get(e).is_some_and(|g| g.tainted)),
        imports_from,
        providers,
        members: Vec::new(),
        linked_code: None,
        alias_of: None,
        mutating,
        dirty: false,
    })
}

/// [`linked::start_linked`], tainting what the module imports from when it fails (like
/// [`start_group`]). The carrier is pushed by the caller at the index it was built for.
fn start_linked_group(
    wasm: Vec<u8>,
    module: &str,
    registry: &HashMap<String, usize>,
    groups: &mut [Group],
) -> Result<(Group, Vec<linked::Alias>), String> {
    let imports = imported_modules(&wasm);
    let result = linked::start_linked(wasm, module, groups.len(), registry, groups);
    match result {
        Ok(linked) => {
            let tainted = imports
                .iter()
                .filter_map(|name| registry.get(name))
                .any(|&g| groups.get(g).is_some_and(|g| g.tainted));
            let mut carrier = linked.carrier;
            carrier.tainted = tainted;
            let aliases = linked
                .aliases
                .into_iter()
                .map(|(old, mut alias)| {
                    alias.tainted = tainted;
                    (old, alias)
                })
                .collect();
            Ok((carrier, aliases))
        }
        Err(why) => {
            for exporter in imports.iter().filter_map(|name| registry.get(name)) {
                taint(groups, *exporter);
            }
            Err(why)
        }
    }
}

/// The call a directive makes on a module.
fn invoked<'a>(directive: &'a WastDirective<'_>) -> Option<&'a WastInvoke<'a>> {
    match directive {
        WastDirective::Invoke(invoke)
        | WastDirective::AssertReturn {
            exec: WastExecute::Invoke(invoke),
            ..
        } => Some(invoke),
        WastDirective::AssertTrap {
            exec: WastExecute::Invoke(invoke),
            ..
        }
        | WastDirective::AssertException {
            exec: WastExecute::Invoke(invoke),
            ..
        }
        | WastDirective::AssertExhaustion { call: invoke, .. } => Some(invoke),
        _ => None,
    }
}

/// Record that a call of `name` ran on `group`: if it may change state, the modules sharing the
/// instance can no longer be linked afresh (see `linked`).
fn mark_dirty(groups: &mut [Group], group: usize, name: Option<&str>) {
    let Some(name) = name else {
        return;
    };
    if !groups.get(group).is_some_and(|g| g.mutating.contains(name)) {
        return;
    }
    set_dirty(groups, group);
}

/// [`Group::dirty`] for `group` and the modules sharing its instance.
fn set_dirty(groups: &mut [Group], group: usize) {
    let carrier = groups[group].alias_of.map(|(c, _)| c);
    for (index, other) in groups.iter_mut().enumerate() {
        if index == group || carrier.is_some() && other.alias_of.map(|(c, _)| c) == carrier {
            other.dirty = true;
        }
    }
}

/// Add the alias group of each module of a freshly pushed carrier (the last group), and make
/// every name that stood for a module that is now part of it mean its alias. Returns the alias
/// of the module that was defined (the last one).
fn install_aliases(
    aliases: Vec<linked::Alias>,
    groups: &mut Vec<Group>,
    ids: &mut HashMap<String, usize>,
    registry: &mut HashMap<String, usize>,
) -> usize {
    let first = groups.len();
    let all: Vec<usize> = (first..first + aliases.len()).collect();
    let mut remap: HashMap<usize, usize> = HashMap::new();
    for (k, (old, mut alias)) in aliases.into_iter().enumerate() {
        // Modules that share the instance share what a skipped call may have changed.
        alias.imports_from = all.iter().copied().filter(|&a| a != first + k).collect();
        if let Some(old) = old {
            remap.insert(old, first + k);
        }
        groups.push(alias);
    }
    // A replaced group is dead: it must not be linked again as a dependent.
    for old in remap.keys() {
        groups[*old].providers.clear();
    }
    for g in groups.iter_mut() {
        for provider in g.providers.values_mut() {
            if let Some(&alias) = remap.get(provider) {
                *provider = alias;
            }
        }
    }
    for index in ids.values_mut().chain(registry.values_mut()) {
        if let Some(&alias) = remap.get(index) {
            *index = alias;
        }
    }
    first + all.len() - 1
}

/// Assert `transpile` rejects `module` (`what` is "invalid" or "malformed").
/// Validation happens in `transpile` itself, so no generated program is needed; a
/// module the text format cannot even encode is an `Err` (skipped).
fn assert_rejected(
    module: &mut QuoteWat<'_>,
    message: &str,
    what: &str,
    ctx: &str,
) -> Result<(), String> {
    let wasm = encode_module(module)?;
    assert!(
        matches!(
            wasm2rs::transpile(&wasm),
            Err(wasm2rs::TranspileError::Parse(_))
        ),
        "{ctx}: {what} module was not rejected by validation (expected {message:?})"
    );
    Ok(())
}

/// The threads-proposal files were written before multi-memory and reference types
/// merged, so they assert that a second memory or table is invalid. Both are valid
/// (and supported) now: those assertions cannot hold, and no other vendored file
/// uses these messages.
fn predates_merged_proposal(message: &str) -> Option<&'static str> {
    match message {
        "multiple memories" => Some("predates multi-memory: a second memory is valid"),
        "multiple tables" => Some("predates reference types: a second table is valid"),
        _ => None,
    }
}

/// A group for `(assert_trap (module ...) msg)`: the generated `main` only checks
/// that building the instance traps. A module without an `Instance` (stateless) has
/// no instantiation to trap, so it is skipped.
fn trapping_instantiation(
    wasm: Vec<u8>,
    message: &str,
    ctx: &str,
    registry: &HashMap<String, usize>,
    groups: &mut [Group],
) -> Result<Group, String> {
    let module = format!("g{}", groups.len());
    let mut group = start_group(wasm, &module, registry, groups)?;
    group.location = ctx.to_string();
    if group.ctor.is_none() {
        return Err("a stateless module has no instantiation to trap".into());
    }
    group.trap = Some((ctx.to_string(), format!("{:?}", trap_needles(message))));
    // Its segments and start function wrote to the providers before it trapped, and that stays.
    for provider in group.providers.values() {
        set_dirty(groups, *provider);
    }
    Ok(group)
}

/// One step of the generated `main`, in `.wast` order: the modules are interleaved (an
/// assertion on one may follow a call that changed another's shared state).
enum Step {
    /// Build the group's instance.
    Construct(usize),
    /// Statements run against the group's instance.
    Code(usize, String),
}

fn push_code(steps: &mut Vec<Step>, group: usize, code: &str) {
    if let Some(Step::Code(last, text)) = steps.last_mut()
        && *last == group
    {
        text.push_str(code);
        text.push('\n');
        return;
    }
    steps.push(Step::Code(group, format!("{code}\n")));
}

/// Taint `group` and every module whose state it shares through an import (either way):
/// a call that was skipped may have changed what they observe.
fn taint(groups: &mut [Group], group: usize) {
    let mut pending = vec![group];
    while let Some(g) = pending.pop() {
        let Some(entry) = groups.get_mut(g) else {
            continue;
        };
        if std::mem::replace(&mut entry.tainted, true) {
            continue;
        }
        pending.extend(entry.imports_from.iter().copied());
        pending.extend((0..groups.len()).filter(|&other| {
            groups
                .get(other)
                .is_some_and(|o| o.imports_from.contains(&g))
        }));
    }
}

/// The group an invocation runs on: the module it names, else the current one.
fn resolve_target(
    current: Option<usize>,
    ids: &HashMap<String, usize>,
    module: Option<wast::token::Id<'_>>,
) -> Result<usize, String> {
    match module {
        Some(id) => ids
            .get(id.name())
            .copied()
            .ok_or_else(|| "its module was skipped".to_string()),
        None => current.ok_or_else(|| "its module was skipped".to_string()),
    }
}

fn run_wast(name: &str, src: &str) -> Report {
    let buf = ParseBuffer::new(src).expect("lex wast");
    let mut wast = parser::parse::<Wast>(&buf).expect("parse wast");
    let mut report = Report::default();
    let mut groups: Vec<Group> = Vec::new();
    let mut steps: Vec<Step> = Vec::new();
    // The latest `module` if it was accepted: the instance a bare directive runs on.
    let mut current: Option<usize> = None;
    // Group by `(module $id ..)` name, and by the name given to `register`.
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut registry: HashMap<String, usize> = HashMap::new();
    for directive in &mut wast.directives {
        let ctx = directive_location(directive, src, name);
        // For an `assert_return` we cannot verify: still run the call, since
        // later assertions may observe its side effects.
        let mut effect_only: Option<String> = None;
        // The group the directive runs on, once resolved.
        let mut target: Option<usize> = None;
        let called = invoked(directive).map(|invoke| invoke.name.to_string());
        let (kind, outcome): (&str, Result<Option<String>, String>) = match directive {
            WastDirective::Module(module) => {
                let id = module.name().map(|id| id.name().to_string());
                let module_name = format!("g{}", groups.len());
                match encode_module(module).and_then(|wasm| {
                    if linked::needs_link(&wasm, &registry, &groups) {
                        start_linked_group(wasm, &module_name, &registry, &mut groups)
                    } else {
                        start_group(wasm, &module_name, &registry, &mut groups)
                            .map(|group| (group, Vec::new()))
                    }
                }) {
                    Ok((mut group, aliases)) => {
                        group.location = ctx.clone();
                        steps.push(Step::Construct(groups.len()));
                        let mut defined = groups.len();
                        groups.push(group);
                        if !aliases.is_empty() {
                            defined =
                                install_aliases(aliases, &mut groups, &mut ids, &mut registry);
                        }
                        current = Some(defined);
                        if let Some(id) = id {
                            ids.insert(id, defined);
                        }
                    }
                    Err(why) => {
                        current = None;
                        if let Some(id) = id {
                            ids.remove(&id);
                        }
                        report.skip("module", why);
                    }
                }
                continue;
            }
            WastDirective::AssertReturn {
                exec: WastExecute::Invoke(invoke),
                results,
                ..
            } => (
                "assert_return",
                with_group(&groups, current, &ids, invoke.module, &mut target, |g| {
                    effect_only = call_expr(g, invoke).ok().map(|c| format!("let _ = {c};"));
                    return_stmt(g, invoke, results, &ctx)
                }),
            ),
            WastDirective::AssertReturn {
                exec: WastExecute::Get { module, global, .. },
                results,
                ..
            } => (
                "assert_return_get",
                with_group(&groups, current, &ids, *module, &mut target, |g| {
                    get_stmt(g, global, results, &ctx)
                }),
            ),
            WastDirective::AssertTrap {
                exec: WastExecute::Invoke(invoke),
                message,
                ..
            } => (
                "assert_trap",
                with_group(&groups, current, &ids, invoke.module, &mut target, |g| {
                    call_expr(g, invoke).map(|c| {
                        let needles = format!("{:?}", trap_needles(message));
                        format!("expect_trap(\"{ctx}\", &{needles}, || {{ let _ = {c}; }});")
                    })
                }),
            ),
            WastDirective::AssertTrap {
                exec: WastExecute::Wat(wat),
                message,
                ..
            } => (
                // Not a `state_call`: it never becomes the current module, and a failed
                // instantiation taints the exporters it imports from (`start_group`).
                "assert_trap_module",
                wat.encode()
                    .map_err(|e| format!("encode failed: {e}"))
                    .and_then(|wasm| {
                        trapping_instantiation(wasm, message, &ctx, &registry, &mut groups)
                    })
                    .map(|group| {
                        steps.push(Step::Construct(groups.len()));
                        groups.push(group);
                        report.executed += 1;
                        None
                    }),
            ),
            // The link-time type checks are not replayed (the generated code does not
            // check an import's type); a module that links but traps while it
            // initializes its segments is.
            WastDirective::AssertUnlinkable {
                module, message, ..
            } => (
                "assert_unlinkable",
                if matches!(*message, "incompatible import type" | "unknown import") {
                    Err("the host checks import types, not the generated code".to_string())
                } else {
                    module
                        .encode()
                        .map_err(|e| format!("encode failed: {e}"))
                        .and_then(|wasm| {
                            trapping_instantiation(wasm, message, &ctx, &registry, &mut groups)
                        })
                        .map(|group| {
                            steps.push(Step::Construct(groups.len()));
                            groups.push(group);
                            report.executed += 1;
                            None
                        })
                },
            ),
            WastDirective::AssertException {
                exec: WastExecute::Invoke(invoke),
                ..
            } => (
                "assert_exception",
                with_group(&groups, current, &ids, invoke.module, &mut target, |g| {
                    call_expr(g, invoke)
                        .map(|c| format!("expect_exception(\"{ctx}\", || {{ let _ = {c}; }});"))
                }),
            ),
            WastDirective::Invoke(invoke) => (
                "invoke",
                with_group(&groups, current, &ids, invoke.module, &mut target, |g| {
                    call_expr(g, invoke).map(|c| format!("let _ = {c};"))
                }),
            ),
            WastDirective::AssertInvalid {
                module, message, ..
            } => (
                "assert_invalid",
                if let Some(why) = predates_merged_proposal(message) {
                    Err(why.to_string())
                } else {
                    assert_rejected(module, message, "invalid", &ctx).map(|()| {
                        report.executed += 1;
                        None
                    })
                },
            ),
            // A malformed *text* module is rejected by the wast parser before it reaches
            // us (skipped); a malformed *binary* module must be rejected by `transpile`.
            WastDirective::AssertMalformed {
                module, message, ..
            } => (
                "assert_malformed",
                assert_rejected(module, message, "malformed", &ctx).map(|()| {
                    report.executed += 1;
                    None
                }),
            ),
            // Every module is transpiled with `SPEC_CALL_DEPTH_LIMIT`, so runaway
            // recursion traps with `call stack exhausted` instead of aborting.
            WastDirective::AssertExhaustion {
                call: invoke,
                message,
                ..
            } => (
                "assert_exhaustion",
                with_group(&groups, current, &ids, invoke.module, &mut target, |g| {
                    call_expr(g, invoke).map(|c| {
                        let needles = format!("{:?}", trap_needles(message));
                        format!("expect_trap(\"{ctx}\", &{needles}, || {{ let _ = {c}; }});")
                    })
                }),
            ),
            // The registered instance is the one a later module's import binds to.
            WastDirective::Register { name, module, .. } => (
                "register",
                resolve_target(current, &ids, *module)
                    .map(|group| {
                        registry.insert((*name).to_string(), group);
                        None
                    })
                    // The name no longer stands for the instance it was given before.
                    .inspect_err(|_| {
                        registry.remove(*name);
                    }),
            ),
            other => (directive_name(other), Err("unsupported directive".into())),
        };
        match outcome {
            Ok(Some(stmt)) => {
                if let Some(group) = target {
                    push_code(&mut steps, group, &stmt);
                    mark_dirty(&mut groups, group, called.as_deref());
                }
                report.executed += 1;
            }
            Ok(None) => {}
            Err(why) => {
                if let (Some(stmt), Some(group)) = (effect_only.as_ref(), target) {
                    push_code(&mut steps, group, stmt);
                    mark_dirty(&mut groups, group, called.as_deref());
                }
                // A call that could not be replayed may have changed the state the
                // modules sharing it observe later.
                let state_call = matches!(kind, "invoke" | "assert_return" | "assert_trap");
                if state_call
                    && effect_only.is_none()
                    && why != SKIPPED_AFTER_TAINT
                    && let Some(group) = target
                {
                    taint(&mut groups, group);
                }
                report.skip(kind, why);
            }
        }
    }
    run_groups(name, &groups, &steps);
    eprintln!(
        "{name}: {} executed, {} skipped",
        report.executed,
        report.skipped.len()
    );
    let mut by_reason: BTreeMap<&str, usize> = BTreeMap::new();
    for reason in &report.skipped {
        *by_reason.entry(reason).or_default() += 1;
    }
    for (reason, count) in by_reason {
        eprintln!("  skipped x{count}: {reason}");
    }
    report
}

/// The call-depth limit every spec module is transpiled with, so that
/// `assert_exhaustion` can observe `call stack exhausted` as a trap. Deep enough for
/// the spec files' legitimate recursion, shallow enough for the 8 MiB main-thread
/// stack at opt-level 0.
const SPEC_CALL_DEPTH_LIMIT: u32 = 2_000;

fn spec_options() -> wasm2rs::TranspileOptions {
    wasm2rs::TranspileOptions::default()
        .with_call_depth_limit(Some(SPEC_CALL_DEPTH_LIMIT))
        .with_typed_traps(TYPED_TRAPS.get())
        .with_simd_intrinsics(SIMD_INTRINSICS.get())
}

fn transpile_module(wasm: &[u8]) -> Result<String, wasm2rs::TranspileError> {
    wasm2rs::transpile_with_options(wasm, &spec_options())
}

/// `<file>:<line>` of a directive, embedded in assertion messages so a failing
/// generated program points back at the `.wast` source.
fn directive_location(directive: &WastDirective<'_>, src: &str, name: &str) -> String {
    let (line, _) = directive.span().linecol_in(src);
    format!("{name}.wast:{}", line + 1)
}

/// Compile and run every group of one `.wast` file as a single program: each group
/// is a `mod gN` holding the transpiled module and one `seg{K}` function per run of
/// consecutive statements on it, and `main` builds the instances and calls the segments in
/// `.wast` order. One build and one spawn per file, not per module; the cost is that
/// editing one module recompiles the whole file.
///
/// A spec file calls only some of a module's functions, so the harness (not the
/// generator) tolerates unused code per module; every other warning in the generated
/// source is still an error. `main` names each module as it builds it, and every
/// assertion names its `.wast` line in its message.
fn run_groups(name: &str, groups: &[Group], steps: &[Step]) {
    if groups.is_empty() {
        return;
    }
    let mut segments = vec![String::new(); groups.len()];
    let mut main = String::from("#[allow(unused_variables)]\nfn main() {\n");
    for (k, step) in steps.iter().enumerate() {
        match step {
            Step::Construct(g) => {
                let Some(group) = groups.get(*g) else {
                    continue;
                };
                main.push_str(&format!(
                    "eprintln!(\"module defined at {}\");\n",
                    group.location
                ));
                match (&group.trap, &group.ctor) {
                    (Some((ctx, needles)), Some(ctor)) => main.push_str(&format!(
                        "g{g}::expect_trap(\"{ctx}\", &{needles}, || {{ let _ = {ctor}; }});\n"
                    )),
                    (None, Some(ctor)) => main.push_str(&format!(
                        "let i{g} = std::rc::Rc::new(std::cell::RefCell::new({ctor}));\n"
                    )),
                    _ => {}
                }
            }
            Step::Code(g, code) => {
                // A module of a linked group runs on the carrier's instance.
                let g = groups
                    .get(*g)
                    .and_then(|a| a.alias_of)
                    .map_or(*g, |(c, _)| c);
                let Some(group) = groups.get(g) else {
                    continue;
                };
                let (param, arg) = if group.stateful {
                    (
                        format!("inst: &mut {}", group.instance_ty),
                        format!("&mut *i{g}.borrow_mut()"),
                    )
                } else {
                    (String::new(), String::new())
                };
                if let Some(seg) = segments.get_mut(g) {
                    seg.push_str(&format!("pub fn seg{k}({param}) {{\n{code}}}\n"));
                }
                main.push_str(&format!("g{g}::seg{k}({arg});\n"));
            }
        }
    }
    main.push_str("}\n");
    let mut program = String::new();
    for (g, (group, segs)) in groups.iter().zip(&segments).enumerate() {
        if group.alias_of.is_some() {
            continue;
        }
        let generated = group
            .linked_code
            .clone()
            .unwrap_or_else(|| transpile_module(&group.wasm).expect("transpile module"));
        let bridges: String = group.bridges.values().map(|b| format!("{b}\n")).collect();
        program.push_str(&format!(
            "#[allow(dead_code, unused_mut, unused_variables)]\nmod g{g} {{\n{generated}\n{}{bridges}{segs}}}\n",
            group.prelude
        ));
    }
    program.push_str(&main);
    let bin = common::build(name, &program);
    let run = std::process::Command::new(&bin)
        .output()
        .expect("run generated binary");
    assert!(
        run.status.success(),
        "generated program assertions failed:\n{name}\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

const SKIPPED_AFTER_TAINT: &str = "an earlier call was skipped";

/// Run `f` against the group the invocation targets (recorded in `target`), or report that
/// it was skipped.
fn with_group(
    groups: &[Group],
    current: Option<usize>,
    ids: &HashMap<String, usize>,
    module: Option<wast::token::Id<'_>>,
    target: &mut Option<usize>,
    f: impl FnOnce(&Group) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let index = resolve_target(current, ids, module)?;
    *target = Some(index);
    match groups.get(index) {
        Some(group) if group.tainted => Err(SKIPPED_AFTER_TAINT.into()),
        Some(group) => f(group).map(Some),
        None => Err("its module was skipped".into()),
    }
}

/// `Debug` name of a directive without its payload, for skip reasons.
fn directive_name(directive: &WastDirective<'_>) -> &'static str {
    match directive {
        WastDirective::ModuleDefinition(_) => "module_definition",
        WastDirective::ModuleInstance { .. } => "module_instance",
        WastDirective::AssertUnlinkable { .. } => "assert_unlinkable",
        WastDirective::AssertException { .. } => "assert_exception",
        WastDirective::Thread(_) => "thread",
        _ => "directive",
    }
}

#[test]
fn assert_return_i32_add() {
    let report = run_wast(
        "spec_assert_return_i32_add",
        r#"
(module (func (export "add") (param i32 i32) (result i32)
  local.get 0 local.get 1 i32.add))
(assert_return (invoke "add" (i32.const 1) (i32.const 2)) (i32.const 3))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_spectest_print_import_is_replayed_with_a_no_op_host() {
    let report = run_wast(
        "spec_spectest_print_import",
        r#"
(module
  (import "spectest" "print_i32_f32" (func $p (param i32 f32)))
  (func (export "f") (param i32) (result i32)
    (call $p (local.get 0) (f32.const 1))
    (i32.add (local.get 0) (i32.const 1))))
(assert_return (invoke "f" (i32.const 4)) (i32.const 5))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_module_level_assert_trap_expects_instantiation_to_trap() {
    // The data segment does not fit the 1-page memory, so instantiation traps; the
    // current module (`ok`) is untouched by it.
    let report = run_wast(
        "spec_assert_trap_module",
        r#"
(module (memory 1) (func (export "ok") (result i32) (i32.const 1)))
(assert_trap
  (module (memory 1) (data (i32.const 65536) "x"))
  "out of bounds memory access")
(assert_return (invoke "ok") (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 2);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "expected a trap")]
fn a_module_level_assert_trap_fails_when_instantiation_succeeds() {
    run_wast(
        "spec_assert_trap_module_no_trap",
        r#"
(assert_trap
  (module (memory 1) (data (i32.const 0) "x"))
  "out of bounds memory access")
"#,
    );
}

#[test]
fn spectest_globals_are_replayed_with_their_standard_values() {
    let report = run_wast(
        "spec_spectest_globals",
        r#"
(module
  (import "spectest" "global_i32" (global $a i32))
  (import "spectest" "global_i64" (global $b i64))
  (import "spectest" "global_f32" (global $c f32))
  (import "spectest" "global_f64" (global $d f64))
  (func (export "a") (result i32) (global.get $a))
  (func (export "b") (result i64) (global.get $b))
  (func (export "c") (result f32) (global.get $c))
  (func (export "d") (result f64) (global.get $d)))
(assert_return (invoke "a") (i32.const 666))
(assert_return (invoke "b") (i64.const 666))
(assert_return (invoke "c") (f32.const 666.6))
(assert_return (invoke "d") (f64.const 666.6))
"#,
    );
    assert_eq!(report.executed, 4);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_global_initialised_from_an_imported_global_can_place_a_segment() {
    let report = run_wast(
        "spec_global_derived_offset",
        r#"
(module (global (export "g") i32 (i32.const 4)))
(register "G")
(module
  (global $g0 (import "G" "g") i32)
  (global $g1 i32 (global.get $g0))
  (global $g2 i32 (global.get $g1))
  (table $t 10 funcref (ref.null func))
  (func $f)
  (elem (table $t) (global.get $g2) funcref (ref.func $f))
  (memory 1)
  (data (global.get $g2) "\44\44\44\44")
  (func (export "get-elem") (param i32) (result funcref) (table.get $t (local.get 0)))
  (func (export "get-data") (param i32) (result i32) (i32.load (local.get 0))))
(assert_return (invoke "get-elem" (i32.const 0)) (ref.null))
(assert_return (invoke "get-elem" (i32.const 4)) (ref.func))
(assert_return (invoke "get-data" (i32.const 4)) (i32.const 0x44444444))
"#,
    );
    assert_eq!(report.executed, 3);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn an_exception_tag_is_shared_by_linking_the_modules_into_one_instance() {
    let report = run_wast(
        "spec_link_tags",
        r#"
(module $A
  (tag $e (export "e") (param i32))
  (global $n (mut i32) (i32.const 0))
  (func (export "throw") (param i32) (throw $e (local.get 0)))
  (func (export "bump") (result i32)
    (global.set $n (i32.add (global.get $n) (i32.const 1)))
    (global.get $n)))
(register "A" $A)
(module $B
  (import "A" "e" (tag $e (param i32)))
  (import "A" "throw" (func $throw (param i32)))
  (import "A" "bump" (func $bump (result i32)))
  (func (export "catch") (result i32)
    (block (result i32)
      (try_table (catch $e 0) (call $throw (i32.const 7)))
      (i32.const 0)))
  (func (export "bump") (result i32) (call $bump)))
(assert_return (invoke "catch") (i32.const 7))
(assert_exception (invoke $A "throw" (i32.const 1)))
(assert_return (invoke $A "bump") (i32.const 1))
(assert_return (invoke "bump") (i32.const 2))
(assert_return (invoke $A "bump") (i32.const 3))
"#,
    );
    assert_eq!(report.executed, 5);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_linked_module_that_needs_the_host_is_skipped_with_its_reason() {
    let report = run_wast(
        "spec_link_tags_host",
        r#"
(module $A (tag $e (export "e")) (func (export "f") (throw $e)))
(register "A" $A)
(module
  (import "A" "e" (tag))
  (import "spectest" "print_i32" (func (param i32)))
  (func (export "g") (result i32) (i32.const 1)))
(assert_return (invoke "g") (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("cannot reach the host")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn a_table_is_shared_by_linking_and_what_imports_from_the_provider_follows() {
    let report = run_wast(
        "spec_link_tables",
        r#"
(module $Mt
  (type (func (result i32)))
  (table (export "tab") 4 funcref)
  (func $g (result i32) (i32.const 4))
  (elem (i32.const 0) $g)
  (func (export "h") (result i32) (i32.const -4))
  (func (export "call") (param i32) (result i32) (call_indirect (type 0) (local.get 0))))
(register "Mt" $Mt)
(module $Nt
  (func $f (import "Mt" "call") (param i32) (result i32))
  (export "Mt.call" (func $f)))
(assert_return (invoke $Nt "Mt.call" (i32.const 0)) (i32.const 4))
(assert_trap (invoke $Mt "call" (i32.const 1)) "uninitialized element")
(module $Ot
  (type (func (result i32)))
  (func $h (import "Mt" "h") (result i32))
  (table (import "Mt" "tab") 4 funcref)
  (elem (i32.const 1) $h)
  (func $own (result i32) (i32.const 9))
  (elem (i32.const 2) $own)
  (func (export "call") (param i32) (result i32) (call_indirect (type 0) (local.get 0))))
(assert_return (invoke $Mt "call" (i32.const 1)) (i32.const -4))
(assert_return (invoke $Nt "Mt.call" (i32.const 1)) (i32.const -4))
(assert_return (invoke $Mt "call" (i32.const 2)) (i32.const 9))
(assert_return (invoke $Ot "call" (i32.const 0)) (i32.const 4))
"#,
    );
    assert_eq!(report.executed, 6);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_module_whose_provider_changed_state_before_the_link_is_skipped() {
    // The provider is instantiated again inside the linked instance, so `set` would be lost.
    let report = run_wast(
        "spec_link_dirty",
        r#"
(module $T
  (table (export "tab") 2 externref)
  (func (export "set") (param externref) (table.set (i32.const 0) (local.get 0)))
  (func (export "get") (result externref) (table.get (i32.const 0))))
(register "T" $T)
(assert_return (invoke $T "set" (ref.extern 7)))
(module (table (import "T" "tab") 2 externref))
(assert_return (invoke $T "get") (ref.extern 7))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("changed the state")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn spectest_table_and_memory_have_their_actual_sizes_whatever_the_declared_minimum() {
    let report = run_wast(
        "spec_spectest_table_memory",
        r#"
(module
  (import "spectest" "table" (table 0 funcref))
  (import "spectest" "memory" (memory 0))
  (func (export "table_size") (result i32) (table.size 0))
  (func (export "memory_size") (result i32) (memory.size)))
(assert_return (invoke "table_size") (i32.const 10))
(assert_return (invoke "memory_size") (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 2);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn a_spectest_import_the_real_host_would_not_link_is_skipped() {
    // The actual table is (10 20) and the memory (1 2): a larger minimum, or a
    // maximum below the actual one, does not link.
    for (i, import) in [
        r#"(import "spectest" "table" (table 11 funcref))"#,
        r#"(import "spectest" "table" (table 0 19 funcref))"#,
        r#"(import "spectest" "memory" (memory 2))"#,
        r#"(import "spectest" "memory" (memory 0 1))"#,
        // The host has one table: a second import of it is not replayable as a
        // separate host table.
        r#"(import "spectest" "table" (table 10 funcref)) (import "spectest" "table" (table 10 funcref))"#,
    ]
    .iter()
    .enumerate()
    {
        let report = run_wast(
            &format!("spec_spectest_unlinkable_{i}"),
            &format!(
                "(module {import} (func (export \"f\") (result i32) (i32.const 1)))\n(assert_return (invoke \"f\") (i32.const 1))"
            ),
        );
        assert_eq!(report.executed, 0, "{import}");
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("module has imports")),
            "{import}: {:?}",
            report.skipped
        );
    }
}

#[test]
fn growing_an_imported_spectest_table_or_memory_is_skipped() {
    // The host is a plain vector, so the real maximum (20 slots, 2 pages) is not
    // enforced and the spec's `-1` would not be reproduced.
    for (i, wat) in [
        r#"(import "spectest" "table" (table 10 funcref))
           (func (export "g") (result i32) (table.grow (ref.null func) (i32.const 11)))"#,
        r#"(import "spectest" "memory" (memory 1))
           (func (export "g") (result i32) (memory.grow (i32.const 2)))"#,
    ]
    .iter()
    .enumerate()
    {
        let report = run_wast(
            &format!("spec_spectest_grow_{i}"),
            &format!("(module {wat})\n(assert_return (invoke \"g\") (i32.const -1))"),
        );
        assert_eq!(report.executed, 0, "{wat}");
        assert!(
            report.skipped.iter().any(|s| s.contains("limit")),
            "{wat}: {:?}",
            report.skipped
        );
    }
}

#[test]
fn a_skipped_module_level_assert_trap_does_not_taint_the_current_module() {
    let report = run_wast(
        "spec_skipped_trap_module_no_taint",
        r#"
(module (func (export "f") (result i32) i32.const 1))
(assert_trap
  (module (import "env" "x" (func)) (func unreachable) (start 1))
  "unreachable")
(assert_return (invoke "f") (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(
        report.skipped.iter().any(|s| s.starts_with("assert_trap")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn an_unknown_global_import_is_still_skipped() {
    let report = run_wast(
        "spec_unknown_global_import",
        r#"
(module
  (import "env" "g" (global i32))
  (func (export "f") (result i32) (global.get 0)))
(assert_return (invoke "f") (i32.const 0))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("module has imports")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn an_untyped_ref_null_expectation_checks_for_null_whatever_the_reference_type() {
    let report = run_wast(
        "spec_untyped_ref_null",
        r#"
(module
  (func (export "func") (result funcref) (ref.null func))
  (func (export "any") (result anyref) (ref.null any))
  (func (export "nonnull") (result funcref) (ref.func 0)))
(assert_return (invoke "func") (ref.null))
(assert_return (invoke "any") (ref.null))
"#,
    );
    assert_eq!(report.executed, 2);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

const GC_KINDS_MODULE: &str = r#"
(module
  (type $s (struct (field i32)))
  (type $a (array i32))
  (func (export "i31") (result (ref i31)) (ref.i31 (i32.const 7)))
  (func (export "struct") (result (ref $s)) (struct.new $s (i32.const 1)))
  (func (export "array") (result (ref $a)) (array.new_default $a (i32.const 2)))
  (func (export "null") (result anyref) (ref.null any)))
"#;

#[test]
fn gc_reference_expectations_match_the_kind_of_the_managed_value() {
    let src = format!(
        r#"{GC_KINDS_MODULE}
(assert_return (invoke "i31") (ref.i31))
(assert_return (invoke "i31") (ref.eq))
(assert_return (invoke "i31") (ref.any))
(assert_return (invoke "struct") (ref.struct))
(assert_return (invoke "struct") (ref.eq))
(assert_return (invoke "array") (ref.array))
(assert_return (invoke "array") (ref.any))
(assert_return (invoke "null") (ref.null any))
"#
    );
    let report = run_wast("spec_gc_kinds", &src);
    assert_eq!(report.executed, 8);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn gc_null_arguments_are_replayed_as_the_null_managed_reference() {
    let report = run_wast(
        "spec_gc_null_args",
        r#"
(module
  (func (export "any") (param anyref) (result i32) (ref.is_null (local.get 0)))
  (func (export "eq") (param eqref) (result i32) (ref.is_null (local.get 0)))
  (func (export "i31") (param i31ref) (result i32) (ref.is_null (local.get 0)))
  (func (export "struct") (param structref) (result i32) (ref.is_null (local.get 0)))
  (func (export "array") (param arrayref) (result i32) (ref.is_null (local.get 0)))
  (func (export "none") (param nullref) (result i32) (ref.is_null (local.get 0))))
(assert_return (invoke "any" (ref.null any)) (i32.const 1))
(assert_return (invoke "eq" (ref.null eq)) (i32.const 1))
(assert_return (invoke "i31" (ref.null i31)) (i32.const 1))
(assert_return (invoke "struct" (ref.null struct)) (i32.const 1))
(assert_return (invoke "array" (ref.null array)) (i32.const 1))
(assert_return (invoke "none" (ref.null none)) (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 6, "{:?}", report.skipped);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn host_references_are_replayed_as_arguments_and_results() {
    let report = run_wast(
        "spec_gc_host_refs",
        r#"
(module
  (func (export "in") (param externref) (result anyref) (any.convert_extern (local.get 0)))
  (func (export "out") (param anyref) (result externref) (extern.convert_any (local.get 0))))
(assert_return (invoke "in" (ref.extern 1)) (ref.host 1))
(assert_return (invoke "in" (ref.extern 1)) (ref.any))
(assert_return (invoke "out" (ref.host 2)) (ref.extern 2))
"#,
    );
    assert_eq!(report.executed, 3, "{:?}", report.skipped);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_host_expectation_fails_for_another_host_reference() {
    run_wast(
        "spec_gc_host_mismatch",
        r#"
(module (func (export "in") (param externref) (result anyref) (any.convert_extern (local.get 0))))
(assert_return (invoke "in" (ref.extern 1)) (ref.host 2))
"#,
    );
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_struct_expectation_fails_for_an_array() {
    let src = format!("{GC_KINDS_MODULE}\n(assert_return (invoke \"array\") (ref.struct))\n");
    run_wast("spec_gc_struct_vs_array", &src);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn an_i31_expectation_fails_for_a_null_reference() {
    let src = format!("{GC_KINDS_MODULE}\n(assert_return (invoke \"null\") (ref.i31))\n");
    run_wast("spec_gc_i31_vs_null", &src);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn an_untyped_ref_null_expectation_fails_for_a_non_null_reference() {
    run_wast(
        "spec_untyped_ref_null_fails",
        r#"
(module
  (func $f)
  (elem declare func $f)
  (func (export "nonnull") (result funcref) (ref.func $f)))
(assert_return (invoke "nonnull") (ref.null))
"#,
    );
}

#[test]
fn a_print_import_with_a_result_is_skipped() {
    let report = run_wast(
        "spec_print_with_result",
        r#"
(module
  (import "spectest" "print_ret" (func $p (result i32)))
  (func (export "f") (result i32) (call $p)))
(assert_return (invoke "f") (i32.const 0))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("module has imports")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn a_non_print_import_is_still_skipped() {
    let report = run_wast(
        "spec_other_import_skipped",
        r#"
(module
  (import "env" "g" (func $g))
  (func (export "f") (call $g)))
(assert_return (invoke "f"))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("module has imports")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn assert_exception_expects_an_uncaught_exception_not_a_trap() {
    let report = run_wast(
        "spec_assert_exception",
        r#"
(module
  (tag $e)
  (func (export "throws") (throw $e))
  (func (export "traps") (unreachable)))
(assert_exception (invoke "throws"))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "expected an uncaught exception")]
fn assert_exception_fails_when_the_call_traps_instead() {
    run_wast(
        "spec_assert_exception_trap",
        r#"
(module
  (tag $e)
  (func (export "traps") (unreachable)))
(assert_exception (invoke "traps"))
"#,
    );
}

#[test]
fn assert_return_on_stateful_module() {
    let report = run_wast(
        "spec_assert_return_stateful",
        r#"
(module (memory 1) (global $g (mut i32) (i32.const 7))
  (func (export "load") (param i32) (result i32) local.get 0 i32.load)
  (func (export "g") (result i32) global.get $g))
(assert_return (invoke "load" (i32.const 0)) (i32.const 0))
(assert_return (invoke "g") (i32.const 7))
"#,
    );
    assert_eq!(report.executed, 2);
}

#[test]
fn assert_trap_passes_when_the_call_traps() {
    let report = run_wast(
        "spec_assert_trap_ok",
        r#"
(module (func (export "div") (param i32 i32) (result i32)
  local.get 0 local.get 1 i32.div_s))
(assert_trap (invoke "div" (i32.const 1) (i32.const 0)) "integer divide by zero")
(assert_return (invoke "div" (i32.const 6) (i32.const 3)) (i32.const 2))
"#,
    );
    assert_eq!(report.executed, 2);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn assert_trap_fails_when_the_call_does_not_trap() {
    run_wast(
        "spec_assert_trap_missing",
        r#"
(module (func (export "id") (param i32) (result i32) local.get 0))
(assert_trap (invoke "id" (i32.const 1)) "unreachable")
"#,
    );
}

/// All modules of a file run in one binary, so a failure must still say which module
/// it was in and which `.wast` line asserted.
#[test]
#[should_panic(expected = "spec_batch_locates.wast:6")]
fn a_failing_assertion_in_a_later_module_reports_its_wast_line() {
    run_wast(
        "spec_batch_locates",
        r#"
(module (func (export "one") (result i32) i32.const 1))
(assert_return (invoke "one") (i32.const 1))
(module (func (export "two") (result i32) i32.const 2))
(assert_return (invoke "two") (i32.const 2))
(assert_return (invoke "two") (i32.const 3))
"#,
    );
}

#[test]
#[should_panic(expected = "module defined at spec_batch_module.wast:4")]
fn a_failing_assertion_reports_the_module_it_ran_in() {
    run_wast(
        "spec_batch_module",
        r#"
(module (func (export "one") (result i32) i32.const 1))
(assert_return (invoke "one") (i32.const 1))
(module (func (export "two") (result i32) i32.const 2))
(assert_return (invoke "two") (i32.const 3))
"#,
    );
}

#[test]
fn modules_of_one_file_do_not_collide_on_names() {
    let report = run_wast(
        "spec_batch_names",
        r#"
(module (memory 1) (global $g (mut i32) (i32.const 7))
  (func (export "g") (result i32) global.get $g))
(assert_return (invoke "g") (i32.const 7))
(module (memory 1) (global $g (mut i32) (i32.const 9))
  (func (export "g") (result i32) global.get $g))
(assert_return (invoke "g") (i32.const 9))
"#,
    );
    assert_eq!(report.executed, 2);
}

#[test]
fn float_results_compare_by_bits_and_nan_patterns() {
    let report = run_wast(
        "spec_float_nan",
        r#"
(module
  (func (export "neg") (param f32) (result f32) local.get 0 f32.neg)
  (func (export "div") (param f64 f64) (result f64) local.get 0 local.get 1 f64.div)
  (func (export "id32") (param f32) (result f32) local.get 0))
;; -0.0 and +0.0 are different bit patterns
(assert_return (invoke "neg" (f32.const 0)) (f32.const -0))
;; a NaN with a payload is preserved bit-for-bit by a move
(assert_return (invoke "id32" (f32.const nan:0x200000)) (f32.const nan:0x200000))
;; 0/0 produces the canonical NaN; arithmetic NaN accepts any quiet NaN
(assert_return (invoke "div" (f64.const 0) (f64.const 0)) (f64.const nan:canonical))
(assert_return (invoke "div" (f64.const 0) (f64.const 0)) (f64.const nan:arithmetic))
(assert_return (invoke "id32" (f32.const nan:0x600000)) (f32.const nan:arithmetic))
"#,
    );
    assert_eq!(report.executed, 5);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_non_canonical_nan_does_not_satisfy_nan_canonical() {
    run_wast(
        "spec_float_nan_not_canonical",
        r#"
(module (func (export "id32") (param f32) (result f32) local.get 0))
(assert_return (invoke "id32" (f32.const nan:0x200000)) (f32.const nan:canonical))
"#,
    );
}

#[test]
fn assert_exhaustion_matches_a_typed_trap() {
    TYPED_TRAPS.set(true);
    let report = run_wast(
        "spec_typed_assert_exhaustion",
        r#"
(module (func $runaway (export "runaway") (call $runaway)))
(assert_exhaustion (invoke "runaway") "call stack exhausted")
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn assert_exhaustion_runs_as_a_trap_under_the_call_depth_limit() {
    let report = run_wast(
        "spec_assert_exhaustion",
        r#"
(module
  (func $runaway (export "runaway") (call $runaway))
  (func $down (export "down") (param i32) (result i32)
    local.get 0
    if (result i32)
      local.get 0
      i32.const 1
      i32.sub
      call $down
    else
      i32.const 3
    end))
(assert_exhaustion (invoke "runaway") "call stack exhausted")
(assert_return (invoke "down" (i32.const 100)) (i32.const 3))
(assert_exhaustion (invoke "runaway") "call stack exhausted")
"#,
    );
    assert_eq!(report.executed, 3);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn an_import_from_a_registered_module_is_linked_to_its_instance() {
    // `get` reads the importer's call through `Mf`'s function and the shared mutable global
    // and memory, so the importer observes (and changes) the exporter's own state.
    let report = run_wast(
        "spec_link_func_global_memory",
        r#"
(module $Mf
  (global (export "glob") (mut i32) (i32.const 10))
  (memory (export "m") 1)
  (func (export "double") (param i32) (result i32) local.get 0 i32.const 2 i32.mul)
  (func (export "g") (result i32) global.get 0)
  (func (export "byte") (param i32) (result i32) local.get 0 i32.load8_u))
(register "Mf" $Mf)
(module $Nf
  (import "Mf" "double" (func $double (param i32) (result i32)))
  (import "Mf" "glob" (global $g (mut i32)))
  (memory (import "Mf" "m") 1)
  (func (export "call") (param i32) (result i32) local.get 0 call $double)
  (func (export "bump") (global.set $g (i32.add (global.get $g) (i32.const 1))))
  (func (export "poke") (i32.store8 (i32.const 3) (i32.const 77))))
(assert_return (invoke "call" (i32.const 21)) (i32.const 42))
(invoke "bump")
(assert_return (invoke $Mf "g") (i32.const 11))
(assert_return (get $Mf "glob") (i32.const 11))
(invoke "poke")
(assert_return (invoke $Mf "byte" (i32.const 3)) (i32.const 77))
"#,
    );
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    assert_eq!(report.executed, 6);
}

#[test]
fn an_import_of_an_unregistered_module_is_still_skipped() {
    let report = run_wast(
        "spec_link_unregistered",
        r#"
(module $Mu (func (export "f") (result i32) i32.const 1))
(module (import "Mu" "f" (func (result i32))) (func (export "g") (result i32) i32.const 2))
(assert_return (invoke "g") (i32.const 2))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("not a registered module")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn a_skipped_module_taints_the_instances_it_imports_from() {
    // The second module cannot be replayed (it needs the host as well as the shared table),
    // but its active segment would have written the first module's table: the first module's
    // later assertion is skipped, not replayed against stale state.
    let report = run_wast(
        "spec_link_taint",
        r#"
(module $T
  (table (export "tab") 2 funcref)
  (func $a (result i32) i32.const 1)
  (elem (i32.const 0) $a)
  (type $t (func (result i32)))
  (func (export "call") (result i32) (call_indirect (type $t) (i32.const 1))))
(register "T" $T)
(module
  (import "spectest" "print_i32" (func (param i32)))
  (table (import "T" "tab") 2 funcref)
  (func $b (result i32) i32.const 2)
  (elem (i32.const 1) $b))
(assert_return (invoke $T "call") (i32.const 2))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("cannot reach the host")),
        "{:?}",
        report.skipped
    );
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains(SKIPPED_AFTER_TAINT)),
        "{:?}",
        report.skipped
    );
}

#[test]
fn growing_an_imported_memory_is_bounded_by_the_exporters_maximum() {
    // The importer declares 8 pages, the memory's own maximum is 2.
    let report = run_wast(
        "spec_link_memory_max",
        r#"
(module $M (memory (export "m") 1 2))
(register "M" $M)
(module (memory (import "M" "m") 1 8)
  (func (export "grow") (param i32) (result i32) local.get 0 memory.grow))
(assert_return (invoke "grow" (i32.const 3)) (i32.const -1))
(assert_return (invoke "grow" (i32.const 1)) (i32.const 1))
(assert_return (invoke "grow" (i32.const 1)) (i32.const -1))
"#,
    );
    assert_eq!(report.executed, 3);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn an_imported_memory_with_no_exporter_maximum_grows_past_the_importers() {
    let report = run_wast(
        "spec_link_memory_unbounded",
        r#"
(module $M (memory (export "m") 1))
(register "M" $M)
(module (memory (import "M" "m") 1 2)
  (func (export "grow") (param i32) (result i32) local.get 0 memory.grow))
(assert_return (invoke "grow" (i32.const 3)) (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn an_unlinkable_module_that_traps_while_initializing_is_replayed() {
    // The data segment starts past the imported memory's only page. A type mismatch is the
    // host's to reject, so that case is skipped with its reason.
    let report = run_wast(
        "spec_link_unlinkable",
        r#"
(module $M (memory (export "m") 1))
(register "M" $M)
(assert_unlinkable
  (module (memory (import "M" "m") 1) (data (i32.const 65536) "x"))
  "out of bounds memory access")
(assert_unlinkable
  (module (func (import "M" "m") (param i32)))
  "incompatible import type")
"#,
    );
    assert_eq!(report.executed, 1, "{:?}", report.skipped);
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
}

#[test]
fn a_function_exported_from_an_import_is_called_through_the_host() {
    let report = run_wast(
        "spec_link_reexport",
        r#"
(module $M (func (export "f") (result i32) i32.const 7))
(register "M" $M)
(module $N (func $f (import "M" "f") (result i32)) (export "again" (func $f)))
(assert_return (invoke $N "again") (i32.const 7))
"#,
    );
    assert_eq!(report.executed, 1, "{:?}", report.skipped);
}

#[test]
fn unsupported_directives_are_skipped_with_a_reason() {
    let report = run_wast(
        "spec_skips",
        r#"
(module (func (export "id") (param i32) (result i32) local.get 0)
        (func (export "pair") (result i32 i32) i32.const 1 i32.const 2)
        (func (export "v") (param exnref) (result exnref) local.get 0))
(assert_return (invoke "id" (i32.const 5)) (i32.const 5))
(assert_return (invoke "pair") (i32.const 1) (i32.const 2))
(assert_return (invoke "v" (ref.null exn)) (ref.null exn))
(assert_invalid (module (func (result i32))) "type mismatch")
(module $imp (import "env" "g" (func (param i32)))
  (func (export "f") (result i32) i32.const 1))
(assert_return (invoke "f") (i32.const 1))
(register "imp" $imp)
"#,
    );
    // The first two assertions (the second a multi-value result) and the
    // `assert_invalid` (checked by validation) run.
    assert_eq!(report.executed, 3);
    let reasons = report.skipped.join("\n");
    for needle in ["refnull", "imports", "register"] {
        assert!(
            reasons.contains(needle),
            "no skip reason {needle:?} in:\n{reasons}"
        );
    }
    // 1 unsupported assertion + import module + its assertion + register.
    assert_eq!(report.skipped.len(), 4, "{reasons}");
}

/// A spec file that cannot be replayed yet because the transpiler rejects its
/// module. The test pins that reason: once the gap is fixed the assertion
/// fails and the entry must move to the plain list below.
#[allow(
    dead_code,
    reason = "no known gaps at the moment; kept to pin the next one"
)]
fn assert_known_gap(file: &str, report: &Report, reason: &str) {
    assert_eq!(
        report.executed, 0,
        "{file}: ran assertions despite a known gap"
    );
    assert!(
        report.skipped.iter().any(|s| s.contains(reason)),
        "{file}: known gap {reason:?} no longer reported (fixed? move it to the passing list):\n{:?}",
        report.skipped
    );
}

/// Running totals over the vendored spec tests. Atomics, because the tests run in
/// parallel and their per-file output interleaves; the sum is printed once at exit.
struct SpecTotals {
    executed: AtomicUsize,
    skipped: AtomicUsize,
    failed: AtomicUsize,
}

impl SpecTotals {
    const fn new() -> Self {
        Self {
            executed: AtomicUsize::new(0),
            skipped: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
        }
    }

    fn record(&self, report: &Report) {
        self.executed.fetch_add(report.executed, Ordering::Relaxed);
        self.skipped
            .fetch_add(report.skipped.len(), Ordering::Relaxed);
    }

    fn record_failure(&self) {
        self.failed.fetch_add(1, Ordering::Relaxed);
    }

    fn executed(&self) -> usize {
        self.executed.load(Ordering::Relaxed)
    }

    fn skipped(&self) -> usize {
        self.skipped.load(Ordering::Relaxed)
    }

    fn summary(&self) -> String {
        let (executed, skipped) = (self.executed(), self.skipped());
        let failed = self.failed.load(Ordering::Relaxed);
        // Skips count against the first rate; the second is over what actually ran. A test
        // that panics before its report exists is in neither; one that only misses its
        // skip pin is in both and in `failed`.
        let rate = |part: usize, whole: usize| {
            if whole == 0 {
                "n/a".to_string()
            } else {
                format!("{:.1}%", part as f64 * 100.0 / whole as f64)
            }
        };
        format!(
            "spec totals: {executed} executed, {skipped} skipped, {failed} failed \
             (pass rate {} of executed+skipped, {} of executed)",
            rate(executed, executed + skipped),
            rate(executed, executed),
        )
    }
}

static SPEC_TOTALS: SpecTotals = SpecTotals::new();

// The test harness has no after-all hook, so the totals are printed from `atexit`:
// libtest leaves through `exit`, once every test has finished.
#[expect(unsafe_code, reason = "libtest offers no after-all hook; see above")]
unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

extern "C" fn print_spec_totals() {
    // Not `eprintln!`: a failed write would panic, and unwinding out of `extern "C"` aborts.
    let _ = writeln!(std::io::stderr(), "{}", SPEC_TOTALS.summary());
}

/// Registers the `atexit` printer once, so only a run that replays a vendored file
/// prints totals.
fn register_spec_totals_printer() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        #[expect(unsafe_code, reason = "registering the exit hook; see `atexit`")]
        // SAFETY: `print_spec_totals` is a plain `extern "C"` fn that never unwinds.
        unsafe {
            atexit(print_spec_totals);
        }
    });
}

/// Counts a spec test as failed if it unwinds past this guard.
struct FailureGuard;

impl Drop for FailureGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            SPEC_TOTALS.record_failure();
        }
    }
}

/// Replay the vendored `tests/spec/<file>.wast` as the generated crate `name`, apply
/// `check` to the report and require the pinned number of skips.
fn replay_pinned(name: &str, file: &str, check: impl FnOnce(&Report)) {
    register_spec_totals_printer();
    let _guard = FailureGuard;
    let path = format!("{}/tests/spec/{file}.wast", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(path).expect("read vendored .wast");
    let report = run_wast(name, &src);
    SPEC_TOTALS.record(&report);
    check(&report);
    if let Err(why) = skips::check_skips(file, report.skipped.len()) {
        panic!("{why}");
    }
}

/// [`replay_pinned`] for a file that must execute at least one assertion.
fn replay_vendored(name: &str, file: &str) {
    replay_pinned(name, file, |report| {
        assert!(report.executed > 0, "{file}: nothing was executed");
    });
}

/// Replay a vendored `tests/spec/<file>.wast`.
macro_rules! spec_test {
    ($($name:ident => $file:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            replay_vendored(concat!("spec_", $file), $file);
        }
    )+};
}

/// Replay a vendored `tests/spec/<file>.wast` with `typed_traps` on: the traps the
/// option types (`unreachable`, indirect call type mismatch, call stack exhausted,
/// float->int conversion) are matched by their `Wasm2RsTrap` message, the rest by
/// their string payload as before.
macro_rules! typed_spec_test {
    ($($name:ident => $file:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            TYPED_TRAPS.set(true);
            replay_vendored(concat!("spec_typed_", $file), $file);
        }
    )+};
}

typed_spec_test! {
    typed_spec_unreachable => "unreachable",
    typed_spec_conversions => "conversions",
    typed_spec_call_indirect => "call_indirect",
    typed_spec_traps => "traps",
    typed_spec_call => "call",
    typed_spec_func => "func",
    typed_spec_i32 => "i32",
    typed_spec_float_exprs => "float_exprs",
    typed_spec_try_table => "try_table",
    typed_spec_throw => "throw",
}

/// Replay a vendored SIMD `tests/spec/<file>.wast` with `simd_intrinsics` on, so the
/// NEON/SSE2 lane helpers are checked against the same assertions as the scalar
/// loops. The float files listed are those with ops that have an intrinsic path.
macro_rules! simd_intrinsics_spec_test {
    ($($name:ident => $file:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            SIMD_INTRINSICS.set(true);
            replay_vendored(concat!("spec_simd_intrinsics_", $file), $file);
        }
    )+};
}

simd_intrinsics_spec_test! {
    simd_intrinsics_spec_i8x16_arith => "simd_i8x16_arith",
    simd_intrinsics_spec_i8x16_arith2 => "simd_i8x16_arith2",
    simd_intrinsics_spec_i8x16_cmp => "simd_i8x16_cmp",
    simd_intrinsics_spec_i8x16_sat_arith => "simd_i8x16_sat_arith",
    simd_intrinsics_spec_i16x8_arith => "simd_i16x8_arith",
    simd_intrinsics_spec_i16x8_arith2 => "simd_i16x8_arith2",
    simd_intrinsics_spec_i16x8_cmp => "simd_i16x8_cmp",
    simd_intrinsics_spec_i16x8_sat_arith => "simd_i16x8_sat_arith",
    simd_intrinsics_spec_i16x8_q15mulr_sat_s => "simd_i16x8_q15mulr_sat_s",
    simd_intrinsics_spec_i32x4_arith => "simd_i32x4_arith",
    simd_intrinsics_spec_i32x4_arith2 => "simd_i32x4_arith2",
    simd_intrinsics_spec_i32x4_cmp => "simd_i32x4_cmp",
    simd_intrinsics_spec_i64x2_arith => "simd_i64x2_arith",
    simd_intrinsics_spec_i64x2_arith2 => "simd_i64x2_arith2",
    simd_intrinsics_spec_i64x2_cmp => "simd_i64x2_cmp",
    simd_intrinsics_spec_f32x4 => "simd_f32x4",
    simd_intrinsics_spec_f32x4_arith => "simd_f32x4_arith",
    simd_intrinsics_spec_f32x4_rounding => "simd_f32x4_rounding",
    simd_intrinsics_spec_f64x2 => "simd_f64x2",
    simd_intrinsics_spec_f64x2_arith => "simd_f64x2_arith",
    simd_intrinsics_spec_f64x2_rounding => "simd_f64x2_rounding",
}

/// The threads-proposal files vendored under `tests/spec/threads/` (their names clash
/// with the merged-proposal files of the same name), plain and with `typed_traps` on:
/// the option types the shared-memory traps (misaligned / out-of-bounds atomic access).
macro_rules! threads_spec_test {
    ($($name:ident, $typed:ident => $file:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            replay_vendored(concat!("spec_threads_", $file), concat!("threads/", $file));
        }

        #[test]
        fn $typed() {
            TYPED_TRAPS.set(true);
            replay_vendored(concat!("spec_threads_typed_", $file), concat!("threads/", $file));
        }
    )+};
}

threads_spec_test! {
    spec_threads_atomic, typed_spec_threads_atomic => "atomic",
    spec_threads_memory, typed_spec_threads_memory => "memory",
    spec_threads_imports, typed_spec_threads_imports => "imports",
    spec_threads_exports, typed_spec_threads_exports => "exports",
}

/// Files whose module the transpiler rejects today (see `assert_known_gap`).
#[allow(
    unused_macros,
    reason = "no known gaps at the moment; kept to pin the next one"
)]
macro_rules! spec_known_gap {
    ($($name:ident => ($file:literal, $reason:literal)),+ $(,)?) => {$(
        #[test]
        fn $name() {
            replay_pinned(concat!("spec_", $file), $file, |report| {
                assert_known_gap($file, report, $reason);
            });
        }
    )+};
}

/// `type-canon` has no assertion: it checks that its recursive types transpile and
/// that the generated program compiles.
#[test]
fn spec_type_canon() {
    replay_pinned("spec_type-canon", "type-canon", |report| {
        assert_eq!(report.executed, 0, "type-canon has no assertion");
    });
}

spec_test! {
    spec_ref_eq => "ref_eq",
    spec_struct => "struct",
    spec_array => "array",
    spec_array_copy => "array_copy",
    spec_array_fill => "array_fill",
    spec_array_init_data => "array_init_data",
    spec_array_init_elem => "array_init_elem",
    spec_array_new_data => "array_new_data",
    spec_array_new_elem => "array_new_elem",
    spec_type_equivalence => "type-equivalence",
    spec_type_rec => "type-rec",
    spec_type_subtyping => "type-subtyping",
    spec_br_on_cast => "br_on_cast",
    spec_br_on_cast_fail => "br_on_cast_fail",
    spec_ref_cast => "ref_cast",
    spec_i31 => "i31",
    spec_extern => "extern",
    spec_ref_test => "ref_test",
    spec_ref_as_non_null => "ref_as_non_null",
    spec_wide_arithmetic => "wide-arithmetic",
    spec_br_table => "br_table",
    spec_global => "global",
    spec_elem => "elem",
    spec_data => "data",
    spec_ref_null => "ref_null",
    spec_unreached_valid => "unreached-valid",
    spec_stack => "stack",
    spec_i32 => "i32",
    spec_i64 => "i64",
    spec_f32 => "f32",
    spec_f64 => "f64",
    spec_conversions => "conversions",
    spec_f32_cmp => "f32_cmp",
    spec_f64_cmp => "f64_cmp",
    spec_f32_bitwise => "f32_bitwise",
    spec_f64_bitwise => "f64_bitwise",
    spec_int_literals => "int_literals",
    spec_float_misc => "float_misc",
    spec_block => "block",
    spec_loop => "loop",
    spec_if_ => "if",
    spec_br => "br",
    spec_br_if => "br_if",
    spec_unwind => "unwind",
    spec_return => "return",
    spec_nop => "nop",
    spec_unreachable => "unreachable",
    spec_local_get => "local_get",
    spec_local_set => "local_set",
    spec_local_tee => "local_tee",
    spec_load => "load",
    spec_store => "store",
    spec_endianness => "endianness",
    spec_forward => "forward",
    spec_fac => "fac",
    spec_left_to_right => "left-to-right",
    spec_labels => "labels",
    spec_switch => "switch",
    spec_call => "call",
    spec_address => "address",
    spec_address64 => "address64",
    spec_align => "align",
    spec_align64 => "align64",
    spec_bulk => "bulk",
    spec_table_get => "table_get",
    spec_table_get64 => "table_get64",
    spec_table_fill => "table_fill",
    spec_table_fill64 => "table_fill64",
    spec_ref_is_null => "ref_is_null",
    spec_memory_init => "memory_init",
    spec_memory_init64 => "memory_init64",
    spec_table_grow => "table_grow",
    spec_table_grow64 => "table_grow64",
    spec_table_size => "table_size",
    spec_table_size64 => "table_size64",
    spec_bulk64 => "bulk64",
    spec_call_indirect => "call_indirect",
    spec_call_indirect64 => "call_indirect64",
    spec_const => "const",
    spec_func_ptrs => "func_ptrs",
    spec_memory => "memory",
    spec_memory64 => "memory64",
    spec_memory_multi => "memory-multi",
    spec_memory_copy => "memory_copy",
    spec_memory_copy64 => "memory_copy64",
    spec_memory_fill => "memory_fill",
    spec_memory_fill64 => "memory_fill64",
    spec_memory_grow => "memory_grow",
    spec_memory_redundancy => "memory_redundancy",
    spec_memory_redundancy64 => "memory_redundancy64",
    spec_memory_trap => "memory_trap",
    spec_memory_trap64 => "memory_trap64",
    spec_select => "select",
    spec_start => "start",
    spec_table_copy => "table_copy",
    spec_table_copy64 => "table_copy64",
    spec_table_init => "table_init",
    spec_table_init64 => "table_init64",
    spec_table_set => "table_set",
    spec_table_set64 => "table_set64",
    spec_traps => "traps",
    spec_return_call => "return_call",
    spec_return_call_indirect => "return_call_indirect",
    spec_throw => "throw",
    spec_throw_ref => "throw_ref",
    spec_try_table => "try_table",
    spec_float_exprs => "float_exprs",
    spec_float_literals => "float_literals",
    spec_float_memory => "float_memory",
    spec_int_exprs => "int_exprs",
    spec_local_init => "local_init",
    spec_func => "func",
    spec_memory_size => "memory_size",
    spec_unreached_invalid => "unreached-invalid",
    spec_comments => "comments",
    spec_binary => "binary",
    spec_binary_leb128 => "binary-leb128",
    spec_custom => "custom",
    spec_exports => "exports",
    spec_call_ref => "call_ref",
    spec_return_call_ref => "return_call_ref",
    spec_br_on_null => "br_on_null",
    spec_br_on_non_null => "br_on_non_null",
    spec_ref_func => "ref_func",
    spec_imports => "imports",
    spec_imports2 => "imports2",
    spec_imports4 => "imports4",
    spec_linking => "linking",
    spec_table => "table",
    spec_binary_leb128_64 => "binary_leb128_64",
    spec_endianness64 => "endianness64",
    spec_float_memory64 => "float_memory64",
    spec_load64 => "load64",
    spec_memory_grow64 => "memory_grow64",
    spec_table64 => "table64",
    spec_table_sub => "table-sub",
    spec_table_copy_mixed => "table_copy_mixed",
    spec_ref => "ref",
    spec_utf8_custom_section_id => "utf8-custom-section-id",
    spec_utf8_import_field => "utf8-import-field",
    spec_utf8_import_module => "utf8-import-module",
    spec_binary0 => "binary0",
    spec_i16x8_relaxed_q15mulr_s => "i16x8_relaxed_q15mulr_s",
    spec_i8x16_relaxed_swizzle => "i8x16_relaxed_swizzle",
    spec_relaxed_dot_product => "relaxed_dot_product",
    spec_relaxed_laneselect => "relaxed_laneselect",
    spec_relaxed_madd_nmadd => "relaxed_madd_nmadd",
    spec_relaxed_min_max => "relaxed_min_max",
    spec_simd_address => "simd_address",
    spec_simd_align => "simd_align",
    spec_simd_bit_shift => "simd_bit_shift",
    spec_simd_bitwise => "simd_bitwise",
    spec_simd_boolean => "simd_boolean",
    spec_simd_const => "simd_const",
    spec_simd_conversions => "simd_conversions",
    spec_simd_f32x4 => "simd_f32x4",
    spec_simd_f32x4_arith => "simd_f32x4_arith",
    spec_simd_f32x4_cmp => "simd_f32x4_cmp",
    spec_simd_f32x4_pmin_pmax => "simd_f32x4_pmin_pmax",
    spec_simd_f32x4_rounding => "simd_f32x4_rounding",
    spec_simd_f64x2 => "simd_f64x2",
    spec_simd_f64x2_arith => "simd_f64x2_arith",
    spec_simd_f64x2_cmp => "simd_f64x2_cmp",
    spec_simd_f64x2_pmin_pmax => "simd_f64x2_pmin_pmax",
    spec_simd_f64x2_rounding => "simd_f64x2_rounding",
    spec_simd_i16x8_arith => "simd_i16x8_arith",
    spec_simd_i16x8_arith2 => "simd_i16x8_arith2",
    spec_simd_i16x8_cmp => "simd_i16x8_cmp",
    spec_simd_i16x8_extadd_pairwise_i8x16 => "simd_i16x8_extadd_pairwise_i8x16",
    spec_simd_i16x8_extmul_i8x16 => "simd_i16x8_extmul_i8x16",
    spec_simd_i16x8_q15mulr_sat_s => "simd_i16x8_q15mulr_sat_s",
    spec_simd_i16x8_sat_arith => "simd_i16x8_sat_arith",
    spec_simd_i32x4_arith => "simd_i32x4_arith",
    spec_simd_i32x4_arith2 => "simd_i32x4_arith2",
    spec_simd_i32x4_cmp => "simd_i32x4_cmp",
    spec_simd_i32x4_dot_i16x8 => "simd_i32x4_dot_i16x8",
    spec_simd_i32x4_extadd_pairwise_i16x8 => "simd_i32x4_extadd_pairwise_i16x8",
    spec_simd_i32x4_extmul_i16x8 => "simd_i32x4_extmul_i16x8",
    spec_simd_i32x4_trunc_sat_f32x4 => "simd_i32x4_trunc_sat_f32x4",
    spec_simd_i32x4_trunc_sat_f64x2 => "simd_i32x4_trunc_sat_f64x2",
    spec_simd_i64x2_arith => "simd_i64x2_arith",
    spec_simd_i64x2_arith2 => "simd_i64x2_arith2",
    spec_simd_i64x2_cmp => "simd_i64x2_cmp",
    spec_simd_i64x2_extmul_i32x4 => "simd_i64x2_extmul_i32x4",
    spec_simd_i8x16_arith => "simd_i8x16_arith",
    spec_simd_i8x16_arith2 => "simd_i8x16_arith2",
    spec_simd_i8x16_cmp => "simd_i8x16_cmp",
    spec_simd_i8x16_sat_arith => "simd_i8x16_sat_arith",
    spec_simd_int_to_int_extend => "simd_int_to_int_extend",
    spec_simd_lane => "simd_lane",
    spec_simd_load => "simd_load",
    spec_simd_load16_lane => "simd_load16_lane",
    spec_simd_load32_lane => "simd_load32_lane",
    spec_simd_load64_lane => "simd_load64_lane",
    spec_simd_load8_lane => "simd_load8_lane",
    spec_simd_load_extend => "simd_load_extend",
    spec_simd_load_splat => "simd_load_splat",
    spec_simd_load_zero => "simd_load_zero",
    spec_simd_select => "simd_select",
    spec_simd_splat => "simd_splat",
    spec_simd_store => "simd_store",
    spec_simd_store16_lane => "simd_store16_lane",
    spec_simd_store32_lane => "simd_store32_lane",
    spec_simd_store64_lane => "simd_store64_lane",
    spec_simd_store8_lane => "simd_store8_lane",
}

#[test]
fn assert_trap_checks_the_trap_kind() {
    let report = run_wast(
        "spec_trap_kind_ok",
        r#"
(module
  (func (export "div") (param i32 i32) (result i32) local.get 0 local.get 1 i32.div_s)
  (func (export "ovf") (param i32 i32) (result i32) local.get 0 local.get 1 i32.div_s)
  (func (export "unr") unreachable))
(assert_trap (invoke "div" (i32.const 1) (i32.const 0)) "integer divide by zero")
(assert_trap (invoke "ovf" (i32.const 0x80000000) (i32.const -1)) "integer overflow")
(assert_trap (invoke "unr") "unreachable")
"#,
    );
    assert_eq!(report.executed, 3);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn assert_trap_fails_when_the_trap_kind_differs() {
    // The call traps, but with `unreachable`, not a division by zero.
    run_wast(
        "spec_trap_kind_wrong",
        r#"
(module (func (export "unr") unreachable))
(assert_trap (invoke "unr") "integer divide by zero")
"#,
    );
}

#[test]
fn an_unmapped_trap_message_only_requires_a_trap() {
    let report = run_wast(
        "spec_trap_kind_unmapped",
        r#"
(module (func (export "unr") unreachable))
(assert_trap (invoke "unr") "some message the harness has no mapping for")
"#,
    );
    assert_eq!(report.executed, 1);
}

#[test]
fn assertions_after_a_skipped_state_change_are_skipped_not_replayed() {
    // `set` is called with a null `exnref`, which the harness cannot express, so the call that
    // would set the global is skipped. Replaying the later assertions against the
    // stale state would fail for a reason that is no bug in the transpiler.
    let report = run_wast(
        "spec_taint",
        r#"
(module (global $g (mut i32) (i32.const 0))
  (func (export "set") (param exnref) (global.set $g (i32.const 9)))
  (func (export "get") (result i32) global.get $g))
(invoke "set" (ref.null exn))
(assert_return (invoke "get") (i32.const 9))
"#,
    );
    assert_eq!(report.executed, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.contains("an earlier call was skipped")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn a_skipped_call_does_not_taint_the_next_module() {
    let report = run_wast(
        "spec_taint_next_module",
        r#"
(module (func (export "set") (param exnref)))
(invoke "set" (ref.null exn))
(module (func (export "one") (result i32) i32.const 1))
(assert_return (invoke "one") (i32.const 1))
"#,
    );
    assert_eq!(report.executed, 1);
}

const REF_MODULE: &str = r#"
(module (table $t 2 externref)
  (func $f)
  (elem declare func $f)
  (func (export "set") (param i32 externref) (table.set $t (local.get 0) (local.get 1)))
  (func (export "get") (param i32) (result externref) (table.get $t (local.get 0)))
  (func (export "isnull") (param externref) (result i32) (ref.is_null (local.get 0)))
  (func (export "fn") (result funcref) (ref.func $f)))
"#;

#[test]
fn reference_arguments_and_results_are_replayed() {
    let report = run_wast(
        "spec_refs",
        &format!(
            r#"{REF_MODULE}
(invoke "set" (i32.const 0) (ref.extern 7))
(assert_return (invoke "get" (i32.const 0)) (ref.extern 7))
(assert_return (invoke "get" (i32.const 0)) (ref.extern))
(assert_return (invoke "get" (i32.const 1)) (ref.null extern))
(assert_return (invoke "isnull" (ref.null extern)) (i32.const 1))
(assert_return (invoke "isnull" (ref.extern 3)) (i32.const 0))
(assert_return (invoke "fn") (ref.func))
(assert_return (invoke "fn") (ref.func 0))
"#
        ),
    );
    assert_eq!(report.executed, 8);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_wrong_reference_result_fails() {
    run_wast(
        "spec_refs_wrong",
        &format!(
            r#"{REF_MODULE}
(invoke "set" (i32.const 0) (ref.extern 7))
(assert_return (invoke "get" (i32.const 0)) (ref.extern 8))
"#
        ),
    );
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_null_where_a_reference_is_expected_fails() {
    run_wast(
        "spec_refs_null_not_ref",
        &format!(
            r#"{REF_MODULE}
(assert_return (invoke "get" (i32.const 0)) (ref.extern))
"#
        ),
    );
}

#[test]
fn an_overflowing_bulk_range_counts_as_out_of_bounds() {
    // The destination is a "negative" i32, a huge address: the range arithmetic
    // overflows before the slice bounds check, which is still a trap.
    let report = run_wast(
        "spec_trap_overflow",
        r#"
(module (memory 1) (data $d "ab")
  (func (export "init") (param i32)
    (memory.init $d (local.get 0) (i32.const 0) (i32.const 2))))
(assert_trap (invoke "init" (i32.const -1)) "out of bounds memory access")
"#,
    );
    assert_eq!(report.executed, 1);
}

#[test]
fn v128_arguments_and_results_are_replayed() {
    let report = run_wast(
        "spec_v128",
        r#"
(module
  (func (export "id") (param v128) (result v128) local.get 0)
  (func (export "f32") (param v128) (result v128) (f32x4.add (local.get 0) (v128.const f32x4 nan nan 0 0))))
(assert_return (invoke "id" (v128.const i32x4 1 2 3 4)) (v128.const i32x4 1 2 3 4))
(assert_return (invoke "id" (v128.const i8x16 -1 0 1 2 3 4 5 6 7 8 9 10 11 12 13 -128))
               (v128.const i8x16 -1 0 1 2 3 4 5 6 7 8 9 10 11 12 13 -128))
(assert_return (invoke "id" (v128.const i64x2 -1 5)) (v128.const i16x8 -1 -1 -1 -1 5 0 0 0))
(assert_return (invoke "f32" (v128.const f32x4 1 2 3 4))
               (v128.const f32x4 nan:canonical nan:arithmetic 3 4))
"#,
    );
    assert_eq!(report.executed, 4);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_wrong_v128_result_fails() {
    run_wast(
        "spec_v128_wrong",
        r#"
(module (func (export "id") (param v128) (result v128) local.get 0))
(assert_return (invoke "id" (v128.const i32x4 1 2 3 4)) (v128.const i32x4 1 2 3 5))
"#,
    );
}

#[test]
#[should_panic(expected = "generated program assertions failed")]
fn a_non_canonical_nan_lane_does_not_satisfy_nan_canonical_in_a_v128() {
    run_wast(
        "spec_v128_nan_lane",
        r#"
(module (func (export "id") (param v128) (result v128) local.get 0))
(assert_return (invoke "id" (v128.const f32x4 nan:0x200000 0 0 0))
               (v128.const f32x4 nan:canonical 0 0 0))
"#,
    );
}

#[test]
fn a_spectest_shared_memory_import_is_replayed() {
    // The host builds the `SharedMemory` (1 page, as `spectest.shared_memory`) and the
    // module's atomics run on it; with a host import too, the memory comes first.
    let report = run_wast(
        "spec_shared_memory_import",
        r#"
(module
  (import "spectest" "shared_memory" (memory 1 2 shared))
  (func (export "rmw") (result i32) (i32.atomic.rmw.add (i32.const 0) (i32.const 5)))
  (func (export "get") (result i32) (i32.atomic.load (i32.const 0))))
(assert_return (invoke "rmw") (i32.const 0))
(assert_return (invoke "get") (i32.const 5))
(module
  (import "spectest" "shared_memory" (memory 1 2 shared))
  (import "spectest" "print_i32" (func (param i32)))
  (func (export "get") (result i32) (i32.atomic.load (i32.const 0))))
(assert_return (invoke "get") (i32.const 0))
"#,
    );
    assert_eq!(report.executed, 3);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn an_i31_expectation_runs_on_a_module_without_struct_or_array_types() {
    let report = run_wast(
        "spec_gc_i31_only",
        r#"
(module (func (export "i31") (result (ref i31)) (ref.i31 (i32.const 7))))
(assert_return (invoke "i31") (ref.i31))
"#,
    );
    assert_eq!(report.executed, 1);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

#[test]
fn spec_totals_add_up_and_print_the_pass_rate() {
    let totals = SpecTotals::new();
    let report = |executed, skipped: usize| Report {
        executed,
        skipped: vec!["skipped".into(); skipped],
    };
    totals.record(&report(90, 5));
    totals.record(&report(10, 5));
    assert_eq!(totals.executed(), 100);
    assert_eq!(totals.skipped(), 10);
    let line = totals.summary();
    assert!(
        line.contains("100 executed, 10 skipped, 0 failed"),
        "{line}"
    );
    assert!(line.contains("90.9% of executed+skipped"), "{line}");
    assert!(line.contains("100.0% of executed"), "{line}");
}

#[test]
fn spec_totals_of_an_empty_run_do_not_divide_by_zero() {
    let line = SpecTotals::new().summary();
    assert!(line.contains("0 executed, 0 skipped, 0 failed"), "{line}");
    assert!(line.contains("n/a"), "{line}");
}

#[test]
fn spec_totals_count_failed_tests() {
    let totals = SpecTotals::new();
    totals.record_failure();
    totals.record_failure();
    assert!(
        totals.summary().contains("2 failed"),
        "{}",
        totals.summary()
    );
}
