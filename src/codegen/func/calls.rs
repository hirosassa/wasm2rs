use wasmparser::ValType;

use super::super::helpers::table_accessor;
use super::super::outline::outline_body;
use super::super::{
    ALLOW, FLATTEN_DEPTH_THRESHOLD, GenMeta, LetVar, ModuleCtx, Node, Rt, SplitPlan, TypedLet, Val,
    can_flatten, default_value, estimate_body_len, flatten_body, index_u32, push_body_line,
    render_body_into, rust_type, rust_types,
};
use super::{CatchPhase, EPOCH_CHECK, FUEL_CHARGE};
use crate::TranspileError;

/// The temporaries holding a call's results.
type Temps = Vec<(String, ValType)>;

impl<'a> super::FuncGen<'a> {
    // ----- calls -----------------------------------------------------------

    /// Join call arguments into a comma-separated list, cloning any argument
    /// that lowers to the non-`Copy` `GcRef` (see [`Self::move_val`]).
    fn join_call_args(&self, args: Vec<Val>) -> Result<String, TranspileError> {
        let mut out = String::with_capacity(args.iter().map(|a| a.code.len() + 2).sum());
        for (i, a) in args.into_iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&self.move_val_owned(a)?);
        }
        Ok(out)
    }

    pub(super) fn call(&mut self, function_index: u32) -> Result<(), TranspileError> {
        self.emit_direct_call(function_index, false)
    }

    /// `return_call`: a tail call. The callee is invoked in tail position and
    /// its result(s) become this function's result, so — unlike a plain `call`
    /// — the operand stack below the arguments is discarded (control does not
    /// return here) and the call is emitted as a `return`.
    ///
    /// Rust has no guaranteed TCO, so a callee that itself tail-calls (it has a
    /// `func{N}_tc` body, see [`ModuleCtx::has_tc_variant`]) is not called
    /// directly: the call is parked in the caller's trampoline slot and the
    /// caller's wrapper runs it after this frame is gone, keeping the stack
    /// constant across any chain of tail calls. A callee without tail calls cannot
    /// extend the chain, so it stays an ordinary call in tail position.
    pub(super) fn return_call(&mut self, function_index: u32) -> Result<(), TranspileError> {
        if self.self_loop == Some(function_index) {
            return self.emit_self_tail_loop();
        }
        if self.tc_enabled && self.ctx.has_tc_variant(function_index as usize) {
            let (params, _) = self
                .ctx
                .full_sig(function_index as usize)
                .ok_or_else(|| TranspileError::unsupported("call to unknown function".into()))?;
            self.freeze_trapping_below(params.len())?;
            let args = self.pop_bound_args(params.len())?;
            let sep = if args.is_empty() { "" } else { ", " };
            let receiver = if self.ctx.is_method { "__s." } else { "" };
            let ident = self.ctx.func_ident(function_index as usize);
            self.park_tail_call(&format!("{receiver}{ident}_tc({args}{sep}__tc)"))?;
            return self.emit_return();
        }
        if self.tc_enabled && self.in_try_body() {
            // A direct call would run inside the `catch_unwind` closure, so the
            // callee's exception would reach this frame's handler although the
            // frame is replaced. Park the plain call so it runs after the
            // return-escape has left every enclosing try.
            let (params, _) = self
                .ctx
                .full_sig(function_index as usize)
                .ok_or_else(|| TranspileError::unsupported("call to unknown function".into()))?;
            self.freeze_trapping_below(params.len())?;
            let args = self.pop_bound_args(params.len())?;
            // `call_expr` spells the receiver `self`; inside the parked closure
            // it is `__s`. `self.` only occurs as that receiver (callees are
            // followed by `(`), so the textual rewrite is exact.
            let call = self
                .ctx
                .call_expr(function_index as usize, &args)
                .replace("self.", "__s.");
            self.park_tail_call(&call)?;
            return self.emit_return();
        }
        self.emit_direct_call(function_index, true)?;
        self.emit_return()
    }

    /// Whether the current point sits in the protected body of a `try`, i.e.
    /// inside a `catch_unwind` closure that a direct call would run within.
    fn in_try_body(&self) -> bool {
        self.try_barriers
            .iter()
            .any(|b| b.phase == CatchPhase::Body)
    }

    /// A `return_call` to the function itself: reassign the parameters from the
    /// arguments (`local.set`, last first, so the usual spill-before-mutation
    /// freezing keeps `(l1, l0)`-style swaps correct), reset every other mutated
    /// local to its zero value (a tail call starts a fresh frame), and branch back
    /// to the synthetic `loop` frame that wraps the body. Constant stack with no
    /// allocation, unlike a parked call.
    fn emit_self_tail_loop(&mut self) -> Result<(), TranspileError> {
        let param_count = self.own_param_count()?;
        for i in (0..param_count).rev() {
            self.local_store(index_u32(i)?, false)?;
        }
        for i in param_count..self.local_types.len() {
            let local = index_u32(i)?;
            if self.mutable_locals.contains(local) {
                let ty = self.local_ty(local)?;
                self.line(format!(
                    "l{i} = {};",
                    default_value(ty, self.ctx.type_kinds)
                ));
            }
        }
        // The synthetic loop frame is the outermost one.
        let depth = index_u32(self.frames.len().saturating_sub(1))?;
        self.branch(depth, None)
    }

    /// The parameter count of the self-looping function. `self_loop` is set by the
    /// caller that chose the self-tail-call lowering, so the error is defence in
    /// depth against that bookkeeping drifting, not a reachable input error.
    fn own_param_count(&self) -> Result<usize, TranspileError> {
        let own = self
            .self_loop
            .ok_or_else(|| TranspileError::unsupported("self tail call outside a loop".into()))?;
        self.ctx
            .full_sig(own as usize)
            .map(|(params, _)| params.len())
            .ok_or_else(|| TranspileError::unsupported("call to unknown function".into()))
    }

    /// Pop `n` call arguments (in source order), bind each to a fresh `let` so
    /// it is evaluated here rather than when a parked call finally runs, and
    /// return them as a comma-separated list of the bound names.
    fn pop_bound_args(&mut self, n: usize) -> Result<String, TranspileError> {
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.pop()?);
        }
        args.reverse();
        self.bind_args(args)
    }

    /// Bind already-popped `args` (source order) to fresh `let`s; see
    /// [`Self::pop_bound_args`].
    fn bind_args(&mut self, args: Vec<Val>) -> Result<String, TranspileError> {
        let mut names = Vec::with_capacity(args.len());
        for a in args {
            let name = self.fresh_temp();
            let ty = rust_type(a.ty, self.ctx.type_kinds)?;
            let code = self.move_val(&a)?;
            self.bind(TypedLet::new(&name, ty, &code));
            names.push(name);
        }
        Ok(names.join(", "))
    }

    /// Park a `call_ref_t{ti}_tc` dispatch of `entry` with `arg_list` and return
    /// from the function.
    fn park_dispatch(
        &mut self,
        type_index: u32,
        entry: &str,
        arg_list: &str,
    ) -> Result<(), TranspileError> {
        let sep = if arg_list.is_empty() { "" } else { ", " };
        // No target tail-calls: the `_tc` twin does not exist, so park the plain
        // dispatch (only done to keep a try body's handler out of the callee).
        let call = if self.ctx.has_tc_dispatch(type_index) {
            format!("__s.call_ref_t{type_index}_tc({entry}{sep}{arg_list}, __tc)")
        } else {
            format!("__s.call_ref_t{type_index}({entry}{sep}{arg_list})")
        };
        self.park_tail_call(&call)?;
        self.emit_return()
    }

    /// Park `call` (an expression over `__s` and `__tc`) in the trampoline slot
    /// and push placeholder results: the caller's wrapper discards them and runs
    /// the parked call instead. [`Self::emit_return`] then leaves the function.
    fn park_tail_call(&mut self, call: &str) -> Result<(), TranspileError> {
        self.line(format!("__tc.set(move |__s, __tc| {call});"));
        for ty in self.results.clone() {
            self.push(Val {
                code: default_value(ty, self.ctx.type_kinds).to_string(),
                ty,
                stable: true,
                may_trap: false,
            });
        }
        Ok(())
    }

    /// Shared lowering for `call` and `return_call`. Consumes the arguments,
    /// binds the call result(s) to stable temporaries, and pushes them; the
    /// tail form leaves the caller to turn those temporaries into a `return`.
    fn emit_direct_call(&mut self, function_index: u32, tail: bool) -> Result<(), TranspileError> {
        let (params, results) = self
            .ctx
            .full_sig(function_index as usize)
            .ok_or_else(|| TranspileError::unsupported("call to unknown function".into()))?;
        let param_count = params.len();
        let results = results.to_vec();

        // A call may read and write memory and globals. The arguments are
        // consumed here (evaluated in push order at the call site), so inline
        // them; freeze only the survivors below, pinning any earlier value that
        // must not observe the call's side effects (spill-before-mutation). A
        // tail call discards those survivors (it returns immediately), so only
        // their deferred traps are pinned, ahead of the arguments' own.
        if tail {
            self.freeze_trapping_below(param_count)?;
        } else {
            self.freeze_survivors(param_count)?;
        }

        let mut args = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            args.push(self.pop()?);
        }
        args.reverse();
        let arg_list = self.join_call_args(args)?;

        // A call is not re-evaluatable, so bind its result(s) to a temporary at
        // exactly this point (mirroring `memory_grow`) and push the stable
        // temporaries. A multi-value result is destructured from a tuple. For a
        // tail call, `emit_return` then turns those temporaries straight into
        // the function's `return`.
        let call_expr = self.ctx.call_expr(function_index as usize, &arg_list);
        let (vars, temps) = self.result_binding(&results)?;
        self.bind_results(vars, call_expr);
        self.push_temps(temps);
        Ok(())
    }

    pub(super) fn call_indirect(
        &mut self,
        type_index: u32,
        table_index: u32,
    ) -> Result<(), TranspileError> {
        self.emit_indirect_call(type_index, table_index, false)
    }

    /// `return_call_indirect`: the tail-call form of `call_indirect`. See
    /// [`Self::return_call`] for the tail-call semantics; a table whose targets
    /// tail-call is dispatched through the parked `call_ref_t{ti}_tc` twin.
    pub(super) fn return_call_indirect(
        &mut self,
        type_index: u32,
        table_index: u32,
    ) -> Result<(), TranspileError> {
        self.emit_indirect_call(type_index, table_index, true)
    }

    fn emit_indirect_call(
        &mut self,
        type_index: u32,
        table_index: u32,
        tail: bool,
    ) -> Result<(), TranspileError> {
        if !self.ctx.table.declared {
            return Err(TranspileError::unsupported(
                "call_indirect without a table".into(),
            ));
        }
        let table_index = self.require_table_index(table_index)?;
        let (table_get, _) = table_accessor(table_index);
        let sig = self
            .ctx
            .types
            .get(type_index as usize)
            .ok_or_else(|| TranspileError::unsupported("call_indirect: unknown type".into()))?;
        let results = sig.results.clone();
        // Whether any function in the index space (imports included, since a
        // table entry may resolve to an imported function) has the declared type
        // or a declared subtype of it.
        let has_targets = !self.ctx.dispatch_targets(type_index).is_empty();

        // The table index (top of stack) is consumed into the `entry` binding
        // below, which is emitted *before* the dispatch call — so only the index
        // may inline. The arguments must stay spilled to temporaries so they are
        // evaluated in wasm order (arguments before the index) rather than being
        // pulled after the `entry` computation. Spilling also pins any earlier
        // value against the callee's side effects (spill-before-mutation). A
        // tail call discards the survivors below the arguments, so only their
        // deferred traps are pinned (they precede the arguments' in wasm order).
        if tail {
            self.freeze_trapping_below(1)?;
        } else {
            self.freeze_survivors(1)?;
        }
        let index = self.pop()?;
        let mut args = Vec::with_capacity(sig.params.len());
        for _ in 0..sig.params.len() {
            args.push(self.pop()?);
        }
        args.reverse();
        let use_tc =
            tail && self.tc_enabled && (self.ctx.has_tc_dispatch(type_index) || self.in_try_body());
        let arg_list = if use_tc {
            self.bind_args(args)?
        } else {
            self.join_call_args(args)?
        };

        // Read the entry into a local first: for an imported table `table()`
        // borrows the whole instance (the host), and passing the entry straight
        // into the dispatch call would keep that borrow live across the `&mut
        // self` method call. Copying out the `u32` releases it. An out-of-bounds
        // index traps on this slice access.
        let index_expr = self.table_index_expr(table_index, &index.code);
        let read = self.table_place(&format!("self.{table_get}()"), &index_expr, false);
        // No local function has the requested type. Without a host, every entry
        // mismatches, so the call always traps and control cannot continue past
        // it. The index is still range-checked first: an out-of-range index is
        // "undefined element", not a type mismatch. With a host, a table entry may
        // still be an external handle the host resolves, so fall through to the
        // shared dispatch method (which has only the null/external/catch-all arms).
        if !has_targets && !self.ctx.has_imports {
            self.bind(TypedLet::new("_", "u32", &read));
            self.used_rt.insert(Rt::TrapIndirectTypeMismatch);
            self.term("trap_indirect_type_mismatch();".to_string());
            self.reachable = false;
            self.dead_nesting = 0;
            return Ok(());
        }
        let entry = self.fresh_temp();
        self.line(format!("let {entry} = {read};"));
        self.dispatch_sigs.insert(type_index);
        if use_tc {
            return self.park_dispatch(type_index, &entry, &arg_list);
        }

        // Dispatch through the shared `call_ref_t{ti}` method (see
        // `dispatch_method_lines`): it holds the `match` on the funcref and is
        // also the public entry point the host uses to invoke a funcref the
        // module handed out. A null or wrong-type entry traps inside it.
        let (vars, temps) = self.result_binding(&results)?;
        let sep = if arg_list.is_empty() { "" } else { ", " };
        self.bind_results(
            vars,
            format!("self.call_ref_t{type_index}({entry}{sep}{arg_list})"),
        );
        self.push_temps(temps);
        if tail {
            self.emit_return()?;
        }
        Ok(())
    }

    pub(super) fn call_ref(&mut self, type_index: u32) -> Result<(), TranspileError> {
        self.emit_call_ref(type_index, false)
    }

    /// `return_call_ref`: the tail-call form of `call_ref`. See
    /// [`Self::return_call`] for the tail-call semantics; targets that tail-call
    /// are reached through the parked `call_ref_t{ti}_tc` twin.
    pub(super) fn return_call_ref(&mut self, type_index: u32) -> Result<(), TranspileError> {
        self.emit_call_ref(type_index, true)
    }

    /// Shared lowering for `call_ref` and `return_call_ref`. The funcref sits on
    /// top of the operand stack with the arguments below it (`[args.., funcref]`),
    /// so this mirrors [`Self::emit_indirect_call`] but takes the funcref straight
    /// off the stack instead of a table slot. A null or wrong-type funcref traps
    /// inside the generated `call_ref_t{ti}` dispatch method.
    fn emit_call_ref(&mut self, type_index: u32, tail: bool) -> Result<(), TranspileError> {
        let sig = self
            .ctx
            .types
            .get(type_index as usize)
            .ok_or_else(|| TranspileError::unsupported("call_ref: unknown type".into()))?;
        let results = sig.results.clone();
        let param_count = sig.params.len();

        // The funcref (top of stack) is consumed into the `entry` binding below,
        // emitted *before* the dispatch call — so only it may inline. The
        // arguments must stay spilled to temporaries so they are evaluated in
        // wasm order (arguments before the funcref) and pinned against the
        // callee's side effects (spill-before-mutation). A tail call discards the
        // survivors below the arguments, so only deferred traps are pinned: the
        // dropped operands' and the arguments' own, ahead of the `entry` read.
        if tail {
            self.freeze_trapping_below(1)?;
        } else {
            self.freeze_survivors(1)?;
        }
        let funcref = self.pop()?;
        let mut args = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            args.push(self.pop()?);
        }
        args.reverse();
        let use_tc =
            tail && self.tc_enabled && (self.ctx.has_tc_dispatch(type_index) || self.in_try_body());
        // The null check below runs before the dispatch call, so arguments that may
        // trap are bound first to keep wasm's order (arguments, then the funcref).
        let arg_list = if use_tc {
            self.bind_args(args)?
        } else {
            self.join_call_args(args)?
        };

        // Bind the funcref to a local first for borrow-safety: passing the
        // expression straight into the `&mut self` dispatch call could keep an
        // earlier borrow live across it. Copying out the `u32` releases it.
        let entry = self.fresh_temp();
        self.line(format!("let {entry} = ({}) as u32;", funcref.code));
        // `call_ref` of null is the spec's null-reference trap; the shared dispatch
        // method would report it as an indirect-call type mismatch (the right trap for
        // `call_indirect`), so the null case is cut off before reaching it.
        let fail = self.trap_or_panic(Rt::TrapNullReference, "null function reference");
        self.line(format!("if {entry} == u32::MAX {{ {fail} }}"));
        self.dispatch_sigs.insert(type_index);
        if use_tc {
            return self.park_dispatch(type_index, &entry, &arg_list);
        }

        // Dispatch through the shared `call_ref_t{ti}` method (see
        // `dispatch_method_lines`): it holds the `match` on the funcref.
        let (vars, temps) = self.result_binding(&results)?;
        let sep = if arg_list.is_empty() { "" } else { ", " };
        self.bind_results(
            vars,
            format!("self.call_ref_t{type_index}({entry}{sep}{arg_list})"),
        );
        self.push_temps(temps);
        if tail {
            self.emit_return()?;
        }
        Ok(())
    }

    /// Build the `let …: … = ` binding prefix for a value producing `results`,
    /// allocating a fresh temporary per result. Returns the prefix (empty for
    /// zero results, so the value is emitted as a bare statement) and the
    /// temporaries to push once the value has been emitted. A multi-value
    /// result binds a tuple pattern.
    pub(super) fn result_binding(
        &mut self,
        results: &[ValType],
    ) -> Result<(Vec<LetVar>, Temps), TranspileError> {
        let tys = rust_types(results, self.ctx.type_kinds)?;
        let temps: Temps = results.iter().map(|&ty| (self.fresh_temp(), ty)).collect();
        let vars = temps
            .iter()
            .zip(tys)
            .map(|((name, _), ty)| LetVar::new(name.clone(), ty))
            .collect();
        Ok((vars, temps))
    }

    /// Emit `call` bound to `vars`, or as a bare statement when it yields nothing.
    pub(super) fn bind_results(&mut self, vars: Vec<LetVar>, call: String) {
        if vars.is_empty() {
            self.line(call + ";");
        } else {
            self.bind(TypedLet::of(&vars, &call));
        }
    }

    /// Push materialised result temporaries onto the operand stack (stable).
    pub(super) fn push_temps(&mut self, temps: Vec<(String, ValType)>) {
        for (code, ty) in temps {
            self.push(Val {
                code,
                ty,
                stable: true,
                may_trap: false,
            });
        }
    }

    /// Pop `n` result values (in source order) and format them as a single
    /// expression (`n == 1`) or a tuple (`n > 1`); `None` for `n == 0`.
    pub(super) fn pop_results(&mut self, n: usize) -> Result<Option<String>, TranspileError> {
        if n == 0 {
            return Ok(None);
        }
        let mut vals = Vec::with_capacity(n);
        for _ in 0..n {
            vals.push(self.pop()?);
        }
        vals.reverse();
        let mut parts = Vec::with_capacity(vals.len());
        for v in vals {
            parts.push(self.move_val(&v)?);
        }
        let joined = parts.join(", ");
        Ok(Some(if n == 1 {
            joined
        } else {
            format!("({joined})")
        }))
    }

    pub(super) fn emit_return(&mut self) -> Result<(), TranspileError> {
        // A `return` from inside a `try` body cannot leave its `catch_unwind`
        // closure directly; route it through the function-wide return signal that
        // each enclosing try's dispatch re-issues. A handler runs in the landing
        // pad, so a `return` there is a plain return unless it sits in an outer
        // try's body.
        if self.in_try_body() {
            return self.emit_return_escape();
        }
        self.run_discarded_trapping(self.results.len());
        match self.pop_results(self.results.len())? {
            Some(code) => self.term(format!("return {code};")),
            None => self.term("return;".to_string()),
        }
        self.reachable = false;
        self.dead_nesting = 0;
        Ok(())
    }

    /// Whether [`Self::finish`] will lower this body as a flattened state machine.
    pub(in crate::codegen) fn would_flatten(&self) -> bool {
        self.max_depth > FLATTEN_DEPTH_THRESHOLD && can_flatten(&self.cur)
    }

    /// Emit the second function of a tail-calling function's pair. With a
    /// trampolined body (`tc_body`) it is the plain-named wrapper that runs the
    /// body and then every call it parked, so callers (and the host) see the
    /// ordinary signature. Without one (a flattened body cannot reach the slot) it
    /// is the `_tc` forwarder other functions' parked calls resolve to.
    #[expect(clippy::too_many_arguments, reason = "one-shot emission helper")]
    fn push_tc_companion(
        ctx: &ModuleCtx<'_>,
        index: usize,
        params: &[ValType],
        results: &[ValType],
        ret: &str,
        tc_body: bool,
        line_prefix: &str,
        out: &mut String,
    ) -> Result<(), TranspileError> {
        let receiver = if ctx.is_method { "self." } else { "" };
        // The plain parameter names, without the `mut` keyword the body may use.
        let args = (0..params.len())
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let plain_params = Self::plain_params_src(ctx, params)?;
        let mut lines = Vec::new();
        if !ctx.is_method {
            lines.push(ALLOW.to_string());
        }
        lines.extend(ctx.fn_attrs(index).into_iter().map(str::to_string));
        let ident = ctx.func_ident(index);
        if tc_body {
            lines.push(format!("pub fn {ident}({plain_params}){ret} {{"));
            lines.push("    let mut __tc = Tc::new();".to_string());
            let sep = if args.is_empty() { "" } else { ", " };
            lines.push(format!(
                "    let __r = {receiver}{ident}_tc({args}{sep}&mut __tc);"
            ));
            let state = if ctx.is_method { "self" } else { "&mut ()" };
            lines.push(format!("    __tc.run({state}, __r)"));
        } else {
            let sep = if plain_params.is_empty() { "" } else { ", " };
            let tc_ty = ctx.tc_type(results)?;
            let head = format!("pub fn {ident}_tc({plain_params}{sep}__tc: &mut {tc_ty}){ret} {{");
            lines.push(head);
            lines.push(format!("    {receiver}{ident}({args})"));
        }
        lines.push("}".to_string());
        for line in lines {
            out.push_str(line_prefix);
            out.push_str(&line);
            out.push('\n');
        }
        Ok(())
    }

    /// The `[&mut self, ]l0: T0, …` parameter list without `mut` keywords.
    fn plain_params_src(ctx: &ModuleCtx<'_>, params: &[ValType]) -> Result<String, TranspileError> {
        let mut parts = Vec::with_capacity(params.len().saturating_add(1));
        if ctx.is_method {
            parts.push("&mut self".to_string());
        }
        for (i, ty) in params.iter().enumerate() {
            parts.push(format!("l{i}: {}", rust_type(*ty, ctx.type_kinds)?));
        }
        Ok(parts.join(", "))
    }

    /// The Rust type of a function's result (`None` for no result, a tuple for several).
    fn result_type(&self, results: &[ValType]) -> Result<Option<String>, TranspileError> {
        Ok(match results {
            [] => None,
            [ty] => Some(rust_type(*ty, self.ctx.type_kinds)?.to_string()),
            many => Some(format!(
                "({})",
                rust_types(many, self.ctx.type_kinds)?.join(", ")
            )),
        })
    }

    pub(super) fn end_function(&mut self) -> Result<(), TranspileError> {
        // If control falls off the end, the remaining stack values are the
        // results; otherwise a `return`/`br`/`unreachable` already produced them.
        if self.reachable {
            self.trailing = self.pop_results(self.results.len())?;
        }
        Ok(())
    }

    /// Append this function's Rust source to `out`, streaming the body straight
    /// in rather than materialising it as a second `String`, and return the
    /// helper dependencies it discovered.
    ///
    /// Each non-empty line is prefixed by `line_prefix` (empty for a free `pub
    /// fn`, four spaces when the function is a method inside a chunk's `impl`
    /// block); body statements additionally carry the usual four-space
    /// function-body indent. Because the whole body (`self.cur`, potentially
    /// hundreds of megabytes for a pathologically large function) is consumed
    /// line by line and dropped as it is copied, it is never held twice.
    pub(in crate::codegen) fn finish(
        mut self,
        index: usize,
        params: &[ValType],
        results: &[ValType],
        line_prefix: &str,
        out: &mut String,
    ) -> Result<GenMeta, TranspileError> {
        // A `return` escaping a try body stashes its results in these holders and
        // raises a shared flag; both are declared once at the function top so
        // every try's dispatch can re-issue the return.
        if self.uses_ret_escape {
            let mut decls = Vec::with_capacity(results.len() + 1);
            decls.push(Node::Let(TypedLet::new_mut("__returning", "bool", "false")));
            for (i, ty) in results.iter().enumerate() {
                let binding = TypedLet::new_mut(
                    &format!("__rv{i}"),
                    rust_type(*ty, self.ctx.type_kinds)?,
                    default_value(*ty, self.ctx.type_kinds),
                );
                decls.push(Node::Let(binding));
            }
            decls.append(&mut self.cur);
            self.cur = decls;
        }
        let ctx = self.ctx;
        let has_tc_variant = ctx.has_tc_variant(index);
        if has_tc_variant {
            self.used_rt.insert(Rt::Tc);
        }
        // A loop implies an entry checkpoint, so this also covers the loop headers.
        let entry_checkpoint = ctx.has_entry_checkpoint(index);
        // A checkpoint moved into an arm still needs the trap helpers, but not the entry.
        let entry_charge = entry_checkpoint && !self.entry_arm_charged;
        if ctx.fuel && entry_checkpoint {
            self.used_rt.insert(Rt::TrapOutOfFuel);
        }
        if ctx.epoch && entry_checkpoint {
            self.used_rt.insert(Rt::TrapEpochDeadline);
        }
        let guarded = ctx.has_call_depth_guard(index);
        if guarded {
            self.used_rt.insert(Rt::CallDepth);
            self.used_rt.insert(Rt::TrapCallStackExhausted);
        }
        // The body of a function with tail calls takes the trampoline slot; its
        // plain-named wrapper (or forwarder, when the body could not use the slot)
        // follows the body.
        let tc_body = has_tc_variant && self.tc_enabled;
        let mut params_src = String::new();
        // Stateful modules pass their memory/globals through `&mut self`.
        if self.ctx.is_method {
            params_src.push_str("&mut self");
        }
        for (i, ty) in params.iter().enumerate() {
            if self.ctx.is_method || i > 0 {
                params_src.push_str(", ");
            }
            let keyword = if self.mutable_locals.contains(index_u32(i)?) {
                "mut "
            } else {
                ""
            };
            params_src.push_str(&format!(
                "{keyword}l{i}: {}",
                rust_type(*ty, self.ctx.type_kinds)?
            ));
        }

        if tc_body {
            if !params_src.is_empty() {
                params_src.push_str(", ");
            }
            params_src.push_str(&format!("__tc: &mut {}", self.ctx.tc_type(results)?));
        }

        let ret = match results {
            [] => String::new(),
            [ty] => format!(" -> {}", rust_type(*ty, self.ctx.type_kinds)?),
            many => format!(
                " -> ({})",
                rust_types(many, self.ctx.type_kinds)?.join(", ")
            ),
        };

        // A deeply nested function is flattened to a `loop { match pc { … } }`
        // dispatch so its rendered nesting cannot overflow rustc's parser; an
        // ordinary function keeps its readable nested form and its tail
        // expression. When flattening, the tail is returned from the dispatch's
        // exit state instead.
        let flatten = self.max_depth > FLATTEN_DEPTH_THRESHOLD && can_flatten(&self.cur);
        // A flattened dispatch past `split_dispatch` arms is emitted as sibling
        // part functions over a shared state struct (see [`SplitPlan`]). The part
        // functions sit beside the driver (in the `impl` for a method), while the
        // state struct must live at module scope: a free function's chunk already
        // is module scope, but a method's `impl` block is not — so a method's
        // struct is bubbled up through `GenMeta` and emitted at the crate root.
        let outline = ctx.outline_for(index);
        let (body, trailing, split) = if flatten {
            let plan = SplitPlan {
                max_arms: self.ctx.split_dispatch,
                func_index: index,
                func_ident: ctx.func_ident(index),
                is_method: self.ctx.is_method,
                attrs: self.ctx.fn_attrs(index),
                params: params
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| Ok((i, rust_type(*ty, self.ctx.type_kinds)?.to_string())))
                    .collect::<Result<Vec<_>, TranspileError>>()?,
                ret: self.result_type(results)?,
            };
            let artifacts = flatten_body(self.cur, self.trailing, !results.is_empty(), Some(plan));
            (
                artifacts.body,
                None,
                Some((artifacts.siblings, artifacts.state_struct)),
            )
        } else if outline > 0 && !tc_body && !self.uses_ret_escape {
            let ret_ty = self
                .result_type(results)?
                .unwrap_or_else(|| "()".to_string());
            let tail = self.trailing.as_deref().unwrap_or("");
            let body = outline_body(self.cur, outline, &ret_ty, tail);
            (body, self.trailing, None)
        } else {
            (self.cur, self.trailing, None)
        };

        // Reserve the function's whole size in one go so appending it never
        // triggers repeated doublings of a multi-megabyte buffer.
        let body_bytes = estimate_body_len(&body);
        out.reserve(body_bytes + params_src.len() + ret.len() + ALLOW.len() + 32);

        let (siblings, state_struct) = match split {
            Some((siblings, state_struct)) => (siblings, state_struct),
            None => (Vec::new(), String::new()),
        };
        // A free function's state struct precedes its driver at module scope; a
        // method's is bubbled to the crate root instead (an `impl` cannot hold a
        // struct definition).
        let mut state_structs = Vec::new();
        if !state_struct.is_empty() {
            if self.ctx.is_method {
                state_structs.push(state_struct);
            } else {
                out.push_str(&state_struct);
            }
        }

        // For a method the lint-suppression attribute is applied once on the
        // enclosing `impl`; free functions carry it individually.
        if !self.ctx.is_method {
            out.push_str(line_prefix);
            out.push_str(ALLOW);
            out.push('\n');
        }
        for attr in self.ctx.fn_attrs(index) {
            out.push_str(line_prefix);
            out.push_str(attr);
            out.push('\n');
        }
        out.push_str(line_prefix);
        let suffix = if tc_body { "_tc" } else { "" };
        let body_name = format!("{}{suffix}", ctx.func_ident(index));
        out.push_str(&format!("pub fn {body_name}({params_src}){ret} {{\n"));
        // The guard lives in the body that holds the frame: a trampolined tail call
        // runs after this body returned (and dropped it), so a `return_call` chain
        // stays at one activation. The binding is named because `let _ =` would
        // drop the guard immediately.
        if let (true, Some(limit)) = (guarded, ctx.call_depth_limit) {
            push_body_line(
                out,
                &format!("let __depth = CallDepth::enter({limit});"),
                0,
                line_prefix,
            );
        }

        // Unlike a checkpoint, every function records: a call-free leaf that ran is not cold.
        if ctx.profile_funcs
            && let Some(slot) = index.checked_sub(ctx.imports.len())
        {
            push_body_line(
                out,
                // A plain store, not load-then-store: measured +30-50% on a call-bound `fib`
                // against none for the store (#500).
                &format!(
                    "WASM2RS_PROFILE[{slot}].store(1, ::std::sync::atomic::Ordering::Relaxed);"
                ),
                0,
                line_prefix,
            );
        }
        if ctx.fuel && entry_charge {
            push_body_line(out, FUEL_CHARGE, 0, line_prefix);
        }
        if ctx.epoch && entry_charge {
            push_body_line(out, EPOCH_CHECK, 0, line_prefix);
        }

        // Render the deferred body (consuming it line by line so a huge function
        // is never held twice), then the tail expression at the body's level.
        render_body_into(body, line_prefix, out);
        if let Some(trailing) = trailing {
            push_body_line(out, &trailing, 0, line_prefix);
        }

        out.push_str(line_prefix);
        out.push_str("}\n");

        if has_tc_variant {
            Self::push_tc_companion(ctx, index, params, results, &ret, tc_body, line_prefix, out)?;
        }

        // The sibling part functions follow the driver, at the same scope.
        for line in siblings {
            if !line.is_empty() {
                out.push_str(line_prefix);
                out.push_str(&line);
            }
            out.push('\n');
        }
        Ok(GenMeta {
            rt: Self::rt_with_oob_traps(self.ctx, &self.used_rt, &self.used_helpers),
            helpers: self.used_helpers,
            simd: self.used_simd,
            dispatch_sigs: self.dispatch_sigs,
            uses_eh: self.uses_eh,
            state_structs,
            free_fns: String::new(),
        })
    }
}
