//! Module-wide snapshots of the generated Rust, so that a codegen change shows up in review as
//! a readable diff of `tests/snapshots/<name>.rs` (`golden.rs` pins single expressions).
//!
//! After an intended codegen change, rewrite the files and commit them with it:
//!
//! ```bash
//! UPDATE_SNAPSHOTS=1 cargo test --release --test it snapshot::
//! ```
//!
//! The whole output is compared, so a change to a runtime helper shows up too. Keep the input
//! modules small: the files are only useful if someone reads their diffs.

use std::path::Path;

use wasm2rs::{TranspileOptions, transpile_with_options};

use crate::split_dispatch::switch_body;

/// The first line at which `actual` departs from `expected`, as a message; `None` if the two
/// are byte-identical.
fn first_difference(expected: &str, actual: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    let show = |line: Option<&str>| line.map_or("<end of file>".into(), |l| format!("{l:?}"));
    // Newlines stay on the lines, so that a missing final one is a difference as well.
    let mut old = expected.split_inclusive('\n');
    let mut new = actual.split_inclusive('\n');
    let mut number = 1;
    let (mut a, mut b) = (old.next(), new.next());
    while a == b {
        (a, b) = (old.next(), new.next());
        number += 1;
    }
    Some(format!(
        "line {number}\n  snapshot:  {}\n  generated: {}",
        show(a),
        show(b)
    ))
}

/// Transpile `wat` and compare the whole output with `tests/snapshots/{name}.rs`, or rewrite
/// that file under `UPDATE_SNAPSHOTS=1`.
fn assert_snapshot(name: &str, wat: &str, opts: &TranspileOptions) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let actual = transpile_with_options(&wasm, opts).expect("transpile ok");
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.rs"));
    let update = "rerun with UPDATE_SNAPSHOTS=1 and review the diff";

    if std::env::var_os("UPDATE_SNAPSHOTS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}; {update}", path.display()));
    if let Some(difference) = first_difference(&expected, &actual) {
        panic!("{} is out of date; {update}\n{difference}", path.display());
    }
}

#[test]
fn identical_texts_have_no_difference() {
    assert_eq!(first_difference("a\nb\n", "a\nb\n"), None);
}

#[test]
fn difference_names_the_first_differing_line() {
    assert_eq!(
        first_difference("a\nb\nc\n", "a\nx\ny\n").as_deref(),
        Some("line 2\n  snapshot:  \"b\\n\"\n  generated: \"x\\n\"")
    );
}

#[test]
fn difference_reports_the_end_of_the_shorter_text() {
    assert_eq!(
        first_difference("a\n", "a\nb\n").as_deref(),
        Some("line 2\n  snapshot:  <end of file>\n  generated: \"b\\n\"")
    );
    // A missing final newline is a difference too.
    assert_eq!(
        first_difference("a\n", "a").as_deref(),
        Some("line 1\n  snapshot:  \"a\\n\"\n  generated: \"a\"")
    );
}

#[test]
fn arithmetic_and_control() {
    assert_snapshot(
        "arithmetic_control",
        r#"
        (module
          (func (export "sum_to") (param $n i32) (result i32) (local $i i32) (local $sum i32)
            (block $done
              (loop $next
                (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
                (local.set $i (i32.add (local.get $i) (i32.const 1)))
                (local.set $sum (i32.add (local.get $sum) (local.get $i)))
                (br $next)))
            (local.get $sum))
          (func (export "mix") (param $a i64) (param $b i64) (result i64)
            (if (result i64) (i64.eqz (local.get $b))
              (then (i64.rotl (local.get $a) (i64.const 7)))
              (else (i64.div_s (local.get $a) (local.get $b)))))
          (func (export "clamp") (param $x f64) (result i32)
            (i32.trunc_f64_s
              (select (f64.const 0) (local.get $x) (f64.lt (local.get $x) (f64.const 0))))))
        "#,
        &TranspileOptions::default(),
    );
}

#[test]
fn linear_memory_and_bulk() {
    assert_snapshot(
        "memory_bulk",
        r#"
        (module
          (memory (export "memory") 1 2)
          (data (i32.const 16) "hello")
          (data $passive "world")
          (func (export "load_store") (param $p i32) (result i64)
            (i32.store8 (local.get $p) (i32.load8_u offset=16 (local.get $p)))
            (i64.load offset=8 align=4 (local.get $p)))
          (func (export "bulk") (param $dst i32) (param $src i32) (param $len i32)
            (memory.fill (local.get $dst) (i32.const 0) (local.get $len))
            (memory.copy (local.get $dst) (local.get $src) (local.get $len))
            (memory.init $passive (local.get $dst) (i32.const 0) (i32.const 5))
            (data.drop $passive))
          (func (export "grow") (param $pages i32) (result i32)
            (drop (memory.grow (local.get $pages)))
            (memory.size)))
        "#,
        &TranspileOptions::default(),
    );
}

#[test]
fn call_indirect_globals_and_exports() {
    assert_snapshot(
        "call_indirect_globals",
        r#"
        (module
          (type $unary (func (param i32) (result i32)))
          (table (export "table") 3 funcref)
          (elem (i32.const 0) $double $negate)
          (global $calls (export "calls") (mut i32) (i32.const 0))
          (global $scale i32 (i32.const 2))
          (func $double (type $unary) (i32.mul (local.get 0) (global.get $scale)))
          (func $negate (type $unary) (i32.sub (i32.const 0) (local.get 0)))
          (func (export "apply") (param $slot i32) (param $x i32) (result i32)
            (global.set $calls (i32.add (global.get $calls) (i32.const 1)))
            (call_indirect (type $unary) (local.get $x) (local.get $slot))))
        "#,
        &TranspileOptions::default().with_named_exports(true),
    );
}

#[test]
fn exceptions() {
    assert_snapshot(
        "exceptions",
        r#"
        (module
          (tag $error (param i32))
          (func $check (param $x i32) (result i32)
            (if (i32.lt_s (local.get $x) (i32.const 0))
              (then (throw $error (local.get $x))))
            (local.get $x))
          (func (export "recover") (param $x i32) (result i32)
            (block $caught (result i32)
              (block $other
                (try_table (catch $error $caught) (catch_all $other)
                  (return (call $check (local.get $x)))))
              (i32.const -1))))
        "#,
        &TranspileOptions::default(),
    );
}

#[test]
fn deeply_nested_function_is_flattened() {
    // One block past FLATTEN_DEPTH_THRESHOLD (40); only the innermost one does any work.
    let wat = format!(
        "(module (func (export \"f\") (param $x i32) (result i32)\n\
         {}(br_if 40 (i32.eqz (local.get $x)))\n\
         (local.set $x (i32.add (local.get $x) (i32.const 1))){}\n\
         (local.get $x)))",
        "(block ".repeat(41),
        ")".repeat(41),
    );
    assert_snapshot("flatten", &wat, &TranspileOptions::default());
}

#[test]
fn tail_calls() {
    assert_snapshot(
        "return_call",
        r#"
        (module
          (func $gcd (export "gcd") (param $a i32) (param $b i32) (result i32)
            (if (i32.eqz (local.get $b))
              (then (return (local.get $a))))
            (return_call $gcd (local.get $b) (i32.rem_u (local.get $a) (local.get $b))))
          (func $even (export "even") (param $n i32) (result i32)
            (if (i32.eqz (local.get $n))
              (then (return (i32.const 1))))
            (return_call $odd (i32.sub (local.get $n) (i32.const 1))))
          (func $odd (param $n i32) (result i32)
            (if (i32.eqz (local.get $n))
              (then (return (i32.const 0))))
            (return_call $even (i32.sub (local.get $n) (i32.const 1)))))
        "#,
        &TranspileOptions::default(),
    );
}

#[test]
fn flattened_dispatch_is_split() {
    // A `br_table` over more targets than FLATTEN_DEPTH_THRESHOLD, the fewest that flatten.
    let wat = format!(
        "(module (func (export \"f\") (param $sel i32) (result i32) (local $r i32)\n\
         {}(local.get $r)))",
        switch_body(41)
    );
    assert_snapshot(
        "flatten_split_dispatch",
        &wat,
        &TranspileOptions::default().with_split_dispatch(16),
    );
}
