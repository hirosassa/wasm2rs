//! Runs a `wasm32-wasip2` component natively through the typed preview2 host of the
//! `wasm2rs-wasi` crate.
//!
//! Usage: `cargo run --release --example wasip2_run -- <component.wasm> [args...]`
//!
//! `wasm2rs::transpile_component` turns the component into one Rust source: the program core
//! module (the one that lifts the component's exports; the linked modules of a component made
//! with a preview1 adapter), transpiled with `named_imports`,
//! `named_exports` and `reentrant_imports`, then the `Glue` that lowers the library's `Host`
//! trait to the module's imports and the typed `Exports` trait. A `main` calling the typed
//! `wasi:cli/run` export is appended, and the result is built with
//! `rustc -C opt-level=1`, linked against the `wasm2rs-wasi` library (built with `cargo` into
//! the work directory first), and run with `args` as the program's arguments and this
//! process's environment. The guest's `argv[0]` is `<component.wasm>` as given on the command
//! line (like a real process's), followed by `args`.
//!
//! Exit codes: 0 when `run` returns ok, 1 on an error result or `wasi:cli/exit` with an
//! error, 2 when the build fails or the component does not lift `wasi:cli/run#run` at
//! `0.2.0` or a later `0.2.x` patch (no such export, or a shape `wasm2rs::transpile_component` does not read: the
//! message says which), 134 when a panic occurs during the `run` call (a guest trap, or a
//! panic inside a host import it calls: the trap or panic message is printed, then `wasip2_run: the
//! program trapped`), and likewise for a trap of the start function in `Instance::new`; panics
//! outside these calls (host setup) stay 101. The build goes in
//! `$WASIP2_WORK_DIR` (default: a temporary directory). The program sees the
//! directory `$WASIP2_PREOPEN`, if set, as its `/`: read-only, or also writable if
//! `$WASIP2_PREOPEN_WRITABLE=1`. `wasi:http` is implemented, but no
//! `HttpClient` is set here (`UreqClient` needs the `http-client` feature), so
//! `outgoing-handler.handle` fails with `internal-error` (for a loopback address). An import outside the WASI 0.2.0
//! surface does not build (E0407) and this program exits with 2. The program is dropped
//! before a normal exit, which sends what the connections' send queues still hold (up to 5
//! seconds); after a trap (134) it is not. Addresses outside loopback stay `access-denied` (`with_external_network` is not
//! called here). See `docs/typed-host-design.md` and `docs/component-exports-design.md`.

use std::process::Command;

mod common;

const RUN_INTERFACE: &str = "wasi:cli/run@0.2.0";

/// The name of the `Exports` method for `func` of `interface`, as the generated glue makes it.
fn export_method(interface: &str, func: &str) -> String {
    let ident = |s: &str| {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    };
    format!("export_{}_{}", ident(interface), ident(func))
}

/// Registers the dump of `wasm2rs_profile_hot_funcs()` with C's `atexit`: the guest ends through
/// `std::process::exit` (`proc_exit`, a trap's exit code, the end of `main`), which runs it, and
/// Rust has no exit hook of its own. The running program reads `$WASM2RS_PROFILE_OUT` itself.
const PROFILE_HOOK: &str = r#"unsafe extern "C" { fn atexit(callback: extern "C" fn()) -> i32; }
    extern "C" fn dump_profile() {
        let Some(path) = std::env::var_os("WASM2RS_PROFILE_OUT") else { return };
        if let Err(err) = std::fs::write(&path, wasm2rs_profile_hot_funcs()) {
            eprintln!("wasip2_run: cannot write the profile {}: {err}", path.to_string_lossy());
        }
    }
    if unsafe { atexit(dump_profile) } != 0 { eprintln!("wasip2_run: cannot register the profile dump"); }"#;

fn main() {
    let mut args = std::env::args().skip(1);
    let input = args
        .next()
        .expect("usage: wasip2_run <component.wasm> [args...]");
    let guest_args: Vec<String> = args.collect();
    let dir = std::env::var_os("WASIP2_WORK_DIR").map_or_else(
        || std::env::temp_dir().join(format!("wasm2rs-wasip2-{}", std::process::id())),
        Into::into,
    );
    std::fs::create_dir_all(&dir).expect("create work dir");

    let component = std::fs::read(&input).expect("read component");
    // `$WASM2RS_PROFILE_OUT=<file>` builds the program with `profile_funcs` and writes the
    // functions that ran, as a `--hot-funcs` file, when the process ends (see `profile_hook`).
    let profile_out = std::env::var_os("WASM2RS_PROFILE_OUT");
    // `wasm2rs::transpile_component` picks the program module and generates the glue.
    // The default `ComponentOptions` (`exports: true`) make a method for every export of the
    // component, not only `run`: one the glue cannot lower or lift fails here too.
    let (generated, run_interface) = common::transpile_exporting(
        &component,
        RUN_INTERFACE,
        "run",
        true,
        profile_out.is_some(),
    )
    .unwrap_or_else(|err| {
        eprintln!("wasip2_run: {err}");
        std::process::exit(2);
    });
    let run_method = export_method(&run_interface, "run");
    // argv[0] goes in at run time, not into the source: the same component then builds to the
    // same program wherever it lies (see `$WASM2RS_EXAMPLE_CACHE_DIR`)
    let report_trap = common::report_typed_trap(&generated, "wasip2_run");
    let profile_hook = if profile_out.is_some() {
        PROFILE_HOOK
    } else {
        ""
    };
    let main = format!(
        "fn main() {{\n    \
         let args = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();\n    \
         let env = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();\n    \
         {profile_hook}\n    \
         let mut host = wasm2rs_wasi::WasiHost::new(env).with_arguments(args);\n    \
         if let Some(dir) = std::env::var_os(\"WASIP2_PREOPEN\") {{\n        \
         let writable = std::env::var_os(\"WASIP2_PREOPEN_WRITABLE\").is_some_and(|v| v == \"1\");\n        \
         host = if writable {{ host.with_writable_preopen(dir.into()) }} else {{ host.with_preopen(dir.into()) }};\n    }}\n    \
         // The guest is transpiled with `typed_traps`: its `unreachable`, indirect-call, stack and\n    \
         // conversion traps (and the glue's canonical-ABI ones) are typed payloads, which skip the panic hook, so they are reported\n    \
         // here. Any other panic (another trap, or one in a host import) is a string payload whose\n    \
         // message the hook has printed already. Either way it becomes the trap exit code. The start\n    \
         // function runs in `Instance::new`, so that is guarded too.\n    \
         fn trapped(payload: Box<dyn std::any::Any + Send>) -> ! {{\n        \
         {report_trap}\n        \
         eprintln!(\"wasip2_run: the program trapped\");\n        \
         std::process::exit(134)\n    }}\n    \
         let mut inst = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Instance::new(Glue(host)))).unwrap_or_else(|payload| trapped(payload));\n    \
         let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Exports::{run_method}(&mut inst))).unwrap_or_else(|payload| trapped(payload));\n    \
         drop(inst); // flushes the connections' send queues\n    \
         std::process::exit(if result.is_ok() {{ 0 }} else {{ 1 }});\n    \
         }}"
    );
    let source = format!("{generated}\n{main}\n");
    let Some(bin) = common::build_program(&dir, &source) else {
        eprintln!(
            "wasip2_run: rustc failed. If the errors above are E0407 (not a member of trait \
             `Host`), the component imports functions outside the WASI 0.2.0 surface that \
             wasm2rs-wasi implements."
        );
        std::process::exit(2);
    };
    let code = Command::new(&bin)
        .arg(&input)
        .args(&guest_args)
        .status()
        .expect("run program")
        .code()
        .unwrap_or(1);
    std::process::exit(code);
}
