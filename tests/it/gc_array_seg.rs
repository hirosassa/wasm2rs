//! End-to-end tests for GC phase G3: building/initialising GC arrays from
//! passive data and element segments — `array.new_data`, `array.init_data`,
//! `array.new_elem`, `array.init_elem`.
//!
//! `*_data` reads little-endian numeric elements out of a passive `data`
//! segment; `*_elem` reads funcrefs out of a passive `elem` segment. Because
//! these read the retained (`self.data{d}`/`self.elem{e}`) passive segments,
//! using any of them forces the module to become a stateful `Instance`.

use crate::common;

use common::compile_run;

#[test]
fn array_new_data_reads_i32_elements() {
    // `array.new_data` reads `size` little-endian i32s out of the data segment
    // starting at the byte offset, building a fresh array.
    compile_run(
        "gc_array_new_data_i32",
        r#"(module
            (type $arr (array (mut i32)))
            (data $d "\01\00\00\00\02\00\00\00\03\00\00\00")
            (func (export "at1") (result i32)
              i32.const 0 i32.const 3 array.new_data $arr $d
              i32.const 1 array.get $arr)
            (func (export "len") (result i32)
              i32.const 0 i32.const 3 array.new_data $arr $d array.len))"#,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func0(), 2); assert_eq!(inst.func1(), 3);",
    );
}

#[test]
fn array_new_data_reads_packed_i8_elements() {
    // A packed `i8` array reads one byte per element, zero-extended by
    // `array.get_u`.
    compile_run(
        "gc_array_new_data_i8",
        r#"(module
            (type $arr (array (mut i8)))
            (data $d "\0a\14\1e")
            (func (export "at2") (result i32)
              i32.const 0 i32.const 3 array.new_data $arr $d
              i32.const 2 array.get_u $arr))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 30);",
    );
}

#[test]
fn array_new_data_reads_packed_i16_elements() {
    // A packed `i16` array reads two little-endian bytes per element. `array.get_u`
    // zero-extends the 16-bit value; `array.get_s` sign-extends it. The three
    // elements are 10 (`\0a\00`), 300 (`\2c\01`), and 0xFFFF (`\ff\ff`), so a
    // zero-extended read of 300 stays 300 while a sign-extended read of 0xFFFF
    // becomes -1 — the byte width and the extension are both distinct from `i8`.
    compile_run(
        "gc_array_new_data_i16",
        r#"(module
            (type $arr (array (mut i16)))
            (data $d "\0a\00\2c\01\ff\ff")
            (func (export "u1") (result i32)
              i32.const 0 i32.const 3 array.new_data $arr $d
              i32.const 1 array.get_u $arr)
            (func (export "s2") (result i32)
              i32.const 0 i32.const 3 array.new_data $arr $d
              i32.const 2 array.get_s $arr))"#,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func0(), 300); assert_eq!(inst.func1(), -1);",
    );
}

#[test]
fn array_new_data_reads_i64_elements() {
    // Each `i64` element decodes eight little-endian bytes. Element 1 is
    // 0x0102 = 258 (`\02\01` then six zero bytes), distinguishing the 8-byte
    // read from the 4-byte `i32` path.
    compile_run(
        "gc_array_new_data_i64",
        r#"(module
            (type $arr (array (mut i64)))
            (data $d "\07\00\00\00\00\00\00\00\02\01\00\00\00\00\00\00")
            (func (export "at1") (result i64)
              i32.const 0 i32.const 2 array.new_data $arr $d
              i32.const 1 array.get $arr))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 258);",
    );
}

#[test]
fn array_new_data_reads_f32_elements() {
    // An `f32` element reinterprets four little-endian bytes as a float. Element 1
    // is 2.5 (0x4020_0000, little-endian `\00\00\20\40`).
    compile_run(
        "gc_array_new_data_f32",
        r#"(module
            (type $arr (array (mut f32)))
            (data $d "\00\00\c0\3f\00\00\20\40")
            (func (export "at1") (result f32)
              i32.const 0 i32.const 2 array.new_data $arr $d
              i32.const 1 array.get $arr))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 2.5f32);",
    );
}

#[test]
fn array_new_data_reads_f64_elements() {
    // An `f64` element reinterprets eight little-endian bytes as a double. Element
    // 1 is 2.5 (0x4004_0000_0000_0000, little-endian trailing `\04\40`).
    compile_run(
        "gc_array_new_data_f64",
        r#"(module
            (type $arr (array (mut f64)))
            (data $d "\00\00\00\00\00\00\f8\3f\00\00\00\00\00\00\04\40")
            (func (export "at1") (result f64)
              i32.const 0 i32.const 2 array.new_data $arr $d
              i32.const 1 array.get $arr))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 2.5f64);",
    );
}

#[test]
fn array_init_data_copies_into_an_existing_array() {
    // `array.init_data` copies `size` elements from the data segment (at a byte
    // offset) into the array starting at a destination index.
    compile_run(
        "gc_array_init_data",
        r#"(module
            (type $arr (array (mut i32)))
            (data $d "\63\00\00\00\64\00\00\00")
            (func (export "f") (result i32)
              (local $a (ref $arr))
              i32.const 0 i32.const 3 array.new $arr local.set $a
              local.get $a i32.const 1 i32.const 0 i32.const 2 array.init_data $arr $d
              local.get $a i32.const 2 array.get $arr))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func0(), 100);",
    );
}

#[test]
fn array_new_elem_reads_funcrefs() {
    // `array.new_elem` builds an array of funcrefs from an element segment; a read
    // element is dispatchable with `call_ref`.
    compile_run(
        "gc_array_new_elem",
        r#"(module
            (type $ft (func (param i32) (result i32)))
            (type $arr (array (ref $ft)))
            (func $add1 (param i32) (result i32) local.get 0 i32.const 1 i32.add)
            (func $dbl (param i32) (result i32) local.get 0 i32.const 2 i32.mul)
            (elem $e (ref $ft) (ref.func $add1) (ref.func $dbl))
            (func (export "run") (param i32) (result i32)
              (local $f (ref $ft))
              i32.const 0 i32.const 2 array.new_elem $arr $e
              i32.const 1 array.get $arr local.set $f
              local.get 0
              local.get $f
              call_ref $ft))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(21), 42);",
    );
}

#[test]
fn array_init_elem_copies_funcrefs_into_an_array() {
    // `array.init_elem` copies funcrefs from an element segment into an existing
    // array.
    compile_run(
        "gc_array_init_elem",
        r#"(module
            (type $ft (func (param i32) (result i32)))
            (type $arr (array (mut (ref null $ft))))
            (func $add1 (param i32) (result i32) local.get 0 i32.const 1 i32.add)
            (func $dbl (param i32) (result i32) local.get 0 i32.const 2 i32.mul)
            (elem $e (ref null $ft) (ref.func $add1) (ref.func $dbl))
            (func (export "run") (param i32) (result i32)
              (local $a (ref $arr))
              i32.const 2 array.new_default $arr local.set $a
              local.get $a i32.const 0 i32.const 1 i32.const 1 array.init_elem $arr $e
              local.get 0
              local.get $a i32.const 0 array.get $arr
              call_ref $ft))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(21), 42);",
    );
}

/// Active and declared segments are dropped at instantiation, so the array
/// operators read them as empty: an empty range succeeds, anything else traps.
#[test]
fn array_ops_on_a_dropped_segment_see_an_empty_segment() {
    compile_run(
        "gc_array_dropped_segment",
        r#"(module
            (type $v (array (mut i8)))
            (type $ft (func))
            (type $fa (array (mut (ref null $ft))))
            (type $aa (array (mut (ref null $v))))
            (memory 1)
            (table 1 funcref)
            (data $d (i32.const 0) "a")
            (func $f)
            (elem $active (table 0) (i32.const 0) (ref null $ft) (ref.func $f))
            (elem $declared declare (ref null $ft) (ref.func $f))
            (elem $managed declare (ref null $v) (ref.null $v))
            (func (export "new_data") (param i32 i32) (result i32)
              local.get 0 local.get 1 array.new_data $v $d array.len)
            (func (export "init_data") (param i32 i32)
              i32.const 1 array.new_default $v
              i32.const 0 local.get 0 local.get 1 array.init_data $v $d)
            (func (export "new_active") (param i32 i32) (result i32)
              local.get 0 local.get 1 array.new_elem $fa $active array.len)
            (func (export "new_declared") (param i32 i32) (result i32)
              local.get 0 local.get 1 array.new_elem $fa $declared array.len)
            (func (export "new_managed") (param i32 i32) (result i32)
              local.get 0 local.get 1 array.new_elem $aa $managed array.len)
            (func (export "init_active") (param i32 i32)
              i32.const 1 array.new_default $fa
              i32.const 0 local.get 0 local.get 1 array.init_elem $fa $active)
            (func (export "init_declared") (param i32 i32)
              i32.const 1 array.new_default $fa
              i32.const 0 local.get 0 local.get 1 array.init_elem $fa $declared)
            (func (export "init_managed") (param i32 i32)
              i32.const 1 array.new_default $aa
              i32.const 0 local.get 0 local.get 1 array.init_elem $aa $managed))"#,
        r#"let mut inst = Instance::new();
        assert_eq!(inst.func1(0, 0), 0);
        assert_eq!(inst.func3(0, 0), 0);
        assert_eq!(inst.func4(0, 0), 0);
        assert_eq!(inst.func5(0, 0), 0);
        inst.func2(0, 0);
        inst.func6(0, 0);
        inst.func7(0, 0);
        inst.func8(0, 0);
        for (offset, len) in [(0, 1), (1, 0)] {
            let mut traps = |f: &dyn Fn(&mut Instance)| {
                // Silence only the expected trap, so that a failed assert still prints.
                std::panic::set_hook(Box::new(|_| {}));
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut inst)));
                drop(std::panic::take_hook());
                assert!(result.is_err(), "no trap for offset {offset}, len {len}");
            };
            traps(&|i| { i.func1(offset, len); });
            traps(&|i| i.func2(offset, len));
            traps(&|i| { i.func3(offset, len); });
            traps(&|i| { i.func4(offset, len); });
            traps(&|i| { i.func5(offset, len); });
            traps(&|i| i.func6(offset, len));
            traps(&|i| i.func7(offset, len));
            traps(&|i| i.func8(offset, len));
        }"#,
    );
}
