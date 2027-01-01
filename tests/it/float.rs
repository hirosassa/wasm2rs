//! Integration tests for Phase 6c: f32/f64 operators (const, arithmetic,
//! comparisons with NaN handling, and unary math). These modules are
//! stateless, so the transpiler emits free functions; each is compiled with
//! `rustc -D warnings` and exercised.

use crate::common::compile_run;

#[test]
fn float_arithmetic() {
    compile_run(
        "arith",
        r#"
        (module
          (func (param f32 f32) (result f32) (f32.add (local.get 0) (local.get 1)))
          (func (param f32 f32) (result f32) (f32.sub (local.get 0) (local.get 1)))
          (func (param f32 f32) (result f32) (f32.div (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.mul (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(1.5, 2.25), 3.75);\n    \
         assert_eq!(func1(5.0, 1.25), 3.75);\n    \
         assert!(func2(1.0, 0.0).is_infinite());\n    \
         assert_eq!(func3(2.0, 3.0), 6.0);",
    );
}

#[test]
fn float_comparisons_with_nan() {
    compile_run(
        "cmp",
        r#"
        (module
          (func (param f32 f32) (result i32) (f32.lt (local.get 0) (local.get 1)))
          (func (param f32 f32) (result i32) (f32.eq (local.get 0) (local.get 1)))
          (func (param f64 f64) (result i32) (f64.ge (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(1.0, 2.0), 1);\n    \
         assert_eq!(func0(2.0, 1.0), 0);\n    \
         assert_eq!(func0(f32::NAN, 1.0), 0);\n    \
         assert_eq!(func1(3.0, 3.0), 1);\n    \
         assert_eq!(func1(f32::NAN, f32::NAN), 0);\n    \
         assert_eq!(func2(5.0, 5.0), 1);",
    );
}

#[test]
fn float_min_max() {
    // wasm min/max propagate NaN and treat -0.0 as strictly less than +0.0,
    // unlike Rust's `f32::min`/`max`, so they need dedicated helpers.
    compile_run(
        "minmax",
        r#"
        (module
          (func (param f32 f32) (result f32) (f32.min (local.get 0) (local.get 1)))
          (func (param f32 f32) (result f32) (f32.max (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.min (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.max (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(1.0f32, 2.0), 1.0);\n    \
         assert_eq!(func1(1.0f32, 2.0), 2.0);\n    \
         assert!(func0(f32::NAN, 1.0).is_nan());\n    \
         assert!(func1(1.0f32, f32::NAN).is_nan());\n    \
         assert!(func0(0.0f32, -0.0).is_sign_negative());\n    \
         assert!(func1(0.0f32, -0.0).is_sign_positive());\n    \
         assert_eq!(func2(3.0f64, -5.0), -5.0);\n    \
         assert_eq!(func3(3.0f64, -5.0), 3.0);\n    \
         assert!(func2(-0.0f64, 0.0).is_sign_negative());\n    \
         assert!(func3(-0.0f64, 0.0).is_sign_positive());\n    \
         assert!(func2(f64::NAN, 1.0).is_nan());",
    );
}

#[test]
fn float_unary_math_and_copysign() {
    compile_run(
        "unary",
        r#"
        (module
          (func (param f64) (result f64) (f64.sqrt (local.get 0)))
          (func (param f32) (result f32) (f32.abs (local.get 0)))
          (func (param f32) (result f32) (f32.neg (local.get 0)))
          (func (param f64) (result f64) (f64.floor (local.get 0)))
          (func (param f64) (result f64) (f64.nearest (local.get 0)))
          (func (param f32 f32) (result f32) (f32.copysign (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(9.0), 3.0);\n    \
         assert_eq!(func1(-5.0), 5.0);\n    \
         assert_eq!(func2(3.0), -3.0);\n    \
         assert_eq!(func3(2.7), 2.0);\n    \
         assert_eq!(func4(2.5), 2.0);\n    \
         assert_eq!(func4(3.5), 4.0);\n    \
         assert_eq!(func5(3.0, -1.0), -3.0);",
    );
}

#[test]
fn float_const_is_emitted_from_bits() {
    compile_run(
        "const",
        r#"
        (module
          (func (result f32) (f32.const 1.5))
          (func (result f64) (f64.const 2.5)))
        "#,
        "assert_eq!(func0(), 1.5);\n    assert_eq!(func1(), 2.5);",
    );
}

#[test]
fn f32_multiply_sqrt_rounding_and_ordering() {
    compile_run(
        "f32more",
        r#"
        (module
          (func (param f32 f32) (result f32) (f32.mul (local.get 0) (local.get 1)))
          (func (param f32) (result f32) (f32.sqrt (local.get 0)))
          (func (param f32) (result f32) (f32.ceil (local.get 0)))
          (func (param f32) (result f32) (f32.floor (local.get 0)))
          (func (param f32) (result f32) (f32.trunc (local.get 0)))
          (func (param f32 f32) (result i32) (f32.gt (local.get 0) (local.get 1)))
          (func (param f32 f32) (result i32) (f32.le (local.get 0) (local.get 1)))
          (func (param f32 f32) (result i32) (f32.ge (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(3.0, 4.0), 12.0);\n    \
         assert_eq!(func1(9.0), 3.0);\n    \
         assert_eq!(func2(1.2), 2.0);\n    \
         assert_eq!(func3(1.8), 1.0);\n    \
         assert_eq!(func4(-1.8), -1.0);\n    \
         assert_eq!(func5(2.0, 1.0), 1);\n    \
         assert_eq!(func5(1.0, 1.0), 0);\n    \
         assert_eq!(func6(1.0, 1.0), 1);\n    \
         assert_eq!(func7(1.0, 2.0), 0);",
    );
}

#[test]
fn f64_arithmetic_rounding_ordering_and_copysign() {
    compile_run(
        "f64more",
        r#"
        (module
          (func (param f64 f64) (result f64) (f64.add (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.sub (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.div (local.get 0) (local.get 1)))
          (func (param f64) (result f64) (f64.abs (local.get 0)))
          (func (param f64) (result f64) (f64.neg (local.get 0)))
          (func (param f64) (result f64) (f64.ceil (local.get 0)))
          (func (param f64) (result f64) (f64.trunc (local.get 0)))
          (func (param f64 f64) (result i32) (f64.eq (local.get 0) (local.get 1)))
          (func (param f64 f64) (result i32) (f64.lt (local.get 0) (local.get 1)))
          (func (param f64 f64) (result i32) (f64.gt (local.get 0) (local.get 1)))
          (func (param f64 f64) (result i32) (f64.le (local.get 0) (local.get 1)))
          (func (param f64 f64) (result f64) (f64.copysign (local.get 0) (local.get 1))))
        "#,
        "assert_eq!(func0(1.5, 2.25), 3.75);\n    \
         assert_eq!(func1(5.0, 1.5), 3.5);\n    \
         assert_eq!(func2(9.0, 2.0), 4.5);\n    \
         assert_eq!(func3(-3.0), 3.0);\n    \
         assert_eq!(func4(3.0), -3.0);\n    \
         assert_eq!(func5(1.2), 2.0);\n    \
         assert_eq!(func6(-1.8), -1.0);\n    \
         assert_eq!(func7(1.0, 1.0), 1);\n    \
         assert_eq!(func8(1.0, 2.0), 1);\n    \
         assert_eq!(func9(2.0, 1.0), 1);\n    \
         assert_eq!(func10(1.0, 1.0), 1);\n    \
         assert_eq!(func11(3.0, -1.0), -3.0);",
    );
}

#[test]
fn nearest_rounds_ties_to_even() {
    // `nearest` is round-half-to-even, not away-from-zero: 2.5 and -2.5 round to
    // the even 2/-2, while 3.5 rounds up to the even 4.
    compile_run(
        "nearest",
        r#"
        (module
          (func (param f32) (result f32) (f32.nearest (local.get 0)))
          (func (param f64) (result f64) (f64.nearest (local.get 0))))
        "#,
        "assert_eq!(func0(2.5), 2.0);\n    \
         assert_eq!(func0(3.5), 4.0);\n    \
         assert_eq!(func0(-2.5), -2.0);\n    \
         assert_eq!(func0(0.5), 0.0);\n    \
         assert_eq!(func1(2.5), 2.0);\n    \
         assert_eq!(func1(3.5), 4.0);\n    \
         assert_eq!(func1(-2.5), -2.0);\n    \
         assert_eq!(func1(0.5), 0.0);",
    );
}

// Like a dropped SIMD result: the operation emits no call, so its helper must not be emitted.
// The build denies `dead_code` warnings.
#[test]
fn a_dropped_scalar_result_emits_no_helper() {
    compile_run(
        "dropped_scalar_result",
        r#"
        (module
          (func (param f32 f64) (result f32)
            (drop (f32.min (local.get 0) (local.get 0)))
            (drop (f32.max (local.get 0) (local.get 0)))
            (drop (f64.min (local.get 1) (local.get 1)))
            (drop (f64.max (local.get 1) (local.get 1)))
            (drop (f32.nearest (local.get 0)))
            (drop (f64.nearest (local.get 1)))
            (drop (f32.demote_f64 (local.get 1)))
            (drop (f64.promote_f32 (local.get 0)))
            (local.get 0))
          (func (param f32) (result f32)
            (f32.min (local.get 0) (f32.const 1))))
        "#,
        "assert_eq!(func0(2.0, 3.0), 2.0);\n    assert_eq!(func1(3.0), 1.0);",
    );
}

// `func0__my_f32_min(` ends in `f32_min(`, which is not a call of the helper.
#[test]
fn a_function_named_like_a_helper_does_not_keep_it() {
    let wasm = wat::parse_str(
        r#"
        (module
          (func $my_f32_min (param f32) (result f32) (local.get 0))
          (func (param f32) (result f32)
            (drop (f32.min (local.get 0) (local.get 0)))
            (call $my_f32_min (local.get 0))))
        "#,
    )
    .expect("valid wat");
    let opts = wasm2rs::TranspileOptions::default().with_func_names(true);
    let src = wasm2rs::transpile_with_options(&wasm, &opts).expect("transpile ok");
    assert!(src.contains("my_f32_min("), "{src}");
    assert!(!src.contains("fn f32_min("), "{src}");
}
