use super::export_names::named_func_ident;
use super::*;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use wasmparser::{FunctionBody, Operator, ValType};

use super::suspendable_start_routines;
use super::wasi::raises_typed_memory_trap;
use crate::{OutputFile, TranspileError, TranspileOptions};

/// The typed-continuations analysis for one module, grouped so the four tightly
/// coupled tables travel together and the call sites read `ctx.cont.bodies` etc.
/// rather than four flat `ModuleCtx` fields.
pub(crate) struct ContInfo {
    /// Whether the continuation runtime (the handle table and its methods) is emitted. It can
    /// be without any body: a module may resume or bind a null reference only.
    pub(crate) runtime: bool,
    /// Function indices reachable as continuation bodies (the target of a
    /// `ref.func` fed into `cont.new` and, with [`dynamic_types`](Self::dynamic_types),
    /// every suspending function a funcref of those types can name), sorted and
    /// deduplicated. These are
    /// emitted as resumable `cont_step_func{N}` state machines rather than
    /// ordinary `func{N}`s, and drive the `ContObj`/`ContFrame` runtime types.
    /// These are the resumable *entry points* (handles created by `cont.new`).
    pub(crate) bodies: Vec<u32>,
    /// Every function emitted as a `cont_step_func{N}`: the continuation bodies
    /// plus every function reachable from one through a suspend-crossing `call`.
    /// A superset of [`bodies`](Self::bodies), sorted. Each gets a `ContFrame{N}`,
    /// but only `bodies` get a `ContObj` variant and a `conts`-table handle.
    pub(crate) step_set: Vec<u32>,
    /// Per step function, the callee of its tail cross-call checkpoint (a `call`
    /// to another step function). The callee's frame nests inside the caller's
    /// `ContFrame` as its `sub` field.
    pub(crate) checkpoint_callee: HashMap<u32, u32>,
    /// Per step function, its local types by index (`l{i}`). Each becomes a
    /// `ContFrame` field so the local survives suspends. Parameters come first,
    /// then the declared locals.
    pub(crate) step_locals: HashMap<u32, Vec<ValType>>,
    /// The function types of the module's `cont.new`s, when at least one takes a
    /// funcref that is not the `ref.func` right before it; empty otherwise. Each
    /// gets a `cont_new_t{ti}` method and a `ContObj::F{ti}` variant.
    pub(crate) dynamic_types: Vec<u32>,
}

/// The per-tag payload/result types for one module, grouped so `ctx.tags.params`
/// and `ctx.tags.results` stay together. Both are indexed by tag index (imported
/// tags first, then defined); named `TagTypes` to avoid colliding with the
/// parser's [`TagInfo`].
pub(crate) struct TagTypes {
    /// Per-tag payload (parameter) types. `throw`/`catch`/`suspend` resolve their
    /// tag index here.
    pub(crate) params: Vec<Vec<ValType>>,
    /// Per-tag result types. Empty for an exception tag; for a stack-switching
    /// control tag these are the values a `resume` injects back into the
    /// continuation it resumes.
    pub(crate) results: Vec<Vec<ValType>>,
}

/// The linear-memory facts the lowering consults, grouped so `ctx.memory.*`
/// reads as one concern. `is64` is indexed like the memory operands (imported
/// memories first, then defined).
pub(crate) struct MemoryShape {
    /// Whether the module declares linear memory (so `self.mem()` exists).
    pub(crate) declared: bool,
    /// The number of linear memories. Memory operations carry a static index
    /// that must be below this.
    pub(crate) count: usize,
    /// Per memory, whether it is 64-bit (memory64 proposal), so its addresses
    /// and sizes are `i64`.
    pub(crate) is64: Vec<bool>,
    /// True iff the module has exactly one memory and it is `shared`. When set,
    /// linear memory is backed by a thread-shareable, lock-free `SharedMemory`
    /// and the atomic load/store/RMW/cmpxchg/wait/notify ops lower to genuine
    /// atomics.
    pub(crate) shared: bool,
}

/// The table facts the lowering consults. The per-table vectors are in
/// table-index order (the first table, then the extra tables).
pub(crate) struct TableShape {
    /// Whether the module declares a table (so `self.table()` exists).
    pub(crate) declared: bool,
    /// Per table: whether it is declared `i64`.
    pub(crate) is64: Vec<bool>,
    /// Per table: its declared maximum number of entries, if any.
    pub(crate) max: Vec<Option<u32>>,
    /// Per table: its element type (`funcref` or `externref`); `table.get`
    /// pushes an operand of this type.
    pub(crate) elements: Vec<ValType>,
}

/// Module-wide context shared by every function's code generation.
pub(crate) struct ModuleCtx<'a> {
    /// The `name` section's function names by full function index (see `ModuleParts`).
    pub(crate) func_names: &'a BTreeMap<u32, String>,
    /// Imported functions, occupying function indices `0..imports.len()`.
    pub(crate) imports: &'a [ImportInfo],
    /// Locally-defined functions, occupying the indices after the imports.
    pub(crate) funcs: &'a [FuncInput<'a>],
    /// Host imports occupying the indices after the defined functions (see
    /// `ModuleIr::tail_imports`); empty unless the module was linked.
    pub(crate) tail_imports: &'a [ImportInfo],
    /// Per defined function (parallel to `funcs`): what the body scan found.
    /// Precomputed by [`scan_bodies`] so no function re-parses its body.
    func_facts: Vec<FuncFacts>,
    /// Function indices (imports then defined, ascending) grouped by exact
    /// `(params, results)` signature: the set of functions a `call_indirect`
    /// of that signature can reach. Built once so each call site and dispatch
    /// method looks it up instead of rescanning the whole function space.
    funcs_by_sig: SigIndex,
    /// Every function type, so `call_indirect` can resolve its declared type
    /// index back to a signature.
    pub(crate) types: &'a [TypeSig],
    /// The kind (function / struct / array) of every type index, so a concrete
    /// reference and the struct/array operators can resolve field/element
    /// storage and pick the right value lowering.
    pub(crate) type_kinds: &'a [CompositeKind],
    /// Per canonical type id, every concrete struct/array type whose super chain
    /// reaches it (see [`ModuleCtx::concrete_descendants`]), ascending. Built
    /// once so each `ref.test`/`ref.cast` site looks it up instead of walking
    /// the whole hierarchy.
    descendants: Vec<Vec<u32>>,
    /// The canonical id of every type index (see [`TypeRel::canon`]).
    canon: &'a [u32],
    /// Per type index, the full indices of the functions a `call_indirect`/`call_ref`
    /// or function-type `ref.test` of that type can reach, ascending (empty for a
    /// non-function type). Built once by [`index_func_targets`] so no call site
    /// rescans the function space.
    func_targets: Vec<Vec<usize>>,
    /// Whether the managed value model (`GcRef`) must be emitted
    /// ([`needs_gc_types`]); decided once here so the drivers do not rescan.
    pub(crate) needs_gc_types: bool,
    /// Per-imported-global `(type, mutable)`, occupying the low global indices.
    pub(crate) imported_globals: Vec<(ValType, bool)>,
    /// Per-defined-global `(type, mutable)`, indexed after the imported globals.
    pub(crate) globals: Vec<(ValType, bool)>,
    /// Linear-memory facts (see [`MemoryShape`]).
    pub(crate) memory: MemoryShape,
    /// Whether the module has an injected host (`self.imports`), so an external
    /// funcref handle in a table can be resolved through the host.
    pub(crate) has_imports: bool,
    /// Table facts (see [`TableShape`]).
    pub(crate) table: TableShape,
    /// Per-data-segment: whether it is passive (so `memory.init`/`data.drop`
    /// can reference it through a `data{d}` field), indexed by data index.
    pub(crate) data_passive: Vec<bool>,
    /// Per-element-segment: whether it is passive (so `table.init`/`elem.drop`
    /// can reference it through an `elem{e}` field), indexed by element index.
    pub(crate) elem_passive: Vec<bool>,
    /// Per-element-segment: whether it holds managed references (`Vec<GcRef>`).
    pub(crate) elem_managed: Vec<bool>,
    /// Whether functions are emitted as `&mut self` methods (stateful module).
    pub(crate) is_method: bool,
    /// Whether any body uses `extern.convert_any`/`any.convert_extern`, which
    /// internalise `anyref`s through the per-instance `extern_box: Vec<GcRef>`.
    /// Emits (and initialises) that field.
    pub(crate) uses_extern_box: bool,
    /// Per-tag payload/result types (`ctx.tags.params` / `ctx.tags.results`).
    pub(crate) tags: TagTypes,
    /// The typed-continuations analysis (`ctx.cont.bodies`/`step_set`/…).
    pub(crate) cont: ContInfo,
    /// Opt-in: emit unchecked (`unsafe`) linear-memory access, dropping the
    /// slice bounds check on every load/store and bulk `memory.*`. Off by
    /// default; when set, an out-of-bounds access is undefined behaviour rather
    /// than a wasm trap, so it is only sound for trusted modules.
    pub(crate) unsafe_memory: bool,
    /// Opt-in: emit `core::arch` (NEON/SSE2) bodies for the integer SIMD lane
    /// helpers that map to a bit-identical intrinsic, keeping the scalar loop as
    /// the fallback. Adds `unsafe` (a same-size `transmute` and the intrinsic
    /// calls) to the generated code, so it is off by default.
    pub(crate) simd_intrinsics: bool,
    /// Opt-in call-depth limit (see `TranspileOptions::call_depth_limit`).
    pub(crate) call_depth_limit: Option<u32>,
    /// Opt-in instruction budget (see `TranspileOptions::fuel`).
    pub(crate) fuel: bool,
    /// Opt-in epoch interruption (see `TranspileOptions::epoch`).
    pub(crate) epoch: bool,
    /// Per defined function: whether it carries the call-depth guard (see
    /// [`call_depth_guards`]). Empty when `call_depth_limit` is unset.
    pub(crate) call_depth_guarded: Vec<bool>,
    /// The `call_ref_t{ti}` dispatch methods that enter the call-depth counter, by
    /// function type index.
    pub(crate) call_depth_guarded_dispatch: HashSet<u32>,
    /// The traps unwind with a typed `Wasm2RsTrap` payload (on by default; see
    /// `TranspileOptions::typed_traps`).
    pub(crate) typed_traps: bool,
    /// Every `Imports` method receives the `Instance` (see
    /// `TranspileOptions::reentrant_imports`); `imports` is then an `Option<Box<H>>`
    /// lent out for each host call.
    pub(crate) reentrant_imports: bool,
    /// Cap on match arms per flattened-dispatch *part* function. When a flattened
    /// `loop { match pc { … } }` has more surviving arms than this, it is split
    /// into `ceil(arms / split_dispatch)` sibling part functions over a shared
    /// state struct. `0` (the default) keeps each flattened function whole.
    pub(crate) split_dispatch: usize,
    /// Lines per outlined closure (see `TranspileOptions::outline`); `0` outlines nothing.
    pub(crate) outline: usize,
    /// Set under `--cgu` for a stateful module: its functions are free functions in `mod`s.
    pub(crate) cgu: Option<super::cgu::CguPlan>,
    /// The functions that keep full optimization (see `TranspileOptions::hot_funcs`);
    /// `None` marks none of them cold.
    pub(crate) hot_funcs: Option<HashSet<u32>>,
    /// Whether every defined function records that it ran (`TranspileOptions::profile_funcs`).
    pub(crate) profile_funcs: bool,
    /// The identifiers `TranspileOptions::func_names` gives the defined functions that have a
    /// name, by full function index; empty when the option is off.
    pub(crate) func_idents: HashMap<usize, String>,
}
impl ModuleCtx<'_> {
    /// The identifier of the defined function at full index `index`: `func{index}`, followed
    /// by its name under `TranspileOptions::func_names`. The `_tc` and `_part{k}` variants
    /// append to it.
    pub(crate) fn func_ident(&self, index: usize) -> String {
        self.func_idents
            .get(&index)
            .cloned()
            .unwrap_or_else(|| format!("func{index}"))
    }

    /// The attributes of function `index` beyond the lint suppression: the lint a name in its
    /// identifier trips, and [`COLD_OPT_ATTRS`] when it is left out of
    /// `TranspileOptions::hot_funcs`.
    pub(crate) fn fn_attrs(&self, index: usize) -> Vec<&'static str> {
        let mut attrs: Vec<_> = self
            .func_idents
            .get(&index)
            .and_then(|ident| name_lint_attr(ident))
            .into_iter()
            .collect();
        if self.is_cold(index) {
            attrs.extend(COLD_OPT_ATTRS);
        }
        attrs
    }

    /// The comment naming function `index` after its `name` section entry, or `None`
    /// when it has none. The name is cleaned so it cannot end the comment early or
    /// span lines.
    pub(crate) fn func_name_comment(&self, index: usize) -> Option<String> {
        let name = self.func_names.get(&u32::try_from(index).ok()?)?;
        Some(format!("// func{index} /* ${} */", comment_safe(name)))
    }

    /// The `name` section names of the defined functions, in index order (`""`
    /// where unnamed).
    fn defined_func_names(&self) -> Vec<String> {
        (0..self.funcs.len())
            .map(|i| {
                u32::try_from(self.imports.len().saturating_add(i))
                    .ok()
                    .and_then(|k| self.func_names.get(&k))
                    .map_or_else(String::new, |n| comment_safe(n))
            })
            .collect()
    }

    /// The recorder static and dump function of `TranspileOptions::profile_funcs`; empty when
    /// the option is off.
    pub(crate) fn profile_lines(&self) -> String {
        if self.profile_funcs {
            super::runtime::profile_lines(
                self.funcs.len(),
                self.imports.len(),
                &self.defined_func_names(),
            )
        } else {
            String::new()
        }
    }

    /// Whether `TranspileOptions::hot_funcs` is set and leaves function `index` out.
    fn is_cold(&self, index: usize) -> bool {
        self.hot_funcs
            .as_ref()
            .is_some_and(|hot| !u32::try_from(index).is_ok_and(|index| hot.contains(&index)))
    }

    /// The closure size [`TranspileOptions::outline`](crate::TranspileOptions::outline) applies
    /// to function `index`: `0` for one `hot_funcs` keeps fully optimized, whose speed at
    /// `-C opt-level=0` (where a closure is not inlined) matters more than its memory.
    pub(crate) fn outline_for(&self, index: usize) -> usize {
        let hot = self.hot_funcs.is_some() && !self.is_cold(index);
        if hot { 0 } else { self.outline }
    }

    /// Every concrete struct/array type index whose declared supertype chain
    /// reaches `target` or a type equivalent to it (those included, when they are
    /// structs/arrays), ascending; empty for an unknown `target`.
    ///
    /// The whole type hierarchy is known statically, so a runtime downcast to a
    /// static `target` reduces to membership in this set of concrete type ids.
    pub(crate) fn concrete_descendants(&self, target: u32) -> &[u32] {
        self.canon
            .get(target as usize)
            .and_then(|&c| self.descendants.get(c as usize))
            .map_or(&[], Vec::as_slice)
    }

    /// The signature `(params, results)` of the function at full index `fidx`,
    /// spanning imports then defined functions.
    pub(crate) fn full_sig(&self, fidx: usize) -> Option<(&[ValType], &[ValType])> {
        if let Some(im) = self.host_import(fidx) {
            return Some((&im.params, &im.results));
        }
        let defined = fidx.checked_sub(self.imports.len())?;
        let f = self.funcs.get(defined)?;
        Some((f.params, f.results))
    }

    /// The import at full function index `fidx`: one of the leading imports, or a tail one
    /// after the defined functions.
    pub(crate) fn host_import(&self, fidx: usize) -> Option<&ImportInfo> {
        if let Some(im) = self.imports.get(fidx) {
            return Some(im);
        }
        let tail = fidx.checked_sub(self.imports.len().checked_add(self.funcs.len())?)?;
        self.tail_imports.get(tail)
    }

    /// The full indices of every function whose signature is exactly
    /// `(params, results)`, ascending. Empty when none matches.
    pub(crate) fn funcs_with_sig(&self, params: &[ValType], results: &[ValType]) -> &[usize] {
        self.funcs_by_sig
            .get(&(params.to_vec(), results.to_vec()))
            .map_or(&[], Vec::as_slice)
    }

    /// The full indices of the functions a `call_indirect`/`call_ref` of function type
    /// `type_index` can reach, ascending: the functions that can be a funcref value
    /// (named by an element segment, `ref.func`, global/table initialiser or export)
    /// whose declared type is that type or a declared subtype of it. This is also the
    /// set of funcrefs a `ref.test`/`ref.cast` against that function type accepts.
    /// With [`ContInfo::dynamic_types`] it includes step functions, which have no
    /// `func{N}`: an emitter of calls must skip them.
    pub(crate) fn dispatch_targets(&self, type_index: u32) -> &[usize] {
        self.func_targets
            .get(type_index as usize)
            .map_or(&[], Vec::as_slice)
    }

    /// Whether the defined function at full index `fidx` has a trampolined body
    /// `func{fidx}_tc` (see [`Rt::Tc`]): it contains a `return_call*` and is not a
    /// continuation step function (those lower tail calls as checkpoints).
    pub(crate) fn has_tc_variant(&self, fidx: usize) -> bool {
        let Some(defined) = fidx.checked_sub(self.imports.len()) else {
            return false;
        };
        self.func_facts
            .get(defined)
            .is_some_and(|f| f.has_tail_call)
            && u32::try_from(fidx).is_ok_and(|f| self.cont.step_set.binary_search(&f).is_err())
    }

    /// Whether the defined function at full index `fidx` runs a checkpoint (fuel
    /// charge, epoch check) on entry. One with no loop, no call and no `resume` executes a bounded
    /// number of steps and is always reached through a call that is itself charged
    /// (or from the host), so skipping it cannot let an execution run unbounded.
    pub(crate) fn has_entry_checkpoint(&self, fidx: usize) -> bool {
        fidx.checked_sub(self.imports.len())
            .and_then(|d| self.func_facts.get(d))
            .is_none_or(|f| f.needs_entry_checkpoint)
    }

    /// Whether the defined function at full index `fidx` carries the call-depth
    /// guard: a limit is set and the function can lie on a call-graph cycle.
    pub(crate) fn has_call_depth_guard(&self, fidx: usize) -> bool {
        fidx.checked_sub(self.imports.len())
            .and_then(|d| self.call_depth_guarded.get(d))
            .copied()
            .unwrap_or(false)
    }

    /// Whether the `call_ref_t{ti}` dispatch method of function type `type_index`
    /// enters the call-depth counter (once for every indirect call of that type).
    pub(crate) fn has_call_depth_dispatch_guard(&self, type_index: u32) -> bool {
        self.call_depth_guarded_dispatch.contains(&type_index)
    }

    /// Whether `call_ref_t{ti}_tc`, the trampolined dispatch for function type
    /// `type_index`, exists: some function it can reach has a `_tc` body.
    pub(crate) fn has_tc_dispatch(&self, type_index: u32) -> bool {
        self.dispatch_targets(type_index)
            .iter()
            .any(|&f| self.has_tc_variant(f))
    }

    /// The `Tc<Self, R>` (method) / `Tc<(), R>` (free function) type a `_tc` body
    /// takes by `&mut` for a function producing `results`.
    pub(crate) fn tc_type(&self, results: &[ValType]) -> Result<String, TranspileError> {
        let ret = match results {
            [] => "()".to_string(),
            [ty] => rust_type(*ty, self.type_kinds)?.to_string(),
            many => format!("({})", rust_types(many, self.type_kinds)?.join(", ")),
        };
        let state = if self.is_method { "Self" } else { "()" };
        Ok(format!("Tc<{state}, {ret}>"))
    }

    /// A call to host method `name`. A re-entrant host also gets the instance; the
    /// arguments are then evaluated first, into a tuple, since they may borrow
    /// `self`, and the closure only captures the finished values.
    pub(crate) fn host_call(&self, name: &str, arity: usize, arg_list: &str) -> String {
        if !self.reentrant_imports {
            return format!("self.imports.{name}({arg_list})");
        }
        let fields: String = (0..arity).map(|k| format!(", __a.{k}")).collect();
        let tuple = if arity == 0 {
            "()".to_string()
        } else {
            format!("({arg_list},)")
        };
        format!("{{ let __a = {tuple}; self.with_host(|h, g| h.{name}(g{fields})) }}")
    }

    /// The Rust call expression for invoking the function at full index `fidx`
    /// with the given comma-separated argument list. A recognised WASI import is
    /// a native inherent method; any other imported function is dispatched
    /// through the injected host; defined ones are (method) calls.
    pub(crate) fn call_expr(&self, fidx: usize, arg_list: &str) -> String {
        if let Some(im) = self.host_import(fidx) {
            // A linked import is a direct call of the function that answers it.
            if let Some(target) = im.alias {
                return self.call_expr(target as usize, arg_list);
            }
            // A recognised WASI import is a native inherent method; any other
            // import is dispatched through the injected host trait.
            return match im.wasi {
                Some(w) => format!("self.{}({arg_list})", w.method()),
                None => {
                    let name = im.ident.clone().unwrap_or_else(|| format!("import{fidx}"));
                    self.host_call(&name, im.params.len(), arg_list)
                }
            };
        }
        let receiver = if self.is_method { "self." } else { "" };
        format!("{receiver}{}({arg_list})", self.func_ident(fidx))
    }
}
/// The [`ModuleCtx::func_idents`] of the module.
fn func_idents(parts: &ModuleParts<'_>) -> HashMap<usize, String> {
    if !parts.opts.func_names {
        return HashMap::new();
    }
    let defined = parts.imports.len()..parts.imports.len().saturating_add(parts.funcs.len());
    parts
        .func_names
        .iter()
        .filter_map(|(&index, name)| {
            let slot = usize::try_from(index).ok()?;
            defined
                .contains(&slot)
                .then(|| named_func_ident(index, name))?
                .map(|ident| (slot, ident))
        })
        .collect()
}

/// The borrowed, raw inputs describing one module, as gathered by the parser.
///
/// Bundling them keeps the module-level entry points (`generate_module_pieces`,
/// `generate_module_split` and `render_module`) to a small, stable argument list; the derived translation
/// context ([`ModuleCtx`]) is computed from these.
pub(crate) struct ModuleParts<'a> {
    pub(crate) imports: &'a [ImportInfo],
    /// Host imports after the defined functions in the function index space.
    pub(crate) tail_imports: &'a [ImportInfo],
    pub(crate) imported_globals: &'a [ImportedGlobalInfo],
    pub(crate) funcs: &'a [FuncInput<'a>],
    /// Parallel to `funcs`: whether each defined function is emitted. A dead
    /// function (see `TranspileOptions::entry_exports`) is skipped and left out
    /// of every `call_indirect` dispatch, but keeps its index and name.
    pub(crate) live: &'a [bool],
    pub(crate) types: &'a [TypeSig],
    pub(crate) type_kinds: &'a [CompositeKind],
    /// The declared type relation of the validated type section.
    pub(crate) type_rel: &'a TypeRel,
    pub(crate) globals: &'a [GlobalInfo],
    /// Every linear memory, in index order (imported memories first, then
    /// defined). Empty when the module declares none.
    pub(crate) memories: &'a [MemInfo],
    pub(crate) data: &'a [DataSegment<'a>],
    pub(crate) table: Option<&'a TableInfo>,
    /// Further defined tables (index 1..), after `table`. Only present when
    /// `table` is itself a defined (not imported) table.
    pub(crate) extra_tables: &'a [TableInfo],
    pub(crate) elements: &'a [ElemSegment],
    /// See [`ModuleIr::linked`](crate::parse::ModuleIr).
    pub(crate) linked: &'a [LinkedPart],
    /// Functions named by `ref.func` in a global or table initialiser.
    pub(crate) global_funcs: &'a [u32],
    pub(crate) tags: &'a [TagInfo],
    /// The module's function exports, in declaration order.
    pub(crate) exports: &'a [ExportInfo],
    /// The module's global exports, in declaration order (getters under `named_exports`).
    pub(crate) global_exports: &'a [GlobalExportInfo],
    /// The module's `start` function index, run at the end of every instantiation.
    pub(crate) start: Option<u32>,
    /// The `name` section's function names by full function index (may be empty).
    pub(crate) func_names: &'a BTreeMap<u32, String>,
    /// The caller's options; codegen reads option fields from here, so a new
    /// option needs no copy into this struct.
    pub(crate) opts: &'a TranspileOptions,
    /// Whether `reentrant_imports` takes effect: the option, and the module has a
    /// host function import (see [`ModuleCtx::reentrant_imports`]).
    pub(crate) reentrant_imports: bool,
}
impl ModuleParts<'_> {
    /// Whether some global initializer or element item converts between `extern`
    /// and `any`, so the constructor itself uses `extern_box`.
    pub(crate) fn consts_bridge_extern(&self) -> bool {
        self.globals.iter().any(|g| g.bridges_extern)
            || self.elements.iter().any(|e| e.bridges_extern)
    }
}

/// Derive the translation context from a module's raw parts.
///
/// Returns the [`ModuleCtx`] plus whether the module is *stateful* — i.e.
/// carries mutable state (memory, a table, globals or imports) and is therefore
/// emitted as a `struct Instance` with `&mut self` methods rather than free
/// functions. Also performs the module-level validation that cannot be checked
/// during parsing (a native WASI function that reads memory needs one).
pub(crate) fn build_ctx<'a>(
    parts: &ModuleParts<'a>,
) -> Result<(ModuleCtx<'a>, bool), TranspileError> {
    let _span = crate::timing::scope("build_ctx");
    let ModuleParts {
        imports,
        tail_imports,
        imported_globals,
        funcs,
        types,
        type_kinds,
        type_rel,
        globals,
        memories,
        data,
        table,
        extra_tables,
        elements,
        ..
    } = *parts;

    let has_memory = !memories.is_empty();
    let has_table = table.is_some();
    // The thread-shareable backend supports only a single defined shared memory
    // (index 0). More than one memory where any is shared is out of scope.
    if memories.len() > 1 && memories.iter().any(|m| m.shared) {
        return Err(TranspileError::unsupported(
            "shared memory with multiple memories".into(),
        ));
    }
    let memory_shared = memories.len() == 1 && memories.iter().any(|m| m.shared);
    // A native WASI function that reads/writes linear memory (e.g. `fd_write`)
    // is emitted with `self.mem()`, which only exists when the module has a
    // memory; reject a module that imports one but declares none.
    if !has_memory
        && imports
            .iter()
            .any(|im| im.wasi.is_some_and(WasiFn::needs_memory))
    {
        return Err(TranspileError::unsupported(
            "native WASI memory access without a linear memory".into(),
        ));
    }
    if parts.opts.profile_funcs && parts.opts.hot_funcs.is_some() {
        return Err(TranspileError::unsupported(
            "profile_funcs and hot_funcs cannot be combined: collect the profile first, then \
             transpile again with the list"
                .into(),
        ));
    }
    // `wasi::thread-spawn` starts each thread as a sibling instance over the
    // same shared memory and enters it through the exported `wasi_thread_start`.
    if imports
        .iter()
        .any(|im| im.wasi == Some(WasiFn::ThreadSpawn))
    {
        if !memory_shared {
            return Err(TranspileError::unsupported(
                "wasi::thread-spawn requires a shared memory".into(),
            ));
        }
        if !parts.exports.iter().any(|e| e.name == "wasi_thread_start") {
            return Err(TranspileError::unsupported(
                "wasi::thread-spawn requires an exported wasi_thread_start".into(),
            ));
        }
    }
    // `env.__pthread_create_js` replays an emscripten Worker's start-up on a
    // sibling instance, which needs the shared memory and a table owning the
    // start routine.
    if imports
        .iter()
        .any(|im| im.wasi == Some(WasiFn::PthreadCreateJs))
    {
        if !memory_shared {
            return Err(TranspileError::unsupported(
                "env.__pthread_create_js requires a shared memory".into(),
            ));
        }
        if table.is_none_or(|t| t.imported) {
            return Err(TranspileError::unsupported(
                "env.__pthread_create_js requires a module-defined table".into(),
            ));
        }
    }
    // The host is injected whenever anything is imported (globals, non-WASI
    // functions, or host-owned memory/table).
    let has_imports = !imports.is_empty()
        || !tail_imports.is_empty()
        || !imported_globals.is_empty()
        || memories.iter().any(MemInfo::host_lent)
        || table.is_some_and(|t| t.imported);
    // Imports must be held by an instance, so a module that has them (or any
    // other mutable state) becomes a `struct Instance` with method functions.
    // `call_ref`/`return_call_ref` also require the enclosing instance: they
    // dispatch through the `self.call_ref_t{ti}` method, which only exists on a
    // `struct Instance`, so a body that uses either forces statefulness even
    // when the module carries no other state. (`ref.func` alone does not — it
    // just pushes a `u32`.)
    // A single pass over every body collects the statefulness-forcing operator
    // flags and the continuation suspend/call tables together, instead of five
    // independent full scans.
    let scan = crate::timing::time("  build_ctx: scan_bodies", || {
        scan_bodies(funcs, parts.opts.jobs)
    })?;
    // A constant expression may convert between `extern` and `any` too.
    let uses_extern_box = scan.uses_extern_box || parts.consts_bridge_extern();
    let n_imports = imports.len();
    // A function is a possible `call_indirect` target only if some funcref value
    // can name it: an element segment, a `ref.func`, a global/table initialiser or
    // an export (the host can hand an exported function's funcref back).
    //
    // A host can also mint a funcref naming any local function (it knows the
    // indices): through a host-owned table, an imported global, an imported
    // function's funcref result or any defined function's funcref parameter (every
    // defined function is a public method, exported or not). A
    // module with such a source keeps every function a possible target.
    let is_ref = |ty: &ValType| matches!(ty, ValType::Ref(_));
    let host_funcrefs = table.is_some_and(|t| t.imported)
        || imported_globals.iter().any(|g| is_ref(&g.ty))
        || imports
            .iter()
            .chain(tail_imports)
            .any(|im| im.results.iter().any(is_ref))
        || funcs
            .iter()
            .zip(parts.live)
            .any(|(f, &live)| live && f.params.iter().any(is_ref));
    // Per function, whether element segments, initialisers or `ref_funcs` name it.
    let named_by = |ref_funcs: &[u32]| {
        let mut named = vec![host_funcrefs; n_imports + funcs.len() + tail_imports.len()];
        let names = elements
            .iter()
            .flat_map(|e| e.funcs.iter())
            .chain(parts.global_funcs)
            .chain(ref_funcs);
        for &f in names {
            if let Some(slot) = named.get_mut(f as usize) {
                *slot = true;
            }
        }
        named
    };
    let mut referenced = named_by(&scan.ref_funcs);
    // The call-depth guard placement needs the funcrefs a *running guest* can reach,
    // which excludes a function merely exported: the host can only hand a funcref
    // back through the sources `host_funcrefs` already covers.
    let guest_referenced = parts
        .opts
        .call_depth_limit
        .is_some()
        .then(|| referenced.clone());
    for e in parts.exports {
        if let Some(slot) = referenced.get_mut(e.func_index as usize) {
            *slot = true;
        }
    }
    let func_decl_types: Vec<Option<u32>> = imports
        .iter()
        .map(|im| Some(im.type_index))
        .chain(
            funcs
                .iter()
                .zip(parts.live)
                .map(|(f, live)| live.then_some(f.type_index)),
        )
        .chain(tail_imports.iter().map(|im| Some(im.type_index)))
        .collect();
    let targets_of = |referenced: &[bool]| {
        index_func_targets(
            type_kinds,
            type_rel,
            func_decl_types.iter().copied(),
            referenced,
        )
    };
    // A `cont.new` whose operand is not the `ref.func` right before it can receive
    // any function of its type that a funcref value can name. Then every `cont.new`
    // of the module dispatches on that funcref (`cont_new_t{ti}`): a function that
    // can suspend is a step function, any other runs as an ordinary call.
    let dynamic = scan.dynamic_cont;
    let dynamic_types = if dynamic {
        cont_func_types(type_kinds, &scan.cont_types)
    } else {
        Vec::new()
    };
    let dynamic_targets = dynamic.then(|| targets_of(&referenced));
    // Continuations carry per-instance state (the `conts` handle table), so any
    // module that creates one is stateful even without other mutable state.
    let can_suspend = can_suspend_functions(n_imports, &scan.suspends, &scan.calls)?;
    let cont_bodies = match &dynamic_targets {
        Some(targets) => {
            let mut bodies: Vec<u32> = dynamic_types
                .iter()
                .filter_map(|&ty| targets.get(ty as usize))
                .flatten()
                .filter_map(|&f| u32::try_from(f).ok())
                .filter(|f| can_suspend.contains(f))
                .collect();
            bodies.sort_unstable();
            bodies.dedup();
            bodies
        }
        None => scan.cont_bodies,
    };
    let (step_set, checkpoint_callee) =
        step_functions(n_imports, &cont_bodies, &can_suspend, &scan.calls)?;
    // A function that can suspend but is not a step function would be emitted as
    // an ordinary `func{N}` and choke on its `suspend`; it is either dead or a
    // misuse (suspending outside any continuation). Surface it cleanly.
    for f in &can_suspend {
        if step_set.binary_search(f).is_err() {
            return Err(TranspileError::unsupported(
                "function can suspend but is not reachable as a continuation".into(),
            )
            .in_func(
                usize::try_from(*f).map_err(|_| {
                    TranspileError::Internal("function index out of range".to_string())
                })?,
            ));
        }
    }
    reject_dual_use_continuations(
        funcs,
        elements,
        &step_set,
        if dynamic { &cont_bodies } else { &[] },
        n_imports,
        parts.global_funcs,
        parts
            .exports
            .iter()
            .map(|e| e.func_index)
            .chain(parts.start),
    )?;
    if dynamic {
        // A funcref that only `cont.new` consumes never reaches an indirect call.
        // Exports add nothing: an exported step function is rejected above.
        let circulating = targets_of(&named_by(&scan.escaping_ref_funcs));
        reject_indirectly_called_continuations(&scan.indirect_types, &circulating, &step_set)?;
    }
    let step_locals = step_function_locals(funcs, n_imports, &step_set)?;
    // The budget lives on the `Instance`, so a module that has no other state needs one.
    let stateful = has_memory
        || parts.opts.fuel
        || parts.opts.epoch
        || has_table
        || has_imports
        || !globals.is_empty()
        || scan.uses_call_ref
        || scan.uses_array_segment_ops
        || uses_extern_box
        || scan.uses_conts
        || parts.start.is_some()
        // A retained passive segment lives in the `Instance`, even with no
        // memory or table around it.
        || data.iter().any(|d| d.offset.is_none())
        || elements.iter().any(|e| e.offset.is_none() && !e.declared);

    let funcs_by_sig = index_by_signature(
        imports
            .iter()
            .map(|im| (im.params.as_slice(), im.results.as_slice()))
            .map(Some)
            .chain(
                funcs
                    .iter()
                    .zip(parts.live)
                    .map(|(f, live)| live.then_some((f.params, f.results))),
            )
            .chain(
                tail_imports
                    .iter()
                    .map(|im| Some((im.params.as_slice(), im.results.as_slice()))),
            ),
    );
    let func_targets = dynamic_targets.unwrap_or_else(|| {
        // A step function is emitted as `cont_step_func{N}`, never `func{N}`, and
        // `reject_dual_use_continuations` already forbids it as a plain funcref
        // (its only `ref.func` feeds `cont.new`; globals and exports are rejected
        // too), so no dispatch can legitimately reach it; listing it would name a
        // method that does not exist. A dynamic module keeps it, for `ref.test` and
        // `ref.cast`, and its dispatch methods skip it.
        for &f in &step_set {
            if let Some(slot) = referenced.get_mut(f as usize) {
                *slot = false;
            }
        }
        targets_of(&referenced)
    });
    let guest_targets = guest_referenced.map(|mut guest_referenced| {
        for &f in &step_set {
            if let Some(slot) = guest_referenced.get_mut(f as usize) {
                *slot = false;
            }
        }
        index_func_targets(
            type_kinds,
            type_rel,
            func_decl_types.iter().copied(),
            &guest_referenced,
        )
    });
    let gc_segments = elements.iter().any(|e| e.gc_items.is_some());
    let needs_gc_types = needs_gc_types(
        parts,
        scan.uses_abstract_gc || uses_extern_box || gc_segments,
    );
    // The first table, then the extra tables: table-index order.
    let tables = || table.into_iter().chain(extra_tables);
    let ctx = ModuleCtx {
        func_names: parts.func_names,
        imports,
        funcs,
        tail_imports,
        func_facts: scan.facts,
        funcs_by_sig,
        types,
        type_kinds,
        descendants: index_descendants(type_kinds, type_rel),
        canon: &type_rel.canon,
        func_targets,
        needs_gc_types,
        imported_globals: imported_globals.iter().map(|g| (g.ty, g.mutable)).collect(),
        globals: globals.iter().map(|g| (g.ty, g.mutable)).collect(),
        memory: MemoryShape {
            declared: has_memory,
            count: memories.len(),
            is64: memories.iter().map(|m| m.memory64).collect(),
            shared: memory_shared,
        },
        has_imports,
        table: TableShape {
            declared: has_table,
            is64: tables().map(|t| t.table64).collect(),
            max: tables().map(|t| t.max).collect(),
            elements: tables().map(|t| t.element).collect(),
        },
        data_passive: data.iter().map(|d| d.offset.is_none()).collect(),
        elem_managed: elements.iter().map(|e| e.gc_items.is_some()).collect(),
        elem_passive: elements
            .iter()
            .map(|e| e.offset.is_none() && !e.declared)
            .collect(),
        is_method: stateful,
        uses_extern_box,
        tags: TagTypes {
            params: parts.tags.iter().map(|t| t.params.clone()).collect(),
            results: parts.tags.iter().map(|t| t.results.clone()).collect(),
        },
        cont: ContInfo {
            runtime: scan.uses_conts,
            bodies: cont_bodies,
            dynamic_types,
            step_set,
            checkpoint_callee,
            step_locals,
        },
        unsafe_memory: parts.opts.unsafe_memory,
        simd_intrinsics: parts.opts.simd_intrinsics,
        call_depth_limit: parts.opts.call_depth_limit,
        fuel: parts.opts.fuel,
        epoch: parts.opts.epoch,
        call_depth_guarded: Vec::new(),
        call_depth_guarded_dispatch: HashSet::new(),
        typed_traps: parts.opts.typed_traps,
        reentrant_imports: parts.reentrant_imports,
        split_dispatch: parts.opts.split_dispatch,
        outline: parts.opts.outline,
        cgu: (stateful && parts.opts.cgu > 0).then(|| {
            let (decl, named) = super::render::host_generics(parts);
            super::cgu::CguPlan {
                per: parts.opts.cgu,
                bound: decl.trim_matches(['<', '>']).to_string(),
                named: format!("Instance{named}"),
            }
        }),
        hot_funcs: parts
            .opts
            .hot_funcs
            .as_ref()
            .map(|funcs| funcs.iter().copied().collect()),
        profile_funcs: parts.opts.profile_funcs,
        func_idents: func_idents(parts),
    };
    let mut ctx = ctx;
    if let Some(guest_targets) = &guest_targets {
        let guards = call_depth_guards(
            &ctx,
            guest_targets,
            &scan.calls,
            &scan.indirect_types,
            &scan.resumes,
        );
        ctx.call_depth_guarded = guards.funcs;
        ctx.call_depth_guarded_dispatch = guards.dispatch;
    }
    Ok((ctx, stateful))
}
/// The module-wide helper dependencies accumulated while generating every
/// function, merged the same way by both the single-file and the split driver
/// (so the two cannot drift). Rendering the module/root consumes these to emit
/// exactly the helpers, dispatch methods and runtime types the bodies used.
#[derive(Default)]
pub(crate) struct ModuleDeps {
    pub(crate) helpers: HashSet<(Helper, u32)>,
    pub(crate) rt: HashSet<Rt>,
    pub(crate) simd: HashSet<&'static str>,
    pub(crate) dispatch_sigs: HashSet<u32>,
    pub(crate) uses_eh: bool,
    /// Shared state structs from split flattened methods, emitted at the crate
    /// root (see [`GenMeta::state_structs`]).
    pub(crate) state_structs: Vec<String>,
}
impl ModuleDeps {
    /// Fold the dependencies of one function, rendered as `src` (and `meta.free_fns`), into
    /// the running totals.
    fn merge(&mut self, src: &str, meta: GenMeta) {
        self.helpers.extend(meta.helpers);
        // A SIMD, float or division helper is recorded when its operator is read, but a dropped
        // result emits no call (for a division, only one that cannot trap), and an uncalled
        // helper is a `dead_code` warning. The other `Rt` entries stay: their call sites can
        // trap, or other runtime items refer to them.
        let called = |name: &str| {
            let call = format!("{name}(");
            // Not the tail of a longer name, such as `func0__my_f32_min(`.
            let in_text = |text: &str| {
                text.match_indices(&call).any(|(at, _)| {
                    !text.get(..at).is_some_and(|before| {
                        before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                })
            };
            in_text(src) || in_text(&meta.free_fns)
        };
        self.rt.extend(meta.rt.into_iter().filter(|&rt| {
            let droppable = super::runtime::DIV_REM_RTS.contains(&rt)
                || matches!(
                    rt,
                    Rt::F32Min
                        | Rt::F32Max
                        | Rt::F64Min
                        | Rt::F64Max
                        | Rt::QuietF32
                        | Rt::QuietF64
                        | Rt::SplatI8x16
                        | Rt::SplatI16x8
                        | Rt::SplatI32x4
                        | Rt::SplatI64x2
                        | Rt::SplatF32x4
                        | Rt::SplatF64x2
                );
            !droppable || called(rt_name(rt))
        }));
        self.simd
            .extend(meta.simd.into_iter().filter(|name| called(name)));
        self.dispatch_sigs.extend(meta.dispatch_sigs);
        self.uses_eh |= meta.uses_eh;
        self.state_structs.extend(meta.state_structs);
    }
}
/// A guarded dispatch method enters the call-depth counter, so the counter and its
/// trap must exist whenever one is emitted.
fn add_call_depth_dispatch_rt(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    if deps
        .dispatch_sigs
        .iter()
        .any(|&ti| ctx.has_call_depth_dispatch_guard(ti))
    {
        deps.rt.insert(Rt::CallDepth);
        deps.rt.insert(Rt::TrapCallStackExhausted);
    }
}

/// Rough output bytes per code-section byte (x2, i.e. 8.5), measured on a large module; only
/// sizes the up-front reservation, so an underestimate costs a regrow at worst.
const OUTPUT_PER_CODE_BYTE_X2: u64 = 17;

/// Translate a whole module into a single Rust source, as head, function bodies and tail.
///
/// A module that declares linear memory, a table or globals carries mutable
/// state, so it is emitted as a `pub struct Instance` with the functions as
/// `&mut self` methods. A stateless module keeps its functions as free
/// `pub fn`s, matching the earlier phases exactly.
pub(crate) fn generate_module_pieces(
    parts: &ModuleParts<'_>,
) -> Result<crate::SourcePieces, TranspileError> {
    generate_module_pieces_with(parts, None)
}

/// [`generate_module_pieces`] that, given `side`, moves large data segments out of the text
/// into the files it collects (see `render::statics::segment_statics`).
fn generate_module_pieces_with(
    parts: &ModuleParts<'_>,
    side: Option<&mut DataFiles>,
) -> Result<crate::SourcePieces, TranspileError> {
    let (ctx, stateful) = build_ctx(parts)?;

    // Every function is rendered back to back into one buffer; `ends` marks
    // where each one stops so the pieces can be re-sliced without per-function
    // allocations. A stateful module's methods sit inside `impl Instance`, so
    // they are indented as they are generated (a blank line before each, as in
    // the split output) and the buffer then becomes the module body as is.
    let line_prefix = if stateful { "    " } else { "" };
    // Reserved up front so growing it never doubles through old+new copies.
    let code_bytes = parts
        .funcs
        .iter()
        .zip(parts.live)
        .filter(|(_, live)| **live)
        .map(|(f, _)| f.body.range().end.saturating_sub(f.body.range().start))
        .fold(0u64, u64::saturating_add);
    let reserve =
        usize::try_from(code_bytes.saturating_mul(OUTPUT_PER_CODE_BYTE_X2) / 2).unwrap_or(0);
    let mut funcs_buf = String::with_capacity(reserve);
    let mut ends = Vec::with_capacity(parts.funcs.len());
    // Under `--cgu` the free functions of each function, in their own buffer.
    let mut free_buf = String::new();
    let mut free_ends = Vec::new();
    let mut deps = ModuleDeps::default();
    super::parallel::for_each_function(parts, &ctx, line_prefix, |src, meta| {
        if stateful {
            funcs_buf.push('\n');
        }
        let span = crate::timing::Span::start();
        funcs_buf.push_str(src);
        span.end_hot(crate::timing::Hot::ConsumeConcat);
        if ctx.cgu.is_some() {
            free_buf.push('\n');
            free_buf.push_str(&meta.free_fns);
            free_ends.push(free_buf.len());
        }
        let span = crate::timing::Span::start();
        deps.merge(src, meta);
        span.end_hot(crate::timing::Hot::ConsumeMerge);
        ends.push(funcs_buf.len());
        Ok(())
    })?;
    let _finish = crate::timing::scope("finish (helpers, head, tail)");
    add_dispatch_deps(&mut deps, &ctx);
    add_call_depth_dispatch_rt(&mut deps, &ctx);
    add_shared_memory_traps(&mut deps, &ctx);
    add_wasi_traps(&mut deps, &ctx);
    add_segment_traps(&mut deps, &ctx, parts);
    add_gc_traps(&mut deps, &ctx);
    add_cont_traps(&mut deps, &ctx);
    add_epoch_wasi_traps(&mut deps, &ctx);

    // Free-function runtime helpers live at module scope, above the functions
    // (or the `struct Instance`) that call them, in both module shapes.
    let rt_helpers = render_rt_helpers(&deps.rt, ctx.typed_traps, deps.uses_eh);
    let simd_helpers = render_simd_helpers(&deps.simd, ctx.simd_intrinsics);

    // The exception type, then the runtime helpers, precede the module body.
    let mut out = String::new();
    if deps.uses_eh {
        out.push_str(EXC_DEF);
        out.push('\n');
    }
    if ctx.needs_gc_types {
        push_gc_defs(&mut out, ctx.typed_traps, deps.uses_eh);
    }
    // Shared state structs from split flattened methods, at module scope ahead of
    // the `struct Instance`/functions that reference them (a field may be a
    // `GcRef`, so after its definition above).
    for state_struct in &deps.state_structs {
        out.push_str(state_struct);
        out.push('\n');
    }
    out.push_str(&rt_helpers);
    out.push_str(&ctx.profile_lines());
    out.push_str(&simd_helpers);
    if !out.is_empty() {
        out.push('\n');
    }

    if !stateful {
        // The functions are written straight after the prelude: no separate
        // body string and no final `prelude + body` copy.
        let sources = split_at_ends(&funcs_buf, &ends);
        out.reserve(funcs_buf.len() + sources.len());
        for (i, src) in sources.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(src);
        }
        for line in render::entry_point_lines(parts, &ctx)? {
            out.push('\n');
            out.push_str(&line);
        }
        Ok(crate::SourcePieces {
            head: out,
            body: String::new(),
            tail: String::new(),
        })
    } else {
        // The bodies (the bulk of the output) stay in their own buffer between
        // the head and the tail, so they are never copied into a second
        // module-sized buffer.
        render::render_module_head(
            &mut out,
            parts,
            &ctx,
            &deps.helpers,
            &deps.dispatch_sigs,
            ctx.typed_traps,
            side,
        )?;
        let mut tail = String::new();
        render::render_module_tail(&mut tail, parts, &ctx, &deps.dispatch_sigs)?;
        if let Some(plan) = &ctx.cgu {
            super::cgu::render_mods(&free_buf, &free_ends, plan.per, &mut tail);
        }
        Ok(crate::SourcePieces {
            head: out,
            body: funcs_buf,
            tail,
        })
    }
}

/// Slice `buf` into consecutive pieces ending at each offset in `ends`.
/// The shared-memory runtime is emitted whole, whatever the functions use, and
/// under `typed_traps` it raises both memory traps itself.
fn add_shared_memory_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    if ctx.typed_traps && ctx.memory.shared {
        deps.rt.extend([Rt::TrapMemoryOob, Rt::TrapUnalignedAtomic]);
    }
}

/// The sliced `poll_oneoff` sleep (see `WasiAccess::epoch`) and the shared-memory runtime's
/// `wait_epoch` check the deadline themselves, so under `--epoch` the trap must exist
/// whenever either is emitted (the runtime is emitted whole, called or not).
fn add_epoch_wasi_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    if ctx.epoch
        && (ctx.memory.shared
            || ctx
                .imports
                .iter()
                .any(|im| im.wasi == Some(WasiFn::PollOneoff)))
    {
        deps.rt.insert(Rt::TrapEpochDeadline);
    }
}

/// The dispatch methods no function body asks for, and what every dispatch method needs.
fn add_dispatch_deps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    // A `ContObj::F{ti}` is stepped through `call_ref_t{ti}`.
    deps.dispatch_sigs.extend(&ctx.cont.dynamic_types);
    // Every rendered dispatch method (`call_ref_t{ti}`) carries the type-mismatch
    // trap, so its cold helper must exist whenever any dispatch method is emitted.
    if !deps.dispatch_sigs.is_empty() {
        deps.rt.insert(Rt::TrapIndirectTypeMismatch);
    }
    // So does `emscripten_call_start`, under typed traps.
    if ctx.typed_traps
        && ctx
            .imports
            .iter()
            .any(|im| im.wasi == Some(WasiFn::PthreadCreateJs))
    {
        deps.rt.insert(Rt::TrapIndirectTypeMismatch);
        if !suspendable_start_routines(ctx).is_empty() {
            deps.rt.insert(Rt::TrapUnhandledSuspendTag);
        }
    }
}

/// The continuation handle table's methods (`cont_new`, `cont_alloc`, `cont_slot`) call
/// cold traps whenever the module has continuations (typed traps only).
fn add_cont_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    // `cont_step` and the step functions' loop headers carry the fuel/epoch checkpoints.
    if ctx.cont.runtime {
        if ctx.fuel {
            deps.rt.insert(Rt::TrapOutOfFuel);
        }
        if ctx.epoch {
            deps.rt.insert(Rt::TrapEpochDeadline);
        }
    }
    if ctx.typed_traps && ctx.cont.runtime {
        deps.rt.extend([
            Rt::TrapConsumedContinuation,
            Rt::TrapContinuationTableExhausted,
            Rt::TrapNullReference,
        ]);
    }
}

/// The constructor's active segment copies are checked outside any rendered function.
fn add_segment_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>, parts: &ModuleParts<'_>) {
    if !ctx.typed_traps {
        return;
    }
    if parts
        .data
        .iter()
        .any(|s| render::data_seg_may_trap(parts, s))
    {
        deps.rt.insert(Rt::TrapMemoryOob);
    }
    if parts
        .elements
        .iter()
        .any(|s| render::elem_seg_may_trap(parts, s))
    {
        deps.rt.insert(Rt::TrapTableOob);
    }
}

/// The native WASI bodies bounds-check guest memory themselves, outside any
/// rendered function.
fn add_wasi_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    if raises_typed_memory_trap(ctx.imports, ctx.typed_traps) {
        deps.rt.insert(Rt::TrapMemoryOob);
    }
}

/// The managed value model is emitted whole, and under `typed_traps` its null
/// dereference calls the cold `trap_null_reference`.
fn add_gc_traps(deps: &mut ModuleDeps, ctx: &ModuleCtx<'_>) {
    if ctx.typed_traps && ctx.needs_gc_types {
        deps.rt.insert(Rt::TrapNullReference);
    }
}

/// Append the managed value model ([`GCREF_DEF`], and the `exnref` helpers when the
/// module also throws) to `out`. Under `typed_traps` its string `panic!`s of a null
/// dereference become the cold typed trap; the other panic is an internal invariant.
fn push_gc_defs(out: &mut String, typed: bool, uses_eh: bool) {
    let mut defs = GCREF_DEF.to_string();
    if uses_eh {
        defs.push('\n');
        defs.push_str(EXN_REF_DEF);
    }
    if typed {
        defs = defs
            .replace("panic!(\"null reference\")", "trap_null_reference()")
            .replace(
                "panic!(\"null exception reference\")",
                "trap_null_reference()",
            );
    }
    out.push_str(&defs);
    out.push('\n');
}

fn split_at_ends<'a>(buf: &'a str, ends: &[usize]) -> Vec<&'a str> {
    let mut start = 0;
    ends.iter()
        .map(|&end| {
            let piece = &buf[start..end];
            start = end;
            piece
        })
        .collect()
}
/// Translate a module, emitting its Rust source across one or more files.
///
/// Each finished file is handed to `emit(name, code)` and then dropped, so the
/// peak memory stays around one chunk's worth rather than the whole program.
/// When nothing forces a split — the module fits in `funcs_per_file` functions
/// and no `max_bytes_per_file` cap is set — the output is byte-identical to
/// the single-file rendering, emitted as a single `lib.rs`.
///
/// Otherwise the defined functions are chunked into `funcs_{n}.rs` files and a
/// `lib.rs` root ties them together: for a stateless module the chunks hold free
/// `pub fn`s re-exported from the root; for a stateful one each chunk adds an
/// `impl Instance` block while the root owns the struct, `new`, the shared
/// helper methods and the module-scope runtime helpers.
///
/// A chunk is flushed once it reaches `funcs_per_file` functions *or* its
/// accumulated source reaches `max_bytes_per_file` bytes (whichever comes
/// first). The byte cap is what actually bounds peak memory when a module holds
/// a few very large functions, since a fixed function count can still add up to
/// a huge chunk. Both caps take effect only at a function boundary, so a single
/// oversized function is still emitted whole.
pub(crate) fn generate_module_split(
    parts: &ModuleParts<'_>,
    funcs_per_file: usize,
    max_bytes_per_file: usize,
    data_files: bool,
    emit: &mut dyn FnMut(OutputFile) -> Result<(), TranspileError>,
) -> Result<(), TranspileError> {
    let per = if funcs_per_file == 0 {
        usize::MAX
    } else {
        funcs_per_file
    };
    let byte_cap = if max_bytes_per_file == 0 {
        usize::MAX
    } else {
        max_bytes_per_file
    };
    // With nothing forcing a split, keep the exact single-file rendering.
    if parts.funcs.len() <= per && byte_cap == usize::MAX {
        let mut side = DataFiles::new();
        let code =
            generate_module_pieces_with(parts, data_files.then_some(&mut side))?.into_string();
        emit_side_files(side, emit)?;
        return emit(OutputFile::text("lib.rs", code));
    }

    let (ctx, stateful) = build_ctx(parts)?;
    // Aggregated across every function: needed only to render the `lib.rs` root
    // (helper methods, dispatch methods and runtime helpers). Each chunk file is
    // otherwise self-contained, so it can be emitted and dropped immediately.
    let mut deps = ModuleDeps::default();

    // A stateful chunk wraps its functions in an `impl Instance` block, so every
    // emitted line is indented one level; a stateless chunk emits free `pub fn`s
    // at column zero.
    let line_prefix = if stateful { "    " } else { "" };
    // The current chunk is built in place: its prelude is written when the first
    // function joins it, each function's source is appended as
    // `for_each_function` hands it over (in index order), and the whole buffer is
    // handed to `emit` and reset at a flush. Peak memory is therefore about one
    // chunk (plus the parallel look-ahead window of finished functions), not the
    // whole program.
    let mut chunk = String::new();
    // Under `--cgu` the chunk is a module of free functions followed by the `impl` of their
    // forwarding methods; the free functions are collected apart and put in front at the flush.
    let cgu = ctx.cgu.is_some();
    let mut free_chunk = String::new();
    let mut funcs_in_chunk = 0usize;
    let mut chunk_index = 0usize;
    let mut flush = |chunk: &mut String,
                     free_chunk: &mut String,
                     chunk_index: &mut usize|
     -> Result<(), TranspileError> {
        if stateful {
            chunk.push_str("}\n");
        }
        let text = if cgu {
            let mut text = std::mem::take(free_chunk);
            text.push('\n');
            text.push_str(chunk);
            chunk.clear();
            text
        } else {
            std::mem::take(chunk)
        };
        let span = crate::timing::Span::start();
        emit(OutputFile::text(format!("funcs_{chunk_index}.rs"), text))?;
        span.end_hot(crate::timing::Hot::ConsumeEmit);
        *chunk_index += 1;
        Ok(())
    };
    super::parallel::for_each_function(parts, &ctx, line_prefix, |src, meta| {
        if funcs_in_chunk == 0 {
            if cgu {
                free_chunk.push_str(ALLOW_INNER);
                free_chunk.push('\n');
                free_chunk.push_str(&chunk_imports());
                chunk.push_str(&chunk_impl_open(parts));
            } else {
                chunk.push_str(&chunk_prelude(parts, stateful));
            }
        }
        // A blank line separates each function from the prelude or its
        // predecessor, matching the single-file rendering.
        let span = crate::timing::Span::start();
        chunk.push('\n');
        chunk.push_str(src);
        span.end_hot(crate::timing::Hot::ConsumeConcat);
        if cgu {
            free_chunk.push('\n');
            free_chunk.push_str(&meta.free_fns);
        }
        let span = crate::timing::Span::start();
        deps.merge(src, meta);
        span.end_hot(crate::timing::Hot::ConsumeMerge);
        funcs_in_chunk += 1;

        // Flush at the function count cap or once the chunk's own bytes reach
        // the byte cap (both act only here, at a function boundary).
        if funcs_in_chunk >= per || chunk.len() + free_chunk.len() >= byte_cap {
            flush(&mut chunk, &mut free_chunk, &mut chunk_index)?;
            funcs_in_chunk = 0;
        }
        Ok(())
    })?;
    if funcs_in_chunk > 0 {
        flush(&mut chunk, &mut free_chunk, &mut chunk_index)?;
    }
    let n_chunks = chunk_index;
    let _finish = crate::timing::scope("finish (helpers, head, tail)");
    add_dispatch_deps(&mut deps, &ctx);
    add_call_depth_dispatch_rt(&mut deps, &ctx);
    add_shared_memory_traps(&mut deps, &ctx);
    add_wasi_traps(&mut deps, &ctx);
    add_segment_traps(&mut deps, &ctx, parts);
    add_gc_traps(&mut deps, &ctx);
    add_cont_traps(&mut deps, &ctx);
    add_epoch_wasi_traps(&mut deps, &ctx);

    // The root is emitted last, once the used-helper/dispatch sets are complete.
    let root_deps = render::RootDeps {
        helpers: &deps.helpers,
        uses_eh: deps.uses_eh,
        rt: &deps.rt,
        simd: &deps.simd,
        dispatch_sigs: &deps.dispatch_sigs,
    };
    let mut side = DataFiles::new();
    let mut root = render_lib_root(
        parts,
        &ctx,
        stateful,
        &root_deps,
        n_chunks,
        data_files.then_some(&mut side),
    )?;
    // Everything that must sit above the root, outermost first, assembled once
    // and placed in front in a single insertion (the root carries the data
    // statics, so re-formatting it per piece would copy it each time):
    //  - the exception type and the managed value model, so every chunk's
    //    `use super::*` sees them;
    //  - the shared state structs from split flattened methods (an `impl` block
    //    cannot hold a struct), after `GcRef` since a field may be one, and
    //    ahead of the `impl` that references them.
    let mut prefix = String::new();
    if deps.uses_eh {
        prefix.push_str(EXC_DEF);
        prefix.push('\n');
    }
    if ctx.needs_gc_types {
        push_gc_defs(&mut prefix, ctx.typed_traps, deps.uses_eh);
    }
    if !deps.state_structs.is_empty() {
        prefix.push_str(&deps.state_structs.join("\n"));
        prefix.push('\n');
    }
    root.insert_str(0, &prefix);
    emit_side_files(side, emit)?;
    emit(OutputFile::text("lib.rs", root))
}

/// Hand the collected `data_{n}.bin` files to `emit`, ahead of the `lib.rs` that includes them.
fn emit_side_files(
    side: DataFiles,
    emit: &mut dyn FnMut(OutputFile) -> Result<(), TranspileError>,
) -> Result<(), TranspileError> {
    side.into_iter()
        .try_for_each(|(name, bytes)| emit(OutputFile::bytes(name, bytes)))
}
/// Generate the Rust source of one function, appending it to `out` (each
/// non-empty line prefixed by `line_prefix`, used to indent a method inside a
/// chunk's `impl` block), and return the helper dependencies it discovered.
pub(crate) fn generate_function_into(
    index: usize,
    input: &FuncInput<'_>,
    ctx: &ModuleCtx<'_>,
    line_prefix: &str,
    out: &mut String,
) -> Result<GenMeta, TranspileError> {
    let start = out.len();
    let whole = crate::timing::Span::start();
    let span = crate::timing::Span::start();
    let meta = render_function_into(index, input, ctx, line_prefix, out)?;
    span.end_hot(crate::timing::Hot::Render);
    if let Some(comment) = ctx.func_name_comment(index) {
        out.insert_str(start, &format!("{line_prefix}{comment}\n"));
    }
    // Redundant parentheses are what makes `rustc` quadratic on huge sources.
    let span = crate::timing::Span::start();
    super::parens::strip_redundant_parens_from(out, start);
    span.end_hot(crate::timing::Hot::StripParens);
    let Some(plan) = &ctx.cgu else {
        whole.end_function(index);
        return Ok(meta);
    };
    let span = crate::timing::Span::start();
    // `--cgu`: the functions go to the consumer as free functions through the metadata and
    // only their forwarding methods stay in `out`.
    let fragment = out.split_off(start);
    let split = super::cgu::split_function(&fragment, line_prefix, plan)?;
    for line in split.forwarders.lines() {
        out.push_str(line_prefix);
        out.push_str(line);
        out.push('\n');
    }
    span.end_hot(crate::timing::Hot::CguSplit);
    whole.end_function(index);
    Ok(GenMeta {
        free_fns: split.free,
        ..meta
    })
}

fn render_function_into(
    index: usize,
    input: &FuncInput<'_>,
    ctx: &ModuleCtx<'_>,
    line_prefix: &str,
    out: &mut String,
) -> Result<GenMeta, TranspileError> {
    let no_scanned_body =
        || TranspileError::Internal(format!("function {index} has no scanned body"));
    let defined = index
        .checked_sub(ctx.imports.len())
        .ok_or_else(no_scanned_body)?;
    let facts = ctx.func_facts.get(defined).ok_or_else(no_scanned_body)?;
    let (mutated, referenced) = (&facts.mutated, &facts.referenced);
    let branches_to_label = facts.branches_to_function_label;
    // A function that tail-calls itself loops instead of trampolining: its
    // parameters are reassigned, so they must be declared `mut`.
    let self_loop = if !branches_to_label && ctx.has_tc_variant(index) {
        let own = index_u32(index)?;
        calls_itself_in_tail(input.body, own)?.then_some(own)
    } else {
        None
    };
    let params_mutable;
    let loop_mutated = if self_loop.is_some() {
        params_mutable = mutated.with_first_marked(input.params.len());
        &params_mutable
    } else {
        mutated
    };
    let mut func = FuncGen::new(
        input.params,
        input.results,
        input.body,
        ctx,
        loop_mutated,
        referenced,
    )?;
    func.self_loop = self_loop;
    let is_step = ctx.cont.step_set.binary_search(&index_u32(index)?).is_ok();
    // The checkpoint can move into an arm only when the `if` is the body's outermost
    // frame: no synthetic block/loop wrapper, no trampolined tail calls, and not a step
    // function (it has no entry checkpoint, `cont_step` charges per resume).
    if !is_step && !branches_to_label && self_loop.is_none() && !ctx.has_tc_variant(index) {
        func.entry_arm = facts.entry_arm;
    }
    // A step function (a continuation body, or a function reached from one
    // through a suspend-crossing call) is emitted as a resumable
    // `cont_step_func{N}` state machine instead of an ordinary `func{N}`.
    if is_step {
        func.cont_step = true;
        let wrap = branches_to_label || facts.has_return || facts.has_tail_call;
        let at = Rc::clone(&func.op_offset);
        return func
            .emit_cont_step(index, input.params, input.body, wrap, line_prefix, out)
            .map_err(|e| locate(e, at.get()));
    }
    func.tc_enabled = ctx.has_tc_variant(index);
    let first_pass = crate::timing::Span::start();
    func.run(input.body, branches_to_label)
        .map_err(|e| locate(e, func.op_offset.get()))?;
    // A flattened body is a `loop { match pc }` (possibly split over sibling part
    // functions) that cannot reach the `__tc` slot, so such a function regenerates
    // with plain tail calls and only gets a forwarder `_tc` entry.
    if func.tc_enabled && func.would_flatten() {
        first_pass.end_hot(crate::timing::Hot::Regen);
        crate::timing::count_regen();
        func = FuncGen::new(
            input.params,
            input.results,
            input.body,
            ctx,
            mutated,
            referenced,
        )?;
        func.run(input.body, branches_to_label)
            .map_err(|e| locate(e, func.op_offset.get()))?;
    }
    func.finish(index, input.params, input.results, line_prefix, out)
}

/// Whether `body` has a `return_call` to the function at full index `own`.
fn calls_itself_in_tail(body: &FunctionBody<'_>, own: u32) -> Result<bool, TranspileError> {
    for op in body.get_operators_reader()? {
        if matches!(op?, Operator::ReturnCall { function_index } if function_index == own) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Function indices keyed by exact `(params, results)` signature.
type SigIndex = HashMap<(Vec<ValType>, Vec<ValType>), Vec<usize>>;

/// Groups function indices (in iteration order, so ascending) by their exact
/// `(params, results)` signature.
fn index_by_signature<'a>(
    sigs: impl IntoIterator<Item = Option<(&'a [ValType], &'a [ValType])>>,
) -> SigIndex {
    let mut index = SigIndex::new();
    // A `None` entry (a dead function) keeps its slot in the index space but is
    // never a dispatch target.
    for (fidx, sig) in sigs.into_iter().enumerate() {
        let Some((params, results)) = sig else {
            continue;
        };
        index
            .entry((params.to_vec(), results.to_vec()))
            .or_default()
            .push(fidx);
    }
    index
}

/// Per type index, the functions a `call_indirect`/`call_ref` of that function type
/// can reach (see [`ModuleCtx::dispatch_targets`]): the `referenced` functions whose
/// declared type is the type or a declared subtype of it. `func_decl_types` is the declared
/// type of every function in the index space, `None` for a dead one.
///
/// Functions are grouped by declared type first, so the subtype relation is
/// evaluated once per (function type, distinct declared type) pair rather than once
/// per function.
fn index_func_targets(
    type_kinds: &[CompositeKind],
    type_rel: &TypeRel,
    func_decl_types: impl Iterator<Item = Option<u32>>,
    referenced: &[bool],
) -> Vec<Vec<usize>> {
    let is_referenced = |f: usize| referenced.get(f).copied().unwrap_or(false);
    let mut by_decl: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (f, ty) in func_decl_types.enumerate() {
        if let Some(ty) = ty
            && is_referenced(f)
        {
            by_decl.entry(ty).or_default().push(f);
        }
    }
    type_kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            if !matches!(kind, CompositeKind::Func) {
                return Vec::new();
            }
            let Ok(t) = u32::try_from(i) else {
                return Vec::new();
            };
            let mut targets: Vec<usize> = by_decl
                .iter()
                .filter(|&(&decl, _)| type_rel.is_subtype(decl, t))
                .flat_map(|(_, funcs)| funcs.iter().copied())
                .collect();
            targets.sort_unstable();
            targets
        })
        .collect()
}

/// For every canonical type id, the concrete struct/array types whose declared
/// supertype chain reaches it (a type reaches itself and every type equivalent to
/// it), each list ascending.
///
/// Each candidate walks its own chain once and registers itself with every
/// ancestor, so the whole table costs O(types x chain depth) instead of a
/// full-hierarchy scan per query. The walk is bounded by the type count, so a
/// cycle (which a validated module cannot contain) still terminates; the
/// `last()` check keeps a cycle from registering a type twice.
fn index_descendants(type_kinds: &[CompositeKind], type_rel: &TypeRel) -> Vec<Vec<u32>> {
    let n = type_rel.canon_super.len();
    let mut index = vec![Vec::new(); n];
    for (i, kind) in type_kinds.iter().enumerate() {
        // A candidate must be a concrete struct/array type with a
        // representable index (a valid module never overflows `u32`).
        if !matches!(kind, CompositeKind::Struct(_) | CompositeKind::Array(_)) {
            continue;
        }
        let Ok(t) = u32::try_from(i) else { continue };
        let mut cur = type_rel.canon.get(i).copied();
        for _ in 0..=n {
            let Some(c) = cur else { break };
            if let Some(list) = index.get_mut(c as usize)
                && list.last() != Some(&t)
            {
                list.push(t);
            }
            cur = type_rel.canon_super.get(c as usize).copied().flatten();
        }
    }
    index
}

/// `name` with control and bidi-control characters replaced: the former would end the one
/// comment line, the latter trip rustc's deny-by-default `text_direction_codepoint_in_comment`.
fn comment_safe(name: &str) -> String {
    name.chars()
        .map(|c| {
            let bidi = matches!(
                c,
                '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            );
            if c.is_control() || bidi { '?' } else { c }
        })
        .collect()
}

/// Pins an `Unsupported` rejection to the operator lowering stopped at.
fn locate(err: TranspileError, offset: Option<u64>) -> TranspileError {
    match offset {
        Some(o) => err.at_offset(o),
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_by_signature_groups_function_indices_in_ascending_order() {
        let i32_to_i32: (&[ValType], &[ValType]) = (&[ValType::I32], &[ValType::I32]);
        let i64_to_i64: (&[ValType], &[ValType]) = (&[ValType::I64], &[ValType::I64]);
        let nullary: (&[ValType], &[ValType]) = (&[], &[]);
        let index =
            index_by_signature([i32_to_i32, i64_to_i64, i32_to_i32, nullary, i32_to_i32].map(Some));

        let key = |(p, r): (&[ValType], &[ValType])| (p.to_vec(), r.to_vec());
        assert_eq!(index.get(&key(i32_to_i32)), Some(&vec![0, 2, 4]));
        assert_eq!(index.get(&key(i64_to_i64)), Some(&vec![1]));
        assert_eq!(index.get(&key(nullary)), Some(&vec![3]));
        assert_eq!(index.get(&key((&[ValType::F32], &[]))), None);
    }

    /// The pre-index algorithm: scan every type and walk its super chain.
    fn descendants_by_scan(
        type_kinds: &[CompositeKind],
        supers: &[Option<u32>],
        target: u32,
    ) -> Vec<u32> {
        let n = type_kinds.len();
        (0u32..)
            .take(n)
            .filter(|&t| {
                matches!(
                    type_kinds[t as usize],
                    CompositeKind::Struct(_) | CompositeKind::Array(_)
                )
            })
            .filter(|&t| {
                let mut cur = Some(t);
                for _ in 0..=n {
                    match cur {
                        Some(c) if c == target => return true,
                        Some(c) => cur = supers.get(c as usize).copied().flatten(),
                        None => return false,
                    }
                }
                false
            })
            .collect()
    }

    /// A relation in which no two types are equivalent.
    fn distinct(supers: &[Option<u32>]) -> TypeRel {
        TypeRel {
            canon: (0u32..).take(supers.len()).collect(),
            canon_super: supers.to_vec(),
        }
    }

    fn assert_matches_scan(kinds: &[CompositeKind], supers: &[Option<u32>]) {
        let index = index_descendants(kinds, &distinct(supers));
        assert_eq!(index.len(), kinds.len());
        for target in (0u32..).take(kinds.len()) {
            assert_eq!(
                index[target as usize],
                descendants_by_scan(kinds, supers, target),
                "descendants of type {target}"
            );
        }
    }

    fn array() -> CompositeKind {
        CompositeKind::Array(FieldInfo {
            storage: wasmparser::StorageType::Val(ValType::I32),
        })
    }

    #[test]
    fn index_descendants_matches_a_scan_of_every_type() {
        // 0 <- 1 <- 2 (chain), 0 <- 3 (sibling), 4 func (abstract root of 5),
        // 5 struct under a func type, 6 lone struct, 7 cont, 8 array under 0,
        // 9 lone array.
        let kinds = [
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
            CompositeKind::Func,
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
            CompositeKind::Cont(4),
            array(),
            array(),
        ];
        let supers = [
            None,
            Some(0),
            Some(1),
            Some(0),
            None,
            Some(4),
            None,
            None,
            Some(0),
            None,
        ];
        assert_matches_scan(&kinds, &supers);
        assert_eq!(
            index_descendants(&kinds, &distinct(&supers))[0],
            vec![0, 1, 2, 3, 8]
        );
    }

    #[test]
    fn index_descendants_counts_equivalent_types_together() {
        // Types 0 and 1 are one type; 2 is declared under 1.
        let kinds = [
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
            CompositeKind::Struct(vec![]),
        ];
        let type_rel = TypeRel {
            canon: vec![0, 0, 1],
            canon_super: vec![None, Some(0)],
        };
        let index = index_descendants(&kinds, &type_rel);
        assert_eq!(index, vec![vec![0, 1, 2], vec![2]]);
    }

    #[test]
    fn index_descendants_terminates_and_dedups_on_a_cycle() {
        // A validated module has no cyclic super chain, but the walk is hop
        // bounded so malformed input must still terminate with each type
        // registered once per ancestor.
        let kinds = [CompositeKind::Struct(vec![]), CompositeKind::Struct(vec![])];
        let supers = [Some(1), Some(0)];
        assert_matches_scan(&kinds, &supers);
        assert_eq!(index_descendants(&kinds, &distinct(&supers))[0], vec![0, 1]);
    }
}
