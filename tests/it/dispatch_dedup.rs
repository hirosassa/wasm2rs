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

// Recursion through the table makes the dispatch guarded (call-depth limit), the
// `return_call_indirect` makes a `_tc` variant and the import makes the host arm.
const GUARDED_TC_HOST: &str = r#"
    (module
      (type $a (func (param i32) (result i32)))
      (type $b (func (param i32) (result i32)))
      (import "env" "h" (func $h (result i32)))
      (table 2 funcref)
      (elem (i32.const 0) $rec $g)
      (func $rec (param i32) (result i32)
        (if (result i32) (local.get 0)
          (then (return_call_indirect (type $a)
                  (i32.sub (local.get 0) (i32.const 1)) (i32.const 1)))
          (else (call $h))))
      (func $g (param i32) (result i32)
        (call_indirect (type $b) (local.get 0) (i32.const 0))))
    "#;

#[test]
fn forwarding_composes_with_the_depth_guard_the_tc_variant_and_a_host() {
    let wasm = wat::parse_str(GUARDED_TC_HOST).expect("valid wat");
    let generated = wasm2rs::transpile_with_options(
        &wasm,
        &wasm2rs::TranspileOptions::default().with_call_depth_limit(Some(1000)),
    )
    .expect("transpile ok");
    let program = format!(
        "{generated}\n{}",
        r#"
        struct H;
        impl Imports for H {
            fn import0(&mut self) -> i32 { 7 }
        }
        fn main() {
            let mut inst = Instance::new(H);
            assert_eq!(inst.func1(5), 7);
            assert_eq!(inst.call_ref_t1(1, 3), 7);
        }
        "#
    );
    let bin = crate::common::build("wasm2rs_dispatch_dedup_guarded", &program);
    let run = Command::new(&bin).output().expect("run generated binary");
    assert!(
        run.status.success(),
        "{:?} {} {}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    // both types are guarded and have a `_tc` variant, and the second forwards past the counter
    assert!(
        generated.contains("self.call_ref_t0_u(f, a0)"),
        "{generated}"
    );
    assert!(generated.contains("self.call_ref_t0_tc_u(f, a0, __tc)"));
}
