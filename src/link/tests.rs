#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use super::*;
use crate::{TranspileOptions, generate_from_ir, parse};
use std::process::Command;

fn wasm(wat: &str) -> Vec<u8> {
    wat::parse_str(wat).expect("valid wat")
}

fn func(module: usize, index: u32) -> Source {
    Source::Func { module, index }
}

/// Parse every module, link them and render the Rust source.
fn linked_source(wasms: &[Vec<u8>], sources: Vec<ImportSources>) -> Result<String, TranspileError> {
    linked_source_with(wasms, sources, &TranspileOptions::default())
}

fn linked_source_with(
    wasms: &[Vec<u8>],
    sources: Vec<ImportSources>,
    topts: &TranspileOptions,
) -> Result<String, TranspileError> {
    let modules = wasms
        .iter()
        .zip(sources)
        .map(|(bytes, sources)| {
            Ok(LinkModule {
                ir: parse::parse_module(bytes, topts)?,
                sources,
                carried: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, TranspileError>>()?;
    let rewritten = rewrite_bodies(&modules)?;
    let ir = link(modules, &rewritten)?;
    let mut code = None;
    generate_from_ir(ir, topts, |parts| {
        codegen::generate_module_split(parts, usize::MAX, usize::MAX, false, &mut |file| {
            if let crate::FileContent::Text(text) = file.content {
                code = Some(text);
            }
            Ok(())
        })
    })?;
    code.ok_or_else(|| TranspileError::Internal("no source emitted".into()))
}

/// Compile the linked program with `main_body` appended and require it to exit cleanly.
fn link_and_run(test: &str, wasms: &[Vec<u8>], sources: Vec<ImportSources>, main_body: &str) {
    let generated = linked_source(wasms, sources).expect("link and transpile");
    run_source(test, &generated, main_body);
}

fn run_source(test: &str, generated: &str, main_body: &str) {
    let dir = std::env::temp_dir().join(format!("wasm2rs_link_{test}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let src = dir.join("gen.rs");
    let bin = dir.join("gen");
    let program = format!("{generated}\nfn main() {{\n{main_body}\n}}\n");
    std::fs::write(&src, &program).expect("write source");
    let compile = Command::new("rustc")
        .current_dir(&dir)
        .args(["--edition", "2024", "-D", "warnings", "-C", "opt-level=0"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("run rustc");
    assert!(
        compile.status.success(),
        "linked code failed to compile:\n{program}\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&bin).status().expect("run binary");
    assert!(
        run.success(),
        "linked program assertions failed:\n{program}"
    );
}

/// A rejection raised by the linker is module-level: it names no function and no offset.
fn link_error_location(
    wasms: &[Vec<u8>],
    sources: Vec<ImportSources>,
) -> (Option<usize>, Option<u64>) {
    match linked_source(wasms, sources) {
        Err(TranspileError::Unsupported(info)) => (info.func_idx, info.offset),
        other => panic!(
            "expected an Unsupported link error, got {:?}",
            other.map(|_| ())
        ),
    }
}

fn link_error(wasms: &[Vec<u8>], sources: Vec<ImportSources>) -> String {
    match linked_source(wasms, sources) {
        Err(TranspileError::Unsupported(info)) => info.feature,
        Err(other) => panic!("expected Unsupported, got {other}"),
        Ok(_) => panic!("expected the link to fail"),
    }
}

const MAIN_CALLS_B: &str = r#"(module
    (import "b" "g" (func $g (result i32)))
    (memory (export "memory") 1)
    (func (export "f") (result i32) i32.const 40)
    (func (export "_start") (result i32) call $g))"#;
const B_USES_A: &str = r#"(module
    (import "a" "f" (func $f (result i32)))
    (import "a" "memory" (memory 1))
    (func (export "g") (result i32)
      i32.const 0 i32.const 2 i32.store
      call $f
      i32.const 0 i32.load
      i32.add))"#;

fn two_module_sources() -> Vec<ImportSources> {
    vec![
        ImportSources {
            funcs: vec![func(1, 1)],
            ..ImportSources::default()
        },
        ImportSources {
            funcs: vec![func(0, 1)],
            memory: Some(Source::Memory {
                module: 0,
                index: 0,
            }),
            ..ImportSources::default()
        },
    ]
}

#[test]
fn a_main_import_answered_by_another_module_is_a_direct_call_sharing_its_memory() {
    // main: imports b.g (func 0), defines f (1) and _start (2); B calls main's f and
    // reads the memory main owns.
    link_and_run(
        "two_modules",
        &[wasm(MAIN_CALLS_B), wasm(B_USES_A)],
        two_module_sources(),
        "let mut inst = Instance::new();\n    assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn entry_exports_keep_the_function_an_aliased_import_reaches() {
    // `_start` is the only entry, and b's `g` is reachable only through main's alias.
    let topts = TranspileOptions::default().with_entry_exports(Some(vec!["_start".into()]));
    let generated = linked_source_with(
        &[wasm(MAIN_CALLS_B), wasm(B_USES_A)],
        two_module_sources(),
        &topts,
    )
    .expect("link and transpile");
    run_source(
        "entry_exports_alias",
        &generated,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn linking_one_module_changes_nothing() {
    let bytes = wasm(B_USES_A);
    let alone =
        linked_source(std::slice::from_ref(&bytes), vec![ImportSources::default()]).expect("link");
    assert_eq!(
        alone,
        crate::transpile_with_options(&bytes, &TranspileOptions::default()).expect("direct")
    );
}

#[test]
fn a_table_filled_by_another_module_is_shared_with_the_shim_that_defines_it() {
    // The adapter shape: main calls a shim function that calls through the shim's table;
    // the fixup imports that table and fills it with a function of a third module.
    let main = r#"(module
        (import "shim" "0" (func $t (result i32)))
        (func (export "_start") (result i32) call $t))"#;
    let shim = r#"(module
        (type $r (func (result i32)))
        (table (export "imports") 1 funcref)
        (func (export "0") (result i32) i32.const 0 call_indirect (type $r)))"#;
    let adapter = r#"(module (func (export "answer") (result i32) i32.const 42))"#;
    let fixup = r#"(module
        (import "shim" "imports" (table 1 funcref))
        (import "adapter" "answer" (func $a (result i32)))
        (elem (i32.const 0) func $a))"#;
    let sources = vec![
        ImportSources {
            funcs: vec![func(1, 1)],
            ..ImportSources::default()
        },
        ImportSources::default(),
        ImportSources::default(),
        ImportSources {
            funcs: vec![func(2, 0)],
            tables: vec![Source::Table {
                module: 1,
                index: 0,
            }],
            ..ImportSources::default()
        },
    ];
    link_and_run(
        "shim_fixup",
        &[wasm(main), wasm(shim), wasm(adapter), wasm(fixup)],
        sources,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 42);",
    );
}

#[test]
fn an_appended_module_keeps_its_globals_segments_and_block_types() {
    let main = r#"(module
        (import "b" "h" (func $h (result i32)))
        (memory (export "memory") 1)
        (func (export "_start") (result i32) call $h))"#;
    let b = r#"(module
        (import "a" "memory" (memory 1))
        (global $a i32 (i32.const 5))
        (global $b i32 (global.get $a))
        (data (i32.const 8) "\07")
        (func (export "h") (result i32)
          global.get $b
          i32.const 8 i32.load8_u
          i32.add
          (block (param i32) (result i32) i32.const 4 i32.add)
          i32.const 16 i32.const 3 i32.const 2 memory.fill
          i32.const 17 i32.load8_u
          i32.add))"#;
    let sources = vec![
        ImportSources {
            funcs: vec![func(1, 0)],
            ..ImportSources::default()
        },
        ImportSources {
            memory: Some(Source::Memory {
                module: 0,
                index: 0,
            }),
            ..ImportSources::default()
        },
    ];
    link_and_run(
        "globals_segments",
        &[wasm(main), wasm(b)],
        sources,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 19);",
    );
}

#[test]
fn an_appended_module_with_its_own_memory_and_tables_is_renumbered_operator_by_operator() {
    let main = r#"(module
        (import "b" "run" (func $r (result i32)))
        (func (export "_start") (result i32) call $r))"#;
    // Main has no memory or table, so b's become the merged module's (and its second
    // table is merged table 1).
    let b = r#"(module
        (type $r (func (result i32)))
        (memory 1)
        (table $t 4 funcref)
        (table $u 2 funcref (ref.func $one))
        (elem $p func $one $two)
        (data $d "\05")
        (func $one (result i32) i32.const 1)
        (func $two (result i32) i32.const 2)
        (func (export "run") (result i32) (local $acc i32)
          (table.init $t $p (i32.const 0) (i32.const 0) (i32.const 2))
          (elem.drop $p)
          (local.set $acc (call_indirect $t (type $r) (i32.const 1)))
          (local.set $acc (i32.add (local.get $acc) (table.size $u)))
          (local.set $acc (i32.add (local.get $acc) (ref.is_null (table.get $t (i32.const 3)))))
          (local.set $acc (i32.add (local.get $acc)
            (select (result i32) (i32.const 10) (i32.const 20) (i32.const 1))))
          (i32.store8 (i32.const 0) (i32.const 7))
          (local.set $acc (i32.add (local.get $acc) (i32.load8_u (i32.const 0))))
          (table.set $t (i32.const 3) (ref.func $one))
          (local.set $acc (i32.add (local.get $acc) (call_indirect $t (type $r) (i32.const 3))))
          (local.set $acc (i32.add (local.get $acc) (table.grow $u (ref.null func) (i32.const 1))))
          (local.set $acc (i32.add (local.get $acc) (memory.size)))
          (local.set $acc (i32.add (local.get $acc) (memory.grow (i32.const 1))))
          (memory.init $d (i32.const 100) (i32.const 0) (i32.const 1))
          (data.drop $d)
          (local.set $acc (i32.add (local.get $acc) (i32.load8_u (i32.const 100))))
          (table.copy $t $t (i32.const 0) (i32.const 1) (i32.const 1))
          (local.set $acc (i32.add (local.get $acc) (call_indirect $t (type $r) (i32.const 0))))
          (table.fill $u (i32.const 0) (ref.null func) (i32.const 2))
          (local.get $acc)))"#;
    let sources = vec![
        ImportSources {
            funcs: vec![func(1, 2)],
            ..ImportSources::default()
        },
        ImportSources::default(),
    ];
    link_and_run(
        "tables_memories",
        &[wasm(main), wasm(b)],
        sources,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 34);",
    );
}

#[test]
fn a_second_memory_loops_and_bulk_copies_are_renumbered() {
    let main = r#"(module
        (import "b" "run" (func $r (result i32)))
        (memory (export "memory") 1)
        (func (export "_start") (result i32) call $r))"#;
    let b = r#"(module
        (import "a" "memory" (memory $a 1))
        (memory $m2 1)
        (func (export "run") (result i32) (local $i i32)
          (i64.store $a (i32.const 0) (i64.const 258))
          (memory.copy $m2 $a (i32.const 0) (i32.const 0) (i32.const 8))
          (loop $l
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br_if $l (i32.lt_u (local.get $i) (i32.const 3))))
          (i32.add (i32.wrap_i64 (i64.load $m2 (i32.const 0))) (local.get $i))))"#;
    let sources = vec![
        ImportSources {
            funcs: vec![func(1, 0)],
            ..ImportSources::default()
        },
        ImportSources {
            memory: Some(Source::Memory {
                module: 0,
                index: 0,
            }),
            ..ImportSources::default()
        },
    ];
    link_and_run(
        "second_memory",
        &[wasm(main), wasm(b)],
        sources,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 261);",
    );
}

#[test]
fn each_kind_of_import_reports_a_cycle_a_wrong_provider_or_a_missing_host() {
    let main = r#"(module (global (export "g") i32 (i32.const 1)) (func (export "f")))"#;
    let cases = [
        (r#"(module (import "a" "g" (global i32)))"#, "global"),
        (r#"(module (import "a" "t" (table 1 funcref)))"#, "table"),
        (r#"(module (import "a" "m" (memory 1)))"#, "memory"),
    ];
    let own = |i: usize| match i {
        0 => Source::Global {
            module: 1,
            index: 0,
        },
        1 => Source::Table {
            module: 1,
            index: 0,
        },
        _ => Source::Memory {
            module: 1,
            index: 0,
        },
    };
    let with = |i: usize, source: Source| match i {
        0 => ImportSources {
            globals: vec![source],
            ..ImportSources::default()
        },
        1 => ImportSources {
            tables: vec![source],
            ..ImportSources::default()
        },
        _ => ImportSources {
            memory: Some(source),
            ..ImportSources::default()
        },
    };
    for (i, (module, kind)) in cases.iter().enumerate() {
        let wasms = [wasm(main), wasm(module)];
        let cycle = link_error(&wasms, vec![ImportSources::default(), with(i, own(i))]);
        assert!(cycle.contains("cycle"), "{kind}: {cycle}");
        let wrong = link_error(&wasms, vec![ImportSources::default(), with(i, func(0, 0))]);
        assert!(wrong.contains("provided by"), "{kind}: {wrong}");
        let host = link_error(
            &wasms,
            vec![ImportSources::default(), ImportSources::default()],
        );
        assert!(
            host.contains("host import") && host.contains(kind),
            "{kind}: {host}"
        );
    }
}

#[test]
fn typed_references_and_unfoldable_offsets_in_an_appended_module_are_refused() {
    let main = r#"(module (global (export "g") i32 (i32.const 1)) (func (export "f")))"#;
    let typed = r#"(module (type $t (func)) (func (local (ref null $t))))"#;
    // The provider's global is immutable but reads a host global: not a constant.
    let host_based = r#"(module
        (import "env" "h" (global i32))
        (global (export "g") i32 (global.get 0)))"#;
    let runtime = r#"(module
        (import "a" "g" (global i32))
        (memory 1)
        (data (global.get 0) "x"))"#;
    let none = || vec![ImportSources::default(), ImportSources::default()];
    let what = link_error(&[wasm(main), wasm(typed)], none());
    assert!(what.contains("typed reference"), "{what}");
    let what = link_error(
        &[wasm(host_based), wasm(runtime)],
        vec![
            ImportSources::default(),
            ImportSources {
                globals: vec![Source::Global {
                    module: 0,
                    index: 1,
                }],
                ..ImportSources::default()
            },
        ],
    );
    assert!(what.contains("not an immutable integer constant"), "{what}");
}

#[test]
fn a_data_offset_reading_a_constant_global_of_another_module_is_folded() {
    let main = r#"(module (global (export "base") i32 (i32.const 5)) (memory (export "m") 1)
        (func (export "peek") (param i32) (result i32) local.get 0 i32.load8_u))"#;
    let lib = r#"(module
        (import "a" "base" (global i32))
        (import "a" "m" (memory 1))
        (data (global.get 0) "\2a"))"#;
    link_and_run(
        "folded_data_offset",
        &[wasm(main), wasm(lib)],
        vec![
            ImportSources::default(),
            ImportSources {
                globals: vec![Source::Global {
                    module: 0,
                    index: 0,
                }],
                memory: Some(Source::Memory {
                    module: 0,
                    index: 0,
                }),
                ..ImportSources::default()
            },
        ],
        "let mut inst = Instance::new();\n    assert_eq!(inst.func0(5), 42);\n    assert_eq!(inst.func0(4), 0);",
    );
}

#[test]
fn start_functions_run_in_module_order() {
    // main sets g = 10, b adds 1, c doubles: 22 only in that order.
    let main = r#"(module
        (global $g (export "g") (mut i32) (i32.const 0))
        (func $s i32.const 10 global.set $g)
        (func (export "_start") (result i32) global.get $g)
        (start $s))"#;
    let b = r#"(module
        (import "a" "g" (global $g (mut i32)))
        (func $s global.get $g i32.const 1 i32.add global.set $g)
        (start $s))"#;
    let c = r#"(module
        (import "a" "g" (global $g (mut i32)))
        (func $s global.get $g i32.const 2 i32.mul global.set $g)
        (start $s))"#;
    let global = |_: ()| ImportSources {
        globals: vec![Source::Global {
            module: 0,
            index: 0,
        }],
        ..ImportSources::default()
    };
    link_and_run(
        "start_order",
        &[wasm(main), wasm(b), wasm(c)],
        vec![ImportSources::default(), global(()), global(())],
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 22);",
    );
}

/// Links `wasms` (main first) with `carried[k]` kept from module `k`.
fn link_carrying(
    wasms: &[Vec<u8>],
    carried: Vec<Vec<(String, String)>>,
) -> Result<String, TranspileError> {
    let topts = TranspileOptions::default();
    let modules = wasms
        .iter()
        .zip(carried)
        .map(|(bytes, carried)| {
            Ok(LinkModule {
                ir: parse::parse_module(bytes, &topts)?,
                sources: ImportSources::default(),
                carried,
            })
        })
        .collect::<Result<Vec<_>, TranspileError>>()?;
    let rewritten = rewrite_bodies(&modules)?;
    let ir = link(modules, &rewritten)?;
    Ok(ir
        .exports
        .iter()
        .map(|e| e.name.clone())
        .collect::<Vec<_>>()
        .join(","))
}

fn carry(own: &str, name: &str) -> Vec<(String, String)> {
    vec![(own.to_string(), name.to_string())]
}

#[test]
fn a_carried_export_of_an_appended_module_is_exported_under_the_given_name() {
    let wasms = [
        wasm(r#"(module (func (export "f")))"#),
        wasm(r#"(module (func (export "g")))"#),
    ];
    let exports = link_carrying(&wasms, vec![Vec::new(), carry("g", "renamed")]).unwrap();
    assert_eq!(exports, "f,renamed");
}

#[test]
fn carrying_an_export_the_module_lacks_is_refused() {
    let wasms = [
        wasm(r#"(module (func (export "f")))"#),
        wasm(r#"(module (func (export "g")))"#),
    ];
    let err = link_carrying(&wasms, vec![Vec::new(), carry("missing", "x")]).unwrap_err();
    assert!(err.to_string().contains("`missing`"), "{err}");
}

#[test]
fn carrying_an_export_over_an_existing_name_is_refused() {
    let wasms = [
        wasm(r#"(module (func (export "f")))"#),
        wasm(r#"(module (func (export "g")))"#),
    ];
    let err = link_carrying(&wasms, vec![Vec::new(), carry("g", "f")]).unwrap_err();
    assert!(err.to_string().contains("more than once"), "{err}");
}

/// A signature that only appended modules declare gets one canonical id across them, so
/// a `call_indirect` of one reaches a function of the other.
#[test]
fn appended_modules_share_the_canonical_id_of_a_signature_the_main_module_lacks() {
    let main = r#"(module (func (export "f")))"#;
    let b = r#"(module
        (type $t (func (param i64) (result i64)))
        (table (export "t") 1 funcref)
        (elem (i32.const 0) $inc)
        (func $inc (type $t) local.get 0 i64.const 1 i64.add))"#;
    let c = r#"(module
        (import "b" "t" (table 1 funcref))
        (type $t (func (param i64) (result i64)))
        (func (export "g") (result i64) i64.const 41 i32.const 0 call_indirect (type $t)))"#;
    let wasms = [wasm(main), wasm(b), wasm(c)];
    let sources = vec![
        ImportSources::default(),
        ImportSources::default(),
        ImportSources {
            tables: vec![Source::Table {
                module: 1,
                index: 0,
            }],
            ..ImportSources::default()
        },
    ];
    // `g` is function 2 of the merged module (main's `f`, then `inc`, then `g`).
    link_and_run(
        "canon_shared",
        &wasms,
        sources,
        "let mut inst = Instance::new();\n    assert_eq!(inst.func2(), 42);",
    );
}

#[test]
fn a_single_appended_start_is_the_merged_start() {
    let main = r#"(module (func (export "f")))"#;
    let b = r#"(module (func $s) (start $s))"#;
    let topts = TranspileOptions::default();
    let (main, b) = (wasm(main), wasm(b));
    let modules = vec![
        LinkModule {
            ir: parse::parse_module(&main, &topts).unwrap(),
            sources: ImportSources::default(),
            carried: Vec::new(),
        },
        LinkModule {
            ir: parse::parse_module(&b, &topts).unwrap(),
            sources: ImportSources::default(),
            carried: Vec::new(),
        },
    ];
    let rewritten = rewrite_bodies(&modules).unwrap();
    let ir = link(modules, &rewritten).unwrap();
    // main defines function 0; b's function 0 is merged function 1.
    assert_eq!(ir.start, Some(1));
    assert_eq!(ir.bodies.len(), 2);
}

#[test]
fn an_operator_outside_the_supported_subset_is_named() {
    let main = r#"(module (func (export "f")))"#;
    let simd = r#"(module (func (result v128) i32.const 1 i32x4.splat))"#;
    let atomic = r#"(module (memory 1 1 shared) (func (result i32) i32.const 0 i32.atomic.load))"#;
    for (extra, name) in [(simd, "i32x4_splat"), (atomic, "i32_atomic_load")] {
        let what = link_error(
            &[wasm(main), wasm(extra)],
            vec![ImportSources::default(), ImportSources::default()],
        );
        assert!(what.contains(name), "{what}");
    }
}

/// main calls b.g (answered by b); b calls the host import `env.scale` and adds one.
const MAIN_CALLS_B_ARG: &str = r#"(module
    (import "b" "g" (func $g (param i32) (result i32)))
    (func (export "run") (param i32) (result i32) local.get 0 call $g))"#;
const B_CALLS_HOST: &str = r#"(module
    (import "env" "scale" (func $scale (param i32) (result i32)))
    (func (export "g") (param i32) (result i32)
      local.get 0 call $scale i32.const 1 i32.add))"#;

fn host_pair_sources() -> Vec<ImportSources> {
    vec![
        ImportSources {
            funcs: vec![func(1, 1)],
            ..ImportSources::default()
        },
        ImportSources::default(),
    ]
}

#[test]
fn an_appended_host_import_is_called_through_the_host() {
    // main: import 0, run = 1, b.scale (import) = module 1 index 0, b.g = module 1 index 1
    // -> merged 2; b's host import takes the tail slot 3.
    link_and_run(
        "tail_import_run",
        &[wasm(MAIN_CALLS_B_ARG), wasm(B_CALLS_HOST)],
        host_pair_sources(),
        "struct H;\n    impl Imports for H {\n        fn import3(&mut self, a0: i32) -> i32 { a0 * 10 }\n    }\n    let mut inst = Instance::new(H);\n    assert_eq!(inst.func1(5), 51);",
    );
}

#[test]
fn an_appended_host_import_is_a_method_of_the_imports_trait() {
    let generated = linked_source(
        &[wasm(MAIN_CALLS_B_ARG), wasm(B_CALLS_HOST)],
        host_pair_sources(),
    )
    .expect("link and transpile");
    assert!(
        generated.contains("fn import3(&mut self, a0: i32) -> i32;"),
        "{generated}"
    );
}

#[test]
fn named_imports_name_an_appended_host_import_after_the_wasm_import() {
    let topts = TranspileOptions {
        named_imports: true,
        ..TranspileOptions::default()
    };
    let generated = linked_source_with(
        &[wasm(MAIN_CALLS_B_ARG), wasm(B_CALLS_HOST)],
        host_pair_sources(),
        &topts,
    )
    .expect("link and transpile");
    assert!(
        generated.contains("fn env_scale(&mut self, a0: i32) -> i32;"),
        "{generated}"
    );
}

#[test]
fn appended_host_imports_of_several_modules_get_consecutive_slots() {
    // main: imports 0,1, run = 2; b.g = 3; c.h = 4; tail: b.scale = 5, c.bump = 6.
    let main = r#"(module
        (import "b" "g" (func $g (param i32) (result i32)))
        (import "c" "h" (func $h (param i32) (result i32)))
        (func (export "run") (param i32) (result i32)
          local.get 0 call $g call $h))"#;
    let c = r#"(module
        (import "env" "bump" (func $bump (param i32) (result i32)))
        (func (export "h") (param i32) (result i32) local.get 0 call $bump))"#;
    link_and_run(
        "tail_import_two",
        &[wasm(main), wasm(B_CALLS_HOST), wasm(c)],
        vec![
            ImportSources {
                funcs: vec![func(1, 1), func(2, 1)],
                ..ImportSources::default()
            },
            ImportSources::default(),
            ImportSources::default(),
        ],
        "struct H;\n    impl Imports for H {\n        fn import5(&mut self, a0: i32) -> i32 { a0 * 10 }\n        fn import6(&mut self, a0: i32) -> i32 { a0 + 100 }\n    }\n    let mut inst = Instance::new(H);\n    assert_eq!(inst.func2(5), 151);",
    );
}

#[test]
fn a_tail_import_can_be_a_call_indirect_target_and_follows_a_synthesized_start() {
    // Both modules start, so a start function is synthesized after the defined
    // functions; the tail slot comes after it.
    let main = r#"(module
        (import "b" "g" (func $g (param i32) (result i32)))
        (global $s (export "s") (mut i32) (i32.const 0))
        (func $init i32.const 7 global.set $s)
        (func (export "run") (param i32) (result i32) local.get 0 call $g)
        (start $init))"#;
    let b = r#"(module
        (import "env" "scale" (func $scale (param i32) (result i32)))
        (table 1 funcref)
        (elem (i32.const 0) $scale)
        (func $nop)
        (func (export "g") (param i32) (result i32)
          local.get 0 i32.const 0 call_indirect (param i32) (result i32))
        (start $nop))"#;
    // main: import 0, init 1, run 2; b: nop 3, g 4; synthesized start 5; tail scale 6.
    link_and_run(
        "tail_import_indirect",
        &[wasm(main), wasm(b)],
        vec![
            ImportSources {
                funcs: vec![func(1, 2)],
                ..ImportSources::default()
            },
            ImportSources::default(),
        ],
        "struct H;\n    impl Imports for H {\n        fn import6(&mut self, a0: i32) -> i32 { a0 * 10 }\n    }\n    let mut inst = Instance::new(H);\n    assert_eq!(inst.func2(5), 50);",
    );
}

#[test]
fn a_host_import_chain_through_an_appended_module_reaches_one_tail_slot() {
    // c's import is answered by b's host import, so the call reaches that one slot.
    let main = r#"(module
        (import "c" "h" (func $h (param i32) (result i32)))
        (func (export "run") (param i32) (result i32) local.get 0 call $h))"#;
    let c = r#"(module
        (import "b" "scale" (func $s (param i32) (result i32)))
        (func (export "h") (param i32) (result i32) local.get 0 call $s))"#;
    let b = r#"(module
        (import "env" "scale" (func (param i32) (result i32))))"#;
    // main: import 0, run 1; c.h = 2; b defines nothing; the tail slot is 3.
    link_and_run(
        "tail_import_chain",
        &[wasm(main), wasm(c), wasm(b)],
        vec![
            ImportSources {
                funcs: vec![func(1, 1)],
                ..ImportSources::default()
            },
            ImportSources {
                funcs: vec![func(2, 0)],
                ..ImportSources::default()
            },
            ImportSources::default(),
        ],
        "struct H;\n    impl Imports for H {\n        fn import3(&mut self, a0: i32) -> i32 { a0 * 10 }\n    }\n    let mut inst = Instance::new(H);\n    assert_eq!(inst.func1(5), 50);",
    );
}

#[test]
fn entry_exports_and_reentrant_hosts_see_an_appended_host_import() {
    let topts = TranspileOptions {
        entry_exports: Some(vec!["run".to_string()]),
        reentrant_imports: true,
        ..TranspileOptions::default()
    };
    let generated = linked_source_with(
        &[wasm(MAIN_CALLS_B_ARG), wasm(B_CALLS_HOST)],
        host_pair_sources(),
        &topts,
    )
    .expect("link and transpile");
    assert!(generated.contains("fn import3(&mut self, g: &mut Instance<Self>"));
    run_source(
        "tail_import_reentrant",
        &generated,
        "struct H;\n    impl Imports for H {\n        fn import3(&mut self, _g: &mut Instance<Self>, a0: i32) -> i32 { a0 * 10 }\n    }\n    let mut inst = Instance::new(H);\n    assert_eq!(inst.func1(5), 51);",
    );
}

#[test]
fn linked_modules_without_an_appended_host_import_have_no_tail_slot() {
    let topts = TranspileOptions::default();
    let wasms = [wasm(MAIN_CALLS_B), wasm(B_USES_A)];
    let modules = wasms
        .iter()
        .zip(two_module_sources())
        .map(|(bytes, sources)| LinkModule {
            ir: parse::parse_module(bytes, &topts).expect("parse"),
            sources,
            carried: Vec::new(),
        })
        .collect::<Vec<_>>();
    let rewritten = rewrite_bodies(&modules).expect("rewrite");
    let ir = link(modules, &rewritten).expect("link");
    assert!(ir.tail_imports.is_empty());
}

#[test]
fn imports_that_cannot_be_bound_are_refused() {
    let main = r#"(module (import "b" "f" (func)) (import "b" "g" (global i32)))"#;
    let b = r#"(module (global (export "g") i32 (i32.const 1)) (func (export "f")))"#;
    let moved_global = ImportSources {
        funcs: vec![Source::Host],
        globals: vec![Source::Global {
            module: 1,
            index: 0,
        }],
        ..ImportSources::default()
    };
    let what = link_error(
        &[wasm(main), wasm(b)],
        vec![moved_global, ImportSources::default()],
    );
    assert!(what.contains("main module imports"), "{what}");

    // b's import is answered by itself.
    let main = r#"(module (func (export "f")))"#;
    let looping = r#"(module (import "b" "f" (func)))"#;
    let what = link_error(
        &[wasm(main), wasm(looping)],
        vec![
            ImportSources::default(),
            ImportSources {
                funcs: vec![func(1, 0)],
                ..ImportSources::default()
            },
        ],
    );
    assert!(
        what.contains("function imports of linked modules form a cycle"),
        "{what}"
    );

    let what = link_error(
        &[wasm(main), wasm(looping)],
        vec![
            ImportSources::default(),
            ImportSources {
                funcs: vec![Source::Global {
                    module: 0,
                    index: 0,
                }],
                ..ImportSources::default()
            },
        ],
    );
    assert!(
        what.contains("function import of linked module 1 is provided by"),
        "{what}"
    );
}

#[test]
fn an_appended_module_with_gc_types_or_runtime_offsets_is_refused() {
    let main = r#"(module (func (export "f")))"#;
    let gc = r#"(module (type (struct)))"#;
    let got = link_error(
        &[wasm(main), wasm(gc)],
        vec![ImportSources::default(), ImportSources::default()],
    );
    assert!(got.contains("GC"), "{got}");
}

#[test]
fn a_link_rejection_carries_no_location() {
    // The linker rewrites the appended bodies, so a rejection there has no offset in any input
    // file to point at, and it is raised outside the per-function codegen that adds the index.
    let main = r#"(module (func (export "f")))"#;
    let simd = r#"(module (func (result v128) i32.const 1 i32x4.splat))"#;
    let location = link_error_location(
        &[wasm(main), wasm(simd)],
        vec![ImportSources::default(), ImportSources::default()],
    );
    assert_eq!(location, (None, None));
}

/// Main defines the tag and a function that throws it, and calls `catches` of B (func 0).
const MAIN_THROWS: &str = r#"(module
  (import "B" "catches" (func $catches (result i32)))
  (tag $e (param i32))
  (func $throw (param i32) (throw $e (local.get 0)))
  (func (export "run") (result i32) (call $catches)))"#;

/// B catches main's tag around a call to main's thrower.
const B_CATCHES: &str = r#"(module
  (import "M" "e" (tag $e (param i32)))
  (import "M" "throw" (func $throw (param i32)))
  (func (export "catches") (result i32)
    (block (result i32)
      (try_table (catch $e 0)
        (call $throw (i32.const 7)))
      (i32.const 0))))"#;

fn tag_sources() -> Vec<ImportSources> {
    vec![
        ImportSources {
            funcs: vec![func(1, 1)],
            ..ImportSources::default()
        },
        ImportSources {
            funcs: vec![func(0, 1)],
            tags: vec![Source::Tag {
                module: 0,
                index: 0,
            }],
            ..ImportSources::default()
        },
    ]
}

#[test]
fn a_tag_is_shared_so_the_importer_catches_what_the_exporter_throws() {
    link_and_run(
        "shared_tag",
        &[wasm(MAIN_THROWS), wasm(B_CATCHES)],
        tag_sources(),
        "let mut inst = Instance::new();\n    assert_eq!(inst.func2(), 7);",
    );
}

#[test]
fn an_appended_module_defining_a_tag_gets_a_tag_of_its_own() {
    // B's own tag is renumbered after the main module's, so B's `f` still catches it.
    let main = r#"(module
      (import "B" "f" (func $f (result i32)))
      (tag $e)
      (func (export "run") (result i32) (call $f)))"#;
    let b = r#"(module
      (tag $a)
      (func (export "f") (result i32)
        (block $out
          (try_table (catch_all $out) (throw $a)))
        (i32.const 5)))"#;
    link_and_run(
        "own_tag",
        &[wasm(main), wasm(b)],
        vec![
            ImportSources {
                funcs: vec![func(1, 0)],
                ..ImportSources::default()
            },
            ImportSources::default(),
        ],
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 5);",
    );
}

#[test]
fn a_tag_import_of_an_appended_module_the_host_answers_is_refused() {
    let main = r#"(module (func (export "f")))"#;
    let b = r#"(module (import "env" "e" (tag)))"#;
    let got = link_error(
        &[wasm(main), wasm(b)],
        vec![ImportSources::default(), ImportSources::default()],
    );
    assert!(got.contains("tag"), "{got}");
}

fn link_modules(
    wasms: &[Vec<u8>],
    sources: Vec<ImportSources>,
) -> Result<ModuleIr<'static>, TranspileError> {
    // Leaked so the linked IR (which borrows the bodies) can be returned; test-only.
    let bytes: &'static [Vec<u8>] = Box::leak(wasms.to_vec().into_boxed_slice());
    let opts = TranspileOptions::default();
    let modules = bytes
        .iter()
        .zip(sources)
        .map(|(b, sources)| {
            Ok(LinkModule {
                ir: parse::parse_module(b, &opts)?,
                sources,
                carried: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, TranspileError>>()?;
    let rewritten: &'static Rewritten = Box::leak(Box::new(rewrite_bodies(&modules)?));
    link(modules, rewritten)
}

#[test]
fn linking_no_module_is_refused() {
    let err = link(Vec::new(), &Rewritten::default())
        .err()
        .expect("error");
    assert!(
        matches!(&err, TranspileError::Unsupported(i) if i.feature == "no module to link"),
        "{err:?}"
    );
}

#[test]
fn a_single_linked_module_keeps_its_imported_host_bounded_memory() {
    let one = wasm(r#"(module (import "env" "m" (memory 1 4)))"#);
    let ir = link_modules(&[one], vec![ImportSources::default()]).expect("link");
    let [mem] = ir.memories.as_slice() else {
        panic!("one memory expected");
    };
    assert!(mem.imported && mem.host_max);
    assert_eq!((mem.min_pages, mem.max_pages), (1, Some(4)));
}

#[test]
fn an_appended_defined_memory_is_neither_host_lent_nor_host_bounded() {
    let main = wasm(r#"(module (import "env" "m" (memory 1 4)) (func (export "f")))"#);
    let lib = wasm(r#"(module (memory 2 8))"#);
    let ir = link_modules(
        &[main, lib],
        vec![ImportSources::default(), ImportSources::default()],
    )
    .expect("link");
    let [first, second] = ir.memories.as_slice() else {
        panic!("two memories expected");
    };
    assert!(first.imported && first.host_max, "main memory stays host's");
    assert!(!second.imported && !second.host_max);
    assert_eq!((second.min_pages, second.max_pages), (2, Some(8)));
}

#[test]
fn every_imported_memory_of_main_stays_host_lent_before_an_appended_defined_one() {
    let main = wasm(
        r#"(module (import "env" "a" (memory 1)) (import "env" "b" (memory 1 4)) (func (export "f")))"#,
    );
    let lib = wasm(r#"(module (memory 2 8))"#);
    let ir = link_modules(
        &[main, lib],
        vec![ImportSources::default(), ImportSources::default()],
    )
    .expect("link");
    let lent: Vec<bool> = ir.memories.iter().map(|m| m.host_lent()).collect();
    assert_eq!(lent, [true, true, false]);
    assert_eq!(ir.memories.last().map(|m| m.max_pages), Some(Some(8)));
}

#[test]
fn an_appended_module_importing_two_memories_is_refused() {
    // `ImportSources` has one memory provider, so two imports would alias one memory.
    let main = wasm(r#"(module (memory (export "m") 1) (func (export "f")))"#);
    let lib = wasm(r#"(module (import "a" "m0" (memory 1)) (import "a" "m1" (memory 1)))"#);
    let err = link_modules(
        &[main, lib],
        vec![ImportSources::default(), ImportSources::default()],
    )
    .err()
    .expect("error");
    assert!(
        matches!(&err, TranspileError::Unsupported(i) if i.feature.contains("more than one memory")),
        "{err:?}"
    );
}

#[test]
fn a_main_global_provided_by_another_module_is_refused() {
    let main = wasm(r#"(module (import "b" "g" (global i32)))"#);
    let lib = wasm(r#"(module (global (export "g") i32 (i32.const 1)))"#);
    let what = link_error(
        &[main, lib],
        vec![
            ImportSources {
                globals: vec![Source::Global {
                    module: 1,
                    index: 0,
                }],
                ..ImportSources::default()
            },
            ImportSources::default(),
        ],
    );
    assert!(
        what.contains("the main module imports a global, memory, table or tag"),
        "{what}"
    );
}

#[test]
fn an_import_from_an_unknown_module_index_is_refused() {
    let main = wasm(r#"(module (func (export "f")))"#);
    let lib = wasm(r#"(module (import "a" "f" (func)))"#);
    let what = link_error(
        &[main, lib],
        vec![
            ImportSources::default(),
            ImportSources {
                funcs: vec![func(7, 0)],
                ..ImportSources::default()
            },
        ],
    );
    assert!(what.contains("unknown linked module 7"), "{what}");
}

#[test]
fn function_and_tag_imports_report_a_cycle_a_wrong_provider_or_a_missing_host() {
    let main = wasm(r#"(module (func (export "f")) (tag (export "t")))"#);
    // A function import may stay with the host (it gets a tail slot); a cycle and a
    // provider of the wrong kind are still refused.
    let lib_f = wasm(r#"(module (import "a" "f" (func)))"#);
    let cycle = link_error(
        &[main.clone(), lib_f.clone()],
        vec![
            ImportSources::default(),
            ImportSources {
                funcs: vec![func(1, 0)],
                ..ImportSources::default()
            },
        ],
    );
    assert!(
        cycle.contains("function imports") && cycle.contains("cycle"),
        "{cycle}"
    );
    let wrong = link_error(
        &[main.clone(), lib_f],
        vec![
            ImportSources::default(),
            ImportSources {
                funcs: vec![Source::Tag {
                    module: 0,
                    index: 0,
                }],
                ..ImportSources::default()
            },
        ],
    );
    assert!(wrong.contains("provided by"), "{wrong}");
    let lib_t = wasm(r#"(module (import "a" "t" (tag)))"#);
    let host = link_error(
        &[main, lib_t],
        vec![ImportSources::default(), ImportSources::default()],
    );
    assert!(host.contains("host import (tag 0)"), "{host}");
}

#[test]
fn a_linked_table_initialised_to_null_needs_no_initializer() {
    let main = r#"(module (func (export "_start")))"#;
    let lib = r#"(module
        (table $t 2 anyref (ref.null any))
        (func (export "is_null") (result i32) (ref.is_null (table.get $t (i32.const 1)))))"#;
    link_and_run(
        "null_gc_table",
        &[wasm(main), wasm(lib)],
        vec![ImportSources::default(), ImportSources::default()],
        "let _ = Instance::new();",
    );
}

/// Two modules that only share an instantiation: nothing is imported from one another.
fn unrelated_sources() -> Vec<ImportSources> {
    vec![ImportSources::default(), ImportSources::default()]
}

/// Catch the instantiation trap and require it to be the one `needle` names.
fn expect_new_trap(new: &str, needle: &str) -> String {
    format!(
        r#"    std::panic::set_hook(Box::new(|_| {{}}));
    let p = std::panic::catch_unwind(|| {{ let _ = {new}; }}).expect_err("traps");
    let trap = p.downcast_ref::<Wasm2RsTrap>().expect("typed trap").to_string();
    assert!(trap.contains("{needle}"), "{{trap}}");"#
    )
}

#[test]
fn a_modules_data_segment_traps_before_a_later_modules_element_segment() {
    let b = r#"(module (table 1 funcref) (func $f) (elem (i32.const 5) $f))"#;
    for (name, memory) in [("private", "(memory 1)"), ("shared", "(memory 1 1 shared)")] {
        let a = format!(r#"(module {memory} (data (i32.const 65536) "a"))"#);
        link_and_run(
            &format!("data_before_later_elem_{name}"),
            &[wasm(&a), wasm(b)],
            unrelated_sources(),
            &expect_new_trap("Instance::new()", "out of bounds memory access"),
        );
    }
}

#[test]
fn a_modules_data_reaches_host_memory_before_a_later_modules_element_segment_traps() {
    let a = r#"(module (import "env" "memory" (memory 1)) (data (i32.const 0) "a"))"#;
    // The in-bounds segment runs in order too, on a table the module defines.
    let b = r#"(module (table 1 funcref) (func $f)
        (elem (i32.const 0) $f)
        (elem (i32.const 5) $f))"#;
    let generated = linked_source(&[wasm(a), wasm(b)], unrelated_sources()).expect("link");
    let main_body = r#"    struct Host(*mut Vec<u8>);
    impl Imports for Host {
        fn memory(&self) -> &[u8] { unsafe { &*self.0 } }
        fn memory_mut(&mut self) -> &mut Vec<u8> { unsafe { &mut *self.0 } }
    }
    let mem: *mut Vec<u8> = Box::leak(Box::new(vec![0u8; 65536]));
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(move || { let _ = Instance::new(Host(mem)); });
    assert!(r.is_err(), "the out-of-bounds segment must trap");
    assert_eq!(unsafe { &*mem }[0], b'a', "the first module's data was not written");"#;
    run_source("host_data_before_later_elem", &generated, main_body);
}

/// The second module imports the first one's memory.
fn memory_of_a() -> Vec<ImportSources> {
    vec![
        ImportSources::default(),
        ImportSources {
            memory: Some(Source::Memory {
                module: 0,
                index: 0,
            }),
            ..ImportSources::default()
        },
    ]
}

#[test]
fn a_modules_start_traps_before_a_later_modules_segment() {
    let b = r#"(module (import "a" "memory" (memory 1)) (data (i32.const 65536) "b"))"#;
    for (name, memory) in [("private", "1"), ("shared", "1 1 shared")] {
        let a = format!(
            r#"(module (memory (export "memory") {memory}) (func $s unreachable) (start $s))"#
        );
        link_and_run(
            &format!("start_before_later_data_{name}"),
            &[wasm(&a), wasm(b)],
            memory_of_a(),
            &expect_new_trap("Instance::new()", "unreachable"),
        );
    }
}

#[test]
fn a_later_modules_data_overwrites_what_an_earlier_start_wrote() {
    let b = r#"(module (import "a" "memory" (memory 1)) (data (i32.const 0) "b"))"#;
    for (name, memory) in [("private", "1"), ("shared", "1 1 shared")] {
        let a = format!(
            r#"(module (memory (export "memory") {memory})
                (func $s i32.const 0 i32.const 97 i32.store8)
                (func (export "get") (result i32) i32.const 0 i32.load8_u)
                (start $s))"#
        );
        link_and_run(
            &format!("later_data_after_start_{name}"),
            &[wasm(&a), wasm(b)],
            memory_of_a(),
            "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 98);",
        );
    }
}

#[test]
fn each_start_runs_after_its_own_modules_segments_and_before_the_next() {
    // a's start records the table b's element segment has not filled yet, then b's start runs.
    // `with_memory` (a sibling instance on a shared memory) orders them the same way.
    let a = r#"(module MEMORY
        (table (export "t") 1 funcref)
        (global $g (export "g") (mut i32) (i32.const 0))
        (func $s i32.const 0 table.get 0 ref.is_null global.set $g)
        (func (export "get") (result i32) global.get $g)
        (start $s))"#;
    let b = r#"(module
        (import "a" "t" (table 1 funcref))
        (import "a" "g" (global $g (mut i32)))
        (func $s global.get $g i32.const 10 i32.add global.set $g)
        (elem (i32.const 0) $s)
        (start $s))"#;
    let sources = || {
        vec![
            ImportSources::default(),
            ImportSources {
                tables: vec![Source::Table {
                    module: 0,
                    index: 0,
                }],
                globals: vec![Source::Global {
                    module: 0,
                    index: 0,
                }],
                ..ImportSources::default()
            },
        ]
    };
    for (name, memory, new) in [
        ("private", "", "let mut inst = Instance::new();"),
        (
            "shared",
            "(memory 1 1 shared)",
            "let first = Instance::new();\n    \
             let mut inst = Instance::with_memory(first.shared_memory());",
        ),
    ] {
        link_and_run(
            &format!("start_between_modules_{name}"),
            &[wasm(&a.replace("MEMORY", memory)), wasm(b)],
            sources(),
            &format!("{new}\n    assert_eq!(inst.func1(), 11);"),
        );
    }
}

#[test]
fn a_later_modules_zero_bytes_overwrite_what_an_earlier_start_wrote() {
    let a = r#"(module (memory (export "memory") 1)
        (func $s i32.const 0 i32.const 0x61616161 i32.store)
        (func (export "get") (result i32) i32.const 0 i32.load)
        (start $s))"#;
    // Zero edges around a non-zero byte, and a segment of zeros only.
    let b = r#"(module (import "a" "memory" (memory 1))
        (data (i32.const 0) "\00b")
        (data (i32.const 2) "\00\00"))"#;
    link_and_run(
        "later_zeros_after_start",
        &[wasm(a), wasm(b)],
        memory_of_a(),
        "let mut inst = Instance::new();\n    assert_eq!(inst.func1(), 0x6200);",
    );
}

#[test]
fn with_memory_applies_the_elements_of_modules_without_a_start() {
    // a's data reaches host memory before b's element segment traps, so the modules are
    // instantiated one by one; `with_memory` must still apply both element segments.
    let a = r#"(module (import "env" "memory" (memory 1 1 shared))
        (table (export "t") 1 funcref) (func $f)
        (elem (i32.const 0) $f)
        (data (i32.const 0) "a"))"#;
    let b = r#"(module (import "a" "t" (table 1 funcref)) (func $f)
        (elem (i32.const 5) $f))"#;
    let sources = vec![
        ImportSources::default(),
        ImportSources {
            tables: vec![Source::Table {
                module: 0,
                index: 0,
            }],
            ..ImportSources::default()
        },
    ];
    link_and_run(
        "with_memory_elements_by_module",
        &[wasm(a), wasm(b)],
        sources,
        &expect_new_trap("Instance::with_memory(SharedMemory::new(65536))", "table"),
    );
}
