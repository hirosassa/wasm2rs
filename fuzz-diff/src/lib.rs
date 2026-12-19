//! Differential fuzzing of wasm2rs against wasmtime.
//!
//! A module is run twice: by wasmtime (the reference) and as the Rust that wasm2rs
//! generates for it. Each exported function is called with fixed arguments, then
//! the linear memory is hashed. Both runs print the same line-per-event report,
//! and any difference between the two reports is a bug in one of them.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use wasmparser::{ExternalKind, Parser, Payload, ValType};

/// Fuel for one exported call in wasmtime; a call that exhausts it makes the module
/// unusable for comparison (the Rust side has no fuel and could loop forever).
const FUEL: u64 = 2_000_000;

/// Argument values tried for integers, picked by call and parameter position.
const INTS: [i64; 10] = [
    0,
    1,
    -1,
    2,
    7,
    255,
    65_536,
    i32::MAX as i64,
    i32::MIN as i64,
    i64::MAX,
];
/// Bit patterns tried for floats (as `f64`; `f32` uses the matching `f32` bits).
const FLOATS: [f64; 8] = [0.0, -0.0, 1.0, -1.5, 3.0e9, f64::INFINITY, f64::NAN, 0.1];

/// An exported function the harness can call: numeric parameters and results only.
#[derive(Debug, Clone, PartialEq)]
pub struct Export {
    pub name: String,
    /// Absolute function index (there are no imports, so also the defined index).
    pub index: u32,
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// The result of comparing the two runs of one module.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Match,
    /// The module cannot be compared (reason given); not a finding.
    Skip(String),
    /// The reports differ.
    Mismatch {
        wasmtime: String,
        wasm2rs: String,
    },
    /// wasm2rs rejected the module (`Unsupported`) — worth a look, not a wrong result.
    Unsupported(String),
    /// wasm2rs produced code that does not compile (or crashed outright).
    Broken(String),
}

/// Compare two reports.
pub fn compare(wasmtime: &str, wasm2rs: &str) -> Verdict {
    if wasmtime == wasm2rs {
        Verdict::Match
    } else {
        Verdict::Mismatch {
            wasmtime: wasmtime.to_string(),
            wasm2rs: wasm2rs.to_string(),
        }
    }
}

fn numeric(t: ValType) -> bool {
    matches!(t, ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64)
}

/// The module's exported functions that take and return only numbers, whether it
/// has an exported memory 0, and whether it imports anything (such modules are skipped).
pub fn inspect(wasm: &[u8]) -> Result<(Vec<Export>, Option<String>, bool), String> {
    let mut types = Vec::new();
    let mut funcs = Vec::new();
    let mut exports = Vec::new();
    let mut memory: Option<String> = None;
    let mut imports = false;
    for payload in Parser::new(0).parse_all(wasm) {
        match payload.map_err(|e| e.to_string())? {
            Payload::TypeSection(r) => {
                for group in r {
                    for sub in group.map_err(|e| e.to_string())?.types() {
                        types.push(match &sub.composite_type.inner {
                            wasmparser::CompositeInnerType::Func(f) => {
                                Some((f.params().to_vec(), f.results().to_vec()))
                            }
                            _ => None,
                        });
                    }
                }
            }
            Payload::ImportSection(r) => imports = r.count() > 0,
            Payload::FunctionSection(r) => {
                for t in r {
                    funcs.push(t.map_err(|e| e.to_string())?);
                }
            }
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.map_err(|e| e.to_string())?;
                    match e.kind {
                        ExternalKind::Func => exports.push((e.name.to_string(), e.index)),
                        // Only memory 0 can be hashed on both sides, and only if exported.
                        ExternalKind::Memory if e.index == 0 => memory = Some(e.name.to_string()),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (name, index) in exports {
        let sig = funcs
            .get(index as usize)
            .and_then(|t| types.get(*t as usize))
            .and_then(Option::as_ref);
        if let Some((params, results)) = sig
            && params.iter().chain(results).all(|t| numeric(*t))
        {
            out.push(Export {
                name,
                index,
                params: params.clone(),
                results: results.clone(),
            });
        }
    }
    Ok((out, memory, imports))
}

/// The `n`th argument value for parameter `p` of call `c`, as raw bits.
fn arg_bits(c: usize, p: usize, t: ValType, round: usize) -> u64 {
    let pick = c
        .wrapping_mul(7)
        .wrapping_add(p.wrapping_mul(3))
        .wrapping_add(round * 5);
    match t {
        ValType::I32 => INTS[pick % INTS.len()] as i32 as u32 as u64,
        ValType::I64 => INTS[pick % INTS.len()] as u64,
        ValType::F32 => (FLOATS[pick % FLOATS.len()] as f32).to_bits() as u64,
        _ => FLOATS[pick % FLOATS.len()].to_bits(),
    }
}

/// The report line for one value: floats that are NaN print `nan` (payloads are
/// not deterministic across implementations).
fn fmt_val(t: ValType, bits: u64) -> String {
    match t {
        ValType::I32 => format!("i32:{}", bits as u32 as i32),
        ValType::I64 => format!("i64:{}", bits as i64),
        ValType::F32 if f32::from_bits(bits as u32).is_nan() => "f32:nan".into(),
        ValType::F32 => format!("f32:{:08x}", bits as u32),
        _ if f64::from_bits(bits).is_nan() => "f64:nan".into(),
        _ => format!("f64:{bits:016x}"),
    }
}

const ROUNDS: usize = 2;

/// How long the generated program may run before it counts as stuck.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Run `wasm` under wasmtime and build the report; `Err` means "cannot compare".
pub fn run_wasmtime(
    wasm: &[u8],
    exports: &[Export],
    memory: Option<&str>,
) -> Result<String, String> {
    use wasmtime::{Engine, Instance, Module, SharedMemory, Store, Trap, Val};
    let mut cfg = wasmtime::Config::new();
    cfg.consume_fuel(true);
    // A module that defines a shared memory (the threads profile) cannot be
    // instantiated with this off, which would read as an init trap.
    cfg.shared_memory(true);
    let engine = Engine::new(&cfg).map_err(|e| e.to_string())?;
    let module = Module::new(&engine, wasm).map_err(|e| format!("wasmtime rejects: {e}"))?;
    let mut store = Store::new(&engine, ());
    let mut out = String::new();
    store.set_fuel(FUEL).map_err(|e| e.to_string())?;
    let instance = match Instance::new(&mut store, &module, &[]) {
        Ok(i) => i,
        Err(e) => {
            return match e.downcast_ref::<Trap>() {
                Some(Trap::OutOfFuel | Trap::StackOverflow) => Err(format!("init: {e}")),
                _ => Ok("init-trap\n".to_string()),
            };
        }
    };
    for round in 0..ROUNDS {
        for (c, ex) in exports.iter().enumerate() {
            let Some(func) = instance.get_func(&mut store, &ex.name) else {
                return Err(format!("no export {}", ex.name));
            };
            let args: Vec<Val> = ex
                .params
                .iter()
                .enumerate()
                .map(|(p, t)| {
                    let b = arg_bits(c, p, *t, round);
                    match t {
                        ValType::I32 => Val::I32(b as u32 as i32),
                        ValType::I64 => Val::I64(b as i64),
                        ValType::F32 => Val::F32(b as u32),
                        _ => Val::F64(b),
                    }
                })
                .collect();
            let mut results = vec![Val::I32(0); ex.results.len()];
            store.set_fuel(FUEL).map_err(|e| e.to_string())?;
            match func.call(&mut store, &args, &mut results) {
                Ok(()) => {
                    let vals: Vec<String> = ex
                        .results
                        .iter()
                        .zip(&results)
                        .map(|(t, v)| match v {
                            Val::I32(x) => fmt_val(*t, *x as u32 as u64),
                            Val::I64(x) => fmt_val(*t, *x as u64),
                            Val::F32(x) => fmt_val(*t, u64::from(*x)),
                            Val::F64(x) => fmt_val(*t, *x),
                            _ => "?".into(),
                        })
                        .collect();
                    let _ = writeln!(out, "{round}.{} ok {}", ex.index, vals.join(" "));
                }
                Err(e) => match e.downcast_ref::<Trap>() {
                    Some(Trap::OutOfFuel | Trap::StackOverflow) => {
                        return Err(format!("call {}: {e}", ex.name));
                    }
                    trap => {
                        let _ = writeln!(
                            out,
                            "{round}.{} trap {}",
                            ex.index,
                            wasmtime_kind(trap.copied())
                        );
                    }
                },
            }
        }
    }
    if let Some(name) = memory {
        let hash = match instance.get_memory(&mut store, name) {
            Some(mem) => fnv(mem.data(&store)),
            None => {
                // A shared memory is a different export kind.
                let shared: SharedMemory = instance
                    .get_shared_memory(&mut store, name)
                    .ok_or("memory 0 is not exported")?;
                let bytes: Vec<u8> = shared
                    .data()
                    .iter()
                    // SAFETY: the instance has finished running and nothing else
                    // holds this memory, so the read cannot race.
                    .map(|cell| unsafe { *cell.get() })
                    .collect();
                fnv(&bytes)
            }
        };
        let _ = writeln!(out, "memory {hash}");
    }
    Ok(out)
}

/// Trap kinds as the report spells them, paired with the `Wasm2RsTrap` variant that
/// raises each (typed traps are on by default). A trap that reaches neither side of a
/// pair is `other` — which also exposes an untyped Rust panic standing in for a trap.
///
/// Table traps share `table-trap`: an out-of-range `call_indirect` index is "undefined
/// element" to wasmtime but a type mismatch to wasm2rs, and both are a trap.
///
/// A misaligned atomic access shares `memory-oob`: when it is also out of bounds the spec
/// checks alignment first (wasm2rs) while wasmtime reports the bounds, and both are a trap.
const KINDS: [(&str, &str); 10] = [
    ("Unreachable", "unreachable"),
    ("IndirectCallTypeMismatch", "table-trap"),
    ("InvalidConversionToInteger", "invalid-conv"),
    ("IntegerOverflow", "int-overflow"),
    ("IntegerDivideByZero", "div-zero"),
    ("OutOfBoundsMemoryAccess", "memory-oob"),
    ("OutOfBoundsTableAccess", "table-trap"),
    ("UnalignedAtomicAccess", "memory-oob"),
    ("NullReference", "null-ref"),
    ("CastFailure", "cast-failure"),
];

/// The report kind of a wasmtime trap (`None`: the error was not a `Trap`).
fn wasmtime_kind(trap: Option<wasmtime::Trap>) -> &'static str {
    use wasmtime::Trap;
    match trap {
        Some(Trap::UnreachableCodeReached) => "unreachable",
        Some(Trap::IndirectCallToNull | Trap::BadSignature | Trap::TableOutOfBounds) => "table-trap",
        Some(Trap::BadConversionToInteger) => "invalid-conv",
        Some(Trap::IntegerOverflow) => "int-overflow",
        Some(Trap::IntegerDivisionByZero) => "div-zero",
        Some(Trap::MemoryOutOfBounds) => "memory-oob",
        Some(Trap::HeapMisaligned) => "memory-oob",
        Some(Trap::NullReference) => "null-ref",
        Some(Trap::CastFailure) => "cast-failure",
        _ => "other",
    }
}

/// Rust source of the `kind` expression naming a `catch_unwind` payload `p`.
fn rust_kind_expr(generated: &str) -> String {
    if !generated.contains("pub enum Wasm2RsTrap") {
        return "\"other\"".to_string();
    }
    // The enum holds only the variants the helpers raise, so a missing one is skipped.
    let arms: String = KINDS
        .iter()
        .filter(|(variant, _)| generated.contains(&format!("    {variant},")))
        .map(|(variant, kind)| format!("Some(Wasm2RsTrap::{variant}) => \"{kind}\", "))
        .collect();
    format!("match p.downcast_ref::<Wasm2RsTrap>() {{ {arms}_ => \"other\" }}")
}

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{}:{h:016x}", bytes.len())
}

/// The generated Rust plus a `main` that prints the same report as
/// [`run_wasmtime`].
pub fn rust_program(generated: &str, exports: &[Export], has_memory: bool) -> String {
    let stateful = generated.contains("pub struct Instance");
    let kind = rust_kind_expr(generated);
    let mut body = String::new();
    for round in 0..ROUNDS {
        for (c, ex) in exports.iter().enumerate() {
            let args: Vec<String> = ex
                .params
                .iter()
                .enumerate()
                .map(|(p, t)| {
                    let b = arg_bits(c, p, *t, round);
                    match t {
                        ValType::I32 => format!("{}u32 as i32", b as u32),
                        ValType::I64 => format!("{b}u64 as i64"),
                        ValType::F32 => format!("f32::from_bits({})", b as u32),
                        _ => format!("f64::from_bits({b})"),
                    }
                })
                .collect();
            let call = if stateful {
                format!("inst.func{}({})", ex.index, args.join(", "))
            } else {
                format!("func{}({})", ex.index, args.join(", "))
            };
            let names: Vec<String> = (0..ex.results.len()).map(|i| format!("r{i}")).collect();
            let pat = match names.len() {
                0 => "_".to_string(),
                1 => names[0].clone(),
                _ => format!("({})", names.join(", ")),
            };
            let shown: Vec<String> = ex
                .results
                .iter()
                .zip(&names)
                .map(|(t, n)| match t {
                    ValType::I32 => format!("format!(\"i32:{{}}\", {n})"),
                    ValType::I64 => format!("format!(\"i64:{{}}\", {n})"),
                    ValType::F32 => format!(
                        "if {n}.is_nan() {{ \"f32:nan\".to_string() }} else {{ format!(\"f32:{{:08x}}\", {n}.to_bits()) }}"
                    ),
                    _ => format!(
                        "if {n}.is_nan() {{ \"f64:nan\".to_string() }} else {{ format!(\"f64:{{:016x}}\", {n}.to_bits()) }}"
                    ),
                })
                .collect();
            let _ = writeln!(
                body,
                "    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {call})) {{\n        \
                 Ok({pat}) => println!(\"{round}.{} ok {{}}\", [{}].iter().map(|s: &String| s.as_str()).collect::<Vec<&str>>().join(\" \")),\n        \
                 Err(p) => println!(\"{round}.{} trap {{}}\", {kind}),\n    }}",
                ex.index,
                shown.join(", "),
                ex.index
            );
        }
    }
    let new = if stateful {
        "    let mut inst = match std::panic::catch_unwind(Instance::new) {\n        Ok(i) => i,\n        Err(_) => { println!(\"init-trap\"); return; }\n    };\n"
    } else {
        ""
    };
    // A shared memory is a `memory` field read through `bytes()`; the `memory()`
    // accessor exists only on an unshared module. `SharedBytes` indexes only by
    // `Range`, hence the explicit range.
    let read_memory = if generated.contains("    memory: SharedMemory,") {
        "    let shared = inst.memory.bytes();\n    let m = &shared[0..shared.len()];\n"
    } else {
        "    let m = inst.memory();\n"
    };
    let mem = if has_memory && stateful {
        format!(
            "    let mut h: u64 = 0xcbf29ce484222325;\n{read_memory}    for b in m.iter() {{ h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3); }}\n    println!(\"memory {{}}:{{:016x}}\", m.len(), h);\n"
        )
    } else {
        String::new()
    };
    format!(
        "{generated}\nfn run() {{\n{new}{body}{mem}}}\n\
         fn main() {{\n    std::panic::set_hook(Box::new(|_| {{}}));\n    \
         std::thread::Builder::new().stack_size(512 << 20).spawn(run).unwrap().join().unwrap();\n}}\n"
    )
}

/// Transpile, compile (in `work`) and run `wasm2rs`'s version, returning its report.
pub fn run_wasm2rs(
    wasm: &[u8],
    exports: &[Export],
    has_memory: bool,
    work: &Path,
) -> Result<String, Verdict> {
    // `FUZZ_OUTLINE=N` runs the same modules through `TranspileOptions::outline` (a small N
    // outlines even these short bodies), so wasmtime checks that the closures change nothing.
    let number = |var: &str| -> usize {
        std::env::var(var).map_or(0, |n| {
            n.parse()
                .unwrap_or_else(|_| panic!("{var} is not a number: {n}"))
        })
    };
    let outline = number("FUZZ_OUTLINE");
    // `FUZZ_CGU=N` likewise runs them through `TranspileOptions::cgu` (`N = 2`: a module per two
    // functions), so wasmtime checks that free functions in modules change nothing.
    // `FUZZ_SPLIT_CRATES=N` builds them as `N` crates (`wasm2rs::split_crates`; it implies `--cgu`).
    let split_crates = number("FUZZ_SPLIT_CRATES");
    let cgu = number("FUZZ_CGU");
    let cgu = if split_crates > 0 && cgu == 0 { 2 } else { cgu };
    // `FUZZ_FUEL=1` turns on `--fuel` and `--epoch` (default budget: unlimited), so wasmtime
    // checks that the moved entry checkpoints change nothing observable.
    let metered = std::env::var_os("FUZZ_FUEL").is_some();
    let generated = match wasm2rs::transpile_with_options(
        wasm,
        &wasm2rs::TranspileOptions::default()
            .with_outline(outline)
            .with_cgu(cgu)
            .with_fuel(metered)
            .with_epoch(metered),
    ) {
        Ok(g) => g,
        // A function-body rejection arrives wrapped in `InFunction`.
        Err(e) => match e.root() {
            wasm2rs::TranspileError::Unsupported(m) => return Err(Verdict::Unsupported(m.feature.clone())),
            _ => return Err(Verdict::Broken(format!("transpile: {e}"))),
        },
    };
    let program = rust_program(&generated, exports, has_memory);
    std::fs::create_dir_all(work).map_err(|e| Verdict::Skip(e.to_string()))?;
    let bin = work.join("gen");
    let compile = |name: &str, src: &str, externs: &[String], lib: bool| -> Result<(), Verdict> {
        let path = work.join(format!("{name}.rs"));
        std::fs::write(&path, src).map_err(|e| Verdict::Skip(e.to_string()))?;
        let mut cmd = Command::new("rustc");
        cmd.args(["--edition", "2024", "-C", "opt-level=0", "-A", "warnings"])
            .arg("-L")
            .arg(work);
        if lib {
            cmd.args(["--crate-type=lib", "--crate-name", name]);
        }
        for e in externs {
            cmd.arg("--extern").arg(format!("{e}={}", work.join(format!("lib{e}.rlib")).display()));
        }
        cmd.arg(&path).arg("-o").arg(if lib {
            work.join(format!("lib{name}.rlib"))
        } else {
            bin.clone()
        });
        let out = cmd.output().map_err(|e| Verdict::Skip(e.to_string()))?;
        if out.status.success() {
            return Ok(());
        }
        Err(Verdict::Broken(format!(
            "does not compile ({name}):\n{}",
            String::from_utf8_lossy(&out.stderr)
        )))
    };
    if split_crates > 0 {
        let crates = wasm2rs::split_crates(&generated, split_crates)
            .map_err(|e| Verdict::Broken(format!("split_crates: {e}")))?;
        let main = program
            .strip_prefix(generated.as_str())
            .ok_or_else(|| Verdict::Skip("rust_program no longer starts with the source".into()))?;
        for (i, c) in crates.iter().enumerate() {
            if i + 1 == crates.len() {
                compile("top", &format!("{}{main}", c.source), &c.deps, false)?;
            } else {
                compile(&c.name, &c.source, &c.deps, true)?;
            }
        }
    } else {
        compile("gen", &program, &[], false)?;
    }
    // The generated program has no fuel; one that outlives wasmtime's run by this
    // much is stuck, which is a finding in its own right.
    let stdout_path = work.join("stdout");
    let mut child = Command::new(&bin)
        .stdout(std::fs::File::create(&stdout_path).map_err(|e| Verdict::Skip(e.to_string()))?)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| Verdict::Skip(e.to_string()))?;
    let deadline = std::time::Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                child.kill().ok();
                child.wait().ok();
                return Err(Verdict::Broken(format!(
                    "timed out after {TIMEOUT:?} (wasmtime finished); stdout so far:\n{}",
                    std::fs::read_to_string(&stdout_path).unwrap_or_default()
                )));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => return Err(Verdict::Skip(e.to_string())),
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut e) = child.stderr.take() {
            std::io::Read::read_to_string(&mut e, &mut stderr).ok();
        }
        return Err(Verdict::Broken(format!(
            "crashed: {stderr}\nstdout so far:\n{stdout}"
        )));
    }
    Ok(stdout)
}

/// Run `wasm` through both implementations and compare. `work` is a scratch dir.
pub fn differential(wasm: &[u8], work: &Path) -> Verdict {
    let (exports, memory, imports) = match inspect(wasm) {
        Ok(x) => x,
        Err(e) => return Verdict::Skip(format!("parse: {e}")),
    };
    if imports {
        return Verdict::Skip("imports".into());
    }
    let reference = match run_wasmtime(wasm, &exports, memory.as_deref()) {
        Ok(r) => r,
        Err(e) => return Verdict::Skip(e),
    };
    match run_wasm2rs(wasm, &exports, memory.is_some(), work) {
        Ok(actual) => compare(&reference, &actual),
        Err(v) => v,
    }
}

/// Which wasm-smith feature set [`generate_with`] enables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Base,
    Memory64,
    MultiMemory,
    MultiTable,
    Simd,
    TailCall,
    ExtendedConst,
    Exceptions,
    Threads,
    WideArithmetic,
}

impl Profile {
    pub const ALL: [Profile; 10] = [
        Profile::Base,
        Profile::Memory64,
        Profile::MultiMemory,
        Profile::MultiTable,
        Profile::Simd,
        Profile::TailCall,
        Profile::ExtendedConst,
        Profile::Exceptions,
        Profile::Threads,
        Profile::WideArithmetic,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Base => "base",
            Profile::Memory64 => "memory64",
            Profile::MultiMemory => "multi-memory",
            Profile::MultiTable => "multi-table",
            Profile::Simd => "simd",
            Profile::TailCall => "tail-call",
            Profile::ExtendedConst => "extended-const",
            Profile::Exceptions => "exceptions",
            Profile::Threads => "threads",
            Profile::WideArithmetic => "wide-arithmetic",
        }
    }
}

impl std::str::FromStr for Profile {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Profile::ALL
            .into_iter()
            .find(|p| p.name() == s)
            .ok_or_else(|| format!("unknown profile `{s}`"))
    }
}

/// A deterministic module for `seed` under the feature set of `profile`.
pub fn generate_with(seed: u64, profile: Profile) -> Option<Vec<u8>> {
    generate_inner(seed, profile)
}

/// A deterministic module for `seed`: MVP plus multi-value, bulk memory, reference
/// types and the sign-extension / saturating-conversion operators, no imports,
/// small and without start-function surprises.
pub fn generate(seed: u64) -> Option<Vec<u8>> {
    generate_inner(seed, Profile::Base)
}

fn generate_inner(seed: u64, profile: Profile) -> Option<Vec<u8>> {
    use arbitrary::Unstructured;
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let bytes: Vec<u8> = (0..8192)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    let mut u = Unstructured::new(&bytes);
    let cfg = wasm_smith::Config {
        max_imports: 0,
        max_instructions: 150,
        max_funcs: 8,
        max_memory32_bytes: 4 * 65_536,
        max_table_elements: 100,
        export_everything: true,
        memory_max_size_required: true,
        table_max_size_required: true,
        simd_enabled: profile == Profile::Simd,
        relaxed_simd_enabled: false,
        threads_enabled: profile == Profile::Threads,
        exceptions_enabled: profile == Profile::Exceptions,
        gc_enabled: false,
        memory64_enabled: profile == Profile::Memory64,
        tail_call_enabled: profile == Profile::TailCall,
        wide_arithmetic_enabled: profile == Profile::WideArithmetic,
        extended_const_enabled: profile == Profile::ExtendedConst,
        max_memories: if profile == Profile::MultiMemory {
            3
        } else {
            1
        },
        max_tables: if profile == Profile::MultiTable { 3 } else { 1 },
        ..Default::default()
    };
    let module = wasm_smith::Module::new(cfg, &mut u).ok()?;
    Some(module.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("wasm2rs-fuzz-diff-{name}-{}", std::process::id()))
    }

    fn check(name: &str, wat: &str) -> Verdict {
        differential(&wat::parse_str(wat).unwrap(), &scratch(name))
    }

    const TRAPS: &str = r#"(module (memory (export "m") 1)
        (func (export "div") (param i32) (result i32) i32.const 1 local.get 0 i32.div_u)
        (func (export "oob") (result i32) i32.const 65536 i32.load)
        (func (export "order") (param i32) (result i32)
            i32.const 65536 i32.load i32.const 1 local.get 0 i32.div_u i32.add))"#;

    #[test]
    fn a_trap_is_reported_with_its_kind_on_both_sides() {
        let wasm = wat::parse_str(TRAPS).unwrap();
        let (exports, memory, _) = inspect(&wasm).unwrap();
        let report = run_wasmtime(&wasm, &exports, memory.as_deref()).unwrap();
        assert!(report.contains(" trap div-zero\n"), "{report}");
        assert!(report.contains(" trap memory-oob\n"), "{report}");
        assert_eq!(check("kinds", TRAPS), Verdict::Match);
    }

    #[test]
    fn two_different_trap_kinds_do_not_compare_equal() {
        assert!(matches!(
            compare("0.0 trap memory-oob\n", "0.0 trap div-zero\n"),
            Verdict::Mismatch { .. }
        ));
    }

    /// Count a generated module's memories, tables and 64-bit memories.
    fn shape(wasm: &[u8]) -> (usize, usize, usize) {
        let (mut mems, mut tables, mut wide) = (0, 0, 0);
        for payload in Parser::new(0).parse_all(wasm) {
            match payload.unwrap() {
                Payload::MemorySection(r) => {
                    for m in r {
                        mems += 1;
                        wide += usize::from(m.unwrap().memory64);
                    }
                }
                Payload::TableSection(r) => tables += r.count() as usize,
                _ => {}
            }
        }
        (mems, tables, wide)
    }

    fn first_where(profile: Profile, pred: impl Fn((usize, usize, usize)) -> bool) -> bool {
        (0..200).any(|seed| generate_with(seed, profile).is_some_and(|w| pred(shape(&w))))
    }

    #[test]
    fn the_base_profile_is_the_default_generator() {
        for seed in 0..20 {
            assert_eq!(generate_with(seed, Profile::Base), generate(seed));
        }
    }

    #[test]
    fn the_memory64_profile_generates_64_bit_memories() {
        assert!(first_where(Profile::Memory64, |(_, _, wide)| wide > 0));
    }

    #[test]
    fn the_multi_memory_profile_generates_several_memories() {
        assert!(first_where(Profile::MultiMemory, |(m, _, _)| m > 1));
    }

    #[test]
    fn the_multi_table_profile_generates_several_tables() {
        assert!(first_where(Profile::MultiTable, |(_, t, _)| t > 1));
    }

    #[test]
    fn the_base_profile_never_generates_them() {
        for seed in 0..200 {
            if let Some(w) = generate(seed) {
                let (m, t, wide) = shape(&w);
                assert!(m <= 1 && t <= 1 && wide == 0);
            }
        }
    }

    /// Whether any function body uses an operator for which `pred` holds.
    fn uses_op(wasm: &[u8], pred: impl Fn(&wasmparser::Operator) -> bool) -> bool {
        Parser::new(0).parse_all(wasm).any(|payload| {
            let Ok(Payload::CodeSectionEntry(body)) = payload else {
                return false;
            };
            body.get_operators_reader()
                .unwrap()
                .into_iter()
                .any(|op| op.is_ok_and(|op| pred(&op)))
        })
    }

    /// Whether a global initialiser or data offset uses an operator `pred` accepts.
    fn uses_const_op(wasm: &[u8], pred: impl Fn(&wasmparser::Operator) -> bool) -> bool {
        let mut found = false;
        for payload in Parser::new(0).parse_all(wasm) {
            match payload.unwrap() {
                Payload::GlobalSection(r) => {
                    for g in r {
                        found |= g
                            .unwrap()
                            .init_expr
                            .get_operators_reader()
                            .into_iter()
                            .any(|op| op.is_ok_and(|op| pred(&op)));
                    }
                }
                Payload::DataSection(r) => {
                    for d in r {
                        if let wasmparser::DataKind::Active { offset_expr, .. } = d.unwrap().kind {
                            found |= offset_expr
                                .get_operators_reader()
                                .into_iter()
                                .any(|op| op.is_ok_and(|op| pred(&op)));
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }

    fn any_seed(profile: Profile, pred: impl Fn(&[u8]) -> bool) -> bool {
        (0..300).any(|seed| generate_with(seed, profile).is_some_and(|w| pred(&w)))
    }

    fn is_wide(op: &wasmparser::Operator) -> bool {
        use wasmparser::Operator::*;
        matches!(op, I64Add128 | I64Sub128 | I64MulWideS | I64MulWideU)
    }

    fn is_simd(op: &wasmparser::Operator) -> bool {
        let name = format!("{op:?}");
        ["V128", "I8x16", "I16x8", "I32x4", "I64x2", "F32x4", "F64x2"]
            .iter()
            .any(|p| name.starts_with(p))
    }

    fn is_tail_call(op: &wasmparser::Operator) -> bool {
        matches!(
            op,
            wasmparser::Operator::ReturnCall { .. }
                | wasmparser::Operator::ReturnCallIndirect { .. }
        )
    }

    fn is_exception(op: &wasmparser::Operator) -> bool {
        matches!(
            op,
            wasmparser::Operator::TryTable { .. } | wasmparser::Operator::Throw { .. }
        )
    }

    fn is_const_arith(op: &wasmparser::Operator) -> bool {
        use wasmparser::Operator::{I32Add, I32Mul, I32Sub, I64Add, I64Mul, I64Sub};
        matches!(op, I32Add | I32Sub | I32Mul | I64Add | I64Sub | I64Mul)
    }

    #[test]
    fn the_simd_profile_generates_simd_operators() {
        assert!(any_seed(Profile::Simd, |w| uses_op(w, is_simd)));
    }

    #[test]
    fn the_tail_call_profile_generates_tail_calls() {
        assert!(any_seed(Profile::TailCall, |w| uses_op(w, is_tail_call)));
    }

    #[test]
    fn the_exceptions_profile_generates_exception_operators() {
        assert!(any_seed(Profile::Exceptions, |w| uses_op(w, is_exception)));
    }

    fn is_atomic(op: &wasmparser::Operator) -> bool {
        format!("{op:?}").contains("Atomic")
    }

    #[test]
    fn the_threads_profile_generates_atomic_operators() {
        assert!(any_seed(Profile::Threads, |w| uses_op(w, is_atomic)));
    }

    #[test]
    fn the_extended_const_profile_generates_constant_arithmetic() {
        assert!(any_seed(Profile::ExtendedConst, |w| uses_const_op(
            w,
            is_const_arith
        )));
    }

    #[test]
    fn the_wide_arithmetic_profile_generates_wide_operators() {
        assert!(any_seed(Profile::WideArithmetic, |w| uses_op(w, is_wide)));
    }

    #[test]
    fn the_base_profile_has_none_of_the_extra_features() {
        for seed in 0..300 {
            if let Some(w) = generate(seed) {
                assert!(!uses_op(&w, is_simd) && !uses_op(&w, is_tail_call));
                assert!(!uses_op(&w, is_exception) && !uses_const_op(&w, is_const_arith));
                assert!(!uses_op(&w, is_atomic) && !uses_op(&w, is_wide));
            }
        }
    }

    #[test]
    fn a_profile_name_round_trips() {
        for p in [
            Profile::Base,
            Profile::Memory64,
            Profile::MultiMemory,
            Profile::MultiTable,
            Profile::Simd,
            Profile::TailCall,
            Profile::ExtendedConst,
            Profile::Exceptions,
            Profile::Threads,
            Profile::WideArithmetic,
        ] {
            assert_eq!(p.name().parse::<Profile>(), Ok(p));
        }
        assert!("nope".parse::<Profile>().is_err());
    }

    #[test]
    fn compare_detects_a_difference() {
        assert_eq!(compare("0.0 ok i32:1\n", "0.0 ok i32:1\n"), Verdict::Match);
        assert!(matches!(
            compare("0.0 ok i32:1\n", "0.0 ok i32:2\n"),
            Verdict::Mismatch { .. }
        ));
        assert!(matches!(
            compare("0.0 ok i32:1\n", "0.0 trap\n"),
            Verdict::Mismatch { .. }
        ));
    }

    #[test]
    fn values_traps_and_memory_agree() {
        let v = check(
            "agree",
            r#"(module
              (memory (export "m") 1)
              (func (export "add") (param i32 i32) (result i32)
                (i32.store (i32.const 0) (local.get 0))
                (i32.add (local.get 0) (local.get 1)))
              (func (export "div") (param i32) (result i32)
                (i32.div_s (i32.const 1) (local.get 0)))
              (func (export "pair") (param f64) (result i64 f32)
                (i64.const 5) (f32.demote_f64 (local.get 0)))
              (func (export "boom") unreachable))"#,
        );
        assert_eq!(v, Verdict::Match);
    }

    #[test]
    fn the_report_shows_what_ran() {
        let wasm = wat::parse_str(
            r#"(module (func (export "id") (param i32) (result i32) (local.get 0))
                       (func (export "boom") unreachable))"#,
        )
        .unwrap();
        let (exports, mem, _) = inspect(&wasm).unwrap();
        let report = run_wasmtime(&wasm, &exports, mem.as_deref()).unwrap();
        assert!(report.contains("0.0 ok i32:0"), "{report}");
        assert!(report.contains("0.1 trap"), "{report}");
    }

    #[test]
    fn a_runaway_module_is_skipped_not_hung() {
        let v = check("loop", r#"(module (func (export "spin") (loop (br 0))))"#);
        assert!(matches!(v, Verdict::Skip(_)), "{v:?}");
    }

    #[test]
    fn a_start_trap_is_compared_too() {
        let v = check("start", r#"(module (func unreachable) (start 0))"#);
        assert_eq!(v, Verdict::Match);
    }

    /// Found by seed 162: a trapping load whose value is discarded by a function-level
    /// `br 0` is dropped by wasm2rs, so the trap never happens.
    #[test]
    fn a_trapping_load_before_a_function_level_br_still_traps() {
        let v = check(
            "br_load",
            r#"(module (memory (export "m") 0)
                 (func (export "f") (i32.load (i32.const 1)) (br 0)))"#,
        );
        assert_eq!(v, Verdict::Match);
    }

    /// Found by seeds 796 and 1080: `memory.grow` only enforced the 65536-page limit,
    /// not the memory's declared maximum, so growth that must fail (-1) succeeded.
    #[test]
    fn memory_grow_respects_the_declared_maximum() {
        let v = check(
            "grow_max",
            r#"(module (memory (export "m") 1 2)
                 (func (export "grow") (param i32) (result i32) (memory.grow (local.get 0))))"#,
        );
        assert_eq!(v, Verdict::Match);
    }

    #[test]
    fn generated_modules_are_deterministic_and_valid() {
        let a = generate(1).unwrap();
        assert_eq!(a, generate(1).unwrap());
        assert!(wasmparser::validate(&a).is_ok());
    }

    /// The little-endian value of the data segment's first bytes (`01 02 03 ..`) at
    /// the width of a `ty` access, `w` being its narrow width (`""` for the full one).
    fn data_at_zero(ty: &str, w: &str) -> String {
        let bits: u32 = match (ty, w) {
            ("i32", "") => 32,
            (_, "") => 64,
            (_, w) => w.parse().unwrap(),
        };
        let value = (0..bits / 8).fold(0u64, |v, i| v | (u64::from(i) + 1) << (8 * i));
        format!("0x{value:x}")
    }

    /// The (family, WAT) of every atomic access shape at the address expression `a`.
    /// A family is the instruction name without offset or address, for example
    /// `i64.atomic.rmw8.add_u`. `wide` picks the static offsets: the ones that reach
    /// the end of the memory and overflow a `u32` for the harness's wild addresses,
    /// or just two small ones for a fixed cell.
    fn atomic_shapes(a: &str, wide: bool) -> Vec<(String, String)> {
        let offsets: &[&str] = if wide {
            &["", " offset=3", " offset=65532", " offset=4294967292"]
        } else {
            &["", " offset=2"]
        };
        let mut shapes: Vec<(String, String)> = Vec::new();
        // Each value type's widths: the full width (bare op), then the narrow forms
        // that zero-extend (`_u` on a load or rmw).
        let widths: [(&str, &[&str]); 2] =
            [("i32", &["", "8", "16"]), ("i64", &["", "8", "16", "32"])];
        for (ty, ws) in widths {
            for w in ws {
                let u = if w.is_empty() { "" } else { "_u" };
                let family = format!("{ty}.atomic.load{w}{u}");
                for off in offsets {
                    let body = format!("(result {ty}) ({family}{off} {a})");
                    shapes.push((family.clone(), body));
                }
            }
        }
        let stores = [
            ("i32", "store", "0x11223344"),
            ("i32", "store8", "0x99"),
            ("i32", "store16", "0x1234"),
            ("i64", "store", "0x1122334455667788"),
            ("i64", "store8", "0x99"),
            ("i64", "store16", "0x1234"),
            ("i64", "store32", "0x11223344"),
        ];
        for (ty, op, v) in stores {
            let family = format!("{ty}.atomic.{op}");
            for off in offsets {
                shapes.push((
                    family.clone(),
                    format!("({family}{off} {a} ({ty}.const {v}))"),
                ));
            }
        }
        for (ty, ws) in widths {
            for w in ws {
                let u = if w.is_empty() { "" } else { "_u" };
                for op in ["add", "sub", "and", "or", "xor", "xchg"] {
                    let family = format!("{ty}.atomic.rmw{w}.{op}{u}");
                    for off in offsets {
                        let body = format!("(result {ty}) ({family}{off} {a} ({ty}.const 5))");
                        shapes.push((family.clone(), body));
                    }
                }
                // Expecting zero succeeds on the zeroed cells, expecting the data
                // segment's value succeeds at address 0: the swap runs in both.
                let family = format!("{ty}.atomic.rmw{w}.cmpxchg{u}");
                for expected in ["0".to_string(), data_at_zero(ty, w)] {
                    for off in offsets {
                        let body = format!(
                            "(result {ty}) ({family}{off} {a} ({ty}.const {expected}) ({ty}.const 7))"
                        );
                        shapes.push((family.clone(), body));
                    }
                }
            }
        }
        for (op, ty) in [("wait32", "i32"), ("wait64", "i64")] {
            let family = format!("memory.atomic.{op}");
            for expected in [0, 5] {
                for off in offsets {
                    let body = format!(
                        "(result i32) ({family}{off} {a} ({ty}.const {expected}) (i64.const 0))"
                    );
                    shapes.push((family.clone(), body));
                }
            }
        }
        for off in offsets {
            let family = "memory.atomic.notify";
            let body = format!("(result i32) ({family}{off} {a} (i32.const 1))");
            shapes.push((family.to_string(), body));
        }
        shapes.push(("atomic.fence".to_string(), "(atomic.fence)".to_string()));
        shapes
    }

    /// Every atomic access family on an unshared memory, one export per shape and
    /// address, as the WAT of the module and the family of each export (export `fN`
    /// has family `N`). Each shape is exported once taking the address as its
    /// argument, where the harness's `INTS` hit wild addresses (-1, `i32::MAX`,
    /// `i64::MAX`) but, for most shapes, no aligned in-bounds one; and once per fixed
    /// cell: 0 (holds the data segment), 64 (zeroed), 2 (misaligned for any access
    /// wider than 16 bits) and 65536 (out of bounds). `addr` is the address type:
    /// `i32` for a 32-bit memory, `i64` for a memory64.
    fn atomic_module(addr: &str) -> (String, Vec<String>) {
        let memory = if addr == "i64" {
            "(memory i64 1 1)"
        } else {
            "(memory 1 1)"
        };
        let data = format!(
            r#"(data ({addr}.const 0) "\01\02\03\04\05\06\07\08\ff\fe\fd\fc\fb\fa\f9\f8")"#
        );
        // The exports run in order and the memory carries over between them.
        let mut shapes: Vec<(String, String)> = Vec::new();
        let mut funcs = String::new();
        let mut add = |params: &str, shapes_at: Vec<(String, String)>| {
            for (family, body) in shapes_at {
                funcs.push_str(&format!(
                    "(func (export \"f{}\") {params} {body})\n",
                    shapes.len()
                ));
                shapes.push((family, body));
            }
        };
        add(
            &format!("(param {addr})"),
            atomic_shapes("(local.get 0)", true),
        );
        for cell in [0, 64, 2, 65536] {
            add("", atomic_shapes(&format!("({addr}.const {cell})"), false));
        }
        let families = shapes.into_iter().map(|(family, _)| family).collect();
        (format!("(module {memory} {data}\n{funcs})"), families)
    }

    /// Every family reaches a value and a trap, and the waits only trap. Without this
    /// an agreement could just mean both sides trapped (or skipped) every access of a
    /// shape, which the harness's own arguments do for most of them.
    #[test]
    fn the_atomic_table_reaches_values_and_traps_per_family() {
        for addr in ["i32", "i64"] {
            let (wat, families) = atomic_module(addr);
            let wasm = wat::parse_str(wat).unwrap();
            let (exports, mem, _) = inspect(&wasm).unwrap();
            assert_eq!(exports.len(), families.len(), "{addr}: every export is run");
            let report = run_wasmtime(&wasm, &exports, mem.as_deref()).unwrap();
            // The export index of each `<round>.<index> ok|trap` line.
            let indices = |outcome: &str| -> std::collections::HashSet<usize> {
                report
                    .lines()
                    .filter(|l| l.split_whitespace().nth(1) == Some(outcome))
                    .filter_map(|l| l.split_whitespace().next()?.split('.').nth(1)?.parse().ok())
                    .collect()
            };
            let (oks, traps) = (indices("ok"), indices("trap"));
            for family in families.iter().collect::<std::collections::BTreeSet<_>>() {
                let mine: Vec<usize> = (0..families.len())
                    .filter(|i| &families[*i] == family)
                    .collect();
                let (any_ok, any_trap) = (
                    mine.iter().any(|i| oks.contains(i)),
                    mine.iter().any(|i| traps.contains(i)),
                );
                let wait = family.starts_with("memory.atomic.wait");
                let fence = family == "atomic.fence";
                assert_eq!(any_ok, !wait, "{addr} {family}: returns a value");
                assert_eq!(any_trap, !fence, "{addr} {family}: traps");
            }
        }
    }

    #[test]
    fn atomic_accesses_on_an_unshared_memory_agree_with_wasmtime() {
        for addr in ["i32", "i64"] {
            let v = check(&format!("atomics_{addr}"), &atomic_module(addr).0);
            assert_eq!(v, Verdict::Match, "{addr} memory");
        }
    }
}
