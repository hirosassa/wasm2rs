//! `TranspileOptions::hot_funcs` (#494): functions outside the list are emitted with
//! `#[cfg_attr(wasm2rs_cold_opt, optimize(size))]`, which only has an effect on a nightly
//! `rustc` given `--cfg wasm2rs_cold_opt` (the attribute is unstable). Without the option the
//! output is what it always was.

use std::process::Command;

use crate::common;
use crate::split_dispatch::switch_body;

pub(crate) const COLD: &str = "#[cfg_attr(wasm2rs_cold_opt, optimize(size))]";

/// Three exported functions over a mutable global, so they are `&mut self` methods.
const STATEFUL: &str = r#"(module (global $g (mut i32) (i32.const 0))
    (func (export "a") (result i32) (global.set $g (i32.const 1)) (global.get $g))
    (func (export "b") (result i32) (global.set $g (i32.const 2)) (global.get $g))
    (func (export "c") (result i32) (global.set $g (i32.const 3)) (global.get $g)))"#;

fn transpile(wat: &str, opts: &wasm2rs::TranspileOptions) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok")
}

/// The line before the first line containing `needle`.
fn line_before<'a>(src: &'a str, needle: &str) -> &'a str {
    let lines: Vec<&str> = src.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line with `{needle}`:\n{src}"));
    lines[at
        .checked_sub(1)
        .expect("an attribute line precedes the fn")]
    .trim()
}

#[test]
fn without_hot_funcs_nothing_is_marked_cold() {
    let out = transpile(STATEFUL, &wasm2rs::TranspileOptions::default());
    assert!(!out.contains("wasm2rs_cold_opt"), "{out}");
}

#[test]
fn only_functions_outside_the_list_are_marked_cold() {
    let opts = wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![1]));
    let out = transpile(STATEFUL, &opts);
    assert_eq!(out.matches(COLD).count(), 2, "{out}");
    assert_eq!(line_before(&out, "fn func0("), COLD, "{out}");
    assert_ne!(line_before(&out, "fn func1("), COLD, "{out}");
    assert_eq!(line_before(&out, "fn func2("), COLD, "{out}");
}

#[test]
fn listing_every_function_generates_the_default_output() {
    let plain = transpile(STATEFUL, &wasm2rs::TranspileOptions::default());
    let opts = wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![0, 1, 2]));
    assert_eq!(transpile(STATEFUL, &opts), plain);
}

#[test]
fn an_empty_list_marks_every_function_cold() {
    let opts = wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![]));
    let out = transpile(STATEFUL, &opts);
    assert_eq!(out.matches(COLD).count(), 3, "{out}");
}

#[test]
fn a_stateless_function_is_marked_cold_too() {
    let wat = r#"(module (func (export "a") (result i32) i32.const 1))"#;
    let opts = wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![]));
    let out = transpile(wat, &opts);
    assert_eq!(line_before(&out, "fn func0("), COLD, "{out}");
}

#[test]
fn the_parts_of_a_split_cold_function_are_cold_and_a_hot_one_has_none() {
    let wat = format!(
        "(module (func (export \"f\") (param $sel i32) (result i32) (local $r i32)\n{}(local.get $r)))",
        switch_body(45)
    );
    let split = wasm2rs::TranspileOptions::default().with_split_dispatch(8);
    let cold = transpile(&wat, &split.clone().with_hot_funcs(Some(vec![])));
    let parts = cold.matches("fn func0_part").count();
    assert!(parts > 1, "{cold}");
    // the driver and every part
    assert_eq!(cold.matches(COLD).count(), parts + 1, "{cold}");
    let hot = transpile(&wat, &split.with_hot_funcs(Some(vec![0])));
    assert!(!hot.contains("wasm2rs_cold_opt"), "{hot}");
}

/// The cfg is unset on stable, so cold-marked output still compiles there and runs the same.
#[test]
fn cold_marked_output_builds_and_runs_on_stable() {
    let opts = wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![0]));
    let generated = transpile(STATEFUL, &opts);
    let program = format!(
        "{generated}\nfn main() {{\n    let mut i = Instance::new();\n    \
         assert_eq!(i.func0(), 1);\n    assert_eq!(i.func1(), 2);\n    assert_eq!(i.func2(), 3);\n}}\n"
    );
    let bin = common::build("hot_funcs_stable", &program);
    assert!(Command::new(bin).status().expect("run").success());
}

/// A tail-calling function is a wrapper and a `_tc` body: both are cold, and the hot one neither.
#[test]
fn both_functions_of_a_tail_calling_pair_follow_the_list() {
    let wat = r#"(module
        (func $b (export "b") (result i32) i32.const 1)
        (func $a (export "a") (result i32) return_call $b))"#;
    let cold = transpile(
        wat,
        &wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![])),
    );
    assert!(cold.contains("fn func1_tc("), "{cold}");
    assert_eq!(line_before(&cold, "fn func1_tc("), COLD, "{cold}");
    assert_eq!(line_before(&cold, "fn func1("), COLD, "{cold}");
    let hot = transpile(
        wat,
        &wasm2rs::TranspileOptions::default().with_hot_funcs(Some(vec![1])),
    );
    assert_ne!(line_before(&hot, "fn func1_tc("), COLD, "{hot}");
    assert_ne!(line_before(&hot, "fn func1("), COLD, "{hot}");
}
