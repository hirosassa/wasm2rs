//! The continuation handle table must not grow without bound: a handle whose
//! continuation has returned is recycled, while a stale reference to it still
//! traps (it must never alias the continuation that reuses the slot).

use crate::common::{compile_run, expect_trap_with};

const PRELUDE: &str = r#"
    (elem declare func $gen)
    (type $ft (func (result i32)))
    (type $ct (cont $ft))
    (tag $yield (param i32))
    (func $gen (result i32)
      i32.const 1 suspend $yield
      i32.const 2)
"#;

#[test]
fn consumed_continuations_do_not_grow_the_handle_table() {
    // Each iteration creates a continuation, suspends it once and runs it to
    // completion. 50_000 of them must reuse slots rather than push 50_000 table
    // entries. Each takes two generations and a slot is retired after about 1024,
    // so about 100 slots are used.
    let wat = format!(
        r#"(module {PRELUDE}
          (func (export "run") (param $n i32) (result i32)
            (local $k (ref null $ct)) (local $acc i32)
            (loop $again
              (local.set $k (cont.new $ct (ref.func $gen)))
              (block $on_yield (result i32 (ref $ct))
                (resume $ct (on $yield $on_yield) (local.get $k))
                unreachable)
              local.set $k
              drop
              (local.set $acc (i32.add (local.get $acc) (resume $ct (local.get $k))))
              (local.tee $n (i32.sub (local.get $n) (i32.const 1)))
              br_if $again)
            local.get $acc))"#
    );
    compile_run(
        "cont_handles_no_growth",
        &wat,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func1(50_000), 100_000); \
         assert!(inst.conts.len() <= 128, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn a_stale_handle_still_traps_after_its_slot_is_reused() {
    // `$k1` runs to completion, then `$k2` takes over its table slot. Resuming the
    // stale `$k1` must trap as a consumed continuation, not drive `$k2`.
    let wat = format!(
        r#"(module {PRELUDE}
          (func (export "run") (result i32)
            (local $k1 (ref null $ct)) (local $k2 (ref null $ct))
            (local.set $k1 (cont.new $ct (ref.func $gen)))
            (block $y (result i32 (ref $ct))
              (resume $ct (on $yield $y) (local.get $k1))
              unreachable)
            local.set $k1
            drop
            (drop (resume $ct (local.get $k1)))
            (local.set $k2 (cont.new $ct (ref.func $gen)))
            (resume $ct (local.get $k1))))"#
    );
    expect_trap_with(
        "cont_handles_stale_trap",
        &wat,
        "let mut inst = Instance::new(); inst.func1();",
        "consumed continuation",
    );
}

#[test]
fn a_stale_handle_still_traps_after_the_slot_generation_wraps() {
    // Far more occupants than one slot's generations allow must not let the original
    // `$k1` match a live continuation again: a used-up slot is retired.
    let wat = format!(
        r#"(module {PRELUDE}
          (func (export "run") (result i32)
            (local $k1 (ref null $ct)) (local $k (ref null $ct)) (local $n i32)
            (local.set $k1 (cont.new $ct (ref.func $gen)))
            (block $y (result i32 (ref $ct))
              (resume $ct (on $yield $y) (local.get $k1))
              unreachable)
            local.set $k1
            drop
            (drop (resume $ct (local.get $k1)))
            (loop $again
              (local.set $k (cont.new $ct (ref.func $gen)))
              (block $y2 (result i32 (ref $ct))
                (resume $ct (on $yield $y2) (local.get $k))
                unreachable)
              local.set $k
              drop
              (drop (resume $ct (local.get $k)))
              (local.tee $n (i32.add (local.get $n) (i32.const 1)))
              i32.const 4096 i32.lt_s
              br_if $again)
            (local.set $k (cont.new $ct (ref.func $gen)))
            (resume $ct (local.get $k1))))"#
    );
    expect_trap_with(
        "cont_handles_epoch_wrap",
        &wat,
        "let mut inst = Instance::new(); inst.func1();",
        "consumed continuation",
    );
}

#[test]
fn an_exception_leaving_a_step_does_not_grow_the_handle_table() {
    // The guest itself catches the exception around `resume`, so no host is
    // involved. Each of the 50_000 continuations is dead once it has thrown.
    compile_run(
        "cont_handles_throw",
        r#"(module
          (elem declare func $boom)
          (type $ft (func (result i32)))
          (type $ct (cont $ft))
          (tag $oops)
          (func $boom (result i32) throw $oops)
          (func (export "run") (param $n i32) (result i32)
            (local $acc i32)
            (loop $again
              (block $caught
                (try_table (catch $oops $caught)
                  (drop (resume $ct (cont.new $ct (ref.func $boom))))))
              (local.set $acc (i32.add (local.get $acc) (i32.const 1)))
              (local.tee $n (i32.sub (local.get $n) (i32.const 1)))
              br_if $again)
            local.get $acc))"#,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func1(50_000), 50_000); \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn a_host_caught_trap_does_not_grow_the_handle_table() {
    // An embedder catches the trap and keeps using the instance.
    compile_run(
        "cont_handles_trap",
        r#"(module
          (elem declare func $boom)
          (type $ft (func (result i32)))
          (type $ct (cont $ft))
          (func $boom (result i32) i32.const 1 i32.const 0 i32.div_u)
          (func (export "run") (result i32)
            (resume $ct (cont.new $ct (ref.func $boom)))))"#,
        "let mut inst = Instance::new(); \
         for _ in 0..1_000 { \
             let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inst.func1())); \
             assert!(r.is_err()); \
         } \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn an_unhandled_suspend_does_not_grow_the_handle_table() {
    // No `on` clause takes the tag, so the `resume` traps with the continuation
    // parked, and nothing holds a reference to it.
    compile_run(
        "cont_handles_unhandled_suspend",
        r#"(module
          (elem declare func $gen)
          (type $ft (func))
          (type $ct (cont $ft))
          (tag $y)
          (func $gen suspend $y)
          (func (export "run") (resume $ct (cont.new $ct (ref.func $gen)))))"#,
        "let mut inst = Instance::new(); \
         for _ in 0..1_000 { \
             let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inst.func1())); \
             assert!(r.is_err()); \
         } \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn an_unhandled_switch_does_not_grow_the_handle_table() {
    // The `resume` has no `(on $t switch)` clause. `$b` is created and returns on
    // no path, so it stays allocated; only the switcher's slot can be recycled.
    compile_run(
        "cont_handles_unhandled_switch",
        r#"(module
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
          (global $target (mut (ref null $cb)) (ref.null $cb))
          (func $a (type $fa)
            i32.const 10
            global.get $target
            switch $cb $t
            drop)
          (func $b (type $fb)
            local.get 0)
          (func (export "init")
            ref.func $b cont.new $cb
            global.set $target)
          (func (export "run") (type $fa)
            ref.func $a cont.new $ca
            resume $ca))"#,
        "let mut inst = Instance::new(); inst.func2(); \
         for _ in 0..1_000 { \
             let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inst.func3())); \
             assert!(r.is_err()); \
         } \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn an_unhandled_suspend_after_a_switch_frees_only_the_stepped_continuation() {
    // `$a` switches to `$b`, which keeps `$a`'s reference and then suspends with a
    // tag no clause takes: `$b`'s slot is the one to free, not the resumed `$a`'s.
    compile_run(
        "cont_handles_unhandled_after_switch",
        r#"(module
          (elem declare func $b $a)
          (type $ht (func (result i32)))
          (tag $t (type $ht))
          (tag $y)
          (type $fa (func (result i32)))
          (type $ca (cont $fa))
          (rec
            (type $fb (func (param i32) (param (ref $ca2)) (result i32)))
            (type $cb (cont $fb))
            (type $fa2 (func (param i32) (param (ref $cb)) (result i32)))
            (type $ca2 (cont $fa2)))
          (global $target (mut (ref null $cb)) (ref.null $cb))
          (global $saved (mut (ref null $ca2)) (ref.null $ca2))
          (func $a (type $fa)
            i32.const 10
            global.get $target
            switch $cb $t
            drop)
          (func $b (type $fb)
            local.get 1
            global.set $saved
            suspend $y
            local.get 0)
          (func (export "init")
            ref.func $b cont.new $cb
            global.set $target)
          (func (export "run") (type $fa)
            ref.func $a cont.new $ca
            resume $ca (on $t switch))
          (func (export "throw_into_saved") (type $fa)
            global.get $saved
            resume_throw $ca2 $y))"#,
        "let mut inst = Instance::new(); inst.func2(); \
         let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inst.func3())); \
         assert!(r.is_err()); \
         let r = wasm2rs_catch(|| inst.func4()); \
         assert!(matches!(r, Err(Wasm2RsError::Exception { .. })), \"$a was freed\");",
    );
}

#[test]
fn a_reference_consumed_by_a_suspending_resume_traps() {
    // `resume` consumes `$k`; the suspension hands the handler a new reference.
    expect_trap_with(
        "cont_handles_stale_after_suspend",
        r#"(module
          (elem declare func $gen)
          (type $ft (func))
          (type $ct (cont $ft))
          (tag $y)
          (func $gen suspend $y)
          (func (export "run")
            (local $k (ref null $ct))
            (local.set $k (cont.new $ct (ref.func $gen)))
            (block $on (result (ref $ct))
              (resume $ct (on $y $on) (local.get $k))
              unreachable)
            drop
            (resume $ct (local.get $k))))"#,
        "let mut inst = Instance::new(); inst.func1();",
        "consumed continuation",
    );
}

#[test]
fn a_continuation_outlives_more_suspensions_than_one_generation_range() {
    // Each suspension mints a new handle; the newest one must keep working after
    // the generation field has wrapped several times.
    compile_run(
        "cont_handles_many_suspensions",
        r#"(module
          (elem declare func $gen)
          (type $ft (func (param i32) (result i32)))
          (type $ct (cont $ft))
          (tag $y (result i32))
          (func $gen (param i32) (result i32)
            (loop $l
              (br_if $l (suspend $y)))
            i32.const 7)
          (func (export "run") (param $i i32) (result i32)
            (local $k (ref null $ct))
            (local.set $k (cont.new $ct (ref.func $gen)))
            (loop $again (result i32)
              (block $on (result (ref $ct))
                (return (resume $ct (on $y $on)
                  (local.tee $i (i32.sub (local.get $i) (i32.const 1)))
                  (local.get $k))))
              local.set $k
              (br $again))))"#,
        "let mut inst = Instance::new(); \
         assert_eq!(inst.func1(10_000), 7);",
    );
}

#[test]
fn a_reference_consumed_by_a_resume_that_switched_away_traps() {
    // `$a` switches to `$b`, which receives a new reference to the parked `$a` and
    // returns. The reference the original `resume` consumed must not work after that.
    expect_trap_with(
        "cont_handles_stale_after_switch",
        r#"(module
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
          (global $ka (mut (ref null $ca)) (ref.null $ca))
          (func $a (type $fa)
            i32.const 10
            ref.func $b cont.new $cb
            switch $cb $t
            drop
            i32.const 100 i32.add)
          (func $b (type $fb)
            local.get 0)
          (func (export "run") (type $fa)
            ref.func $a cont.new $ca
            global.set $ka
            global.get $ka
            resume $ca (on $t switch)
            drop
            global.get $ka
            resume $ca))"#,
        "let mut inst = Instance::new(); inst.func2();",
        "consumed continuation",
    );
}

/// One generator body, driven from the host so that the handles can be recorded.
/// A step with a non-zero argument suspends again and a zero one returns (the
/// first step ignores it).
const HOST_DRIVEN: &str = r#"(module
    (elem declare func $gen)
    (type $ft (func (param i32) (result i32)))
    (type $ct (cont $ft))
    (tag $y (result i32))
    (func $gen (param i32) (result i32)
      (loop $l (br_if $l (suspend $y)))
      i32.const 7)
    (func (export "run") (param i32)
      (drop (cont.new $ct (ref.func $gen)))))"#;

#[test]
fn a_handle_never_matches_a_later_occupant_of_its_slot() {
    // Occupants replace each other while the generation goes round many times.
    // No handle ever issued for a dead continuation may be issued again.
    compile_run(
        "cont_handles_no_alias_across_occupants",
        HOST_DRIVEN,
        "let mut m = Instance::new(); \
         let mut dead = std::collections::HashSet::new(); \
         let lengths = [1, 0, 2, 1023, 1, 1024, 3, 2045, 2046, 2047, 2048, 1, 5000, 0, 700, 700, 700, 9000, 1]; \
         for (occupant, &suspensions) in lengths.iter().cycle().take(200).enumerate() { \
             let mut h = m.cont_new(0); \
             let mut mine = vec![h]; \
             assert!(!dead.contains(&h), \"occupant {occupant} got a dead handle at birth\"); \
             for step in 0..suspensions { \
                 m.cont_step(h, &[1]); \
                 h = m.cont_next(h); \
                 assert!(!dead.contains(&h), \"occupant {occupant} step {step} reissued {h:#x}\"); \
                 mine.push(h); \
             } \
             m.cont_step(h, &[0]); \
             dead.extend(mine); \
         }",
    );
}

#[test]
fn a_live_continuation_does_not_reissue_a_handle_within_1024_suspensions() {
    // Whatever generation its slot had when it started.
    compile_run(
        "cont_handles_period",
        HOST_DRIVEN,
        "let mut m = Instance::new(); \
         for before in [0, 1, 511, 1022, 1023, 1024, 1025] { \
             let mut h = m.cont_new(0); \
             for _ in 0..before { m.cont_step(h, &[1]); h = m.cont_next(h); } \
             m.cont_step(h, &[0]); \
             let mut h = m.cont_new(0); \
             let mut last = std::collections::HashMap::new(); \
             for step in 0..10_000 { \
                 if let Some(prev) = last.insert(h, step) { \
                     assert!(step - prev >= 1024, \"period {} after {before}\", step - prev); \
                 } \
                 m.cont_step(h, &[1]); \
                 h = m.cont_next(h); \
             } \
             m.cont_step(h, &[0]); \
         }",
    );
}

#[test]
fn a_returned_handle_still_traps_when_its_slot_comes_round() {
    // `$old` belongs to a continuation that returned. A later one reuses its slot
    // and suspends until the generation would come back to `$old`'s value.
    expect_trap_with(
        "cont_handles_returned_vs_later",
        r#"(module
          (elem declare func $once $forever)
          (type $ft (func))
          (type $ct (cont $ft))
          (tag $y)
          (func $once suspend $y)
          (func $forever (loop $l suspend $y br $l))
          (func (export "run") (param $n i32)
            (local $old (ref null $ct)) (local $k (ref null $ct))
            (local.set $old (cont.new $ct (ref.func $once)))
            (block $on (result (ref $ct))
              (resume $ct (on $y $on) (local.get $old))
              unreachable)
            (local.set $old)
            (resume $ct (local.get $old))
            (local.set $k (cont.new $ct (ref.func $forever)))
            (loop $again
              (block $on2 (result (ref $ct))
                (resume $ct (on $y $on2) (local.get $k))
                unreachable)
              (local.set $k)
              (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
            (resume $ct (local.get $old))))"#,
        // `$old` carries generation 1, which a slot wrapping to 0 would reach again
        // after 2047 steps.
        "let mut inst = Instance::new(); inst.func2(2047);",
        "consumed continuation",
    );
}

/// `$f` adds its two parameters; `$ct1` is what is left after `cont.bind` supplied the
/// first of them.
const BIND_PRELUDE: &str = r#"
    (elem declare func $f)
    (type $ft (func (param i32 i32) (result i32)))
    (type $ct (cont $ft))
    (type $ft1 (func (param i32) (result i32)))
    (type $ct1 (cont $ft1))
    (func $f (param i32 i32) (result i32)
      local.get 0 local.get 1 i32.add)
"#;

#[test]
fn a_reference_consumed_by_cont_bind_traps_on_resume() {
    let wat = format!(
        r#"(module {BIND_PRELUDE}
          (func (export "run") (result i32)
            (local $k (ref null $ct))
            (local.set $k (cont.new $ct (ref.func $f)))
            (drop (cont.bind $ct $ct1 (i32.const 1) (local.get $k)))
            (resume $ct (i32.const 2) (i32.const 3) (local.get $k))))"#
    );
    expect_trap_with(
        "cont_handles_stale_after_bind",
        &wat,
        "let mut inst = Instance::new(); inst.func1();",
        "consumed continuation",
    );
}

#[test]
fn a_reference_consumed_by_cont_bind_cannot_be_bound_again() {
    let wat = format!(
        r#"(module {BIND_PRELUDE}
          (func (export "run")
            (local $k (ref null $ct))
            (local.set $k (cont.new $ct (ref.func $f)))
            (drop (cont.bind $ct $ct1 (i32.const 1) (local.get $k)))
            (drop (cont.bind $ct $ct1 (i32.const 2) (local.get $k)))))"#
    );
    expect_trap_with(
        "cont_handles_bind_twice",
        &wat,
        "let mut inst = Instance::new(); inst.func1();",
        "consumed continuation",
    );
}

#[test]
fn handles_minted_by_cont_bind_keep_the_alias_guarantees() {
    // Binds share the generation range with suspensions: going round it must not
    // reissue a dead continuation's handle, nor a live one's within 1024.
    compile_run(
        "cont_handles_bind_generations",
        HOST_DRIVEN,
        "let mut m = Instance::new(); \
         let mut dead = std::collections::HashSet::new(); \
         let lengths = [1, 0, 2, 1023, 1, 1024, 2047, 2048, 1, 5000, 0, 700, 700, 9000, 1]; \
         for (occupant, &binds) in lengths.iter().cycle().take(150).enumerate() { \
             let mut h = m.cont_new(0); \
             let mut mine = vec![h]; \
             let mut last = std::collections::HashMap::new(); \
             assert!(!dead.contains(&h), \"occupant {occupant} got a dead handle at birth\"); \
             for step in 0..binds { \
                 h = m.cont_bind(h, &[]); \
                 assert!(!dead.contains(&h), \"occupant {occupant} bind {step} reissued {h:#x}\"); \
                 if let Some(prev) = last.insert(h, step) { \
                     assert!(step - prev >= 1024, \"period {}\", step - prev); \
                 } \
                 mine.push(h); \
             } \
             m.cont_step(h, &[0]); \
             dead.extend(mine); \
         }",
    );
}

/// `$a` switches to whatever `$target` holds; `$b` returns at once, so the second
/// switch to it finds a consumed continuation.
const SWITCH_TO_GLOBAL: &str = r#"(module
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
    (global $target (mut (ref null $cb)) (ref.null $cb))
    (func $a (type $fa)
      i32.const 10
      global.get $target
      switch $cb $t
      drop)
    (func $b (type $fb)
      local.get 0)
    (func (export "init")
      ref.func $b cont.new $cb
      global.set $target)
    (func (export "run") (type $fa)
      ref.func $a cont.new $ca
      resume $ca (on $t switch)))"#;

#[test]
fn a_switch_to_a_consumed_target_does_not_grow_the_handle_table() {
    // The target never runs, so nothing else holds a reference to the switcher.
    compile_run(
        "cont_handles_switch_consumed_target",
        SWITCH_TO_GLOBAL,
        "let mut inst = Instance::new(); inst.func2(); assert_eq!(inst.func3(), 10); \
         for _ in 0..1_000 { \
             let r = wasm2rs_catch(|| inst.func3()); \
             assert!(matches!(r, Err(Wasm2RsError::Trap(Wasm2RsTrap::ConsumedContinuation)))); \
         } \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

#[test]
fn a_switch_to_a_null_target_does_not_grow_the_handle_table() {
    compile_run(
        "cont_handles_switch_null_target",
        SWITCH_TO_GLOBAL,
        "let mut inst = Instance::new(); \
         for _ in 0..1_000 { \
             let r = wasm2rs_catch(|| inst.func3()); \
             assert!(matches!(r, Err(Wasm2RsError::Trap(Wasm2RsTrap::NullReference)))); \
         } \
         assert!(inst.conts.len() <= 64, \"table grew to {}\", inst.conts.len());",
    );
}

/// `$a` switches to `$b`, which keeps `$a`'s reference and then fails as `$fail`
/// says; `revive` raises an exception in that reference to show it is still live.
fn switch_to_a_target_that_saves_and_fails(fail: &str) -> String {
    format!(
        r#"(module
          (elem declare func $b $a)
          (type $ht (func (result i32)))
          (tag $t (type $ht))
          (tag $y)
          (type $fa (func (result i32)))
          (type $ca (cont $fa))
          (rec
            (type $fb (func (param i32) (param (ref $ca2)) (result i32)))
            (type $cb (cont $fb))
            (type $fa2 (func (param i32) (param (ref $cb)) (result i32)))
            (type $ca2 (cont $fa2)))
          (global $saved (mut (ref null $ca2)) (ref.null $ca2))
          (global $gone (mut (ref null $cb)) (ref.null $cb))
          (func $a (type $fa)
            i32.const 10
            ref.func $b cont.new $cb
            switch $cb $t
            drop)
          (func $b (type $fb)
            local.get 1
            global.set $saved
            {fail}
            local.get 0)
          (func (export "run") (type $fa)
            ref.func $a cont.new $ca
            resume $ca (on $t switch))
          (func (export "revive") (type $fa)
            global.get $saved
            resume_throw $ca2 $y))"#
    )
}

#[test]
fn a_switch_target_that_traps_leaves_the_switcher_reference_live() {
    // `$b` holds the only reference to `$a`, so its slot must not be freed.
    compile_run(
        "cont_handles_switch_target_traps",
        &switch_to_a_target_that_saves_and_fails("i32.const 1 i32.const 0 i32.div_u drop"),
        "let mut inst = Instance::new(); \
         assert!(wasm2rs_catch(|| inst.func2()).is_err()); \
         let r = wasm2rs_catch(|| inst.func3()); \
         assert!(matches!(r, Err(Wasm2RsError::Exception { .. })), \"$a was freed\");",
    );
}

#[test]
fn a_failed_later_switch_frees_only_the_last_switcher() {
    // `$b` switches on to a null target: nobody receives `$b`'s reference, while
    // `$a`'s was delivered to `$b` and stays live.
    compile_run(
        "cont_handles_switch_chain",
        &switch_to_a_target_that_saves_and_fails(
            "i32.const 1 global.get $gone switch $cb $t drop drop",
        ),
        "let mut inst = Instance::new(); \
         for _ in 0..1_000 { \
             assert!(wasm2rs_catch(|| inst.func2()).is_err()); \
         } \
         assert!(inst.conts.len() <= 1_064, \"table grew to {}\", inst.conts.len()); \
         let r = wasm2rs_catch(|| inst.func3()); \
         assert!(matches!(r, Err(Wasm2RsError::Exception { .. })), \"$a was freed\");",
    );
}
