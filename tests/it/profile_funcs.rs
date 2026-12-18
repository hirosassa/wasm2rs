//! `TranspileOptions::profile_funcs` (#500): the output records which functions ran and can dump
//! them as a `--hot-funcs` file. Without the option the output is what it always was.

use std::process::Command;

use crate::common;

/// An import first, so the dumped indices (full function indices) are not the defined-function
/// positions: the import is function 0, then ran=1, leaf=2, unused=3, viaTable=4, indirect=5.
/// `unused` is never called and `viaTable` is reached through `call_indirect` only.
const WAT: &str = r#"(module
    (import "env" "tick" (func $tick))
    (table 1 funcref) (elem (i32.const 0) $viaTable)
    (func $ran (export "ran") (result i32) (call $tick) (drop (call $leaf)) (i32.const 1))
    (func $leaf (result i32) (i32.const 7))
    (func $unused (export "unused") (result i32) (i32.const 2))
    (func $viaTable (result i32) (i32.const 3))
    (func (export "indirect") (result i32) (call_indirect (result i32) (i32.const 0))))"#;

/// Appended to a generated program: `ran()` is the indices the dump lists, without its header.
const PRELUDE: &str = r#"
fn ran() -> Vec<String> {
    wasm2rs_profile_hot_funcs().lines().filter(|l| !l.starts_with('#')).map(|l| l.split('#').next().unwrap().trim().to_string()).collect()
}
"#;

fn profiled() -> wasm2rs::TranspileOptions {
    wasm2rs::TranspileOptions::default().with_profile_funcs(true)
}

fn transpile_wat(wat: &str, opts: &wasm2rs::TranspileOptions) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok")
}

/// Builds `generated` + [`PRELUDE`] + `main_src` and asserts the program exits 0.
fn run_ok(name: &str, generated: &str, main_src: &str) {
    let bin = common::build(name, &format!("{generated}\n{PRELUDE}\n{main_src}\n"));
    let run = Command::new(&bin).status().expect("run");
    assert!(run.success(), "{}", bin.display());
}

#[test]
fn without_the_option_nothing_is_recorded() {
    let plain = transpile_wat(WAT, &wasm2rs::TranspileOptions::default());
    assert!(!plain.contains("WASM2RS_PROFILE"), "{plain}");
    let off = wasm2rs::TranspileOptions::default().with_profile_funcs(false);
    assert_eq!(transpile_wat(WAT, &off), plain);
}

#[test]
fn the_dump_lists_exactly_the_functions_that_ran() {
    run_ok(
        "profile_funcs_dump",
        &transpile_wat(WAT, &profiled()),
        r#"struct Host;
impl Imports for Host { fn import0(&mut self) {} }
fn main() {
    let mut m = Instance::new(Host);
    assert!(ran().is_empty());
    m.func1();
    assert_eq!(ran(), ["1", "2"]);
    m.func5();
    assert_eq!(ran(), ["1", "2", "4", "5"]);
}"#,
    );
}

#[test]
fn profile_funcs_and_hot_funcs_cannot_be_combined() {
    let opts = profiled().with_hot_funcs(Some(vec![1]));
    let wasm = wat::parse_str(WAT).expect("valid wat");
    let err = wasm2rs::transpile_with_options(&wasm, &opts).expect_err("must be rejected");
    assert!(err.to_string().contains("cannot be combined"), "{err}");
}

/// A split output with free functions per chunk (`cgu`) records into the one static of the
/// crate root, so `func1` and its `leaf` both show.
#[test]
fn a_split_cgu_output_records_into_the_root_static() {
    let wasm = wat::parse_str(WAT).expect("valid wat");
    let mut files = Vec::new();
    wasm2rs::transpile_split_with_options(
        &wasm,
        &wasm2rs::SplitOptions {
            funcs_per_file: 2,
            max_bytes_per_file: 0,
        },
        &profiled().with_cgu(1),
        |f| {
            files.push(f);
            Ok(())
        },
    )
    .expect("transpile ok");
    let main = r#"
struct Host;
impl Imports for Host { fn import0(&mut self) {} }
fn main() {
    let mut m = Instance::new(Host);
    m.func1();
    assert_eq!(ran(), ["1", "2"]);
}
"#;
    let sources: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|f| {
            let mut code = f.code.clone();
            if f.name == "lib.rs" {
                code.push_str(PRELUDE);
                code.push_str(main);
            }
            (f.name.as_str(), code.into_bytes())
        })
        .collect();
    let bin = common::build_crate("profile_funcs_split_cgu", "lib.rs", &sources);
    let run = Command::new(&bin).status().expect("run");
    assert!(run.success(), "{}", bin.display());
}

/// A function with a tail call is emitted as a `_tc` body behind a wrapper; both count as the
/// one function, and the callee of the tail call is recorded too.
#[test]
fn a_tail_calling_function_records_itself_and_its_callee() {
    let wat = r#"(module
        (func $to (result i32) (i32.const 9))
        (func (export "f") (result i32) (return_call $to))
        (func (export "g") (result i32) (i32.const 1)))"#;
    run_ok(
        "profile_funcs_tail_call",
        &transpile_wat(wat, &profiled()),
        r#"fn main() {
    assert_eq!(func1(), 9);
    assert_eq!(ran(), ["0", "1"]);
}"#,
    );
}

/// The recorder runs ahead of the fuel and epoch checkpoints, so a function that traps on its
/// first checkpoint is still recorded, and the options combine.
#[test]
fn recording_combines_with_fuel_and_epoch() {
    let wat = r#"(module
        (func $spin (export "spin") (loop $l (br $l)))
        (func (export "idle") (result i32) (i32.const 1)))"#;
    let opts = profiled().with_fuel(true).with_epoch(true);
    run_ok(
        "profile_funcs_fuel_epoch",
        &transpile_wat(wat, &opts),
        r#"fn main() {
    let mut m = Instance::new();
    m.set_fuel(10);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.func0()));
    assert!(r.is_err());
    assert_eq!(ran(), ["0"]);
}"#,
    );
}

/// The dump shows each function's `name` section name after a `#`, which `--hot-funcs` skips.
#[test]
fn the_dump_names_the_functions_that_ran() {
    run_ok(
        "profile_funcs_names",
        &transpile_wat(WAT, &profiled()),
        r#"struct Host;
impl Imports for Host { fn import0(&mut self) {} }
fn main() {
    let mut m = Instance::new(Host);
    m.func1();
    assert_eq!(ran(), ["1", "2"]);
    let dump = wasm2rs_profile_hot_funcs();
    assert!(dump.contains("\n1  # $ran\n"), "{dump}");
    assert!(dump.contains("\n2  # $leaf\n"), "{dump}");
}"#,
    );
}

/// A module without names dumps bare indices, exactly as before.
#[test]
fn an_unnamed_module_dumps_bare_indices() {
    let out = transpile_wat(r#"(module (func (export "f")))"#, &profiled());
    assert!(!out.contains("WASM2RS_PROFILE_NAMES"), "{out}");
}
