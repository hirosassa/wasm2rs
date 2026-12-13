//! `TranspileOptions::cgu`: a stateful module's functions are free functions in `mod`s (one
//! codegen unit each for `rustc`), with `Instance::funcN` kept as a forwarder. The oracle is
//! behavioural: the module built with `cgu` must print what the same module prints without it,
//! next to every option that changes how a function is emitted.

use std::process::Command;

use wasm2rs::{SplitOptions, TranspileOptions};

use crate::common;

/// Memory, a global, direct and indirect calls, a loop and a recursion: functions of every
/// kind a body can call.
const MIXED: &str = r#"(module
    (memory 1)
    (global $g (mut i32) (i32.const 0))
    (type $t (func (param i32) (result i32)))
    (table 2 funcref)
    (elem (i32.const 0) $inc $dbl)
    (func $inc (param i32) (result i32)
      (global.set $g (i32.add (global.get $g) (i32.const 1)))
      (i32.add (local.get 0) (i32.const 1)))
    (func $dbl (param i32) (result i32) (i32.mul (local.get 0) (i32.const 2)))
    (func (export "via") (param i32 i32) (result i32)
      (call_indirect (type $t) (local.get 1) (local.get 0)))
    (func $sum (export "sum") (param i32) (result i32) (local i32)
      (loop $l
        (i32.store (i32.mul (local.get 0) (i32.const 4)) (local.get 0))
        (local.set 1 (i32.add (local.get 1) (call $inc (i32.load (i32.mul (local.get 0) (i32.const 4))))))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br_if $l (local.get 0)))
      local.get 1)
    (func $fact (export "fact") (param i32) (result i32)
      (if (result i32) (local.get 0)
        (then (i32.mul (local.get 0) (call $fact (i32.sub (local.get 0) (i32.const 1)))))
        (else (i32.const 1))))
    (func (export "spin") (loop $l (br $l)))
    (func (export "oob") (result i32) (i32.load (i32.const 70000)))
    (func (export "glob") (result i32) (global.get $g)))"#;

/// What `main` prints for [`MIXED`]: results, then each kind of trap by its message.
const MIXED_MAIN: &str = r#"
fn trapped<R>(f: impl FnOnce() -> R) -> String {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    match r {
        Ok(_) => "no trap".to_string(),
        Err(p) => TRAP_TEXT,
    }
}
fn main() {
    let mut m = Instance::new();
    println!("{}", m.sum(10));
    println!("{} {}", m.via(0, 5), m.via(1, 5));
    println!("{}", m.fact(5));
    println!("{}", m.glob());
    println!("{}", trapped(|| m.oob()));
    println!("{}", trapped(|| m.via(5, 1)));
    EXTRA
}
"#;

fn main_for(typed: bool, extra: &str) -> String {
    let trap_text = if typed {
        r#"match p.downcast_ref::<Wasm2RsTrap>() {
            Some(t) => format!("{t:?}"),
            None => "untyped".to_string(),
        }"#
    } else {
        r#"p.downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default()"#
    };
    MIXED_MAIN
        .replace("TRAP_TEXT", trap_text)
        .replace("EXTRA", extra)
}

fn base_options() -> TranspileOptions {
    TranspileOptions::default().with_named_exports(true)
}

fn run(name: &str, program: &str) -> String {
    let bin = common::build(name, program);
    let out = Command::new(bin).output().expect("run generated binary");
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8")
}

/// Build `wat` with `opts` and with `opts.with_cgu(2)`, run `main` on both and return what the
/// first printed after asserting the second printed the same.
fn same_output(name: &str, wat: &str, opts: &TranspileOptions, main: &str) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let plain = wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok");
    let cgu = wasm2rs::transpile_with_options(&wasm, &opts.clone().with_cgu(2)).expect("cgu ok");
    assert!(cgu.contains("mod cgu_0 {"), "no module: {cgu}");
    let want = run(&format!("{name}_plain"), &format!("{plain}\n{main}"));
    let got = run(&format!("{name}_cgu"), &format!("{cgu}\n{main}"));
    assert_eq!(got, want, "{name}: output differs under cgu");
    want
}

#[test]
fn the_default_output_is_unchanged_and_a_stateless_module_ignores_cgu() {
    let wasm = wat::parse_str(MIXED).expect("valid wat");
    let plain = wasm2rs::transpile_with_options(&wasm, &base_options()).expect("ok");
    let zero = wasm2rs::transpile_with_options(&wasm, &base_options().with_cgu(0)).expect("ok");
    assert_eq!(plain, zero);
    assert!(
        !plain.contains("cgu_"),
        "cgu leaked into the default output"
    );

    let stateless = wat::parse_str(r#"(module (func (export "f") (result i32) i32.const 1))"#)
        .expect("valid wat");
    let a = wasm2rs::transpile(&stateless).expect("ok");
    let b = wasm2rs::transpile_with_options(&stateless, &TranspileOptions::default().with_cgu(2))
        .expect("ok");
    assert_eq!(a, b);
}

#[test]
fn functions_become_free_functions_with_forwarding_methods() {
    let wasm = wat::parse_str(MIXED).expect("valid wat");
    let out = wasm2rs::transpile_with_options(&wasm, &base_options().with_cgu(2)).expect("ok");
    assert!(out.contains("pub fn func0(__inst: &mut Instance"), "{out}");
    assert!(out.contains("(__inst: &mut Instance"), "{out}");
    assert!(
        out.contains("#[inline]\n    pub fn func0(&mut self"),
        "no forwarding method: {out}"
    );
    // 8 functions at 2 per module
    assert!(
        out.contains("mod cgu_3 {") && !out.contains("mod cgu_4 {"),
        "{out}"
    );
}

#[test]
fn plain_and_typed_traps_behave_the_same() {
    for typed in [false, true] {
        let opts = base_options().with_typed_traps(typed);
        let out = same_output(
            &format!("cgu_traps_{typed}"),
            &MIXED.replace("(func (export \"spin\") (loop $l (br $l)))", ""),
            &opts,
            &main_for(typed, ""),
        );
        assert!(out.contains("55") || out.contains("65"), "{out}");
    }
}

#[test]
fn fuel_runs_out_in_the_same_place() {
    for typed in [false, true] {
        let opts = base_options().with_fuel(true).with_typed_traps(typed);
        let extra = "m.set_fuel(1000);\n    println!(\"{}\", trapped(|| m.spin()));\n    println!(\"{}\", m.fuel());";
        let out = same_output(
            &format!("cgu_fuel_{typed}"),
            MIXED,
            &opts,
            &main_for(typed, extra),
        );
        assert!(out.to_lowercase().contains("fuel"), "{out}");
    }
}

#[test]
fn an_epoch_deadline_interrupts_in_the_same_place() {
    let opts = base_options().with_epoch(true);
    let extra = "m.set_epoch_deadline(1);\n    println!(\"{}\", trapped(|| m.via(0, 5)));\n    m.bump_epoch();\n    println!(\"{}\", trapped(|| m.spin()));";
    let out = same_output(
        "cgu_epoch",
        MIXED,
        &opts.with_typed_traps(true),
        &main_for(true, extra),
    );
    assert!(out.contains("Epoch"), "{out}");
}

#[test]
fn hot_funcs_keeps_its_attributes_on_the_free_function() {
    let opts = base_options().with_hot_funcs(Some(vec![0, 1]));
    let wasm = wat::parse_str(MIXED).expect("valid wat");
    let out = wasm2rs::transpile_with_options(&wasm, &opts.clone().with_cgu(2)).expect("ok");
    let cold = "#[cfg_attr(wasm2rs_cold_opt, optimize(size))]";
    let line_before = |needle: &str| {
        let at = out.find(needle).expect(needle);
        out[..at]
            .lines()
            .next_back()
            .unwrap_or_default()
            .to_string()
    };
    assert_ne!(line_before("pub fn func2(__inst"), "", "{out}");
    assert_eq!(line_before("pub fn func2(__inst"), cold, "{out}");
    assert_ne!(line_before("pub fn func0(__inst"), cold, "{out}");
    same_output("cgu_hot", MIXED, &opts, &main_for(false, ""));
}

#[test]
fn outline_and_cgu_compose() {
    let body: String = (0..40)
        .map(|k| format!("(global.set $g (i32.add (global.get $g) (i32.const {k})))\n"))
        .collect();
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0))\n\
         (func (export \"f\") (result i32) {body} (global.get $g)))"
    );
    let main = "fn main() { let mut m = Instance::new(); println!(\"{}\", m.f()); }";
    let opts = base_options().with_outline(10);
    let out = same_output("cgu_outline", &wat, &opts, main);
    assert_eq!(out.trim(), "780");
}

#[test]
fn a_flattened_split_dispatch_and_tail_calls_compose() {
    // a `br_table` nest deep enough to be flattened, split into parts, and a tail call
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0))\n\
         (func $f (export \"f\") (param $sel i32) (result i32) (local $r i32)\n{}\
         (local.get $r))\n\
         (func $t (export \"t\") (param i32) (result i32)\n\
           (if (result i32) (local.get 0)\n\
             (then (return_call $t (i32.sub (local.get 0) (i32.const 1))))\n\
             (else (i32.const 7)))))",
        crate::split_dispatch::switch_body(60)
    );
    let main = "fn main() { let mut m = Instance::new();\n\
        for s in [0, 5, 59, 99] { println!(\"{}\", m.f(s)); }\n\
        println!(\"{}\", m.t(1000)); }";
    let opts = base_options().with_split_dispatch(16);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let cgu = wasm2rs::transpile_with_options(&wasm, &opts.clone().with_cgu(2)).expect("ok");
    assert!(
        cgu.contains("fn func0_part1(__inst"),
        "no split dispatch part: {cgu}"
    );
    assert!(cgu.contains("_tc(__inst"), "no trampolined body: {cgu}");
    let out = same_output("cgu_flatten", &wat, &opts, main);
    assert!(out.ends_with("7\n"), "{out}");
}

#[test]
fn continuations_compose() {
    let wat = r#"(module
        (elem declare func $gen)
        (type $ft (func (result i32)))
        (type $ct (cont $ft))
        (tag $yield (param i32))
        (func $gen (result i32)
          i32.const 10 suspend $yield
          i32.const 30)
        (func (export "run") (result i32)
          (local $acc i32) (local $k (ref null $ct))
          ref.func $gen cont.new $ct local.set $k
          (loop $again
            (block $on_yield (result i32 (ref $ct))
              local.get $k resume $ct (on $yield $on_yield)
              local.get $acc i32.add return)
            local.set $k
            local.get $acc i32.add local.set $acc
            br $again)
          unreachable))"#;
    let main = "fn main() { let mut m = Instance::new(); println!(\"{}\", m.run()); }";
    let out = same_output("cgu_cont", wat, &base_options(), main);
    assert_eq!(out.trim(), "40");
}

#[test]
fn a_module_with_a_host_import_is_generic_over_the_host() {
    let wat = r#"(module
        (import "env" "h" (func $h (param i32) (result i32)))
        (global $g (mut i32) (i32.const 0))
        (func (export "f") (param i32) (result i32)
          (global.set $g (call $h (local.get 0)))
          (global.get $g)))"#;
    let main = "struct H;\nimpl Imports for H { fn import0(&mut self, x: i32) -> i32 { x + 100 } }\n\
        fn main() { let mut m = Instance::new(H); println!(\"{}\", m.f(5)); }";
    let out = same_output("cgu_host", wat, &base_options(), main);
    assert_eq!(out.trim(), "105");
}

#[test]
fn a_split_output_keeps_its_functions_free_in_each_chunk_file() {
    let wasm = wat::parse_str(MIXED.replace("(func (export \"spin\") (loop $l (br $l)))", ""))
        .expect("valid wat");
    let mut files = Vec::new();
    wasm2rs::transpile_split_with_options(
        &wasm,
        &SplitOptions {
            funcs_per_file: 3,
            max_bytes_per_file: 0,
        },
        &base_options().with_cgu(2),
        |f| {
            files.push(f);
            Ok(())
        },
    )
    .expect("ok");
    let chunk = files
        .iter()
        .find(|f| f.name == "funcs_0.rs")
        .expect("chunk");
    assert!(chunk.code.starts_with("#![allow("), "{}", chunk.code);
    assert!(
        chunk.code.contains("(__inst: &mut Instance"),
        "{}",
        chunk.code
    );
    let sources: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|f| {
            let mut code = f.code.clone();
            if f.name == "lib.rs" {
                code.push_str(&main_for(false, ""));
            }
            (f.name.as_str(), code.into_bytes())
        })
        .collect();
    let bin = common::build_crate("cgu_split", "lib.rs", &sources);
    let out = Command::new(bin).output().expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let want = run(
        "cgu_split_plain",
        &format!(
            "{}\n{}",
            wasm2rs::transpile_with_options(&wasm, &base_options()).expect("ok"),
            main_for(false, "")
        ),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
}
