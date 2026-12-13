//! `examples/wasip2_run.rs` end to end: a real component (a core module wrapped with
//! `wit-component`, importing and exporting what a `wasm32-wasip2` command does) goes in,
//! the example transpiles its core module, adds the glue and the typed host, builds and
//! runs it.

use std::process::{Command, Output};

use crate::common;

use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};
use wit_parser::Resolve;

pub(crate) const IO: &str = r#"
package wasi:io@0.2.0;
interface error {
  resource error;
}
interface streams {
  use error.{error};
  resource input-stream;
  resource output-stream {
    write: func(contents: list<u8>) -> result<_, stream-error>;
  }
  variant stream-error {
    last-operation-failed(error),
    closed,
  }
}
"#;

pub(crate) const CLI: &str = r#"
package wasi:cli@0.2.0;
interface environment {
  get-arguments: func() -> list<string>;
}
interface stdout {
  use wasi:io/streams@0.2.0.{output-stream};
  get-stdout: func() -> output-stream;
}
interface run {
  run: func() -> result;
}
"#;

pub(crate) const WORLD: &str = r#"
package test:t;
world w {
  import wasi:cli/environment@0.2.0;
  import wasi:cli/stdout@0.2.0;
  export wasi:cli/run@0.2.0;
}
"#;

/// `run` writes its second argument to stdout (nothing without one) and returns the
/// error result when it got a third.
pub(crate) const CORE: &str = r#"
(module
  (import "wasi:io/error@0.2.0" "[resource-drop]error" (func (param i32)))
  (import "wasi:io/streams@0.2.0" "[resource-drop]output-stream" (func $drop_out (param i32)))
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (import "wasi:cli/stdout@0.2.0" "get-stdout" (func $stdout (result i32)))
  (import "wasi:io/streams@0.2.0" "[method]output-stream.write" (func $write (param i32 i32 i32 i32)))
  (memory (export "memory") 1)
  (global $brk (mut i32) (i32.const 1024))
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (local $p i32)
    (local.set $p (i32.and (i32.add (global.get $brk) (i32.sub (local.get 2) (i32.const 1)))
                           (i32.sub (i32.const 0) (local.get 2))))
    (global.set $brk (i32.add (local.get $p) (local.get 3)))
    (local.get $p))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) (local $argc i32) (local $list i32) (local $out i32)
    (call $args (i32.const 72))
    (local.set $list (i32.load (i32.const 72)))
    (local.set $argc (i32.load (i32.const 76)))
    (if (i32.ge_u (local.get $argc) (i32.const 2))
      (then
        (local.set $out (call $stdout))
        (call $write (local.get $out)
          (i32.load offset=8 (local.get $list))
          (i32.load offset=12 (local.get $list))
          (i32.const 100))
        (call $drop_out (local.get $out))))
    (i32.gt_u (local.get $argc) (i32.const 2))))
"#;

pub(crate) fn component() -> Vec<u8> {
    component_of(WORLD, CORE)
}

/// A component of `world` (in the package `world_wit`, after `IO` and the `cli` package)
/// around the core module `core`.
pub(crate) fn component_of(world_wit: &str, core: &str) -> Vec<u8> {
    component_of_packages(IO, CLI, world_wit, core)
}

/// Like [`component_of`], with the `io` and `cli` packages given.
fn component_of_packages(io: &str, cli: &str, world_wit: &str, core: &str) -> Vec<u8> {
    let mut resolve = Resolve::default();
    resolve.push_str("io.wit", io).unwrap();
    resolve.push_str("cli.wit", cli).unwrap();
    let package = resolve.push_str("test.wit", world_wit).unwrap();
    let world = resolve.select_world(&[package], Some("w")).unwrap();
    let mut module = wat::parse_str(core).unwrap();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, false).unwrap();
    ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

/// Runs `cargo run --example wasip2_run -- <component> <args>` with the work dir `tag`.
fn run_example(component: &[u8], tag: &str, args: &[&str]) -> Output {
    run_example_at(component, tag, args, "1")
}

/// Like [`run_example`], with `rustc -C opt-level=<opt_level>` for the program.
fn run_example_at(component: &[u8], tag: &str, args: &[&str], opt_level: &str) -> Output {
    example_command(component, tag, args, opt_level)
        .output()
        .unwrap()
}

/// The command [`run_example_at`] runs, sharing the example build through [`common`].
fn example_command(component: &[u8], tag: &str, args: &[&str], opt_level: &str) -> Command {
    let dir =
        std::env::temp_dir().join(format!("wasm2rs-run-example-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wasm = dir.join("component.wasm");
    std::fs::write(&wasm, component).unwrap();
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["run", "--quiet", "--example", "wasip2_run", "--"])
        .arg(&wasm)
        .args(args)
        .env("WASIP2_WORK_DIR", dir.join("work"))
        .env("WASM2RS_EXAMPLE_OPT_LEVEL", opt_level);
    common::share_example_build(&mut cmd);
    cmd
}

#[test]
fn a_component_prints_its_argument_through_the_typed_host() {
    let out = run_example(&component(), "hello", &["hello"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component built by an adapter (`wasm-tools component new --adapt`) exports
/// `wasi:cli/run` at the adapter's version (`0.2.3` for wasmtime's), not at `0.2.0`.
#[test]
fn a_run_export_at_a_newer_compatible_version_is_run() {
    let at_0_2_3 = |s: &str| s.replace("0.2.0", "0.2.3");
    let component = component_of_packages(
        &at_0_2_3(IO),
        &at_0_2_3(CLI),
        &at_0_2_3(WORLD),
        &at_0_2_3(CORE),
    );
    let out = run_example(&component, "run-0-2-3", &["hello"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component a real toolchain made (Rust `wasm32-wasip1` + the preview1 command adapter, see
/// the reproduction in `docs/component-toolchain-survey.md`): the program, the adapter and the
/// shim and fixup modules are linked. The file is not in the repository: set
/// `WASM2RS_P1_HELLO_COMPONENT` to it and run with `--ignored`.
#[test]
#[ignore = "needs WASM2RS_P1_HELLO_COMPONENT (a wasm32-wasip1 + adapter component)"]
fn a_real_wasip1_adapter_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_P1_HELLO_COMPONENT")
        .expect("WASM2RS_P1_HELLO_COMPONENT names the component");
    let out = run_example(&std::fs::read(path).unwrap(), "real-p1", &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component `componentize-py` made (CPython 3.14 as dynamically linked libraries: 14 core
/// modules sharing one memory and table, see `docs/f2-dynamic-linking-design.md`) prints its
/// greeting. The file is 17.6 MB and not in the repository: set `WASM2RS_PY_HELLO_COMPONENT`
/// to it and run with `--ignored` (the source is 120 MB; allow for a long `rustc` run).
#[test]
#[ignore = "needs WASM2RS_PY_HELLO_COMPONENT (a componentize-py component) and a long build"]
fn a_real_componentize_py_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_PY_HELLO_COMPONENT")
        .expect("WASM2RS_PY_HELLO_COMPONENT names the component");
    let out = run_example(&std::fs::read(path).unwrap(), "real-py", &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello from python"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component `jco componentize` made (StarlingMonkey, 13.9 MB, one core module of 12,722
/// functions) prints its greeting. The file is not in the repository: set
/// `WASM2RS_JS_HELLO_COMPONENT` to it and run with `--ignored`. The program is built at
/// `opt-level=0`: at 1 LLVM did not finish in 80 minutes (the build takes 73 s at 0, 7.6 GB peak).
#[test]
#[ignore = "needs WASM2RS_JS_HELLO_COMPONENT (a jco componentize component) and a long build"]
fn a_real_jco_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_JS_HELLO_COMPONENT")
        .expect("WASM2RS_JS_HELLO_COMPONENT names the component");
    let out = run_example_at(&std::fs::read(path).unwrap(), "real-js", &[], "0");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello from js"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component TinyGo made (`tinygo build -target=wasip2`, 0.44, 773 KB, one core module,
/// `wasi:cli/run@0.2.0`) prints its greeting. The file is not in the repository: set
/// `WASM2RS_TINYGO_HELLO_COMPONENT` to it and run with `--ignored`.
#[test]
#[ignore = "needs WASM2RS_TINYGO_HELLO_COMPONENT (a tinygo wasip2 component)"]
fn a_real_tinygo_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_TINYGO_HELLO_COMPONENT")
        .expect("WASM2RS_TINYGO_HELLO_COMPONENT names the component");
    let out = run_example(&std::fs::read(path).unwrap(), "real-tinygo", &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello from tinygo"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component wasi-sdk's `clang --target=wasm32-wasip2` made from a C `main` (wasi-sdk 34,
/// 227 KB, `wasi:cli/run@0.2.12`) prints its greeting. The file is not in the repository: set
/// `WASM2RS_WASISDK_C_HELLO_COMPONENT` to it and run with `--ignored`.
#[test]
#[ignore = "needs WASM2RS_WASISDK_C_HELLO_COMPONENT (a wasi-sdk C wasm32-wasip2 component)"]
fn a_real_wasi_sdk_c_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_WASISDK_C_HELLO_COMPONENT")
        .expect("WASM2RS_WASISDK_C_HELLO_COMPONENT names the component");
    let out = run_example(&std::fs::read(path).unwrap(), "real-wasisdk-c", &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello from wasi-sdk C"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

/// A component wasi-sdk's `clang++ --target=wasm32-wasip2 -fno-exceptions` made from a C++
/// `main` using `std::cout` (wasi-sdk 34, 3.2 MB) prints its greeting. It imports
/// `wasi:cli/exit@0.2.12`'s `exit-with-code`, which `tests/wasi_p2_wit/overlay/` adds to the
/// 0.2.0 WIT (#339). The file is not in the repository: set `WASM2RS_WASISDK_CPP_HELLO_COMPONENT`
/// to it and run with `--ignored`.
#[test]
#[ignore = "needs WASM2RS_WASISDK_CPP_HELLO_COMPONENT (a wasi-sdk C++ wasm32-wasip2 component)"]
fn a_real_wasi_sdk_cpp_component_prints_hello() {
    let path = std::env::var_os("WASM2RS_WASISDK_CPP_HELLO_COMPONENT")
        .expect("WASM2RS_WASISDK_CPP_HELLO_COMPONENT names the component");
    let out = run_example(&std::fs::read(path).unwrap(), "real-wasisdk-cpp", &[]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello from wasi-sdk C++"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success());
}

#[test]
fn an_error_result_from_run_is_a_nonzero_exit_code() {
    let out = run_example(&component(), "fail", &["a", "b"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "a");
}

#[test]
fn an_import_outside_the_wasi_surface_fails_with_a_hint() {
    let world = r#"
package test:t;
interface unknown {
  ping: func();
}
world w {
  import unknown;
  export wasi:cli/run@0.2.0;
}
"#;
    let core = r#"
(module
  (import "test:t/unknown" "ping" (func $ping))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 0))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) (call $ping) (i32.const 0)))
"#;
    let out = run_example(&component_of(world, core), "unknown", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("E0407"), "{stderr}");
    assert!(
        stderr.contains("outside the WASI 0.2.0 surface"),
        "{stderr}"
    );
}

/// `run` writes its first argument (argv[0]) to stdout.
const CORE_ARGV0: &str = r#"
(module
  (import "wasi:io/error@0.2.0" "[resource-drop]error" (func (param i32)))
  (import "wasi:io/streams@0.2.0" "[resource-drop]output-stream" (func $drop_out (param i32)))
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (import "wasi:cli/stdout@0.2.0" "get-stdout" (func $stdout (result i32)))
  (import "wasi:io/streams@0.2.0" "[method]output-stream.write" (func $write (param i32 i32 i32 i32)))
  (memory (export "memory") 1)
  (global $brk (mut i32) (i32.const 1024))
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (local $p i32)
    (local.set $p (i32.and (i32.add (global.get $brk) (i32.sub (local.get 2) (i32.const 1)))
                           (i32.sub (i32.const 0) (local.get 2))))
    (global.set $brk (i32.add (local.get $p) (local.get 3)))
    (local.get $p))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) (local $list i32) (local $out i32)
    (call $args (i32.const 72))
    (local.set $list (i32.load (i32.const 72)))
    (local.set $out (call $stdout))
    (call $write (local.get $out) (i32.load (local.get $list)) (i32.load offset=4 (local.get $list)) (i32.const 100))
    (call $drop_out (local.get $out))
    (i32.const 0)))
"#;

#[test]
fn argv0_is_the_component_path_given_on_the_command_line() {
    let out = run_example(&component_of(WORLD, CORE_ARGV0), "argv0", &["x"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.ends_with("component.wasm") && !stdout.ends_with("/program"),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("wasm2rs-run-example"), "{stdout}");
}

#[test]
fn a_guest_that_traps_exits_134_after_its_own_message() {
    let core = r#"
(module
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 0))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) unreachable))
"#;
    let world = r#"
package test:t;
world w {
  import wasi:cli/environment@0.2.0;
  export wasi:cli/run@0.2.0;
}
"#;
    let out = run_example(&component_of(world, core), "trap", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(134), "{stderr}");
    // The example transpiles with `typed_traps`: the trap is reported from its payload
    // (no panic hook run, hence no "panicked" line).
    assert!(stderr.contains("wasip2_run: trap: unreachable"), "{stderr}");
    assert!(
        stderr.contains("wasip2_run: the program trapped"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn a_start_function_that_traps_exits_134_with_its_cause() {
    // `Instance::new` runs the start function: its trap is a typed payload (no panic hook), so
    // it has to be reported from the same place as a trap in `run`
    let core = r#"
(module
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 0))
  (func $start unreachable)
  (start $start)
  (func (export "wasi:cli/run@0.2.0#run") (result i32) (i32.const 0)))
"#;
    let world = r#"
package test:t;
world w {
  import wasi:cli/environment@0.2.0;
  export wasi:cli/run@0.2.0;
}
"#;
    let out = run_example(&component_of(world, core), "start_trap", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(134), "{stderr}");
    assert!(stderr.contains("wasip2_run: trap: unreachable"), "{stderr}");
    assert!(
        stderr.contains("wasip2_run: the program trapped"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn a_canonical_abi_trap_of_the_glue_is_reported_from_its_payload() {
    // `cabi_realloc` answers a pointer past the end of memory, so lowering the argument list
    // into it traps in the glue. That is a `Wasm2RsGlueTrap` payload (`resume_unwind`: no
    // panic hook), so only the example's report can say why the program trapped.
    let core = r#"
(module
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const -16))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) (call $args (i32.const 72)) (i32.const 0)))
"#;
    let world = r#"
package test:t;
world w {
  import wasi:cli/environment@0.2.0;
  export wasi:cli/run@0.2.0;
}
"#;
    let out = run_example(&component_of(world, core), "glue_trap", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(134), "{stderr}");
    assert!(
        stderr.contains("wasip2_run: trap: wasm2rs wit glue: pointer out of bounds"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn a_component_without_a_run_export_exits_2_with_a_message() {
    let world = r#"
package test:t;
world w {
  export wasi:cli/environment@0.2.0;
}
"#;
    let core = r#"
(module
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 0))
  (func (export "wasi:cli/environment@0.2.0#get-arguments") (result i32) (i32.const 0)))
"#;
    let out = run_example(&component_of(world, core), "no_run", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("does not export `wasi:cli/run@0.2.0#run`"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn a_run_that_is_not_lifted_directly_exits_2_with_the_unsupported_message() {
    // A component whose export is an instance of a nested component with its own core
    // module is not the shape wit-component's shim produces.
    let component = wat::parse_str(
        r#"
(component
  (component $inner
    (core module $m (func (export "f") (result i32) i32.const 0))
    (core instance $i (instantiate $m))
    (func (export "run") (result (result)) (canon lift (core func $i "f"))))
  (instance $x (instantiate $inner))
  (export "wasi:cli/run@0.2.0" (instance $x)))
"#,
    )
    .unwrap();
    let out = run_example(&component, "indirect", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("unsupported"), "{stderr}");
    assert!(!stderr.contains("does not export"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// With `$WASM2RS_EXAMPLE_CACHE_DIR` the example keeps the program it built under a
/// content-addressed `ex-*` name, and a second run of the same component executes that file
/// instead of building again (told apart by replacing the cached program with a script).
#[cfg(unix)]
#[test]
fn a_repeated_example_run_reuses_the_cached_program() {
    use std::os::unix::fs::PermissionsExt;

    let cache =
        std::env::temp_dir().join(format!("wasm2rs-run-example-cache-{}", std::process::id()));
    std::fs::remove_dir_all(&cache).ok();
    let run = |tag: &str| {
        example_command(&component(), tag, &["probe"], "0")
            .env("WASM2RS_EXAMPLE_CACHE_DIR", &cache)
            .output()
            .unwrap()
    };
    let first = run("reuse-a");
    assert!(first.status.success(), "{first:?}");
    let cached: Vec<_> = std::fs::read_dir(&cache)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert!(
        cached[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ex-")
    );

    std::fs::write(&cached[0], "#!/bin/sh\necho from-cache\n").unwrap();
    std::fs::set_permissions(&cached[0], std::fs::Permissions::from_mode(0o755)).unwrap();
    let second = run("reuse-b");
    assert_eq!(
        String::from_utf8_lossy(&second.stdout).trim(),
        "from-cache",
        "{second:?}"
    );
    std::fs::remove_dir_all(&cache).ok();
}

/// `$WASM2RS_PROFILE_OUT` builds the program with `profile_funcs` and writes the functions that
/// ran as a `--hot-funcs` file when the process ends; the file is accepted by `--hot-funcs`.
#[test]
fn the_profile_of_a_run_is_written_at_exit_and_feeds_hot_funcs() {
    let component = component();
    let profile = common::scratch_dir("profile").join("hot.txt");
    let out = example_command(&component, "profile", &["hello"], "1")
        .env("WASM2RS_PROFILE_OUT", &profile)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&profile).expect("the profile is written at exit");
    let ran: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert!(!ran.is_empty(), "{text}");
    assert!(ran.iter().all(|l| l.parse::<u32>().is_ok()), "{text}");

    let wasm = profile.with_extension("wasm");
    std::fs::write(&wasm, &component).unwrap();
    let transpiled = Command::new(env!("CARGO_BIN_EXE_wasm2rs"))
        .arg("--component")
        .arg(format!("--hot-funcs={}", profile.display()))
        .arg(&wasm)
        .output()
        .unwrap();
    assert!(
        transpiled.status.success(),
        "{}",
        String::from_utf8_lossy(&transpiled.stderr)
    );
}

/// A trap ends the process through `exit(134)`; the profile of what ran up to it is still written.
#[test]
fn the_profile_is_written_when_the_guest_traps() {
    let core = r#"
(module
  (import "wasi:cli/environment@0.2.0" "get-arguments" (func $args (param i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 0))
  (func (export "wasi:cli/run@0.2.0#run") (result i32) unreachable))
"#;
    let world = r#"
package test:t;
world w {
  import wasi:cli/environment@0.2.0;
  export wasi:cli/run@0.2.0;
}
"#;
    let profile = common::scratch_dir("profile-trap").join("hot.txt");
    let out = example_command(&component_of(world, core), "profile-trap", &[], "1")
        .env("WASM2RS_PROFILE_OUT", &profile)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(134));
    let text = std::fs::read_to_string(&profile).expect("the profile is written on a trap");
    // function 0 is the import and 1 is `cabi_realloc`, which never ran
    let ran: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(ran, ["2"], "{text}");
}
