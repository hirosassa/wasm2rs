//! The generated `wasm2rs_catch` helper (typed traps): a guest trap or an uncaught
//! wasm exception is an `Err`, any other panic resumes unwinding.

use std::process::Command;

use wasm2rs::{FileContent, SplitOptions, TranspileOptions};

use crate::common;

const MODULE: &str = r#"(module
    (import "env" "boom" (func $boom))
    (tag $e)
    (memory 1)
    (func (export "add") (param i32 i32) (result i32) (i32.add (local.get 0) (local.get 1)))
    (func (export "trap") unreachable)
    (func (export "oob") (drop (i32.load (i32.const 65536))))
    (func (export "throw") throw $e)
    (func (export "delegate") try try throw $e delegate 1 catch_all unreachable end)
    (func (export "host") call $boom))"#;

const MAIN: &str = r#"
struct Host;
impl Imports for Host {
    fn import0(&mut self) { panic!("boom") }
}
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let mut inst = wasm2rs_catch(|| Instance::new(Host)).expect("instantiates");
    assert_eq!(wasm2rs_catch(|| inst.add(2, 3)).unwrap(), 5);
    let err = wasm2rs_catch(|| inst.trap()).unwrap_err();
    assert!(matches!(err, Wasm2RsError::Trap(Wasm2RsTrap::Unreachable)), "{err:?}");
    assert_eq!(err.to_string(), "unreachable");
    let err = wasm2rs_catch(|| inst.oob()).unwrap_err();
    assert!(matches!(err, Wasm2RsError::Trap(Wasm2RsTrap::OutOfBoundsMemoryAccess)), "{err:?}");
    for thrown in [wasm2rs_catch(|| inst.throw()), wasm2rs_catch(|| inst.delegate())] {
        let err = thrown.unwrap_err();
        assert!(matches!(err, Wasm2RsError::Exception { tag: 0 }), "{err:?}");
        assert_eq!(err.to_string(), "uncaught wasm exception (tag 0)");
    }
    let other = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wasm2rs_catch(|| inst.host())));
    let payload = other.expect_err("a host panic resumes unwinding");
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"boom"));
    fn error<T: std::error::Error + Send + Sync + 'static>() {}
    error::<Wasm2RsError>();
}
"#;

fn named() -> TranspileOptions {
    TranspileOptions::default().with_named_exports(true)
}

fn transpile(wat: &str, opts: &TranspileOptions) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok")
}

fn run(name: &str, program: &str) {
    let bin = common::build(name, program);
    let status = Command::new(&bin).status().expect("run generated binary");
    assert!(status.success(), "{name}: assertions failed");
}

#[test]
fn traps_and_uncaught_exceptions_are_errors_and_other_panics_resume() {
    run(
        "catch_helper",
        &format!("{}\n{MAIN}", transpile(MODULE, &named())),
    );
}

#[test]
fn the_helper_works_from_the_root_of_a_split_output() {
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let split = SplitOptions {
        funcs_per_file: 1,
        max_bytes_per_file: 0,
    };
    let mut files = Vec::new();
    wasm2rs::transpile_split_files_with_options(&wasm, &split, &named(), |f| {
        let FileContent::Text(mut code) = f.content else {
            panic!("no side files expected");
        };
        if f.name == "lib.rs" {
            code.push_str(MAIN);
        }
        files.push((f.name, code));
        Ok(())
    })
    .expect("transpile ok");
    let sources: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|(name, code)| (name.as_str(), code.clone().into_bytes()))
        .collect();
    let bin = common::build_crate("wasm2rs_catch_split", "lib.rs", &sources);
    let status = Command::new(&bin).status().expect("run generated binary");
    assert!(status.success(), "split output: assertions failed");
}

#[test]
fn a_module_that_cannot_trap_still_has_the_helper() {
    let out = transpile(r#"(module (func (export "f")))"#, &named());
    run(
        "catch_helper_no_traps",
        &format!("{out}\nfn main() {{ wasm2rs_catch(|| f()).unwrap(); }}"),
    );
}

#[test]
fn an_instantiation_trap_is_an_error() {
    let out = transpile(
        r#"(module (memory 1) (data (i32.const 65535) "ab"))"#,
        &named(),
    );
    run(
        "catch_helper_instantiate",
        &format!(
            "{out}\nfn main() {{ let r = wasm2rs_catch(Instance::new);\n\
             assert!(matches!(r, Err(Wasm2RsError::Trap(Wasm2RsTrap::OutOfBoundsMemoryAccess)))); }}"
        ),
    );
}

#[test]
fn an_export_named_like_the_helper_is_renamed() {
    let out = transpile(r#"(module (func (export "wasm2rs_catch")))"#, &named());
    run(
        "catch_helper_export_clash",
        &format!("{out}\nfn main() {{ wasm2rs_catch(|| wasm2rs_catch_()).unwrap(); }}"),
    );
}

#[test]
fn string_panic_output_has_no_helper() {
    let out = transpile(MODULE, &named().with_typed_traps(false));
    for absent in ["wasm2rs_catch", "Wasm2RsError"] {
        assert!(!out.contains(absent), "{absent} emitted:\n{out}");
    }
}
