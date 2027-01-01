//! Shared end-to-end test helpers.
//!
//! Every helper follows the same pipeline: assemble WAT to wasm (`wat`),
//! transpile it to Rust (`wasm2rs::transpile`), compile the result with
//! `rustc -D warnings`, and run it. `compile_run` asserts the program exits
//! successfully (so its own `assert!`s held); `expect_trap` asserts it aborts;
//! `expect_trap_with` additionally checks the panic message so a trap test pins
//! *why* it trapped, not merely that it did.
#![allow(dead_code, reason = "not every test binary uses every helper")]

pub mod prune;

use std::hash::{Hash, Hasher};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use wasm2rs::{SourceFile, SplitOptions, transpile_split};

/// The `rustc` flags of the default build. Every build's flags are part of its
/// cache key, so changing a flag (or passing a different set to [`build_artifact`])
/// invalidates cached output.
const RUSTC_FLAGS: &[&str] = &[
    "--edition",
    "2024",
    "-D",
    "warnings",
    "-C",
    "debuginfo=0",
    "-C",
    "opt-level=0",
];

/// `rustc --version`, resolved once. Folded into the cache key so a toolchain
/// upgrade invalidates every cached binary rather than silently reusing stale
/// output from an older compiler.
fn rustc_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let out = Command::new("rustc")
            .arg("--version")
            .output()
            .expect("query rustc version");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    })
}

/// Content-addressed cache key for a build: identical `(entry, files, flags, wasi
/// digest, toolchain)` tuples map to one key, distinct ones (almost surely) to
/// distinct keys. `DefaultHasher` uses fixed keys, so the digest is stable
/// across processes and runs — a persistent on-disk cache relies on that.
fn cache_key(
    entry: &str,
    files: &[(&str, &[u8])],
    flags: &[&str],
    wasi: Option<&WasiLib>,
) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    entry.hash(&mut h);
    files.hash(&mut h);
    wasi.map(|lib| lib.digest).hash(&mut h);
    flags.hash(&mut h);
    rustc_version().hash(&mut h);
    format!("gen-{:016x}", h.finish())
}

/// Transpile `wat` into a multi-file crate with the given `funcs_per_file`,
/// returning every emitted [`SourceFile`] in emission order.
pub fn transpile_files(wat: &str, funcs_per_file: usize) -> Vec<SourceFile> {
    transpile_files_capped(wat, funcs_per_file, 0)
}

/// Like [`transpile_files`] but also enforces a `max_bytes_per_file` chunk cap.
pub fn transpile_files_capped(
    wat: &str,
    funcs_per_file: usize,
    max_bytes_per_file: usize,
) -> Vec<SourceFile> {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let opts = SplitOptions {
        funcs_per_file,
        max_bytes_per_file,
    };
    let mut files = Vec::new();
    transpile_split(&wasm, &opts, |f| {
        files.push(f);
        Ok(())
    })
    .expect("transpile ok");
    files
}

/// Transpile `wat` into a multi-file crate (splitting at `funcs_per_file`),
/// append `fn main {{ main_body }}` to the crate root
/// (`lib.rs`), compile the whole crate with `rustc -D warnings`, run it, and
/// assert it exits 0. Returns the emitted file names in order so a test can also
/// assert the split shape.
pub fn compile_run_split(
    name: &str,
    wat: &str,
    funcs_per_file: usize,
    main_body: &str,
) -> Vec<String> {
    let files = transpile_files(wat, funcs_per_file);
    let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();

    let sources: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|f| {
            let mut code = f.code.clone();
            // The crate root is turned into a runnable binary by appending `main`.
            if f.name == "lib.rs" {
                code.push_str(&format!("\nfn main() {{\n{main_body}\n}}\n"));
            }
            (f.name.as_str(), code.into_bytes())
        })
        .collect();
    let bin = build_crate(name, "lib.rs", &sources);
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(
        run.success(),
        "generated program assertions failed:\n{name}"
    );
    names
}

/// Compile `program` (a complete Rust source file) with `rustc -D warnings`
/// into a binary and return its path. Panics with the compiler's stderr if the
/// generated code does not build.
///
/// Builds are memoized by content hash: because the transpiler is
/// deterministic, re-running the suite recompiles byte-identical programs, so a
/// content-addressed cache turns the second run of each test into a no-op rustc
/// invocation. `name` only labels the per-build working directory for
/// readability; it does not affect the cache key.
pub fn build(name: &str, program: &str) -> std::path::PathBuf {
    build_with(name, program, None)
}

/// Like [`build`], with the `wasm2rs-wasi` library linked as `wasm2rs_wasi`.
pub fn build_with_wasi(name: &str, program: &str) -> std::path::PathBuf {
    build_with(name, program, Some(wasi_lib()))
}

/// The `wasm2rs-wasi` rlib with its default features, built by a nested `cargo build` into a
/// target directory of its own. The crate depends on `getrandom` (feature `os-random`), and a
/// bare `rustc` call cannot resolve dependencies, so cargo builds the library and its
/// dependencies; the generated programs then link it with `-L dependency=` on the same
/// directory. The ambient `RUSTFLAGS` and wrappers are removed from the nested build, so
/// coverage instrumentation cannot leak into the rlib.
struct WasiLib {
    rlib: std::path::PathBuf,
    /// The `.rmeta` that goes with it, if cargo built one that the rlib needs.
    rmeta: Option<std::path::PathBuf>,
    /// The directories holding the rlibs of the library's dependencies.
    deps: Vec<std::path::PathBuf>,
    /// Hash of the rlib's bytes and the toolchain: part of the cache key of every program
    /// linked against it, so a change to the host invalidates cached binaries.
    digest: u64,
}

/// The `wasm2rs-wasi` rlib and the directories of all the rlibs that cargo built, from
/// `cargo build --message-format=json` output (their places depend on the cargo version).
fn wasi_artifacts(
    json_lines: &str,
) -> Option<(
    std::path::PathBuf,
    Option<std::path::PathBuf>,
    Vec<std::path::PathBuf>,
)> {
    let mut lib = None;
    let mut rmeta = None;
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    for line in json_lines.lines() {
        if !line.contains("\"reason\":\"compiler-artifact\"") {
            continue;
        }
        let Some(list) = line
            .split("\"filenames\":[")
            .nth(1)
            .and_then(|l| l.split(']').next())
        else {
            continue;
        };
        if line.contains("\"name\":\"wasm2rs_wasi\"") {
            // newer cargo leaves only a metadata stub in the rlib: the .rmeta must be given too
            rmeta = list
                .split('"')
                .find(|f| f.ends_with(".rmeta"))
                .map(std::path::PathBuf::from);
        }
        for rlib in list.split('"').filter(|f| f.ends_with(".rlib")) {
            let rlib = std::path::PathBuf::from(rlib);
            if line.contains("\"name\":\"wasm2rs_wasi\"") {
                lib = Some(rlib.clone());
            }
            if let Some(dir) = rlib.parent().filter(|d| !dirs.iter().any(|x| x == d)) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    Some((lib?, rmeta, dirs))
}

fn wasi_lib() -> &'static WasiLib {
    static LIB: OnceLock<WasiLib> = OnceLock::new();
    LIB.get_or_init(|| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let cache_dir = cache_dir();
        let target = checkout_dir().join("wasi-target");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(cargo)
            .args([
                "build",
                "-p",
                "wasm2rs-wasi",
                "--message-format=json",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_BUILD_RUSTFLAGS")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("LLVM_PROFILE_FILE")
            .output()
            .expect("run cargo build for wasm2rs-wasi");
        assert!(
            out.status.success(),
            "wasm2rs-wasi failed to build:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Where cargo put the rlib is cargo's business (a separate build directory holds the
        // intermediate files in newer versions): ask for it, and look for the dependencies
        // beside it.
        let (built, built_rmeta, deps) = wasi_artifacts(&String::from_utf8_lossy(&out.stdout))
            .expect("cargo reported no wasm2rs-wasi rlib");
        // Link a content-addressed copy, so the digest matches the bytes that are linked
        // even if cargo replaces the file later.
        let bytes = std::fs::read(&built).expect("read wasm2rs-wasi rlib");
        let meta_bytes = built_rmeta
            .as_ref()
            .map(|p| std::fs::read(p).expect("read wasm2rs-wasi rmeta"));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        meta_bytes.hash(&mut h);
        rustc_version().hash(&mut h);
        let digest = h.finish();
        let publish = |ext: &str, bytes: &[u8]| {
            let path = cache_dir.join(format!("libwasm2rs_wasi-{digest:016x}.{ext}"));
            if path.exists() {
                // a reused copy counts as used, or `prune_unused` would drop it before CI saves
                prune::touch(&path);
            } else {
                let staged = cache_dir.join(format!(
                    "libwasm2rs_wasi-{digest:016x}-{}.{ext}.tmp",
                    std::process::id()
                ));
                std::fs::write(&staged, bytes).expect("stage wasm2rs-wasi artifact");
                std::fs::rename(&staged, &path).expect("publish artifact into cache");
            }
            path
        };
        let rlib = publish("rlib", &bytes);
        let rmeta = meta_bytes.map(|m| publish("rmeta", &m));
        WasiLib {
            rlib,
            rmeta,
            deps,
            digest,
        }
    })
}

/// Where the cache lives: `$WASM2RS_TESTCACHE_DIR` when set and non-empty (CI points it at a
/// directory it persists between runs), else the temp dir.
pub fn resolve_cache_dir(over: Option<&std::ffi::OsStr>) -> std::path::PathBuf {
    match over {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ => std::env::temp_dir().join("wasm2rs-testcache"),
    }
}

/// The shared cache directory, created, and pruned once per process (see [`prune`]).
/// `$WASM2RS_TESTCACHE_MAX_GIB` caps the whole of it, checkout directories included.
///
/// Shared by every checkout on purpose: what it holds directly (`gen-*`, `ex-*`, the
/// `wasm2rs-wasi` rlib copies) is content-addressed and published by atomic rename, so concurrent
/// runs from different worktrees only ever agree on a file's bytes, and each reuses the others'
/// compiles. What a checkout writes in place lives in [`checkout_dir`] instead.
fn cache_dir() -> std::path::PathBuf {
    static PRUNED: OnceLock<()> = OnceLock::new();
    let dir = resolve_cache_dir(std::env::var_os("WASM2RS_TESTCACHE_DIR").as_deref());
    std::fs::create_dir_all(&dir).expect("create cache dir");
    PRUNED.get_or_init(|| {
        // Concurrent test processes would each scan 45k entries for nothing: the stamp's mtime
        // says when somebody last pruned.
        let stamp = dir.join(".pruned");
        let recent = std::fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < std::time::Duration::from_secs(10 * 60));
        if !recent {
            std::fs::write(&stamp, b"").ok();
            // the size cap covers the checkout directories too: mark this one as in use first, so
            // that the prune below cannot take the build this very process is about to use
            mark_checkout_used(&dir);
            prune::prune(
                &dir,
                std::time::SystemTime::now(),
                &prune::Policy::from_env(),
            );
        }
    });
    dir
}

/// Points `cmd` (a `cargo run --example wasip2_*` of the tests) at the shared cache: the
/// `wasm2rs-wasi` build of the example is made once per checkout instead of once per run, and the
/// program it builds is reused when its inputs are the same.
pub fn share_example_build(cmd: &mut Command) -> &mut Command {
    cmd.env(
        "WASM2RS_EXAMPLE_WASI_TARGET",
        checkout_dir().join("example-wasi-target"),
    )
    .env("WASM2RS_EXAMPLE_CACHE_DIR", cache_dir())
}

/// The directory of the cache root that belongs to the checkout at `manifest_dir`: worktrees with
/// different host sources must not overwrite each other's `wasm2rs-wasi` build, nor write the same
/// scratch file. [`prune`] recognises it by the `checkout-` prefix.
pub fn checkout_dir_in(
    root: &std::path::Path,
    manifest_dir: &std::path::Path,
) -> std::path::PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    manifest_dir.hash(&mut h);
    root.join(format!("checkout-{:016x}", h.finish()))
}

/// This checkout's own directory in the cache (see [`checkout_dir_in`]), created, and marked as
/// used once per process so that [`prune`] does not take a checkout that is being worked in for an
/// abandoned one.
fn checkout_dir() -> std::path::PathBuf {
    mark_checkout_used(&cache_dir())
}

/// Creates this checkout's directory under the cache root `root` and marks it as used, once per
/// process. Returns the directory.
fn mark_checkout_used(root: &std::path::Path) -> std::path::PathBuf {
    static USED: OnceLock<()> = OnceLock::new();
    let dir = checkout_dir_in(root, std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
    std::fs::create_dir_all(&dir).expect("create checkout dir");
    USED.get_or_init(|| std::fs::write(dir.join(".used"), b"").expect("mark checkout dir used"));
    dir
}

/// Makes the names of scratch directories unique within the process (the pid covers processes).
static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A new, empty scratch directory for `label`, unique per call and process. Use this rather than
/// `$TMPDIR/<fixed name>`, which every checkout and process running the same test shares and
/// overwrites. Named like the build working directories, so [`prune`] removes what a failed test
/// left behind after a few hours.
pub fn scratch_dir(label: &str) -> std::path::PathBuf {
    let uniq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = cache_dir().join(format!("work-{label}-{}-{uniq}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn build_with(name: &str, program: &str, wasi: Option<&WasiLib>) -> std::path::PathBuf {
    build_files(
        name,
        "gen.rs",
        &[("gen.rs", program.as_bytes())],
        RUSTC_FLAGS,
        BIN_SUFFIX,
        wasi,
    )
}

const BIN_SUFFIX: &str = if cfg!(windows) { ".exe" } else { "" };

/// Like [`build`], for a crate of several files (`sources` are `(file name, bytes)`; `entry`
/// is the crate root, compiled as a binary). Side files such as `include_bytes!` data go in
/// `sources` too: the cache key covers every byte of them.
pub fn build_crate<B: AsRef<[u8]>>(
    name: &str,
    entry: &str,
    sources: &[(&str, B)],
) -> std::path::PathBuf {
    build_artifact(name, entry, sources, RUSTC_FLAGS, BIN_SUFFIX)
}

/// Like [`build`] with other `flags` (they replace the defaults, and are part of the cache
/// key) and a different output kind: `suffix` is the artifact's extension (`".wasm"`,
/// `".rlib"`, …). For a build that cannot use the defaults, e.g. a `--target` of a guest that
/// another tool runs.
pub fn build_artifact<B: AsRef<[u8]>>(
    name: &str,
    entry: &str,
    sources: &[(&str, B)],
    flags: &[&str],
    suffix: &str,
) -> std::path::PathBuf {
    let files: Vec<(&str, &[u8])> = sources.iter().map(|(n, b)| (*n, b.as_ref())).collect();
    build_files(name, entry, &files, flags, suffix, None)
}

fn build_files(
    name: &str,
    entry: &str,
    files: &[(&str, &[u8])],
    flags: &[&str],
    suffix: &str,
    wasi: Option<&WasiLib>,
) -> std::path::PathBuf {
    let cache_dir = cache_dir();
    let bin = cache_dir.join(format!("{}{suffix}", cache_key(entry, files, flags, wasi)));
    if bin.exists() {
        prune::touch(&bin);
        return bin;
    }

    // Cache miss: compile in a per-call working dir so parallel rustc processes
    // never share codegen-unit temp objects, then atomically publish the binary
    // into the shared cache. Concurrent misses of the same key both compile and
    // rename; the last rename wins and every waiter observes a complete binary.
    let uniq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let work = cache_dir.join(format!("work-{name}-{}-{uniq}", std::process::id()));
    std::fs::create_dir_all(&work).expect("create work dir");
    let staged = work.join(format!("out{suffix}"));
    for (file, bytes) in files {
        std::fs::write(work.join(file), bytes).expect("write generated source");
    }

    let mut cmd = Command::new("rustc");
    cmd.current_dir(&work).arg(work.join(entry));
    cmd.args(flags);
    if let Some(lib) = wasi {
        let mut extern_arg = std::ffi::OsString::from("wasm2rs_wasi=");
        extern_arg.push(&lib.rlib);
        cmd.arg("--extern").arg(extern_arg);
        if let Some(rmeta) = &lib.rmeta {
            let mut meta_arg = std::ffi::OsString::from("wasm2rs_wasi=");
            meta_arg.push(rmeta);
            cmd.arg("--extern").arg(meta_arg);
        }
        for dir in &lib.deps {
            let mut deps_arg = std::ffi::OsString::from("dependency=");
            deps_arg.push(dir);
            cmd.arg("-L").arg(deps_arg);
        }
    }
    cmd.arg("-o").arg(&staged);
    let out = cmd.output().expect("run rustc");
    let head = files
        .iter()
        .find(|(n, _)| *n == entry)
        .map(|(_, b)| String::from_utf8_lossy(b))
        .unwrap_or_default();
    assert!(
        out.status.success(),
        "generated code failed to compile:\n{}\n--- stderr ---\n{}\n--- command ---\n{cmd:?}\n--- deps ---\n{}",
        head.chars().take(400).collect::<String>(),
        String::from_utf8_lossy(&out.stderr),
        wasi.map(|lib| format!("{:?}", lib.deps))
            .unwrap_or_default(),
    );
    std::fs::rename(&staged, &bin).expect("publish binary into cache");
    std::fs::remove_dir_all(&work).ok();
    bin
}

/// Transpile `wat` and wrap the generated Rust with `fn main() {{ main_body }}`.
fn program_for(wat: &str, main_body: &str) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    format!("{generated}\nfn main() {{\n{main_body}\n}}\n")
}

/// Transpile `wasm` with the untyped (string-panic) traps, for tests that assert the
/// generated text or Rust's own panic message. Typed traps are covered by the
/// `typed_traps` suites.
pub fn transpile_untyped(wasm: &[u8]) -> String {
    transpile_traps(wasm, false)
}

fn transpile_traps(wasm: &[u8], typed: bool) -> String {
    let opts = wasm2rs::TranspileOptions::default().with_typed_traps(typed);
    wasm2rs::transpile_with_options(wasm, &opts).expect("transpile ok")
}

/// Transpile a single module, run `main_body`, and assert it exits 0.
pub fn compile_run(name: &str, wat: &str, main_body: &str) {
    let bin = build(name, &program_for(wat, main_body));
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(
        run.success(),
        "generated program assertions failed:\n{name} ({})",
        bin.display()
    );
}

/// Transpile an already-assembled wasm module (e.g. one built by an external
/// toolchain), run `main_body`, and assert it exits 0.
pub fn compile_run_wasm(name: &str, wasm: &[u8], main_body: &str) {
    let generated = wasm2rs::transpile(wasm).expect("transpile ok");
    let program = format!("{generated}\nfn main() {{\n{main_body}\n}}\n");
    let bin = build(name, &program);
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(
        run.success(),
        "generated program assertions failed:\n{name}"
    );
}

/// Transpile `wat` and append `trailer` verbatim — used when the test needs
/// module-level definitions (e.g. a host `impl Imports`) in addition to a
/// `fn main`. Asserts the program exits 0.
pub fn compile_run_raw(name: &str, wat: &str, trailer: &str) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    run_raw(name, &generated, trailer);
}

/// [`compile_run_raw`] in both trap modes: `trailer` is built for `typed_traps` off
/// (`false`) and on (`true`), so it can name the typed payload only where it exists.
pub fn compile_run_raw_both_modes(name: &str, wat: &str, trailer: impl Fn(bool) -> String) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    for typed in [false, true] {
        run_raw(
            &format!("{name}_typed_{typed}"),
            &transpile_traps(&wasm, typed),
            &trailer(typed),
        );
    }
}

pub fn run_raw(name: &str, generated: &str, trailer: &str) {
    let program = format!("{generated}\n{trailer}\n");
    let bin = build(name, &program);
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(
        run.success(),
        "generated program assertions failed:\n{name}"
    );
}

/// Transpile several modules into sibling `pub mod`s (for cross-module linking
/// scenarios), run `main_body`, and assert it exits 0.
pub fn compile_run_multi(name: &str, modules: &[(&str, &str)], main_body: &str) {
    let mut program = String::new();
    for (modname, wat) in modules {
        let wasm = wat::parse_str(wat).expect("valid wat");
        let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
        program.push_str(&format!("pub mod {modname} {{\n{generated}\n}}\n"));
    }
    program.push_str(&format!("fn main() {{\n{main_body}\n}}\n"));

    let bin = build(name, &program);
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(
        run.success(),
        "generated program assertions failed:\n{name}"
    );
}

/// Assert that running `main_body` traps (the process aborts with a nonzero
/// exit), without inspecting the reason.
pub fn expect_trap(name: &str, wat: &str, main_body: &str) {
    let bin = build(name, &program_for(wat, main_body));
    let run = Command::new(&bin).output().expect("run generated binary");
    assert!(
        !run.status.success(),
        "expected a trap but the program exited successfully:\n{name}",
    );
}

/// The message a typed trap (`TranspileOptions::typed_traps`) carries for the reason
/// the untyped output reports as `needle`. Most variants reuse the untyped message
/// verbatim; only the traps that untyped output leaves to Rust's own arithmetic and
/// indexing panics, or words differently (`ref.cast failed`), are worded differently.
fn typed_needle(needle: &str) -> &str {
    match needle {
        "divide with overflow" => "integer overflow",
        "index out of bounds" | "out of range for slice" | "out of range" => "out of bounds",
        "remainder" => "divide by zero",
        "ref.cast failed" => "cast failure",
        other => other,
    }
}

/// Runs `__body` and reports a trap on stderr whichever way it was raised. A typed
/// trap unwinds with `resume_unwind`, so it prints nothing by itself; the message is
/// the payload's `Display`, or the string of a trap that stays a string panic.
fn typed_main(generated: &str, main_body: &str) -> String {
    let typed_payload = if generated.contains("pub enum Wasm2RsTrap") {
        "if let Some(t) = p.downcast_ref::<Wasm2RsTrap>() { t.to_string() } else "
    } else {
        ""
    };
    format!(
        "{generated}\nfn __body() {{\n{main_body}\n}}\nfn main() {{
    std::panic::set_hook(Box::new(|_| {{}}));
    if let Err(p) = std::panic::catch_unwind(__body) {{
        let msg = {typed_payload}if let Some(s) = p.downcast_ref::<&str>() {{
            s.to_string()
        }} else {{
            p.downcast_ref::<String>().cloned().unwrap_or_default()
        }};
        eprintln!(\"trap: {{msg}}\");
        std::process::exit(101);
    }}
}}\n"
    )
}

fn run_expecting_trap(name: &str, program: &str, needle: &str) {
    let bin = build(name, program);
    let run = Command::new(&bin).output().expect("run generated binary");
    assert!(
        !run.status.success(),
        "expected a trap but the program exited successfully:\n{name}",
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains(needle),
        "trap reason mismatch for {name}: expected stderr to contain {needle:?}\n--- stderr ---\n{stderr}",
    );
}

/// Assert that running `main_body` traps *and* that the reason contains `needle`,
/// in both trap modes: the untyped output panics with a string that must appear on
/// stderr, the `typed_traps` output unwinds with a typed payload whose message is
/// reported by [`typed_main`]. Pinning both keeps the test meaningful whichever
/// mode is the default.
pub fn expect_trap_with(name: &str, wat: &str, main_body: &str, needle: &str) {
    expect_trap_per_mode(name, wat, main_body, needle, typed_needle(needle));
}

/// [`expect_trap_with`] for a reason the two modes word too differently to map.
pub fn expect_trap_per_mode(name: &str, wat: &str, main_body: &str, untyped: &str, typed: &str) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    run_expecting_trap(
        name,
        &format!(
            "{}\nfn main() {{\n{main_body}\n}}\n",
            transpile_traps(&wasm, false)
        ),
        untyped,
    );
    run_expecting_trap(
        &format!("{name}_typed"),
        &typed_main(&transpile_traps(&wasm, true), main_body),
        typed,
    );
}
