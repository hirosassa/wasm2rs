//! `wasm2rs::split_crates`: the functions of a `--cgu` output in several crates. The oracle is
//! behavioural, as for `--cgu`: the crates, built in order with `rustc`, must print what the
//! same module prints as one source.

use std::process::Command;

use wasm2rs::{CORE_CRATE, TOP_CRATE, TranspileOptions, part_crate};

use crate::common;
use crate::hot_funcs::COLD;

/// Memory, a global, direct and indirect calls, a loop and a recursion, and a trap.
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
    (func (export "oob") (result i32) (i32.load (i32.const 70000)))
    (func (export "glob") (result i32) (global.get $g)))"#;

const MIXED_MAIN: &str = r#"
fn main() {
    let mut m = Instance::new();
    println!("{}", m.sum(10));
    println!("{} {}", m.via(0, 5), m.via(1, 5));
    println!("{}", m.fact(5));
    println!("{}", m.glob());
    std::panic::set_hook(Box::new(|_| {}));
    println!("{}", std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.oob())).is_err());
    println!("{}", wasm2rs_catch(|| m.oob()).is_err());
}
"#;

const HOST: &str = r#"(module
    (import "env" "h" (func $h (param i32) (result i32)))
    (global $g (mut i32) (i32.const 0))
    (func $set (param i32) (global.set $g (call $h (local.get 0))))
    (func (export "f") (param i32) (result i32)
      (call $set (local.get 0))
      (global.get $g)))"#;

const HOST_MAIN: &str = "struct H;\nimpl Imports for H { fn import0(&mut self, x: i32) -> i32 { x + 100 } }\n\
    fn main() { let mut m = Instance::new(H); println!(\"{}\", m.f(5)); }";

fn options() -> TranspileOptions {
    TranspileOptions::default()
        .with_named_exports(true)
        .with_cgu(2)
}

/// Build the crates of `source` split in `parts` in a scratch directory (the core, each part
/// with the core only, the top with all of them and `main`), and run the program.
fn run_split(name: &str, source: &str, parts: usize, main: &str) -> String {
    run_split_with(name, source, parts, main, &[])
}

/// [`run_split`] with further `rustc` flags for every crate.
fn run_split_with(name: &str, source: &str, parts: usize, main: &str, flags: &[&str]) -> String {
    let crates = wasm2rs::split_crates(source, parts).expect("split");
    assert_eq!(crates.len(), parts + 2, "core, the parts, the top");
    let dir = common::scratch_dir(name);
    let rustc = |args: &[String]| {
        let mut cmd = Command::new("rustc");
        // lets `flags` turn a feature gate on where the attribute is still unstable; only
        // then, so that the other builds still reject a gate in the output
        if !flags.is_empty() {
            cmd.env("RUSTC_BOOTSTRAP", "1");
        }
        let out = cmd
            .current_dir(&dir)
            .args(flags)
            .args([
                "--edition",
                "2024",
                "-A",
                "warnings",
                "-C",
                "opt-level=0",
                "-L",
                ".",
            ])
            .args(args)
            .output()
            .expect("run rustc");
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let mut externs: Vec<String> = Vec::new();
    for (i, c) in crates.iter().enumerate() {
        let file = format!("{}.rs", c.name);
        let is_top = i + 1 == crates.len();
        let text = if is_top {
            format!("{}\n{main}", c.source)
        } else {
            c.source.clone()
        };
        std::fs::write(dir.join(&file), text).expect("write crate");
        let mut args: Vec<String> = Vec::new();
        if is_top {
            args.extend(["-o".into(), "program".into()]);
            for e in &externs {
                args.extend(["--extern".into(), format!("{e}=lib{e}.rlib")]);
            }
        } else {
            args.extend([
                "--crate-type=lib".into(),
                "--crate-name".into(),
                c.name.clone(),
            ]);
            args.extend(["-o".into(), format!("lib{}.rlib", c.name)]);
            if i > 0 {
                args.extend([
                    "--extern".into(),
                    format!("{CORE_CRATE}=lib{CORE_CRATE}.rlib"),
                ]);
            }
            externs.push(c.name.clone());
        }
        args.push(file);
        rustc(&args);
    }
    let out = Command::new(dir.join("program")).output().expect("run");
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(&dir).ok();
    String::from_utf8(out.stdout).expect("utf8")
}

fn unsplit(name: &str, source: &str, main: &str) -> String {
    let bin = common::build(name, &format!("{source}\n{main}"));
    let out = Command::new(bin).output().expect("run");
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8")
}

fn transpile(wat: &str, opts: &TranspileOptions) -> String {
    wasm2rs::transpile_with_options(&wat::parse_str(wat).expect("wat"), opts).expect("ok")
}

#[test]
fn the_crates_print_what_the_one_source_prints() {
    let source = transpile(MIXED, &options());
    let want = unsplit("split_mixed_plain", &source, MIXED_MAIN);
    assert!(want.contains("65"), "{want}");
    for parts in [1, 3] {
        let got = run_split(&format!("split_mixed_{parts}"), &source, parts, MIXED_MAIN);
        assert_eq!(got, want, "{parts} parts");
    }
}

#[test]
fn named_functions_survive_the_split() {
    let source = transpile(MIXED, &options().with_func_names(true));
    assert!(source.contains("__fact("), "{source}");
    let want = unsplit("split_names_plain", &source, MIXED_MAIN);
    let got = run_split("split_names_3", &source, 3, MIXED_MAIN);
    assert_eq!(got, want);
}

#[test]
fn typed_traps_and_fuel_survive_the_split() {
    let opts = options().with_typed_traps(true).with_fuel(true);
    let source = transpile(MIXED, &opts);
    let main = MIXED_MAIN.replace(
        "let mut m = Instance::new();",
        "let mut m = Instance::new();\n    m.set_fuel(1_000_000);",
    );
    let want = unsplit("split_fuel_plain", &source, &main);
    assert_eq!(run_split("split_fuel", &source, 2, &main), want);
}

#[test]
fn a_module_generic_over_its_host_splits_too() {
    let source = transpile(HOST, &options());
    assert!(
        source.contains("pub struct Instance<H: Imports>"),
        "{source}"
    );
    let want = unsplit("split_host_plain", &source, HOST_MAIN);
    assert_eq!(want.trim(), "105");
    assert_eq!(run_split("split_host", &source, 2, HOST_MAIN), want);
}

#[test]
fn every_function_is_in_exactly_one_part() {
    let source = transpile(MIXED, &options());
    let crates = wasm2rs::split_crates(&source, 3).expect("split");
    let names: Vec<&str> = crates.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            CORE_CRATE,
            &part_crate(0),
            &part_crate(1),
            &part_crate(2),
            TOP_CRATE
        ]
    );
    for f in 0..7 {
        let def = format!("pub fn func{f}<F: Funcs");
        let holders = crates.iter().filter(|c| c.source.contains(&def)).count();
        assert_eq!(holders, 1, "func{f}");
        assert!(
            crates[0].source.contains(&format!("fn func{f}(__inst")),
            "func{f} in Funcs"
        );
    }
    // the core holds no function body, and a call from `sum` to `inc` goes through `F`
    assert!(!crates[0].source.contains("pub fn func0<"));
    assert!(crates.iter().any(|c| c.source.contains("F::func0(__inst")));
}

#[test]
fn a_module_without_state_is_one_crate_as_it_is() {
    let source = transpile(
        r#"(module (func (export "f") (result i32) i32.const 1))"#,
        &TranspileOptions::default().with_cgu(2),
    );
    let crates = wasm2rs::split_crates(&source, 4).expect("split");
    assert_eq!(crates.len(), 1);
    assert_eq!(crates[0].source, source);
}

#[test]
fn a_source_without_cgu_is_not_split() {
    // a function method of `Instance` is not a free function: there is nothing to route
    let source = transpile(MIXED, &options().with_cgu(0));
    let crates = wasm2rs::split_crates(&source, 2);
    assert!(crates.is_err() || !crates.expect("ok").iter().any(|c| c.source.contains("F::")));
    assert!(wasm2rs::split_crates(&transpile(MIXED, &options()), 0).is_err());
}

#[test]
fn the_default_output_does_not_change() {
    let wasm = wat::parse_str(MIXED).expect("wat");
    let plain = wasm2rs::transpile(&wasm).expect("ok");
    assert!(
        !plain.contains("trait Funcs") && !plain.contains("wasm2rs_core"),
        "{plain}"
    );
    let again = wasm2rs::transpile_with_options(&wasm, &TranspileOptions::default()).expect("ok");
    assert_eq!(plain, again);
}

#[test]
fn the_crates_as_written_build_without_a_main() {
    // what `build.sh` does: every crate a library, the top one too (nothing follows its last item)
    for cgu in [1, 2] {
        let source = transpile(MIXED, &options().with_cgu(cgu));
        let crates = wasm2rs::split_crates(&source, 2).expect("split");
        let dir = common::scratch_dir("split_lib");
        let mut externs: Vec<String> = Vec::new();
        for (i, c) in crates.iter().enumerate() {
            let file = format!("{}.rs", c.name);
            std::fs::write(dir.join(&file), &c.source).expect("write");
            let mut cmd = Command::new("rustc");
            cmd.current_dir(&dir)
                .args(["--edition", "2024", "-A", "warnings", "-L", "."]);
            cmd.args(["--crate-type=lib", "--crate-name", &c.name, "-o"]);
            cmd.arg(format!("lib{}.rlib", c.name));
            let last = i + 1 == crates.len();
            for e in externs.iter().filter(|e| last || e.as_str() == CORE_CRATE) {
                cmd.arg("--extern").arg(format!("{e}=lib{e}.rlib"));
            }
            let out = cmd.arg(&file).output().expect("rustc");
            assert!(
                out.status.success(),
                "{}: {}",
                c.name,
                String::from_utf8_lossy(&out.stderr)
            );
            externs.push(c.name.clone());
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn text_that_is_not_a_cgu_output_is_an_error_not_wrong_code() {
    let err = |text: &str| wasm2rs::split_crates(text, 2).expect_err(text).to_string();
    assert!(err("pub struct Instance<T> {\n}").contains("generics"));
    assert!(err("pub struct Instance {\n}\n").contains("impl Instance"));
    assert!(err("pub struct Instance {\n}\nimpl Instance {\n}\n").contains("no attribute line"),);
    // a module without functions has no `mod cgu_0`: the text after the impl is the tail
    let none = wasm2rs::split_crates(
        "pub struct Instance {\n}\n#[allow(dead_code)]\nimpl Instance {\n}\nconst X: u8 = 1;\n",
        2,
    )
    .expect("no functions");
    assert_eq!(none.len(), 4);
    assert!(
        none.last()
            .expect("top")
            .source
            .contains("const X: u8 = 1;")
    );
    // a function of another shape
    let odd = "pub struct Instance {\n}\n#[allow(dead_code)]\nimpl Instance {\n}\n#[allow(dead_code)]\nmod cgu_0 {\npub fn func0(x: i32) {\n}\n}\nuse cgu_0::*;\n";
    assert!(err(odd).contains("another shape"));
}

#[test]
fn a_method_that_calls_a_method_of_the_top_crate_goes_there_too() {
    // `wrapper` calls `new`, which stays in the top crate (it builds the instance)
    let text = "pub struct Instance {\n    pub a: i32,\n}\n#[allow(dead_code)]\nimpl Instance {\n    pub fn new() -> Self { Instance { a: 0 } }\n    pub fn wrapper(&mut self) -> i32 { let n = self.new(); n.a }\n    pub fn plain(&self) -> i32 { self.a }\n}\n#[allow(dead_code)]\nmod cgu_0 {\npub fn func0(__inst: &mut Instance) {\n}\n}\nuse cgu_0::*;\n";
    let crates = wasm2rs::split_crates(text, 1).expect("split");
    let (core, top) = (&crates[0].source, &crates[2].source);
    assert!(core.contains("pub fn plain"), "{core}");
    assert!(
        !core.contains("fn wrapper") && top.contains("fn wrapper"),
        "{top}"
    );
}

/// A module of functions `f0`, `f1`, .. of `sizes[i]` statements each.
fn sized_functions(sizes: &[usize]) -> String {
    let mut wat = String::from("(module (memory 1)\n");
    for (f, n) in sizes.iter().enumerate() {
        wat.push_str(&format!(
            "(func (export \"f{f}\") (param i32) (result i32)\n"
        ));
        for k in 0..*n {
            wat.push_str(&format!(
                "(local.set 0 (i32.add (local.get 0) (i32.const {})))\n",
                k % 7 + f
            ));
        }
        wat.push_str("(i32.store (i32.const 0) (local.get 0))\n(local.get 0))\n");
    }
    wat.push(')');
    wat
}

/// Six functions of 6000 statements each: more lines than a part puts in one `mod`.
fn long_functions() -> String {
    sized_functions(&[6000; 6])
}

#[test]
fn a_part_with_many_lines_is_several_mods() {
    let source = transpile(&long_functions(), &options());
    let crates = wasm2rs::split_crates(&source, 1).expect("split");
    let part = &crates[1].source;
    // the instances of one `mod` of an upstream crate share a codegen unit of the top crate, so
    // one `mod` for the whole part would be one huge unit (#520)
    assert!(part.contains("\nmod cgu_1 {"), "one mod only");
    assert!(part.contains("pub use cgu_1::*;"));
    let main = r#"fn main() { let mut m = Instance::new(); println!("{} {} {}", m.f0(1), m.f3(2), m.f5(3)); }"#;
    let want = unsplit("split_long_plain", &source, main);
    assert_eq!(run_split("split_long", &source, 1, main), want);
}

/// `path_open` makes the module carry `const WASI_*` items (some behind `#[cfg]`) in
/// `impl Instance`: the split must keep them in the core instead of failing to read them.
const WASI_PATHS: &str = r#"(module
    (import "wasi_snapshot_preview1" "path_open"
      (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
    (memory (export "memory") 1)
    (data (i32.const 0) "missing")
    (func (export "run") (result i32)
      (call $open (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 7) (i32.const 0)
        (i64.const 0) (i64.const 0) (i32.const 0) (i32.const 64))))"#;

#[test]
fn a_wasi_module_with_path_functions_splits_too() {
    let source = transpile(WASI_PATHS, &options());
    assert!(source.contains("const WASI_FLAGS"), "{source}");
    let main = "fn main() { let mut m = Instance::new(); println!(\"{}\", m.run()); }";
    let want = unsplit("split_wasi_plain", &source, main);
    let got = run_split("split_wasi_2", &source, 2, main);
    assert_eq!(got, want);
}

/// One function of 8000 statements and eight of 300: the big one costs more than the other
/// eight together.
fn one_big_function() -> String {
    let mut sizes = vec![8000];
    sizes.extend([300; 8]);
    sized_functions(&sizes)
}

#[test]
fn a_huge_function_does_not_share_its_part_and_the_rest_is_spread() {
    let source = transpile(&one_big_function(), &options());
    let crates = wasm2rs::split_crates(&source, 3).expect("split");
    let count = |k: usize| crates[1 + k].source.matches("pub fn func").count();
    // part 0 is the first of the least loaded: the big function, dealt out first, is alone
    assert_eq!(count(0), 1, "the big function");
    assert!(crates[1].source.contains("pub fn func0<"));
    assert_eq!((count(1), count(2)), (4, 4), "the eight small ones");
    // the same text again: the assignment depends on the source only
    let again = wasm2rs::split_crates(&source, 3).expect("split");
    for (a, b) in crates.iter().zip(&again) {
        assert_eq!(a.source, b.source, "{}", a.name);
    }
}

#[test]
fn the_functions_of_a_part_keep_their_order_in_the_module() {
    let source = transpile(&one_big_function(), &options());
    let crates = wasm2rs::split_crates(&source, 3).expect("split");
    for part in &crates[1..4] {
        let at: Vec<usize> = (0..9)
            .filter_map(|f| part.source.find(&format!("pub fn func{f}<")))
            .collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{}", part.name);
    }
    let main = r#"fn main() { let mut m = Instance::new(); println!("{} {} {}", m.f0(1), m.f4(2), m.f8(3)); }"#;
    let want = unsplit("split_balance_plain", &source, main);
    assert_eq!(run_split("split_balance", &source, 3, main), want);
}

/// Continuations: a suspend in a callee of the continuation body (a step function that drives a
/// step function), an argument bound ahead with `cont.bind`, and an import, so that the module
/// is generic over its host.
const CONT: &str = r#"(module
    (import "env" "h" (func $h (param i32) (result i32)))
    (elem declare func $gen $add)
    (type $ft (func (result i32)))
    (type $ct (cont $ft))
    (type $ft2 (func (param i32 i32) (result i32)))
    (type $ct2 (cont $ft2))
    (type $ft1 (func (param i32) (result i32)))
    (type $ct1 (cont $ft1))
    (tag $yield (param i32))
    (func $gen (result i32)
      (suspend $yield (call $h (i32.const 1)))
      (call $sub))
    (func $sub (result i32)
      (suspend $yield (i32.const 7))
      i32.const 100)
    (func $add (param i32 i32) (result i32) (i32.add (local.get 0) (local.get 1)))
    (func (export "run") (result i32)
      (local $acc i32) (local $k (ref null $ct))
      (local.set $k (cont.new $ct (ref.func $gen)))
      (loop $again
        (block $on_yield (result i32 (ref $ct))
          (resume $ct (on $yield $on_yield) (local.get $k))
          local.get $acc i32.add return)
        local.set $k
        local.get $acc i32.add local.set $acc
        br $again)
      unreachable)
    (func (export "bound") (result i32)
      (resume $ct1 (i32.const 20)
        (cont.bind $ct2 $ct1 (i32.const 10) (cont.new $ct2 (ref.func $add))))))"#;

/// A `switch` between two continuations and back.
const SWITCH: &str = r#"(module
    (elem declare func $b $a)
    (type $ht (func (result i32)))
    (tag $t (type $ht))
    (type $fa (func (result i32)))
    (type $ca (cont $fa))
    (rec
      (type $fb (func (param i32) (param (ref $ca2)) (result i32)))
      (type $cb (cont $fb))
      (type $fa2 (func (param i32) (param (ref $cb)) (result i32)))
      (type $ca2 (cont $fa2)))
    (func $a (type $fa)
      i32.const 10
      ref.func $b cont.new $cb
      switch $cb $t
      drop
      i32.const 100 i32.add)
    (func $b (type $fb)
      local.get 0
      i32.const 2
      i32.add
      local.get 1
      switch $ca2 $t
      drop)
    (func (export "run") (type $fa)
      ref.func $a cont.new $ca
      resume $ca (on $t switch)))"#;

#[test]
fn continuations_survive_the_split() {
    let source = transpile(CONT, &options());
    // `cont_new`, `cont_step` and `cont_next` are also the host's to call: `cont_new` stays a method of
    // `Instance`, `cont_step` is one through `Api`
    let main = r#"struct H;
impl Imports for H { fn import0(&mut self, x: i32) -> i32 { x + 100 } }
fn main() {
    let mut m = Instance::new(H);
    println!("{} {}", m.run(), m.bound());
    let mut k = m.cont_new(1);
    for _ in 0..3 {
        match m.cont_step(k, &[]) {
            StepResult::Suspend { payload, .. } => {
                println!("suspend {}", payload[0]);
                k = m.cont_next(k);
            }
            StepResult::Return(v) => println!("return {}", v[0]),
            StepResult::Switch { .. } => println!("switch"),
        }
    }
}"#;
    let want = unsplit("split_cont_plain", &source, main);
    assert_eq!(want, "208 30\nsuspend 101\nsuspend 7\nreturn 100\n");
    for parts in [1, 3] {
        let got = run_split(&format!("split_cont_{parts}"), &source, parts, main);
        assert_eq!(got, want, "{parts} parts");
    }
}

#[test]
fn switching_continuations_survive_the_split() {
    let opts = options().with_typed_traps(true).with_fuel(true);
    let source = transpile(SWITCH, &opts);
    let main =
        r#"fn main() { let mut m = Instance::new(); m.set_fuel(100); println!("{}", m.run()); }"#;
    let want = unsplit("split_switch_plain", &source, main);
    assert_eq!(want, "112\n");
    assert_eq!(run_split("split_switch", &source, 2, main), want);
}

/// A step function prints the braces of its loops at column 0, where the function's own closing
/// brace is.
const CONT_LOOP: &str = r#"(module
    (elem declare func $gen)
    (type $ft (func (result i32)))
    (type $ct (cont $ft))
    (tag $yield (param i32))
    (func $gen (result i32) (local $i i32)
      (suspend $yield (i32.const 42))
      (loop $outer
        (loop $inner
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $inner (i32.rem_u (local.get $i) (i32.const 4))))
        (br_if $outer (i32.lt_u (local.get $i) (i32.const 12))))
      local.get $i)
    (func (export "run") (result i32)
      (local $k (ref null $ct)) (local $first i32)
      (local.set $k (cont.new $ct (ref.func $gen)))
      (block $on_yield (result i32 (ref $ct))
        (resume $ct (on $yield $on_yield) (local.get $k))
        unreachable)
      local.set $k
      local.set $first
      (i32.add (local.get $first) (resume $ct (local.get $k)))))"#;

#[test]
fn a_step_function_with_loops_is_not_cut_at_a_brace_of_its_body() {
    let source = transpile(CONT_LOOP, &options());
    let main = r#"fn main() { let mut m = Instance::new(); println!("{}", m.run()); }"#;
    let want = unsplit("split_cont_loop_plain", &source, main);
    assert_eq!(want, "54\n");
    assert_eq!(run_split("split_cont_loop", &source, 2, main), want);
}

/// The lines of attributes above the definition of `name` in the part that holds it.
fn attributes_of<'a>(crates: &'a [wasm2rs::CrateSource], name: &str) -> Vec<&'a str> {
    let def = format!("pub fn {name}<");
    let lines: Vec<&str> = crates
        .iter()
        .map(|c| c.source.lines().collect::<Vec<_>>())
        .find(|lines| lines.iter().any(|l| l.starts_with(&def)))
        .unwrap_or_else(|| panic!("no part defines {name}"));
    lines
        .split(|l| l.starts_with(&def))
        .next()
        .and_then(|above| above.rsplit(|l| !l.starts_with("#[")).next())
        .unwrap_or_default()
        .to_vec()
}

#[test]
fn the_parts_keep_the_cold_attributes_of_hot_funcs() {
    // `f` (func2) and its callee `func0` are hot, `func1` and the dispatch of `func3` are not
    let wat = format!(
        r#"(module (global $g (mut i32) (i32.const 0))
            (func $set (global.set $g (i32.const 1)))
            (func $add (global.set $g (i32.add (global.get $g) (i32.const 1))))
            (func (export "f") (result i32) (call $set) (call $add) (global.get $g))
            (func (export "s") (param $sel i32) (result i32) (local $r i32)
              {}(local.get $r)))"#,
        crate::split_dispatch::switch_body(45)
    );
    let opts = options()
        .with_split_dispatch(8)
        .with_hot_funcs(Some(vec![0, 2]));
    let source = transpile(&wat, &opts);
    let crates = wasm2rs::split_crates(&source, 2).expect("split");
    for (name, cold) in [
        ("func0", false),
        ("func1", true),
        ("func2", false),
        ("func3", true),
        ("func3_part0", true),
    ] {
        assert_eq!(attributes_of(&crates, name).contains(&COLD), cold, "{name}");
    }
    let main = r#"fn main() { let mut m = Instance::new(); println!("{} {}", m.f(), m.s(3)); }"#;
    let want = unsplit("split_cold_plain", &source, main);
    let flags = [
        "--cfg",
        "wasm2rs_cold_opt",
        "-Zcrate-attr=feature(optimize_attribute)",
    ];
    assert_eq!(run_split_with("split_cold", &source, 2, main, &flags), want);
}

#[test]
fn a_wasi_threads_module_splits_too() {
    // A `thread-spawn` called directly and through the table; `wasi_thread_start` calls a function
    // and the host.
    let wat = r#"(module
        (import "env" "memory" (memory 1 1 shared))
        (import "wasi" "thread-spawn" (func $spawn (param i32) (result i32)))
        (import "env" "h" (func $h (param i32) (result i32)))
        (type $t (func (param i32) (result i32)))
        (table 1 funcref)
        (elem (i32.const 0) $spawn)
        (func $add (param i32)
          (drop (i32.atomic.rmw.add (i32.const 0) (call $h (local.get 0))))
          (drop (i32.atomic.rmw.add (i32.const 4) (i32.const 1)))
          (drop (memory.atomic.notify (i32.const 4) (i32.const 1))))
        (func (export "wasi_thread_start") (param i32 i32) (call $add (local.get 1)))
        ;; until both threads are counted or a wait times out: a notify can come late, after the
        ;; next wait has started
        (func $wait (local $n i32)
          (loop $again
            (local.set $n (i32.atomic.load (i32.const 4)))
            (if (i32.lt_u (local.get $n) (i32.const 2))
              (then (br_if $again (i32.ne (i32.const 2)
                (memory.atomic.wait32 (i32.const 4) (local.get $n) (i64.const 5000000000))))))))
        (func (export "run") (result i32)
          (drop (call $spawn (i32.const 20)))
          (drop (call_indirect (type $t) (i32.const 22) (i32.const 0)))
          (call $wait)
          (i32.atomic.load (i32.const 0))))"#;
    let opts = options().with_fuel(true).with_epoch(true);
    let source = transpile(wat, &opts);
    let main = r#"#[derive(Clone)]
struct H;
impl Imports for H { fn import1(&mut self, x: i32) -> i32 { x } }
fn main() {
    let mut m = Instance::new(SharedMemory::new(65536), H);
    m.set_fuel(1_000_000);
    m.set_epoch_deadline(1_000);
    println!("{}", m.run());
}"#;
    let want = unsplit("split_threads_plain", &source, main);
    assert_eq!(want, "42\n");
    assert_eq!(run_split("split_threads", &source, 2, main), want);
}

#[test]
fn an_emscripten_pthread_module_splits_too() {
    // Emscripten's `pthread_create`, whose thread runs the exported start-up functions and the
    // start routine from the table.
    let wat = r#"(module
        (import "env" "memory" (memory 1 1 shared))
        (import "env" "__pthread_create_js" (func $create (param i32 i32 i32 i32) (result i32)))
        (global $sp (mut i32) (i32.const 1000))
        (table 2 funcref)
        (elem (i32.const 1) $start)
        (func (export "_emscripten_thread_init") (param i32 i32 i32 i32 i32 i32)
          (i32.atomic.store (i32.const 0) (local.get 0)))
        (func (export "_emscripten_tls_init") (result i32) i32.const 0)
        (func (export "emscripten_stack_set_limits") (param i32 i32))
        (func (export "_emscripten_stack_restore") (param i32) (global.set $sp (local.get 0)))
        (func $start (param i32) (result i32)
          (i32.atomic.store (i32.const 8) (i32.add (local.get 0) (i32.const 1)))
          i32.const 0)
        (func (export "_emscripten_thread_exit") (param i32)
          (i32.atomic.store (i32.const 12) (i32.const 1))
          (drop (memory.atomic.notify (i32.const 12) (i32.const 1))))
        (func (export "run") (result i32)
          (drop (call $create (i32.const 100) (i32.const 0) (i32.const 1) (i32.const 41)))
          (drop (memory.atomic.wait32 (i32.const 12) (i32.const 0) (i64.const 5000000000)))
          (i32.add (i32.atomic.load (i32.const 8)) (i32.atomic.load (i32.const 0)))))"#;
    let source = transpile(wat, &options());
    let main = r#"fn main() { let mut m = Instance::new(SharedMemory::new(65536)); println!("{}", m.run()); }"#;
    let want = unsplit("split_pthread_plain", &source, main);
    assert_eq!(want, "142\n");
    assert_eq!(run_split("split_pthread", &source, 2, main), want);
}

#[test]
fn an_emscripten_main_thread_module_splits_too() {
    // Emscripten's main-thread set-up, an import that calls the exported start-up functions.
    let wat = r#"(module
        (import "env" "memory" (memory 1 1 shared))
        (import "env" "_emscripten_init_main_thread_js" (func $init (param i32)))
        (func (export "_emscripten_thread_init") (param i32 i32 i32 i32 i32 i32)
          (i32.atomic.store (i32.const 0) (local.get 0)))
        (func (export "_emscripten_tls_init") (result i32)
          (i32.atomic.store (i32.const 4) (i32.const 7))
          i32.const 0)
        (func (export "_emscripten_thread_exit") (param i32))
        (func (export "run") (result i32)
          (call $init (i32.const 35))
          (i32.add (i32.atomic.load (i32.const 0)) (i32.atomic.load (i32.const 4)))))"#;
    let source = transpile(wat, &options());
    let main = r#"fn main() { let mut m = Instance::new(SharedMemory::new(65536)); println!("{}", m.run()); }"#;
    let want = unsplit("split_main_thread_plain", &source, main);
    assert_eq!(want, "42\n");
    assert_eq!(run_split("split_main_thread", &source, 2, main), want);
}

#[test]
fn a_module_that_only_resumes_a_null_continuation_splits_too() {
    // no body, so `cont_step` calls no function and stays in the core
    let source = transpile(
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (memory 1)
            (func (export "run") (resume $ct (ref.null $ct))))"#,
        &options(),
    );
    let main = r#"fn main() {
    let mut m = Instance::new();
    assert_eq!(wasm2rs_catch(|| m.run()), Err(Wasm2RsError::Trap(Wasm2RsTrap::NullReference)));
}"#;
    unsplit("split_cont_none_plain", &source, main);
    run_split("split_cont_none", &source, 2, main);
}
