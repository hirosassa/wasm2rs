//! Integration tests for the `wasm2rs` command-line entry point.

use std::process::Command;

/// The compiled `wasm2rs` binary under test.
fn wasm2rs_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wasm2rs")
}

/// A three-function module, written to a temp `.wasm` file whose path is
/// returned alongside its containing directory.
fn write_sample_wasm(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wat = r#"(module
        (func $a (export "a") (result i32) i32.const 1)
        (func (export "b") (result i32) i32.const 2)
        (func (export "c") (result i32) (i32.add (call $a) (i32.const 2))))"#;
    let wasm = wat::parse_str(wat).expect("valid wat");
    let dir = crate::common::scratch_dir(&format!("wasm2rs_cli_{name}"));
    let input = dir.join("in.wasm");
    std::fs::write(&input, wasm).expect("write wasm");
    (dir, input)
}

/// With `funcs_per_file = 1` and a target directory, the CLI writes one chunk
/// file per function plus the `lib.rs` root.
#[test]
fn splits_into_a_directory_of_files() {
    let (dir, input) = write_sample_wasm("split");
    let out_dir = dir.join("out");

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success(), "wasm2rs exited nonzero");

    for name in ["lib.rs", "funcs_0.rs", "funcs_1.rs", "funcs_2.rs"] {
        let path = out_dir.join(name);
        let code = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("expected {name} to exist: {e}"));
        assert!(!code.is_empty(), "{name} is empty");
    }
    // The root declares every chunk module.
    let root = std::fs::read_to_string(out_dir.join("lib.rs")).unwrap();
    assert!(
        root.contains("mod funcs_2;"),
        "root missing chunk decl:\n{root}"
    );
}

/// Without a `funcs_per_file` argument the CLI writes a single output file
/// identical to the library's `transpile`.
#[test]
fn single_file_output_matches_library() {
    let (dir, input) = write_sample_wasm("single");
    let out_file = dir.join("out.rs");

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_file)
        .status()
        .expect("run wasm2rs");
    assert!(status.success(), "wasm2rs exited nonzero");

    let written = std::fs::read_to_string(&out_file).expect("read output");
    let wasm = std::fs::read(&input).unwrap();
    let expected = wasm2rs::transpile(&wasm).expect("transpile ok");
    assert_eq!(written, expected);
}

/// Splitting into a directory also drops a `Cargo.toml` next to the sources so
/// the emitted crate builds out of the box. The strong oracle is a real
/// `cargo build --release` of that crate: it proves the manifest is valid TOML
/// Cargo accepts, that `[lib] path = "lib.rs"` wires the root and its chunk
/// submodules together, and that the size profile is honored — none of which a
/// string check on the manifest could establish.
#[test]
fn split_output_ships_a_buildable_cargo_manifest() {
    let (dir, input) = write_sample_wasm("manifest");
    let out_dir = dir.join("crate");

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success(), "wasm2rs exited nonzero");

    let manifest = std::fs::read_to_string(out_dir.join("Cargo.toml"))
        .expect("split output should include a Cargo.toml");
    assert!(
        manifest.contains("[profile.release]"),
        "manifest missing release profile:\n{manifest}"
    );

    // Build the emitted crate as its own package. `--offline` keeps the test
    // hermetic; the generated code depends only on `std`, so nothing is fetched.
    let build = Command::new(env!("CARGO"))
        .current_dir(&out_dir)
        .args(["build", "--release", "--offline"])
        .output()
        .expect("run cargo build");
    assert!(
        build.status.success(),
        "generated crate failed to build:\n--- stderr ---\n{}",
        String::from_utf8_lossy(&build.stderr),
    );
    assert!(
        out_dir.join("target/release").is_dir(),
        "release artifacts were not produced"
    );
}

/// With no output path the CLI writes the transpiled Rust to stdout, byte-for-byte
/// identical to the library's `transpile`.
#[test]
fn no_output_arg_writes_to_stdout() {
    let (_dir, input) = write_sample_wasm("stdout");

    let out = Command::new(wasm2rs_bin())
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(out.status.success(), "wasm2rs exited nonzero");

    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let wasm = std::fs::read(&input).unwrap();
    let expected = wasm2rs::transpile(&wasm).expect("transpile ok");
    assert_eq!(stdout, expected);
}

/// With no arguments at all the CLI fails and prints the usage string, rather
/// than panicking or exiting successfully.
#[test]
fn missing_input_argument_fails_with_usage() {
    let out = Command::new(wasm2rs_bin()).output().expect("run wasm2rs");
    assert!(!out.status.success(), "expected a nonzero exit");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("usage: wasm2rs"),
        "expected usage on stderr, got: {stderr:?}",
    );
}

/// A non-numeric `funcs_per_file` argument is rejected with a message naming the
/// offending argument, not a panic from an unwrapped `parse`.
#[test]
fn non_numeric_split_argument_is_rejected() {
    let (dir, input) = write_sample_wasm("bad_arg");
    let out_dir = dir.join("out");

    let out = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("not-a-number")
        .output()
        .expect("run wasm2rs");
    assert!(!out.status.success(), "expected a nonzero exit");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("invalid funcs_per_file"),
        "expected an invalid-argument message, got: {stderr:?}",
    );
}

/// A missing input *file* (as opposed to a missing argument) fails with a read
/// error that names the path.
#[test]
fn unreadable_input_file_fails_with_a_read_error() {
    let missing =
        crate::common::scratch_dir("cli_missing_input").join("definitely_missing_input.wasm");
    let _ = std::fs::remove_file(&missing);

    let out = Command::new(wasm2rs_bin())
        .arg(&missing)
        .output()
        .expect("run wasm2rs");
    assert!(!out.status.success(), "expected a nonzero exit");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot read"),
        "expected a read error on stderr, got: {stderr:?}",
    );
}

/// A module that writes to a temp `.wasm` file for the `--unsafe-memory` tests:
/// one memory, one `i32.load`, one `i32.store`. Returns `(dir, input_path)`.
fn write_memory_wasm(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wat = r#"(module
        (memory 1)
        (func (export "l") (param i32) (result i32) (i32.load (local.get 0)))
        (func (export "s") (param i32 i32) (i32.store (local.get 0) (local.get 1))))"#;
    let wasm = wat::parse_str(wat).expect("valid wat");
    let dir = crate::common::scratch_dir(&format!("wasm2rs_cli_{name}"));
    let input = dir.join("in.wasm");
    std::fs::write(&input, wasm).expect("write wasm");
    (dir, input)
}

/// `--unsafe-memory` makes the CLI emit unchecked (`get_unchecked`) memory
/// access; without it the default output stays bounds-checked.
#[test]
fn unsafe_memory_flag_emits_unchecked_access() {
    let (_dir, input) = write_memory_wasm("unsafe_flag");

    let safe = Command::new(wasm2rs_bin())
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(safe.status.success(), "safe run exited nonzero");
    let safe_src = String::from_utf8_lossy(&safe.stdout);
    assert!(
        !safe_src.contains("get_unchecked"),
        "default output must stay bounds-checked",
    );

    let unsafe_out = Command::new(wasm2rs_bin())
        .arg("--unsafe-memory")
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(unsafe_out.status.success(), "unsafe run exited nonzero");
    let unsafe_src = String::from_utf8_lossy(&unsafe_out.stdout);
    assert!(
        unsafe_src.contains("get_unchecked") && unsafe_src.contains("unsafe"),
        "--unsafe-memory must emit unchecked access:\n{unsafe_src}",
    );
}

/// A non-numeric `--split-dispatch` value is a usage error: nonzero exit, the
/// bad value named on stderr, and nothing written to the output directory.
#[test]
fn rejects_a_non_numeric_split_dispatch_value() {
    let (dir, input) = write_sample_wasm("bad_split_dispatch");
    let out_dir = dir.join("out_bad_split_dispatch");
    let _ = std::fs::remove_dir_all(&out_dir);

    let output = Command::new(wasm2rs_bin())
        .arg("--split-dispatch=lots")
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .output()
        .expect("run wasm2rs");

    assert!(!output.status.success(), "expected a nonzero exit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid --split-dispatch value: lots"),
        "stderr was: {stderr}",
    );
    assert!(
        !out_dir.exists(),
        "no output should be written on a usage error"
    );
}

/// A chunk path that is already a directory makes the write fail: the CLI must
/// exit nonzero and say which file it could not write, not report success.
#[test]
fn a_failed_chunk_write_exits_nonzero_with_the_path() {
    let (dir, input) = write_sample_wasm("write_failure");
    let out_dir = dir.join("out_write_failure");
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(out_dir.join("lib.rs")).unwrap();

    let out = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("cannot write") && stderr.contains("lib.rs"),
        "{stderr}"
    );
}

/// `--named-exports` adds by-name wrappers to the CLI output, and also in a split
/// crate (where they live in the root, which sees every chunk's functions).
#[test]
fn named_exports_flag_adds_wrappers_single_and_split() {
    let (dir, input) = write_sample_wasm("named_exports");
    let single = dir.join("out.rs");
    let status = Command::new(wasm2rs_bin())
        .arg("--named-exports")
        .arg(&input)
        .arg(&single)
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    let code = std::fs::read_to_string(&single).expect("read output");
    assert!(code.contains("pub fn a() -> i32 { func0() }"), "{code}");

    let out_dir = dir.join("split");
    let status = Command::new(wasm2rs_bin())
        .arg("--named-exports")
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    let root = std::fs::read_to_string(out_dir.join("lib.rs")).expect("read lib.rs");
    for name in ["a", "b", "c"] {
        assert!(root.contains(&format!("pub fn {name}() -> i32")), "{root}");
    }
}

/// `--named-imports` names the `Imports` trait methods after the imports, in a
/// single file and in a split crate (where the trait lives in the root).
#[test]
fn named_imports_flag_names_the_trait_methods_single_and_split() {
    let wasm = wat::parse_str(
        r#"(module
            (import "env" "log" (func (param i32)))
            (func (export "f") (call 0 (i32.const 1))))"#,
    )
    .expect("valid wat");
    let dir = crate::common::scratch_dir("wasm2rs_cli_named_imports");
    let input = dir.join("in.wasm");
    std::fs::write(&input, wasm).expect("write wasm");

    let single = dir.join("out.rs");
    let status = Command::new(wasm2rs_bin())
        .arg("--named-imports")
        .arg(&input)
        .arg(&single)
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    let code = std::fs::read_to_string(&single).expect("read output");
    assert!(code.contains("fn env_log(&mut self, a0: i32);"), "{code}");
    assert!(!code.contains("fn import0("), "{code}");

    let out_dir = dir.join("split");
    let status = Command::new(wasm2rs_bin())
        .arg("--named-imports")
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    let mut all = String::new();
    for entry in std::fs::read_dir(&out_dir).expect("read split dir") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            all.push_str(&std::fs::read_to_string(path).expect("read chunk"));
        }
    }
    assert!(all.contains("fn env_log(&mut self, a0: i32);"), "{all}");
    assert!(all.contains("self.imports.env_log("), "{all}");
}

/// Run the CLI with `args`, assert it fails, and return its stderr.
fn failing_stderr(args: &[&std::path::Path]) -> String {
    let run = Command::new(wasm2rs_bin())
        .args(args)
        .output()
        .expect("run wasm2rs");
    assert!(!run.status.success(), "expected a nonzero exit");
    String::from_utf8_lossy(&run.stderr).into_owned()
}

/// A component with one core module, written next to a fresh scratch directory.
fn write_component(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wasm = wat::parse_str(r#"(component (core module (func (export "a"))))"#).expect("wat");
    let dir = std::env::temp_dir().join(format!("wasm2rs_cli_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let input = dir.join("c.wasm");
    std::fs::write(&input, wasm).expect("write component");
    (dir, input)
}

#[test]
fn extract_core_reports_a_directory_it_cannot_create() {
    // The parent of the requested directory is a regular file, so the directory
    // cannot exist on any platform (and regardless of the user's privileges).
    let (dir, input) = write_component("extract_mkdir");
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("write blocker");
    let out = blocker.join("modules");

    let stderr = failing_stderr(&["--extract-core".as_ref(), &input, &out]);
    assert!(
        stderr.starts_with(&format!("wasm2rs: cannot create {}: ", out.display())),
        "{stderr}"
    );
    assert!(blocker.is_file(), "the blocking file must be untouched");
}

#[test]
fn extract_core_reports_a_module_file_it_cannot_write() {
    // `module0.wasm` already exists as a directory, so writing the file fails.
    let (dir, input) = write_component("extract_write");
    let out = dir.join("out");
    std::fs::create_dir_all(out.join("module0.wasm")).expect("create blocking dir");

    let stderr = failing_stderr(&["--extract-core".as_ref(), &input, &out]);
    assert!(
        stderr.starts_with(&format!(
            "wasm2rs: cannot write {}: ",
            out.join("module0.wasm").display()
        )),
        "{stderr}"
    );
}

#[test]
fn an_output_file_in_a_missing_directory_is_reported() {
    let (dir, input) = write_sample_wasm("output_missing_dir");
    let output = dir.join("no-such-dir").join("out.rs");

    let stderr = failing_stderr(&[&input, &output]);
    assert!(
        stderr.starts_with(&format!("wasm2rs: cannot write {}: ", output.display())),
        "{stderr}"
    );
    assert!(!output.exists());
}

#[test]
fn a_split_output_directory_that_cannot_be_created_is_reported() {
    let (dir, input) = write_sample_wasm("split_mkdir");
    let blocker = dir.join("split_blocker");
    std::fs::write(&blocker, b"not a directory").expect("write blocker");
    let out = blocker.join("crate");

    let stderr = failing_stderr(&[&input, &out, "1".as_ref()]);
    assert!(
        stderr.starts_with(&format!("wasm2rs: cannot create {}: ", out.display())),
        "{stderr}"
    );
}

/// An unknown `--xxx` option must be refused, not silently taken as the output
/// file name (which would also create a stray file).
#[test]
fn unknown_option_is_rejected_and_creates_no_file() {
    let (dir, input) = write_sample_wasm("unknown_option");
    let stray = dir.join("--bogus");
    let _ = std::fs::remove_file(&stray);

    let out = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg("--bogus")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("unknown option") && stderr.contains("--bogus"),
        "{stderr}"
    );
    assert!(!stray.exists(), "a file named after the option was created");
}

/// Everything after `--` is positional, so a path that starts with `-` is still
/// reachable.
#[test]
fn double_dash_allows_a_dash_prefixed_output_path() {
    let (dir, input) = write_sample_wasm("double_dash");
    let out_file = dir.join("-out.rs");
    let _ = std::fs::remove_file(&out_file);

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg("--")
        .arg("-out.rs")
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out_file.exists());
}

#[test]
fn help_prints_usage_to_stdout_and_succeeds() {
    for flag in ["--help", "-h"] {
        let out = Command::new(wasm2rs_bin()).arg(flag).output().unwrap();
        assert!(out.status.success(), "{flag} exited nonzero");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.starts_with("usage: wasm2rs"), "{flag}: {stdout}");
    }
}

#[test]
fn version_prints_the_package_version_and_succeeds() {
    for flag in ["--version", "-V"] {
        let out = Command::new(wasm2rs_bin()).arg(flag).output().unwrap();
        assert!(out.status.success(), "{flag} exited nonzero");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.trim(),
            format!("wasm2rs {}", env!("CARGO_PKG_VERSION"))
        );
    }
}

/// With several chunk writes failing, the CLI reports the first failure (not the
/// last) and stops generating: the root `lib.rs`, emitted after every chunk, is
/// never written.
#[test]
fn split_write_keeps_the_first_error_and_stops() {
    let (dir, input) = write_sample_wasm("first_error");
    let out_dir = dir.join("out_first_error");
    let _ = std::fs::remove_dir_all(&out_dir);
    for name in ["funcs_0.rs", "funcs_2.rs"] {
        std::fs::create_dir_all(out_dir.join(name)).unwrap();
    }

    let out = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("funcs_0.rs") && !stderr.contains("funcs_2.rs"),
        "{stderr}"
    );
    assert!(!out_dir.join("lib.rs").exists(), "generation did not stop");
}

/// A module with one 5000-byte data segment, written like [`write_sample_wasm`].
fn write_data_wasm(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wat = format!(
        r#"(module (memory 1) (data (i32.const 0) "{}")
            (func (export "a") (result i32) i32.const 1)
            (func (export "b") (result i32) i32.const 2))"#,
        "\\ab".repeat(5000)
    );
    let dir = crate::common::scratch_dir(&format!("wasm2rs_cli_{name}"));
    let input = dir.join("in.wasm");
    std::fs::write(&input, wat::parse_str(wat).expect("valid wat")).expect("write wasm");
    (dir, input)
}

#[test]
fn data_files_writes_the_segment_next_to_lib_rs() {
    let (dir, input) = write_data_wasm("data_files");
    let out_dir = dir.join("out");
    let _ = std::fs::remove_dir_all(&out_dir);

    let status = Command::new(wasm2rs_bin())
        .arg("--data-files")
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    assert_eq!(
        std::fs::read(out_dir.join("data_0.bin")).unwrap(),
        vec![0xab; 5000]
    );
    let root = std::fs::read_to_string(out_dir.join("lib.rs")).unwrap();
    assert!(root.contains("include_bytes!(\"data_0.bin\")"), "{root}");
}

#[test]
fn split_output_writes_data_files_by_default() {
    let (dir, input) = write_data_wasm("data_files_default");
    let out_dir = dir.join("out");
    let _ = std::fs::remove_dir_all(&out_dir);

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    assert_eq!(
        std::fs::read(out_dir.join("data_0.bin")).unwrap(),
        vec![0xab; 5000]
    );
    let root = std::fs::read_to_string(out_dir.join("lib.rs")).unwrap();
    assert!(root.contains("include_bytes!(\"data_0.bin\")"), "{root}");
}

#[test]
fn no_data_files_keeps_the_segment_inline_in_a_split_output() {
    let (dir, input) = write_data_wasm("no_data_files");
    let out_dir = dir.join("out");
    let _ = std::fs::remove_dir_all(&out_dir);

    let status = Command::new(wasm2rs_bin())
        .arg("--no-data-files")
        .arg(&input)
        .arg(&out_dir)
        .arg("1")
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    assert!(!out_dir.join("data_0.bin").exists());
    let root = std::fs::read_to_string(out_dir.join("lib.rs")).unwrap();
    assert!(!root.contains("include_bytes!"), "{root}");
}

#[test]
fn a_single_file_output_keeps_the_segment_inline() {
    let (dir, input) = write_data_wasm("data_files_single");
    let out = dir.join("out.rs");

    let status = Command::new(wasm2rs_bin())
        .arg(&input)
        .arg(&out)
        .status()
        .expect("run wasm2rs");
    assert!(status.success());
    let rust = std::fs::read_to_string(&out).unwrap();
    assert!(!rust.contains("include_bytes!"), "{rust}");
}

#[test]
fn data_files_and_no_data_files_contradict_each_other() {
    let (dir, input) = write_data_wasm("data_files_contradict");
    let out = Command::new(wasm2rs_bin())
        .args(["--data-files", "--no-data-files"])
        .arg(&input)
        .arg(dir.join("out"))
        .arg("1")
        .output()
        .expect("run wasm2rs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("contradict"), "{stderr}");
}

#[test]
fn data_files_needs_a_split_output() {
    let (dir, input) = write_data_wasm("data_files_unsplit");
    let out = Command::new(wasm2rs_bin())
        .arg("--data-files")
        .arg(&input)
        .arg(dir.join("out.rs"))
        .output()
        .expect("run wasm2rs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--data-files needs a split output"),
        "{stderr}"
    );
}

/// A module with an `unreachable`, so `--typed-traps` has something to type.
fn write_trapping_wasm(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wasm = wat::parse_str(r#"(module (func (export "f") unreachable))"#).expect("valid wat");
    let dir = crate::common::scratch_dir(&format!("wasm2rs_cli_{name}"));
    let input = dir.join("in.wasm");
    std::fs::write(&input, wasm).expect("write wasm");
    (dir, input)
}

/// The CLI's stdout (and exit success) for `args`.
fn cli_stdout(args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let out = Command::new(wasm2rs_bin())
        .args(args)
        .output()
        .expect("run wasm2rs");
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).expect("utf8 output"))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

/// Typed traps are on by default, so `--typed-traps` changes nothing (its output is
/// byte-identical to the default's) and `--no-typed-traps` is what differs.
#[test]
fn typed_traps_are_the_default_and_no_typed_traps_opts_out() {
    let (_dir, input) = write_trapping_wasm("no_typed_traps");
    let input = input.as_os_str();
    let default = cli_stdout(&[input]).expect("default");
    let on = cli_stdout(&["--typed-traps".as_ref(), input]).expect("--typed-traps");
    let off = cli_stdout(&["--no-typed-traps".as_ref(), input]).expect("--no-typed-traps");
    assert_eq!(on, default);
    assert!(default.contains("Wasm2RsTrap"), "{default}");
    assert!(!off.contains("Wasm2RsTrap"), "{off}");
}

/// The two flags contradict each other, in either order, rather than one
/// silently winning.
#[test]
fn typed_traps_and_no_typed_traps_conflict() {
    let (_dir, input) = write_trapping_wasm("typed_traps_conflict");
    let input = input.as_os_str();
    for pair in [
        ["--typed-traps", "--no-typed-traps"],
        ["--no-typed-traps", "--typed-traps"],
    ] {
        let err = cli_stdout(&[pair[0].as_ref(), pair[1].as_ref(), input]).expect_err("conflict");
        assert!(
            err.contains("--typed-traps") && err.contains("--no-typed-traps"),
            "{err}"
        );
    }
}

/// `--no-typed-traps` is a code-generation flag, so `--dump` (which generates no
/// code) refuses it by name like `--typed-traps`.
#[test]
fn dump_refuses_no_typed_traps() {
    let (_dir, input) = write_trapping_wasm("no_typed_traps_dump");
    let err = cli_stdout(&[
        "--dump".as_ref(),
        "--no-typed-traps".as_ref(),
        input.as_os_str(),
    ])
    .expect_err("--dump refuses it");
    assert!(err.contains("--no-typed-traps"), "{err}");
}

/// `--fuel` adds the budget to the output; without it the output is the library default.
#[test]
fn fuel_flag_adds_the_budget_and_is_off_by_default() {
    let (_dir, input) = write_sample_wasm("fuel");
    let run = |extra: &[&str]| {
        let out = Command::new(wasm2rs_bin())
            .args(extra)
            .arg(&input)
            .output()
            .expect("run wasm2rs");
        assert!(out.status.success(), "wasm2rs exited nonzero");
        String::from_utf8(out.stdout).expect("utf8")
    };
    let plain = run(&[]);
    let fueled = run(&["--fuel"]);
    assert!(!plain.contains("fuel"));
    assert!(fueled.contains("pub fn set_fuel") && fueled.contains("trap_out_of_fuel()"));
}

/// `--epoch` adds the epoch deadline check to the output; without it nothing is added.
#[test]
fn epoch_flag_adds_the_deadline_check_and_is_off_by_default() {
    let (_dir, input) = write_sample_wasm("epoch");
    let run = |extra: &[&str]| {
        let out = Command::new(wasm2rs_bin())
            .args(extra)
            .arg(&input)
            .output()
            .expect("run wasm2rs");
        assert!(out.status.success(), "wasm2rs exited nonzero");
        String::from_utf8(out.stdout).expect("utf8")
    };
    let plain = run(&[]);
    let with = run(&["--epoch"]);
    assert!(!plain.contains("epoch"));
    assert!(with.contains("pub fn set_epoch_deadline") && with.contains("trap_epoch_deadline()"));
}

/// `--hot-funcs=<file>` keeps the listed functions fully optimized and marks the others cold;
/// a line is an index or the `funcN` name a profile shows, and `#` starts a comment.
#[test]
fn hot_funcs_flag_marks_the_unlisted_functions_cold() {
    let (dir, input) = write_sample_wasm("hot_funcs");
    let list = dir.join("hot.txt");
    std::fs::write(&list, "# the profile\nfunc1_part0\n\n").expect("write list");

    let output = Command::new(wasm2rs_bin())
        .arg(format!("--hot-funcs={}", list.display()))
        .arg(&input)
        .output()
        .expect("run wasm2rs");

    assert!(output.status.success(), "{output:?}");
    let src = String::from_utf8_lossy(&output.stdout);
    assert_eq!(src.matches("optimize(size)").count(), 2, "{src}");
}

/// `--func-names` puts the `name` section names in the identifiers.
#[test]
fn func_names_flag_renames_the_functions() {
    let dir = crate::common::scratch_dir("cli_func_names");
    let input = dir.join("in.wasm");
    let wasm = wat::parse_str(r#"(module (func $parse (export "p")))"#).expect("valid wat");
    std::fs::write(&input, wasm).expect("write wasm");
    let out = Command::new(wasm2rs_bin())
        .arg("--func-names")
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("fn func0__parse("));
    std::fs::remove_dir_all(&dir).ok();
}

/// A line that is neither an index nor a `funcN` name is a usage error naming the line.
#[test]
fn hot_funcs_flag_rejects_a_bad_line() {
    let (dir, input) = write_sample_wasm("hot_funcs_bad");
    let list = dir.join("hot.txt");
    std::fs::write(&list, "0\nfunc1_extra\n").expect("write list");

    let output = Command::new(wasm2rs_bin())
        .arg(format!("--hot-funcs={}", list.display()))
        .arg(&input)
        .output()
        .expect("run wasm2rs");

    assert!(!output.status.success(), "expected a nonzero exit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("hot.txt:2"), "stderr was: {stderr}");
}

/// A list that cannot be read is a usage error too, and no source is printed.
#[test]
fn hot_funcs_flag_rejects_a_missing_file() {
    let (dir, input) = write_sample_wasm("hot_funcs_missing");

    let output = Command::new(wasm2rs_bin())
        .arg(format!("--hot-funcs={}", dir.join("nope.txt").display()))
        .arg(&input)
        .output()
        .expect("run wasm2rs");

    assert!(!output.status.success(), "expected a nonzero exit");
    assert!(output.stdout.is_empty());
}

/// `--outline=N` moves runs of a long function body into closures; without it nothing changes,
/// and a value that is not a number is a usage error.
#[test]
fn outline_flag_moves_long_runs_into_closures() {
    let (_dir, input) = write_sample_wasm("outline");
    let stores: String = (0..120)
        .map(|k| format!("(global.set $g (i32.add (global.get $g) (i32.const {k})))"))
        .collect();
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0)) (func (export \"f\") (result i32) {stores} (global.get $g)))"
    );
    std::fs::write(&input, wat::parse_str(wat).expect("valid wat")).expect("write wasm");
    let run = |flag: Option<&str>| {
        let mut cmd = Command::new(wasm2rs_bin());
        cmd.args(flag).arg(&input);
        cmd.output().expect("run wasm2rs")
    };

    let plain = run(None);
    assert!(plain.status.success(), "{plain:?}");
    assert!(!String::from_utf8_lossy(&plain.stdout).contains(" = (|| "));
    let outlined = run(Some("--outline=30"));
    assert!(outlined.status.success(), "{outlined:?}");
    assert!(String::from_utf8_lossy(&outlined.stdout).contains(" = (|| "));
    assert_eq!(run(Some("--outline=0")).stdout, plain.stdout);

    let bad = run(Some("--outline=lots"));
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid --outline value"));
}

/// `--profile-funcs` emits the recorder; with `--hot-funcs` it is a usage error, and without it
/// the output has no recorder at all.
#[test]
fn profile_funcs_flag_emits_the_recorder_and_excludes_hot_funcs() {
    let (dir, input) = write_sample_wasm("profile_funcs");
    let run = |args: &[&str]| {
        Command::new(wasm2rs_bin())
            .args(args)
            .arg(&input)
            .output()
            .expect("run wasm2rs")
    };
    let plain = run(&[]);
    let with = run(&["--profile-funcs"]);
    assert!(with.status.success(), "{with:?}");
    assert!(!String::from_utf8_lossy(&plain.stdout).contains("WASM2RS_PROFILE"));
    assert!(String::from_utf8_lossy(&with.stdout).contains("pub fn wasm2rs_profile_hot_funcs"));

    let list = dir.join("hot.txt");
    std::fs::write(&list, "0\n").expect("write list");
    let both = run(&[
        "--profile-funcs",
        &format!("--hot-funcs={}", list.display()),
    ]);
    assert!(!both.status.success(), "expected a nonzero exit");
    assert!(String::from_utf8_lossy(&both.stderr).contains("cannot be combined"));
    // rejected before the list is read when `--profile-funcs` comes first
    let missing = dir.join("nope.txt");
    let early = run(&[
        "--profile-funcs",
        &format!("--hot-funcs={}", missing.display()),
    ]);
    assert!(String::from_utf8_lossy(&early.stderr).contains("cannot be combined"));
}

/// A module with state (a global and a table), so that `--split-crates` has functions to move.
fn write_stateful_wasm(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wat = r#"(module
        (memory 1)
        (global $g (mut i32) (i32.const 0))
        (func $a (result i32) (global.set $g (i32.add (global.get $g) (i32.const 1))) (global.get $g))
        (func (export "f") (result i32) (call $a)))"#;
    let dir = crate::common::scratch_dir(&format!("wasm2rs_cli_{name}"));
    let input = dir.join("in.wasm");
    std::fs::write(&input, wat::parse_str(wat).expect("valid wat")).expect("write wasm");
    (dir, input)
}

/// `--split-crates=N` writes a crate per file and a `build.sh` that builds them in order.
#[cfg(unix)]
#[test]
fn split_crates_writes_the_crates_and_a_build_script_that_works() {
    let (dir, input) = write_stateful_wasm("split_crates");
    let out_dir = dir.join("crates");
    let out = Command::new(wasm2rs_bin())
        .args(["--named-exports", "--split-crates=2"])
        .arg(&input)
        .arg(&out_dir)
        .output()
        .expect("run wasm2rs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in [
        "wasm2rs_core.rs",
        "wasm2rs_part0.rs",
        "wasm2rs_part1.rs",
        "wasm2rs_top.rs",
        "build.sh",
    ] {
        assert!(out_dir.join(name).exists(), "{name} is missing");
    }
    let built = Command::new("sh")
        .arg(out_dir.join("build.sh"))
        .env("OPT", "-C opt-level=0")
        .output()
        .expect("run build.sh");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(out_dir.join("libwasm2rs_top.rlib").exists());
}

/// The directory is required, and so is not combining it with the file splitting of
/// `funcs_per_file`.
#[test]
fn split_crates_refuses_what_it_cannot_do() {
    let (dir, input) = write_stateful_wasm("split_crates_err");
    let no_dir = Command::new(wasm2rs_bin())
        .arg("--split-crates=2")
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(!no_dir.status.success());
    assert!(String::from_utf8_lossy(&no_dir.stderr).contains("output directory"));

    let with_files = Command::new(wasm2rs_bin())
        .arg("--split-crates=2")
        .arg(&input)
        .arg(dir.join("out"))
        .arg("1")
        .output()
        .expect("run wasm2rs");
    assert!(!with_files.status.success());
    assert!(String::from_utf8_lossy(&with_files.stderr).contains("funcs_per_file"));

    let bad = Command::new(wasm2rs_bin())
        .arg("--split-crates=x")
        .arg(&input)
        .arg(dir.join("out2"))
        .output()
        .expect("run wasm2rs");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("invalid --split-crates"));

    let dump = Command::new(wasm2rs_bin())
        .args(["--dump", "--split-crates=2"])
        .arg(&input)
        .output()
        .expect("run wasm2rs");
    assert!(String::from_utf8_lossy(&dump.stderr).contains("--split-crates"));
}

/// `--time` prints one line per transpile phase to stderr and leaves the output untouched.
#[test]
fn time_flag_reports_phases_on_stderr_without_changing_the_output() {
    let (dir, input) = write_sample_wasm("time");
    let plain = dir.join("plain.rs");
    let timed = dir.join("timed.rs");

    let run = |out: &std::path::Path, time: bool| {
        let mut cmd = Command::new(wasm2rs_bin());
        if time {
            cmd.arg("--time");
        }
        cmd.arg(&input).arg(out).output().expect("run wasm2rs")
    };
    let quiet = run(&plain, false);
    let loud = run(&timed, true);
    assert!(quiet.status.success() && loud.status.success());
    assert!(
        quiet.stderr.is_empty(),
        "stderr without --time: {}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let report = String::from_utf8_lossy(&loud.stderr);
    for phase in [
        "\n  parse (validate + parse): ",
        "\n  build_ctx: ",
        "\n  codegen (wall): ",
        "\n    per function: render (cpu): ",
        "\n    per function: strip parens (cpu): ",
        "\n    consume (concat, in order): ",
        "\n  finish (helpers, head, tail): ",
        "\n  write: ",
        "\n  total: ",
    ] {
        assert!(report.contains(phase), "no `{phase}` in:\n{report}");
    }
    assert_eq!(
        std::fs::read(&plain).unwrap(),
        std::fs::read(&timed).unwrap(),
        "--time changed the generated code"
    );
}

/// `--split-crates` adds its own phase to the report.
#[test]
fn time_flag_reports_the_split_crates_phase() {
    let (dir, input) = write_sample_wasm("time_crates");
    let out = Command::new(wasm2rs_bin())
        .args(["--time", "--split-crates=2"])
        .arg(&input)
        .arg(dir.join("crates"))
        .output()
        .expect("run wasm2rs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = String::from_utf8_lossy(&out.stderr);
    assert!(
        report.contains("split_crates"),
        "no split phase in:\n{report}"
    );
}
