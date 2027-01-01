use wasmparser::{AbstractHeapType, HeapType, PackedIndex, RefType, ValType};

use super::super::helpers::{checked_place, index_expr64, mem_accessor, table_accessor};
use super::super::{
    CompositeKind, Helper, Rt, Val, gc_i31, is_bottom_u32_heap, is_cont_heap, is_gc_table_element,
    table_elem_rust,
};
use crate::TranspileError;

/// How a bulk `*.init` bounds-checks its ranges: Rust's slice panic, no check
/// (`unsafe_memory`, memory.init only), or a typed trap (`typed_traps`) named by
/// its cold function.
#[derive(Clone, Copy)]
pub(super) enum BulkCheck {
    Panic,
    Unchecked,
    Typed(&'static str),
    /// Typed segment source only: the destination is a shared memory's bytes, whose
    /// indexing already raises the typed trap.
    TypedSegment(&'static str),
}

/// The `(n, s, d)` index expressions of a bulk init. The `i32` operands are
/// reinterpreted as unsigned (a bare `as usize` would sign-extend, so a negative
/// operand could overflow `d + n` instead of reaching the bounds check); a
/// 64-bit destination is clamped instead.
fn bulk_init_indices(
    dest: &Val,
    src: &Val,
    len: &Val,
    dest_is64: bool,
) -> (String, String, String) {
    let idx32 = |v: &Val| format!("({}) as u32 as usize", v.code);
    let d = if dest_is64 {
        index_expr64(&dest.code)
    } else {
        idx32(dest)
    };
    (idx32(len), idx32(src), d)
}

impl<'a> super::FuncGen<'a> {
    pub(super) fn is_table64(&self, table: u32) -> bool {
        self.ctx
            .table
            .is64
            .get(table as usize)
            .copied()
            .unwrap_or(false)
    }

    /// The operand `code` as a slot index (`usize`). A 32-bit table's `i32` is
    /// read as unsigned; a 64-bit table's `i64` is converted whole, so an index
    /// above `u32::MAX` stays out of range (a trap) instead of wrapping.
    pub(super) fn table_index_expr(&self, table: u32, code: &str) -> String {
        if self.is_table64(table) {
            format!("usize::try_from(({code}) as u64).unwrap_or(usize::MAX)")
        } else {
            format!("({code}) as u32 as usize")
        }
    }

    /// Like [`Self::table_index_expr`] for an operand of a bulk range
    /// (`table.fill`/`table.copy`): a 64-bit operand is clamped to `isize::MAX`
    /// (no table is that large), so `d + n` of two clamped operands cannot
    /// overflow `usize` and an out-of-range span reaches the bounds check.
    fn table_range_expr(&self, table: u32, code: &str) -> String {
        if self.is_table64(table) {
            index_expr64(code)
        } else {
            self.table_index_expr(table, code)
        }
    }

    /// The place expression `{base}[{index}]` of a table slot or range: Rust's
    /// slice panic by default, or a checked `get`/`get_mut` (per `mutable`)
    /// raising the cold table trap under `typed_traps`.
    pub(super) fn table_place(&mut self, base: &str, index: &str, mutable: bool) -> String {
        match self.typed_table_trap() {
            Some(trap) => {
                let method = if mutable { "get_mut" } else { "get" };
                checked_place(&format!("{base}.{method}({index})"), trap)
            }
            None => format!("{base}[{index}]"),
        }
    }

    /// The wasm value type of a table's indices, sizes and lengths.
    fn table_index_ty(&self, table: u32) -> ValType {
        if self.is_table64(table) {
            ValType::I64
        } else {
            ValType::I32
        }
    }

    /// The declared element type of `table` (a `funcref` when unknown).
    fn table_element(&self, table: u32) -> ValType {
        self.ctx
            .table
            .elements
            .get(table as usize)
            .copied()
            .unwrap_or(ValType::FUNCREF)
    }

    /// Whether `table` holds managed `GcRef` entries rather than `u32` handles.
    fn is_gc_table(&self, table: u32) -> bool {
        is_gc_table_element(self.table_element(table), self.ctx.type_kinds)
    }

    /// The expression storing `value` into an entry of `table`: a managed entry
    /// takes the value by move (cloning a shared one), a `u32` handle by cast.
    fn table_entry_expr(&self, table: u32, value: &Val) -> Result<String, TranspileError> {
        if self.is_gc_table(table) {
            self.move_val(value)
        } else {
            Ok(format!("({}) as u32", value.code))
        }
    }

    pub(super) fn table_copy(
        &mut self,
        dst_table: u32,
        src_table: u32,
    ) -> Result<(), TranspileError> {
        let dst_table = self.require_table_index(dst_table)?;
        let src_table = self.require_table_index(src_table)?;
        let (dest, src, len) = self.pop_bulk_operands()?;
        let any64 = self.is_table64(dst_table) || self.is_table64(src_table);
        let gc = self.is_gc_table(dst_table);
        if dst_table == 0 && src_table == 0 && !any64 && !gc {
            self.used_helpers.insert((Helper::TableCopy, 0));
            self.line(format!(
                "self.table_copy(({}) as u32, ({}) as u32, ({}) as u32);",
                dest.code, src.code, len.code
            ));
            return Ok(());
        }
        // Any other table: inline. Both ranges are bounds-checked before the write
        // (a trap, no partial write). Across tables the source is copied out first
        // (the two accessors each borrow all of `self`); within one table the
        // ranges may overlap, so `copy_within` is used.
        let (_, dst_mut) = table_accessor(dst_table);
        let (src_get, _) = table_accessor(src_table);
        // The length is an `i64` only when both tables are 64-bit.
        let len_expr = if self.is_table64(dst_table) && self.is_table64(src_table) {
            index_expr64(&len.code)
        } else {
            format!("({}) as u32 as usize", len.code)
        };
        let src_expr = self.table_range_expr(src_table, &src.code);
        let dest_expr = self.table_range_expr(dst_table, &dest.code);
        let elem = table_elem_rust(self.table_element(dst_table), self.ctx.type_kinds);
        let body = if dst_table == src_table && !gc {
            match self.typed_table_trap() {
                // `copy_within` panics on its own, so check the two ranges first.
                Some(trap) => format!(
                    "let len = self.{dst_mut}().len(); \
                     if s.checked_add(n).is_none_or(|e| e > len) \
                     || d.checked_add(n).is_none_or(|e| e > len) {{ {trap}(); }} \
                     self.{dst_mut}().copy_within(s..s + n, d);"
                ),
                None => format!("self.{dst_mut}().copy_within(s..s + n, d);"),
            }
        } else {
            // A managed entry is not `Copy`, so it is cloned through the temporary
            // (which also covers overlapping ranges within one table).
            let src_range = self.table_place(&format!("self.{src_get}()"), "s..s + n", false);
            let dst_range = self.table_place(&format!("self.{dst_mut}()"), "d..d + n", true);
            format!(
                "let tmp: Vec<{elem}> = {src_range}.to_vec(); \
                 {dst_range}.clone_from_slice(&tmp);"
            )
        };
        self.line(format!(
            "{{ let n = {len_expr}; let s = {src_expr}; let d = {dest_expr}; {body} }}"
        ));
        Ok(())
    }

    /// `table.get`: push the funcref at the given index. An out-of-bounds index
    /// panics on the slice access (a trap). The value is non-stable because a
    /// later `table.set`/`table.grow` can change it.
    pub(super) fn table_get(&mut self, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        let index = self.pop()?;
        let element = self.table_element(table);
        let (get, _) = table_accessor(table);
        let clone = if is_gc_table_element(element, self.ctx.type_kinds) {
            ".clone()"
        } else {
            ""
        };
        let index_expr = self.table_index_expr(table, &index.code);
        let read = self.table_place(&format!("self.{get}()"), &index_expr, false);
        self.push_trapping(format!("{read}{clone}"), element)
    }

    /// `table.set`: write a funcref at the given index. Out-of-bounds panics (a
    /// trap). Spilled first since it mutates the table.
    pub(super) fn table_set(&mut self, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        self.spill_nonstable()?;
        let value = self.pop()?;
        let index = self.pop()?;
        let (_, get_mut) = table_accessor(table);
        let stored = self.table_entry_expr(table, &value)?;
        let index_expr = self.table_index_expr(table, &index.code);
        let slot = self.table_place(&format!("self.{get_mut}()"), &index_expr, true);
        self.line(format!("{slot} = {stored};"));
        Ok(())
    }

    /// `table.size`: push the current table length. Non-stable because
    /// `table.grow` can change it.
    pub(super) fn table_size(&mut self, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        let (get, _) = table_accessor(table);
        let (ty, rust_ty) = if self.is_table64(table) {
            (ValType::I64, "i64")
        } else {
            (ValType::I32, "i32")
        };
        self.push(Val {
            code: format!("(self.{get}().len() as {rust_ty})"),
            ty,
            stable: false,
            may_trap: false,
        });
        Ok(())
    }

    /// `table.grow`: append `delta` (an unsigned count) copies of the init
    /// funcref and push the old length. A table is indexed by `u32`, so it holds
    /// at most `u32::MAX` entries; per the spec, a delta that would exceed that
    /// (e.g. a "negative" delta, i.e. a huge unsigned count) pushes -1 rather
    /// than attempting an impossible allocation. Spilled first since it mutates
    /// the table.
    pub(super) fn table_grow(&mut self, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        let (get, get_mut) = table_accessor(table);
        self.spill_nonstable()?;
        let delta = self.pop()?;
        let init = self.pop()?;
        let name = self.fresh_temp();
        let ty = self.table_index_ty(table);
        let rust_ty = if self.is_table64(table) { "i64" } else { "i32" };
        // The declared maximum (when any) caps the new length like the `u32::MAX`
        // entry limit does.
        let limit = self
            .ctx
            .table
            .max
            .get(table as usize)
            .copied()
            .flatten()
            .unwrap_or(u32::MAX);
        let init_value = self.table_entry_expr(table, &init)?;
        // A failed allocation reports -1 instead of aborting (an allocator that
        // overcommits can still succeed here and fail later, as for memory).
        // A 64-bit table is still capped at `u32::MAX` entries (an
        // implementation limit), so a larger delta fails with -1.
        self.line(format!(
            "let {name}: {rust_ty} = {{ let n = {}; let old = self.{get}().len(); \
             match old.checked_add(n) {{ \
             Some(len) if len <= {limit}usize => {{ \
             if self.{get_mut}().try_reserve_exact(n).is_err() {{ -1 }} else {{ \
             self.{get_mut}().resize(len, {init_value}); old as {rust_ty} }} }} \
             _ => -1, }} }};",
            self.table_index_expr(table, &delta.code),
        ));
        self.push(Val {
            code: name,
            ty,
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `table.fill`: write the init funcref into `[dest, dest+len)`. The range is
    /// bounds-checked before any write (a trap on overflow, no partial write).
    pub(super) fn table_fill(&mut self, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        let (dest, val, len) = self.pop_bulk_operands()?;
        if table == 0 && !self.is_table64(table) && !self.is_gc_table(table) {
            self.used_helpers.insert((Helper::TableFill, 0));
            self.line(format!(
                "self.table_fill(({}) as u32, ({}) as u32, ({}) as u32);",
                dest.code, val.code, len.code
            ));
            return Ok(());
        }
        let (_, get_mut) = table_accessor(table);
        let value = self.table_entry_expr(table, &val)?;
        let range = self.table_place(&format!("self.{get_mut}()"), "d..d + n", true);
        self.line(format!(
            "{{ let d = {}; let v = {value}; let n = {}; {range}.fill(v); }}",
            self.table_range_expr(table, &dest.code),
            self.table_range_expr(table, &len.code)
        ));
        Ok(())
    }

    /// Whether segment `index` is still retained at run time. An active or
    /// declared segment is dropped at instantiation, so `*.init` reads it as empty
    /// and `*.drop` has nothing left to drop. An index outside the segment section
    /// is an error, not an empty segment.
    fn is_passive(&self, passive: &[bool], index: u32, kind: &str) -> Result<bool, TranspileError> {
        passive.get(index as usize).copied().ok_or_else(|| {
            TranspileError::unsupported(format!("{kind} segment {index} does not exist"))
        })
    }

    /// Require that segment `index` (named by `kind`, e.g. "data") is passive;
    /// the init/drop instructions only reference passive segments here (active
    /// ones are auto-copied then implicitly dropped at instantiation).
    pub(super) fn require_passive(
        &self,
        passive: &[bool],
        index: u32,
        kind: &str,
    ) -> Result<(), TranspileError> {
        if passive.get(index as usize).copied().unwrap_or(false) {
            Ok(())
        } else {
            Err(TranspileError::unsupported(format!(
                "{kind} segment {index} is not passive (init/drop needs a passive segment)"
            )))
        }
    }

    /// Emit a bulk copy of `n` elements from a retained passive segment
    /// (`src_seg`, e.g. `self.data0`) into `dst` (e.g. `self.mem_mut()`). A range
    /// exceeding either side — including a dropped, now-empty segment — panics,
    /// reproducing the wasm trap; the destination is bounds-checked first, so no
    /// partial write occurs. The segment slice is copied into a local first so
    /// that `dst` (which may borrow the whole instance, e.g. `self.mem_mut()` for
    /// imported memory) does not clash with the `&self` segment field borrow.
    pub(super) fn emit_bulk_init(
        &mut self,
        dst: &str,
        src_seg: &str,
        (n, s, d): (String, String, String),
        check: BulkCheck,
    ) {
        let (dst_slice, seg_slice) = match check {
            BulkCheck::Panic => (format!("{dst}[d..d + n]"), "&seg[s..s + n]".to_string()),
            // `unsafe_memory` (memory.init only) drops the slice bounds check on
            // both the destination memory and the segment source, turning an
            // out-of-range copy into undefined behaviour rather than a trap.
            BulkCheck::Unchecked => (
                format!("(*unsafe {{ {dst}.get_unchecked_mut(d..d + n) }})"),
                "unsafe { seg.get_unchecked(s..s + n) }".to_string(),
            ),
            BulkCheck::TypedSegment(trap) => (
                format!("{dst}[d..d + n]"),
                format!("&{}", checked_place("seg.get(s..s + n)", trap)),
            ),
            // `typed_traps`: the destination is checked first, then the segment.
            BulkCheck::Typed(trap) => (
                checked_place(&format!("{dst}.get_mut(d..d + n)"), trap),
                format!("&{}", checked_place("seg.get(s..s + n)", trap)),
            ),
        };
        self.line(format!(
            "{{ let seg = {src_seg}; let n = {n}; let s = {s}; let d = {d}; \
             {dst_slice}.copy_from_slice({seg_slice}); }}"
        ));
    }

    pub(super) fn memory_init(&mut self, data_index: u32, mem: u32) -> Result<(), TranspileError> {
        self.require_memory()?;
        let mem = self.require_memory_index(mem)?;
        let (dest, src, len) = self.pop_bulk_operands()?;
        // `memory.init` copies into the memory named by `mem`; memory 0 keeps the
        // `mem_mut()` accessor, higher memories use their `mem{i}_mut()`. A shared
        // memory has no accessor — it locks its bytes for the whole copy instead.
        let dst = if self.ctx.memory.shared {
            "self.memory.bytes()".to_string()
        } else {
            let (_, dst_get_mut) = mem_accessor(mem);
            format!("self.{dst_get_mut}()")
        };
        // Unchecked memory access is opt-in and not wired through the shared
        // memory's lock, so it applies only to a non-shared memory.
        let unchecked = self.ctx.unsafe_memory && !self.ctx.memory.shared;
        // An active segment is already dropped, so it reads as an empty slice.
        let seg = if self.is_passive(&self.ctx.data_passive, data_index, "data")? {
            format!("self.data{data_index}")
        } else {
            "{ let empty: &[u8] = &[]; empty }".to_string()
        };
        let check = if unchecked {
            BulkCheck::Unchecked
        } else if self.ctx.typed_traps && self.ctx.memory.shared {
            self.used_rt.insert(Rt::TrapMemoryOob);
            BulkCheck::TypedSegment("trap_memory_oob")
        } else {
            self.typed_memory_trap()
                .map_or(BulkCheck::Panic, BulkCheck::Typed)
        };
        let indices = bulk_init_indices(&dest, &src, &len, self.is_memory64(mem));
        self.emit_bulk_init(&dst, &seg, indices, check);
        Ok(())
    }

    pub(super) fn data_drop(&mut self, data_index: u32) -> Result<(), TranspileError> {
        // An active segment is dropped at instantiation, so dropping it again does
        // nothing.
        if self.is_passive(&self.ctx.data_passive, data_index, "data")? {
            self.line(format!("self.data{data_index} = &[];"));
        }
        Ok(())
    }

    /// Whether element segment `elem_index` holds managed references.
    pub(super) fn is_managed_segment(&self, elem_index: u32) -> bool {
        self.ctx.elem_managed.get(elem_index as usize) == Some(&true)
    }

    pub(super) fn table_init(&mut self, elem_index: u32, table: u32) -> Result<(), TranspileError> {
        let table = self.require_table_index(table)?;
        let (dest, src, len) = self.pop_bulk_operands()?;
        let (_, get_mut) = table_accessor(table);
        let passive = self.is_passive(&self.ctx.elem_passive, elem_index, "elem")?;
        let indices = bulk_init_indices(&dest, &src, &len, self.is_table64(table));
        if self.is_gc_table(table) {
            // The segment's `Vec` and the table both borrow `self`, so the items are
            // cloned out first.
            let seg = if passive {
                format!("&self.elem{elem_index}")
            } else {
                "{ let empty: &[GcRef] = &[]; empty }".to_string()
            };
            let seg_range = self.table_place("seg", "s..s + n", false);
            let dst_range = self.table_place(&format!("self.{get_mut}()"), "d..d + n", true);
            let (n, s, d) = indices;
            self.line(format!(
                "{{ let seg = {seg}; let n = {n}; let s = {s}; let d = {d}; \
                 let mut tmp: Vec<GcRef> = {seg_range}.to_vec(); \
                 {dst_range}.swap_with_slice(&mut tmp); }}"
            ));
            return Ok(());
        }
        // An active or declared segment is already dropped: an empty slice.
        let seg = if passive {
            format!("self.elem{elem_index}")
        } else {
            "{ let empty: &[u32] = &[]; empty }".to_string()
        };
        // Table storage is out of scope for unchecked memory access.
        let check = self
            .typed_table_trap()
            .map_or(BulkCheck::Panic, BulkCheck::Typed);
        self.emit_bulk_init(&format!("self.{get_mut}()"), &seg, indices, check);
        Ok(())
    }

    pub(super) fn elem_drop(&mut self, elem_index: u32) -> Result<(), TranspileError> {
        if self.is_passive(&self.ctx.elem_passive, elem_index, "elem")? {
            let empty = if self.is_managed_segment(elem_index) {
                "Vec::new()"
            } else {
                "&[]"
            };
            self.line(format!("self.elem{elem_index} = {empty};"));
        }
        Ok(())
    }

    /// `ref.null t`: push a null reference, dispatching on the heap type. A
    /// struct/array (managed) type yields `GcRef::Null`; a `funcref`/`externref`
    /// yields the `u32::MAX` sentinel.
    pub(super) fn ref_null_dispatch(&mut self, hty: HeapType) -> Result<(), TranspileError> {
        match self.gc_type_index(hty) {
            Some(module_idx) => self.ref_null_gc(module_idx),
            // An abstract GC heap type (`any`/`eq`/`struct`/`array`/`none`) is a
            // managed `GcRef`, so its null is the `GcRef::Null` handle carried
            // with the abstract ref type.
            None if super::super::abstract_is_gc(hty) => {
                self.push(Val {
                    code: "GcRef::Null".to_string(),
                    ty: ValType::Ref(wasmparser::RefType::new(true, hty).ok_or_else(|| {
                        TranspileError::unsupported(
                            "ref.null: cannot form abstract ref type".into(),
                        )
                    })?),
                    stable: true,
                    may_trap: false,
                });
                Ok(())
            }
            None => self.ref_null(hty),
        }
    }

    /// `ref.null t` for a `u32`-backed reference: push the `u32::MAX` sentinel.
    /// Covers the abstract `funcref`/`externref` and a concrete `(ref null $t)`
    /// whose type index names a function or continuation type (both lower to a
    /// `u32` handle).
    pub(super) fn ref_null(&mut self, hty: HeapType) -> Result<(), TranspileError> {
        let ty = match hty {
            HeapType::Abstract {
                ty: AbstractHeapType::Func,
                ..
            } => ValType::FUNCREF,
            HeapType::Abstract {
                ty: AbstractHeapType::Extern,
                ..
            } => ValType::EXTERNREF,
            HeapType::Abstract {
                ty: AbstractHeapType::Exn,
                ..
            } => ValType::EXNREF,
            // The `ok_or_else`s below are unreachable for validated input (`RefType::new`
            // only fails for an out-of-range index); kept instead of `unwrap`.
            // A bottom type holds only null (it lowers like the top type of its
            // hierarchy) and `contref` is a `u32` handle: keep the type as written.
            hty if is_bottom_u32_heap(hty) || is_cont_heap(hty) => {
                ValType::Ref(RefType::new(true, hty).ok_or_else(|| {
                    TranspileError::unsupported("ref.null: reference type".into())
                })?)
            }
            // A concrete funcref/contref type index: form the nullable concrete
            // ref type and carry the `u32::MAX` handle. (Struct/array indices are
            // handled earlier by `ref_null_gc`, so anything reaching here is a
            // `u32`-backed reference.)
            HeapType::Concrete(idx) => {
                let module_idx = idx.as_module_index().ok_or_else(|| {
                    TranspileError::unsupported("ref.null: non-module type index".into())
                })?;
                let packed = PackedIndex::from_module_index(module_idx).ok_or_else(|| {
                    TranspileError::unsupported("ref.null: type index too large".into())
                })?;
                ValType::Ref(RefType::concrete(true, packed))
            }
            _ => {
                return Err(TranspileError::unsupported(format!(
                    "ref.null of unsupported type {hty:?}"
                )));
            }
        };
        self.push(Val {
            code: "u32::MAX".to_string(),
            ty,
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `ref.func f`: push the funcref for function `f` (its full index).
    pub(super) fn ref_func(&mut self, function_index: u32) {
        self.push(Val {
            code: format!("{function_index}u32"),
            ty: ValType::FUNCREF,
            stable: true,
            may_trap: false,
        });
    }

    /// `cont.new $ct`: consume a `funcref` and produce a live continuation
    /// handle of type `(ref $ct)`. The handle is an index into the instance's
    /// `conts` table, allocated by the generated `cont_new` method, which builds
    /// the initial resumable frame for the referenced function. `u32::MAX`
    /// remains the null sentinel, so `ref.is_null` reports a fresh handle as
    /// non-null.
    pub(super) fn cont_new(&mut self, cont_type_index: u32) -> Result<(), TranspileError> {
        let idx = usize::try_from(cont_type_index)
            .map_err(|_| TranspileError::unsupported("cont.new: type index too large".into()))?;
        let Some(&CompositeKind::Cont(func_type)) = self.ctx.type_kinds.get(idx) else {
            return Err(TranspileError::unsupported(format!(
                "cont.new: type index {cont_type_index} is not a continuation type"
            )));
        };
        let method = if self.ctx.cont.dynamic_types.is_empty() {
            "cont_new".to_string()
        } else {
            format!("cont_new_t{func_type}")
        };
        let func = self.pop()?;
        // The call below runs `func` here, so earlier trapping operands go first.
        self.freeze_trapping()?;
        let packed = PackedIndex::from_module_index(cont_type_index)
            .ok_or_else(|| TranspileError::unsupported("cont.new: type index too large".into()))?;
        let tmp = self.fresh_temp();
        self.line(format!(
            "let {tmp}: u32 = self.{method}(({}) as u32);",
            func.code
        ));
        self.push(Val {
            code: tmp,
            ty: ValType::Ref(RefType::concrete(false, packed)),
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `cont.bind $before $after`: partially apply a continuation's leading
    /// parameters. The `(ref $before)` continuation on top of the stack sits above
    /// the arguments to bind (`$before`'s leading parameters, the ones `$after`
    /// drops); pop them, `i64`-encode them, append them to the continuation's
    /// `bound` prefix, and push a new handle typed as `(ref $after)`; the source one is
    /// consumed. The next `resume` delivers the prefix ahead of its own arguments.
    pub(super) fn cont_bind(
        &mut self,
        before_index: u32,
        after_index: u32,
    ) -> Result<(), TranspileError> {
        let before =
            super::cont::cont_param_types(self.ctx.type_kinds, self.ctx.types, before_index)?;
        let after =
            super::cont::cont_param_types(self.ctx.type_kinds, self.ctx.types, after_index)?;
        // `$after` keeps a suffix of `$before`'s parameters; the bound arguments
        // are the leading ones it drops.
        let bound = before.len().checked_sub(after.len()).ok_or_else(|| {
            TranspileError::unsupported(
                "cont.bind: result continuation has more parameters than the source".into(),
            )
        })?;
        if before[bound..] != after[..] {
            return Err(TranspileError::unsupported(
                "cont.bind: result parameters are not a suffix of the source parameters".into(),
            ));
        }
        let after_packed = PackedIndex::from_module_index(after_index)
            .ok_or_else(|| TranspileError::unsupported("cont.bind: type index too large".into()))?;

        let handle = self.pop()?;
        let handle_var = self.fresh_temp();
        self.line(format!("let {handle_var}: u32 = {};", handle.code));

        let bound_tys = &before[..bound];
        let mut args = Vec::with_capacity(bound);
        for _ in bound_tys {
            args.push(self.pop()?);
        }
        args.reverse();
        let mut encoded = Vec::with_capacity(bound);
        for (arg, ty) in args.iter().zip(bound_tys) {
            encoded.push(super::cont::encode_to_i64(&arg.code, *ty)?);
        }

        let result = self.fresh_temp();
        self.line(format!(
            "let {result}: u32 = self.cont_bind({handle_var}, &[{}]);",
            encoded.join(", ")
        ));
        self.push(Val {
            code: result,
            ty: ValType::Ref(RefType::concrete(false, after_packed)),
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `ref.is_null`: pop a reference and push 1 if it is null, else 0. A managed
    /// `GcRef` compares against `GcRef::Null`; a `u32` funcref/externref compares
    /// against the `u32::MAX` sentinel.
    pub(super) fn ref_is_null(&mut self) -> Result<(), TranspileError> {
        let r = self.pop()?;
        let is_gc = super::super::rust_type(r.ty, self.ctx.type_kinds)? == "GcRef";
        let code = if is_gc {
            format!("(matches!({}, GcRef::Null) as i32)", r.code)
        } else {
            format!("i32::from({} == u32::MAX)", r.code)
        };
        self.push_combined(code, ValType::I32, &[&r])
    }

    /// The non-null `(ref i31)` value type carried by an `i31ref` on the operand
    /// stack. The payload lives in the `GcRef::I31` variant so an i31 unifies with
    /// the managed `any`/`eq` hierarchy.
    fn i31_ref_ty() -> Result<ValType, TranspileError> {
        let rt = RefType::new(
            false,
            HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::I31,
            },
        )
        .ok_or_else(|| TranspileError::unsupported("cannot form i31 ref type".into()))?;
        Ok(ValType::Ref(rt))
    }

    /// `ref.i31`: narrow an `i32` to a 31-bit payload by masking off the top bit
    /// and box it as a `GcRef::I31` handle, so it can be stored in an `anyref`.
    /// Pure in its operand, so it keeps the operand's stability.
    pub(super) fn ref_i31(&mut self) -> Result<(), TranspileError> {
        let v = self.pop()?;
        self.push_combined(gc_i31(&v.code), Self::i31_ref_ty()?, &[&v])
    }

    /// Emit an `i31.get_{s,u}`: read the `GcRef::I31` payload through
    /// `payload_expr` (in which `__v` is the raw i32 payload), trapping on a null
    /// handle. The trap makes it non-droppable and unstable: it must still run
    /// when the result is discarded, and not be reordered past a later side effect.
    fn i31_get(&mut self, payload_expr: &str) -> Result<(), TranspileError> {
        let r = self.pop()?;
        let fail = self.trap_or_panic(Rt::TrapNullReference, "i31.get on null");
        self.push_trapping(
            format!(
                "(match ({}) {{ GcRef::I31(__v) => {payload_expr}, \
                 _ => {fail} }})",
                r.code
            ),
            ValType::I32,
        )
    }

    /// `i31.get_u`: read an `i31ref` payload zero-extended. The payload already
    /// has its top bit clear, so masking is harmless. A null handle traps.
    pub(super) fn i31_get_u(&mut self) -> Result<(), TranspileError> {
        self.i31_get("(__v) & 0x7FFF_FFFFi32")
    }

    /// `i31.get_s`: read an `i31ref` payload sign-extended from bit 30. Shifting
    /// left by one lands bit 30 in the sign position, then an arithmetic right
    /// shift replicates it back down. A null handle traps.
    pub(super) fn i31_get_s(&mut self) -> Result<(), TranspileError> {
        self.i31_get("((__v) << 1) >> 1")
    }
}
