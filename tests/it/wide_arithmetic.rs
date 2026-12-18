//! Integration tests for the wide-arithmetic proposal: `i64.add128`, `i64.sub128`,
//! `i64.mul_wide_s` and `i64.mul_wide_u`. Each takes/returns a 128-bit value as a
//! `(lo, hi)` pair of i64s; add/sub wrap modulo 2^128 and the wide multiplies are exact.

use std::process::Command;

fn expect_ok(test: &str, wat: &str, main_body: &str) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    let program = format!("{generated}\nfn main() {{\n{main_body}\n}}\n");
    let bin = crate::common::build(&format!("wasm2rs_wide_{test}"), &program);
    let run = Command::new(&bin).status().expect("run generated binary");
    assert!(run.success(), "generated program did not succeed: {test}");
}

const OPS: &str = r#"
(module
  (func (param i64 i64 i64 i64) (result i64 i64)
    (i64.add128 (local.get 0) (local.get 1) (local.get 2) (local.get 3)))
  (func (param i64 i64 i64 i64) (result i64 i64)
    (i64.sub128 (local.get 0) (local.get 1) (local.get 2) (local.get 3)))
  (func (param i64 i64) (result i64 i64)
    (i64.mul_wide_s (local.get 0) (local.get 1)))
  (func (param i64 i64) (result i64 i64)
    (i64.mul_wide_u (local.get 0) (local.get 1)))
  ;; the pair stays on the stack: (a + b) - b == a, high word consumed first
  (func (param i64 i64 i64 i64) (result i64 i64)
    (i64.add128 (local.get 0) (local.get 1) (local.get 2) (local.get 3))
    (local.get 2) (local.get 3)
    i64.sub128))
"#;

#[test]
fn add_and_sub_carry_across_the_words_and_wrap() {
    expect_ok(
        "addsub",
        OPS,
        "assert_eq!(func0(-1, 0, 1, 0), (0, 1));\n    \
         assert_eq!(func0(-1, -1, 1, 0), (0, 0));\n    \
         assert_eq!(func0(-1, i64::MAX, 1, 0), (0, i64::MIN));\n    \
         assert_eq!(func1(0, 1, 1, 0), (-1, 0));\n    \
         assert_eq!(func1(0, 0, 1, 0), (-1, -1));\n    \
         assert_eq!(func1(0, i64::MIN, 1, 0), (-1, i64::MAX));\n    \
         assert_eq!(func4(5, 6, -7, i64::MIN), (5, 6));",
    );
}

#[test]
fn wide_multiplies_are_exact_and_differ_by_signedness() {
    expect_ok(
        "mul",
        OPS,
        "assert_eq!(func3(-1, -1), (1, -2));\n    \
         assert_eq!(func2(-1, -1), (1, 0));\n    \
         assert_eq!(func2(i64::MIN, i64::MIN), (0, 1i64 << 62));\n    \
         assert_eq!(func3(i64::MIN, i64::MIN), (0, 1i64 << 62));\n    \
         assert_eq!(func2(i64::MIN, 2), (0, -1));\n    \
         assert_eq!(func3(i64::MIN, 2), (0, 1));\n    \
         assert_eq!(func2(i64::MAX, i64::MAX), (1, 0x3fff_ffff_ffff_ffff));",
    );
}

#[test]
fn output_is_independent_of_jobs_and_flags_still_run() {
    let wasm = wat::parse_str(OPS).expect("valid wat");
    let opts = || {
        wasm2rs::TranspileOptions::default()
            .with_simd_intrinsics(true)
            .with_typed_traps(true)
            .with_fuel(true)
            .with_cgu(2)
    };
    let one = wasm2rs::transpile_with_options(&wasm, &opts().with_jobs(1)).expect("jobs=1");
    let four = wasm2rs::transpile_with_options(&wasm, &opts().with_jobs(4)).expect("jobs=4");
    assert_eq!(one, four, "output differs between --jobs 1 and 4");
    assert!(
        one.contains("fn i64_add128"),
        "helper emitted once, on demand"
    );
    assert_eq!(one.matches("fn i64_add128(").count(), 1);
}

#[test]
fn helpers_are_emitted_only_for_the_operators_used() {
    let wasm = wat::parse_str(
        r#"(module (func (param i64 i64) (result i64 i64)
            (i64.mul_wide_s (local.get 0) (local.get 1))))"#,
    )
    .expect("valid wat");
    let out = wasm2rs::transpile(&wasm).expect("transpile ok");
    assert!(out.contains("fn i64_mul_wide_s("), "{out}");
    assert!(
        !out.contains("i64_add128") && !out.contains("i64_mul_wide_u"),
        "{out}"
    );
}

#[test]
fn an_earlier_deferred_load_is_evaluated_before_the_operands_own() {
    // The `i32.load` below the operands traps first in wasm; the wide op binds its
    // operands to a `let`, so the earlier deferred load must be pinned before that line.
    let wat = r#"
        (module
          (memory 1)
          (func (export "f") (result i32 i64 i64)
            (i32.load (i32.const 65536))
            (i64.const 1) (i64.const 0)
            (i64.load (i32.const 65536)) (i64.const 0)
            i64.add128))
        "#;
    let wasm = wat::parse_str(wat).expect("valid wat");
    let out = wasm2rs::transpile(&wasm).expect("transpile ok");
    let (r32, r64) = (
        out.find("self.r32(").expect("r32"),
        out.find("self.r64(").expect("r64"),
    );
    assert!(
        r32 < r64,
        "the i32.load must come before the i64.load:\n{out}"
    );
}
