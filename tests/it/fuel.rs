//! Tests for the opt-in `TranspileOptions::fuel` instruction budget.
//!
//! Every defined function entry and every loop iteration consumes one unit from a
//! `u64` on the `Instance`; running out raises the `OutOfFuel` trap. The option is
//! off by default, so the plain output must not mention fuel at all.

use std::process::Command;
use wasm2rs::TranspileOptions;

use crate::common;

const MODULE: &str = r#"(module
    (func (export "spin") (loop $l (br $l)))
    (func $down (export "down") (param i32) (result i32)
      local.get 0
      i32.eqz
      if (result i32)
        i32.const 7
      else
        local.get 0
        i32.const 1
        i32.sub
        call $down
      end)
    (func (export "runaway") (call 2))
    (func (export "sum") (param i32) (result i32) (local i32)
      (loop $l
        (local.set 1 (i32.add (local.get 1) (local.get 0)))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br_if $l (local.get 0)))
      local.get 1))"#;

fn transpile(wat: &str, fuel: bool, typed: bool) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default()
            .with_fuel(fuel)
            .with_typed_traps(typed)
            .with_named_exports(true),
    )
    .expect("transpile ok")
}

#[test]
fn fuel_is_off_by_default_and_leaves_no_trace() {
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let plain = wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default().with_named_exports(true),
    )
    .expect("transpile ok");
    assert_eq!(plain, transpile(MODULE, false, true));
    assert!(!plain.contains("fuel"), "fuel leaked into plain output");
}

/// Runs `main_body` against the transpiled module, once with string traps and once
/// with typed traps; `/*EXPECT*/` is replaced by the `expect_out_of_fuel` helper.
fn run(name: &str, wat: &str, main_body: &str) {
    for typed in [false, true] {
        let payload = if typed {
            "if let Some(t) = payload.downcast_ref::<Wasm2RsTrap>() {
        assert_eq!(*t, Wasm2RsTrap::OutOfFuel);
        return;
    }"
        } else {
            ""
        };
        let helper = format!(
            r#"
fn expect_out_of_fuel<R>(f: impl FnOnce() -> R) {{
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {{}}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    let payload = match r {{ Err(p) => p, Ok(_) => panic!("expected out of fuel") }};
    {payload}
    let msg = payload.downcast_ref::<&str>().map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_default();
    assert!(msg.contains("all fuel consumed"), "unexpected trap: {{msg}}");
}}
"#
        );
        let generated = transpile(wat, true, typed);
        let program = format!("{generated}\n{helper}\nfn main() {{\n{main_body}\n}}\n");
        let bin = common::build(&format!("{name}_typed_{typed}"), &program);
        let status = Command::new(&bin).status().expect("run generated binary");
        assert!(status.success(), "{name} (typed_traps: {typed}) failed");
    }
}

#[test]
fn an_infinite_loop_traps_instead_of_hanging() {
    run(
        "fuel_spin",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(1000);
         expect_out_of_fuel(|| m.spin());
         assert_eq!(m.fuel(), 0);",
    );
}

#[test]
fn unbounded_recursion_traps() {
    run(
        "fuel_recursion",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(100_000);
         expect_out_of_fuel(|| m.runaway());",
    );
}

#[test]
fn a_sufficient_budget_runs_to_completion_and_is_readable() {
    run(
        "fuel_budget",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(100);
         // The entry of `down` plus one call per level: 4 calls for `down(3)`.
         assert_eq!(m.down(3), 7);
         assert_eq!(m.fuel(), 96);
         // 10 iterations plus the function entry.
         m.set_fuel(11);
         assert_eq!(m.sum(10), 55);
         assert_eq!(m.fuel(), 0);",
    );
}

#[test]
fn refilling_resumes_a_fresh_call_and_add_saturates() {
    run(
        "fuel_refill",
        MODULE,
        "let mut m = Instance::new();
         assert_eq!(m.fuel(), u64::MAX);
         m.set_fuel(5);
         expect_out_of_fuel(|| m.sum(1_000));
         m.set_fuel(0);
         m.add_fuel(100);
         assert_eq!(m.sum(10), 55);
         m.set_fuel(u64::MAX - 1);
         m.add_fuel(10);
         assert_eq!(m.fuel(), u64::MAX);",
    );
}
