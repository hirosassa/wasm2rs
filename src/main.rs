//! Command-line entry point. Usage (the single source, `usage.txt`, also feeds `--help`
//! and the synopsis of `docs/cli-reference.md`):
//!
#![doc = "```text"]
#![doc = include_str!("usage.txt")]
#![doc = "```"]
//!
//! `--help` / `--version` print the usage / the version; `--dump` summarizes a module;
//! `--extract-core` writes a component's core modules to `<dir>/module{n}.wasm`;
//! `--wit-host` writes a typed `Host` trait for the interfaces the component imports (with
//! `--glue`, also the `Glue` that lowers it to the flat `Imports` trait; with
//! `--external-types=<path>`, only the `Glue`, naming the `Host` trait and the
//! interface-qualified types of the library at `<path>`); `--component` writes a component's
//! program (its core module, or the linked modules of an adapter component) plus the typed
//! `Glue` and `Exports` (like `wasm2rs::transpile_component`).
//!
//! By default a split output moves each data segment of 4 KiB or more into a `data_{n}.bin`
//! file next to `lib.rs`, which `lib.rs` includes with `include_bytes!`; `--no-data-files` keeps
//! them inline. `--data-files` states the default explicitly, and a single-file output (which
//! always keeps data inline) refuses it.
//!
//! An unknown `--option` is refused; `--` ends the options, so a path that starts with `-` can
//! still be given.
//!
//! Reads a WebAssembly binary and writes the transpiled Rust source. With no
//! `funcs_per_file`/`max_bytes_per_file`, the whole module is one file, written
//! to `output` (or stdout when omitted). When either cap is positive, the module
//! is split into a `lib.rs` root plus `funcs_{n}.rs` chunk files written into the
//! `output` directory — the way to keep a very large module compilable while
//! bounding peak memory (`max_bytes_per_file` caps chunk size, so a few huge
//! functions cannot balloon one file).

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

use std::process::ExitCode;

use wasm2rs::{
    FileContent, SplitOptions, TranspileError, TranspileOptions, cargo_manifest, timing,
};

// Transpiling a huge module churns roughly a gigabyte of output through
// countless short-lived `String` allocations. The system allocator keeps the
// freed pages resident (RSS climbs monotonically and never falls back after a
// chunk is emitted and dropped), so its retained/fragmented heap — not any one
// live structure — dominates peak memory. mimalloc returns memory to the OS far
// more readily: on the googlesql benchmark it cuts peak RSS from ~4.35GB to
// ~2.63GB. It is set only on the binary, so the library's own allocator choice
// is left to its embedder. Gated on the `cli` feature (on by default) so a
// library consumer building with `default-features = false` never compiles
// mimalloc's C code; without it the binary just falls back to the system
// allocator.
#[cfg(feature = "cli")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The usage synopsis shared with the module doc and `docs/cli-reference.md`.
const SYNOPSIS: &str = include_str!("usage.txt");

/// The `--help` text: the synopsis behind a `usage: ` prefix, continuation lines aligned under it.
fn usage() -> String {
    format!("usage: {}", SYNOPSIS.trim_end().replace('\n', "\n       "))
}

/// Worker-thread stack size. Flattening a deeply nested function recurses on the
/// module's control-flow nesting, which a pathological module can drive into the
/// thousands — past the default main-thread stack. Like `rustc`, run the work on
/// a thread with a generous stack.
const WORKER_STACK: usize = 512 * 1024 * 1024;

fn main() -> ExitCode {
    let result = match std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(run)
    {
        Ok(worker) => match worker.join() {
            Ok(result) => result,
            Err(_) => Err("transpiler thread panicked".to_string()),
        },
        Err(e) => Err(format!("cannot spawn the worker thread: {e}")),
    };
    match result {
        Ok(()) => {
            eprint!("{}", timing::report());
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("wasm2rs: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// Write each core module of the component to `dir/module{n}.wasm` and list them.
fn extract_core_modules(wasm: &[u8], dir: &str) -> Result<(), String> {
    let modules = wasm2rs::extract_core_modules(wasm).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {dir}: {e}"))?;
    for (i, module) in modules.iter().enumerate() {
        let path = std::path::Path::new(dir).join(format!("module{i}.wasm"));
        std::fs::write(&path, module)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        println!("{}: {} bytes", path.display(), module.len());
    }
    Ok(())
}

/// Write the crates of `--split-crates=parts` of `rust` to the directory `output`, one
/// `<crate>.rs` each, and `build.sh`, which builds them with `rustc` in dependency order.
fn write_crates(output: Option<String>, rust: &str, parts: usize) -> Result<(), String> {
    let dir = output.ok_or("--split-crates requires an output directory")?;
    let crates = timing::time("split_crates", || wasm2rs::split_crates(rust, parts))
        .map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {dir}: {e}"))?;
    let mut script = String::from(
        "#!/bin/sh\n# Builds the crates in order; the parts are independent and can run in parallel.\n\
         # The last crate is the program: append `fn main` to it (and build it as a binary), or link it. `-C opt-level` is yours.\n\
         # TOP_OPT is for the top crate only (before OPT, so a `-C codegen-units` in OPT wins): its codegen units are what bound its memory (the parts' `mod`s are its units; 64 is tuned to LINES_PER_CGU in split_crates.rs).\n\
         set -e\npids=\ncd \"$(dirname \"$0\")\"\nOPT=\"${OPT:--C opt-level=1}\"\nEDITION=\"${EDITION:-2024}\"\nTOP_OPT=\"${TOP_OPT:--C codegen-units=64}\"\n",
    );
    let last = crates.len().saturating_sub(1);
    for (i, c) in crates.iter().enumerate() {
        let path = std::path::Path::new(&dir).join(format!("{}.rs", c.name));
        timing::time("write", || std::fs::write(&path, &c.source))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let externs: String = c
            .deps
            .iter()
            .map(|d| format!("--extern {d}=lib{d}.rlib "))
            .collect();
        // the parts depend on the core only, so they build together
        let is_part = i > 0 && i < last;
        script.push_str(&format!(
            "rustc --edition \"$EDITION\" {top_opt}$OPT --crate-type=lib --crate-name {n} -L . {externs}{n}.rs -o lib{n}.rlib{bg}\n",
            n = c.name,
            top_opt = if i == last { "$TOP_OPT " } else { "" },
            bg = if is_part { " &\npids=\"$pids $!\"" } else { "" },
        ));
        if i + 1 == last {
            script.push_str("for p in $pids; do wait $p; done\n");
        }
    }
    let script_path = std::path::Path::new(&dir).join("build.sh");
    timing::time("write", || std::fs::write(&script_path, script))
        .map_err(|e| format!("cannot write {}: {e}", script_path.display()))?;
    println!("{}: {} crates and build.sh", dir, crates.len());
    Ok(())
}

/// Write `text` to the `output` file, or to stdout when there is none.
fn write_output(output: Option<String>, text: &str) -> Result<(), String> {
    write_with(output, |w| w.write_all(text.as_bytes()))
}

/// Write to `output` (a file, or stdout when `None`) through `write`.
fn write_with(
    output: Option<String>,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> Result<(), String> {
    let _span = timing::scope("write");
    match output {
        Some(path) => std::fs::File::create(&path)
            .and_then(|mut f| write(&mut f))
            .map_err(|e| format!("cannot write {path}: {e}")),
        None => write(&mut std::io::stdout()).map_err(|e| format!("cannot write to stdout: {e}")),
    }
}

fn run() -> Result<(), String> {
    // Flags may appear anywhere; the remaining positional arguments keep their
    // order. `--unsafe-memory` opts into unchecked linear-memory access.
    let mut unsafe_memory = false;
    let mut simd_intrinsics = false;
    // `None` until `--typed-traps` / `--no-typed-traps` says; the default is `TranspileOptions::typed_traps`'s.
    let mut typed_traps_flag: Option<bool> = None;
    let mut dump = false;
    let mut extract_core = false;
    let mut component = false;
    let mut wit_host = false;
    let mut glue = false;
    let mut external_types: Option<String> = None;
    let mut named_exports = false;
    let mut func_names = false;
    let mut named_imports = false;
    let mut import_memory = false;
    let mut reentrant_imports = false;
    let mut fuel = false;
    let mut epoch = false;
    // `None` until `--data-files` / `--no-data-files` says; a split output then defaults to on.
    let mut data_files_flag: Option<bool> = None;
    let mut entry_exports: Option<Vec<String>> = None;
    // `None` until `--split-dispatch=N` says; `--component` then keeps its own default.
    let mut split_dispatch: Option<usize> = None;
    let mut outline = 0usize;
    let mut cgu = 0usize;
    let mut split_crates = 0usize;
    // `None` until `--hot-funcs=<file>` says; see `parse_hot_funcs`.
    let mut hot_funcs: Option<Vec<u32>> = None;
    let mut profile_funcs = false;
    let mut jobs = 0usize;
    let mut call_depth_limit: Option<u32> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut options_ended = false;
    for arg in std::env::args().skip(1) {
        if options_ended || !arg.starts_with('-') || arg == "-" {
            positional.push(arg);
            continue;
        }
        if let Some(n) = arg.strip_prefix("--outline=") {
            outline = n
                .parse()
                .map_err(|_| format!("invalid --outline value: {n}"))?;
            continue;
        }
        if let Some(n) = arg.strip_prefix("--cgu=") {
            cgu = n.parse().map_err(|_| format!("invalid --cgu value: {n}"))?;
            continue;
        }
        if let Some(n) = arg.strip_prefix("--split-crates=") {
            split_crates = n
                .parse()
                .map_err(|_| format!("invalid --split-crates value: {n}"))?;
            continue;
        }
        if let Some(n) = arg.strip_prefix("--split-dispatch=") {
            split_dispatch = Some(
                n.parse()
                    .map_err(|_| format!("invalid --split-dispatch value: {n}"))?,
            );
            continue;
        }
        if let Some(path) = arg.strip_prefix("--hot-funcs=") {
            if profile_funcs {
                return Err(PROFILE_HOT_CONFLICT.to_string());
            }
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read --hot-funcs file {path}: {e}"))?;
            hot_funcs = Some(
                parse_hot_funcs(&text).map_err(|(line, why)| format!("{path}:{line}: {why}"))?,
            );
            continue;
        }
        if let Some(n) = arg.strip_prefix("--call-depth-limit=") {
            call_depth_limit = Some(
                n.parse()
                    .map_err(|_| format!("invalid --call-depth-limit value: {n}"))?,
            );
            continue;
        }
        if let Some(n) = arg.strip_prefix("--jobs=") {
            jobs = n
                .parse()
                .map_err(|_| format!("invalid --jobs value: {n}"))?;
            continue;
        }
        if let Some(path) = arg.strip_prefix("--external-types=") {
            if path.is_empty() {
                return Err(
                    "--external-types needs a Rust path, e.g. --external-types=my_host::wasi"
                        .to_string(),
                );
            }
            external_types = Some(path.to_string());
            continue;
        }
        if let Some(list) = arg.strip_prefix("--entry-exports=") {
            entry_exports = Some(
                list.split(',')
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect(),
            );
            continue;
        }
        match arg.as_str() {
            "--" => options_ended = true,
            "--help" | "-h" => {
                println!("{}", usage());
                return Ok(());
            }
            "--version" | "-V" => {
                println!("wasm2rs {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--unsafe-memory" => unsafe_memory = true,
            "--simd-intrinsics" => simd_intrinsics = true,
            "--typed-traps" | "--no-typed-traps" => {
                let on = arg == "--typed-traps";
                if typed_traps_flag.is_some_and(|prev| prev != on) {
                    return Err("--typed-traps and --no-typed-traps contradict each other".into());
                }
                typed_traps_flag = Some(on);
            }
            "--dump" => dump = true,
            "--extract-core" => extract_core = true,
            "--component" => component = true,
            "--wit-host" => wit_host = true,
            "--glue" => glue = true,
            "--named-exports" => named_exports = true,
            "--func-names" => func_names = true,
            "--named-imports" => named_imports = true,
            "--import-memory" => import_memory = true,
            "--reentrant-imports" => reentrant_imports = true,
            "--fuel" => fuel = true,
            "--epoch" => epoch = true,
            "--time" => timing::enable(),
            "--profile-funcs" => {
                if hot_funcs.is_some() {
                    return Err(PROFILE_HOT_CONFLICT.to_string());
                }
                profile_funcs = true;
            }
            "--data-files" | "--no-data-files" => {
                let on = arg == "--data-files";
                if data_files_flag.is_some_and(|prev| prev != on) {
                    return Err("--data-files and --no-data-files contradict each other".into());
                }
                data_files_flag = Some(on);
            }
            _ => return Err(format!("unknown option {arg}; try --help")),
        }
    }
    let typed_traps = typed_traps_flag.unwrap_or(TranspileOptions::default().typed_traps);
    let data_files = data_files_flag.unwrap_or(true);
    let mut args = positional.into_iter();
    let input = args.next().ok_or_else(usage)?;
    let output = args.next();
    let funcs_per_file = parse_usize_arg(args.next(), "funcs_per_file")?;
    let max_bytes_per_file = parse_usize_arg(args.next(), "max_bytes_per_file")?;

    // `--dump`, `--extract-core` and `--wit-host` generate no code, so they refuse extra
    // arguments and the flags that only change generated code instead of silently
    // ignoring them.
    // Like `--external-types`, the typed-traps flags are ones that `--wit-host --glue` itself takes.
    let takes_typed_traps = wit_host && glue;
    let refuse_extras = |mode: &str, takes: &str, extra_args: bool| {
        if extra_args {
            return Err(format!("{mode} takes only {takes}"));
        }
        let code_flags = [
            (unsafe_memory, "--unsafe-memory"),
            (simd_intrinsics, "--simd-intrinsics"),
            (
                typed_traps_flag == Some(true) && !takes_typed_traps,
                "--typed-traps",
            ),
            (
                typed_traps_flag == Some(false) && !takes_typed_traps,
                "--no-typed-traps",
            ),
            (named_exports, "--named-exports"),
            (func_names, "--func-names"),
            (named_imports, "--named-imports"),
            (import_memory, "--import-memory"),
            (reentrant_imports, "--reentrant-imports"),
            (data_files_flag == Some(true), "--data-files"),
            (data_files_flag == Some(false), "--no-data-files"),
            (split_dispatch.unwrap_or(0) > 0, "--split-dispatch"),
            (jobs > 0, "--jobs"),
            (hot_funcs.is_some(), "--hot-funcs"),
            (profile_funcs, "--profile-funcs"),
            (outline > 0, "--outline"),
            (cgu > 0, "--cgu"),
            (split_crates > 0, "--split-crates"),
            (call_depth_limit.is_some(), "--call-depth-limit"),
            (fuel, "--fuel"),
            (epoch, "--epoch"),
            (entry_exports.is_some(), "--entry-exports"),
            // A code flag that `--wit-host --glue` itself takes.
            (external_types.is_some() && !wit_host, "--external-types"),
        ];
        match code_flags
            .into_iter()
            .find_map(|(given, flag)| given.then_some(flag))
        {
            Some(flag) => Err(format!(
                "{mode} takes only {takes}; {flag} changes the generated code, which {mode} does not generate"
            )),
            None => Ok(()),
        }
    };

    // the functions of every crate are free functions of `--cgu`
    let cgu = if split_crates > 0 && cgu == 0 {
        500
    } else {
        cgu
    };
    if split_crates > 0 && output.is_none() {
        return Err("--split-crates requires an output directory".to_string());
    }
    if split_crates > 0 && (funcs_per_file > 0 || max_bytes_per_file > 0) {
        return Err("--split-crates writes its own files and cannot be combined with funcs_per_file or max_bytes_per_file".to_string());
    }
    if component {
        // `--component` sets the naming/reentrancy/glue flags itself and writes one source,
        // so a flag it would override or ignore is refused by name rather than dropped.
        let refused = [
            (dump, "--dump"),
            (extract_core, "--extract-core"),
            (wit_host, "--wit-host"),
            (glue, "--glue"),
            (named_exports, "--named-exports"),
            (named_imports, "--named-imports"),
            (reentrant_imports, "--reentrant-imports"),
            (import_memory, "--import-memory"),
            (entry_exports.is_some(), "--entry-exports"),
        ];
        if let Some((_, flag)) = refused.into_iter().find(|(given, _)| *given) {
            return Err(format!("--component cannot be combined with {flag}"));
        }
        let wasm = timing::time("read input", || std::fs::read(&input))
            .map_err(|e| format!("cannot read {input}: {e}"))?;
        let defaults = wasm2rs::ComponentOptions::default();
        let options = wasm2rs::ComponentOptions {
            transpile: TranspileOptions::default()
                .with_unsafe_memory(unsafe_memory)
                .with_simd_intrinsics(simd_intrinsics)
                .with_typed_traps(typed_traps)
                .with_call_depth_limit(call_depth_limit)
                .with_fuel(fuel)
                .with_epoch(epoch)
                .with_split_dispatch(split_dispatch.unwrap_or(defaults.transpile.split_dispatch))
                .with_hot_funcs(hot_funcs)
                .with_profile_funcs(profile_funcs)
                .with_func_names(func_names)
                .with_outline(outline)
                .with_cgu(cgu)
                .with_jobs(jobs),
            external_types: external_types.or(defaults.external_types),
            ..defaults
        };
        if funcs_per_file > 0 || max_bytes_per_file > 0 {
            let dir = output.ok_or("splitting requires an output directory")?;
            let split = SplitOptions {
                funcs_per_file,
                max_bytes_per_file,
            };
            // No manifest: the glue refers to the `wasm2rs-wasi` library, which only the
            // user's own `Cargo.toml` can depend on.
            return write_split(&dir, None, |sink| {
                wasm2rs::ComponentTranspiler::new(options)
                    .with_split(split)
                    .with_data_files(data_files)
                    .run(&wasm, |file| sink_file(sink, file))
                    .map(|_| ())
            });
        }
        if data_files_flag == Some(true) {
            return Err(DATA_FILES_NEEDS_SPLIT.to_string());
        }
        let rust = wasm2rs::ComponentTranspiler::new(options)
            .transpile(&wasm)
            .map_err(|e| e.to_string())?;
        if split_crates > 0 {
            return write_crates(output, &rust, split_crates);
        }
        return write_output(output, &rust);
    }
    if glue && !wit_host {
        return Err("--glue only applies to --wit-host".to_string());
    }
    if external_types.is_some() && !glue {
        return Err("--external-types only applies to --wit-host --glue".to_string());
    }
    let wasm = timing::time("read input", || std::fs::read(&input))
        .map_err(|e| format!("cannot read {input}: {e}"))?;
    if wit_host {
        for (given, flag) in [(dump, "--dump"), (extract_core, "--extract-core")] {
            if given {
                return Err(format!("--wit-host cannot be combined with {flag}"));
            }
        }
        refuse_extras(
            "--wit-host",
            "the input file and an optional output file",
            funcs_per_file > 0 || max_bytes_per_file > 0,
        )?;
        let rust = if glue {
            let options = wasm2rs::WitOptions {
                external_types,
                typed_traps,
                ..wasm2rs::WitOptions::default()
            };
            wasm2rs::wit_host_glue_with_options(&wasm, &options)
        } else {
            wasm2rs::wit_host_trait(&wasm)
        }
        .map_err(|e| e.to_string())?;
        return write_output(output, &rust);
    }
    if extract_core {
        if dump {
            return Err("--extract-core cannot be combined with --dump".to_string());
        }
        let dir = output.ok_or("--extract-core takes <input.wasm> <output dir>")?;
        refuse_extras(
            "--extract-core",
            "the input file and the output directory",
            funcs_per_file > 0 || max_bytes_per_file > 0,
        )?;
        return extract_core_modules(&wasm, &dir);
    }
    if dump {
        refuse_extras(
            "--dump",
            "the input file",
            // The split sizes are positionals after the output, so they imply it.
            output.is_some(),
        )?;
        let summary = wasm2rs::dump(&wasm).map_err(|e| e.to_string())?;
        print!("{summary}");
        return Ok(());
    }
    let topts = TranspileOptions::default()
        .with_unsafe_memory(unsafe_memory)
        .with_simd_intrinsics(simd_intrinsics)
        .with_typed_traps(typed_traps)
        .with_call_depth_limit(call_depth_limit)
        .with_fuel(fuel)
        .with_epoch(epoch)
        .with_split_dispatch(split_dispatch.unwrap_or(0))
        .with_entry_exports(entry_exports)
        .with_hot_funcs(hot_funcs)
        .with_profile_funcs(profile_funcs)
        .with_outline(outline)
        .with_cgu(cgu)
        .with_jobs(jobs)
        .with_named_exports(named_exports)
        .with_func_names(func_names)
        .with_named_imports(named_imports)
        .with_import_memory(import_memory)
        .with_reentrant_imports(reentrant_imports);

    // Splitting into files requires a target directory to write them into.
    if funcs_per_file > 0 || max_bytes_per_file > 0 {
        let dir = output.ok_or("splitting requires an output directory")?;
        let split = SplitOptions {
            funcs_per_file,
            max_bytes_per_file,
        };
        return write_split(&dir, Some(cargo_manifest(&crate_name(&dir))), |sink| {
            wasm2rs::Transpiler::new(topts)
                .with_split(split)
                .with_data_files(data_files)
                .run(&wasm, |file| sink_file(sink, file))
        });
    }
    if data_files_flag == Some(true) {
        return Err(DATA_FILES_NEEDS_SPLIT.to_string());
    }

    if split_crates > 0 {
        let rust = wasm2rs::Transpiler::new(topts)
            .transpile(&wasm)
            .map_err(|e| e.to_string())?;
        return write_crates(output, &rust, split_crates);
    }
    let pieces = wasm2rs::Transpiler::new(topts)
        .transpile_pieces(&wasm)
        .map_err(|e| e.to_string())?;
    write_with(output, |w| pieces.write_to(w))
}

/// Derive a valid Cargo package name from the output directory's final
/// component. Non-alphanumeric characters become `_` (so the default lib target,
/// which mirrors the package name, is a legal Rust identifier); a name that is
/// empty or starts with a digit is prefixed to stay a valid crate name.
fn crate_name(dir: &str) -> String {
    let base = std::path::Path::new(dir)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let sanitized: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    match sanitized.chars().next() {
        None => "wasm_module".to_string(),
        Some(c) if c.is_ascii_digit() => format!("m_{sanitized}"),
        Some(_) => sanitized,
    }
}

/// The function a `--hot-funcs` line names: `5836`, `func5836`, `func5836_part2`,
/// `func5836_tc`, or a `--func-names` identifier such as `func5836__name_tc`.
fn hot_func_index(line: &str) -> Option<u32> {
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // a `--func-names` identifier: the name after `__` runs to the end, suffixes included
    if let Some((digits, name)) = line
        .strip_prefix("func")
        .and_then(|rest| rest.split_once("__"))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && is_number(digits)
    {
        return digits.parse().ok();
    }
    let name = line.strip_prefix("func").unwrap_or(line);
    let (digits, suffix) = name.split_once('_').unwrap_or((name, ""));
    let suffix_ok =
        matches!(suffix, "" | "tc") || suffix.strip_prefix("part").is_some_and(is_number);
    // `u32::parse` takes a leading `+`, which is not an index
    (suffix_ok && is_number(digits))
        .then(|| digits.parse().ok())
        .flatten()
}

const PROFILE_HOT_CONFLICT: &str = "--profile-funcs and --hot-funcs cannot be combined: collect the profile first, then transpile again with the list";

/// Parse a `--hot-funcs` file: one function per line, either an index (`5836`) or the name a
/// profile shows (`func5836`, also `func5836_part2`, `func5836_tc` or `func5836__name`, which
/// name the same function). Blank lines are skipped and `#` starts a comment. The error is the 1-based line
/// and what is wrong with it.
fn parse_hot_funcs(text: &str) -> Result<Vec<u32>, (usize, String)> {
    let mut funcs = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let index = hot_func_index(line).ok_or_else(|| {
            (
                i.saturating_add(1),
                format!("expected a function index or a funcN name, found `{line}`"),
            )
        })?;
        funcs.push(index);
    }
    Ok(funcs)
}

/// Parse an optional numeric CLI argument, defaulting to `0` when absent.
fn parse_usize_arg(arg: Option<String>, name: &str) -> Result<usize, String> {
    match arg {
        Some(n) => n
            .parse::<usize>()
            .map_err(|_| format!("invalid {name} {n:?}; {}", usage())),
        None => Ok(0),
    }
}

const DATA_FILES_NEEDS_SPLIT: &str =
    "--data-files needs a split output (funcs_per_file or max_bytes_per_file)";

/// Receives each generated file as `(name, bytes)`.
type FileSink<'a> = dyn FnMut(&str, &[u8]) -> Result<(), TranspileError> + 'a;

/// Hand one output file (source text or a binary side file) to a `write_split` sink.
fn sink_file(sink: &mut FileSink<'_>, file: wasm2rs::OutputFile) -> Result<(), TranspileError> {
    match &file.content {
        FileContent::Text(code) => sink(&file.name, code.as_bytes()),
        FileContent::Bytes(bytes) => sink(&file.name, bytes),
        _ => Err(TranspileError::Internal(
            "an output file of an unknown kind".into(),
        )),
    }
}

/// Transpile into `dir`, writing each generated file (`name`, bytes) as it is produced so no
/// more than one chunk's worth is held in memory at a time.
fn write_split(
    dir: &str,
    manifest: Option<String>,
    transpile: impl FnOnce(&mut FileSink<'_>) -> Result<(), TranspileError>,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {dir}: {e}"))?;

    // The chunks form a crate but carry no build settings of their own. Drop a
    // recommended `Cargo.toml` (size-optimized release profile, `[lib]` pointed
    // at `lib.rs`) next to them so the emitted crate builds compactly out of the
    // box. The package name is derived from the output directory.
    if let Some(manifest) = manifest {
        let manifest_path = std::path::Path::new(dir).join("Cargo.toml");
        std::fs::write(&manifest_path, manifest)
            .map_err(|e| format!("cannot write {}: {e}", manifest_path.display()))?;
    }

    let mut write_err: Option<String> = None;
    let result = transpile(&mut |name, bytes| {
        let path = std::path::Path::new(dir).join(name);
        timing::time("write", || std::fs::write(&path, bytes)).map_err(|e| {
            write_err = Some(format!("cannot write {}: {e}", path.display()));
            wasm2rs::TranspileError::Internal("chunk write failed".into())
        })
    });
    // The sink's error only aborts generation; the recorded write failure is the
    // root cause, so it wins.
    match write_err {
        Some(e) => Err(e),
        None => result.map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    /// A profiler shows the identifiers of `--func-names`, so the list takes them too.
    #[test]
    fn a_hot_funcs_line_may_be_a_name_of_func_names() {
        for line in [
            "func7__parse_header",
            "func7__parse_header_tc",
            "func7__parse_header_part2",
            "func7__a__b",
        ] {
            assert_eq!(super::hot_func_index(line), Some(7), "{line}");
        }
        for line in ["func7__a b", "func7__a::b", "func7_x", "func__a"] {
            assert_eq!(super::hot_func_index(line), None, "{line}");
        }
    }

    fn flags(text: &str) -> impl Iterator<Item = &str> {
        text.split(|c: char| !(c == '-' || c.is_ascii_alphanumeric()))
            .filter(|t| t.starts_with("--"))
    }

    /// The synopsis block of `docs/cli-reference.md` is `usage.txt` verbatim.
    #[test]
    fn cli_reference_synopsis_is_usage_txt() {
        let docs = include_str!("../docs/cli-reference.md");
        let block = docs.split("```\n").nth(1).expect("synopsis block");
        assert_eq!(block, super::SYNOPSIS);
    }

    /// Every flag the usage advertises has a row in the reference tables, and every flag
    /// a row documents is in the usage.
    #[test]
    fn cli_reference_tables_match_usage_flags() {
        let docs = include_str!("../docs/cli-reference.md");
        let mut documented: Vec<&str> = docs
            .lines()
            .filter(|l| l.starts_with("| `--"))
            .flat_map(|l| flags(l.split('|').nth(1).unwrap_or("")))
            .collect();
        let mut advertised: Vec<&str> = flags(super::SYNOPSIS).collect();
        for list in [&mut documented, &mut advertised] {
            list.sort_unstable();
            list.dedup();
        }
        // `--help`/`--version` are described in prose below the tables.
        advertised.retain(|f| !matches!(*f, "--help" | "--version"));
        assert_eq!(documented, advertised);
    }

    /// `--help` keeps its historical shape: one `usage:` line, then aligned alternatives.
    #[test]
    fn usage_aligns_continuation_lines() {
        let text = super::usage();
        assert!(text.starts_with("usage: wasm2rs "));
        assert!(
            text.lines()
                .skip(1)
                .all(|l| l.starts_with("       wasm2rs "))
        );
        assert!(!text.ends_with('\n'));
    }
}
