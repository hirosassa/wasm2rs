//! Tests for the opt-in `TranspileOptions::fuel` instruction budget.
//!
//! Every loop iteration and the entry of every defined function with a loop or a call consumes one unit from a
//! `u64` on the `Instance`; running out raises the `OutOfFuel` trap. The option is
//! off by default, so the plain output must not mention fuel at all.

use std::process::Command;
use wasm2rs::TranspileOptions;

use crate::common;

const MODULE: &str = r#"(module
    (func (export "spin") (loop $l (br $l)))
    (func $down (export "down") (param i32) (result i32)
      local.get 0
      i32.eqz
      if (result i32)
        i32.const 7
      else
        local.get 0
        i32.const 1
        i32.sub
        call $down
      end)
    (func (export "runaway") (call 2))
    (func (export "sum") (param i32) (result i32) (local i32)
      (loop $l
        (local.set 1 (i32.add (local.get 1) (local.get 0)))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br_if $l (local.get 0)))
      local.get 1))"#;

fn transpile(wat: &str, fuel: bool, typed: bool) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default()
            .with_fuel(fuel)
            .with_typed_traps(typed)
            .with_named_exports(true),
    )
    .expect("transpile ok")
}

#[test]
fn fuel_is_off_by_default_and_leaves_no_trace() {
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let plain = wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default().with_named_exports(true),
    )
    .expect("transpile ok");
    assert_eq!(plain, transpile(MODULE, false, true));
    assert!(!plain.contains("fuel"), "fuel leaked into plain output");
}

/// Runs `main_body` against the transpiled module, once with string traps and once
/// with typed traps; `/*EXPECT*/` is replaced by the `expect_out_of_fuel` helper.
fn run(name: &str, wat: &str, main_body: &str) {
    for typed in [false, true] {
        let payload = if typed {
            "if let Some(t) = payload.downcast_ref::<Wasm2RsTrap>() {
        assert_eq!(*t, Wasm2RsTrap::OutOfFuel);
        return;
    }"
        } else {
            ""
        };
        let helper = format!(
            r#"
#[allow(dead_code)]
fn expect_out_of_fuel<R>(f: impl FnOnce() -> R) {{
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {{}}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    let payload = match r {{ Err(p) => p, Ok(_) => panic!("expected out of fuel") }};
    {payload}
    let msg = payload.downcast_ref::<&str>().map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_default();
    assert!(msg.contains("all fuel consumed"), "unexpected trap: {{msg}}");
}}
"#
        );
        let generated = transpile(wat, true, typed);
        let program = format!("{generated}\n{helper}\nfn main() {{\n{main_body}\n}}\n");
        let bin = common::build(&format!("{name}_typed_{typed}"), &program);
        let status = Command::new(&bin).status().expect("run generated binary");
        assert!(status.success(), "{name} (typed_traps: {typed}) failed");
    }
}

#[test]
fn an_infinite_loop_traps_instead_of_hanging() {
    run(
        "fuel_spin",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(1000);
         expect_out_of_fuel(|| m.spin());
         assert_eq!(m.fuel(), 0);",
    );
}

#[test]
fn unbounded_recursion_traps() {
    run(
        "fuel_recursion",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(100_000);
         expect_out_of_fuel(|| m.runaway());",
    );
}

#[test]
fn a_sufficient_budget_runs_to_completion_and_is_readable() {
    run(
        "fuel_budget",
        MODULE,
        "let mut m = Instance::new();
         m.set_fuel(100);
         // The entry of `down` plus one call per level: 4 calls for `down(3)`.
         assert_eq!(m.down(3), 7);
         assert_eq!(m.fuel(), 96);
         // 10 iterations plus the function entry.
         m.set_fuel(11);
         assert_eq!(m.sum(10), 55);
         assert_eq!(m.fuel(), 0);",
    );
}

#[test]
fn refilling_resumes_a_fresh_call_and_add_saturates() {
    run(
        "fuel_refill",
        MODULE,
        "let mut m = Instance::new();
         assert_eq!(m.fuel(), u64::MAX);
         m.set_fuel(5);
         expect_out_of_fuel(|| m.sum(1_000));
         m.set_fuel(0);
         m.add_fuel(100);
         assert_eq!(m.sum(10), 55);
         m.set_fuel(u64::MAX - 1);
         m.add_fuel(10);
         assert_eq!(m.fuel(), u64::MAX);",
    );
}

const SPAWN_MODULE: &str = r#"(module
    (import "env" "memory" (memory 1 1 shared))
    (import "wasi" "thread-spawn" (func $spawn (param i32) (result i32)))
    (func (export "wasi_thread_start") (param i32 i32)
      i32.const 0
      i32.const 1
      i32.atomic.store
      i32.const 0
      i32.const 1
      memory.atomic.notify
      drop)
    (func (export "run") (result i32)
      i32.const 0
      call $spawn
      drop
      i32.const 0
      i32.const 0
      i64.const 5000000000
      memory.atomic.wait32))"#;

fn spawn_program(wat: &str, main_body: &str) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default()
            .with_fuel(true)
            .with_named_exports(true),
    )
    .expect("transpile ok");
    format!("{generated}\nfn main() {{\n{main_body}\n}}\n")
}

#[test]
fn a_spawned_thread_takes_half_of_the_parents_budget_instead_of_a_copy() {
    // `run` charges 1 on entry (999 left), then the child takes 999 / 2 = 499 and the
    // parent keeps 500: the total never exceeds what the host granted.
    let program = spawn_program(
        SPAWN_MODULE,
        "let mut m = Instance::new(SharedMemory::new(65536));
         m.set_fuel(1000);
         m.run();
         assert_eq!(m.fuel(), 500);",
    );
    let bin = common::build("fuel_spawn_split", &program);
    assert!(Command::new(&bin).status().expect("run").success());
}

#[test]
fn a_spinning_child_runs_out_of_its_share_and_ends_the_process() {
    let wat = SPAWN_MODULE.replace(
        "i32.const 0\n      i32.const 1\n      i32.atomic.store",
        "(loop $l (br $l))\n      i32.const 0\n      i32.const 1\n      i32.atomic.store",
    );
    let program = spawn_program(
        &wat,
        "let mut m = Instance::new(SharedMemory::new(65536));
         m.set_fuel(10_000);
         m.run();",
    );
    let bin = common::build("fuel_spawn_spin", &program);
    let out = Command::new(&bin).output().expect("run");
    assert_eq!(out.status.code(), Some(134), "child must trap, not hang");
    assert!(String::from_utf8_lossy(&out.stderr).contains("all fuel consumed"));
}

#[test]
fn an_export_named_like_the_fuel_api_is_renamed_only_with_fuel() {
    let wat = r#"(module (func (export "fuel") (result i32) i32.const 5))"#;
    let wasm = wat::parse_str(wat).expect("valid wat");
    let opts = TranspileOptions::default().with_named_exports(true);
    let plain = wasm2rs::transpile_with_options(&wasm, &opts).expect("transpile ok");
    assert!(plain.contains("pub fn fuel("));
    let fueled = wasm2rs::transpile_with_options(&wasm, &opts.clone().with_fuel(true)).expect("ok");
    assert!(
        fueled.contains("pub fn fuel_(&mut self) -> i32"),
        "{fueled}"
    );
    let program = format!(
        "{fueled}\nfn main() {{ let mut m = Instance::new(); m.set_fuel(10); \
         assert_eq!(m.fuel_(), 5); assert_eq!(m.fuel(), 10); }}"
    );
    let bin = common::build("fuel_renamed_export", &program);
    assert!(Command::new(&bin).status().expect("run").success());
}

#[test]
fn a_loop_in_a_flattened_function_is_still_charged() {
    // `split_dispatch(1)` forces the state-machine / part-function layout.
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let generated = wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default()
            .with_fuel(true)
            .with_named_exports(true)
            .with_split_dispatch(1),
    )
    .expect("transpile ok");
    let program = format!(
        "{generated}\nfn main() {{ let mut m = Instance::new(); m.set_fuel(1000); \
         let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.spin())); \
         assert!(r.is_err()); assert_eq!(m.fuel(), 0); \
         m.set_fuel(11); assert_eq!(m.sum(10), 55); }}"
    );
    let bin = common::build("fuel_split_dispatch", &program);
    assert!(Command::new(&bin).status().expect("run").success());
}

const CONT_MODULE: &str = r#"(module
        (elem declare func $g)
        (type $ft (func (result i32)))
        (type $ct (cont $ft))
        (func $g (result i32) i32.const 7)
        (func (export "once") (result i32)
          ref.func $g cont.new $ct resume $ct)
        (tag $y (param i32))
        (func $gen (result i32)
          i32.const 1 suspend $y
          (loop $l (br $l))
          i32.const 0)
        (elem declare func $gen)
        (func (export "spin") (result i32) (local $k (ref null $ct))
          ref.func $gen cont.new $ct local.set $k
          (block $on (result i32 (ref $ct))
            local.get $k resume $ct (on $y $on)
            return)
          local.set $k
          drop
          local.get $k resume $ct))"#;

#[test]
fn a_module_with_continuations_is_metered() {
    run(
        "fuel_continuations",
        CONT_MODULE,
        "let mut m = Instance::new();
         // `once` is charged on entry (it has a `resume`), and each `cont_step` is
         // charged once more: 2 units for a continuation that returns at once.
         m.set_fuel(2);
         assert_eq!(m.once(), 7);
         assert_eq!(m.fuel(), 0);
         m.set_fuel(1);
         expect_out_of_fuel(|| m.once());
         assert_eq!(m.fuel(), 0);
         // A loop inside a resumed step function is charged like any other.
         m.set_fuel(1000);
         expect_out_of_fuel(|| m.spin());
         assert_eq!(m.fuel(), 0);",
    );
}

#[test]
fn switching_and_suspending_inside_a_loop_run_under_a_budget() {
    // The two shapes whose control flow bypasses a function entry: a `switch` driven by
    // the `'drive` trampoline, and a `suspend` inside a loop (the `pc` state machine).
    let switch = r#"(module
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
          local.get 0 i32.const 2 i32.add
          local.get 1
          switch $ca2 $t
          drop)
        (func (export "run") (type $fa)
          ref.func $a cont.new $ca
          resume $ca (on $t switch)))"#;
    let generator = r#"(module
        (elem declare func $gen)
        (type $ft (func (result i32)))
        (type $ct (cont $ft))
        (tag $yield (param i32))
        (func $gen (result i32)
          (local $i i32)
          (loop $l
            local.get $i i32.const 1 i32.add local.set $i
            local.get $i suspend $yield
            local.get $i i32.const 3 i32.lt_s br_if $l)
          i32.const 99)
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
    let body = |expected: i32| {
        format!(
            "let mut m = Instance::new();
             m.set_fuel(1000);
             assert_eq!(m.run(), {expected});
             let spent = 1000 - m.fuel();
             assert!(spent > 0 && spent < 100, \"spent {{spent}}\");
             // A budget below what the run needs traps instead of finishing.
             m.set_fuel(1);
             expect_out_of_fuel(|| m.run());"
        )
    };
    run("fuel_cont_switch", switch, &body(112));
    run("fuel_cont_generator", generator, &body(105));
}

/// `leaf` has no call and no loop, so its entry is not charged: it always terminates
/// in a number of steps bounded by its size, and whoever calls it is charged anyway.
const LEAF_MODULE: &str = r#"(module
    (type $t (func (param i32) (result i32)))
    (table funcref (elem $leaf))
    (func $leaf (export "leaf") (param i32) (result i32)
      (i32.add (local.get 0) (i32.const 1)))
    (func (export "once") (param i32) (result i32)
      (call $leaf (local.get 0)))
    (func (export "indirect") (param i32) (result i32)
      (call_indirect (type $t) (local.get 0) (i32.const 0)))
    (func $tail (export "tail") (param i32) (result i32)
      (return_call $leaf (local.get 0)))
    (func (export "repeat") (param i32) (result i32) (local i32)
      (loop $l
        (local.set 1 (call $leaf (local.get 1)))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br_if $l (local.get 0)))
      local.get 1))"#;

#[test]
fn a_call_free_loop_free_function_has_no_entry_charge() {
    let generated = transpile(LEAF_MODULE, true, false);
    // once, indirect, tail, repeat (entry), repeat (loop header); `leaf` has none.
    assert_eq!(generated.matches("self.fuel -= 1;").count(), 5);
}

#[test]
fn skipping_leaf_entries_keeps_every_other_call_and_iteration_charged() {
    run(
        "fuel_leaf",
        LEAF_MODULE,
        "let mut m = Instance::new();
         // A leaf is free, so it runs even on an empty budget.
         m.set_fuel(0);
         assert_eq!(m.leaf(1), 2);
         assert_eq!(m.fuel(), 0);
         // A caller pays for its own entry and for nothing the leaf does.
         m.set_fuel(10);
         assert_eq!(m.once(1), 2);
         assert_eq!(m.fuel(), 9);
         assert_eq!(m.indirect(1), 2);
         assert_eq!(m.fuel(), 8);
         assert_eq!(m.tail(1), 2);
         assert_eq!(m.fuel(), 7);
         // Entry plus one unit per iteration; the leaf called each time is free.
         m.set_fuel(6);
         assert_eq!(m.repeat(5), 5);
         assert_eq!(m.fuel(), 0);
         // The budget still bounds a caller that loops over a leaf.
         m.set_fuel(100);
         expect_out_of_fuel(|| m.repeat(1_000_000));
         assert_eq!(m.fuel(), 0);",
    );
}

/// A generator parked in a global between calls: `start` runs it to its first yield,
/// `next` resumes it (yielding 1, then 2, then returning 3).
const CONT_PARKED: &str = r#"(module
    (elem declare func $gen)
    (type $ft (func (result i32)))
    (type $ct (cont $ft))
    (tag $y (param i32))
    (global $k (mut (ref null $ct)) (ref.null $ct))
    (func $gen (result i32)
      i32.const 1 suspend $y
      i32.const 2 suspend $y
      i32.const 3)
    (func $step (result i32)
      (block $on (result i32 (ref $ct))
        global.get $k resume $ct (on $y $on)
        return)
      global.set $k)
    (func (export "start") (result i32)
      ref.func $gen cont.new $ct global.set $k
      call $step)
    (func (export "next") (result i32) call $step))"#;

#[test]
fn a_trap_at_the_resume_entry_leaves_the_continuation_resumable_after_a_refuel() {
    run(
        "fuel_cont_refuel",
        CONT_PARKED,
        "let mut m = Instance::new();
         assert_eq!(m.start(), 1);
         // `next` and `$step` pay one unit each on entry; the continuation's step is the
         // third, so a budget of 2 runs dry exactly there.
         m.set_fuel(3);
         assert_eq!(m.next(), 2);
         assert_eq!(m.fuel(), 0);
         m.set_fuel(2);
         expect_out_of_fuel(|| m.next());
         m.add_fuel(10);
         assert_eq!(m.next(), 3);",
    );
}
