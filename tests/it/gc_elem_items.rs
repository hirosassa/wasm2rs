//! End-to-end tests for element segments whose items are GC constant expressions
//! (`ref.i31`, `struct.new`, `global.get`, ...), active and passive (#547).

use crate::common;

use common::{compile_run, expect_trap};

#[test]
fn an_active_segment_writes_evaluated_items_into_a_gc_table() {
    compile_run(
        "gc_elem_active",
        r#"(module
            (type $s (struct (field i32)))
            (global $g (ref $s) (struct.new $s (i32.const 5)))
            (table $t 4 anyref)
            (elem (table $t) (i32.const 1) anyref
              (item (ref.i31 (i32.const 7))) (item (global.get $g)) (item (struct.new $s (i32.const 9))))
            (func (export "run") (result i32)
              (i32.add (ref.is_null (table.get $t (i32.const 0)))
                (i32.add (i31.get_u (ref.cast (ref i31) (table.get $t (i32.const 1))))
                  (i32.add (ref.eq (ref.cast eqref (table.get $t (i32.const 2))) (global.get $g))
                    (struct.get $s 0 (ref.cast (ref $s) (table.get $t (i32.const 3)))))))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 1 + 7 + 1 + 9);",
    );
}

#[test]
fn a_passive_segment_keeps_its_objects_for_table_init_until_dropped() {
    compile_run(
        "gc_elem_passive_table",
        r#"(module
            (type $s (struct (field i32)))
            (table $t 2 (ref null $s))
            (elem $e (ref $s) (item (struct.new $s (i32.const 3))) (item (struct.new $s (i32.const 4))))
            (func (export "init")
              (table.init $t $e (i32.const 0) (i32.const 0) (i32.const 2)))
            (func (export "same") (result i32)
              (local $first (ref null $s))
              (local.set $first (table.get $t (i32.const 0)))
              (table.init $t $e (i32.const 0) (i32.const 0) (i32.const 2))
              (i32.add (ref.eq (local.get $first) (table.get $t (i32.const 0)))
                       (struct.get $s 0 (table.get $t (i32.const 1)))))
            (func (export "drop") (elem.drop $e)))"#,
        "let mut inst = Instance::new(); inst.func0(); assert_eq!(inst.func1(), 1 + 4); \
         inst.func2(); \
         assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inst.func0())).is_err());",
    );
}

#[test]
fn array_new_elem_and_init_elem_read_a_managed_segment() {
    compile_run(
        "gc_elem_array",
        r#"(module
            (type $b (array i8))
            (type $v (array (mut (ref null $b))))
            (global $v (mut (ref null $v)) (ref.null $v))
            (elem $e (ref $b)
              (item (array.new $b (i32.const 1) (i32.const 2)))
              (item (array.new $b (i32.const 3) (i32.const 4))))
            (func (export "new") (result i32)
              (global.set $v (array.new_elem $v $e (i32.const 0) (i32.const 2)))
              (i32.add (array.len (array.get $v (global.get $v) (i32.const 0)))
                       (array.get_u $b (array.get $v (global.get $v) (i32.const 1)) (i32.const 0))))
            (func (export "init") (result i32)
              (array.init_elem $v $e (global.get $v) (i32.const 0) (i32.const 1) (i32.const 1))
              (array.len (array.get $v (global.get $v) (i32.const 0)))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 2 + 3); assert_eq!(inst.func1(), 4);",
    );
}

#[test]
fn a_passive_item_may_read_an_imported_global_and_convert_extern() {
    compile_run(
        "gc_elem_imported",
        r#"(module
            (import "env" "g" (global $g i32))
            (table $t 2 anyref)
            (elem $e anyref
              (item (ref.i31 (global.get $g)))
              (item (any.convert_extern (ref.null extern))))
            (func (export "run") (result i32)
              (table.init $t $e (i32.const 0) (i32.const 0) (i32.const 2))
              (i32.add (i31.get_u (ref.cast (ref i31) (table.get $t (i32.const 0))))
                       (ref.is_null (table.get $t (i32.const 1))))))"#,
        "struct Host; impl Imports for Host { fn get_global0(&self) -> i32 { 40 } } \
         let mut inst = Instance::new(Host); assert_eq!(inst.func0(), 41);",
    );
}

#[test]
fn table_init_past_a_managed_segment_traps() {
    expect_trap(
        "gc_elem_oob",
        r#"(module
            (table $t 4 i31ref)
            (elem $e i31ref (item (ref.i31 (i32.const 1))))
            (func (export "run")
              (table.init $t $e (i32.const 0) (i32.const 0) (i32.const 2))))"#,
        "let mut inst = Instance::new(); inst.func0();",
    );
}
