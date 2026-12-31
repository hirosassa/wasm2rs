//! The `name` section's function names appear as comments on the generated functions, and
//! the output stays byte-identical whatever `--jobs` is.

use wasm2rs::TranspileOptions;

use crate::common;

const WAT: &str = r#"(module
    (import "env" "tick" (func $tick))
    (func $parse_header (export "parse") (call $tick))
    (func $self_test (export "run") (call $parse_header))
    (func (export "anonymous")))"#;

fn transpile_wat(wat: &str, opts: &TranspileOptions) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok")
}

#[test]
fn defined_functions_are_commented_with_their_names() {
    let out = transpile_wat(WAT, &TranspileOptions::default());
    assert!(out.contains("// func1 /* $parse_header */\n"), "{out}");
    assert!(out.contains("// func2 /* $self_test */\n"), "{out}");
    assert!(
        !out.contains("// func3 "),
        "unnamed function got a comment: {out}"
    );
}

#[test]
fn the_comment_comes_before_the_function_it_names() {
    let out = transpile_wat(WAT, &TranspileOptions::default());
    let comment = out.find("// func1 /* $parse_header */").expect("comment");
    let item = out.find("pub fn func1(").expect("function");
    assert!(comment < item, "{out}");
}

#[test]
fn names_do_not_depend_on_the_number_of_jobs() {
    let one = transpile_wat(WAT, &TranspileOptions::default().with_jobs(1));
    let four = transpile_wat(WAT, &TranspileOptions::default().with_jobs(4));
    assert_eq!(one, four);
}

#[test]
fn a_cgu_split_keeps_the_comment() {
    let opts = TranspileOptions::default().with_cgu(2);
    let out = transpile_wat(WAT, &opts);
    assert!(out.contains("// func2 /* $self_test */"), "{out}");
}

/// rustc denies bidi control characters in comments, so a name holding one must not reach
/// the generated source as is.
#[test]
fn a_bidi_control_in_a_name_is_neutralised() {
    // The `name` section is written by hand (wat identifiers cannot hold a bidi control): the
    // function-names subsection (id 1, 8 bytes) naming function 0 `a<U+202E>b`.
    let wat = r#"(module
        (func (export "f"))
        (@custom "name" "\01\08\01\00\05a\e2\80\aeb"))"#;
    let out = transpile_wat(wat, &TranspileOptions::default());
    assert!(!out.contains('\u{202e}'), "{out}");
    assert!(out.contains("$a?b"), "{out}");
}

fn func_names_opts() -> TranspileOptions {
    TranspileOptions::default().with_func_names(true)
}

/// Names that could clash or are not identifiers: keywords, duplicates (also after
/// sanitising), non-ASCII, symbols only, a very long one, and names that look like the
/// generated `func{N}`, `_tc` and `_part{k}`.
fn awkward_wat() -> String {
    let long = "very_long_mangled_name_".repeat(40);
    format!(
        r#"(module
        (type $t (func (param i32) (result i32)))
        (table 2 funcref)
        (elem (i32.const 0) $loop $kw)
        (global $g (mut i32) (i32.const 0))
        (func $kw (@name "type") (type $t) (i32.add (local.get 0) (i32.const 1)))
        (func $d1 (@name "dup") (type $t) (call $kw (local.get 0)))
        (func $d2 (@name "dup") (type $t) (call $d1 (local.get 0)))
        (func $d3 (@name "D.u.p") (type $t) (call $d2 (local.get 0)))
        (func $ja (@name "日本語") (type $t) (call $d3 (local.get 0)))
        (func $sym (@name "$$::<>") (type $t) (call $ja (local.get 0)))
        (func $long (@name "{long}") (type $t) (call $sym (local.get 0)))
        (func $fake (@name "func0") (type $t) (call $long (local.get 0)))
        (func $loop (@name "loop") (type $t)
          (if (result i32) (local.get 0)
            (then (return_call $loop (i32.sub (local.get 0) (i32.const 1))))
            (else (return_call $even (i32.const 7)))))
        (func $even (@name "loop_tc") (type $t) (call $fake (local.get 0)))
        (func $part (@name "loop_part0") (type $t)
          (global.set $g (call_indirect (type $t) (local.get 0) (i32.const 0)))
          (global.get $g))
        (func (export "run") (type $t)
          (return_call $part (local.get 0))))"#
    )
}

#[test]
fn names_become_part_of_the_identifiers() {
    let out = transpile_wat(WAT, &func_names_opts());
    assert!(out.contains("pub fn func1__parse_header("), "{out}");
    assert!(out.contains("func1__parse_header()"), "{out}");
    assert!(out.contains("pub fn func2__self_test("), "{out}");
    assert!(out.contains("pub fn func3("), "{out}");
    assert!(out.contains("// func2 /* $self_test */"), "{out}");
}

#[test]
fn a_module_without_names_is_unchanged() {
    let wat = r#"(module (func (export "f") (result i32) (i32.const 1)))"#;
    assert_eq!(
        transpile_wat(wat, &func_names_opts()),
        transpile_wat(wat, &TranspileOptions::default())
    );
}

#[test]
fn awkward_names_give_unique_identifiers() {
    let out = transpile_wat(&awkward_wat(), &func_names_opts());
    for want in [
        "fn func0__type_(",
        "fn func1__dup(",
        "fn func2__dup(",
        "fn func3__d_u_p(",
        "fn func4(",
        "fn func5(",
        "fn func7__func0(",
        "fn func8__loop__tc(",
        "fn func9__loop_tc(",
        "fn func10__loop_part0(",
    ] {
        assert!(out.contains(want), "missing `{want}`: {out}");
    }
    let long = out
        .split("fn func6__")
        .nth(1)
        .and_then(|rest| rest.split('(').next())
        .expect("long name");
    assert_eq!(long.len(), 64, "{long}");
}

#[test]
fn awkward_names_compile_and_run_in_every_layout() {
    for (label, opts) in [
        ("plain", func_names_opts()),
        ("cgu", func_names_opts().with_cgu(2)),
        (
            "hot",
            func_names_opts().with_cgu(2).with_hot_funcs(Some(vec![0])),
        ),
        ("fuel", func_names_opts().with_fuel(true)),
        ("outline", func_names_opts().with_outline(1)),
    ] {
        let opts = opts.with_named_exports(true);
        let mut out = transpile_wat(&awkward_wat(), &opts);
        out.push('\n');
        let main = if opts.fuel {
            "fn main() { let mut m = Instance::new(); m.set_fuel(1_000_000); assert_eq!(m.run(100), 8); }"
        } else {
            "fn main() { let mut m = Instance::new(); assert_eq!(m.run(100), 8); }"
        };
        common::run_raw(&format!("func_names_{label}"), &out, main);
    }
}

#[test]
fn free_functions_are_renamed_too() {
    let wat = r#"(module
        (func $double (param i32) (result i32) (i32.mul (local.get 0) (i32.const 2)))
        (func (export "f") (param i32) (result i32) (return_call $double (local.get 0))))"#;
    let out = transpile_wat(wat, &func_names_opts());
    assert!(out.contains("fn func0__double("), "{out}");
    common::run_raw(
        "func_names_free",
        &out,
        "fn main() { assert_eq!(func1(4), 8); }",
    );
}

#[test]
fn a_flattened_split_dispatch_keeps_the_names() {
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0))\n\
         (func $big_switch (export \"f\") (param $sel i32) (result i32) (local $r i32)\n{}\
         (local.get $r)))",
        crate::split_dispatch::switch_body(60)
    );
    let opts = func_names_opts()
        .with_named_exports(true)
        .with_split_dispatch(16);
    for (label, opts) in [("plain", opts.clone()), ("cgu", opts.with_cgu(2))] {
        let out = transpile_wat(&wat, &opts);
        assert!(out.contains("fn func0__big_switch_part1("), "{out}");
        common::run_raw(
            &format!("func_names_dispatch_{label}"),
            &out,
            "fn main() { let mut m = Instance::new(); m.f(0); m.f(59); m.f(99); }",
        );
    }
}

/// An export named like a renamed function must not take its identifier.
#[test]
fn a_named_export_wrapper_does_not_take_a_function_identifier() {
    let wat = r#"(module
        (global $g (mut i32) (i32.const 0))
        (func $x (result i32) (global.get $g))
        (func (export "func0__x") (result i32) (i32.const 5)))"#;
    let opts = func_names_opts().with_named_exports(true);
    // the wrapper's own `__` comes from the export name, with or without `func_names`
    let out = format!("#![allow(non_snake_case)]\n{}", transpile_wat(wat, &opts));
    common::run_raw(
        "func_names_export_clash",
        &out,
        "fn main() { let mut m = Instance::new(); assert_eq!(m.export_func0__x(), 5); assert_eq!(m.func0__x(), 0); }",
    );
}

/// The component glue calls the wrapper of a core export by the name it has without
/// `func_names`, so a core export the option would move aside is refused.
#[test]
fn a_component_refuses_a_core_export_shaped_like_a_function_identifier() {
    let component = wat::parse_str(
        r#"
(component
  (core module $program
    (global $g (mut i32) (i32.const 0))
    (func $x (result i32) (global.get $g))
    (func (export "func0__x") (result i32) i32.const 7))
  (core instance $p (instantiate $program))
  (func $f (result u32) (canon lift (core func $p "func0__x")))
  (export "marker" (func $f)))
"#,
    )
    .expect("valid component wat");
    let mut options = wasm2rs::ComponentOptions::default();
    wasm2rs::transpile_component(&component, &options).expect("fine without func_names");

    options.transpile = func_names_opts();
    let err = wasm2rs::transpile_component(&component, &options)
        .expect_err("refused")
        .to_string();
    assert!(err.contains("func0__x"), "{err}");
}
