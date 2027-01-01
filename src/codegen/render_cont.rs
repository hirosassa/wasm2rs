//! Module-scope rendering for the typed-continuations subsystem: the resumable
//! runtime types (`StepResult`, per-body `ContFrame{N}`, the `ContObj` union)
//! and the `Instance` methods that drive them (`cont_new`/`cont_step`/
//! `cont_bind`). These are emitted only for a module that creates, binds,
//! resumes or switches a continuation, even one with no continuation body (it
//! only ever meets a null reference there); `render_module` splices them into
//! the module body. The per-function `cont_step_func{N}` state machines that
//! these types feed are lowered separately (in the `func` submodule).

use super::func::{EPOCH_CHECK, FUEL_CHARGE, encode_to_i64, unerase_from_i64};
use super::runtime::rt_name;
use super::{ModuleCtx, Rt, default_value, rust_type};
use crate::TranspileError;

/// Bits of a continuation handle that index the slot table (about a million
/// simultaneously live continuations). The remaining bits below bit 31 hold the
/// slot's generation; bit 31 stays clear (it tags external funcrefs, and `u32::MAX`
/// is null).
const CONT_IDX_BITS: u32 = 20;

/// The generation width of the handle layout `[gen | idx]`.
const CONT_GEN_BITS: u32 = 31 - CONT_IDX_BITS;

/// The module-scope typed-continuations runtime: the `StepResult` a step
/// function returns, one `ContFrame{N}` per continuation-bodied function
/// (holding its resumable state: `pc`, locals, surviving operands, `cont.bind`
/// arguments and any nested checkpoint callee frame), and the `ContObj`
/// union the handle table stores.
pub(super) fn continuation_runtime_lines(
    ctx: &ModuleCtx<'_>,
) -> Result<Vec<String>, TranspileError> {
    // A program may create a continuation without resuming it (or vice versa),
    // leaving some fields/variants unexercised, so the generated types carry the
    // same dead-code allowance as the `Instance` struct.
    // The types are `pub` because the `pub` `cont_new`/`cont_step`/`cont_step_func`
    // methods (public so the root impl can reach a chunk's step function) mention
    // them in their signatures.
    let mut lines = vec![
        "#[allow(dead_code)]".to_string(),
        "pub enum StepResult {".to_string(),
        "    Return(Vec<i64>),".to_string(),
        "    Suspend { tag: u32, payload: Vec<i64> },".to_string(),
        // A `switch` parks the running continuation and transfers directly to
        // `target`, handing it `args` (the switch payload); the driving `resume`
        // (its `(on $tag switch)` handler) follows the transfer and appends the parked
        // switcher's handle as the target's self-reference — see `resume`.
        "    Switch { tag: u32, target: u32, args: Vec<i64> },".to_string(),
        "}".to_string(),
        String::new(),
    ];
    for n in &ctx.cont.step_set {
        // A `ContFrame` holds the resumable `pc`, one field per local (so locals
        // survive suspends), an operand-survivor stack (`ostack`, holding the
        // `i64`-erased operands that outlive a suspend inside a region — see
        // `emit_cont_step_flat`), a `bound` prefix of `i64`-erased arguments
        // supplied ahead of time by `cont.bind` (prepended to the next resume's
        // `__args` — see `cont_step`/`cont_bind`), and — when the function ends in
        // a cross-call checkpoint — the callee's frame nested as `sub`.
        let mut fields = vec![
            "pc: u32".to_string(),
            "ostack: Vec<i64>".to_string(),
            "bound: Vec<i64>".to_string(),
        ];
        if let Some(g) = ctx.cont.checkpoint_callee.get(n) {
            fields.push(format!("sub: ContFrame{g}"));
        }
        if let Some(locals) = ctx.cont.step_locals.get(n) {
            for (i, ty) in locals.iter().enumerate() {
                fields.push(format!("l{i}: {}", rust_type(*ty, ctx.type_kinds)?));
            }
        }
        lines.push("#[allow(dead_code)]".to_string());
        lines.push(format!(
            "pub struct ContFrame{n} {{ {} }}",
            fields.join(", ")
        ));
    }
    lines.push(String::new());
    lines.push("#[allow(dead_code)]".to_string());
    lines.push("pub enum ContObj {".to_string());
    for n in &ctx.cont.bodies {
        lines.push(format!("    C{n}(ContFrame{n}),"));
    }
    // A body that never suspends: the funcref to call and its `cont.bind` arguments.
    for ti in &ctx.cont.dynamic_types {
        lines.push(format!("    F{ti}(u32, Vec<i64>),"));
    }
    lines.push("}".to_string());
    lines.push(String::new());
    // One handle-table entry. `epoch` advances whenever the slot's continuation is
    // consumed, so a handle minted for an earlier occupant no longer matches.
    // The frame is boxed so stepping moves a pointer, not the whole `ContObj`.
    lines.extend([
        format!("const CONT_IDX_BITS: u32 = {CONT_IDX_BITS};"),
        format!("const CONT_GEN_BITS: u32 = {CONT_GEN_BITS};"),
        format!("const CONT_IDX_MASK: u32 = (1u32 << {CONT_IDX_BITS}) - 1;"),
        "const CONT_GEN_MASK: u32 = (1u32 << CONT_GEN_BITS) - 1;".to_string(),
        // Set in a slot's `epoch` once its generation has wrapped.
        "const CONT_WRAPPED: u32 = 1u32 << CONT_GEN_BITS;".to_string(),
        // The last generation a new occupant may start at, so that it has at least
        // this many to cycle through.
        "const CONT_REUSE_LIMIT: u32 = 1u32 << (CONT_GEN_BITS - 1);".to_string(),
    ]);
    lines.push("#[allow(dead_code)]".to_string());
    lines.push(
        "pub struct ContSlot { epoch: u32, base: u32, obj: Option<Box<ContObj>> }".to_string(),
    );
    Ok(lines)
}

/// The start-state literal for a step function's frame: `pc` 0, each local at
/// its default, and — when the function ends in a cross-call checkpoint — a
/// freshly-started callee frame in `sub` (recursively). The checkpoint graph is
/// acyclic (a recursive chain is rejected during context building), so this
/// recursion terminates.
fn frame_start_literal(ctx: &ModuleCtx<'_>, n: u32) -> String {
    let mut fields = vec![
        "pc: 0u32".to_string(),
        "ostack: Vec::new()".to_string(),
        "bound: Vec::new()".to_string(),
    ];
    if let Some(g) = ctx.cont.checkpoint_callee.get(&n) {
        fields.push(format!("sub: {}", frame_start_literal(ctx, *g)));
    }
    if let Some(locals) = ctx.cont.step_locals.get(&n) {
        for (i, ty) in locals.iter().enumerate() {
            fields.push(format!("l{i}: {}", default_value(*ty, ctx.type_kinds)));
        }
    }
    format!("ContFrame{n} {{ {} }}", fields.join(", "))
}

/// The Rust expression raising a continuation trap: a call to its cold typed trap
/// function under `typed_traps`, else a `panic!` with `message` (the module-scope
/// counterpart of `FuncGen::trap_or_panic`).
fn trap_or_panic(ctx: &ModuleCtx<'_>, rt: Rt, message: &str) -> String {
    if ctx.typed_traps {
        format!("{}()", rt_name(rt))
    } else {
        format!("panic!(\"{message}\")")
    }
}

/// The `self.cont_slot(..)` call of an operation: the typed `cont_slot` takes no
/// message (every consumed-handle trap is one `ConsumedContinuation`), the untyped
/// one names the operation that found the handle consumed.
fn cont_slot_call(ctx: &ModuleCtx<'_>, what: &str) -> String {
    if ctx.typed_traps {
        "self.cont_slot(__h)".to_string()
    } else {
        format!("self.cont_slot(__h, \"{what} of a consumed continuation\")")
    }
}

/// The `cont_new`/`cont_step` methods on `Instance`. `cont_new` allocates a
/// fresh resumable frame for the referenced function and returns its handle
/// (`[generation | slot index]`, see [`CONT_IDX_BITS`]); `cont_step`
/// resumes the handle once, dispatching to the right step function and — since a
/// continuation is one-shot — consuming the handle: a still-suspended object stays in
/// its slot under the next generation; on return the slot is recycled and its
/// generation advanced, so any handle still naming the old occupant traps as consumed.
pub(super) fn continuation_method_lines(
    ctx: &ModuleCtx<'_>,
) -> Result<Vec<String>, TranspileError> {
    // The typed `cont_slot` raises one `ConsumedContinuation` for every caller; the
    // untyped one panics with the caller's operation-specific message.
    let (cont_slot_sig, cont_slot_miss) = if ctx.typed_traps {
        (
            "fn cont_slot(&self, __h: u32) -> usize {",
            format!("{}()", rt_name(Rt::TrapConsumedContinuation)),
        )
    } else {
        (
            "fn cont_slot(&self, __h: u32, __what: &str) -> usize {",
            "panic!(\"{}\", __what)".to_string(),
        )
    };
    // Without a body there is no object to store (the module only resumes or binds a null
    // reference, or creates from one): `cont_new` is the trapping `match` alone.
    let bodiless = ctx.cont.bodies.is_empty() && ctx.cont.dynamic_types.is_empty();
    let mut lines = Vec::new();
    if ctx.cont.dynamic_types.is_empty() {
        lines.extend(cont_new_lines(ctx, None));
    } else {
        for &ti in &ctx.cont.dynamic_types {
            lines.extend(cont_new_lines(ctx, Some(ti)));
        }
    }
    // `cont_new_lines` leaves a blank line after each method.
    lines.extend([
        // Store `__obj` in a free slot (or a new one) and mint its handle. The last
        // index is never handed out: a null handle (`u32::MAX`) decodes to it.
        "fn cont_alloc(&mut self, __obj: Box<ContObj>) -> u32 {".to_string(),
        "    let __obj = Some(__obj);".to_string(),
        "    let (__i, __epoch) = match self.cont_free.pop() {".to_string(),
        "        Some(__i) => {".to_string(),
        "            let __s = &mut self.conts[__i as usize];".to_string(),
        "            __s.obj = __obj;".to_string(),
        "            __s.base = __s.epoch;".to_string(),
        "            (__i, __s.epoch)".to_string(),
        "        }".to_string(),
        "        None => {".to_string(),
        "            let __i = self.conts.len() as u32;".to_string(),
        format!(
            "            if __i >= CONT_IDX_MASK {{ {}; }}",
            trap_or_panic(
                ctx,
                Rt::TrapContinuationTableExhausted,
                "cont.new: continuation table exhausted"
            )
        ),
        "            self.conts.push(ContSlot { epoch: 0, base: 0, obj: __obj });".to_string(),
        "            (__i, 0)".to_string(),
        "        }".to_string(),
        "    };".to_string(),
        "    Self::cont_handle(__i, __epoch)".to_string(),
        "}".to_string(),
        String::new(),
        // The handle for slot `__i` at generation `__epoch`.
        "fn cont_handle(__i: u32, __epoch: u32) -> u32 {".to_string(),
        "    (__epoch << CONT_IDX_BITS) | __i".to_string(),
        "}".to_string(),
        String::new(),
        // Whether `__h` names a live continuation: its slot must still hold one and carry
        // the handle's generation (a recycled slot has moved on).
        "fn cont_live(&self, __h: u32) -> bool {".to_string(),
        "    match self.conts.get((__h & CONT_IDX_MASK) as usize) {".to_string(),
        "        Some(__s) => __s.obj.is_some() && (__s.epoch & CONT_GEN_MASK) == ((__h >> CONT_IDX_BITS) & CONT_GEN_MASK),"
            .to_string(),
        "        None => false,".to_string(),
        "    }".to_string(),
        "}".to_string(),
        String::new(),
        // The slot behind `__h`, trapping unless it is live.
        cont_slot_sig.to_string(),
    ]);
    // A null handle is a null reference when typed (untyped keeps its message).
    if ctx.typed_traps {
        lines.push(format!(
            "    if __h == u32::MAX {{ {}(); }}",
            rt_name(Rt::TrapNullReference)
        ));
    }
    lines.extend([
        format!("    if !self.cont_live(__h) {{ {cont_slot_miss}; }}"),
        "    (__h & CONT_IDX_MASK) as usize".to_string(),
        "}".to_string(),
        String::new(),
        // A returned (or discarded) continuation frees its slot for reuse; the
        // generation advance invalidates every outstanding handle to it. A later
        // occupant only ever carries generations from its own `base` up (see
        // `cont_step`), so it never matches a handle of an earlier one. A slot that
        // wrapped, or has too few generations left, is retired.
        "fn cont_release(&mut self, __i: usize) {".to_string(),
        "    let __s = &mut self.conts[__i];".to_string(),
        "    __s.obj = None;".to_string(),
        "    __s.epoch += 1;".to_string(),
        "    if __s.epoch <= CONT_REUSE_LIMIT { self.cont_free.push(__i as u32); }".to_string(),
        "}".to_string(),
        String::new(),
        // The handle that replaces `__h` once a park or a `cont.bind` consumed it: the
        // same slot at its current generation.
        "#[allow(dead_code)]".to_string(),
        "pub fn cont_next(&self, __h: u32) -> u32 {".to_string(),
        "    let __i = __h & CONT_IDX_MASK;".to_string(),
        "    Self::cont_handle(__i, self.conts[__i as usize].epoch & CONT_GEN_MASK)".to_string(),
        "}".to_string(),
        String::new(),
        "#[allow(dead_code)]".to_string(),
        "pub fn cont_discard(&mut self, __h: u32) {".to_string(),
        format!("    let __i = {};", cont_slot_call(ctx, "resume_throw")),
        "    self.cont_release(__i);".to_string(),
        "}".to_string(),
        String::new(),
        // `__args` carries the values injected by this resume: at a fresh
        // continuation's first step they are the body's parameters; a
        // parameter-less body simply ignores the (empty) slice.
        "pub fn cont_step(&mut self, __h: u32, __args: &[i64]) -> StepResult {".to_string(),
        // A `switch` leaves the handle of the parked switcher in `cont_parked`, which only
        // the target is about to receive. A trap before the target runs frees its slot.
        "    let __parked = std::mem::replace(&mut self.cont_parked, u32::MAX);".to_string(),
        "    if __parked != u32::MAX && !self.cont_live(__h) { self.cont_discard(__parked); }"
            .to_string(),
        format!("    let __i = {};", cont_slot_call(ctx, "resume")),
    ]);
    // One checkpoint per step, before the object is taken out of its slot: a trap
    // here leaves the continuation parked, so it can be resumed after a refuel.
    // The switcher is freed inside the trapping branch: testing the condition a second
    // time could disagree with the first, as another thread moves the epoch.
    for (_, check) in [(ctx.fuel, FUEL_CHARGE), (ctx.epoch, EPOCH_CHECK)]
        .iter()
        .filter(|c| c.0)
    {
        let check = check.replacen(
            "trap_",
            "if __parked != u32::MAX { self.cont_discard(__parked); } trap_",
            1,
        );
        lines.push(format!("    {check}"));
    }
    lines.push(
        "    let mut __obj = self.conts[__i].obj.take().expect(\"resume of a consumed continuation\");"
            .to_string(),
    );
    // A trap, or an exception leaving the step, unwinds past the re-parking below, which
    // would leak the slot (the object is already taken). Free it on the way out; the handle
    // is then a consumed continuation. A `Drop` guard borrowing `self` measured no faster,
    // and would hide the step calls from `split_crates`, which tracks them by `self.`.
    lines.push(
        "    let __r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &mut *__obj {"
            .to_string(),
    );
    for n in &ctx.cont.bodies {
        // A continuation carrying `cont.bind`-supplied arguments delivers them
        // ahead of this resume's own `__args`; `bound` is non-empty only until the
        // step that consumes it (it is taken here), so an unbound continuation
        // takes the borrow-free path.
        lines.push(format!("        ContObj::C{n}(__f) => {{"));
        lines.push("            if __f.bound.is_empty() {".to_string());
        lines.push(format!(
            "                self.cont_step_func{n}(__f, __args)"
        ));
        lines.push("            } else {".to_string());
        lines.push("                let mut __a = std::mem::take(&mut __f.bound);".to_string());
        lines.push("                __a.extend_from_slice(__args);".to_string());
        lines.push(format!("                self.cont_step_func{n}(__f, &__a)"));
        lines.push("            }".to_string());
        lines.push("        }".to_string());
    }
    for &ti in &ctx.cont.dynamic_types {
        lines.extend(call_step_arm(ctx, ti)?);
    }
    // no object exists then, so `cont_slot` has trapped already
    if bodiless {
        lines.push("        _ => unreachable!(\"no continuation exists\"),".to_string());
    }
    lines.push(
        "    })).unwrap_or_else(|__e| { self.cont_release(__i); std::panic::resume_unwind(__e) });"
            .to_string(),
    );
    lines.extend([
        // Both a suspend and a switch park the continuation, a return consumes it and
        // recycles the slot. Parking consumes the handle just resumed; the caller reads
        // the new one with `cont_next`.
        "    if let StepResult::Suspend { .. } | StepResult::Switch { .. } = __r {".to_string(),
        "        self.conts[__i].obj = Some(__obj);".to_string(),
        "        self.cont_advance(__i);".to_string(),
        "    } else {".to_string(),
        "        self.cont_release(__i);".to_string(),
        "    }".to_string(),
        "    __r".to_string(),
        "}".to_string(),
        String::new(),
        // Consume the outstanding handles of the live continuation in slot `__i`.
        // Retiring the slot at the end of the range would exhaust the table in a
        // long-running generator, so the generation wraps, but only back to `base`:
        // generations below that belong to earlier occupants. A stale handle of this
        // continuation is accepted again after a whole cycle, at least
        // `CONT_REUSE_LIMIT` advances.
        "#[allow(dead_code)]".to_string(),
        "fn cont_advance(&mut self, __i: usize) {".to_string(),
        "    let __s = &mut self.conts[__i];".to_string(),
        "    __s.epoch = if __s.epoch & CONT_GEN_MASK == CONT_GEN_MASK {".to_string(),
        "        CONT_WRAPPED | __s.base".to_string(),
        "    } else {".to_string(),
        "        __s.epoch + 1".to_string(),
        "    };".to_string(),
        "}".to_string(),
        String::new(),
        // `cont.bind` appends its already-`i64`-erased leading arguments to the
        // continuation's `bound` prefix, consumes the handle and returns a new one,
        // typed as the partially-applied continuation. The next resume prepends the
        // prefix to its own arguments (see `cont_step`).
        "#[allow(dead_code)]".to_string(),
        "pub fn cont_bind(&mut self, __h: u32, __prefix: &[i64]) -> u32 {".to_string(),
        format!("    let __i = {};", cont_slot_call(ctx, "cont.bind")),
        "    match self.conts[__i].obj.as_deref_mut().expect(\"cont.bind of a consumed continuation\") {"
            .to_string(),
    ]);
    for n in &ctx.cont.bodies {
        lines.push(format!(
            "        ContObj::C{n}(__f) => __f.bound.extend_from_slice(__prefix),"
        ));
    }
    for ti in &ctx.cont.dynamic_types {
        lines.push(format!(
            "        ContObj::F{ti}(_, __b) => __b.extend_from_slice(__prefix),"
        ));
    }
    if bodiless {
        lines.push("        _ => {}".to_string());
    }
    lines.extend([
        "    }".to_string(),
        "    self.cont_advance(__i);".to_string(),
        "    self.cont_next(__h)".to_string(),
        "}".to_string(),
    ]);
    Ok(lines)
}

/// `cont_new`, or with `func_type` the `cont_new_t{ti}` of a module whose `cont.new`
/// operands can be any funcref of that type: it maps the funcref to its object.
fn cont_new_lines(ctx: &ModuleCtx<'_>, func_type: Option<u32>) -> Vec<String> {
    // Without a body there is no object to store: the method is the trapping `match` alone.
    let bodiless = func_type.is_none() && ctx.cont.bodies.is_empty();
    let name = match func_type {
        Some(ti) => format!("cont_new_t{ti}"),
        None => "cont_new".to_string(),
    };
    let mut lines = vec![
        format!("pub fn {name}(&mut self, __funcidx: u32) -> u32 {{"),
        if bodiless {
            "    match __funcidx {".to_string()
        } else {
            "    let __obj = match __funcidx {".to_string()
        },
    ];
    // The step functions among the funcrefs of `func_type`; all of them without one.
    let targets = func_type.map(|ti| ctx.dispatch_targets(ti));
    for &n in &ctx.cont.bodies {
        if targets.is_none_or(|t| t.binary_search(&(n as usize)).is_ok()) {
            lines.push(format!(
                "        {n}u32 => ContObj::C{n}({}),",
                frame_start_literal(ctx, n)
            ));
        }
    }
    // Without `func_type`, a miss other than null is an internal invariant (the
    // analysis only admits continuation bodies).
    lines.push(format!(
        "        u32::MAX => {},",
        trap_or_panic(ctx, Rt::TrapNullReference, "cont.new: null reference")
    ));
    lines.push(match func_type {
        Some(ti) => format!("        _ => ContObj::F{ti}(__funcidx, Vec::new()),"),
        None => "        _ => panic!(\"cont.new: not a continuation function\"),".to_string(),
    });
    lines.extend(if bodiless {
        vec!["    }".to_string()]
    } else {
        vec![
            "    };".to_string(),
            "    self.cont_alloc(Box::new(__obj))".to_string(),
        ]
    });
    lines.push("}".to_string());
    lines.push(String::new());
    lines
}

/// The `cont_step` arm of a `ContObj::F{ti}`: call the function with the bound and
/// resumed arguments, and return its results.
fn call_step_arm(ctx: &ModuleCtx<'_>, ti: u32) -> Result<Vec<String>, TranspileError> {
    let sig = ctx
        .types
        .get(ti as usize)
        .ok_or_else(|| TranspileError::unsupported("cont.new: unknown function type".into()))?;
    let mut args = String::new();
    for (k, ty) in sig.params.iter().enumerate() {
        let arg = unerase_from_i64(ctx.type_kinds, &format!("__a[{k}]"), *ty)?;
        args.push_str(&format!(", {arg}"));
    }
    let results = match sig.results.as_slice() {
        [ty] => vec![encode_to_i64("__v", *ty)?],
        many => many
            .iter()
            .enumerate()
            .map(|(k, ty)| encode_to_i64(&format!("__v.{k}"), *ty))
            .collect::<Result<_, _>>()?,
    };
    let mut lines = vec![format!("        ContObj::F{ti}(__f, __b) => {{")];
    if !sig.params.is_empty() {
        lines.extend([
            "            let mut __a = std::mem::take(__b);".to_string(),
            "            __a.extend_from_slice(__args);".to_string(),
        ]);
    }
    let call = format!("self.call_ref_t{ti}(*__f{args})");
    lines.push(if results.is_empty() {
        format!("            {call};")
    } else {
        format!("            let __v = {call};")
    });
    lines.push(format!(
        "            StepResult::Return(vec![{}])",
        results.join(", ")
    ));
    lines.push("        }".to_string());
    Ok(lines)
}

// Fragments that construct and propagate a `StepResult`. The arm-split
// (`func/cont.rs`) and flat (`flatten.rs`) lowerings share them, so a change to
// a `StepResult` variant is made here only.

/// `save` followed by the assignment parking the resume state `pc` in the frame.
pub(super) fn park_pc(save: &str, pc: impl std::fmt::Display) -> String {
    format!("{save}__frame.pc = {pc}u32; ")
}

/// A `StepResult::Suspend` carrying `tag` and the (already encoded) `payload`.
pub(super) fn suspend_result(tag: impl std::fmt::Display, payload: &str) -> String {
    format!("StepResult::Suspend {{ tag: {tag}u32, payload: vec![{payload}] }}")
}

/// A `StepResult::Switch` transferring to `target` with the encoded payload `args`.
pub(super) fn switch_result(tag: impl std::fmt::Display, target: &str, args: &str) -> String {
    format!("StepResult::Switch {{ tag: {tag}u32, target: {target}, args: vec![{args}] }}")
}

/// The `match` that drives the callee step function `callee` once, forwarding
/// `__args`. `pass` renders the body of the `Suspend`/`Switch` arms from the
/// re-raised result expression (the callee's own result, rebuilt from the
/// bindings); `sep` separates the arms; `on_return` is the `Return` arm's
/// value, which reads the callee's results from `__cret` (always bound; the
/// leading underscores keep it warning-free when the arm ignores it).
pub(super) fn drive_callee_match(
    callee: impl std::fmt::Display,
    pass: impl Fn(&str) -> String,
    sep: &str,
    on_return: &str,
) -> String {
    let suspend = pass("StepResult::Suspend { tag: __t, payload: __p }");
    let switch = pass("StepResult::Switch { tag: __t, target: __tgt, args: __a }");
    format!(
        "match self.cont_step_func{callee}(&mut __frame.sub, __args) {{ \
         StepResult::Suspend {{ tag: __t, payload: __p }} => {suspend}{sep}\
         StepResult::Switch {{ tag: __t, target: __tgt, args: __a }} => {switch}{sep}\
         StepResult::Return(__cret) => {on_return} }}"
    )
}
