//! Tests for the opt-in `TranspileOptions::epoch` interruption.
//!
//! The host bumps a shared atomic; every loop iteration and the entry of every defined function
//! with a loop or a call compares it to the instance's deadline and raises `EpochDeadline` once
//! `epoch >= deadline`. Off by default, so the plain output must not mention it.

use std::process::Command;
use wasm2rs::TranspileOptions;

use crate::common;

const MODULE: &str = r#"(module
    (func (export "spin") (loop $l (br $l)))
    (func $answer (export "answer") (result i32) i32.const 42)
    (func (export "ask") (result i32) (call $answer))
    (func (export "sum") (param i32) (result i32) (local i32)
      (loop $l
        (local.set 1 (i32.add (local.get 1) (local.get 0)))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br_if $l (local.get 0)))
      local.get 1))"#;

fn opts(epoch: bool, fuel: bool, typed: bool) -> TranspileOptions {
    TranspileOptions::default()
        .with_epoch(epoch)
        .with_fuel(fuel)
        .with_typed_traps(typed)
        .with_named_exports(true)
}

fn transpile(wat: &str, epoch: bool, fuel: bool, typed: bool) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    wasm2rs::transpile_with_options(&wasm, &opts(epoch, fuel, typed)).expect("transpile ok")
}

#[test]
fn epoch_is_off_by_default_and_leaves_no_trace() {
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let plain = wasm2rs::transpile_with_options(
        &wasm,
        &TranspileOptions::default().with_named_exports(true),
    )
    .expect("transpile ok");
    assert_eq!(plain, transpile(MODULE, false, false, true));
    assert!(!plain.contains("epoch"), "epoch leaked into plain output");
}

/// Runs `main_body` against the transpiled module, once with string traps and once with
/// typed traps; `expect_epoch_trap` asserts the trap raised by the closure.
fn run(name: &str, wat: &str, main_body: &str) {
    for typed in [false, true] {
        let payload = if typed {
            "if let Some(t) = payload.downcast_ref::<Wasm2RsTrap>() {
        assert_eq!(*t, Wasm2RsTrap::EpochDeadline);
        return;
    }"
        } else {
            ""
        };
        let helper = format!(
            r#"
#[allow(dead_code)]
fn expect_epoch_trap<R>(f: impl FnOnce() -> R) {{
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {{}}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    let payload = match r {{ Err(p) => p, Ok(_) => panic!("expected an epoch trap") }};
    {payload}
    let msg = payload.downcast_ref::<&str>().map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_default();
    assert!(msg.contains("epoch deadline reached"), "unexpected trap: {{msg}}");
}}
"#
        );
        let generated = transpile(wat, true, false, typed);
        let program = format!("{generated}\n{helper}\nfn main() {{\n{main_body}\n}}\n");
        let bin = common::build(&format!("{name}_typed_{typed}"), &program);
        let status = Command::new(&bin).status().expect("run generated binary");
        assert!(status.success(), "{name} (typed_traps: {typed}) failed");
    }
}

#[test]
fn a_reached_deadline_traps_at_the_next_checkpoint() {
    run(
        "epoch_reached",
        MODULE,
        "let mut m = Instance::new();
         assert_eq!(m.epoch_deadline(), u64::MAX);
         assert_eq!(m.ask(), 42);
         m.set_epoch_deadline(1);
         assert_eq!(m.ask(), 42, \"epoch 0 is before deadline 1\");
         m.bump_epoch();
         expect_epoch_trap(|| m.ask());
         // A function with no call and no loop has no checkpoint and always finishes.
         assert_eq!(m.answer(), 42);
         expect_epoch_trap(|| m.sum(10));
         // Raising the deadline resumes a fresh call.
         m.set_epoch_deadline(2);
         assert_eq!(m.sum(10), 55);",
    );
}

#[test]
fn a_timer_thread_interrupts_an_infinite_loop() {
    run(
        "epoch_timer",
        MODULE,
        "let mut m = Instance::new();
         m.set_epoch_deadline(1);
         let handle = m.epoch();
         let timer = std::thread::spawn(move || {
             std::thread::sleep(std::time::Duration::from_millis(50));
             handle.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         });
         expect_epoch_trap(|| m.spin());
         timer.join().unwrap();",
    );
}

#[test]
fn fuel_and_epoch_combine_and_trap_independently() {
    let helper = r#"
fn trap_text<R>(f: impl FnOnce() -> R) -> String {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    match r.err().expect("expected a trap").downcast::<Wasm2RsTrap>() {
        Ok(t) => t.to_string(),
        Err(_) => panic!("not typed"),
    }
}
"#;
    let generated = transpile(MODULE, true, true, true);
    let program = format!(
        "{generated}\n{helper}\nfn main() {{
         let mut m = Instance::new();
         m.set_fuel(10);
         assert!(trap_text(|| m.spin()).contains(\"fuel\"));
         m.set_fuel(u64::MAX);
         m.set_epoch_deadline(1);
         m.bump_epoch();
         assert!(trap_text(|| m.spin()).contains(\"epoch\"));
         // Both limits exhausted: the fuel check runs first.
         m.set_fuel(0);
         assert!(trap_text(|| m.spin()).contains(\"fuel\"));
}}\n"
    );
    let bin = common::build("epoch_with_fuel", &program);
    assert!(Command::new(&bin).status().expect("run").success());
}

// `run` returns at once rather than waiting: under `--epoch` a wait would trap on the same bump
// and race the child's abort for the exit code. The child raises a flag before it spins.
const SPAWN_MODULE: &str = r#"(module
    (import "env" "memory" (memory 1 1 shared))
    (import "wasi" "thread-spawn" (func $spawn (param i32) (result i32)))
    (func (export "wasi_thread_start") (param i32 i32)
      i32.const 0
      i32.const 1
      i32.atomic.store
      (loop $l (br $l)))
    (func (export "started") (result i32)
      i32.const 0
      i32.atomic.load)
    (func (export "run")
      i32.const 0
      call $spawn
      drop))"#;

#[test]
fn one_bump_interrupts_a_spinning_wasi_thread() {
    let generated = transpile(SPAWN_MODULE, true, false, true);
    let program = format!(
        "{generated}\nfn main() {{
         let mut m = Instance::new(SharedMemory::new(65536));
         m.set_epoch_deadline(1);
         m.run();
         // Bump only once the child has announced that it is about to spin.
         let started = std::time::Instant::now();
         while m.started() == 0 {{
             assert!(started.elapsed().as_secs() < 30, \"the child never started\");
             std::thread::yield_now();
         }}
         m.epoch().fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         // The child's trap aborts the process; reaching the end means it was never interrupted.
         std::thread::sleep(std::time::Duration::from_secs(10));
}}\n"
    );
    let bin = common::build("epoch_spawn_spin", &program);
    let out = Command::new(&bin).output().expect("run");
    assert_eq!(
        out.status.code(),
        Some(134),
        "the child must trap, not hang"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("epoch deadline reached"));
}

#[test]
fn an_export_named_like_the_epoch_api_is_renamed_only_with_epoch() {
    let wat = r#"(module (func (export "epoch") (result i32) i32.const 5))"#;
    let wasm = wat::parse_str(wat).expect("valid wat");
    let base = TranspileOptions::default().with_named_exports(true);
    let plain = wasm2rs::transpile_with_options(&wasm, &base).expect("transpile ok");
    assert!(plain.contains("pub fn epoch("));
    let with = wasm2rs::transpile_with_options(&wasm, &base.clone().with_epoch(true)).expect("ok");
    assert!(with.contains("pub fn epoch_(&mut self) -> i32"), "{with}");
}

#[test]
fn a_loop_in_a_flattened_function_is_still_checked() {
    let wasm = wat::parse_str(MODULE).expect("valid wat");
    let generated =
        wasm2rs::transpile_with_options(&wasm, &opts(true, false, true).with_split_dispatch(1))
            .expect("transpile ok");
    let program = format!(
        "{generated}\nfn main() {{ let mut m = Instance::new(); m.set_epoch_deadline(1); \
         m.bump_epoch(); \
         let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.spin())); \
         assert!(r.is_err()); }}"
    );
    let bin = common::build("epoch_split_dispatch", &program);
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
fn a_module_with_continuations_is_interruptible() {
    run(
        "epoch_continuations",
        CONT_MODULE,
        "let mut m = Instance::new();
         m.set_epoch_deadline(1);
         assert_eq!(m.once(), 7);
         m.bump_epoch();
         expect_epoch_trap(|| m.once());
         // A timer thread interrupts a loop inside a resumed step function.
         m.set_epoch_deadline(2);
         let handle = m.epoch();
         let timer = std::thread::spawn(move || {
             std::thread::sleep(std::time::Duration::from_millis(50));
             handle.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         });
         expect_epoch_trap(|| m.spin());
         timer.join().unwrap();",
    );
}

#[test]
fn a_trap_at_the_entry_of_a_switch_target_frees_the_switcher() {
    // `$a` has the host advance the epoch, so the deadline is reached as `$b` is
    // entered and `$b` never runs: nothing else holds a reference to `$a`.
    run(
        "epoch_switch_entry",
        r#"(module
    (import "env" "bump" (func $bump))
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
      call $bump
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
      resume $ca (on $t switch)))"#,
        "use std::sync::atomic::Ordering::Relaxed;
         struct Host(Option<std::sync::Arc<std::sync::atomic::AtomicU64>>);
         impl Imports for Host {
             fn import0(&mut self) { if let Some(e) = &self.0 { e.fetch_add(1, Relaxed); } }
         }
         let mut m = Instance::new(Host(None));
         m.imports.0 = Some(m.epoch());
         m.init();
         for _ in 0..1_000 {
             m.set_epoch_deadline(m.epoch().load(Relaxed) + 1);
             expect_epoch_trap(|| m.run());
         }
         assert!(m.conts.len() <= 64, \"table grew to {}\", m.conts.len());
         m.imports.0 = None;
         m.set_epoch_deadline(u64::MAX);
         assert_eq!(m.run(), 10);",
    );
}

/// A module whose `run` blocks in `poll_oneoff` on a 60 s relative monotonic clock.
fn blocked_poll_module() -> String {
    let mut sub = [0u8; 48];
    sub[16..20].copy_from_slice(&1u32.to_le_bytes());
    sub[24..32].copy_from_slice(&60_000_000_000u64.to_le_bytes());
    let bytes: String = sub.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
            (import "wasi_snapshot_preview1" "poll_oneoff"
              (func $poll (param i32 i32 i32 i32) (result i32)))
            (memory 1)
            (data (i32.const 0) "{bytes}")
            (func (export "run") (result i32)
              i32.const 0 i32.const 512 i32.const 1 i32.const 1024
              call $poll))"#
    )
}

const BUMP_AFTER_50MS: &str = "let handle = m.epoch();
         let timer = std::thread::spawn(move || {
             std::thread::sleep(std::time::Duration::from_millis(50));
             handle.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         });
         let start = std::time::Instant::now();";

#[test]
fn a_bump_interrupts_a_blocked_poll_oneoff() {
    run(
        "epoch_blocked_poll",
        &blocked_poll_module(),
        &format!(
            "let mut m = Instance::new();
         m.set_epoch_deadline(1);
         {BUMP_AFTER_50MS}
         expect_epoch_trap(|| m.run());
         assert!(start.elapsed() < std::time::Duration::from_secs(10), \"not interrupted\");
         timer.join().unwrap();"
        ),
    );
}

// With no clock subscription, only the descriptor or the deadline can end the wait.
#[cfg(unix)]
#[test]
fn a_bump_interrupts_a_poll_oneoff_waiting_on_a_descriptor() {
    let mut sub = [0u8; 48];
    sub[8] = 1; // fd_read
    sub[16..20].copy_from_slice(&4u32.to_le_bytes());
    let bytes: String = sub.iter().map(|b| format!("\\{b:02x}")).collect();
    let wat = format!(
        r#"(module
            (import "wasi_snapshot_preview1" "path_open"
              (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "poll_oneoff"
              (func $poll (param i32 i32 i32 i32) (result i32)))
            (memory 1)
            (data (i32.const 0) "{bytes}")
            (data (i32.const 100) "p")
            (func (export "open") (result i32)
              (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 1)
                        (i32.const 0) (i64.const 66) (i64.const 0) (i32.const 4) (i32.const 300)))
            (func (export "run") (result i32)
              i32.const 0 i32.const 512 i32.const 1 i32.const 1024
              call $poll))"#
    );
    let dir = common::scratch_dir("epoch_blocked_fd_poll");
    run(
        "epoch_blocked_fd_poll",
        &wat,
        &format!(
            r#"std::env::set_current_dir({dir:?}).unwrap();
         let _ = std::fs::remove_file("p");
         assert!(std::process::Command::new("mkfifo").arg("p").status().unwrap().success());
         // a missed bump would block forever
         std::thread::spawn(|| {{
             std::thread::sleep(std::time::Duration::from_secs(30));
             std::process::abort();
         }});
         let mut m = Instance::new();
         assert_eq!(m.open(), 0);
         m.set_epoch_deadline(1);
         {BUMP_AFTER_50MS}
         expect_epoch_trap(|| m.run());
         assert!(start.elapsed() >= std::time::Duration::from_millis(50));
         timer.join().unwrap();"#
        ),
    );
}

#[test]
fn a_bump_interrupts_a_blocked_atomic_wait() {
    let wat = r#"(module
        (memory 1 1 shared)
        (func (export "run") (result i32)
          i32.const 0 i32.const 0 i64.const -1 memory.atomic.wait32))"#;
    run(
        "epoch_blocked_wait",
        wat,
        &format!(
            "let mut m = Instance::new();
         m.set_epoch_deadline(1);
         {BUMP_AFTER_50MS}
         expect_epoch_trap(|| m.run());
         assert!(start.elapsed() < std::time::Duration::from_secs(10), \"not interrupted\");
         timer.join().unwrap();"
        ),
    );
}

#[test]
fn a_wait_that_ends_before_the_deadline_is_unaffected() {
    let wat = r#"(module
        (memory 1 1 shared)
        (func (export "timed_out") (result i32)
          i32.const 0 i32.const 0 i64.const 30000000 memory.atomic.wait32)
        (func (export "mismatch") (result i32)
          i32.const 0 i32.const 1 i64.const -1 memory.atomic.wait32))"#;
    run(
        "epoch_wait_unaffected",
        wat,
        "let mut m = Instance::new();
         m.set_epoch_deadline(5);
         assert_eq!(m.timed_out(), 2);
         assert_eq!(m.mismatch(), 1);",
    );
}

#[test]
fn a_shared_memory_module_that_never_waits_still_builds_with_epoch() {
    let wat = r#"(module
        (memory 1 1 shared)
        (func (export "load") (result i32) i32.const 0 i32.atomic.load))"#;
    run(
        "epoch_shared_no_wait",
        wat,
        "let mut m = Instance::new(); assert_eq!(m.load(), 0);",
    );
}

/// A module whose `run` reads fd 0 into offset 16 (capacity 9) and returns the errno; the
/// byte count is stored at offset 8.
const READ_STDIN: &str = r#"(module
    (import "wasi_snapshot_preview1" "fd_read"
      (func $read (param i32 i32 i32 i32) (result i32)))
    (memory 1)
    (data (i32.const 0) "\10\00\00\00\09\00\00\00")
    (func (export "run") (result i32)
      (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8))))"#;

#[test]
fn a_bump_interrupts_a_blocked_stdin_read_without_losing_data() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;

    let helper = r#"
fn expect_epoch_trap<R>(f: impl FnOnce() -> R) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    std::panic::set_hook(prev);
    assert!(r.is_err(), "expected an epoch trap");
}
fn main() {
    let mut m = Instance::new();
    m.set_epoch_deadline(1);
    let handle = m.epoch();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        handle.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let start = std::time::Instant::now();
    expect_epoch_trap(|| m.run());
    assert!(start.elapsed() < std::time::Duration::from_secs(10), "not interrupted");
    timer.join().unwrap();
    println!("trapped");
    // The read the trap abandoned still owns stdin: the next call gets its bytes.
    m.set_epoch_deadline(2);
    assert_eq!(m.run(), 0);
    let n = u32::from_le_bytes([m.mem()[8], m.mem()[9], m.mem()[10], m.mem()[11]]) as usize;
    assert_eq!(&m.mem()[16..16 + n], b"hello\nwor");
    // The rest is read afresh, in order.
    assert_eq!(m.run(), 0);
    let n = u32::from_le_bytes([m.mem()[8], m.mem()[9], m.mem()[10], m.mem()[11]]) as usize;
    assert_eq!(&m.mem()[16..16 + n], b"ld\n");
}
"#;
    let generated = transpile(READ_STDIN, true, false, true);
    let bin = common::build("epoch_stdin_read", &format!("{generated}\n{helper}"));
    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn generated binary");
    let mut stdin = child.stdin.take().expect("child stdin");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("child stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read stdout");
    assert_eq!(line, "trapped\n");
    stdin.write_all(b"hello\nworld\n").expect("write stdin");
    drop(stdin);
    assert!(
        child.wait().expect("wait").success(),
        "stdin epoch child failed"
    );
}

#[test]
fn the_epoch_check_moves_into_the_arm_that_calls_or_loops() {
    let wat = r#"(module
        (func $fib (export "fib") (param i32) (result i32)
          (if (result i32) (i32.lt_s (local.get 0) (i32.const 2))
            (then (local.get 0))
            (else (i32.add
              (call $fib (i32.sub (local.get 0) (i32.const 1)))
              (call $fib (i32.sub (local.get 0) (i32.const 2)))))))
        (func $forever (export "forever") (param i32) (result i32)
          (if (result i32) (local.get 0)
            (then (i32.const 1))
            (else (call $forever (local.get 0))))))"#;
    run(
        "epoch_path",
        wat,
        "let mut m = Instance::new();
         m.set_epoch_deadline(0);
         // The base case calls nothing, so it runs even past the deadline.
         assert_eq!(m.fib(1), 1);
         expect_epoch_trap(|| m.fib(2));
         expect_epoch_trap(|| m.forever(0));
         m.set_epoch_deadline(u64::MAX);
         assert_eq!(m.fib(10), 55);
         // A bump past the deadline interrupts a recursion that never ends.
         m.set_epoch_deadline(1);
         m.bump_epoch();
         expect_epoch_trap(|| m.forever(0));",
    );
}

#[test]
fn a_path_that_leaves_through_a_leading_block_is_not_checked_and_the_rest_still_is() {
    let wat = r#"(module
        (func $fib (export "fib") (param i32) (result i32)
          (block
            (br_if 0 (i32.ge_s (local.get 0) (i32.const 2)))
            (return (local.get 0)))
          (i32.add
            (call $fib (i32.sub (local.get 0) (i32.const 1)))
            (call $fib (i32.sub (local.get 0) (i32.const 2)))))
        (func $forever (export "forever") (param i32) (result i32)
          (block
            (br_if 0 (local.get 0))
            (return (i32.const 1)))
          (call $forever (local.get 0))))"#;
    run(
        "epoch_sink",
        wat,
        "let mut m = Instance::new();
         m.set_epoch_deadline(1);
         m.bump_epoch();
         // The base case runs past the deadline; the recursing path traps.
         assert_eq!(m.fib(1), 1);
         expect_epoch_trap(|| m.fib(2));
         m.set_epoch_deadline(u64::MAX);
         assert_eq!(m.fib(10), 55);
         let handle = m.epoch();
         m.set_epoch_deadline(1);
         let timer = std::thread::spawn(move || {
             std::thread::sleep(std::time::Duration::from_millis(50));
             handle.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
         });
         expect_epoch_trap(|| m.forever(1));
         timer.join().unwrap();",
    );
}
