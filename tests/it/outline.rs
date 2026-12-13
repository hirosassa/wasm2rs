//! `TranspileOptions::outline` (#499): a long run of sibling statements of a huge function body
//! is moved into an immediately-called closure, so `rustc` borrow-checks several small bodies
//! instead of one with a quadratic locals-by-blocks state. Without the option the output is what
//! it always was; with it the program computes the same.

use std::process::Command;

use wasm2rs::TranspileOptions;

use crate::common;
use crate::split_dispatch::switch_body;

/// Marks a closure the pass inserted (`unwrap_or_else(|| …)` is not a statement-level one).
const CLOSURE: &str = " = (|| ";

fn transpile(wat: &str, opts: &TranspileOptions) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, opts).expect("transpile ok")
}

/// `f(sel)`: `n` straight-line statements over a mutable global.
fn straight_line(n: usize) -> String {
    let mut body = String::new();
    for k in 0..n {
        body.push_str(&format!(
            "(global.set $g (i32.add (global.get $g) (i32.const {k})))\n"
        ));
    }
    format!(
        "(module (global $g (mut i32) (i32.const 0))\n\
         (func (export \"f\") (param $sel i32) (result i32)\n{body}(global.get $g)))"
    )
}

/// `wat` with a self call guarded by `$sel` before the result: fuel and epoch checkpoints skip a
/// function that has neither a call nor a loop, so a test of the checkpoint needs one. The
/// checkpoint sits in the guarded arm, so `f(0)` runs free and `f(1)` pays once (the inner
/// `f(0)` is free).
fn with_dead_self_call(wat: &str) -> String {
    let out = wat.replace(
        "(global.get $g)))",
        "(if (local.get $sel) (then (drop (call 0 (i32.const 0)))))\n(global.get $g)))",
    );
    assert_ne!(out, wat, "pattern to insert the call before not found");
    out
}

/// `f(sel)`: `sections` blocks of control flow whose exits cross the chunk boundaries: a branch
/// out of the section, a `br_table` to the section and to an outer block, a branch two levels
/// out, an early `return`, and a loop with a back edge. Locals and the global carry state from
/// one section to the next.
fn escaping(sections: usize) -> String {
    let mut body = String::from("(block $outer\n");
    for k in 0..sections {
        body.push_str(&format!(
            "(block $s{k}
               (block $t{k}
                 (br_if $s{k} (i32.eq (local.get $sel) (i32.const {k})))
                 (local.set $a (i32.add (local.get $a) (i32.const {k})))
                 (br_if $t{k} (i32.gt_u (local.get $a) (i32.const 1000)))
                 (local.set $b (i32.xor (local.get $b) (local.get $a)))
                 (br_if $outer (i32.eq (local.get $sel) (i32.const {})))
                 (br_table $t{k} $s{k} $outer $t{k} (i32.and (local.get $b) (i32.const 3))))
               (if (i32.eq (local.get $sel) (i32.const {}))
                 (then (return (i32.add (local.get $a) (global.get $g)))))
               (local.set $i (i32.const 3))
               (loop $l{k}
                 (global.set $g (i32.add (global.get $g) (local.get $i)))
                 (local.set $i (i32.sub (local.get $i) (i32.const 1)))
                 (br_if $l{k} (local.get $i)))
               (local.set $b (i32.add (local.get $b) (i32.const 1))))\n",
            k + 200,
            k + 100
        ));
    }
    body.push_str(")\n");
    format!(
        "(module (global $g (mut i32) (i32.const 0))\n\
         (func (export \"f\") (param $sel i32) (result i32) (local $a i32) (local $b i32) (local $i i32)\n\
         {body}(i32.add (local.get $a) (i32.mul (local.get $b) (i32.const 3)))))"
    )
}

/// Builds `generated` plus a `main` that prints `f(sel)` and the global for each selector, and
/// returns what it prints.
fn run_outputs(name: &str, generated: &str, sels: std::ops::Range<i32>) -> String {
    let program = format!(
        "{generated}\nfn main() {{\n    for sel in {}..{} {{\n        let mut i = Instance::new();\n        \
         let r = i.func0(sel);\n        println!(\"{{sel}} {{r}}\");\n    }}\n}}\n",
        sels.start, sels.end
    );
    let bin = common::build(name, &program);
    let out = Command::new(bin).output().expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8")
}

#[test]
fn without_the_option_nothing_is_outlined() {
    let wat = straight_line(300);
    let plain = transpile(&wat, &TranspileOptions::default());
    assert!(!plain.contains(CLOSURE), "closure leaked into plain output");
    assert_eq!(
        plain,
        transpile(&wat, &TranspileOptions::default().with_outline(0))
    );
}

#[test]
fn a_long_straight_run_becomes_several_closures_and_computes_the_same() {
    let wat = straight_line(300);
    let out = transpile(&wat, &TranspileOptions::default().with_outline(40));
    let closures = out.matches(CLOSURE).count();
    assert!((6..=12).contains(&closures), "{closures} closures:\n{out}");
    let plain = transpile(&wat, &TranspileOptions::default());
    assert_eq!(
        run_outputs("outline_straight_on", &out, 0..3),
        run_outputs("outline_straight_off", &plain, 0..3)
    );
}

#[test]
fn a_body_below_the_threshold_is_left_alone() {
    let wat = straight_line(10);
    assert_eq!(
        transpile(&wat, &TranspileOptions::default().with_outline(400)),
        transpile(&wat, &TranspileOptions::default())
    );
}

/// Branches out of a chunk (to a block, a loop, through `br_table`, two levels out) and `return`
/// take the same path as in the nested form.
#[test]
fn branches_and_returns_out_of_a_chunk_behave_the_same() {
    let wat = escaping(30);
    let on = transpile(&wat, &TranspileOptions::default().with_outline(30));
    assert!(on.matches(CLOSURE).count() >= 4, "{on}");
    // a branch out (`Ok(code)`), a `br_table` arm that leaves, and a `return` through `Err`
    for needle in ["Ok(1) => break", "=> return Ok(", "Err(__r) => return __r,"] {
        assert!(on.contains(needle), "no `{needle}`:\n{on}");
    }
    let off = transpile(&wat, &TranspileOptions::default());
    // selectors hit: no exit (-5..0 and 30..99), each section's early exit, the return and the
    // outer-branch selectors
    let sels = -5..260;
    assert_eq!(
        run_outputs("outline_escape_on", &on, sels.clone()),
        run_outputs("outline_escape_off", &off, sels)
    );
}

#[test]
fn a_br_table_switch_with_many_exits_behaves_the_same() {
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0)) (func (export \"f\") (param $sel i32) (result i32) (local $r i32)\n{}(local.get $r)))",
        switch_body(25)
    );
    let on = transpile(&wat, &TranspileOptions::default().with_outline(10));
    let off = transpile(&wat, &TranspileOptions::default());
    assert_eq!(
        run_outputs("outline_switch_on", &on, -2..40),
        run_outputs("outline_switch_off", &off, -2..40)
    );
}

#[test]
fn fuel_is_charged_once_per_taken_arm_with_or_without_outlining() {
    let wat = with_dead_self_call(&straight_line(300));
    let base = TranspileOptions::default()
        .with_fuel(true)
        .with_named_exports(true);
    let run = |name: &str, opts: &TranspileOptions| {
        let generated = transpile(&wat, opts);
        let program = format!(
            "{generated}\nfn main() {{ let mut m = Instance::new(); m.set_fuel(1000); \
             m.f(1); println!(\"{{}}\", m.fuel()); }}"
        );
        let out = Command::new(common::build(name, &program))
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8")
    };
    let off = run("outline_fuel_off", &base);
    let on = run("outline_fuel_on", &base.clone().with_outline(40));
    assert_eq!(on, off);
    assert_eq!(on.trim(), "999");
}

#[test]
fn a_loop_charges_fuel_per_iteration_inside_a_chunk() {
    let wat = escaping(12);
    let base = TranspileOptions::default()
        .with_fuel(true)
        .with_named_exports(true);
    let run = |name: &str, opts: &TranspileOptions| {
        let generated = transpile(&wat, opts);
        let program = format!(
            "{generated}\nfn main() {{ for s in [-1, 3, 5, 100, 205] {{ let mut m = Instance::new(); m.set_fuel(100_000); \
             let r = m.f(s); println!(\"{{s}} {{r}} {{}}\", m.fuel()); }} }}"
        );
        let out = Command::new(common::build(name, &program))
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8")
    };
    assert_eq!(
        run("outline_loopfuel_on", &base.clone().with_outline(20)),
        run("outline_loopfuel_off", &base)
    );
}

#[test]
fn epoch_typed_traps_and_hot_funcs_combine() {
    let wat = with_dead_self_call(&straight_line(300));
    let opts = TranspileOptions::default()
        .with_epoch(true)
        .with_typed_traps(true)
        .with_hot_funcs(Some(vec![]))
        .with_outline(40);
    let out = transpile(&wat, &opts);
    assert!(out.contains(CLOSURE), "{out}");
    // the attribute goes on the function, never on a closure; the epoch check is emitted once (in the guarded arm)
    let lines: Vec<&str> = out.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains("fn func0("))
        .expect("func0");
    assert!(lines[at - 1].contains("optimize(size)"), "{out}");
    assert_eq!(out.matches("self.epoch.load").count(), 1, "{out}");
    let program = format!(
        "{out}\nfn main() {{ let mut i = Instance::new(); assert_eq!(i.func0(0), {}); }}",
        (0..300).sum::<i32>()
    );
    let bin = common::build("outline_combine", &program);
    assert!(Command::new(bin).status().expect("run").success());
}

#[test]
fn a_flattened_split_dispatch_and_a_continuation_module_still_transpile_and_run() {
    let wat = format!(
        "(module (global $g (mut i32) (i32.const 0)) (func (export \"f\") (param $sel i32) (result i32) (local $r i32)\n{}(local.get $r)))",
        switch_body(45)
    );
    let split = TranspileOptions::default().with_split_dispatch(8);
    let on = transpile(&wat, &split.clone().with_outline(10));
    let off = transpile(&wat, &split);
    assert_eq!(
        run_outputs("outline_split_on", &on, -2..50),
        run_outputs("outline_split_off", &off, -2..50)
    );
    let cont = r#"(module
        (type $f (func))
        (type $c (cont $f))
        (func $g)
        (elem declare func $g)
        (func (export "run") (drop (cont.new $c (ref.func $g)))))"#;
    assert_eq!(
        transpile(cont, &TranspileOptions::default().with_outline(1)),
        transpile(cont, &TranspileOptions::default())
    );
}

/// A function `hot_funcs` keeps fully optimized is not outlined: a closure only costs it.
#[test]
fn a_hot_function_is_not_outlined_and_a_cold_one_is() {
    let wat = straight_line(300);
    let opts = TranspileOptions::default().with_outline(40);
    let hot = transpile(&wat, &opts.clone().with_hot_funcs(Some(vec![0])));
    assert!(!hot.contains(CLOSURE), "{hot}");
    assert_eq!(
        hot,
        transpile(
            &wat,
            &TranspileOptions::default().with_hot_funcs(Some(vec![0]))
        )
    );
    let cold = transpile(&wat, &opts.with_hot_funcs(Some(vec![])));
    assert!(cold.contains(CLOSURE), "{cold}");
}

/// A `try` dispatch is several lines that open and close a block between them; a run never
/// splits it, and statements around a `try_table` still run the same.
#[test]
fn statements_around_a_try_table_behave_the_same() {
    let stores = |from: usize| -> String {
        (from..from + 40)
            .map(|k| format!("(global.set $g (i32.add (global.get $g) (i32.const {k})))"))
            .collect()
    };
    let wat = format!(
        "(module (tag $e (param i32)) (global $g (mut i32) (i32.const 0))
           (func (export \"f\") (param $sel i32) (result i32)
             {a}
             (drop (block $h (result i32)
               (try_table (result i32) (catch $e $h)
                 {b}
                 (if (i32.eq (local.get $sel) (i32.const 1)) (then (throw $e (i32.const 7))))
                 {c}
                 (i32.const 0))))
             (global.set $g (i32.add (global.get $g) (i32.const 100)))
             {d}
             (global.get $g)))",
        a = stores(0),
        b = stores(100),
        c = stores(200),
        d = stores(300),
    );
    let on = transpile(&wat, &TranspileOptions::default().with_outline(5));
    assert!(on.contains(CLOSURE), "{on}");
    let off = transpile(&wat, &TranspileOptions::default());
    assert_eq!(
        run_outputs("outline_try_on", &on, 0..3),
        run_outputs("outline_try_off", &off, 0..3)
    );
}
