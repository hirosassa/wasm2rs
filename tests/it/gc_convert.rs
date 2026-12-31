//! End-to-end tests for GC phase G4: `extern.convert_any` / `any.convert_extern`
//! — the bridge between the `any` and `extern` reference hierarchies.
//!
//! An `externref` stays a `u32`; a non-null one internalised from an `anyref`
//! indexes a per-instance box (`extern_box: Vec<GcRef>`). `extern.convert_any`
//! boxes the managed handle and returns its index tagged with `0x8000_0000`;
//! `any.convert_extern` reads it back. So an `any -> extern -> any` round trip
//! preserves the reference (including `Rc` identity), and null maps to the null
//! `externref` (`u32::MAX`) and back. A host-provided `externref` internalises to
//! an `anyref` of no kind but `any` and externalises to the handle it was. Using
//! either op forces the module stateful (the box lives on the `Instance`).

use crate::common;

use common::compile_run;

#[test]
fn any_extern_round_trip_preserves_a_struct() {
    // A struct internalised to `externref` and back to `anyref` is still the same
    // struct: casting to `(ref $s)` and reading its field recovers the value.
    compile_run(
        "gc_convert_round_trip",
        r#"(module
            (type $s (struct (field i32)))
            (func (export "rt") (result i32)
              (local $e externref)
              i32.const 42 struct.new $s
              extern.convert_any
              local.set $e
              local.get $e any.convert_extern
              ref.cast (ref $s)
              struct.get $s 0))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 42);",
    );
}

#[test]
fn null_maps_across_both_conversions() {
    // A null `anyref` externalises to the null `externref`, and a null
    // `externref` internalises to the null `anyref`; `ref.is_null` sees both.
    compile_run(
        "gc_convert_null",
        r#"(module
            (func (export "n1") (result i32)
              ref.null any extern.convert_any ref.is_null)
            (func (export "n2") (result i32)
              ref.null extern any.convert_extern ref.is_null))"#,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func0(), 1); assert_eq!(inst.func1(), 1);",
    );
}

#[test]
fn round_trip_preserves_reference_identity() {
    // The round-tripped handle is `ref.eq` to the original: `extern.convert_any`
    // boxes the same `Rc` and `any.convert_extern` clones it back.
    compile_run(
        "gc_convert_identity",
        r#"(module
            (type $s (struct (field i32)))
            (func (export "same") (result i32)
              (local $a (ref null eq))
              i32.const 1 struct.new $s local.set $a
              local.get $a extern.convert_any any.convert_extern ref.cast (ref null eq)
              local.get $a
              ref.eq))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 1);",
    );
}

/// `test_*` classify the `anyref` a host `externref` converts to, `back` sends it
/// out again, and `box_i31` fills the module's own box first.
const HOST_EXTERN: &str = r#"(module
    (type $s (struct))
    (type $a (array i32))
    (global $kept (mut externref) (ref.null extern))
    (func (export "box_i31") (result externref)
      (global.set $kept (extern.convert_any (ref.i31 (i32.const 7))))
      (global.get $kept))
    (func (export "test_any") (param externref) (result i32)
      (ref.test (ref any) (any.convert_extern (local.get 0))))
    (func (export "test_eq") (param externref) (result i32)
      (ref.test (ref eq) (any.convert_extern (local.get 0))))
    (func (export "test_i31") (param externref) (result i32)
      (ref.test (ref i31) (any.convert_extern (local.get 0))))
    (func (export "test_struct") (param externref) (result i32)
      (ref.test (ref struct) (any.convert_extern (local.get 0))))
    (func (export "test_array") (param externref) (result i32)
      (ref.test (ref array) (any.convert_extern (local.get 0))))
    (func (export "test_concrete") (param externref) (result i32)
      (ref.test (ref $s) (any.convert_extern (local.get 0))))
    (func (export "back") (param externref) (result externref)
      (extern.convert_any (any.convert_extern (local.get 0)))))"#;

#[test]
fn a_host_externref_converts_to_an_any_reference_of_no_other_kind() {
    compile_run(
        "gc_convert_host_extern",
        HOST_EXTERN,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func1(5), 1); \
         assert_eq!((inst.func2(5), inst.func3(5), inst.func4(5), inst.func5(5), inst.func6(5)), \
                    (0, 0, 0, 0, 0));",
    );
}

#[test]
fn a_host_externref_is_not_confused_with_a_boxed_reference() {
    // The host's handle 0 is not the first reference the module boxed.
    compile_run(
        "gc_convert_host_extern_alias",
        HOST_EXTERN,
        "let mut inst = Instance::new(); \
         let boxed = inst.func0(); \
         assert_eq!(inst.func3(0), 0); \
         assert_eq!(inst.func3(boxed), 1);",
    );
}

#[test]
fn a_host_externref_survives_the_round_trip() {
    compile_run(
        "gc_convert_host_extern_round_trip",
        HOST_EXTERN,
        "let mut inst = Instance::new(); \
         inst.func0(); \
         assert_eq!(inst.func7(0), 0); \
         assert_eq!(inst.func7(5), 5); \
         assert_eq!(inst.func7(u32::MAX), u32::MAX);",
    );
}
