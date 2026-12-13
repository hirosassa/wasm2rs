//! Function types with the same signature and the same targets share one dispatch `match`:
//! the first keeps the arms and the others forward to it. A component built from a language
//! runtime has hundreds of such types (componentize-py: 457 types in 48 signatures, 443 000
//! lines of `match` arms of 1.9 M), and `rustc` pays about 6 KB of memory per arm line.

use std::process::Command;

const TWO_TYPES: &str = r#"
    (module
      (type $a (func (param i32) (result i32)))
      (type $b (func (param i32) (result i32)))
      (table 2 funcref)
      (elem (i32.const 0) $inc $dbl)
      (func $inc (param i32) (result i32) (i32.add (local.get 0) (i32.const 1)))
      (func $dbl (param i32) (result i32) (i32.mul (local.get 0) (i32.const 2)))
      (func $get (param i32) (result funcref) (table.get (local.get 0)))
      (func $ca (param i32 i32) (result i32)
        (call_indirect (type $a) (local.get 1) (local.get 0)))
      (func $cb (param i32 i32) (result i32)
        (call_indirect (type $b) (local.get 1) (local.get 0))))
    "#;

fn method_body<'a>(generated: &'a str, name: &str) -> &'a str {
    let start = generated
        .find(&format!("pub fn {name}("))
        .expect("dispatch method emitted");
    let body = &generated[start..];
    &body[..body.find("\n    }\n").expect("end of method")]
}

#[test]
fn a_second_type_with_the_same_targets_forwards_to_the_first() {
    let wasm = wat::parse_str(TWO_TYPES).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    assert!(method_body(&generated, "call_ref_t0").contains("0u32 =>"));
    let second = method_body(&generated, "call_ref_t1");
    assert!(!second.contains("u32 =>"), "arms repeated:\n{second}");
    assert!(second.contains("self.call_ref_t0(f, a0)"), "{second}");
}

#[test]
fn both_dispatch_methods_still_reach_the_targets_and_trap_on_a_bad_handle() {
    let wasm = wat::parse_str(TWO_TYPES).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    let program = format!(
        "{generated}\n{}",
        r#"
        fn main() {
            let mut inst = Instance::new();
            let f = inst.func2(1);
            assert_eq!(inst.call_ref_t0(f, 5), 10);
            assert_eq!(inst.call_ref_t1(f, 5), 10);
            assert_eq!(inst.func3(0, 7), 8);
            assert_eq!(inst.func4(1, 7), 14);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut i = Instance::new();
                i.call_ref_t1(99, 1)
            }));
            assert!(r.is_err());
        }
        "#
    );
    let bin = crate::common::build("wasm2rs_dispatch_dedup", &program);
    let run = Command::new(&bin).output().expect("run generated binary");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}
