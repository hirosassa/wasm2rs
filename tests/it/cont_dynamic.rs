//! `cont.new` on a funcref that does not come straight from `ref.func` (issue #607): it
//! can be any function the module or the host can name with the continuation's type.

use crate::common;

use common::{compile_run, compile_run_split, expect_trap_with};
use wasm2rs::{TranspileError, transpile};

/// Check that transpiling `wasm` is rejected as unsupported, for a reason naming `needle`.
fn assert_rejected(wasm: &[u8], needle: &str) {
    let err = transpile(wasm).expect_err("must be rejected");
    assert!(
        matches!(err.root(), TranspileError::Unsupported(_)) && err.to_string().contains(needle),
        "{err}"
    );
}

#[test]
fn cont_new_takes_a_funcref_from_a_local() {
    compile_run(
        "cont_dyn_local",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (global $hits (mut i32) (i32.const 0))
            (elem declare func $body)
            (func $body (global.set $hits (i32.add (global.get $hits) (i32.const 1))))
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $body))
              (resume $ct (cont.new $ct (local.get $f)))
              (global.get $hits)))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 1);",
    );
}

/// `$gen` yields 10 and 20, then returns its parameter; `$drive` sums them all.
const GENERATOR: &str = r#"
    (type $ft (func (param i32) (result i32)))
    (type $ct (cont $ft))
    (type $rft (func (result i32)))
    (type $rct (cont $rft))
    (tag $yield (param i32))
    (func $gen (param $last i32) (result i32)
      i32.const 10 suspend $yield
      i32.const 20 suspend $yield
      local.get $last)
    (func $drive (param $k (ref $ct)) (result i32)
      (local $acc i32) (local $rest (ref null $rct))
      (block $first (result i32 (ref $rct))
        i32.const 12 local.get $k resume $ct (on $yield $first)
        unreachable)
      local.set $rest local.set $acc
      (loop $again
        (block $on_yield (result i32 (ref $rct))
          local.get $rest resume $rct (on $yield $on_yield)
          local.get $acc i32.add return)
        local.set $rest
        local.get $acc i32.add local.set $acc
        br $again)
      unreachable)"#;

#[test]
fn a_suspending_body_is_reached_through_a_local() {
    let wat = format!(
        r#"(module {GENERATOR}
            (elem declare func $gen)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $gen))
              (call $drive (cont.new $ct (local.get $f)))))"#
    );
    compile_run(
        "cont_dyn_suspend_local",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn a_suspending_body_is_reached_through_a_table_and_a_cast() {
    let wat = format!(
        r#"(module {GENERATOR}
            (table $t 1 funcref)
            (elem (table $t) (i32.const 0) func $gen)
            (func (export "run") (result i32)
              (call $drive (cont.new $ct (ref.cast (ref $ft) (table.get $t (i32.const 0)))))))"#
    );
    compile_run(
        "cont_dyn_suspend_table",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn a_body_is_reached_through_a_global_and_a_parameter() {
    let wat = format!(
        r#"(module {GENERATOR}
            (global $g (ref null $ft) (ref.func $gen))
            (func $make (param $f (ref null $ft)) (result i32)
              (call $drive (cont.new $ct (local.get $f))))
            (func (export "run") (result i32)
              (call $make (global.get $g))))"#
    );
    compile_run(
        "cont_dyn_global_param",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func3(), 42);",
    );
}

#[test]
fn an_imported_function_is_a_body() {
    compile_run(
        "cont_dyn_import",
        r#"(module
            (type $ft (func (param i32) (result i64)))
            (type $ct (cont $ft))
            (import "env" "split" (func $split (type $ft)))
            (elem declare func $split)
            (func (export "run") (result i64)
              (local $f (ref null $ft))
              (local.set $f (ref.func $split))
              (resume $ct (i32.const 20) (cont.new $ct (local.get $f)))))"#,
        "struct Host; \
         impl Imports for Host { \
             fn import0(&mut self, a: i32) -> i64 { i64::from(a) + 101 } \
         } \
         let mut inst = Instance::new(Host); assert_eq!(inst.func1(), 121);",
    );
}

#[test]
fn cont_bind_applies_to_a_body_that_never_suspends() {
    compile_run(
        "cont_dyn_bind",
        r#"(module
            (type $ft (func (param i32 i32) (result i32)))
            (type $ct (cont $ft))
            (type $ft1 (func (param i32) (result i32)))
            (type $ct1 (cont $ft1))
            (elem declare func $sub)
            (func $sub (param i32 i32) (result i32) local.get 0 local.get 1 i32.sub)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $sub))
              (resume $ct1 (i32.const 8)
                (cont.bind $ct $ct1 (i32.const 50) (cont.new $ct (local.get $f))))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 42);",
    );
}

#[test]
fn one_function_is_both_an_adjacent_and_a_passed_around_body() {
    compile_run(
        "cont_dyn_mixed",
        r#"(module
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (elem declare func $seven)
            (func $seven (result i32) i32.const 7)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $seven))
              (resume $ct (cont.new $ct (ref.func $seven)))
              (resume $ct (cont.new $ct (local.get $f)))
              i32.add
              (call_ref $ft (local.get $f))
              i32.add))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 21);",
    );
}

#[test]
fn cont_new_of_a_null_funcref_in_a_local_traps() {
    expect_trap_with(
        "cont_dyn_null",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (func (export "run")
              (local $f (ref null $ft))
              (drop (cont.new $ct (local.get $f)))))"#,
        "let mut inst = Instance::new(); inst.func0();",
        "null reference",
    );
}

#[test]
fn a_suspending_body_that_is_also_called_indirectly_is_rejected() {
    // An indirect call enters an ordinary function, which a suspending body is not.
    let wat = format!(
        r#"(module {GENERATOR}
            (elem declare func $gen)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $gen))
              (drop (call_ref $ft (i32.const 0) (local.get $f)))
              (call $drive (cont.new $ct (local.get $f)))))"#
    );
    let wasm = wat::parse_str(wat).expect("valid wat");
    assert_rejected(&wasm, "called indirectly");
}

#[test]
fn switch_enters_a_passed_around_body_that_never_suspends() {
    // `$b` receives the parked switcher as its self-reference and returns.
    compile_run(
        "cont_dyn_switch",
        r#"(module
            (type $fa (func (result i32)))
            (type $ca (cont $fa))
            (type $fs (func (result i32)))
            (type $cs (cont $fs))
            (type $fb (func (param i32 (ref $cs)) (result i32)))
            (type $cb (cont $fb))
            (tag $t (result i32))
            (elem declare func $a $b)
            (func $a (type $fa)
              (local $f (ref null $fb))
              (local.set $f (ref.func $b))
              i32.const 41
              (cont.new $cb (local.get $f))
              switch $cb $t
              i32.const 999)
            (func $b (type $fb)
              (i32.add (local.get 0) (i32.const 1)))
            (func (export "run") (result i32)
              (resume $ca (on $t switch) (cont.new $ca (ref.func $a)))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn a_funcref_parameter_the_host_passes_is_a_body() {
    let wat = format!(
        r#"(module {GENERATOR}
            (func (export "run") (param $f (ref null $ft)) (result i32)
              (call $drive (cont.new $ct (local.get $f)))))"#
    );
    compile_run(
        "cont_dyn_host_param",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(0), 42);",
    );
}

#[test]
fn a_split_module_steps_a_passed_around_body() {
    compile_run_split(
        "cont_dyn_split",
        r#"(module
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (elem declare func $seven)
            (func $seven (result i32) i32.const 7)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $seven))
              (resume $ct (cont.new $ct (local.get $f)))))"#,
        1,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 7);",
    );
}

#[test]
fn an_indirect_call_cannot_reach_a_body_that_only_cont_new_names() {
    // `$task` never travels as a value, so no table can hold it.
    compile_run(
        "cont_dyn_adjacent_indirect",
        r#"(module
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield)
            (table 1 funcref)
            (elem (i32.const 0) $one)
            (elem declare func $task $two)
            (func $one (type $ft) i32.const 1)
            (func $two (type $ft) i32.const 2)
            (func $task (type $ft) suspend $yield i32.const 0)
            (func (export "run") (result i32)
              (local $f (ref null $ft))
              (local.set $f (ref.func $two))
              (block $on (result (ref $ct))
                (resume $ct (on $yield $on) (cont.new $ct (ref.func $task)))
                unreachable)
              drop
              (resume $ct (cont.new $ct (local.get $f)))
              (call_indirect (type $ft) (i32.const 0))
              i32.add))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func3(), 3);",
    );
}

#[test]
fn a_suspending_start_function_that_is_also_a_body_is_rejected() {
    // The constructor calls the start function, which a step function cannot serve.
    let wasm = wat::parse_str(
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (tag $t)
            (elem declare func $s)
            (func $s (type $ft) suspend $t)
            (start $s)
            (func (export "run")
              (local $f (ref null $ft))
              (local.set $f (ref.func $s))
              (drop (cont.new $ct (local.get $f)))))"#,
    )
    .expect("valid wat");
    assert_rejected(&wasm, "start function");
}

#[test]
fn cont_new_of_a_null_funcref_literal_traps_as_a_null_reference() {
    expect_trap_with(
        "cont_new_null_literal",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (func (export "run")
              (drop (cont.new $ct (ref.null $ft)))))"#,
        "let mut inst = Instance::new(); inst.func0();",
        "null reference",
    );
}
