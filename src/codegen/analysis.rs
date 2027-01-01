use super::*;

use std::collections::{HashMap, HashSet};
use std::thread;

use wasmparser::{AbstractHeapType, BlockType, HeapType, Operator, ValType};

use super::parallel::resolve_jobs;
use crate::TranspileError;

/// Whether the module declares at least one struct or array type, so the
/// managed value model ([`GCREF_DEF`]) must be emitted at module scope.
pub(crate) fn declares_gc_types(type_kinds: &[CompositeKind]) -> bool {
    type_kinds
        .iter()
        .any(|k| matches!(k, CompositeKind::Struct(_) | CompositeKind::Array(_)))
}
/// Whether the managed value model ([`GCREF_DEF`]) must be emitted: either the
/// module declares a struct/array type, a body introduces an abstract GC
/// reference (e.g. `ref.null any`) or declares a local of one (both found by
/// [`scan_bodies`], `bodies_use_gc`), or one appears only in a type (a global,
/// signature or table element: [`abstract_gc_in_types`]); the last two also
/// lower to a `GcRef` even without any concrete GC type declared.
pub(crate) fn needs_gc_types(parts: &ModuleParts<'_>, bodies_use_gc: bool) -> bool {
    declares_gc_types(parts.type_kinds) || bodies_use_gc || abstract_gc_in_types(parts)
}
/// Whether an abstract GC reference type (`anyref`, `nullref`, ...) appears in a
/// signature, a global or a table element, so a value of it exists even when no
/// body creates one. (A local's type is checked during [`scan_bodies`].)
fn abstract_gc_in_types(parts: &ModuleParts<'_>) -> bool {
    let is_gc = |ty: &ValType| matches!(ty, ValType::Ref(rt) if abstract_is_gc(rt.heap_type()));
    parts.globals.iter().any(|g| is_gc(&g.ty))
        || parts.imported_globals.iter().any(|g| is_gc(&g.ty))
        // Every function signature (defined or imported, and the one behind a
        // `call_ref`) is in the type section.
        || parts
            .types
            .iter()
            .any(|t| t.params.iter().chain(&t.results).any(is_gc))
        || parts
            .table
            .into_iter()
            .chain(parts.extra_tables)
            .any(|t| is_gc(&t.element))
}
/// Whether `op` creates an abstract GC reference without a concrete struct/array
/// type being declared: either `ref.null` of an abstract GC heap type
/// (`any`/`eq`/`i31`/`struct`/`array`/`none`), `ref.i31` (which produces a
/// `GcRef::I31`), a convert op (which produces/consumes a managed `anyref`), or a
/// block whose single result is one. All force the managed value model to be
/// emitted even with no struct/array type declared.
fn creates_abstract_gc(op: &Operator<'_>) -> bool {
    matches!(op, Operator::RefNull { hty } if abstract_is_gc(*hty))
        // A single-value block result (`(block (result anyref) ..)`).
        || matches!(
            op,
            Operator::Block { blockty: BlockType::Type(ValType::Ref(rt)) }
                | Operator::Loop { blockty: BlockType::Type(ValType::Ref(rt)) }
                | Operator::If { blockty: BlockType::Type(ValType::Ref(rt)) }
                | Operator::TryTable { try_table: wasmparser::TryTable { ty: BlockType::Type(ValType::Ref(rt)), .. } }
                if abstract_is_gc(rt.heap_type())
        )
        || matches!(
            op,
            Operator::RefI31 | Operator::AnyConvertExtern | Operator::ExternConvertAny
        )
}
/// Everything `build_ctx` needs from a single pass over every function body.
///
/// Previously each of these was a separate full scan of all functions' operators
/// (`uses_call_ref`, `uses_array_segment_ops`, `uses_extern_convert`,
/// `continuation_bodies`, plus the suspend/call collection inside
/// `can_suspend_functions` and again in `step_functions`). Most modules use no
/// continuations or GC at all, yet paid for every scan. `scan_bodies` folds them
/// into one traversal; the booleans and per-function tables it returns feed the
/// statefulness decision and the continuation fixpoints downstream.
pub(crate) struct BodyScan {
    /// Per defined function (0-based): its [`FuncFacts`].
    pub(crate) facts: Vec<FuncFacts>,
    /// Continuation bodies: the target of a `ref.func` immediately followed by
    /// `cont.new` (the phase-4 pattern), sorted and deduplicated.
    pub(crate) cont_bodies: Vec<u32>,
    /// The continuation type index of every `cont.new`, unsorted.
    pub(crate) cont_types: Vec<u32>,
    /// Some `cont.new` takes a funcref that is neither the `ref.func` right before it
    /// nor a `ref.null`, so `cont_bodies` does not list every body.
    pub(crate) dynamic_cont: bool,
    /// The targets of the `ref.func`s that something other than `cont.new` consumes,
    /// unsorted: the funcrefs the bodies put in circulation.
    pub(crate) escaping_ref_funcs: Vec<u32>,
    /// Per defined function (0-based): whether its own body has a `suspend`/
    /// `switch` control transfer. Seeds the `can_suspend` fixpoint.
    pub(crate) suspends: Vec<bool>,
    /// Per defined function (0-based): the callees of its direct
    /// `call`/`return_call` edges (full index space). Shared by the `can_suspend`
    /// and `step_functions` fixpoints so neither re-scans.
    pub(crate) calls: Vec<Vec<u32>>,
    /// Per defined function (0-based): the type indices of its `call_indirect`/
    /// `call_ref` (and `return_` forms) sites, sorted and deduplicated. Feeds the
    /// call-depth guard placement ([`call_depth_guards`]).
    pub(crate) indirect_types: Vec<Vec<u32>>,
    /// Per defined function (0-based): whether its body contains a `resume`,
    /// `resume_throw`, `resume_throw_ref` or `switch`.
    pub(crate) resumes: Vec<bool>,
    /// Any body uses `extern.convert_any`/`any.convert_extern` (bridges the
    /// `extern`/`any` hierarchies through the per-instance `extern_box`).
    pub(crate) uses_extern_box: bool,
    /// Any body uses `call_ref`/`return_call_ref` (dispatches through a
    /// `self.call_ref_t{ti}` method).
    pub(crate) uses_call_ref: bool,
    /// Any body uses an array segment operator (`array.new_data`/`init_data`/
    /// `new_elem`/`init_elem`, which read the retained passive segments).
    pub(crate) uses_array_segment_ops: bool,
    /// Whether any body creates, binds, resumes or switches a continuation: each of those calls
    /// into the continuation runtime, even on a null reference where no `cont.new` exists.
    pub(crate) uses_conts: bool,
    /// Any body creates an abstract GC reference ([`creates_abstract_gc`]) or
    /// declares a local of one, so the managed value model must be emitted.
    pub(crate) uses_abstract_gc: bool,
    /// Every function named by a `ref.func` in a body (unsorted, may repeat):
    /// each can become a funcref value, so a `call_indirect` may reach it.
    pub(crate) ref_funcs: Vec<u32>,
}

/// What [`scan_bodies`] found in one defined function's body.
pub(crate) struct FuncFacts {
    /// The locals it writes with `local.set`/`local.tee`. A written local is
    /// unstable (a read of it cannot be reordered past a write) and needs a `mut`
    /// binding.
    pub(crate) mutated: LocalFlags,
    /// The locals named by any `local.get`/`local.set`/`local.tee`. A declared
    /// local outside this set is never mentioned by the lowered body, so its
    /// zero-initialised binding is dead.
    pub(crate) referenced: LocalFlags,
    /// Whether any branch targets the function's own outermost label (see
    /// [`FunctionLabelBranch`]), so the body is wrapped in a synthetic block frame.
    pub(crate) branches_to_function_label: bool,
    /// Whether its body contains a `return` (only a continuation step lowers it
    /// as a branch to the wrapping block).
    pub(crate) has_return: bool,
    /// Whether its body contains a `return_call`/`return_call_indirect`/
    /// `return_call_ref`.
    pub(crate) has_tail_call: bool,
    /// Whether its body can run unbounded guest code: it contains a `loop`, a call
    /// (`call`, `call_indirect`, `call_ref`, and the `return_` forms) or a `resume`/
    /// `switch`. A function with none of them runs a bounded number of steps, so the
    /// fuel/epoch checkpoint at its entry can be skipped.
    pub(crate) needs_entry_checkpoint: bool,
    /// Set when the entry checkpoint can move off the function entry onto a later point
    /// that every path running guest code passes first (see [`EntryArm`]).
    pub(crate) entry_arm: Option<EntryArm>,
}

/// Where the entry checkpoint goes when it is not at the function entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryArm {
    /// The body is `<prefix> if .. [else ..] end <suffix>` with plain code around the `if`
    /// and exactly one arm that can run unbounded guest code: that arm holds every loop and
    /// call of the body, and the checkpoint is its first statement.
    Then,
    Else,
    /// The body starts with this many (at least one) top-level `block`/`if` constructs
    /// that contain no loop, call, `try` or `resume`, and the first top-level operator or
    /// construct after them runs guest code. The checkpoint goes right after the last of
    /// them, so a path that leaves the function from inside them is free.
    After(u32),
}

/// Whether `op` can run unbounded guest code (the operators that make
/// `needs_entry_checkpoint`, plus `suspend`, which is conservatively treated alike).
fn runs_guest_code(op: &Operator<'_>) -> bool {
    matches!(
        op,
        Operator::Loop { .. }
            | Operator::Call { .. }
            | Operator::CallIndirect { .. }
            | Operator::CallRef { .. }
            | Operator::ReturnCall { .. }
            | Operator::ReturnCallIndirect { .. }
            | Operator::ReturnCallRef { .. }
            | Operator::Resume { .. }
            | Operator::ResumeThrow { .. }
            | Operator::ResumeThrowRef { .. }
            | Operator::Switch { .. }
            | Operator::Suspend { .. }
    )
}

/// Whether `op` opens a control construct that a matching `end` (or `delegate`) closes.
fn opens_construct(op: &Operator<'_>) -> bool {
    matches!(
        op,
        Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::Try { .. }
            | Operator::TryTable { .. }
    )
}

/// Recognises the [`FuncFacts::entry_arm`] shape while the operators stream past.
#[derive(Default)]
struct EntryArmScan {
    phase: EntryArmPhase,
    /// Nesting depth inside the function-level `if` (1 = directly in one of its arms).
    depth: u32,
    in_else: bool,
    then_runs: bool,
    else_runs: bool,
}

#[derive(Default, PartialEq, Eq)]
enum EntryArmPhase {
    /// Plain code before the `if`.
    #[default]
    Prefix,
    InIf,
    /// Plain code after the `if`'s `end`, up to the function's `end`.
    After,
    /// Not the supported shape.
    Rejected,
}

impl EntryArmScan {
    fn observe(&mut self, op: &Operator<'_>) {
        let opens = opens_construct(op);
        match self.phase {
            EntryArmPhase::Rejected => {}
            EntryArmPhase::Prefix | EntryArmPhase::After => {
                let is_if = matches!(op, Operator::If { .. });
                if self.phase == EntryArmPhase::Prefix && is_if {
                    self.phase = EntryArmPhase::InIf;
                    self.depth = 1;
                } else if opens || runs_guest_code(op) {
                    self.phase = EntryArmPhase::Rejected;
                }
            }
            EntryArmPhase::InIf => {
                if opens {
                    self.depth = self.depth.saturating_add(1);
                } else if matches!(op, Operator::End | Operator::Delegate { .. }) {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        self.phase = EntryArmPhase::After;
                        return;
                    }
                } else if self.depth == 1 && matches!(op, Operator::Else) {
                    self.in_else = true;
                    return;
                }
                if runs_guest_code(op) {
                    if self.in_else {
                        self.else_runs = true;
                    } else {
                        self.then_runs = true;
                    }
                }
            }
        }
    }

    fn finish(self) -> Option<EntryArm> {
        if self.phase != EntryArmPhase::After {
            return None;
        }
        match (self.then_runs, self.else_runs) {
            (true, false) => Some(EntryArm::Then),
            (false, true) => Some(EntryArm::Else),
            _ => None,
        }
    }
}

/// Recognises the [`EntryArm::After`] shape while the operators stream past.
#[derive(Default)]
struct EntrySinkScan {
    /// Nesting depth inside the current top-level construct (0 = function level).
    depth: u32,
    /// The current top-level construct holds a loop, a call, a `try` or the like.
    runs: bool,
    /// Completed call-free top-level constructs before the first one that runs.
    done: u32,
    /// The first operator or construct that runs guest code was seen.
    stopped: bool,
}

impl EntrySinkScan {
    fn observe(&mut self, op: &Operator<'_>) {
        if self.stopped {
            return;
        }
        let opens = opens_construct(op);
        let plain_construct = matches!(op, Operator::Block { .. } | Operator::If { .. });
        if self.depth == 0 {
            if plain_construct {
                self.depth = 1;
                self.runs = false;
            } else if opens || runs_guest_code(op) {
                self.stopped = true;
            }
            return;
        }
        if opens {
            self.depth = self.depth.saturating_add(1);
        } else if matches!(op, Operator::End | Operator::Delegate { .. }) {
            self.depth = self.depth.saturating_sub(1);
            if self.depth == 0 {
                if self.runs {
                    self.stopped = true;
                } else {
                    self.done = self.done.saturating_add(1);
                }
            }
        }
        // A `try` also disqualifies the construct, wherever it is nested.
        self.runs |=
            runs_guest_code(op) || matches!(op, Operator::Try { .. } | Operator::TryTable { .. });
    }

    fn finish(self) -> Option<EntryArm> {
        (self.stopped && self.done > 0).then_some(EntryArm::After(self.done))
    }
}

/// A per-function flag for each local index, a dense replacement for a
/// `HashSet<u32>` (it is queried on every `local.get`). Indices past the
/// function's local count are never set and read as unset.
#[derive(Clone, Default)]
pub(crate) struct LocalFlags(Vec<bool>);

impl LocalFlags {
    fn with_len(n: usize) -> Self {
        Self(vec![false; n])
    }

    /// A copy with the first `n` locals (the parameters) also flagged, for a
    /// function that reassigns its parameters to loop on a self tail call.
    pub(crate) fn with_first_marked(&self, n: usize) -> Self {
        let mut flags = self.clone();
        for flag in flags.0.iter_mut().take(n) {
            *flag = true;
        }
        flags
    }

    fn insert(&mut self, index: u32) {
        if let Some(flag) = self.0.get_mut(index as usize) {
            *flag = true;
        }
    }

    pub(crate) fn contains(&self, index: u32) -> bool {
        self.0.get(index as usize).copied().unwrap_or(false)
    }
}

/// Tracks control depth over one body's operators to find a branch that targets
/// the function's own outermost label (a relative depth equal to the number of
/// enclosing regions at that point). Fed by [`scan_bodies`] so the body is not
/// re-parsed per function.
#[derive(Default)]
struct FunctionLabelBranch {
    depth: u32,
    found: bool,
}

impl FunctionLabelBranch {
    fn observe(&mut self, op: &Operator<'_>) -> Result<(), TranspileError> {
        let depth = self.depth;
        match op {
            // A `try_table` clause's label is counted from outside the region, i.e.
            // at the depth before this operator opens it.
            Operator::TryTable { try_table } => {
                if try_table.catches.iter().any(|catch| match *catch {
                    wasmparser::Catch::One { label, .. }
                    | wasmparser::Catch::OneRef { label, .. }
                    | wasmparser::Catch::All { label }
                    | wasmparser::Catch::AllRef { label } => label == depth,
                }) {
                    self.found = true;
                }
                self.depth = depth.saturating_add(1);
            }
            Operator::Block { .. }
            | Operator::Loop { .. }
            | Operator::If { .. }
            | Operator::Try { .. } => self.depth = depth.saturating_add(1),
            Operator::End | Operator::Delegate { .. } => self.depth = depth.saturating_sub(1),
            Operator::Br { relative_depth }
            | Operator::BrIf { relative_depth }
            | Operator::BrOnNull { relative_depth }
            | Operator::BrOnNonNull { relative_depth }
            | Operator::BrOnCast { relative_depth, .. }
            | Operator::BrOnCastFail { relative_depth, .. }
                if *relative_depth == depth =>
            {
                self.found = true;
            }
            Operator::BrTable { targets } => {
                for target in targets.targets() {
                    if target? == depth {
                        self.found = true;
                    }
                }
                if targets.default() == depth {
                    self.found = true;
                }
            }
            // A `(on $tag $label)` handler branches to its label like `br` does.
            Operator::Resume { resume_table, .. } | Operator::ResumeThrow { resume_table, .. }
                if resume_table.handlers.iter().any(|handler| {
                    matches!(handler, wasmparser::Handle::OnLabel { label, .. } if *label == depth)
                }) =>
            {
                self.found = true;
            }
            _ => {}
        }
        Ok(())
    }
}

/// One function's contribution to a [`BodyScan`], computed independently of every
/// other function so the scan can run on several threads and be merged in index
/// order.
#[derive(Default)]
struct FuncScan {
    mutated: LocalFlags,
    referenced: LocalFlags,
    cont_bodies: Vec<u32>,
    cont_types: Vec<u32>,
    dynamic_cont: bool,
    escaping_ref_funcs: Vec<u32>,
    suspends: bool,
    branches_to_function_label: bool,
    has_return: bool,
    has_tail_call: bool,
    has_loop: bool,
    entry_arm: EntryArmScan,
    entry_sink: EntrySinkScan,
    calls: Vec<u32>,
    indirect_types: Vec<u32>,
    resumes: bool,
    uses_extern_box: bool,
    uses_call_ref: bool,
    uses_array_segment_ops: bool,
    uses_conts: bool,
    uses_abstract_gc: bool,
    ref_funcs: Vec<u32>,
}

fn scan_function(input: &FuncInput<'_>) -> Result<FuncScan, TranspileError> {
    let mut scan = FuncScan::default();
    let mut n_locals = input.params.len();
    for local in input.body.get_locals_reader()? {
        let (count, ty) = local?;
        if matches!(ty, ValType::Ref(rt) if abstract_is_gc(rt.heap_type())) {
            scan.uses_abstract_gc = true;
        }
        n_locals = n_locals.saturating_add(count as usize);
    }
    scan.mutated = LocalFlags::with_len(n_locals);
    scan.referenced = LocalFlags::with_len(n_locals);
    // `ref.func` immediately followed by `cont.new` names a continuation
    // body; any other operator breaks the adjacency, so every non-matching
    // arm clears `last_ref`.
    // `Some(None)` is a `ref.null`: before `cont.new` it only traps, so it adds no
    // funcref to account for.
    let mut last_ref: Option<Option<u32>> = None;
    let mut label_branch = FunctionLabelBranch::default();
    for item in input.body.get_operators_reader()?.into_iter_with_offsets() {
        let (op, offset) = item?;
        label_branch.observe(&op).map_err(|e| e.at_offset(offset))?;
        scan.entry_arm.observe(&op);
        scan.entry_sink.observe(&op);
        scan.has_return |= matches!(op, Operator::Return);
        scan.has_tail_call |= matches!(
            op,
            Operator::ReturnCall { .. }
                | Operator::ReturnCallIndirect { .. }
                | Operator::ReturnCallRef { .. }
        );
        if !scan.uses_abstract_gc && creates_abstract_gc(&op) {
            scan.uses_abstract_gc = true;
        }
        scan.has_loop |= matches!(op, Operator::Loop { .. });
        if let Some(Some(f)) = last_ref
            && !matches!(op, Operator::ContNew { .. })
        {
            scan.escaping_ref_funcs.push(f);
        }
        match op {
            Operator::RefFunc { function_index } => {
                scan.ref_funcs.push(function_index);
                last_ref = Some(Some(function_index));
                continue;
            }
            Operator::RefNull { .. } => {
                last_ref = Some(None);
                continue;
            }
            Operator::ContNew { cont_type_index } => {
                scan.uses_conts = true;
                scan.cont_types.push(cont_type_index);
                match last_ref {
                    Some(Some(f)) => scan.cont_bodies.push(f),
                    Some(None) => {}
                    None => scan.dynamic_cont = true,
                }
            }
            Operator::LocalSet { local_index } | Operator::LocalTee { local_index } => {
                scan.mutated.insert(local_index);
                scan.referenced.insert(local_index);
            }
            Operator::LocalGet { local_index } => scan.referenced.insert(local_index),
            Operator::Suspend { .. } => scan.suspends = true,
            Operator::ContBind { .. } => scan.uses_conts = true,
            Operator::Switch { .. } => {
                scan.uses_conts = true;
                scan.suspends = true;
                scan.resumes = true;
            }
            Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
                scan.calls.push(function_index);
            }
            Operator::AnyConvertExtern | Operator::ExternConvertAny => {
                scan.uses_extern_box = true;
            }
            Operator::CallIndirect { type_index, .. }
            | Operator::ReturnCallIndirect { type_index, .. } => {
                scan.indirect_types.push(type_index);
            }
            Operator::CallRef { type_index } | Operator::ReturnCallRef { type_index } => {
                scan.uses_call_ref = true;
                scan.indirect_types.push(type_index);
            }
            Operator::Resume { .. }
            | Operator::ResumeThrow { .. }
            | Operator::ResumeThrowRef { .. } => {
                scan.resumes = true;
                scan.uses_conts = true;
            }
            Operator::ArrayNewData { .. }
            | Operator::ArrayInitData { .. }
            | Operator::ArrayNewElem { .. }
            | Operator::ArrayInitElem { .. } => scan.uses_array_segment_ops = true,
            _ => {}
        }
        last_ref = None;
    }
    scan.branches_to_function_label = label_branch.found;
    scan.indirect_types.sort_unstable();
    scan.indirect_types.dedup();
    Ok(scan)
}

/// Scans `funcs` in order, stopping at the first failing function.
fn scan_chunk(funcs: &[FuncInput<'_>]) -> Result<Vec<FuncScan>, TranspileError> {
    funcs.iter().map(scan_function).collect()
}

/// Scan every function body exactly once, collecting all the whole-module
/// operator facts `build_ctx` needs (see [`BodyScan`]). Each of the flagged
/// operators forces the module to be emitted as a `struct Instance` because it
/// reaches per-instance state that free functions cannot.
///
/// Functions are scanned independently on up to `jobs` threads (see
/// [`resolve_jobs`]) and merged in index order, so the result, and which error
/// surfaces first, match a serial scan.
pub(crate) fn scan_bodies(
    funcs: &[FuncInput<'_>],
    jobs: usize,
) -> Result<BodyScan, TranspileError> {
    let jobs = resolve_jobs(jobs, funcs.len());
    let per_func = if jobs <= 1 {
        scan_chunk(funcs)?
    } else {
        let chunk_len = funcs.len().div_ceil(jobs);
        let chunks: Vec<Result<Vec<FuncScan>, TranspileError>> = thread::scope(|scope| {
            let pending: Vec<_> = funcs
                .chunks(chunk_len)
                .map(|chunk| {
                    // A thread that cannot be started leaves its chunk to this one.
                    thread::Builder::new()
                        .spawn_scoped(scope, move || scan_chunk(chunk))
                        .map_err(|_| chunk)
                })
                .collect();
            pending
                .into_iter()
                .map(|spawned| match spawned {
                    Ok(handle) => handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                    Err(chunk) => scan_chunk(chunk),
                })
                .collect()
        });
        let mut all = Vec::with_capacity(funcs.len());
        for chunk in chunks {
            all.extend(chunk?);
        }
        all
    };
    let mut scan = BodyScan {
        facts: Vec::with_capacity(funcs.len()),
        cont_bodies: Vec::new(),
        cont_types: Vec::new(),
        dynamic_cont: false,
        escaping_ref_funcs: Vec::new(),
        suspends: Vec::with_capacity(funcs.len()),
        calls: Vec::with_capacity(funcs.len()),
        indirect_types: Vec::with_capacity(funcs.len()),
        resumes: Vec::with_capacity(funcs.len()),
        uses_extern_box: false,
        uses_call_ref: false,
        uses_array_segment_ops: false,
        uses_conts: false,
        uses_abstract_gc: false,
        ref_funcs: Vec::new(),
    };
    for f in per_func {
        scan.facts.push(FuncFacts {
            mutated: f.mutated,
            referenced: f.referenced,
            branches_to_function_label: f.branches_to_function_label,
            has_return: f.has_return,
            has_tail_call: f.has_tail_call,
            // `calls` and `indirect_types` cover every call form, tail calls included. A
            // `resume` (or `switch`) runs guest code like a call does.
            needs_entry_checkpoint: f.has_loop
                || f.resumes
                || !f.calls.is_empty()
                || !f.indirect_types.is_empty(),
            entry_arm: f.entry_arm.finish().or_else(|| f.entry_sink.finish()),
        });
        scan.cont_bodies.extend(f.cont_bodies);
        scan.cont_types.extend(f.cont_types);
        scan.dynamic_cont |= f.dynamic_cont;
        scan.escaping_ref_funcs.extend(f.escaping_ref_funcs);
        scan.suspends.push(f.suspends);
        scan.calls.push(f.calls);
        scan.indirect_types.push(f.indirect_types);
        scan.resumes.push(f.resumes);
        scan.uses_extern_box |= f.uses_extern_box;
        scan.uses_call_ref |= f.uses_call_ref;
        scan.uses_array_segment_ops |= f.uses_array_segment_ops;
        scan.uses_conts |= f.uses_conts;
        scan.uses_abstract_gc |= f.uses_abstract_gc;
        scan.ref_funcs.extend(f.ref_funcs);
    }
    scan.cont_bodies.sort_unstable();
    scan.cont_bodies.dedup();
    Ok(scan)
}
/// The functions that can transitively reach a control transfer (`suspend` or
/// `switch`): either directly in their own body, or through a `call`/`return_call`
/// to another function that can. Computed as a fixpoint over the direct-call graph
/// (full index space). A caller reaching one must itself become a step function so
/// the transfer can propagate up through a cross-call checkpoint.
///
/// Indirect edges (`call_indirect`/`call_ref`) are deliberately ignored: a step
/// function may not cross them, and no indirect call can reach one (it is barred from
/// element segments, or [`reject_indirectly_called_continuations`] rejects the call).
/// Imported functions never transfer (they have no body).
pub(crate) fn can_suspend_functions(
    n_imports: usize,
    suspends: &[bool],
    calls: &[Vec<u32>],
) -> Result<HashSet<u32>, TranspileError> {
    let mut can: HashSet<u32> = HashSet::new();
    for (i, &s) in suspends.iter().enumerate() {
        if s {
            can.insert(index_u32(n_imports + i)?);
        }
    }
    loop {
        let mut changed = false;
        for (i, callees) in calls.iter().enumerate() {
            let fidx = index_u32(n_imports + i)?;
            if !can.contains(&fidx) && callees.iter().any(|g| can.contains(g)) {
                can.insert(fidx);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(can)
}
/// The functions emitted as resumable `cont_step_func{N}` state machines: every
/// continuation body, plus every function transitively reachable from one
/// through a suspend-crossing `call` (a call to a function that can suspend).
///
/// Also returns, per step function, the callee of its single tail cross-call
/// checkpoint (the last `call` to another step function), used to nest that
/// callee's frame inside the caller's. A recursive checkpoint chain would give
/// an infinitely-nested frame, so it is rejected here.
pub(crate) fn step_functions(
    n_imports: usize,
    cont_bodies: &[u32],
    can_suspend: &HashSet<u32>,
    calls: &[Vec<u32>],
) -> Result<(Vec<u32>, HashMap<u32, u32>), TranspileError> {
    let defined_index = |f: u32| (f as usize).checked_sub(n_imports);

    let mut step: std::collections::BTreeSet<u32> = cont_bodies.iter().copied().collect();
    loop {
        let mut changed = false;
        for f in step.iter().copied().collect::<Vec<_>>() {
            let Some(di) = defined_index(f) else { continue };
            for &g in &calls[di] {
                if can_suspend.contains(&g) && step.insert(g) {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // The tail checkpoint is the *first* call to another step function, matching
    // `begin_checkpoint`, which accepts the first and rejects any later one (only
    // one cross-call checkpoint is allowed per body).
    let mut checkpoint: HashMap<u32, u32> = HashMap::new();
    for &f in &step {
        let Some(di) = defined_index(f) else { continue };
        if let Some(&g) = calls[di].iter().find(|g| step.contains(g)) {
            checkpoint.insert(f, g);
        }
    }
    // A checkpoint chain that loops back would nest frames without bound.
    for &start in checkpoint.keys() {
        let mut cur = start;
        for _ in 0..=step.len() {
            match checkpoint.get(&cur) {
                Some(&next) => cur = next,
                None => break,
            }
        }
        if checkpoint.contains_key(&cur) {
            return Err(TranspileError::unsupported(
                "recursive continuation call chain: a cross-call checkpoint that \
                 loops back would nest frames without bound"
                    .into(),
            ));
        }
    }

    Ok((step.into_iter().collect(), checkpoint))
}
/// The local types (by index) of each step function, its parameters followed by
/// its declared locals, so `render` can give each `ContFrame` a field per local.
pub(crate) fn step_function_locals(
    funcs: &[FuncInput<'_>],
    n_imports: usize,
    step_set: &[u32],
) -> Result<HashMap<u32, Vec<ValType>>, TranspileError> {
    let mut map = HashMap::new();
    for &f in step_set {
        let Some(di) = (f as usize).checked_sub(n_imports) else {
            continue;
        };
        let Some(input) = funcs.get(di) else { continue };
        let mut locals = input.params.to_vec();
        for local in input.body.get_locals_reader()? {
            let (count, ty) = local?;
            for _ in 0..count {
                locals.push(ty);
            }
        }
        map.insert(f, locals);
    }
    Ok(map)
}

/// The function types underlying the continuation types `cont_types`, sorted and
/// deduplicated.
pub(crate) fn cont_func_types(kinds: &[CompositeKind], cont_types: &[u32]) -> Vec<u32> {
    let mut types: Vec<u32> = cont_types
        .iter()
        .filter_map(|&ct| match kinds.get(ct as usize) {
            Some(CompositeKind::Cont(ft)) => Some(*ft),
            _ => None,
        })
        .collect();
    types.sort_unstable();
    types.dedup();
    types
}

/// Whether the function at full index `fidx` is a step function of the sorted `step_set`.
pub(crate) fn is_step_function(step_set: &[u32], fidx: usize) -> bool {
    u32::try_from(fidx).is_ok_and(|f| step_set.binary_search(&f).is_ok())
}

/// Reject an indirect call (`call_indirect`/`call_ref`) whose targets include a step
/// function: there is no `func{N}` for it to enter.
pub(crate) fn reject_indirectly_called_continuations(
    indirect_types: &[Vec<u32>],
    targets: &[Vec<usize>],
    step_set: &[u32],
) -> Result<(), TranspileError> {
    let types: std::collections::BTreeSet<u32> = indirect_types.iter().flatten().copied().collect();
    for ty in types {
        let step = targets
            .get(ty as usize)
            .and_then(|funcs| funcs.iter().find(|&&f| is_step_function(step_set, f)));
        if let Some(&f) = step {
            return Err(TranspileError::unsupported(
                "continuation body that suspends can also be called indirectly".into(),
            )
            .in_func(f));
        }
    }
    Ok(())
}

/// Reject uses of a continuation step function that would need an ordinary
/// `func{N}` method. A step function is emitted only as a resumable
/// `cont_step_func{N}`, so a direct `call`/`return_call` from a *non-step*
/// function, a `ref.func` used for anything but the immediately-following
/// `cont.new`, or an element-segment entry (which feeds `call_indirect`) would
/// all reference a method that is never emitted. Likewise a global initialiser that names one,
/// or an entry point (`entry_points`: the exports and the `start` function). A `call` from
/// *within* another step function is the legitimate cross-call checkpoint and is allowed.
///
/// `nameable` (sorted) lists the bodies whose funcref may travel as a value, because
/// the module's `cont_new_t{ti}` methods recognise it: they may appear anywhere but
/// as an entry point.
pub(crate) fn reject_dual_use_continuations(
    funcs: &[FuncInput<'_>],
    elements: &[ElemSegment],
    step_set: &[u32],
    nameable: &[u32],
    n_imports: usize,
    global_funcs: &[u32],
    entry_points: impl IntoIterator<Item = u32>,
) -> Result<(), TranspileError> {
    if step_set.is_empty() {
        return Ok(());
    }
    let is_step = |f: u32| step_set.binary_search(&f).is_ok();
    let is_bound_to_cont_new = |f: u32| is_step(f) && nameable.binary_search(&f).is_err();
    for (i, input) in funcs.iter().enumerate() {
        let container_is_step = is_step(index_u32(n_imports + i)?);
        // A `ref.func` awaiting its consumer; legitimate only when the very next
        // operator is the `cont.new` that turns it into a continuation handle.
        let mut pending_ref_func: Option<u32> = None;
        for item in input.body.get_operators_reader()?.into_iter_with_offsets() {
            let (op, offset) = item.map_err(TranspileError::from)?;
            if let Some(f) = pending_ref_func.take()
                && is_bound_to_cont_new(f)
                && !matches!(op, Operator::ContNew { .. })
            {
                return Err(TranspileError::unsupported(
                    "continuation step function used as a plain funcref".into(),
                )
                .at_offset(offset)
                .in_func(n_imports + i));
            }
            match op {
                Operator::RefFunc { function_index } => pending_ref_func = Some(function_index),
                Operator::Call { function_index } | Operator::ReturnCall { function_index }
                    if is_step(function_index) && !container_is_step =>
                {
                    return Err(TranspileError::unsupported(
                        "continuation step function is called directly outside a continuation"
                            .into(),
                    )
                    .at_offset(offset)
                    .in_func(n_imports + i));
                }
                _ => {}
            }
        }
    }
    // A global initialiser names the function as a plain funcref too; an export or the
    // start function is called as a `func{N}`.
    if global_funcs.iter().any(|&f| is_bound_to_cont_new(f))
        || entry_points.into_iter().any(is_step)
    {
        return Err(TranspileError::unsupported(
            "continuation step function is exported or used in a global initialiser, \
             or is the start function"
                .into(),
        ));
    }
    for seg in elements {
        if seg.funcs.iter().any(|f| is_bound_to_cont_new(*f)) {
            return Err(TranspileError::unsupported(
                "continuation step function appears in an element segment".into(),
            ));
        }
    }
    Ok(())
}
pub(crate) fn rust_type(
    ty: ValType,
    kinds: &[CompositeKind],
) -> Result<&'static str, TranspileError> {
    match ty {
        ValType::I32 => Ok("i32"),
        ValType::I64 => Ok("i64"),
        ValType::F32 => Ok("f32"),
        ValType::F64 => Ok("f64"),
        // A `funcref` is a function index and an `externref` is an opaque host
        // handle; both are represented as a `u32` (`u32::MAX` is null), matching
        // the table's element representation.
        ValType::Ref(rt) if is_abstract_u32_ref(rt) => Ok("u32"),
        // An abstract GC reference (`any`/`eq`/`i31`/`struct`/`array`/`none`) is a
        // managed `GcRef` handle. An `i31ref` rides as the `GcRef::I31` variant so
        // it can flow through an `anyref`/`eqref` alongside heap objects.
        ValType::Ref(rt) if abstract_is_gc(rt.heap_type()) => Ok("GcRef"),
        // A concrete typed reference `(ref $t)` / `(ref null $t)`. A funcref-typed
        // one lowers to `u32` (a function index) like the abstract `funcref`,
        // while a struct/array-typed one is a managed `GcRef` handle.
        ValType::Ref(rt) if matches!(rt.heap_type(), HeapType::Concrete(_)) => {
            if concrete_is_gc(rt.heap_type(), kinds) {
                Ok("GcRef")
            } else {
                Ok("u32")
            }
        }
        // A v128 is a 128-bit value; it is held as a `u128` and lane operations
        // reinterpret its bits (little-endian) into the relevant lane type.
        ValType::V128 => Ok("u128"),
        other => Err(TranspileError::unsupported(format!("value type {other:?}"))),
    }
}
/// Whether `ty` is a reference lowered to a `u32` handle (`funcref`, `externref`,
/// a function or continuation reference) rather than a managed `GcRef`.
pub(crate) fn is_u32_ref(ty: ValType, kinds: &[CompositeKind]) -> Result<bool, TranspileError> {
    Ok(matches!(ty, ValType::Ref(_)) && rust_type(ty, kinds)? == "u32")
}
/// Whether a heap type is one of the bottom types `nofunc`/`noextern`/`nocont`: a
/// reference of that type can only be null, and lowers like its top type (a `u32`
/// handle, `u32::MAX` null).
pub(crate) fn is_bottom_u32_heap(hty: HeapType) -> bool {
    matches!(
        hty,
        HeapType::Abstract {
            ty: AbstractHeapType::NoFunc | AbstractHeapType::NoExtern | AbstractHeapType::NoCont,
            ..
        }
    )
}
/// Whether a reference type lowers to a plain `u32` handle (`u32::MAX` is null): a
/// `funcref`, `externref`, `contref` or one of their bottom types.
pub(crate) fn is_abstract_u32_ref(rt: wasmparser::RefType) -> bool {
    rt.is_func_ref()
        || rt.is_extern_ref()
        || is_cont_heap(rt.heap_type())
        || is_bottom_u32_heap(rt.heap_type())
}

/// Whether a heap type is the abstract `cont` type: a `contref` is a `u32` handle
/// into the continuation store, like a concrete continuation reference.
pub(crate) fn is_cont_heap(hty: HeapType) -> bool {
    matches!(
        hty,
        HeapType::Abstract {
            ty: AbstractHeapType::Cont,
            ..
        }
    )
}

/// Whether a heap type is `exn` or its bottom `noexn`: an `exnref` is a managed
/// `GcRef::Exn` sharing the caught exception.
pub(crate) fn is_exn_hierarchy(hty: HeapType) -> bool {
    matches!(
        hty,
        HeapType::Abstract {
            ty: AbstractHeapType::Exn | AbstractHeapType::NoExn,
            ..
        }
    )
}
/// Whether a heap type is one of the abstract GC heap types (`any`/`eq`/`i31`/
/// `struct`/`array`/`none`), which lower to the managed `GcRef` value model. The
/// abstract `func`/`nofunc`/`extern`/`noextern` types are deliberately excluded
/// (they keep the `u32` lowering). `i31` is included: its payload rides as
/// `GcRef::I31` so it unifies with the `any`/`eq` hierarchy.
pub(crate) fn abstract_is_gc(hty: HeapType) -> bool {
    matches!(
        hty,
        HeapType::Abstract {
            ty: AbstractHeapType::Any
                | AbstractHeapType::Eq
                | AbstractHeapType::I31
                | AbstractHeapType::Struct
                | AbstractHeapType::Array
                | AbstractHeapType::None,
            ..
        }
    ) || is_exn_hierarchy(hty)
}
/// Whether a concrete heap type names a struct or array type (a managed `GcRef`)
/// rather than a function type (a `u32` funcref). Unknown or non-module indices
/// conservatively fall back to the funcref lowering.
pub(crate) fn concrete_is_gc(hty: HeapType, kinds: &[CompositeKind]) -> bool {
    let HeapType::Concrete(idx) = hty else {
        return false;
    };
    let Some(module_idx) = idx.as_module_index() else {
        return false;
    };
    matches!(
        kinds.get(module_idx as usize),
        Some(CompositeKind::Struct(_) | CompositeKind::Array(_))
    )
}
/// The Rust type name of each value type, in order.
pub(crate) fn rust_types(
    tys: &[ValType],
    kinds: &[CompositeKind],
) -> Result<Vec<&'static str>, TranspileError> {
    tys.iter().map(|ty| rust_type(*ty, kinds)).collect()
}
/// The unsigned integer type used to reinterpret `ty` for unsigned operations.
pub(crate) fn unsigned_type(ty: ValType) -> Result<&'static str, TranspileError> {
    match ty {
        ValType::I32 => Ok("u32"),
        ValType::I64 => Ok("u64"),
        other => Err(TranspileError::unsupported(format!(
            "unsigned operation on {other:?}"
        ))),
    }
}
pub(crate) fn default_value(ty: ValType, kinds: &[CompositeKind]) -> &'static str {
    match ty {
        ValType::F32 | ValType::F64 => "0.0",
        // A struct/array reference, or an abstract GC type (`any`/`eq`/`i31`/…),
        // defaults to the managed null handle.
        ValType::Ref(rt)
            if concrete_is_gc(rt.heap_type(), kinds) || abstract_is_gc(rt.heap_type()) =>
        {
            "GcRef::Null"
        }
        // A default `funcref`/`externref` (and any concrete typed funcref) is
        // null.
        ValType::Ref(rt)
            if is_abstract_u32_ref(rt) || matches!(rt.heap_type(), HeapType::Concrete(_)) =>
        {
            "u32::MAX"
        }
        _ => "0",
    }
}

/// Where the call-depth guard (see `TranspileOptions::call_depth_limit`) goes.
#[derive(Default)]
pub(crate) struct CallDepthGuards {
    /// Per defined function (0-based): whether its body enters the counter.
    pub(crate) funcs: Vec<bool>,
    /// The function type indices whose `call_ref_t{ti}` dispatch method enters the
    /// counter, covering every `call_indirect`/`call_ref` of that type at once.
    pub(crate) dispatch: HashSet<u32>,
}

/// Places the call-depth guard where it is needed, rather than on every function.
///
/// The guard exists to bound native recursion. A recursion, direct or through any
/// mix of calls, is a cycle in the call graph, so it is enough that every cycle
/// passes through at least one guarded node: each trip around the cycle then counts
/// at least one activation and the limit trips. A function on no cycle (a leaf, or
/// anything only ever called from above) can never be re-entered while active and
/// pays nothing.
///
/// The graph over-approximates what can happen at run time:
///
/// * a direct `call`/`return_call` is an edge to its callee;
/// * a `call_indirect`/`call_ref` (and `return_` form) is an edge to a *dispatch*
///   node of its type, which has an edge to every function of a compatible type that
///   a funcref can name (`targets`, per type index: those in an element segment, a
///   `ref.func` or an initialiser, and every function when the host can mint
///   funcrefs). The dispatch node is the generated `call_ref_t{ti}` method, so it
///   can carry a guard of its own;
/// * under `reentrant_imports`, a call to a host import (and a dispatch that can
///   reach an external handle) is an edge to every defined function, since the host
///   can call any of them back.
///
/// Guarding a dispatch node counts every indirect call of its type and no direct
/// call, which is far cheaper than guarding the many functions that a coarse,
/// signature-level indirect edge puts on a cycle (virtual calls make most of a C++
/// module's functions look recursive, while indirect calls are rare next to direct
/// ones). So every dispatch node starts out guarded, a depth-first search then
/// marks the functions needed to break the remaining (direct) cycles (every cycle
/// contains a DFS back edge `u -> v`, and `v` takes the guard), and a final pass
/// drops each guard that the others already make redundant. The result is a
/// sufficient set, not a minimum one.
///
/// A module with continuations falls back to guarding every function: their step
/// functions cannot carry a guard, so a cycle through one could not be assigned a
/// guard.
///
/// The recursion bound this gives is `limit` guarded activations times the longest
/// run of unguarded frames between two guarded ones; that run lies on an acyclic
/// path, so it is finite, but it is not 1.
pub(crate) fn call_depth_guards(
    ctx: &ModuleCtx<'_>,
    targets: &[Vec<usize>],
    calls: &[Vec<u32>],
    indirect_types: &[Vec<u32>],
    resumes: &[bool],
) -> CallDepthGuards {
    let n_funcs = calls.len();
    let n_imports = ctx.imports.len();
    if !ctx.cont.step_set.is_empty() || !ctx.cont.bodies.is_empty() || resumes.iter().any(|&r| r) {
        return CallDepthGuards {
            funcs: vec![true; n_funcs],
            dispatch: HashSet::new(),
        };
    }
    let defined = |f: usize| f.checked_sub(n_imports).filter(|&d| d < n_funcs);
    let is_host_import = |callee: usize| {
        let import = if callee < n_imports {
            ctx.imports.get(callee)
        } else {
            ctx.tail_imports.get(callee - n_imports - n_funcs)
        };
        import.is_some_and(|im| im.wasi.is_none())
    };

    // Node ids: the defined functions, then one dispatch node per function type used
    // by an indirect call, then (only if the host can re-enter) the host hub.
    let mut hub_of_type: HashMap<u32, usize> = HashMap::new();
    let mut hub_types: Vec<u32> = Vec::new();
    let mut edges: Vec<Vec<usize>> = Vec::with_capacity(n_funcs);
    let mut calls_host = vec![false; n_funcs];
    for d in 0..n_funcs {
        let mut out: Vec<usize> = Vec::new();
        for &callee in &calls[d] {
            let callee = callee as usize;
            if let Some(cd) = defined(callee) {
                out.push(cd);
            } else if ctx.reentrant_imports {
                calls_host[d] |= is_host_import(callee);
            }
        }
        for &ty in &indirect_types[d] {
            let next = n_funcs + hub_types.len();
            let hub = *hub_of_type.entry(ty).or_insert_with(|| {
                hub_types.push(ty);
                next
            });
            out.push(hub);
        }
        edges.push(out);
    }
    let host_hub = (ctx.reentrant_imports && calls_host.iter().any(|&h| h)
        || ctx.reentrant_imports && ctx.has_imports && !hub_types.is_empty())
    .then_some(n_funcs + hub_types.len());
    for (d, out) in edges.iter_mut().enumerate() {
        if calls_host[d] {
            out.extend(host_hub);
        }
    }
    for &ty in &hub_types {
        let mut out: Vec<usize> = targets
            .get(ty as usize)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|&t| defined(t))
            .collect();
        // An external handle the host resolves may call back into the module.
        if ctx.reentrant_imports && ctx.has_imports {
            out.extend(host_hub);
        }
        edges.push(out);
    }
    if host_hub.is_some() {
        edges.push((0..n_funcs).collect());
    }

    // Every dispatch node starts guarded; the DFS only walks unguarded nodes.
    let n_nodes = edges.len();
    let mut guarded = vec![false; n_nodes];
    for slot in guarded
        .iter_mut()
        .take(n_funcs + hub_types.len())
        .skip(n_funcs)
    {
        *slot = true;
    }
    // `state` is 0 unvisited, 1 on the stack, 2 finished.
    let mut state = vec![0u8; n_nodes];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for root in 0..n_nodes {
        if state[root] != 0 || guarded[root] {
            continue;
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some(top) = stack.last_mut() {
            let (u, next) = *top;
            let Some(&v) = edges[u].get(next) else {
                state[u] = 2;
                stack.pop();
                continue;
            };
            top.1 += 1;
            if guarded[v] {
                continue;
            }
            match state[v] {
                0 => {
                    state[v] = 1;
                    stack.push((v, 0));
                }
                // A back edge closes a cycle through `v`.
                1 => guarded[v] = true,
                _ => {}
            }
        }
    }
    // The DFS and the initial dispatch guards over-mark: drop a guard when the others
    // already break every cycle through its node, i.e. the node cannot reach itself
    // without crossing another guarded node. Functions go first, so a dispatch guard
    // (the cheaper one) is the survivor when either would do.
    let mut seen = vec![0u32; n_nodes];
    let mut epoch = 0u32;
    let mut work: Vec<usize> = Vec::new();
    for g in (0..n_funcs).chain(n_funcs..n_funcs + hub_types.len()) {
        if !guarded[g] {
            continue;
        }
        guarded[g] = false;
        epoch += 1;
        work.clear();
        work.extend(edges[g].iter().copied());
        let mut on_cycle = false;
        while let Some(v) = work.pop() {
            if v == g {
                on_cycle = true;
                break;
            }
            if guarded[v] || seen[v] == epoch {
                continue;
            }
            seen[v] = epoch;
            work.extend(edges[v].iter().copied());
        }
        guarded[g] = on_cycle;
    }
    let dispatch = hub_types
        .iter()
        .enumerate()
        .filter(|&(h, _)| guarded[n_funcs + h])
        .map(|(_, &ty)| ty)
        .collect();
    guarded.truncate(n_funcs);
    CallDepthGuards {
        funcs: guarded,
        dispatch,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;
    use wasmparser::{FunctionBody, Parser, Payload};

    /// The bodies of every function in the module `wat`, in order.
    fn bodies(wasm: &[u8]) -> Vec<FunctionBody<'_>> {
        Parser::new(0)
            .parse_all(wasm)
            .filter_map(|p| match p.unwrap() {
                Payload::CodeSectionEntry(b) => Some(b),
                _ => None,
            })
            .collect()
    }

    fn has_return(scan: &BodyScan) -> Vec<bool> {
        scan.facts.iter().map(|f| f.has_return).collect()
    }

    fn branches_to_function_label(scan: &BodyScan) -> Vec<bool> {
        scan.facts
            .iter()
            .map(|f| f.branches_to_function_label)
            .collect()
    }

    #[test]
    fn only_references_lowered_to_a_u32_handle_are_u32_refs() {
        use wasmparser::{PackedIndex, RefType};
        let kinds = [
            CompositeKind::Func,
            CompositeKind::Struct(Vec::new()),
            CompositeKind::Cont(0),
        ];
        let concrete = |idx: u32| {
            ValType::Ref(RefType::concrete(
                true,
                PackedIndex::from_module_index(idx).unwrap(),
            ))
        };
        for handle in [
            ValType::FUNCREF,
            ValType::EXTERNREF,
            concrete(0),
            concrete(2),
        ] {
            assert!(is_u32_ref(handle, &kinds).unwrap(), "{handle:?}");
        }
        for other in [
            ValType::I32,
            ValType::F64,
            ValType::V128,
            concrete(1),
            ValType::Ref(RefType::ANYREF),
            // An `exnref` is a managed `GcRef::Exn`, not a handle.
            ValType::EXNREF,
        ] {
            assert!(!is_u32_ref(other, &kinds).unwrap(), "{other:?}");
        }
    }

    #[test]
    fn scan_records_the_locals_each_function_writes() {
        let wasm = wat::parse_str(
            r#"(module
                (func (param i32) (local i32 i32)
                  (local.set 1 (i32.const 1))
                  (drop (local.tee 0 (i32.const 2))))
                (func (param i32) (local i32)
                  (drop (local.get 0)) (drop (local.get 1)))
                (func (local i32 i32 i32)
                  (block (loop (local.set 2 (i32.const 7)) (br 1)))))"#,
        )
        .unwrap();
        let bodies = bodies(&wasm);
        let inputs: Vec<FuncInput<'_>> = bodies
            .iter()
            .map(|body| FuncInput {
                type_index: 0,
                params: &[],
                results: &[],
                body,
            })
            .collect();

        let scan = scan_bodies(&inputs, 1).unwrap();

        let written = |f: usize| -> Vec<u32> {
            (0..8)
                .filter(|&l| scan.facts[f].mutated.contains(l))
                .collect()
        };
        assert_eq!(written(0), vec![0, 1]);
        assert_eq!(written(1), Vec::<u32>::new());
        assert_eq!(written(2), vec![2]);
        // A local index past anything the function writes is simply not mutated.
        assert!(!scan.facts[2].mutated.contains(1_000_000));
    }

    #[test]
    fn a_threaded_scan_matches_a_serial_one_in_function_order() {
        // Per-function facts differ across functions (and `ref_funcs`/`calls`
        // order matters), so a merge that reordered chunks would show.
        let funcs: String = (0..10)
            .map(|i| {
                format!(
                    "(func (local i32) (local.set 0 (i32.const {i})) (drop (ref.func {i})) \
                     (call {next}) {ret})",
                    next = (i + 1) % 10,
                    ret = if i % 3 == 0 { "return" } else { "" },
                )
            })
            .collect();
        let wasm = wat::parse_str(format!(
            "(module (elem declare func 0 1 2 3 4 5 6 7 8 9) {funcs})"
        ))
        .unwrap();
        let bodies = bodies(&wasm);
        let inputs: Vec<FuncInput<'_>> = bodies
            .iter()
            .map(|body| FuncInput {
                type_index: 0,
                params: &[],
                results: &[],
                body,
            })
            .collect();

        let serial = scan_bodies(&inputs, 1).unwrap();
        for jobs in [2, 3, 7, 64] {
            let threaded = scan_bodies(&inputs, jobs).unwrap();
            assert_eq!(threaded.ref_funcs, serial.ref_funcs, "jobs={jobs}");
            assert_eq!(threaded.calls, serial.calls, "jobs={jobs}");
            assert_eq!(has_return(&threaded), has_return(&serial), "jobs={jobs}");
            assert_eq!(threaded.facts.len(), serial.facts.len(), "jobs={jobs}");
        }
        assert_eq!(serial.ref_funcs, (0..10).collect::<Vec<u32>>());
        assert_eq!(
            has_return(&serial),
            (0..10).map(|i| i % 3 == 0).collect::<Vec<_>>()
        );
    }

    /// Scans `wat`'s bodies and returns `(uses_abstract_gc, ref_funcs)`.
    fn scan_gc_and_ref_funcs(wat: &str) -> (bool, Vec<u32>) {
        let wasm = wat::parse_str(wat).unwrap();
        let bodies = bodies(&wasm);
        let inputs: Vec<FuncInput<'_>> = bodies
            .iter()
            .map(|body| FuncInput {
                type_index: 0,
                params: &[],
                results: &[],
                body,
            })
            .collect();
        let scan = scan_bodies(&inputs, 1).unwrap();
        (scan.uses_abstract_gc, scan.ref_funcs)
    }

    #[test]
    fn scan_flags_a_body_that_creates_or_declares_an_abstract_gc_reference() {
        for wat in [
            "(module (func (drop (ref.null any))))",
            "(module (func (drop (ref.i31 (i32.const 1)))))",
            "(module (func (result anyref) (block (result anyref) (ref.null any))))",
            // Only a local's type mentions the abstract reference.
            "(module (func (local anyref)))",
        ] {
            assert!(scan_gc_and_ref_funcs(wat).0, "{wat}");
        }
        for wat in [
            "(module (func (drop (ref.null func))))",
            "(module (func (local funcref i32)))",
        ] {
            assert!(!scan_gc_and_ref_funcs(wat).0, "{wat}");
        }
    }

    #[test]
    fn scan_collects_every_ref_func_target() {
        let (_, refs) = scan_gc_and_ref_funcs(
            r#"(module
                (func $a) (func $b)
                (elem declare func $a $b)
                (func (drop (ref.func $b)) (drop (ref.func $a)) (drop (ref.func $b))))"#,
        );
        assert_eq!(refs, vec![1, 0, 1]);
    }

    #[test]
    fn scan_flags_functions_branching_to_their_own_label_or_returning() {
        let wasm = wat::parse_str(
            r#"(module
                (func (block (br 0)))
                (func (br 0))
                (func (block (br_if 1 (i32.const 0))))
                (func (block (br_table 0 1 (i32.const 0))))
                (func (block (br 0)) (return))
                (func (loop (br_if 0 (i32.const 0)))))"#,
        )
        .unwrap();
        let bodies = bodies(&wasm);
        let inputs: Vec<FuncInput<'_>> = bodies
            .iter()
            .map(|body| FuncInput {
                type_index: 0,
                params: &[],
                results: &[],
                body,
            })
            .collect();

        let scan = scan_bodies(&inputs, 1).unwrap();

        assert_eq!(
            branches_to_function_label(&scan),
            vec![false, true, true, true, false, false]
        );
        assert_eq!(
            has_return(&scan),
            vec![false, false, false, false, true, false]
        );
    }

    #[test]
    fn scan_counts_a_try_table_catch_label_from_outside_the_region() {
        let wasm = wat::parse_str(
            r#"(module
                (func (block (try_table (catch_all 1) (nop))))
                (func (block (try_table (catch_all 0) (nop)))))"#,
        )
        .unwrap();
        let bodies = bodies(&wasm);
        let inputs: Vec<FuncInput<'_>> = bodies
            .iter()
            .map(|body| FuncInput {
                type_index: 0,
                params: &[],
                results: &[],
                body,
            })
            .collect();

        let scan = scan_bodies(&inputs, 1).unwrap();

        assert_eq!(branches_to_function_label(&scan), vec![true, false]);
    }
}
