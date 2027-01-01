//! The `Instance` constructors: field initialisers, data/element segment copies and start-time setup.

use super::Layout;
use super::statics::TrimmedData;
use crate::TranspileError;
use crate::codegen::helpers::{checked_place, mem_accessor, table_accessor};
use crate::codegen::{
    DataSegment, ElemSegment, MemInfo, ModuleCtx, ModuleParts, SegOffset, TableFill, TableInfo,
    WASM_PAGE_SIZE, bound_local, index_u32, rust_type, table_elem_rust, table_null,
};
use std::ops::Range;

/// Open a block that reads a runtime segment offset once, as `off`. `host` names
/// the host the offset reads (`imports`, the constructor's parameter, or
/// `instance.imports` once it has been moved into the built instance), bound to
/// `imports` for the expression. An offset that does not fit in memory saturates
/// to `usize::MAX`, which is out of bounds in the target. The caller closes the
/// block.
fn open_runtime_offset(lines: &mut Vec<String>, expr: &str, host: &str, indent: &str) {
    lines.push(format!("{indent}{{"));
    lines.push(format!(
        "{indent}    let off = usize::try_from({{ let imports = &{host}; {expr} }}).unwrap_or(usize::MAX);"
    ));
}

/// Whether `len` entries at the constant `offset` end within `limit`; a runtime
/// offset is unknown, so it never does.
fn const_range_fits(offset: &SegOffset, len: usize, limit: Option<u64>) -> bool {
    let SegOffset::Const(base) = offset else {
        return false;
    };
    u64::try_from(len)
        .ok()
        .and_then(|len| base.checked_add(len))
        .zip(limit)
        .is_some_and(|(end, limit)| end <= limit)
}

/// Whether copying the active data segment `seg` can fail at instantiation in a
/// way only an explicit check can type: not a constant range inside a memory the
/// module creates. A shared memory is excluded, its `SharedBytes` indexing already
/// raises the typed trap.
pub(in crate::codegen) fn data_seg_may_trap(
    parts: &ModuleParts<'_>,
    seg: &DataSegment<'_>,
) -> bool {
    let Some(offset) = seg.offset.as_ref() else {
        return false;
    };
    let mem = usize::try_from(seg.mem_index)
        .ok()
        .and_then(|i| parts.memories.get(i));
    let Some(mem) = mem else {
        return true;
    };
    if mem.shared {
        return false;
    }
    mem.imported || !const_range_fits(offset, seg.bytes.len(), mem.min_bytes())
}

/// The table at `index` of the module's table index space.
fn table_info<'a>(parts: &ModuleParts<'a>, index: u32) -> Option<&'a TableInfo> {
    let index = usize::try_from(index).ok()?;
    parts.table.into_iter().chain(parts.extra_tables).nth(index)
}

/// Like [`data_seg_may_trap`], for an active element segment and its table.
pub(in crate::codegen) fn elem_seg_may_trap(parts: &ModuleParts<'_>, seg: &ElemSegment) -> bool {
    let Some(offset) = seg.offset.as_ref() else {
        return false;
    };
    let Some(table) = table_info(parts, seg.table) else {
        return true;
    };
    table.imported || !const_range_fits(offset, seg.funcs.len(), Some(u64::from(table.min)))
}

/// Whether copying the active data segment `seg` leaves something the host can
/// see if instantiation stops here or later: a trap, or a write to its memory.
/// A shared memory's own indexing traps, which [`data_seg_may_trap`] leaves out.
fn data_seg_observable(parts: &ModuleParts<'_>, seg: &DataSegment<'_>) -> bool {
    let Some(offset) = seg.offset.as_ref() else {
        return false;
    };
    data_seg_may_trap(parts, seg)
        || usize::try_from(seg.mem_index)
            .ok()
            .and_then(|i| parts.memories.get(i))
            .is_some_and(|m| {
                m.shared
                    && (m.imported || !const_range_fits(offset, seg.bytes.len(), m.min_bytes()))
            })
}

/// The element and data segment indices each linked module added, with its start
/// function, in instantiation order. Empty for a module that was not linked.
fn segment_groups<'a>(
    parts: &ModuleParts<'a>,
) -> impl Iterator<Item = (Range<usize>, Range<usize>, Option<u32>)> + use<'a> {
    let mut from = (0, 0);
    parts.linked.iter().map(move |part| {
        let (elem_start, data_start) =
            std::mem::replace(&mut from, (part.elems_end, part.data_end));
        (
            elem_start..part.elems_end,
            data_start..part.data_end,
            part.start,
        )
    })
}

/// Whether applying every segment of a linked module before any start function,
/// and every element segment before any data segment, can be told apart from
/// instantiating the modules one after another: a later module has an active
/// segment after an earlier one's start function, or an element segment that may
/// trap after an earlier one's data segment should have trapped or been written.
fn module_order_observable(parts: &ModuleParts<'_>) -> bool {
    let mut earlier_data = false;
    let mut earlier_start = false;
    for (elems, data, start) in segment_groups(parts) {
        let active_elem = parts.elements.iter().take(elems.end).skip(elems.start);
        let active_data = parts.data.iter().take(data.end).skip(data.start);
        if earlier_start
            && (active_elem.clone().any(|e| e.offset.is_some())
                || active_data.clone().any(|d| d.offset.is_some()))
        {
            return true;
        }
        earlier_start |= start.is_some();
        let mut elements = parts.elements.iter().take(elems.end).skip(elems.start);
        if earlier_data && elements.any(|e| elem_seg_may_trap(parts, e)) {
            return true;
        }
        let mut data = parts.data.iter().take(data.end).skip(data.start);
        earlier_data |= data.any(|d| data_seg_observable(parts, d));
    }
    false
}

/// The call of the start function `f` on the built `instance`.
fn start_call_expr(ctx: &ModuleCtx<'_>, f: u32) -> String {
    ctx.call_expr(f as usize, "")
        .replacen("self.", "instance.", 1)
}

/// A table holds at most `u32::MAX` entries, so any slot at or above that is out
/// of range: clamping keeps the spelled literal valid on a 32-bit `usize` while
/// the access still traps.
fn elem_slot(slot: u64) -> u64 {
    slot.min(u64::from(u32::MAX))
}

/// The constant byte range `base..end` of a data segment. One past 4 GiB is no
/// `usize` literal on a 32-bit host, so it is clamped in the generated code: a
/// 64-bit host keeps the exact range, a 32-bit one still traps.
fn byte_range(base: u64, end: u64) -> String {
    if u32::try_from(end).is_ok() {
        return format!("{base}..{end}");
    }
    let clamped = |at: u64| format!("{at}u64.min(usize::MAX as u64) as usize");
    format!("{}..{}", clamped(base), clamped(end))
}

/// The place `target[index]`, raising the typed trap `trap_fn`, if any, when out
/// of range.
fn slice_place(target: &str, index: &str, trap_fn: Option<&str>) -> String {
    match trap_fn {
        Some(trap_fn) => checked_place(&format!("{target}.get_mut({index})"), trap_fn),
        None => format!("{target}[{index}]"),
    }
}

/// The byte size of `pages` wasm pages.
fn page_bytes(pages: u64) -> Result<u64, TranspileError> {
    pages
        .checked_mul(WASM_PAGE_SIZE)
        .ok_or_else(|| TranspileError::unsupported("memory too large".into()))
}

/// The opening and closing lines of the `Self { .. }` literal: bound to a mutable
/// `instance` when post-construction steps must run on it, returned directly
/// otherwise.
fn struct_literal_delims(bind: bool) -> (&'static str, &'static str) {
    if bind {
        ("    let mut instance = Self {", "    };")
    } else {
        ("    Self {", "    }")
    }
}

/// What the constructors need to know about the module's active segments and
/// post-construction steps, derived once and shared by the `*_init_lines` helpers.
struct CtorPlan<'a> {
    parts: &'a ModuleParts<'a>,
    ctx: &'a ModuleCtx<'a>,
    layout: &'a Layout,
    /// Only active segments are copied at instantiation; passive ones are
    /// retained (see the `data{d}` fields) for `memory.init`. Each active data
    /// segment names the memory it initialises.
    active: Vec<(usize, &'a DataSegment<'a>)>,
    /// Each with its element index, which names its `__e{e}` local.
    active_elem: Vec<(usize, &'a ElemSegment)>,
    /// The zero-trimmed copy of each data segment that has one (see
    /// [`trimmed_data`](super::statics::trimmed_data)), indexed like `parts.data`; the same one the segment
    /// statics were sized from.
    trimmed: &'a [Option<TrimmedData<'a>>],
    /// Imported memory/table are host-owned, so their segments are copied after
    /// construction. All data then waits, in module order, when a trap must leave
    /// behind what was already written to host storage: earlier segments in a host
    /// memory, or elements in a host table. Never for a shared memory (see
    /// `data_after_elems`).
    data_in_module_order: bool,
    post_init_elem: bool,
    /// Every segment is applied to the built instance and every start function
    /// run, one linked module after another (see [`module_order_observable`]).
    by_module: bool,
    /// The start function runs as the last step of every instantiation, on the
    /// fully built instance.
    start_call: Option<String>,
}

impl<'a> CtorPlan<'a> {
    fn new(
        parts: &'a ModuleParts<'a>,
        ctx: &'a ModuleCtx<'a>,
        layout: &'a Layout,
        trimmed: &'a [Option<TrimmedData<'a>>],
    ) -> Self {
        let active: Vec<(usize, &DataSegment<'_>)> = parts
            .data
            .iter()
            .enumerate()
            .filter(|(_, d)| d.offset.is_some())
            .collect();
        let active_elem: Vec<(usize, &ElemSegment)> = parts
            .elements
            .iter()
            .enumerate()
            .filter(|(_, e)| e.offset.is_some())
            .collect();
        let post_init_elem = layout.table_imported && !active_elem.is_empty();
        let by_module = module_order_observable(parts);
        let data_in_module_order = !ctx.memory.shared
            && active.iter().any(|(_, d)| {
                (layout.mem_imported && d.mem_index > 0)
                    || (post_init_elem && data_seg_may_trap(parts, d))
            });
        let start_call = parts.start.map(|f| start_call_expr(ctx, f));
        Self {
            parts,
            ctx,
            layout,
            active,
            active_elem,
            trimmed,
            data_in_module_order,
            post_init_elem,
            by_module,
            start_call,
        }
    }

    /// Whether the constructor must bind the built instance before returning it.
    fn post_init(&self) -> bool {
        self.binds_for_elems_or_start()
            || self.active.iter().any(|(_, d)| self.deferred(d.mem_index))
    }

    /// Whether the data of memory `mem` is copied after construction.
    fn deferred(&self, mem: u32) -> bool {
        self.by_module || self.data_in_module_order || self.host_lent(mem)
    }

    fn host_lent(&self, mem: u32) -> bool {
        usize::try_from(mem)
            .ok()
            .and_then(|i| self.parts.memories.get(i))
            .is_some_and(MemInfo::host_lent)
    }

    /// The active data segments that target a given memory index, in order.
    fn active_for(&self, mem: u32) -> Vec<(usize, &'a DataSegment<'a>)> {
        self.active
            .iter()
            .copied()
            .filter(|(_, d)| d.mem_index == mem)
            .collect()
    }

    /// The order of a shared memory's data and the elements is observable only if
    /// the memory is host-owned or an element segment can trap.
    fn data_after_elems(&self) -> bool {
        self.ctx.memory.shared
            && !self.active_for(0).is_empty()
            && (self.by_module
                || self.parts.memories.first().is_some_and(|m| m.imported)
                || self
                    .active_elem
                    .iter()
                    .any(|(_, e)| elem_seg_may_trap(self.parts, e)))
    }

    /// Elements for a host-owned table and the start function run on the built instance.
    fn binds_for_elems_or_start(&self) -> bool {
        self.start_call.is_some() || self.post_init_elem
    }

    /// Emit `<target>[off..end].copy_from_slice(&DATA{d});` for the active data
    /// segment `seg`; `target` is a defined buffer (`m`) or a host buffer accessor
    /// (`instance.mem_mut()`), `host` names the host a runtime offset reads, and
    /// `indent` matches the surrounding block.
    fn copy_data_seg(
        &self,
        lines: &mut Vec<String>,
        d: usize,
        seg: &DataSegment<'_>,
        target: &str,
        host: &str,
        indent: &str,
    ) {
        let trimmed = self.trimmed.get(d).and_then(Option::as_ref);
        let trap_fn = (self.ctx.typed_traps && data_seg_may_trap(self.parts, seg))
            .then_some("trap_memory_oob");
        let (base, runtime) = SegOffset::split(seg.offset.as_ref());
        // A trimmed segment is in bounds and has a constant offset, so skipping
        // its zero edges (or the whole copy) cannot change a trap or a byte.
        let (base, len) = match trimmed {
            Some(t) if t.bytes.is_empty() => return,
            Some(t) => (
                base.saturating_add(u64::try_from(t.start).unwrap_or(u64::MAX)),
                u64::try_from(t.bytes.len()).unwrap_or(u64::MAX),
            ),
            None => (base, u64::try_from(seg.bytes.len()).unwrap_or(u64::MAX)),
        };
        if let Some(expr) = runtime {
            open_runtime_offset(lines, expr, host, indent);
            let dest = slice_place(target, &format!("off..off.saturating_add({len})"), trap_fn);
            lines.push(format!("{indent}    {dest}.copy_from_slice(&DATA{d});"));
            lines.push(format!("{indent}}}"));
            return;
        }
        // The offset is only spelled into the generated source, so it stays a
        // `u64` (a 64-bit memory's segment can lie above 4 GiB); an end that
        // would overflow saturates and is then out of bounds in the target.
        let end = base.saturating_add(len);
        let dest = slice_place(target, &byte_range(base, end), trap_fn);
        lines.push(format!("{indent}{dest}.copy_from_slice(&DATA{d});"));
    }

    /// The active data segments targeting memory `mem`, in module order.
    fn copy_active_data(
        &self,
        lines: &mut Vec<String>,
        mem: u32,
        target: &str,
        host: &str,
        indent: &str,
    ) {
        for (d, seg) in self.active_for(mem) {
            self.copy_data_seg(lines, d, seg, target, host, indent);
        }
    }

    /// Emit `<target>[idx] = fu32;` for each active element segment entry;
    /// `target` is a defined table (`t`) or the host storage accessor
    /// (`instance.table_mut()`, with `host_owned` set). `imports` names the host an imported-global item or
    /// a runtime offset reads: the constructor's parameter, or the built instance's
    /// field once it has been moved in.
    fn copy_elem_seg(
        &self,
        lines: &mut Vec<String>,
        (e, seg): (usize, &ElemSegment),
        target: &str,
        host_owned: bool,
        imports: &str,
        indent: &str,
    ) {
        // A runtime offset is read once, in a block of its own; a constant
        // one is spelled into each slot.
        let (base, runtime) = SegOffset::split(seg.offset.as_ref());
        let ind = match runtime {
            Some(expr) => {
                open_runtime_offset(lines, expr, imports, indent);
                format!("{indent}    ")
            }
            None => indent.to_string(),
        };
        // The spec bounds-checks the whole segment before writing any slot, and
        // a host-owned table keeps what was written before a trap, so it needs an
        // up-front range check; a defined table is a local that a trap discards.
        // An empty segment writes nothing but still traps past the end of the
        // table. A lone slot is its own check, unless reading an imported global
        // would call the host before the trap. Typed traps check a longer segment
        // up front too, so each slot needs no check of its own.
        let len = seg.funcs.len();
        let checked = self.ctx.typed_traps && elem_seg_may_trap(self.parts, seg);
        let needs_check = len == 0
            || ((host_owned || checked) && len > 1)
            || (host_owned && !seg.imported_items.is_empty());
        let slot_trap = (checked && !needs_check).then_some("trap_table_oob");
        if needs_check {
            let range = if runtime.is_some() {
                format!("off..off.saturating_add({len})")
            } else {
                let end = base.saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
                format!("{}..{}", elem_slot(base), elem_slot(end))
            };
            lines.push(if checked {
                format!("{ind}if {target}.get({range}).is_none() {{ trap_table_oob(); }}")
            } else {
                format!("{ind}let _ = &{target}[{range}];")
            });
        }
        for (k, f) in seg.funcs.iter().enumerate() {
            let idx = if runtime.is_some() {
                format!("off.saturating_add({k})")
            } else {
                elem_slot(base.saturating_add(u64::try_from(k).unwrap_or(u64::MAX))).to_string()
            };
            let value = seg
                .imported_items
                .iter()
                .find(|(item, _)| *item == k)
                .map_or_else(
                    || match &seg.gc_items {
                        Some(items) if items.get(k).is_some_and(Option::is_some) => {
                            format!("__e{e}[{k}].clone()")
                        }
                        Some(_) => "GcRef::Null".to_string(),
                        None => format!("{f}u32"),
                    },
                    |(_, global)| format!("{imports}.get_global{global}()"),
                );
            let slot = slice_place(target, &idx, slot_trap);
            lines.push(format!("{ind}{slot} = {value};"));
        }
        if runtime.is_some() {
            lines.push(format!("{indent}}}"));
        }
    }

    /// The active segments of one defined table, in module order.
    fn copy_active_elems(
        &self,
        lines: &mut Vec<String>,
        table_idx: u32,
        target: &str,
        imports: &str,
        indent: &str,
    ) {
        for &(e, seg) in self
            .active_elem
            .iter()
            .filter(|(_, seg)| seg.table == table_idx)
        {
            self.copy_elem_seg(lines, (e, seg), target, false, imports, indent);
        }
    }

    /// The table field initialisers. An imported table is host-owned (see the
    /// post-construction elem copy), so it has no field. Table 0 keeps the `table`
    /// field and table `i > 0` is `table{i}`, numbered by its index in the module's
    /// table index space.
    fn table_init_lines(
        &self,
        inner: &mut Vec<String>,
        elems_later: bool,
    ) -> Result<(), TranspileError> {
        let parts = self.parts;
        for (i, t) in parts
            .table
            .into_iter()
            .chain(parts.extra_tables)
            .enumerate()
        {
            if t.imported {
                continue;
            }
            let i = index_u32(i)?;
            let (field, _) = table_accessor(i);
            let fill = match &t.init {
                Some(TableFill::ImportedGlobal(global)) => {
                    format!("imports.get_global{global}()")
                }
                Some(TableFill::Func(f)) => format!("{f}u32"),
                Some(TableFill::Expr(expr)) => expr.clone(),
                None => table_null(t.element, self.ctx.type_kinds).to_string(),
            };
            if elems_later || !self.active_elem.iter().any(|(_, seg)| seg.table == i) {
                inner.push(format!("        {field}: vec![{fill}; {}],", t.min));
            } else {
                // Start every slot at the table's initializer (null unless it is
                // `ref.func`), then apply each active element segment.
                inner.push(format!("        {field}: {{"));
                inner.push(format!(
                    "            let mut t: Vec<{}> = vec![{fill}; {}];",
                    table_elem_rust(t.element, self.ctx.type_kinds),
                    t.min
                ));
                self.copy_active_elems(inner, i, "t", "imports", "            ");
                inner.push("            t".to_string());
                inner.push("        },".to_string());
            }
        }
        Ok(())
    }

    /// The locals constant expressions read (see [`GlobalInfo::is_bound`]),
    /// evaluated in global order before the struct literal.
    fn const_binding_lines(&self, lines: &mut Vec<String>) -> Result<(), TranspileError> {
        if self.parts.consts_bridge_extern() {
            lines.push("    let mut extern_box: Vec<GcRef> = Vec::new();".to_string());
        }
        let imported = self.layout.global_base;
        for (i, g) in self.parts.globals.iter().enumerate() {
            if g.is_bound(self.ctx.type_kinds) {
                let index = imported + i;
                let ty = rust_type(g.ty, self.ctx.type_kinds)?;
                lines.push(format!(
                    "    let {}: {ty} = {};",
                    bound_local(index),
                    g.init
                ));
            }
        }
        // Then the items of each managed element segment that is read later: a
        // passive one, or an active one with a non-null item.
        for (e, seg) in self.parts.elements.iter().enumerate() {
            let Some(items) = &seg.gc_items else {
                continue;
            };
            if seg.declared || (seg.offset.is_some() && items.iter().all(Option::is_none)) {
                continue;
            }
            let items = items
                .iter()
                .map(|item| item.as_deref().unwrap_or("GcRef::Null"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("    let __e{e}: Vec<GcRef> = vec![{items}];"));
        }
        Ok(())
    }

    fn global_init_lines(&self, inner: &mut Vec<String>) {
        for (i, g) in self.parts.globals.iter().enumerate() {
            let index = self.layout.global_base + i;
            let value = g
                .bound_read(index, self.ctx.type_kinds)
                .unwrap_or_else(|| g.init.clone());
            inner.push(format!("        g{index}: {value},"));
        }
    }

    fn wasi_init_lines(&self, inner: &mut Vec<String>) {
        let layout = self.layout;
        if layout.wasi_files {
            inner.push(
                if layout.wasi_threads {
                    "        wasi_fds: std::sync::Arc::new(std::sync::Mutex::new(WasiFds::default())),"
                } else {
                    "        wasi_fds: WasiFds::default(),"
                }
                .to_string(),
            );
        }
        if layout.wasi_preopen {
            inner.push("        wasi_preopen: std::path::PathBuf::from(\".\"),".to_string());
        }
        if layout.wasi_threads {
            inner.push(
                "        wasi_tid: std::sync::Arc::new(std::sync::atomic::AtomicI32::new(0)),"
                    .to_string(),
            );
        }
    }

    /// Passive segments are retained as `&'static` slices of the module-scope
    /// statics, so `memory.init`/`table.init` can copy from them on demand.
    fn passive_init_lines(&self, inner: &mut Vec<String>) {
        for (d, seg) in self.parts.data.iter().enumerate() {
            if seg.offset.is_none() {
                inner.push(format!("        data{d}: &DATA{d},"));
            }
        }
        for (e, seg) in self.parts.elements.iter().enumerate() {
            if seg.offset.is_none() && !seg.declared {
                inner.push(if seg.gc_items.is_some() {
                    format!("        elem{e}: __e{e},")
                } else {
                    format!("        elem{e}: &ELEM{e},")
                });
            }
        }
    }

    /// The non-memory, non-table field initialisers (globals, wasi_fds, the retained
    /// passive segments, and `imports` last), pushed identically by both
    /// `Instance::new` and — for a shared module — `with_memory`. Only the memory
    /// field differs between the two, so factoring the rest keeps them in lock-step.
    fn push_common_fields(&self, inner: &mut Vec<String>) -> Result<(), TranspileError> {
        self.global_init_lines(inner);
        self.wasi_init_lines(inner);
        self.passive_init_lines(inner);
        if self.ctx.uses_extern_box {
            inner.push(if self.parts.consts_bridge_extern() {
                "        extern_box,".to_string()
            } else {
                "        extern_box: Vec::new(),".to_string()
            });
        }
        if self.ctx.fuel {
            inner.push("        fuel: u64::MAX,".to_string());
        }
        if self.ctx.epoch {
            inner.push("        epoch: std::sync::Arc::default(),".to_string());
            inner.push("        epoch_deadline: u64::MAX,".to_string());
        }
        if self.ctx.cont.runtime {
            inner.push("        conts: Vec::new(),".to_string());
            inner.push("        cont_free: Vec::new(),".to_string());
            inner.push("        cont_parked: u32::MAX,".to_string());
        }
        // Last, so a global initializer above can still read the host.
        if self.layout.has_imports {
            inner.push(if self.ctx.reentrant_imports {
                "        imports: Some(Box::new(imports)),".to_string()
            } else {
                "        imports,".to_string()
            });
        }
        Ok(())
    }

    /// The steps that run on the bound `instance`: copy the active elements into the
    /// host-owned table. Elements come before data, as in the spec.
    fn push_bound_elems(&self, lines: &mut Vec<String>) {
        if self.post_init_elem {
            for &(e, seg) in &self.active_elem {
                let (_, get_mut) = table_accessor(seg.table);
                let target = format!("instance.{get_mut}()");
                self.copy_elem_seg(lines, (e, seg), &target, true, "instance.imports", "    ");
            }
        }
    }

    /// Each linked module's active element segments, then its data segments (with
    /// `copy_data`), then its start function, on the built instance.
    fn push_bound_by_module(&self, lines: &mut Vec<String>, copy_data: bool) {
        for (elems, data, start) in segment_groups(self.parts) {
            for &(e, seg) in self.active_elem.iter().filter(|(e, _)| elems.contains(e)) {
                let (field, get_mut) = table_accessor(seg.table);
                let host_owned = table_info(self.parts, seg.table).is_some_and(|t| t.imported);
                let target = if host_owned {
                    format!("instance.{get_mut}()")
                } else {
                    format!("instance.{field}")
                };
                self.copy_elem_seg(
                    lines,
                    (e, seg),
                    &target,
                    host_owned,
                    "instance.imports",
                    "    ",
                );
            }
            let segs = self
                .active
                .iter()
                .filter(|(d, _)| copy_data && data.contains(d));
            if self.ctx.memory.shared {
                self.push_bound_shared_data(lines, segs.copied());
            } else {
                for &(d, seg) in segs {
                    self.copy_bound_data(lines, d, seg);
                }
            }
            if let Some(f) = start {
                lines.push(format!("    {};", start_call_expr(self.ctx, f)));
            }
        }
    }

    /// Copy data segments into the built instance's shared memory.
    fn push_bound_shared_data(
        &self,
        lines: &mut Vec<String>,
        segs: impl IntoIterator<Item = (usize, &'a DataSegment<'a>)>,
    ) {
        let mut segs = segs.into_iter().peekable();
        if segs.peek().is_none() {
            return;
        }
        lines.push("    {".to_string());
        lines.push("        let mut __m = instance.memory.bytes();".to_string());
        for (d, seg) in segs {
            self.copy_data_seg(lines, d, seg, "__m", "instance.imports", "        ");
        }
        lines.push("    }".to_string());
    }

    /// Copy one active data segment into the built instance's own or lent memory.
    fn copy_bound_data(&self, lines: &mut Vec<String>, d: usize, seg: &DataSegment<'_>) {
        let target = if self.host_lent(seg.mem_index) {
            format!("instance.{}()", mem_accessor(seg.mem_index).1)
        } else if seg.mem_index == 0 {
            "instance.memory".to_string()
        } else {
            format!("instance.memory{}", seg.mem_index)
        };
        self.copy_data_seg(lines, d, seg, &target, "instance.imports", "    ");
    }

    /// Run the start function, unless it already ran module by module, and return
    /// the instance.
    fn push_bound_end(&self, lines: &mut Vec<String>) {
        if !self.by_module
            && let Some(call) = &self.start_call
        {
            lines.push(format!("    {call};"));
        }
        lines.push("    instance".to_string());
    }

    /// A single defined shared memory. `new` creates a fresh `SharedMemory`,
    /// applies this module's active data segments into it *once*, and inits
    /// globals/tables; `with_memory` joins an existing handle (sibling
    /// instance on another thread), inits its own globals/tables, and does
    /// NOT re-apply data — the memory is already initialised.
    fn shared_memory_init_lines(&self, inner: &mut Vec<String>) -> Result<(), TranspileError> {
        let has_imports = self.layout.has_imports;
        let new_param = if has_imports { "imports: H" } else { "" };
        let data_after_elems = self.data_after_elems();
        let shared_bind = self.binds_for_elems_or_start();
        let new_bind = shared_bind || data_after_elems;
        let (new_open, new_close) = struct_literal_delims(new_bind);
        let mem0 = self
            .parts
            .memories
            .first()
            .ok_or_else(|| TranspileError::unsupported("shared memory missing".into()))?;
        let bytes = page_bytes(mem0.min_pages)?;

        if mem0.imported {
            // The host created the memory and hands it in; `new` still owns the
            // (one-time) data initialisation, `with_memory` never repeats it.
            let params = if has_imports {
                "memory: SharedMemory, imports: H"
            } else {
                "memory: SharedMemory"
            };
            inner.push(format!("pub fn new({params}) -> Self {{"));
        } else {
            inner.push(format!("pub fn new({new_param}) -> Self {{"));
            // Reserve up to the declared maximum (a shared memory must declare
            // one); without it, the wasm32 limit that `new` reserves.
            let ctor = match mem0.max_pages {
                Some(max) => {
                    let max_bytes = page_bytes(max)?;
                    format!("SharedMemory::with_max({bytes}, {max_bytes})")
                }
                None => format!("SharedMemory::new({bytes})"),
            };
            inner.push(format!("    let memory = {ctor};"));
        }
        // Data that must follow the elements waits until the struct is built.
        if !self.active_for(0).is_empty() && !data_after_elems {
            inner.push("    {".to_string());
            inner.push("        let mut __m = memory.bytes();".to_string());
            self.copy_active_data(inner, 0, "__m", "imports", "        ");
            inner.push("    }".to_string());
        }
        self.const_binding_lines(inner)?;
        inner.push(new_open.to_string());
        inner.push("        memory,".to_string());
        self.table_init_lines(inner, self.post_init_elem || self.by_module)?;
        self.push_common_fields(inner)?;
        inner.push(new_close.to_string());
        if new_bind {
            if self.by_module {
                self.push_bound_by_module(inner, true);
            } else {
                self.push_bound_elems(inner);
                if data_after_elems {
                    self.push_bound_shared_data(inner, self.active_for(0));
                }
            }
            self.push_bound_end(inner);
        }
        inner.push("}".to_string());

        let with_param = if has_imports {
            "mem: SharedMemory, imports: H"
        } else {
            "mem: SharedMemory"
        };
        inner.push(String::new());
        inner.push(format!("pub fn with_memory({with_param}) -> Self {{"));
        self.const_binding_lines(inner)?;
        let (shared_open, shared_close) = struct_literal_delims(shared_bind);
        inner.push(shared_open.to_string());
        inner.push("        memory: mem,".to_string());
        self.table_init_lines(inner, self.post_init_elem || self.by_module)?;
        self.push_common_fields(inner)?;
        inner.push(shared_close.to_string());
        if shared_bind {
            if self.by_module {
                self.push_bound_by_module(inner, false);
            } else {
                self.push_bound_elems(inner);
            }
            self.push_bound_end(inner);
        }
        inner.push("}".to_string());

        inner.push(String::new());
        inner.push(
            "pub fn shared_memory(&self) -> SharedMemory { self.memory.clone() }".to_string(),
        );
        Ok(())
    }

    /// Each defined memory's field literal: zero-filled, then each active data
    /// segment for that memory copied in. Memory 0 keeps the `memory` field name
    /// and the exact single-memory rendering; memory `i > 0` is `memory{i}`.
    fn memory_init_lines(&self, inner: &mut Vec<String>) -> Result<(), TranspileError> {
        for (i, m) in self.parts.memories.iter().enumerate() {
            if m.host_lent() {
                continue;
            }
            let field = if i == 0 {
                "memory".to_string()
            } else {
                format!("memory{i}")
            };
            let mem_index = index_u32(i)?;
            let bytes = page_bytes(m.min_pages)?;
            if self.deferred(mem_index) || self.active_for(mem_index).is_empty() {
                inner.push(format!("        {field}: vec![0u8; {bytes}],"));
            } else {
                // Zero the memory, then copy each active data segment into place.
                inner.push(format!("        {field}: {{"));
                inner.push(format!(
                    "            let mut m: Vec<u8> = vec![0u8; {bytes}];"
                ));
                self.copy_active_data(inner, mem_index, "m", "imports", "            ");
                inner.push("            m".to_string());
                inner.push("        },".to_string());
            }
        }
        Ok(())
    }

    /// `Instance::new` for a module without shared memory.
    fn owned_memory_init_lines(&self, inner: &mut Vec<String>) -> Result<(), TranspileError> {
        let new_param = if self.layout.has_imports {
            "imports: H"
        } else {
            ""
        };
        let post_init = self.post_init();
        let (open, close) = struct_literal_delims(post_init);
        inner.push(format!("pub fn new({new_param}) -> Self {{"));
        self.const_binding_lines(inner)?;
        inner.push(open.to_string());
        // Fields are evaluated as written: elements before data, as in the spec.
        self.table_init_lines(inner, self.post_init_elem || self.by_module)?;
        self.memory_init_lines(inner)?;
        self.push_common_fields(inner)?;
        inner.push(close.to_string());
        if post_init {
            // Copy the active element segments, then the data segments, into the
            // host-owned storage. An out-of-bounds write traps here, faithfully
            // reproducing a wasm instantiation trap when a segment does not fit.
            if self.by_module {
                self.push_bound_by_module(inner, true);
            } else {
                self.push_bound_elems(inner);
                for &(d, seg) in &self.active {
                    if self.deferred(seg.mem_index) {
                        self.copy_bound_data(inner, d, seg);
                    }
                }
            }
            self.push_bound_end(inner);
        }
        inner.push("}".to_string());
        Ok(())
    }
}

/// The `Instance::new` constructor (plus `with_memory`/`shared_memory` for a
/// shared module): materialise each memory buffer (copying its active data
/// segments into place), initialise the table (applying active element
/// segments), the globals, the WASI fd table and the retained passive segments,
/// and — for host-owned memory/table — copy the active segments into the host
/// storage after construction. Returns the unindented `impl`-body lines.
pub(super) fn constructor_lines(
    parts: &ModuleParts<'_>,
    ctx: &ModuleCtx<'_>,
    layout: &Layout,
    trimmed: &[Option<TrimmedData<'_>>],
) -> Result<Vec<String>, TranspileError> {
    let plan = CtorPlan::new(parts, ctx, layout, trimmed);
    let mut inner: Vec<String> = Vec::new();
    if ctx.memory.shared {
        plan.shared_memory_init_lines(&mut inner)?;
    } else {
        plan.owned_memory_init_lines(&mut inner)?;
    }
    // Re-point the single WASI preopen away from the process CWD. Guest
    // `path_*`/`fd_readdir` calls then resolve within `root`, which is also the
    // name advertised through `fd_prestat_dir_name`; absolute-path and `..`
    // escapes are still refused. Chained after `new`, e.g.
    // `Instance::new(host).with_preopen_root("/usr/share/zoneinfo")`.
    if layout.wasi_preopen {
        inner.push(String::new());
        inner.push(
            "pub fn with_preopen_root(mut self, root: impl Into<std::path::PathBuf>) -> Self {"
                .to_string(),
        );
        inner.push("    self.wasi_preopen = root.into();".to_string());
        inner.push("    self".to_string());
        inner.push("}".to_string());
    }
    Ok(inner)
}

/// `with_host`: lend the host out of `imports` for one call, handing it the
/// instance, and put it back, also when the call unwinds (a wasm exception thrown
/// through the host, or a trap the embedder catches). A host call reached from
/// inside another one finds no host and panics: a plain Rust panic, not a
/// `Wasm2RsTrap`, so `wasm2rs_catch` re-raises it. The host is boxed so lending it
/// moves a pointer, not the whole `H`.
pub(super) fn with_host_lines() -> Vec<String> {
    [
        "fn with_host<R>(&mut self, f: impl FnOnce(&mut H, &mut Self) -> R) -> R {",
        "    let mut host = self.imports.take().expect(\"re-entrant import call\");",
        "    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut host, self)));",
        "    self.imports = Some(host);",
        "    match result {",
        "        Ok(value) => value,",
        "        Err(payload) => std::panic::resume_unwind(payload),",
        "    }",
        "}",
    ]
    .map(str::to_string)
    .to_vec()
}
