//! Serves a `wasm32-wasip2` component that exports `wasi:http/incoming-handler` (a `proxy`
//! world) over TCP, through the typed preview2 host of the `wasm2rs-wasi` crate.
//!
//! Usage: `cargo run --release --example wasip2_serve -- <component.wasm> [--listen ADDR] [--body-timeout SECS]`
//!
//! `ADDR` defaults to `127.0.0.1:8080` (loopback: bind elsewhere only on purpose). The program
//! is built like `wasip2_run`'s (see there), with the server of `wasip2_serve/server.rs`
//! appended instead of a `wasi:cli/run` call; once it listens it prints `listening on <addr>`
//! (`:0` picks a free port) and this process becomes it.
//!
//! One connection is one request, served one at a time, and the connection is closed after the
//! answer (`Connection: close`; no keep-alive, no concurrency). HTTP/1.x is minimal and lives
//! in the server, not in the library: a request line, headers and a `Content-Length` body. A
//! request with `Transfer-Encoding` is 501; a head over 64 KiB or a body over 1 MiB is 413; a
//! malformed request line, header, `Content-Length` or an unsupported version is 400; a client
//! that has not sent its whole request within 5 seconds is 408. The answer is read once the
//! guest's `handle` returned; its body then follows the guest's `outgoing-body` (a finished one
//! goes with a `Content-Length`, an open one or one with trailers is chunked, and one idle for
//! `--body-timeout` is cut): no response set is 500, an `error-code` set is 502
//! (its name in the body), and a guest trap (panic) is 500 too (the cause of a typed trap is printed to stderr), after which the instance is
//! created anew and the server keeps going. Instance state otherwise lasts across requests.
//!
//! `$WASM2RS_PROFILE_OUT=<file>` builds the program with `--profile-funcs` and, on SIGINT or
//! SIGTERM, writes the functions the requests ran to `<file>` as a `--hot-funcs` list (see
//! `docs/hot-cold-split.md`), then exits 128 + the signal. The profile spans the whole run.
//!
//! Exit codes: 2 when the build fails or the component does not lift
//! `wasi:http/incoming-handler#handle` at any `0.2.x` patch version (or the address cannot be bound). The
//! build goes in `$WASIP2_WORK_DIR` (default: a temporary directory). Outgoing `wasi:http`
//! calls are not implemented by this program's host (no `HttpClient`) and the network stays
//! loopback-only, as in `wasip2_run`. See `docs/wasi-http-design.md`.

mod common;

const HANDLER_INTERFACE: &str = "wasi:http/incoming-handler@0.2.0";

/// With `$WASM2RS_PROFILE_OUT`: a server ends on a signal, which runs no `atexit` handler (so
/// `wasip2_run`'s hook would never fire), hence SIGINT/SIGTERM writes `wasm2rs_profile_hot_funcs()`
/// once and exits 128 + the signal. The handler only `write`s the signal number to a pipe (all it
/// may safely do: no allocation, no lock); a thread reads it and writes the file. The profile is
/// process-wide and spans every request served so far. Unix only, like the `exec` below.
#[cfg(unix)]
const PROFILE_HOOK: &str = r#"fn install_profile_dump() {
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    static WAKE_FD: AtomicI32 = AtomicI32::new(-1);
    unsafe extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
        fn write(fd: i32, buf: *const u8, len: usize) -> isize;
    }
    extern "C" fn on_signal(signum: i32) {
        let byte = signum as u8;
        unsafe { write(WAKE_FD.load(Ordering::Relaxed), &byte, 1) };
    }
    let Some(path) = std::env::var_os("WASM2RS_PROFILE_OUT") else { return };
    let (mut reader, writer) = match std::os::unix::net::UnixStream::pair() {
        Ok(pair) => pair,
        Err(err) => return eprintln!("wasip2_serve: cannot set up the profile dump: {err}"),
    };
    WAKE_FD.store(writer.into_raw_fd(), Ordering::Relaxed);
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        if reader.read_exact(&mut byte).is_err() { return; }
        if let Err(err) = std::fs::write(&path, wasm2rs_profile_hot_funcs()) {
            eprintln!("wasip2_serve: cannot write the profile {}: {err}", path.to_string_lossy());
        }
        std::process::exit(128 + i32::from(byte[0]));
    });
    // SIGINT = 2 and SIGTERM = 15 on every unix this runs on
    for signum in [2, 15] {
        if unsafe { signal(signum, on_signal) } == usize::MAX {
            eprintln!("wasip2_serve: cannot catch signal {signum} for the profile dump");
        }
    }
}"#;
#[cfg(not(unix))]
const PROFILE_HOOK: &str = "fn install_profile_dump() { eprintln!(\"wasip2_serve: WASM2RS_PROFILE_OUT needs a unix host\"); }";
const NO_PROFILE_HOOK: &str = "fn install_profile_dump() {}";

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("wasip2_serve: {message}");
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let input = args.next().unwrap_or_else(|| {
        fail("usage: wasip2_serve <component.wasm> [--listen ADDR] [--body-timeout SECS]")
    });
    let server_args: Vec<String> = args.collect();
    let dir = std::env::var_os("WASIP2_WORK_DIR").map_or_else(
        || std::env::temp_dir().join(format!("wasm2rs-wasip2-serve-{}", std::process::id())),
        Into::into,
    );
    std::fs::create_dir_all(&dir).expect("create work dir");

    let component = std::fs::read(&input).expect("read component");
    // `$WASM2RS_PROFILE_OUT=<file>` builds the program with `profile_funcs`; see `PROFILE_HOOK`.
    let profiling = std::env::var_os("WASM2RS_PROFILE_OUT").is_some();
    let (generated, interface) =
        common::transpile_exporting(&component, HANDLER_INTERFACE, "handle", true, profiling)
            .unwrap_or_else(|err| fail(err));
    let profile_hook = if profiling {
        PROFILE_HOOK
    } else {
        NO_PROFILE_HOOK
    };
    // `server.rs` names the method by version; a toolchain may export a newer patch (`@0.2.12`).
    let version = interface
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .replace(['.', '-'], "_");
    let server = include_str!("wasip2_serve/server.rs").replace(
        "export_wasi_http_incoming_handler_0_2_0_handle",
        &format!("export_wasi_http_incoming_handler_{version}_handle"),
    );
    let report = common::report_typed_trap(&generated, "wasip2_serve");
    let source = format!(
        "{generated}\nfn report_typed_trap(payload: Box<dyn std::any::Any + Send>) {{\n    {report}\n}}\n{profile_hook}\n{server}\n"
    );
    let Some(bin) = common::build_program(&dir, &source) else {
        fail(
            "rustc failed. If the errors above are E0407 (not a member of trait `Host`), the \
             component imports functions outside the WASI 0.2.0 surface that wasm2rs-wasi \
             implements.",
        );
    };
    let mut command = std::process::Command::new(&bin);
    command.args(&server_args);
    // Become the server, so that stopping this process stops it.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = command.exec();
        fail(format!("cannot run the program: {err}"));
    }
    #[cfg(not(unix))]
    std::process::exit(command.status().expect("run program").code().unwrap_or(1));
}
