//! The `name` section's function names appear as comments on the generated functions, and
//! the output stays byte-identical whatever `--jobs` is.

use wasm2rs::TranspileOptions;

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
