//! Deeply nested control flow is emitted as a flat `loop { match pc { … } }`
//! dispatch instead of nested Rust, so its rendered nesting cannot overflow
//! rustc's recursive-descent parser. These tests pin that a function past the
//! nesting threshold (a) flattens (its output carries the dispatch markers and
//! its indentation stays bounded, not proportional to the wasm depth) and
//! (b) still computes the same result once compiled and run.

use crate::common;

use common::compile_run;

/// The deepest indentation (leading spaces) of any line in `source`.
fn max_indent(source: &str) -> usize {
    source
        .lines()
        .map(|line| line.len() - line.trim_start().len())
        .max()
        .unwrap_or(0)
}

/// A function whose body nests `depth` `block`s, each incrementing a local by
/// one and guarding a never-taken `br_if` (so every block is a real branch
/// target). The function returns the accumulated count, i.e. `depth`.
fn nested_increment_blocks(depth: usize) -> String {
    let mut body = String::new();
    for _ in 0..depth {
        body.push_str(
            "(block (local.set 0 (i32.add (local.get 0) (i32.const 1))) (br_if 0 (i32.const 0))\n",
        );
    }
    body.push_str(&")".repeat(depth));
    format!("(module (func (export \"f\") (result i32) (local i32)\n{body}\n(local.get 0)))")
}

#[test]
fn deeply_nested_blocks_flatten_and_run() {
    let depth = 50; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = nested_increment_blocks(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    // The deep function is flattened, not rendered as nested labelled loops.
    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    // Nested rendering would indent ~4 spaces per level (~200 for depth 50); the
    // flat form's nesting is a small constant regardless of wasm depth.
    assert!(
        max_indent(&source) < 40,
        "flat output should have bounded indentation, got {}",
        max_indent(&source)
    );

    compile_run(
        "flatten_blocks",
        &wat,
        &format!("assert_eq!(func0(), {depth});"),
    );
}

/// A countdown loop (`sum = depth + (depth-1) + … + 1`) wrapped in `depth`
/// `block`s so the whole function nests past the flatten threshold while still
/// exercising a `loop`, an unconditional `br` (continue) and a value-carrying
/// `br_if` inside the flat dispatch.
fn wrapped_countdown_loop(depth: usize) -> String {
    let inner = "\
(block $done
  (loop $lp
    (br_if $done (i32.eqz (local.get $i)))
    (local.set $sum (i32.add (local.get $sum) (local.get $i)))
    (local.set $i (i32.sub (local.get $i) (i32.const 1)))
    (br $lp)))";
    let open = "(block ".repeat(depth);
    let close = ")".repeat(depth);
    format!(
        "(module (func (export \"g\") (result i32) (local $i i32) (local $sum i32)\n\
         (local.set $i (i32.const {depth}))\n\
         {open}{inner}{close}\n\
         (local.get $sum)))"
    )
}

#[test]
fn deep_wrapped_loop_flattens_and_runs() {
    let depth = 45; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = wrapped_countdown_loop(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    assert!(max_indent(&source) < 40, "flat output should stay bounded");

    let expected = depth * (depth + 1) / 2; // 45 + 44 + … + 1 = 1035
    compile_run(
        "flatten_loop",
        &wat,
        &format!("assert_eq!(func0(), {expected});"),
    );
}

/// A function nesting `depth` `if`/`else`s in the (always-taken) `then` arm,
/// each incrementing a local; the `else` arm (never taken) decrements. Returns
/// the accumulated count, i.e. `depth`.
fn nested_if_else(depth: usize) -> String {
    let mut inner = String::new();
    for _ in 0..depth {
        inner = format!(
            "(if (i32.const 1) \
               (then (local.set 0 (i32.add (local.get 0) (i32.const 1))) {inner}) \
               (else (local.set 0 (i32.sub (local.get 0) (i32.const 1)))))"
        );
    }
    format!("(module (func (export \"f\") (result i32) (local i32)\n{inner}\n(local.get 0)))")
}

/// Whether `source` has a flattened function whose inner leaf loop is emitted as
/// a real labelled Rust `loop` (`'lN: loop {`) — a structured back-edge — rather
/// than a `pc = <header>; continue 'sm` re-dispatch through the `match pc`. A
/// flattened body otherwise only ever uses the `'sm` dispatch label, so any
/// `'lN: loop {` line is the leaf-loop specialisation.
fn has_structured_inner_loop(source: &str) -> bool {
    source.lines().any(|line| {
        let t = line.trim_start();
        t.starts_with("'l") && t.contains(": loop {")
    })
}

#[test]
fn flattened_leaf_loop_uses_direct_continue() {
    // A `loop` with no nested regions (a "leaf loop") wrapped in a deep block nest
    // is flattened overall, but its back-edge (`br $lp`) should become a direct
    // `continue 'lN` of a real nested `loop` — a predictable direct branch —
    // instead of `pc = <header>; continue 'sm` back through the jump-table
    // dispatch. Profiling the real googlesql parser showed that dispatch's
    // indirect branch and the surrounding stack spills dominate per-parse cost.
    let depth = 45; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = wrapped_countdown_loop(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    // The wrapping blocks still push the function past the flatten threshold.
    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    // The leaf loop itself is de-dispatched into a structured labelled loop whose
    // back-edge is a direct `continue`.
    assert!(
        has_structured_inner_loop(&source),
        "leaf loop should be a structured 'lN: loop with a direct continue:\n{source}"
    );
    // Nesting stays bounded: the specialisation adds only one level.
    assert!(max_indent(&source) < 40, "flat output should stay bounded");

    let expected = depth * (depth + 1) / 2; // 45 + 44 + … + 1 = 1035
    compile_run(
        "flatten_leaf_loop_continue",
        &wat,
        &format!("assert_eq!(func0(), {expected});"),
    );
}

/// A loop with a *nested* `if` in its body (subtree depth 1, so not a leaf loop)
/// wrapped in a deep block nest. The whole function flattens, but the loop is
/// still structured — its nested `if` renders as real `if { … }` inside the
/// `'lN: loop`, and the back-edge is a direct `continue` — so per-iteration
/// branches avoid the jump-table dispatch. Sums the odd values in `[1, depth]`.
fn wrapped_loop_with_if(depth: usize) -> String {
    let inner = "\
(block $done
  (loop $lp
    (br_if $done (i32.eqz (local.get $i)))
    (if (i32.rem_u (local.get $i) (i32.const 2))
      (then (local.set $sum (i32.add (local.get $sum) (local.get $i)))))
    (local.set $i (i32.sub (local.get $i) (i32.const 1)))
    (br $lp)))";
    let open = "(block ".repeat(depth);
    let close = ")".repeat(depth);
    format!(
        "(module (func (export \"h\") (result i32) (local $i i32) (local $sum i32)\n\
         (local.set $i (i32.const {depth}))\n\
         {open}{inner}{close}\n\
         (local.get $sum)))"
    )
}

#[test]
fn flattened_non_leaf_loop_structures_nested_if() {
    let depth = 45; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = wrapped_loop_with_if(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    // Still flattened overall (the wrapping blocks exceed the threshold).
    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    // The loop is structured even though its body nests an `if` — a leaf-only
    // specialisation would have left it as pc-dispatch with no `'lN: loop`.
    assert!(
        has_structured_inner_loop(&source),
        "non-leaf loop should be structured with a nested if:\n{source}"
    );
    assert!(
        max_indent(&source) < 60,
        "bounded nesting for a depth-1 loop"
    );

    // Sum of odd numbers in [1, 45] = 1 + 3 + … + 45 = 23^2 = 529.
    let odds = (1..=depth).filter(|n| n % 2 == 1).sum::<usize>();
    compile_run(
        "flatten_non_leaf_loop",
        &wat,
        &format!("assert_eq!(func0(), {odds});"),
    );
}

/// Count dispatch arms whose entire body is a single unconditional `pc = N;`
/// jump — pure forwarding states with no side effect. Edge-contraction should
/// redirect every edge to such a state straight to its destination and drop the
/// state, so none of these arms survive in a contracted dispatch.
fn trivial_jump_arms(source: &str) -> usize {
    source
        .lines()
        .collect::<Vec<_>>()
        .windows(3)
        .filter(|w| {
            let body = w[1].trim();
            w[0].trim_end().ends_with("=> {")
                && w[2].trim() == "}"
                && body
                    .strip_prefix("pc = ")
                    .and_then(|r| r.strip_suffix(';'))
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .count()
}

#[test]
fn flattened_dispatch_contracts_trivial_pc_jumps() {
    // A deep block nest lowers to many pure `pc = N;` forwarding states (each
    // block boundary is one). They cost a jump-table round-trip each at runtime,
    // and profiling the googlesql parser showed ~40% of its dispatch arms were
    // exactly these. Edge-contraction folds them away: an edge to a pure jump is
    // redirected to the jump's destination and the state is dropped.
    let depth = 60; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = nested_increment_blocks(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    assert_eq!(
        trivial_jump_arms(&source),
        0,
        "pure pc-forwarding arms should be contracted away:\n{source}"
    );

    compile_run(
        "flatten_contract",
        &wat,
        &format!("assert_eq!(func0(), {depth});"),
    );
}

/// A `depth`-deep nest of plain `block`s (no branches), each incrementing a
/// local by one before entering the next. Every block boundary is a state that
/// runs its `local.set` then unconditionally falls through to the next — a pure
/// single-successor chain. Returns the accumulated count, i.e. `depth`.
fn nested_side_effect_blocks(depth: usize) -> String {
    let mut body = String::new();
    for _ in 0..depth {
        body.push_str("(block (local.set 0 (i32.add (local.get 0) (i32.const 1)))\n");
    }
    body.push_str(&")".repeat(depth));
    format!("(module (func (export \"f\") (result i32) (local i32)\n{body}\n(local.get 0)))")
}

/// Count `match pc` dispatch arms: lines of the form `<state> => {`.
fn dispatch_arm_count(source: &str) -> usize {
    source
        .lines()
        .filter(|line| {
            line.trim()
                .strip_suffix("=> {")
                .map(str::trim_end)
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .count()
}

#[test]
fn flattened_dispatch_fuses_single_successor_chains() {
    // A deep nest of side-effecting blocks with no branches lowers to a long
    // straight-line chain of states: each runs one `local.set` then falls
    // through to the next. Edge-contraction cannot fold them (they are not pure
    // forwarders — each has a side effect), but chain fusion inlines each into
    // its unique predecessor, collapsing the whole chain into a handful of arms.
    let depth = 60; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = nested_side_effect_blocks(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    // The chain of `depth` side-effect states fuses down to far fewer arms; a
    // handful survive (entry plus any join/return). Without fusion there would be
    // at least one arm per block boundary.
    let arms = dispatch_arm_count(&source);
    assert!(
        arms < depth / 2,
        "single-successor chain should fuse to few arms, got {arms} for depth {depth}:\n{source}"
    );

    compile_run(
        "flatten_fuse_chain",
        &wat,
        &format!("assert_eq!(func0(), {depth});"),
    );
}

#[test]
fn deeply_nested_if_else_flattens_and_runs() {
    let depth = 50; // > FLATTEN_DEPTH_THRESHOLD (40)
    let wat = nested_if_else(depth);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    assert!(max_indent(&source) < 40, "flat output should stay bounded");

    compile_run(
        "flatten_if_else",
        &wat,
        &format!("assert_eq!(func0(), {depth});"),
    );
}

/// A `br_table` switch (selector 0 → 10, otherwise → 20) wrapped in `depth`
/// `block`s so the function nests past the flatten threshold while exercising a
/// `br_table` inside the flat dispatch.
fn wrapped_br_table(depth: usize) -> String {
    let inner = "(block $a (block $b (br_table $a $b (local.get 0))) \
                 (return (i32.const 20))) (return (i32.const 10))";
    let open = "(block ".repeat(depth);
    let close = ")".repeat(depth);
    format!(
        "(module (func (export \"sw\") (param i32) (result i32)\n{open}{inner}{close}\n(unreachable)))"
    )
}

#[test]
fn deep_br_table_flattens_and_runs() {
    let wat = wrapped_br_table(45); // 45 + 2 nested > FLATTEN_DEPTH_THRESHOLD (40)
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        source.contains("match pc {"),
        "expected a flat dispatch loop:\n{source}"
    );
    assert!(max_indent(&source) < 40, "flat output should stay bounded");

    compile_run(
        "flatten_br_table",
        &wat,
        "assert_eq!(func0(0), 10);\nassert_eq!(func0(1), 20);\nassert_eq!(func0(7), 20);",
    );
}

#[test]
fn very_deep_function_compiles_with_default_stack() {
    // A nesting depth far past what rustc's recursive-descent parser tolerates
    // as nested Rust (deeply nested `loop`s overflow its stack — see RESEARCH.md
    // Phase 4, which hit a SIGBUS on the real googlesql module). Flattened, the
    // rendered nesting is a small constant, so `rustc` compiles it with its
    // default stack (the `compile_run` below uses a plain `rustc`). This is the
    // permanent fix the flattening was built for.
    //
    // The transpiler side still recurses on the input's nesting (the `wat`
    // parser and the flat lowering), which a real `.wasm` binary reaches through
    // the iterative `wasmparser`; here the deep `wat` is parsed on a large-stack
    // thread so the test does not depend on `RUST_MIN_STACK`.
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(|| {
            let depth = 1500;
            let wat = nested_increment_blocks(depth);
            let wasm = wat::parse_str(&wat).expect("valid wat");
            let source = wasm2rs::transpile(&wasm).expect("transpile ok");
            assert!(max_indent(&source) < 40, "flat output should stay bounded");
            compile_run(
                "flatten_very_deep",
                &wat,
                &format!("assert_eq!(func0(), {depth});"),
            );
        })
        .expect("spawn worker thread");
    handle.join().expect("deep transpile + compile succeeds");
}

#[test]
fn deep_transpile_is_stack_safe_on_a_small_stack() {
    // A library embedder calls `wasm2rs::transpile` directly on whatever thread
    // it runs on — it does not get the CLI's large-stack worker. The flattening
    // pipeline (`can_flatten`, the `Flattener` lowering) walks the control-nesting
    // tree, so it must not recurse proportionally to the input depth or a deeply
    // nested module would overflow an ordinary stack. This pins that a depth far
    // past any recursive stack budget transpiles on a small (1MB) stack.
    //
    // The `wat` text parser itself recurses on nesting, so the deep source is
    // parsed to wasm bytes on a large-stack thread first (a real `.wasm` reaches
    // the transpiler through the iterative `wasmparser`, not the text parser);
    // only `transpile` — the code under test — runs on the small stack.
    let depth = 6000;
    let wat = nested_increment_blocks(depth);
    let build = std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || wat::parse_str(&wat).expect("valid wat"))
        .expect("spawn build thread");
    let wasm: Vec<u8> = build.join().expect("wat parses");

    let transpile = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let source = wasm2rs::transpile(&wasm).expect("transpile ok");
            assert!(source.contains("match pc {"), "the deep function flattens");
            assert!(max_indent(&source) < 40, "flat output stays bounded");
        })
        .expect("spawn small-stack thread");
    transpile
        .join()
        .expect("deep transpile does not overflow a small stack");
}

#[test]
fn shallow_function_stays_nested() {
    // A modestly nested function keeps its readable nested form.
    let wat = nested_increment_blocks(3);
    let wasm = wat::parse_str(&wat).expect("valid wat");
    let source = wasm2rs::transpile(&wasm).expect("transpile ok");

    assert!(
        !source.contains("match pc {"),
        "a shallow function should not be flattened:\n{source}"
    );
    compile_run("flatten_shallow", &wat, "assert_eq!(func0(), 3);");
}

/// `body` nested in enough `block`s for its function to be flattened, between
/// never-taken branches so that its values live across dispatch arms.
fn deeply(body: &str) -> String {
    let split = "block i32.const 0 br_if 0 end";
    format!(
        "{}{split}\n{body}\n{split}{}",
        "block\n".repeat(45),
        "\nend".repeat(45)
    )
}

/// Compile and run `wat` with a single dispatch loop and split into parts: the
/// hoisted declarations and the split state struct must both type-check.
fn compile_run_flattened(name: &str, wat: &str, main_body: &str) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    for (suffix, split) in [("", 0), ("_split", 1)] {
        let generated = wasm2rs::transpile_with_options(
            &wasm,
            &wasm2rs::TranspileOptions::default().with_split_dispatch(split),
        )
        .expect("transpile ok");
        let dispatch = if split == 0 { "match pc {" } else { "st.pc" };
        assert!(
            generated.contains(dispatch),
            "expected {dispatch}:\n{generated}"
        );
        common::run_raw(
            &format!("{name}{suffix}"),
            &generated,
            &format!("fn main() {{\n{main_body}\n}}"),
        );
    }
}

#[test]
fn flattened_gc_reference_locals_compile() {
    let body = deeply("local.get $x ref.null i31 local.set $x local.set $y");
    let wat = format!(
        "(module (func (export \"f\") (result i32) (local $x i31ref) (local $y i31ref)
           i32.const 7 ref.i31 local.set $x
           {body}
           local.get $y i31.get_s local.get $x ref.is_null i32.add))"
    );
    compile_run_flattened("flatten_gc_local", &wat, "assert_eq!(func0(), 8);");
}

#[test]
fn flattened_gc_temporaries_used_inside_a_loop_compile() {
    let body = deeply(
        "loop $top
           call $mk
           block local.get $n i32.eqz br_if 0 end
           struct.get $s 0 local.get $acc i32.add local.set $acc
           local.get $n i32.const 1 i32.sub local.tee $n br_if $top
         end",
    );
    let wat = format!(
        "(module (type $s (struct (field i32)))
           (func $mk (result (ref null $s)) i32.const 5 struct.new $s)
           (func (export \"f\") (result i32) (local $n i32) (local $acc i32)
             i32.const 3 local.set $n
             {body}
             local.get $acc))"
    );
    compile_run_flattened("flatten_gc_loop", &wat, "assert_eq!(func1(), 15);");
}

#[test]
fn flattened_multi_value_call_returning_a_gc_reference_compiles() {
    let body = deeply("local.get $x call $two local.set $n local.set $y");
    let wat = format!(
        "(module (func $two (param i31ref) (result i31ref i32) local.get 0 i32.const 1)
           (func (export \"f\") (result i32) (local $x i31ref) (local $y i31ref) (local $n i32)
             i32.const 7 ref.i31 local.set $x
             {body}
             local.get $y i31.get_s local.get $n i32.add))"
    );
    compile_run_flattened("flatten_gc_multi", &wat, "assert_eq!(func1(), 8);");
}

#[test]
fn flattened_indirect_call_without_a_possible_target_compiles() {
    let body = deeply("local.get 0 call_indirect (type 0)");
    let wat = format!(
        "(module (type (func)) (table 1 funcref)
           (func (export \"f\") (param i32)\n{body}))"
    );
    compile_run_flattened(
        "flatten_indirect_no_target",
        &wat,
        "assert!(wasm2rs_catch(|| Instance::new().func0(0)).is_err());",
    );
}

/// A function that resumes a continuation of `arity` `i64` parameters from a
/// flattened body; the continuation adds up its arguments.
fn flattened_resume(arity: usize, handlers: &str) -> String {
    let params = "i64 ".repeat(arity);
    let args = "i64.const 1 ".repeat(arity);
    let sum: String = (1..arity)
        .map(|i| format!("local.get {i} i64.add "))
        .collect();
    let body = deeply(&format!(
        "{args} ref.func $g cont.new $k resume $k {handlers} local.set $out"
    ));
    format!(
        "(module (type $f (func (param {params}) (result i64))) (type $k (cont $f))
           (tag $sw (result i64))
           (func $g (type $f) local.get 0 {sum})
           (elem declare func $g)
           (func (export \"f\") (result i64) (local $out i64)
             {body}
             local.get $out))"
    )
}

#[test]
fn flattened_resume_compiles() {
    for (name, arity, handlers) in [
        ("flatten_resume_args", 2, ""),
        // Past the length up to which arrays implement `Default`.
        ("flatten_resume_many_args", 33, ""),
        ("flatten_resume_switch", 2, "(on $sw switch)"),
    ] {
        compile_run_flattened(
            name,
            &flattened_resume(arity, handlers),
            &format!("assert_eq!(Instance::new().func1(), {arity});"),
        );
    }
}

/// A loop parameter is copied into its own variable, which must not move a GC
/// reference out of the local it was read from.
#[test]
fn flattened_gc_loop_parameter_taken_from_a_local_compiles() {
    let body = deeply(
        "local.get $x loop (param i31ref) (result i31ref) end local.set $y
         local.get $x local.set $z",
    );
    let wat = format!(
        "(module (func (export \"f\") (result i32)
             (local $x i31ref) (local $y i31ref) (local $z i31ref)
           i32.const 7 ref.i31 local.set $x
           {body}
           local.get $y i31.get_s local.get $z i31.get_s i32.add))"
    );
    compile_run_flattened("flatten_gc_loop_param", &wat, "assert_eq!(func0(), 14);");
}

#[test]
fn flattened_atomic_results_used_after_a_block_boundary_compile() {
    for (name, shared) in [
        ("flatten_atomics_shared", "shared"),
        ("flatten_atomics_owned", ""),
    ] {
        let split = "block i32.const 0 br_if 0 end";
        let body = deeply(&format!(
            "i32.const 0 i32.const 5 i32.atomic.rmw.add {split} local.set $a
             i32.const 0 i32.const 5 i32.const 9 i32.atomic.rmw.cmpxchg {split} local.set $b
             i32.const 0 i32.atomic.load {split} local.set $c"
        ));
        let wat = format!(
            "(module (memory 1 1 {shared})
               (func (export \"f\") (result i32) (local $a i32) (local $b i32) (local $c i32)
                 {body}
                 local.get $a local.get $b i32.add local.get $c i32.add))"
        );
        compile_run_flattened(name, &wat, "assert_eq!(Instance::new().func0(), 14);");
    }
}

#[test]
fn flattened_resume_result_used_after_a_block_boundary_compiles() {
    let body = deeply(
        "ref.func $g cont.new $k resume $k
         block i32.const 0 br_if 0 end
         local.set $out",
    );
    let wat = format!(
        "(module (type $f (func (result i64))) (type $k (cont $f))
           (func $g (type $f) i64.const 7)
           (elem declare func $g)
           (func (export \"f\") (result i64) (local $out i64)
             {body}
             local.get $out))"
    );
    compile_run_flattened(
        "flatten_resume_result",
        &wat,
        "assert_eq!(Instance::new().func1(), 7);",
    );
}

#[test]
fn flattened_resume_handler_branching_out_of_a_block_compiles() {
    let body = deeply(
        "block $h (result i32 (ref $k))
           ref.func $g cont.new $k resume $k (on $t $h)
           unreachable
         end
         drop local.set $out",
    );
    let wat = format!(
        "(module (type $f (func)) (type $k (cont $f)) (tag $t (param i32))
           (func $g (type $f) i32.const 5 suspend $t)
           (elem declare func $g)
           (func (export \"f\") (result i32) (local $out i32)
             {body}
             local.get $out))"
    );
    compile_run_flattened(
        "flatten_resume_label_block",
        &wat,
        "assert_eq!(Instance::new().func1(), 5);",
    );
}

#[test]
fn flattened_resume_handler_continuing_a_loop_compiles() {
    let body = deeply(
        "ref.func $g cont.new $k
         loop $l (param (ref $k))
           local.get $n i32.const 1 i32.add local.set $n
           resume $k (on $t $l)
         end",
    );
    let wat = format!(
        "(module (type $f (func)) (type $k (cont $f)) (tag $t)
           (func $g (type $f) suspend $t suspend $t suspend $t)
           (elem declare func $g)
           (func (export \"f\") (result i32) (local $n i32)
             {body}
             local.get $n))"
    );
    compile_run_flattened(
        "flatten_resume_label_loop",
        &wat,
        "assert_eq!(Instance::new().func1(), 4);",
    );
}

/// The hoisted assignment of `extern.convert_any` must not be a lone block,
/// which is an `unused_braces` warning.
#[test]
fn flattened_extern_conversion_compiles() {
    let body = deeply(
        "i32.const 7 ref.i31 extern.convert_any
         block i32.const 0 br_if 0 end
         any.convert_extern ref.cast i31ref i31.get_s local.set $out",
    );
    let wat = format!(
        "(module (func (export \"f\") (result i32) (local $out i32)
           {body}
           local.get $out))"
    );
    compile_run_flattened(
        "flatten_extern_convert",
        &wat,
        "assert_eq!(Instance::new().func0(), 7);",
    );
}
