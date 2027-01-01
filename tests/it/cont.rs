//! End-to-end tests for the typed-continuations (stack-switching) proposal.
//!
//! Phase 1 covers the type section and the null continuation reference: a
//! `(cont $ft)` type is accepted (it names an underlying function type), a
//! continuation reference lowers to a `u32` handle (`u32::MAX` is null, like a
//! `funcref`), and `ref.null`/`ref.is_null` work on it. This phase also adds
//! `cont.new`, which turns a `funcref` into a live (non-null) continuation
//! handle. Resuming and suspending continuations arrive in later phases.

use crate::common;

use common::{compile_run, compile_run_split};

#[test]
fn cont_type_is_accepted_and_null_ref_is_null() {
    // Defining a `(cont $ft)` type must no longer be rejected, and `ref.null`
    // of that continuation type produces a null handle that `ref.is_null`
    // reports as null (1).
    compile_run(
        "cont_null_ref",
        r#"(module
            (type $ft (func (param i32) (result i32)))
            (type $ct (cont $ft))
            (func (export "f") (result i32)
              ref.null $ct ref.is_null))"#,
        "assert_eq!(func0(), 1);",
    );
}

#[test]
fn cont_new_produces_non_null_handle() {
    // `cont.new $ct` consumes the `funcref` from `ref.func $gen` and produces a
    // live continuation handle. `ref.is_null` reports it as non-null (0), in
    // contrast to a `ref.null $ct` handle (which is null, 1).
    compile_run(
        "cont_new_non_null",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (func $gen (result i32) i32.const 42)
            (func (export "f") (result i32)
              ref.func $gen cont.new $ct ref.is_null))"#,
        // `$gen` is func0; the exported `f` is func1. Creating a continuation
        // makes the module stateful, so the functions are `Instance` methods.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 0);",
    );
}

#[test]
fn generator_single_suspend() {
    // A one-shot generator that yields once (10) then returns (30). The driver
    // resumes it in a loop: the first resume suspends with 10, the second
    // returns 30. It accumulates 10 + 30 = 40.
    compile_run(
        "cont_gen_single",
        r#"(module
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
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 40);",
    );
}

#[test]
fn generator_two_suspends() {
    // The canonical generator: yields 10, then 20, then returns 30. The driver
    // resumes until the continuation returns, accumulating 10 + 20 + 30 = 60.
    compile_run(
        "cont_gen_two",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 10 suspend $yield
              i32.const 20 suspend $yield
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 60);",
    );
}

#[test]
fn generator_split_across_files() {
    // The same two-suspend generator, but split one function per file, so the
    // continuation step function lands in a different chunk from its resumer.
    // Both chunks share the same `impl Instance`, so `cont_step` still reaches
    // `cont_step_func0`. Verifies the multi-file path emits the continuation
    // runtime (via the reused module header) correctly.
    compile_run_split(
        "cont_gen_split",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 10 suspend $yield
              i32.const 20 suspend $yield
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
              unreachable))"#,
        1,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 60);",
    );
}

#[test]
fn suspend_propagates_across_a_call() {
    // Cross-call suspend propagation (P5). The continuation body `$f` suspends
    // once itself (yielding 1), then `call`s `$g`, which suspends once (yielding
    // 7) before returning 100. `$g`'s suspend must unwind through `$f` up to the
    // top-level resumer, and resuming must re-enter `$f` at the call checkpoint
    // and drive `$g` to completion. The driver accumulates 1 + 7 + 100 = 108.
    compile_run(
        "cont_call_propagate",
        r#"(module
            (elem declare func $f)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $f (result i32)
              i32.const 1 suspend $yield
              call $g)
            (func $g (result i32)
              i32.const 7 suspend $yield
              i32.const 100)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $f cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        // `$f` is func0 (a step function), `$g` func1 (also a step function),
        // the exported `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 108);",
    );
}

#[test]
fn checkpoint_result_may_be_discarded() {
    // The continuation body `$f` `call`s `$g` (which suspends once, yielding 7,
    // then returns 100) but `drop`s `$g`'s result and returns its own constant
    // (7) instead. This exercises the checkpoint arm's `_`-bound return path (the
    // callee's `StepResult::Return` payload is not read), while still driving
    // `$g` to completion across its suspend. The driver accumulates 7 + 7 = 14.
    compile_run(
        "cont_call_discard",
        r#"(module
            (elem declare func $f)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $f (result i32)
              call $g
              drop
              i32.const 7)
            (func $g (result i32)
              i32.const 7 suspend $yield
              i32.const 100)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $f cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 14);",
    );
}

#[test]
fn checkpoint_combined_with_a_region_suspend() {
    // A cross-call checkpoint AND a region-crossing suspend in the same body
    // (P5b-2b, the last remaining gap). `$outer` suspends inside a `block` —
    // yielding 10 — which forces the flat `pc`-machine lowering; then, after the
    // resume, it `call`s `$inner` as a tail checkpoint. `$inner` itself suspends
    // (yielding 7) before returning 3, so its suspend must unwind through
    // `$outer`'s checkpoint state up to the top-level resumer, and resuming must
    // re-enter that state and drive `$inner` to completion. `$inner`'s return (3)
    // becomes `$outer`'s result. The driver accumulates 10 + 7 + 3 = 20.
    compile_run(
        "cont_checkpoint_in_region_body",
        r#"(module
            (elem declare func $outer)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $outer (result i32)
              (block $b
                i32.const 10 suspend $yield)
              call $inner)
            (func $inner (result i32)
              i32.const 7 suspend $yield
              i32.const 3)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $outer cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        // `$outer` is func0 (a step function), `$inner` func1, `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 20);",
    );
}

#[test]
fn statement_before_a_flat_checkpoint_runs_once() {
    // A side-effecting statement immediately before a flat checkpoint must run
    // exactly once, even though the callee suspends and the checkpoint state is
    // re-entered on resume (P5b-2b). `$outer` suspends inside a `block` (yielding
    // 5, forcing the flat path), then bumps a local `$c` by 1 and `call`s `$inner`
    // (which yields 7 before returning 3). The `$c += 1` sits in the same pc-state
    // as the checkpoint; if the state re-ran it on the callee-suspend re-entry,
    // `$c` would reach 2. `$outer` returns `$inner`'s result + `$c` = 3 + 1 = 4, so
    // the driver accumulates 5 + 7 + 4 = 16 (a re-run would give 17).
    compile_run(
        "cont_stmt_before_checkpoint",
        r#"(module
            (elem declare func $outer)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $outer (result i32)
              (local $c i32)
              (block $b
                i32.const 5 suspend $yield)
              local.get $c i32.const 1 i32.add local.set $c
              call $inner
              local.get $c i32.add)
            (func $inner (result i32)
              i32.const 7 suspend $yield
              i32.const 3)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $outer cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 16);",
    );
}

#[test]
fn checkpoint_result_survives_a_later_region_suspend() {
    // A checkpoint whose result then flows through a *later* region suspend
    // (P5b-2b). `$outer` first `call`s `$inner` as a tail-shaped checkpoint —
    // `$inner` yields 7, then returns 3 — and feeds that 3 as the parameter of a
    // `block` that suspends (yielding 100) before adding 5. So `$inner`'s result
    // must first land in `__frame.ostack` (checkpoint return), then survive the
    // region suspend as an operand re-saved into `__frame.ostack`, and finally be
    // read back to compute 3 + 5 = 8. The driver accumulates 7 + 100 + 8 = 115.
    compile_run(
        "cont_checkpoint_then_region_suspend",
        r#"(module
            (elem declare func $outer)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $outer (result i32)
              call $inner
              (block $b (param i32) (result i32)
                i32.const 100 suspend $yield
                i32.const 5 i32.add))
            (func $inner (result i32)
              i32.const 7 suspend $yield
              i32.const 3)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $outer cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 115);",
    );
}

#[test]
fn local_survives_a_suspend() {
    // A generator that keeps state in a local across a suspend (P5b). `$gen`
    // stores 10 in `$c`, yields `$c` (10), then — after the resume — reads `$c`
    // back (still 10), adds 5, and returns it (15). For the local to read back
    // as 10 after the suspend, it must be saved into the frame and reloaded on
    // resume rather than living only in a stack variable. The driver accumulates
    // 10 + 15 = 25.
    compile_run(
        "cont_local_state",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32) (local $c i32)
              i32.const 10 local.set $c
              local.get $c suspend $yield
              local.get $c i32.const 5 i32.add local.set $c
              local.get $c)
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 25);",
    );
}

#[test]
fn local_survives_a_cross_call_suspend() {
    // A local held across both the body's own suspend and a cross-call
    // checkpoint (P5b + P5a together). `$f` stores 3 in `$c`, yields it (3),
    // then `call`s `$g` (which yields 7 and returns 100) and finally returns
    // `$g`'s result plus `$c` (100 + 3 = 103). For that to hold, `$c` must be
    // saved into the frame not only at `$f`'s own suspend but also each time
    // `$g` suspends up through the checkpoint. The driver sums 3 + 7 + 103 = 113.
    compile_run(
        "cont_local_cross_call",
        r#"(module
            (elem declare func $f)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $f (result i32) (local $c i32)
              i32.const 3 local.set $c
              local.get $c suspend $yield
              call $g
              local.get $c i32.add)
            (func $g (result i32)
              i32.const 7 suspend $yield
              i32.const 100)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $f cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 113);",
    );
}

#[test]
fn continuation_body_parameter_is_delivered_at_first_resume() {
    // A continuation body with a parameter (P5b). `$gen` takes `$n` and returns
    // `$n + 100`. `cont.new` builds the continuation and the *first* `resume`
    // supplies the argument (5), which the body must load into its parameter
    // local. The body never suspends, so `resume` (no handlers) returns
    // immediately with 5 + 100 = 105. If the argument were dropped, the
    // parameter would read as its zero default and the result would be 100.
    compile_run(
        "cont_param_first_resume",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (param i32) (result i32)))
            (type $ct (cont $ft))
            (func $gen (param $n i32) (result i32)
              local.get $n i32.const 100 i32.add)
            (func (export "run") (result i32)
              i32.const 5
              ref.func $gen cont.new $ct
              resume $ct))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 105);",
    );
}

#[test]
fn continuation_parameter_survives_a_suspend() {
    // The parameter must persist across a suspend like any other local (P5b).
    // `$gen($n)` yields `$n` (5), then — after the resume — returns `$n + 100`
    // (105). The driver resumes with the argument 5, accumulates the yielded 5,
    // then resumes the (now parameter-less) reused continuation to its return
    // (105), summing 5 + 105 = 110.
    compile_run(
        "cont_param_suspend",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (param i32) (result i32)))
            (type $ct (cont $ft))
            (type $ft0 (func (result i32)))
            (type $ct0 (cont $ft0))
            (tag $yield (param i32))
            (func $gen (param $n i32) (result i32)
              local.get $n suspend $yield
              local.get $n i32.const 100 i32.add)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct0))
              (block $on_yield (result i32 (ref $ct0))
                i32.const 5 ref.func $gen cont.new $ct
                resume $ct (on $yield $on_yield)
                return)
              local.set $k
              local.get $acc i32.add local.set $acc
              (block $on_yield2 (result i32 (ref $ct0))
                local.get $k
                resume $ct0 (on $yield $on_yield2)
                local.get $acc i32.add return)
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 110);",
    );
}

#[test]
fn resume_throw_raises_the_exception_at_the_suspend_point() {
    // `resume_throw $ct $exn` resumes a suspended continuation by raising an
    // exception at its suspension point instead of continuing normally (P7). With
    // no exception handler inside the continuation body, the injected exception
    // propagates straight out to the resumer. `$gen` yields 10 and would return 99
    // if resumed normally; instead the driver `resume_throw`s `$cancel(7)` into it,
    // caught by the surrounding `try` — so the result is the caught payload 7, and
    // the continuation never runs its `i32.const 99` tail.
    compile_run(
        "cont_resume_throw",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (type $ft0 (func (result i32)))
            (type $ct0 (cont $ft0))
            (tag $yield (param i32))
            (tag $cancel (param i32))
            (func $gen (result i32)
              i32.const 10 suspend $yield
              i32.const 99)
            (func (export "run") (result i32)
              (local $k (ref null $ct0))
              (block $on_yield (result i32 (ref $ct0))
                ref.func $gen cont.new $ct
                resume $ct (on $yield $on_yield)
                unreachable)
              local.set $k
              drop
              try (result i32)
                i32.const 7
                local.get $k
                resume_throw $ct0 $cancel
              catch $cancel
              end))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 7);",
    );
}

#[test]
fn cont_bind_supplies_a_leading_parameter() {
    // `cont.bind` partially applies a continuation's leading parameters (P6).
    // `$add` takes two i32 parameters; `cont.bind $ct $ct1` binds the first (10),
    // producing a one-parameter continuation `(ref $ct1)`. Resuming it supplies the
    // remaining parameter (20), so the body receives (10, 20) at its first step and
    // returns 30. The bound argument must be delivered ahead of the resume-supplied
    // one; if it were dropped, `$a` would read as 0 and the result would be 20.
    compile_run(
        "cont_bind_leading_param",
        r#"(module
            (elem declare func $add)
            (type $ft (func (param i32 i32) (result i32)))
            (type $ct (cont $ft))
            (type $ft1 (func (param i32) (result i32)))
            (type $ct1 (cont $ft1))
            (func $add (param $a i32) (param $b i32) (result i32)
              local.get $a local.get $b i32.add)
            (func (export "run") (result i32)
              (local $k (ref null $ct1))
              i32.const 10
              ref.func $add cont.new $ct
              cont.bind $ct $ct1
              local.set $k
              i32.const 20
              local.get $k
              resume $ct1))"#,
        // `$add` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 30);",
    );
}

#[test]
fn cont_bind_argument_survives_a_suspend() {
    // A bound argument must reach the body across a suspend, delivered together
    // with the resume-supplied parameter at the first step (P6). `$gen(a, b)`
    // yields `a` (10, the bound value), then — after the resume — returns `a + b`
    // (10 + 20 = 30). `cont.bind` binds `a = 10`, the first `resume` supplies
    // `b = 20`, and the driver accumulates the yielded 10 plus the final 30 = 40.
    compile_run(
        "cont_bind_suspend",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (param i32 i32) (result i32)))
            (type $ct (cont $ft))
            (type $ft1 (func (param i32) (result i32)))
            (type $ct1 (cont $ft1))
            (type $ft0 (func (result i32)))
            (type $ct0 (cont $ft0))
            (tag $yield (param i32))
            (func $gen (param $a i32) (param $b i32) (result i32)
              local.get $a suspend $yield
              local.get $a local.get $b i32.add)
            (func (export "run") (result i32)
              (local $acc i32) (local $k0 (ref null $ct0)) (local $k1 (ref null $ct1))
              i32.const 10
              ref.func $gen cont.new $ct
              cont.bind $ct $ct1
              local.set $k1
              (block $on_yield (result i32 (ref $ct0))
                i32.const 20
                local.get $k1
                resume $ct1 (on $yield $on_yield)
                return)
              local.set $k0
              local.get $acc i32.add local.set $acc
              (block $on_yield2 (result i32 (ref $ct0))
                local.get $k0
                resume $ct0 (on $yield $on_yield2)
                local.get $acc i32.add return)
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 40);",
    );
}

#[test]
fn resume_sends_a_value_back_into_a_suspend() {
    // A bidirectional generator (P5b): the tag `$ch` carries a parameter (the
    // value yielded up) *and* a result (the value sent back down on resume).
    // `$gen` yields 10 via `suspend $ch`, and that suspend then evaluates to the
    // value the next `resume` injects; it adds 100 and returns. The driver's
    // first `resume` (no args) drives to the suspend; the second `resume` sends
    // 5 back, so `$gen` returns 5 + 100 = 105. If the sent value were not
    // injected, the suspend would leave nothing on the stack and the add would
    // underflow — so this exercises the result-injection path end to end.
    //
    // The reused continuation has a *different* type ($ct2, whose underlying
    // function takes the injected i32) than the fresh one ($ct), mirroring how
    // a suspend re-types the continuation to expect the tag's results.
    compile_run(
        "cont_resume_send",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (type $ft2 (func (param i32) (result i32)))
            (type $ct2 (cont $ft2))
            (tag $ch (param i32) (result i32))
            (func $gen (result i32)
              i32.const 10 suspend $ch
              i32.const 100 i32.add)
            (func (export "run") (result i32)
              (local $k (ref null $ct2))
              (block $on_ch (result i32 (ref $ct2))
                ref.func $gen cont.new $ct
                resume $ct (on $ch $on_ch)
                return)
              local.set $k
              drop
              i32.const 5
              local.get $k
              resume $ct2))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 105);",
    );
}

#[test]
fn nested_if_in_a_continuation_body_without_suspend() {
    // A continuation body may contain nested structured control flow as long as
    // no `suspend` crosses it (P5b-2a). Here `$gen` selects 7 via an `if`
    // (no suspend anywhere), then adds 100 and returns 107. The `if` region is a
    // single straight-line chunk inside the (only) pc state; a single `resume`
    // (no handlers) drives it straight to its return.
    compile_run(
        "cont_nested_if_no_suspend",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (func $gen (result i32)
              i32.const 1
              (if (result i32)
                (then i32.const 7)
                (else i32.const 0))
              i32.const 100
              i32.add)
            (func (export "run") (result i32)
              ref.func $gen cont.new $ct
              resume $ct))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 107);",
    );
}

#[test]
fn nested_block_after_a_suspend_in_a_continuation_body() {
    // Nested control flow in a *non-initial* pc state (P5b-2a). `$gen` yields 10,
    // then — after the resume — computes 20 inside a `block` (no suspend inside)
    // and returns 20 + 5 = 25. The driver resumes until it returns, accumulating
    // 10 + 25 = 35. This exercises a region rendered into an arm that runs after
    // a suspend boundary (pc > 0).
    compile_run(
        "cont_block_after_suspend",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 10 suspend $yield
              (block $b (result i32) i32.const 20)
              i32.const 5 i32.add)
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
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 35);",
    );
}

#[test]
fn diverging_tail_after_a_suspend_compiles() {
    // A continuation body may diverge before its `end` (here an infinite `loop`
    // in a post-suspend state). The step function must still *compile* under
    // `-D warnings`: the diverging arm emits no trailing `StepResult::Return`
    // (which would be unreachable) and never reads the operand stack (which
    // would underflow). `$gen` yields 42, then — if resumed again — loops
    // forever; the driver resumes it exactly once and keeps the yielded 42, so
    // the diverging arm is compiled but never executed.
    compile_run(
        "cont_diverging_tail",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 42 suspend $yield
              (loop $l (result i32) br $l))
            (func (export "run") (result i32)
              (local $k (ref null $ct))
              ref.func $gen cont.new $ct local.set $k
              (block $on_yield (result i32 (ref $ct))
                local.get $k resume $ct (on $yield $on_yield)
                return)
              local.set $k))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 42);",
    );
}

#[test]
fn suspend_inside_a_block() {
    // A `suspend` *inside* a nested region (P5b-2b). `$gen` yields 10 from inside
    // an (untargeted) `block`, then — after the resume — falls out of the block
    // and returns 30. Because the suspend crosses the region boundary, the region
    // can no longer be rendered as a single straight-line arm: the `pc` state
    // machine must be woven through the block. The driver resumes until the
    // continuation returns, accumulating 10 + 30 = 40.
    compile_run(
        "cont_suspend_in_block",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              (block $b
                i32.const 10 suspend $yield)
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
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 40);",
    );
}

#[test]
fn suspend_inside_a_loop() {
    // A `suspend` inside a back-edge `loop` (P5b-2b). `$gen` counts a local `$i`
    // up, yielding it each iteration, and loops back while `$i < 3`; once `$i`
    // reaches 3 it falls out of the loop and returns 99. This exercises the `pc`
    // machine threaded through a loop: the local `$i` survives each suspend (saved
    // to and reloaded from the frame), and the `br_if` back-edge is a `pc` jump.
    // The driver resumes until it returns, accumulating 1 + 2 + 3 + 99 = 105.
    compile_run(
        "cont_suspend_in_loop",
        r#"(module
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
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 105);",
    );
}

#[test]
fn suspend_inside_an_if() {
    // A `suspend` inside an `if` arm that also yields the region's result
    // (P5b-2b). The condition is 1 (true), so the `then` arm runs: it yields 10,
    // then — after the resume — produces 20 as the `if`'s result. Adding 5 gives
    // 25. Because the suspend sits inside the `then` region, the `pc` machine
    // threads through the `if`, and the region result temp (assigned after the
    // resume) is read once control rejoins. The driver resumes until it returns,
    // accumulating 10 + 25 = 35.
    compile_run(
        "cont_suspend_in_if",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 1
              (if (result i32)
                (then i32.const 10 suspend $yield i32.const 20)
                (else i32.const 30))
              i32.const 5 i32.add)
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
              unreachable))"#,
        // `$gen` is func0 (a step function); the exported `run` is func1.
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 35);",
    );
}

#[test]
fn block_param_survives_suspend() {
    // A block *parameter* (P5b-2b remainder). The operand `100` is consumed as the
    // block's entry parameter, so it sits on the operand stack *below* the suspend
    // payload and must survive the suspend inside the region: the `pc` machine
    // saves it into the frame's `ostack` and the resumed state reads it back to
    // compute `100 + 5 = 105`. `$gen` yields 10 then returns 105; the driver
    // accumulates 10 + 105 = 115.
    compile_run(
        "cont_block_param",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 100
              (block $b (param i32) (result i32)
                i32.const 10 suspend $yield
                i32.const 5 i32.add))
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 115);",
    );
}

#[test]
fn two_block_params_survive_suspend_in_order() {
    // Two block parameters survive one suspend, pinning the deepest-first `ostack`
    // ordering (P5b-2b remainder). The block takes `(param i32 i32)` = [100, 7], so
    // `100` is the deeper survivor (`ostack[0]`) and `7` the shallower (`ostack[1]`).
    // After the resume the region computes `i32.sub` = 100 - 7 = 93 — an
    // order-sensitive op, so a swapped save/restore would yield -93 instead. `$gen`
    // yields 10 then returns 93; the driver accumulates 10 + 93 = 103.
    compile_run(
        "cont_two_block_params",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 100
              i32.const 7
              (block $b (param i32 i32) (result i32)
                i32.const 10 suspend $yield
                i32.sub))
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 103);",
    );
}

#[test]
fn loop_param_survives_suspend() {
    // A loop-carried *parameter* that survives a suspend each iteration (P5b-2b
    // remainder). The `loop (param i32) (result i32)` carries an accumulator on the
    // operand stack: each turn it bumps a local `$i`, folds `$i` into the
    // accumulator, then yields `$i` — leaving the accumulator on the stack *below*
    // the yield payload, so it must survive the suspend. While `$i < 3` a `br_if`
    // back-edge carries the updated accumulator as the loop parameter; otherwise it
    // falls through as the loop (and function) result. The accumulator survivor is
    // a non-stable expression, so it exercises the freeze-to-hoisted-temp path.
    // acc: 0->1 (yield 1), ->3 (yield 2), ->6 (yield 3), returns 6. The driver
    // accumulates the three yields plus the return: 1 + 2 + 3 + 6 = 12.
    compile_run(
        "cont_loop_param",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              (local $i i32)
              i32.const 0
              (loop $l (param i32) (result i32)
                local.get $i i32.const 1 i32.add local.set $i
                local.get $i i32.add
                local.get $i suspend $yield
                local.get $i i32.const 3 i32.lt_s br_if $l))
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 12);",
    );
}

#[test]
fn switch_transfers_control_to_another_continuation() {
    // `switch $cb $t` (P8) transfers control directly from continuation `$a` to
    // continuation `$b`, handing it `$a`'s payload plus a reified reference to
    // `$a` itself (the target's trailing `(ref $ca_s)` parameter). The resume
    // that started `$a` carries an `(on $t switch)` handler, so it becomes a
    // trampoline: it drives `$a` until `$a` switches, then follows the switch to
    // `$b`, and returns whatever the continuation eventually returns.
    //
    // `$a` creates `$b`, computes 11, and switches to `$b`; `$b` receives 11 (and
    // the reference to `$a`, which it ignores) and returns 11 + 2 = 13. `$a` is
    // parked at its switch forever, so its `i32.const 999` tail never runs.
    compile_run(
        "cont_switch_oneway",
        r#"(module
            (elem declare func $b $a)
            (type $ht (func (result i32)))
            (tag $t (type $ht))
            (type $fa (func (result i32)))
            (type $ca (cont $fa))
            (type $fa_s (func (result i32)))
            (type $ca_s (cont $fa_s))
            (type $fb (func (param i32) (param (ref $ca_s)) (result i32)))
            (type $cb (cont $fb))
            (func $a (type $fa)
              i32.const 11
              ref.func $b cont.new $cb
              switch $cb $t
              i32.const 999)
            (func $b (type $fb)
              local.get 0 i32.const 2 i32.add)
            (func (export "run") (type $fa)
              ref.func $a cont.new $ca
              resume $ca (on $t switch)))"#,
        // `$a` is func0 and `$b` is func1 (both step functions); the exported
        // `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 13);",
    );
}

#[test]
fn switch_round_trips_between_two_continuations() {
    // A symmetric coroutine round trip (P8): `$a` switches to `$b` handing it a
    // value, `$b` switches back to `$a` handing it a value, and `$a` returns.
    // Each switch delivers the switcher's payload plus a reified reference to the
    // switcher itself (the self-reference `t2*`), so the reference flows through
    // the `i64`-erased argument slots as a `u32` handle.
    //
    // `$a` sends 10; `$b` computes 10 + 2 = 12 and sends it back; `$a` receives
    // 12, drops the (fresh) reference to `$b`, and returns 12 + 100 = 112. `$b`
    // is parked at its switch-back forever, so its `unreachable` tail never runs.
    // The mutually-recursive continuation types (`$a`'s reified type names `$b`'s
    // and vice versa) live in one `rec` group.
    compile_run(
        "cont_switch_round_trip",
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
              resume $ca (on $t switch)))"#,
        // `$a` is func0 and `$b` is func1 (both step functions); the exported
        // `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 112);",
    );
}

#[test]
fn switch_inside_a_region_transfers_control() {
    // `switch` nested inside a `block` (P8-2): a switch that crosses a region
    // takes the flat lowering (the `pc` state machine threaded through the
    // nesting, as a region-crossing suspend already does) instead of the
    // arm-splitting path. `$a` switches to `$b` from inside a block; `$b` returns
    // 11 + 2 = 13 and `$a` stays parked at its switch.
    compile_run(
        "cont_switch_in_block",
        r#"(module
            (elem declare func $b $a)
            (type $ht (func (result i32)))
            (tag $t (type $ht))
            (type $fa (func (result i32)))
            (type $ca (cont $fa))
            (type $fa_s (func (result i32)))
            (type $ca_s (cont $fa_s))
            (type $fb (func (param i32) (param (ref $ca_s)) (result i32)))
            (type $cb (cont $fb))
            (func $a (type $fa)
              (block
                i32.const 11
                ref.func $b cont.new $cb
                switch $cb $t)
              i32.const 999)
            (func $b (type $fb)
              local.get 0 i32.const 2 i32.add)
            (func (export "run") (type $fa)
              ref.func $a cont.new $ca
              resume $ca (on $t switch)))"#,
        // `$a` is func0 and `$b` is func1 (both step functions); the exported
        // `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 13);",
    );
}

#[test]
fn switch_in_a_region_resumes_mid_region_on_switch_back() {
    // A round trip where `$a`'s switch is inside a `block` and code follows the
    // switch *within* the block (P8-2). On switch-back, `$a` must resume at the
    // `pc` state inside the region — the flat lowering's re-entry point — run the
    // rest of the block (`drop`, `+1`), and only then leave it. `$a` sends 10;
    // `$b` returns 10 + 2 = 12 and switches it back; `$a` resumes inside the
    // block, drops the reference, computes 12 + 1 = 13 as the block result, then
    // 13 + 100 = 113. The mutually-recursive continuation types live in a `rec`.
    compile_run(
        "cont_switch_in_region_round_trip",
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
            (func $a (type $fa)
              (block (result i32)
                i32.const 10
                ref.func $b cont.new $cb
                switch $cb $t
                drop
                i32.const 1 i32.add)
              i32.const 100 i32.add)
            (func $b (type $fb)
              local.get 0 i32.const 2 i32.add
              local.get 1
              switch $ca2 $t
              drop)
            (func (export "run") (type $fa)
              ref.func $a cont.new $ca
              resume $ca (on $t switch)))"#,
        // `$a` is func0 and `$b` is func1 (both step functions); the exported
        // `run` is func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 113);",
    );
}

#[test]
fn switch_propagates_across_a_cross_call_checkpoint() {
    // A `switch` performed by a function reached through a cross-call checkpoint
    // (P8-3). `$a` (a continuation) tail-calls `$c`; that call is a checkpoint, so
    // `$a` drives `$c` as a nested step frame. `$c` switches to `$b`, handing it
    // the reified *outer* continuation (`$a`'s handle, since `$c`'s frame nests
    // inside `$a`'s). The `Switch` therefore has to propagate up through `$a`'s
    // checkpoint arm to the driving `resume`, which follows it to `$b`. `$b`
    // returns 11 + 2 = 13; `$a`/`$c` stay parked at the switch.
    //
    // `$c` contains only a `switch` (no `suspend`), so this also exercises that a
    // switch-only callee is pulled into the step-function set and its caller's
    // `call` becomes a checkpoint.
    compile_run(
        "cont_switch_across_checkpoint",
        r#"(module
            (elem declare func $b $a)
            (type $ht (func (result i32)))
            (tag $t (type $ht))
            (type $fa (func (result i32)))
            (type $ca (cont $fa))
            (type $fc (func (result i32)))
            (type $cc (cont $fc))
            (type $fc_s (func (result i32)))
            (type $cc_s (cont $fc_s))
            (type $fb (func (param i32) (param (ref $cc_s)) (result i32)))
            (type $cb (cont $fb))
            (func $a (type $fa)
              call $c)
            (func $b (type $fb)
              local.get 0 i32.const 2 i32.add)
            (func $c (type $fc)
              i32.const 11
              ref.func $b cont.new $cb
              switch $cb $t
              i32.const 888)
            (func (export "run") (type $fa)
              ref.func $a cont.new $ca
              resume $ca (on $t switch)))"#,
        // `$a`/`$b`/`$c` are func0/1/2 (step functions); the exported `run` is
        // func3.
        "let mut inst = Instance::new(); assert_eq!(inst.func3(), 13);",
    );
}

#[test]
fn switch_round_trips_back_into_a_checkpointed_callee() {
    // A `switch`-back that delivers values *into* a continuation reached through a
    // cross-call checkpoint (the P8-3 follow-up). `$a` tail-calls `$c` (a
    // checkpoint), so `$a` drives `$c` as a nested step frame. `$c` switches to
    // `$b`, handing it 11 plus the reified *outer* continuation (`$a`'s handle,
    // since `$c`'s frame nests inside `$a`'s). `$b` computes 11 + 2 = 13 and
    // switches back to that handle, delivering 13.
    //
    // The switch-back re-enters `$a`'s step, which must forward its injected
    // `__args` (`[13, <reified $b>]`) down to the checkpointed callee `$c` — the
    // one actually parked at a switch — rather than re-driving it with an empty
    // injection. `$c` receives 13 (dropping the fresh reference to `$b`) and
    // returns it; `$a` returns `$c`'s result; the driving `resume` returns 13.
    //
    // The mutually-recursive continuation types (`$c`'s reified type names `$b`'s
    // and vice versa) live in one `rec` group.
    compile_run(
        "cont_switch_back_into_checkpoint",
        r#"(module
            (elem declare func $b $a)
            (type $ht (func (result i32)))
            (tag $t (type $ht))
            (type $fa (func (result i32)))
            (type $ca (cont $fa))
            (type $fc (func (result i32)))
            (rec
              (type $fc_s (func (param i32) (param (ref $cb)) (result i32)))
              (type $cc_s (cont $fc_s))
              (type $fb (func (param i32) (param (ref $cc_s)) (result i32)))
              (type $cb (cont $fb)))
            (func $a (type $fa)
              call $c)
            (func $b (type $fb)
              local.get 0 i32.const 2 i32.add
              local.get 1
              switch $cc_s $t
              drop)
            (func $c (type $fc)
              i32.const 11
              ref.func $b cont.new $cb
              switch $cb $t
              drop)
            (func (export "run") (type $fa)
              ref.func $a cont.new $ca
              resume $ca (on $t switch)))"#,
        // `$a`/`$b`/`$c` are func0/1/2 (step functions); the exported `run` is
        // func3.
        "let mut inst = Instance::new(); assert_eq!(inst.func3(), 13);",
    );
}

#[test]
fn null_cont_local_defaults_to_null() {
    // A local typed `(ref null $ct)` defaults to the null handle, so reading it
    // back and testing `ref.is_null` reports null (1) without any assignment.
    compile_run(
        "cont_null_local",
        r#"(module
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (func (export "f") (result i32)
              (local $k (ref null $ct))
              local.get $k ref.is_null))"#,
        "assert_eq!(func0(), 1);",
    );
}

/// Module whose generator yields `$lit` of type `$ty` up through `suspend`, then
/// returns whatever the driver sends back. The driver forwards the yielded
/// payload straight back down, so the value crosses the width-erased `i64`
/// slot four times: suspend payload, yield handler, resume injection, return.
fn echo_generator_wat(ty: &str, lit: &str) -> String {
    format!(
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result {ty})))
            (type $ct (cont $ft))
            (type $ft2 (func (param {ty}) (result {ty})))
            (type $ct2 (cont $ft2))
            (tag $ch (param {ty}) (result {ty}))
            (func $gen (result {ty})
              {ty}.const {lit} suspend $ch)
            (func (export "run") (result {ty})
              (local $k (ref null $ct2))
              (block $on_ch (result {ty} (ref $ct2))
                ref.func $gen cont.new $ct
                resume $ct (on $ch $on_ch)
                return)
              local.set $k
              local.get $k
              resume $ct2))"#
    )
}

#[test]
fn i64_survives_the_erased_continuation_slot() {
    // The top bit and the low bit are both set, so a sign-extending or
    // truncating erasure would change the value.
    compile_run(
        "cont_echo_i64",
        &echo_generator_wat("i64", "0x8000000000000001"),
        "let mut inst = Instance::new(); assert_eq!(inst.func1() as u64, 0x8000_0000_0000_0001);",
    );
}

#[test]
fn f32_nan_payload_survives_the_erased_continuation_slot() {
    // A quiet NaN with a nonzero payload: erasure by value (`as i64`) instead
    // of by bit pattern would canonicalize or corrupt it.
    compile_run(
        "cont_echo_f32",
        &echo_generator_wat("f32", "nan:0x400001"),
        "let mut inst = Instance::new(); assert_eq!(inst.func1().to_bits(), 0x7fc0_0001);",
    );
}

#[test]
fn f64_nan_payload_survives_the_erased_continuation_slot() {
    compile_run(
        "cont_echo_f64",
        &echo_generator_wat("f64", "nan:0x8000000000001"),
        "let mut inst = Instance::new(); assert_eq!(inst.func1().to_bits(), 0x7ff8_0000_0000_0001);",
    );
}

/// A driver that resumes `$gen` until it returns, summing every yielded value and
/// the final result. `$gen` is func0, the exported `run` func1.
fn summing_driver_module(gen_body: &str) -> String {
    format!(
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32) {gen_body})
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
              unreachable))"#
    )
}

#[test]
fn br_to_the_function_label_after_a_suspend() {
    // `br 0` at the body's top level targets the function's own label, i.e. it
    // returns the value on top. 10 is yielded, then the body returns 7.
    compile_run(
        "cont_br_function_label",
        &summing_driver_module("i32.const 10 suspend $yield i32.const 7 br 0 i32.const 99"),
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 17);",
    );
}

#[test]
fn br_if_to_the_function_label_taken_and_not_taken() {
    // Taken: the body returns 5 before reaching the suspend. Not taken: it
    // yields 3, then falls through to return 9.
    for (name, cond, expected) in [("taken", 1, 5), ("not_taken", 0, 12)] {
        compile_run(
            &format!("cont_br_if_function_label_{name}"),
            &summing_driver_module(&format!(
                "i32.const 5 i32.const {cond} br_if 0 drop \
                 i32.const 3 suspend $yield i32.const 9"
            )),
            &format!("let mut inst = Instance::new(); assert_eq!(inst.func1(), {expected});"),
        );
    }
}

#[test]
fn br_to_the_function_label_from_inside_a_suspending_loop() {
    // The loop suspends each iteration (so it takes the flat path) and leaves the
    // body through a `br_if` to the function label once `$i` reaches 2.
    // 1 + 2 yielded, then 100 returned.
    compile_run(
        "cont_br_function_label_in_loop",
        &summing_driver_module(
            "(local $i i32)
             (loop $l
               local.get $i i32.const 1 i32.add local.tee $i
               suspend $yield
               i32.const 100 local.get $i i32.const 2 i32.ge_s br_if 1
               drop
               br $l)
             i32.const 0",
        ),
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 103);",
    );
}

#[test]
fn return_at_the_top_level_of_a_continuation_body() {
    // `return` ends the continuation with the value on top, skipping the rest.
    // 10 is yielded, then `return` gives 7 (the trailing 99 is dead code).
    compile_run(
        "cont_return_top_level",
        &summing_driver_module("i32.const 10 suspend $yield i32.const 7 return i32.const 99"),
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 17);",
    );
}

#[test]
fn conditional_return_from_inside_a_suspending_loop() {
    // The loop suspends every iteration (flat path) and `return`s 100 once `$i`
    // reaches 2: 1 + 2 yielded, then 100.
    compile_run(
        "cont_return_in_loop",
        &summing_driver_module(
            "(local $i i32)
             (loop $l
               local.get $i i32.const 1 i32.add local.tee $i
               suspend $yield
               local.get $i i32.const 2 i32.lt_s br_if $l)
             i32.const 100 return
             i32.const 0",
        ),
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 103);",
    );
}

#[test]
fn return_call_to_non_step_function_ends_the_continuation() {
    // `return_call $a` in a continuation body replaces the body's frame: `$a`'s
    // result becomes the continuation's final result (30). `$a` never suspends,
    // so it is an ordinary function, not a step function. Driver: 10 + 30 = 40.
    compile_run(
        "cont_return_call_non_step",
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $a (result i32) i32.const 30)
            (func $gen (result i32)
              i32.const 10 suspend $yield
              return_call $a)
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
              unreachable))"#,
        // `$a` is func0, `$gen` func1, `run` func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 40);",
    );
}

#[test]
fn return_call_ref_to_non_step_function_ends_the_continuation() {
    // Same as above through `return_call_ref`: the callee's result (10 + 20 = 30) is the
    // continuation's final result.
    compile_run(
        "cont_return_call_ref_non_step",
        r#"(module
            (elem declare func $gen $a)
            (type $at (func (param i32) (result i32)))
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $a (param i32) (result i32) local.get 0 i32.const 20 i32.add)
            (func $gen (result i32)
              i32.const 10 suspend $yield
              i32.const 10 ref.func $a return_call_ref $at)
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
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 40);",
    );
}

#[test]
fn return_call_ref_to_same_typed_function_skips_the_step_function() {
    // `$gen` (a step function, emitted as `cont_step_func0`) and `$a` share the
    // type `$ft`. The `call_ref_t{ti}` dispatch for `$ft` must not name `func0`,
    // which does not exist. Driver: 10 + 30 = 40.
    compile_run(
        "cont_dispatch_skips_step_return_call_ref",
        r#"(module
            (elem declare func $gen $a)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              i32.const 10 suspend $yield
              ref.func $a return_call_ref $ft)
            (func $a (result i32) i32.const 30)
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
              unreachable))"#,
        // `$gen` is func0, `$a` func1, `run` func2.
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 40);",
    );
}

#[test]
fn call_ref_and_call_indirect_to_same_typed_function_skip_the_step_function() {
    // Same shape through `call_ref` inside the body and `call_indirect` from the
    // driver: both dispatch on `$ft`, whose reachable set must exclude `$gen`.
    // The body yields 10 then returns `$a()` + 5 = 35; the driver adds the
    // indirect `$a()` = 30: 10 + 35 + 30 = 75.
    compile_run(
        "cont_dispatch_skips_step_call_ref",
        r#"(module
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (table 1 funcref)
            (elem (i32.const 0) $a)
            (elem declare func $gen)
            (func $gen (result i32)
              i32.const 10 suspend $yield
              ref.func $a call_ref $ft
              i32.const 5 i32.add)
            (func $a (result i32) i32.const 30)
            (func (export "run") (result i32)
              (local $acc i32) (local $k (ref null $ct))
              ref.func $gen cont.new $ct local.set $k
              (loop $again
                (block $on_yield (result i32 (ref $ct))
                  local.get $k resume $ct (on $yield $on_yield)
                  local.get $acc i32.add
                  i32.const 0 call_indirect (type $ft) i32.add
                  return)
                local.set $k
                local.get $acc i32.add local.set $acc
                br $again)
              unreachable))"#,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 75);",
    );
}

#[test]
fn generated_continuation_code_carries_no_type_argument() {
    // The declared continuation type is not needed at run time (handles are
    // type-erased), so neither the `cont_*` helpers nor `StepResult::Switch` may
    // thread it through.
    let files = common::transpile_files(
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (func $gen (result i32) i32.const 42)
            (func (export "f") (result i32)
              ref.func $gen cont.new $ct ref.is_null))"#,
        0,
    );
    let src: String = files.iter().map(|f| f.code.as_str()).collect();
    assert!(src.contains("pub fn cont_new(&mut self, __funcidx: u32) -> u32"));
    assert!(src.contains("Switch { tag: u32, target: u32, args: Vec<i64> }"));
    assert!(!src.contains("__ty"), "vestigial type argument remains");
}

/// The driver shared by the frame-state tests below: resumes `$gen` until it returns,
/// summing every yielded value and the final result.
const SUM_DRIVER: &str = r#"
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
              unreachable)"#;

#[test]
fn v128_locals_survive_a_suspend_and_are_independent() {
    // The frame must save and restore every v128 local: one set before the suspend and left
    // alone (lane 2 = 30), one set before and overwritten after (lane 1 = 2000). Yielded 5
    // -> 5 + 30 + 2000 = 2035; a lost, zeroed or aliased vector gives something else.
    let wat = format!(
        r#"(module
            (elem declare func $gen)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $gen (result i32)
              (local $a v128) (local $b v128)
              (local.set $a (v128.const i32x4 10 20 30 40))
              (local.set $b (v128.const i32x4 100 200 300 400))
              i32.const 5 suspend $yield
              (local.set $b (v128.const i32x4 1000 2000 3000 4000))
              (i32x4.extract_lane 2 (local.get $a))
              (i32x4.extract_lane 1 (local.get $b))
              i32.add)
            {SUM_DRIVER})"#
    );
    compile_run(
        "cont_v128_across_suspend",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func1(), 2035);",
    );
}

#[test]
fn a_v128_tag_payload_is_refused_by_name() {
    // Only scalar payloads cross a suspend; a v128 one must fail loudly, never mis-lower.
    let wasm = wat::parse_str(
        r#"(module
            (elem declare func $gen)
            (type $ft (func))
            (type $ct (cont $ft))
            (tag $yield (param v128))
            (func $gen (suspend $yield (v128.const i32x4 10 20 30 40)))
            (func (export "run") (drop (cont.new $ct (ref.func $gen)))))"#,
    )
    .unwrap();
    let err = wasm2rs::transpile(&wasm).unwrap_err();
    assert!(
        matches!(&err, wasm2rs::TranspileError::InFunction { source, .. }
            if source.to_string().contains("continuation value type V128")),
        "{err:?}"
    );
}

#[test]
fn a_funcref_local_survives_a_suspend_and_stays_non_null() {
    // A reference-typed local must come back from the saved frame as the same handle:
    // non-null after the suspend (is_null = 0) and still callable through `call_ref`.
    let wat = format!(
        r#"(module
            (elem declare func $gen $seven)
            (type $ft (func (result i32)))
            (type $ct (cont $ft))
            (tag $yield (param i32))
            (func $seven (result i32) i32.const 7)
            (func $gen (result i32)
              (local $r (ref null $ft))
              (local.set $r (ref.func $seven))
              i32.const 100 suspend $yield
              (ref.is_null (local.get $r))
              (call_ref $ft (local.get $r))
              i32.add)
            {SUM_DRIVER})"#
    );
    compile_run(
        "cont_funcref_across_suspend",
        &wat,
        "let mut inst = Instance::new(); assert_eq!(inst.func2(), 107);",
    );
}

/// Compile a module that has no continuation body, so its stack-switching instructions can only
/// ever meet a null reference, and check that running `func0` traps on it.
fn traps_on_a_null_continuation(name: &str, wat: &str) {
    compile_run(
        name,
        wat,
        "let mut inst = Instance::new(); assert_eq!(wasm2rs_catch(|| inst.func0()), \
         Err(Wasm2RsError::Trap(Wasm2RsTrap::NullReference)));",
    );
}

#[test]
fn resume_in_a_module_that_creates_no_continuation_traps() {
    traps_on_a_null_continuation(
        "cont_none_resume",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (memory 1)
            (func (export "run") (resume $ct (ref.null $ct))))"#,
    );
}

#[test]
fn resume_throw_in_a_module_that_creates_no_continuation_traps() {
    traps_on_a_null_continuation(
        "cont_none_resume_throw",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (tag $e)
            (memory 1)
            (func (export "run") (resume_throw $ct $e (ref.null $ct))))"#,
    );
}

#[test]
fn cont_bind_in_a_module_that_creates_no_continuation_traps() {
    traps_on_a_null_continuation(
        "cont_none_bind",
        r#"(module
            (type $ft (func (param i32)))
            (type $ct (cont $ft))
            (type $ft0 (func))
            (type $ct0 (cont $ft0))
            (memory 1)
            (func (export "run")
              (drop (cont.bind $ct $ct0 (i32.const 1) (ref.null $ct)))))"#,
    );
}

#[test]
fn cont_new_of_a_null_funcref_without_any_continuation_body_traps() {
    traps_on_a_null_continuation(
        "cont_none_new",
        r#"(module
            (type $ft (func))
            (type $ct (cont $ft))
            (memory 1)
            (func (export "run") (drop (cont.new $ct (ref.null $ft)))))"#,
    );
}
