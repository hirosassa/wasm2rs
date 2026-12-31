//! End-to-end tests for tables of managed GC references (`anyref`, `eqref`,
//! `(ref null $t)` of a struct or array): their slots hold `GcRef` handles (#547).

use crate::common;

use common::{compile_run, expect_trap};

#[test]
fn an_anyref_table_starts_null_and_holds_i31_and_struct() {
    compile_run(
        "gc_table_anyref",
        r#"(module
            (type $s (struct (field i32)))
            (table $t 3 anyref)
            (func (export "is_null") (param i32) (result i32)
              (ref.is_null (table.get $t (local.get 0))))
            (func (export "fill")
              (table.set $t (i32.const 0) (ref.i31 (i32.const 7)))
              (table.set $t (i32.const 1) (struct.new $s (i32.const 8))))
            (func (export "i31") (result i32)
              (i31.get_u (ref.cast (ref i31) (table.get $t (i32.const 0)))))
            (func (export "field") (result i32)
              (struct.get $s 0 (ref.cast (ref $s) (table.get $t (i32.const 1))))))"#,
        "let mut inst = Instance::new(); \
         assert_eq!((inst.func0(0), inst.func0(2)), (1, 1)); \
         inst.func1(); \
         assert_eq!((inst.func0(0), inst.func0(2)), (0, 1)); \
         assert_eq!((inst.func2(), inst.func3()), (7, 8));",
    );
}

#[test]
fn a_concrete_struct_table_grows_fills_and_copies() {
    compile_run(
        "gc_table_concrete",
        r#"(module
            (type $s (struct (field i32)))
            (table $a 1 (ref null $s))
            (table $b 4 (ref null $s))
            (func (export "run") (result i32)
              (drop (table.grow $a (struct.new $s (i32.const 5)) (i32.const 2)))
              (table.fill $b (i32.const 0) (struct.new $s (i32.const 30)) (i32.const 1))
              (table.copy $b $a (i32.const 1) (i32.const 1) (i32.const 2))
              (i32.add
                (i32.add (table.size $a) (struct.get $s 0 (table.get $b (i32.const 0))))
                (i32.add (struct.get $s 0 (table.get $b (i32.const 1)))
                         (struct.get $s 0 (table.get $b (i32.const 2)))))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 3 + 30 + 5 + 5);",
    );
}

#[test]
fn null_element_segments_initialise_a_gc_table() {
    compile_run(
        "gc_table_elem",
        r#"(module
            (table $t 4 eqref)
            (elem (table $t) (i32.const 1) eqref (ref.null eq))
            (elem $p eqref (ref.null eq) (ref.null eq))
            (func (export "run") (result i32)
              (table.set $t (i32.const 2) (ref.i31 (i32.const 1)))
              (table.init $t $p (i32.const 2) (i32.const 0) (i32.const 2))
              (i32.add (ref.is_null (table.get $t (i32.const 1)))
                       (ref.is_null (table.get $t (i32.const 2))))))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 2);",
    );
}

#[test]
fn an_out_of_range_gc_table_get_traps() {
    expect_trap(
        "gc_table_oob",
        r#"(module
            (table $t 1 arrayref)
            (func (export "f") (drop (table.get $t (i32.const 1)))))"#,
        "let mut inst = Instance::new(); inst.func0();",
    );
}

#[test]
fn a_host_owns_an_imported_gc_table() {
    compile_run(
        "gc_table_imported",
        r#"(module
            (import "env" "t" (table $t 2 structref))
            (type $s (struct (field i32)))
            (func (export "put")
              (table.set $t (i32.const 1) (struct.new $s (i32.const 3))))
            (func (export "get") (result i32)
              (struct.get $s 0 (ref.cast (ref $s) (table.get $t (i32.const 1))))))"#,
        "struct Host(Vec<GcRef>); \
         impl Imports for Host { \
             fn table(&self) -> &[GcRef] { &self.0 } \
             fn table_mut(&mut self) -> &mut Vec<GcRef> { &mut self.0 } \
         } \
         let mut inst = Instance::new(Host(vec![GcRef::Null; 2])); \
         inst.func0(); \
         assert_eq!(inst.func1(), 3);",
    );
}
