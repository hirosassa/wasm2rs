//! End-to-end tests for constant expressions that build GC references: global and
//! table initializers with `ref.i31`, `struct.new*`, `array.new*` and the
//! `extern`/`any` conversions (#547).

use crate::common;

use common::compile_run;

#[test]
fn a_global_can_be_initialised_with_an_i31_a_struct_and_an_array() {
    compile_run(
        "gc_const_init_globals",
        r#"(module
            (type $s (struct (field i8) (field i32)))
            (type $a (array (mut i16)))
            (global $i i31ref (ref.i31 (i32.const 7)))
            (global $s (ref $s) (struct.new $s (i32.const 300) (i32.const 8)))
            (global $sd (ref $s) (struct.new_default $s))
            (global $a (ref $a) (array.new $a (i32.const 5) (i32.const 3)))
            (global $ad (ref $a) (array.new_default $a (i32.const 2)))
            (global $af (ref $a) (array.new_fixed $a 2 (i32.const 10) (i32.const 11)))
            (func (export "i31") (result i32) (i31.get_u (global.get $i)))
            (func (export "struct") (result i32)
              (i32.add (struct.get_u $s 0 (global.get $s))
                       (i32.add (struct.get $s 1 (global.get $s))
                                (struct.get $s 1 (global.get $sd)))))
            (func (export "array") (result i32)
              (i32.add (array.get_u $a (global.get $a) (i32.const 2))
                (i32.add (array.len (global.get $ad))
                         (array.get_u $a (global.get $af) (i32.const 1))))))"#,
        "let mut inst = Instance::new(); \
         assert_eq!((inst.func0(), inst.func1(), inst.func2()), (7, 44 + 8, 5 + 2 + 11));",
    );
}

#[test]
fn global_get_of_a_reference_global_is_the_same_object() {
    compile_run(
        "gc_const_init_identity",
        r#"(module
            (type $s (struct (field (mut i32))))
            (type $pair (struct (field (ref $s)) (field (ref $s))))
            (global $s (ref $s) (struct.new $s (i32.const 1)))
            (global $alias (ref $s) (global.get $s))
            (global $p (ref $pair) (struct.new $pair (global.get $s) (global.get $alias)))
            (table $t 2 eqref)
            (func (export "run") (result i32)
              (struct.set $s 0 (global.get $s) (i32.const 9))
              (table.set $t (i32.const 1) (global.get $s))
              (i32.add
                (i32.add (struct.get $s 0 (global.get $alias))
                         (struct.get $s 0 (struct.get $pair 1 (global.get $p))))
                (i32.add (ref.eq (global.get $s) (global.get $alias))
                         (ref.eq (table.get $t (i32.const 1)) (global.get $s))))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 9 + 9 + 1 + 1);",
    );
}

#[test]
fn a_table_initializer_can_allocate_and_read_an_imported_global() {
    compile_run(
        "gc_const_init_table",
        r#"(module
            (import "env" "g" (global $g i32))
            (table $t 3 (ref i31) (ref.i31 (global.get $g)))
            (func (export "get") (result i32) (i31.get_u (table.get $t (i32.const 2)))))"#,
        "struct Host; impl Imports for Host { fn get_global0(&self) -> i32 { 42 } } \
         let mut inst = Instance::new(Host); assert_eq!(inst.func0(), 42);",
    );
}

#[test]
fn a_global_can_convert_between_extern_and_any() {
    compile_run(
        "gc_const_init_convert",
        r#"(module
            (type $s (struct (field i32)))
            (global $null externref (extern.convert_any (ref.null any)))
            (global $any anyref (any.convert_extern (ref.null extern)))
            (global $boxed externref (extern.convert_any (struct.new $s (i32.const 4))))
            (global $alias externref (global.get $boxed))
            (func (export "nulls") (result i32)
              (i32.add (ref.is_null (global.get $null)) (ref.is_null (global.get $any))))
            (func (export "boxed") (result i32)
              (i32.add
                (struct.get $s 0 (ref.cast (ref $s) (any.convert_extern (global.get $boxed))))
                (ref.eq (ref.cast eqref (any.convert_extern (global.get $boxed)))
                        (ref.cast eqref (any.convert_extern (global.get $alias)))))))"#,
        "let mut inst = Instance::new(); assert_eq!((inst.func0(), inst.func1()), (2, 5));",
    );
}

#[test]
fn a_reference_global_read_by_value_stays_in_the_instance() {
    compile_run(
        "gc_const_init_read_by_value",
        r#"(module
            (type $s (struct (field i32)))
            (global $s (ref $s) (struct.new $s (i32.const 6)))
            (func $get (result (ref $s)) (global.get $s))
            (func (export "twice") (result i32)
              (i32.add (struct.get $s 0 (call $get)) (struct.get $s 0 (call $get)))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 12);",
    );
}
