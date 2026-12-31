//! GC phase 4b: heap-allocated `struct` and `array` object operators.
//!
//! Every managed object is a `GcRef::Obj { ty, slots }` whose `slots` is an
//! `Rc<RefCell<Vec<GcSlot>>>` (see the module-scope `GCREF_DEF`): a struct's slots are its fields in declaration
//! order, an array's slots are its elements. `struct.new`/`array.new` allocate;
//! the `get`/`set`/`len` operators dereference (trapping on a null handle via
//! `GcRef::obj()`), reading or writing a slot by index. Packed (`i8`/`i16`)
//! fields store their masked low bits in a `GcSlot::I32` and sign/zero-extend on
//! `*.get_s`/`*.get_u`.

use wasmparser::{AbstractHeapType, HeapType, PackedIndex, RefType, StorageType, ValType};

use super::super::{CompositeKind, FieldInfo, Rt, Val, is_bottom_u32_heap, is_exn_hierarchy};
use crate::TranspileError;

/// Which slot variant backs a storage type, and how to wrap/unwrap it.
pub(crate) enum SlotShape {
    /// A packed field (`i8`/`i16`): stored masked in a `GcSlot::I32`. Carries the
    /// low-bit mask and the extension shift amount for signed reads.
    Packed { mask: u32, shift: u32 },
    /// A `funcref`/`externref` field (represented as a `u32`), stored in a
    /// `GcSlot::Func`. Carries the field's ref value type so a read yields it.
    Func(ValType),
    /// A full value type stored in its matching slot variant.
    Val(ValType),
}

impl SlotShape {
    pub(crate) fn of(
        storage: StorageType,
        kinds: &[CompositeKind],
    ) -> Result<Self, TranspileError> {
        Ok(match storage {
            StorageType::I8 => SlotShape::Packed {
                mask: 0xFF,
                shift: 24,
            },
            StorageType::I16 => SlotShape::Packed {
                mask: 0xFFFF,
                shift: 16,
            },
            // A funcref/externref (abstract or a concrete function-type index)
            // lowers to a `u32`, so it needs the `GcSlot::Func` slot rather than
            // the `GcSlot::Ref` (`GcRef`) one used by managed struct/array refs.
            StorageType::Val(ty) if super::super::is_u32_ref(ty, kinds)? => SlotShape::Func(ty),
            StorageType::Val(ty) => SlotShape::Val(ty),
        })
    }

    /// The `GcSlot` variant name for a full value type.
    fn val_variant(ty: ValType) -> &'static str {
        match ty {
            ValType::I32 => "I32",
            ValType::I64 => "I64",
            ValType::F32 => "F32",
            ValType::F64 => "F64",
            ValType::V128 => "V128",
            ValType::Ref(_) => "Ref",
        }
    }

    /// The Rust expression constructing the slot holding `value`.
    ///
    /// A managed reference lowers to the non-`Copy` `GcRef`, so storing it into
    /// a slot `.clone()`s the handle (a cheap `Rc` bump): the operand may be a
    /// local place (`l{i}`) that is read again after this store, and moving it
    /// into the slot would leave that later read use-after-move. Scalars and
    /// `u32` `Func` handles are `Copy`, so they store as-is.
    pub(crate) fn wrap(&self, value: &str) -> Result<String, TranspileError> {
        Ok(match self {
            SlotShape::Packed { mask, .. } => format!("GcSlot::I32(({value}) & {mask:#X})"),
            SlotShape::Func(_) => format!("GcSlot::Func({value})"),
            SlotShape::Val(ValType::Ref(_)) => format!("GcSlot::Ref(({value}).clone())"),
            SlotShape::Val(ValType::V128) => format!("GcSlot::V128(Box::new({value}))"),
            SlotShape::Val(ty) => format!("GcSlot::{}({value})", Self::val_variant(*ty)),
        })
    }

    /// A `match &slot { <arm> }` reading the slot back as its unpacked value.
    /// `slot` is the borrowed slot expression. Returns `(read_expr, result_ty)`
    /// where the read has not yet been sign/zero-extended for a packed field.
    fn read(&self, slot: &str) -> Result<(String, ValType), TranspileError> {
        Ok(match self {
            SlotShape::Packed { .. } => (
                format!("match {slot} {{ GcSlot::I32(v) => *v, _ => unreachable!() }}"),
                ValType::I32,
            ),
            SlotShape::Func(ty) => (
                format!("match {slot} {{ GcSlot::Func(v) => *v, _ => unreachable!() }}"),
                *ty,
            ),
            SlotShape::Val(ValType::Ref(_)) => {
                let ty = self.result_ty();
                (
                    format!("match {slot} {{ GcSlot::Ref(v) => v.clone(), _ => unreachable!() }}"),
                    ty,
                )
            }
            SlotShape::Val(ValType::V128) => (
                format!("match {slot} {{ GcSlot::V128(v) => **v, _ => unreachable!() }}"),
                ValType::V128,
            ),
            SlotShape::Val(ty) => (
                format!(
                    "match {slot} {{ GcSlot::{}(v) => *v, _ => unreachable!() }}",
                    Self::val_variant(*ty)
                ),
                *ty,
            ),
        })
    }

    /// For `array.new_data`/`array.init_data`: the element's byte width and the
    /// `GcSlot` expression reading one little-endian element from slice `seg` at
    /// byte index `base`. A reference element type has no in-memory byte encoding,
    /// so it is rejected (that is what `*.new_elem`/`*.init_elem` are for).
    fn read_le_bytes(&self, seg: &str, base: &str) -> Result<(usize, String), TranspileError> {
        let le = |n: usize| {
            (0..n)
                .map(|k| format!("{seg}[{base} + {k}]"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        Ok(match self {
            SlotShape::Packed { mask: 0xFF, .. } => {
                (1, format!("GcSlot::I32(({seg}[{base}] as i32) & 0xFF)"))
            }
            SlotShape::Packed { mask: 0xFFFF, .. } => (
                2,
                format!(
                    "GcSlot::I32((u16::from_le_bytes([{}]) as i32) & 0xFFFF)",
                    le(2)
                ),
            ),
            SlotShape::Packed { .. } => {
                return Err(TranspileError::unsupported(
                    "array.new_data with an unexpected packed element".into(),
                ));
            }
            SlotShape::Val(ValType::I32) => {
                (4, format!("GcSlot::I32(i32::from_le_bytes([{}]))", le(4)))
            }
            SlotShape::Val(ValType::I64) => {
                (8, format!("GcSlot::I64(i64::from_le_bytes([{}]))", le(8)))
            }
            SlotShape::Val(ValType::F32) => {
                (4, format!("GcSlot::F32(f32::from_le_bytes([{}]))", le(4)))
            }
            SlotShape::Val(ValType::F64) => {
                (8, format!("GcSlot::F64(f64::from_le_bytes([{}]))", le(8)))
            }
            SlotShape::Val(ValType::V128) => (
                16,
                format!("GcSlot::V128(Box::new(u128::from_le_bytes([{}])))", le(16)),
            ),
            SlotShape::Func(_) | SlotShape::Val(ValType::Ref(_)) => {
                return Err(TranspileError::unsupported(
                    "array.new_data/init_data with a reference element type".into(),
                ));
            }
        })
    }

    /// The value type the plain (`.get`, no packed extension) read yields.
    fn result_ty(&self) -> ValType {
        match self {
            SlotShape::Packed { .. } => ValType::I32,
            SlotShape::Func(ty) | SlotShape::Val(ty) => *ty,
        }
    }

    /// The Rust expression for the default `GcSlot` of this storage type: the
    /// zero of a numeric (packed fields default to `GcSlot::I32(0)`), the null
    /// (`u32::MAX`) funcref/externref for a `Func` slot, and the managed null
    /// handle for a GC reference.
    pub(crate) fn default_slot(&self) -> Result<&'static str, TranspileError> {
        Ok(match self {
            SlotShape::Packed { .. } => "GcSlot::I32(0)",
            SlotShape::Func(_) => "GcSlot::Func(u32::MAX)",
            SlotShape::Val(ValType::I32) => "GcSlot::I32(0)",
            SlotShape::Val(ValType::I64) => "GcSlot::I64(0)",
            SlotShape::Val(ValType::F32) => "GcSlot::F32(0.0)",
            SlotShape::Val(ValType::F64) => "GcSlot::F64(0.0)",
            SlotShape::Val(ValType::V128) => "GcSlot::V128(Box::new(0))",
            SlotShape::Val(ValType::Ref(_)) => "GcSlot::Ref(GcRef::Null)",
        })
    }
}

impl super::FuncGen<'_> {
    /// Resolve a struct type index to its field list, erroring if the index is
    /// not a struct type.
    fn struct_fields(&self, type_index: u32) -> Result<&[FieldInfo], TranspileError> {
        match self.ctx.type_kinds.get(type_index as usize) {
            Some(CompositeKind::Struct(fields)) => Ok(fields),
            _ => Err(TranspileError::unsupported(format!(
                "type {type_index} is not a struct"
            ))),
        }
    }

    /// Resolve an array type index to its element field, erroring otherwise.
    fn array_element(&self, type_index: u32) -> Result<&FieldInfo, TranspileError> {
        match self.ctx.type_kinds.get(type_index as usize) {
            Some(CompositeKind::Array(elem)) => Ok(elem),
            _ => Err(TranspileError::unsupported(format!(
                "type {type_index} is not an array"
            ))),
        }
    }

    /// The [`SlotShape`] backing array type `type_index`'s element.
    fn array_element_shape(&self, type_index: u32) -> Result<SlotShape, TranspileError> {
        SlotShape::of(self.array_element(type_index)?.storage, self.ctx.type_kinds)
    }

    /// The [`SlotShape`] backing field `field_index` of struct type `type_index`.
    fn struct_field_shape(
        &self,
        type_index: u32,
        field_index: u32,
    ) -> Result<SlotShape, TranspileError> {
        let field = self
            .struct_fields(type_index)?
            .get(field_index as usize)
            .ok_or_else(|| {
                TranspileError::unsupported(format!("struct field {field_index} out of range"))
            })?;
        SlotShape::of(field.storage, self.ctx.type_kinds)
    }

    /// The module type index of a concrete struct/array heap type, or `None` for
    /// a funcref/externref/abstract or otherwise non-managed heap type.
    pub(super) fn gc_type_index(&self, hty: wasmparser::HeapType) -> Option<u32> {
        let wasmparser::HeapType::Concrete(idx) = hty else {
            return None;
        };
        let module_idx = idx.as_module_index()?;
        match self.ctx.type_kinds.get(module_idx as usize) {
            Some(CompositeKind::Struct(_) | CompositeKind::Array(_)) => Some(module_idx),
            _ => None,
        }
    }

    /// The value type of a non-null concrete reference to type index `ti`,
    /// lowering to `GcRef` for a struct/array type.
    fn concrete_ref_ty(type_index: u32) -> Result<ValType, TranspileError> {
        let idx = PackedIndex::from_module_index(type_index)
            .ok_or_else(|| TranspileError::unsupported("type index too large".into()))?;
        Ok(ValType::Ref(wasmparser::RefType::concrete(false, idx)))
    }

    /// `struct.new $t`: pop the N fields (last field on top) and allocate an
    /// object whose slots hold them in declaration order.
    pub(super) fn struct_new(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let shapes = self
            .struct_fields(type_index)?
            .iter()
            .map(|f| SlotShape::of(f.storage, self.ctx.type_kinds))
            .collect::<Result<Vec<_>, _>>()?;
        // Freeze anything below the fields, then pop the fields (top is last).
        self.freeze_survivors(shapes.len())?;
        let mut slots = vec![String::new(); shapes.len()];
        for (i, shape) in shapes.iter().enumerate().rev() {
            let v = self.pop()?;
            slots[i] = shape.wrap(&v.code)?;
        }
        let obj = gc_obj(type_index, &format!("vec![{}]", slots.join(", ")));
        // An allocation is not re-evaluatable, so bind it to a stable temp.
        self.materialize(obj, Self::concrete_ref_ty(type_index)?)
    }

    /// `struct.get{,_s,_u} $t f`: pop the ref and read field `f`. `ext` selects
    /// the packed extension (`None` for a full read, `Some(true)` sign-, `Some
    /// (false)` zero-extend). A null ref traps via `GcRef::obj()`.
    pub(super) fn struct_get(
        &mut self,
        type_index: u32,
        field_index: u32,
        ext: Option<bool>,
    ) -> Result<(), TranspileError> {
        let shape = self.struct_field_shape(type_index, field_index)?;
        let r = self.pop()?;
        let (read, ty) = shape.read(&format!("&__b[{field_index}]"))?;
        let (bind_r, obj) = bind_obj(&r.code);
        let inner = format!("{{ {bind_r} {obj} let __b = __o.borrow(); {read} }}");
        let (code, ty) = extend_packed(&shape, inner, ty, ext);
        // The read dereferences a managed object; bind it to a stable temp.
        self.materialize(code, ty)
    }

    /// `struct.set $t f`: pop the value then the ref and store into field `f`.
    pub(super) fn struct_set(
        &mut self,
        type_index: u32,
        field_index: u32,
    ) -> Result<(), TranspileError> {
        let shape = self.struct_field_shape(type_index, field_index)?;
        self.freeze_survivors(2)?;
        let value = self.pop()?;
        let r = self.pop()?;
        let slot = shape.wrap(&value.code)?;
        // The value is evaluated before the null check of the ref.
        let (bind_r, obj) = bind_obj(&r.code);
        self.line(format!(
            "{{ {bind_r} let __v = {slot}; {obj} __o.borrow_mut()[{field_index}] = __v; }}"
        ));
        Ok(())
    }

    /// `array.new $t`: pop `size` (top) then the init value and allocate an array
    /// of `size` copies of the init value. `init` is evaluated before `size`.
    pub(super) fn array_new(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        self.freeze_survivors(2)?;
        let size = self.pop()?;
        let init = self.pop()?;
        let slot = shape.wrap(&init.code)?;
        let code = gc_array_of(type_index, &slot, &size.code);
        self.materialize(code, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.get{,_s,_u} $t`: pop `index` (top) then the ref and read the
    /// element. A null ref or an out-of-bounds index traps.
    pub(super) fn array_get(
        &mut self,
        type_index: u32,
        ext: Option<bool>,
    ) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        self.freeze_survivors(2)?;
        let index = self.pop()?;
        let r = self.pop()?;
        let slot = match self.typed_trap(Rt::TrapArrayOob) {
            Some(trap) => format!("__b.get((__i) as usize).unwrap_or_else(|| {trap}())"),
            None => "&__b[(__i) as usize]".to_string(),
        };
        let (read, ty) = shape.read(&slot)?;
        let (bind_r, obj) = bind_obj(&r.code);
        let inner = format!(
            "{{ {bind_r} let __i = {}; {obj} let __b = __o.borrow(); {read} }}",
            index.code
        );
        let (code, ty) = extend_packed(&shape, inner, ty, ext);
        self.materialize(code, ty)
    }

    /// `array.set $t`: pop `value` (top), then `index`, then the ref.
    pub(super) fn array_set(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        self.freeze_survivors(3)?;
        let value = self.pop()?;
        let index = self.pop()?;
        let r = self.pop()?;
        let slot = shape.wrap(&value.code)?;
        let (bind_r, obj) = bind_obj(&r.code);
        // The operands are bound before `borrow_mut()` since they may read the
        // same array (as in `array.get`), and before the null check of the ref.
        let place = match self.typed_trap(Rt::TrapArrayOob) {
            Some(trap) => format!("*__o.borrow_mut().get_mut(__i).unwrap_or_else(|| {trap}())"),
            None => "__o.borrow_mut()[__i]".to_string(),
        };
        self.line(format!(
            "{{ {bind_r} let __i = ({}) as usize; let __v = {slot}; {obj} {place} = __v; }}",
            index.code
        ));
        Ok(())
    }

    /// `array.len`: pop the ref and push the element count as an `i32`.
    pub(super) fn array_len(&mut self) -> Result<(), TranspileError> {
        let r = self.pop()?;
        self.push_trapping(
            format!("(({}).obj().borrow().len() as i32)", r.code),
            ValType::I32,
        )
    }

    /// `struct.new_default $t`: allocate an object whose slots are each field's
    /// default value (0 for numerics, a null handle for a GC-ref field).
    pub(super) fn struct_new_default(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let defaults = self
            .struct_fields(type_index)?
            .iter()
            .map(|f| SlotShape::of(f.storage, self.ctx.type_kinds).and_then(|s| s.default_slot()))
            .collect::<Result<Vec<_>, _>>()?;
        let obj = gc_obj(type_index, &format!("vec![{}]", defaults.join(", ")));
        // An allocation is not re-evaluatable, so bind it to a stable temp.
        self.materialize(obj, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.new_default $t`: pop `size` (top) and allocate an array of `size`
    /// default (0 / null) elements.
    pub(super) fn array_new_default(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let default = self.array_element_shape(type_index)?.default_slot()?;
        let size = self.pop()?;
        let code = gc_array_default(type_index, default, &size.code);
        self.materialize(code, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.new_fixed $t N`: pop the `N` elements (last on top) and allocate an
    /// array holding them in element order.
    pub(super) fn array_new_fixed(
        &mut self,
        type_index: u32,
        array_size: u32,
    ) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        let n = array_size as usize;
        // Freeze anything below the elements, then pop them (top is last).
        self.freeze_survivors(n)?;
        let mut slots = vec![String::new(); n];
        for i in (0..n).rev() {
            let v = self.pop()?;
            slots[i] = shape.wrap(&v.code)?;
        }
        let obj = gc_obj(type_index, &format!("vec![{}]", slots.join(", ")));
        self.materialize(obj, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.fill $t`: operand stack `[arrayref, offset, value, size]` (`size`
    /// on top). Write `size` copies of `value` into the array starting at
    /// `offset`. An out-of-range write traps.
    pub(super) fn array_fill(&mut self, type_index: u32) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        self.freeze_survivors(4)?;
        let size = self.pop()?;
        let value = self.pop()?;
        let offset = self.pop()?;
        let r = self.pop()?;
        let slot = shape.wrap(&value.code)?;
        let (bind_r, obj) = bind_obj(&r.code);
        let arr = self.typed_trap(Rt::TrapArrayOob);
        self.line(format!(
            "{{ {bind_r} \
             let __off = ({}) as u32 as usize; let __v = {slot}; let __n = ({}) as u32 as usize; \
             {obj} let mut __b = __o.borrow_mut(); \
             let __end = {}; \
             for __e in &mut __b[__off..__end] {{ *__e = __v.clone(); }} }}",
            offset.code,
            size.code,
            range_end("__off", "__n", "__b.len()", arr)
        ));
        Ok(())
    }

    /// `array.copy $t_dst $t_src`: operand stack
    /// `[destref, dest_offset, srcref, src_offset, size]` (`size` on top). Copy
    /// `size` elements from the source range to the destination range. All operands
    /// are evaluated in wasm push order, then both refs are null-checked before
    /// either range; they are bound before any borrow since they may read the
    /// arrays. The source range is snapshotted before the destination is borrowed
    /// mutably so a self-copy (both handles backed by the same `Rc`) neither
    /// double-borrows nor corrupts on overlap. Out-of-range indexing traps.
    pub(super) fn array_copy(&mut self, type_index_dst: u32) -> Result<(), TranspileError> {
        // Validate the destination element type is representable; the whole
        // `GcSlot`s are copied, so no per-element rewrap is needed.
        self.array_element_shape(type_index_dst)?;
        self.freeze_survivors(5)?;
        let size = self.pop()?;
        let src_offset = self.pop()?;
        let srcref = self.pop()?;
        let dest_offset = self.pop()?;
        let destref = self.pop()?;
        let arr = self.typed_trap(Rt::TrapArrayOob);
        self.line(format!(
            "{{ let __dg = &({}); let __di = ({}) as u32 as usize; \
             let __sg = &({}); let __si = ({}) as u32 as usize; let __n = ({}) as u32 as usize; \
             let __do = __dg.obj(); let __so = __sg.obj(); \
             let __sb = __so.borrow(); \
             let __send = {}; \
             let __seg: Vec<GcSlot> = __sb[__si..__send].to_vec(); drop(__sb); \
             let mut __db = __do.borrow_mut(); \
             let __dend = {}; \
             __db[__di..__dend].clone_from_slice(&__seg); }}",
            destref.code,
            dest_offset.code,
            srcref.code,
            src_offset.code,
            size.code,
            range_end("__si", "__n", "__sb.len()", arr),
            range_end("__di", "__n", "__db.len()", arr)
        ));
        Ok(())
    }

    /// `array.new_data $t $d`: operand stack `[offset, size]` (`size` on top).
    /// Read `size` little-endian numeric elements from passive data segment `$d`,
    /// starting at byte `offset`, into a fresh array. An out-of-range read of the
    /// (retained, so drop-aware) segment traps.
    pub(super) fn array_new_data(
        &mut self,
        type_index: u32,
        data_index: u32,
    ) -> Result<(), TranspileError> {
        self.require_passive(&self.ctx.data_passive, data_index, "data")?;
        let shape = self.array_element_shape(type_index)?;
        let (esize, slot) = shape.read_le_bytes("__seg", "__base")?;
        self.freeze_survivors(2)?;
        let size = self.pop()?;
        let offset = self.pop()?;
        let seg = self.typed_trap(Rt::TrapMemoryOob);
        let code = format!(
            "{{ let __seg = self.data{data_index}; \
             let __off = ({}) as u32 as usize; let __n = ({}) as u32 as usize; \
             let __bytes = __n.checked_mul({esize}).unwrap_or(usize::MAX); \
             {} \
             let mut __v: Vec<GcSlot> = Vec::with_capacity(__n); \
             for __k in 0..__n {{ let __base = __off + __k * {esize}; __v.push({slot}); }} \
             GcRef::Obj {{ ty: {type_index}u32, \
             slots: std::rc::Rc::new(std::cell::RefCell::new(__v)) }} }}",
            offset.code,
            size.code,
            range_check("__off", "__bytes", "__seg.len()", seg)
        );
        self.materialize(code, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.init_data $t $d`: operand stack `[arrayref, dest, src, size]`
    /// (`size` on top). Copy `size` elements from passive data segment `$d` (from
    /// byte `src`) into the array starting at element `dest`. Out-of-range
    /// indexing on either side traps.
    pub(super) fn array_init_data(
        &mut self,
        type_index: u32,
        data_index: u32,
    ) -> Result<(), TranspileError> {
        self.require_passive(&self.ctx.data_passive, data_index, "data")?;
        let shape = self.array_element_shape(type_index)?;
        let (esize, slot) = shape.read_le_bytes("__seg", "__base")?;
        self.freeze_survivors(4)?;
        let size = self.pop()?;
        let src = self.pop()?;
        let dest = self.pop()?;
        let r = self.pop()?;
        let (bind_r, obj) = bind_obj(&r.code);
        let arr = self.typed_trap(Rt::TrapArrayOob);
        let seg = self.typed_trap(Rt::TrapMemoryOob);
        self.line(format!(
            "{{ {bind_r} \
             let __seg = self.data{data_index}; \
             let __d = ({}) as u32 as usize; let __s = ({}) as u32 as usize; \
             let __n = ({}) as u32 as usize; \
             {obj} let mut __b = __o.borrow_mut(); \
             let __bytes = __n.checked_mul({esize}).unwrap_or(usize::MAX); \
             {} {} \
             for __k in 0..__n {{ let __base = __s + __k * {esize}; __b[__d + __k] = {slot}; }} }}",
            dest.code,
            src.code,
            size.code,
            range_check("__d", "__n", "__b.len()", arr),
            range_check("__s", "__bytes", "__seg.len()", seg)
        ));
        Ok(())
    }

    /// `array.new_elem $t $e`: operand stack `[offset, size]` (`size` on top).
    /// Read `size` funcrefs from passive element segment `$e`, starting at index
    /// `offset`, into a fresh array. The array element type must be a funcref
    /// (`GcSlot::Func`). An out-of-range read traps.
    pub(super) fn array_new_elem(
        &mut self,
        type_index: u32,
        elem_index: u32,
    ) -> Result<(), TranspileError> {
        self.require_passive(&self.ctx.elem_passive, elem_index, "elem")?;
        self.require_func_element(type_index, "array.new_elem")?;
        self.freeze_survivors(2)?;
        let size = self.pop()?;
        let offset = self.pop()?;
        let seg = self.typed_trap(Rt::TrapTableOob);
        let code = format!(
            "{{ let __seg = self.elem{elem_index}; \
             let __off = ({}) as u32 as usize; let __n = ({}) as u32 as usize; \
             {} \
             let mut __v: Vec<GcSlot> = Vec::with_capacity(__n); \
             for __k in 0..__n {{ __v.push(GcSlot::Func(__seg[__off + __k])); }} \
             GcRef::Obj {{ ty: {type_index}u32, \
             slots: std::rc::Rc::new(std::cell::RefCell::new(__v)) }} }}",
            offset.code,
            size.code,
            range_check("__off", "__n", "__seg.len()", seg)
        );
        self.materialize(code, Self::concrete_ref_ty(type_index)?)
    }

    /// `array.init_elem $t $e`: operand stack `[arrayref, dest, src, size]`
    /// (`size` on top). Copy `size` funcrefs from passive element segment `$e`
    /// (from index `src`) into the array starting at element `dest`. The array
    /// element type must be a funcref. Out-of-range indexing traps.
    pub(super) fn array_init_elem(
        &mut self,
        type_index: u32,
        elem_index: u32,
    ) -> Result<(), TranspileError> {
        self.require_passive(&self.ctx.elem_passive, elem_index, "elem")?;
        self.require_func_element(type_index, "array.init_elem")?;
        self.freeze_survivors(4)?;
        let size = self.pop()?;
        let src = self.pop()?;
        let dest = self.pop()?;
        let r = self.pop()?;
        let (bind_r, obj) = bind_obj(&r.code);
        let arr = self.typed_trap(Rt::TrapArrayOob);
        let seg = self.typed_trap(Rt::TrapTableOob);
        self.line(format!(
            "{{ {bind_r} \
             let __seg = self.elem{elem_index}; \
             let __d = ({}) as u32 as usize; let __s = ({}) as u32 as usize; \
             let __n = ({}) as u32 as usize; \
             {obj} let mut __b = __o.borrow_mut(); \
             {} {} \
             for __k in 0..__n {{ __b[__d + __k] = GcSlot::Func(__seg[__s + __k]); }} }}",
            dest.code,
            src.code,
            size.code,
            range_check("__d", "__n", "__b.len()", arr),
            range_check("__s", "__n", "__seg.len()", seg)
        ));
        Ok(())
    }

    /// Require array type `type_index`'s element to be a funcref/externref
    /// (`GcSlot::Func`-backed), the only element an element segment can fill.
    fn require_func_element(&self, type_index: u32, op: &str) -> Result<(), TranspileError> {
        let shape = self.array_element_shape(type_index)?;
        if matches!(shape, SlotShape::Func(_)) {
            Ok(())
        } else {
            Err(TranspileError::unsupported(format!(
                "{op} needs a funcref array element type"
            )))
        }
    }

    /// The `matches!(<ty_expr>, d0 | d1 | ...)` membership test deciding whether
    /// a runtime concrete type id (`ty_expr`) is a subtype of the static target
    /// `T` — i.e. is in `T`'s descendant set. An empty set yields `false` (no
    /// concrete type can match), avoiding an empty `matches!` pattern.
    fn subtype_member(&self, ty_expr: &str, target: u32) -> String {
        let desc = self.ctx.concrete_descendants(target);
        if desc.is_empty() {
            return "false".to_string();
        }
        let arms = desc
            .iter()
            .map(|d| format!("{d}u32"))
            .collect::<Vec<_>>()
            .join(" | ");
        format!("matches!({ty_expr}, {arms})")
    }

    /// A `matches!(*ty, ...)` over the runtime type id of a `GcRef::Obj`, true
    /// when that id names a struct type (`want_struct`) or an array type. Backs
    /// the abstract `struct`/`array` heap-type checks. An empty set yields
    /// `"false"` to avoid an empty pattern.
    fn abstract_obj_member(&self, want_struct: bool) -> Result<String, TranspileError> {
        let mut arms = Vec::new();
        for (i, kind) in self.ctx.type_kinds.iter().enumerate() {
            let hit = match kind {
                CompositeKind::Struct(_) => want_struct,
                CompositeKind::Array(_) => !want_struct,
                // Function and continuation types are never `GcRef::Obj`.
                CompositeKind::Func | CompositeKind::Cont(_) => false,
            };
            if hit {
                arms.push(format!("{}u32", super::super::index_u32(i)?));
            }
        }
        if arms.is_empty() {
            return Ok("false".to_string());
        }
        Ok(format!("matches!(*ty, {})", arms.join(" | ")))
    }

    /// A `match &<ref_expr> { ... }` yielding a Rust `bool`: whether the ref's
    /// runtime type is a subtype of the target heap type `hty`. Handles both a
    /// concrete struct/array target and the abstract GC heap types
    /// (`any`/`eq`/`i31`/`struct`/`array`/`none`); the `i31`, `struct` and
    /// `array` cases separate the `GcRef::I31` and `GcRef::Obj` variants.
    /// `null_matches` picks how the null handle is classified (a nullable target
    /// matches null). A concrete function type target tests declared subtyping (see
    /// `func_heap_test`). A continuation type target never reaches here: the
    /// validator rejects casts to one.
    fn gc_heap_test(
        &self,
        ref_expr: &str,
        hty: HeapType,
        null_matches: bool,
    ) -> Result<String, TranspileError> {
        // The func/extern/exn hierarchies are `u32` handles (`u32::MAX` is null):
        // a top type holds every non-null value and a bottom type only null, so
        // the test needs nothing but the null check.
        // The exn hierarchy is managed (`GcRef::Null` is null) but equally needs
        // only the null check.
        if is_exn_hierarchy(hty) {
            let is_null = format!("matches!(&({ref_expr}), GcRef::Null)");
            return Ok(if top_of_exn(hty) {
                format!("(!{is_null} || {null_matches})")
            } else if null_matches {
                is_null
            } else {
                "false".to_string()
            });
        }
        if let Some(top) = u32_hierarchy_top(hty) {
            return Ok(if top {
                format!("(({ref_expr}) != u32::MAX || {null_matches})")
            } else if null_matches {
                format!("(({ref_expr}) == u32::MAX)")
            } else {
                format!("(({ref_expr}) == u32::MAX && false)")
            });
        }
        // A host reference is an `any` and nothing narrower.
        let host_arm = matches!(
            hty,
            HeapType::Abstract {
                ty: AbstractHeapType::Any,
                ..
            }
        );
        // `(i31_arm, obj_arm)`: how a `GcRef::I31` payload and a `GcRef::Obj`
        // (whose runtime type id is bound as `ty`) each answer the test.
        let (i31_arm, obj_arm) = match hty {
            HeapType::Abstract {
                ty: AbstractHeapType::Any | AbstractHeapType::Eq,
                ..
            } => ("true".to_string(), "true".to_string()),
            HeapType::Abstract {
                ty: AbstractHeapType::I31,
                ..
            } => ("true".to_string(), "false".to_string()),
            HeapType::Abstract {
                ty: AbstractHeapType::Struct,
                ..
            } => ("false".to_string(), self.abstract_obj_member(true)?),
            HeapType::Abstract {
                ty: AbstractHeapType::Array,
                ..
            } => ("false".to_string(), self.abstract_obj_member(false)?),
            HeapType::Abstract {
                ty: AbstractHeapType::None,
                ..
            } => ("false".to_string(), "false".to_string()),
            // A funcref is a function-index handle whose runtime type is its
            // function's signature (as for `call_indirect`), so a concrete function
            // type matches exactly the functions of that signature. An external
            // handle (high bit set) is no local index and never matches.
            HeapType::Concrete(idx) if self.is_func_type(idx.as_module_index()) => {
                return self.func_heap_test(ref_expr, idx.as_module_index(), null_matches);
            }
            HeapType::Concrete(_) => {
                let target = self.gc_type_index(hty).ok_or_else(|| {
                    TranspileError::unsupported(
                        "ref cast/test to a non-struct/array concrete type".into(),
                    )
                })?;
                ("false".to_string(), self.subtype_member("*ty", target))
            }
            _ => {
                return Err(TranspileError::unsupported(
                    "ref cast/test on an unexpected heap type".into(),
                ));
            }
        };
        Ok(format!(
            "match &({ref_expr}) {{ GcRef::Null => {null_matches}, \
             GcRef::I31(_) => {i31_arm}, GcRef::Exn(_) => false, GcRef::Host(_) => {host_arm}, \
             GcRef::Obj {{ ty, .. }} => {obj_arm} }}"
        ))
    }

    /// Whether the type index names a function type.
    fn is_func_type(&self, idx: Option<u32>) -> bool {
        idx.is_some_and(|i| {
            matches!(
                self.ctx.type_kinds.get(i as usize),
                Some(CompositeKind::Func)
            )
        })
    }

    /// The Rust condition testing that the `u32` funcref `ref_expr` is a function
    /// whose declared type is the function type `idx` or a declared subtype of it (or null, when
    /// `null_matches`).
    fn func_heap_test(
        &self,
        ref_expr: &str,
        idx: Option<u32>,
        null_matches: bool,
    ) -> Result<String, TranspileError> {
        let target = idx
            .filter(|i| self.ctx.types.get(*i as usize).is_some())
            .ok_or_else(|| TranspileError::unsupported("ref cast/test: unknown type".into()))?;
        if self.ctx.has_imports {
            return Err(TranspileError::unsupported(
                "ref cast/test to a function type in a module with a host: external function \
                 handles carry no signature"
                    .into(),
            ));
        }
        let funcs = self.ctx.dispatch_targets(target);
        let targets: Vec<String> = funcs.iter().map(|f| format!("{f}u32")).collect();
        let hit = if targets.is_empty() {
            "false".to_string()
        } else {
            format!("matches!(__f, {})", targets.join(" | "))
        };
        Ok(format!(
            "{{ let __f: u32 = ({ref_expr}); if __f == u32::MAX {{ {null_matches} }} else {{ {hit} }} }}"
        ))
    }

    /// The value type of a `ref.cast` result: the target heap type at the cast's
    /// nullability, held as a `GcRef`.
    fn cast_result_ty(hty: HeapType, nullable: bool) -> Result<ValType, TranspileError> {
        let rt = RefType::new(nullable, hty).ok_or_else(|| {
            TranspileError::unsupported("cannot form cast result ref type".into())
        })?;
        Ok(ValType::Ref(rt))
    }

    /// `ref.test`: pop the ref and push an `i32` (`1`/`0`) reporting whether its
    /// runtime type is a subtype of the target heap type. `null_matches` is set
    /// for the nullable variant (`ref.test (ref null $t)`) and clear for the
    /// non-null variant, which the surrounding operator dispatch selects.
    pub(super) fn ref_test(
        &mut self,
        hty: wasmparser::HeapType,
        null_matches: bool,
    ) -> Result<(), TranspileError> {
        let r = self.pop()?;
        let test = self.gc_heap_test(&r.code, hty, null_matches)?;
        self.materialize(format!("i32::from({test})"), ValType::I32)
    }

    /// `ref.cast`: pop the ref, trap if its runtime type is not a subtype of the
    /// target, and push the same handle typed as the target reference. The
    /// nullability of the target (`null_matches`) decides whether null passes.
    pub(super) fn ref_cast(
        &mut self,
        hty: wasmparser::HeapType,
        null_matches: bool,
    ) -> Result<(), TranspileError> {
        let r = self.pop()?;
        let test = self.gc_heap_test("__r", hty, null_matches)?;
        let fail = self.trap_or_panic(Rt::TrapCastFailure, "ref.cast failed");
        let code = format!(
            "{{ let __r = ({}); if {test} {{ __r }} else {{ {fail} }} }}",
            self.move_val(&r)?
        );
        self.materialize(code, Self::cast_result_ty(hty, null_matches)?)
    }

    /// `br_on_cast`/`br_on_cast_fail`: branch to `depth` on (respectively) a
    /// successful/failed downcast of the stack-top ref to `to_ref_type`, leaving
    /// it on the stack for the fall-through path. Both `from`/`to` ref types
    /// lower to `GcRef`, so only the stack `Val.ty` differs between the paths.
    pub(super) fn br_on_cast(
        &mut self,
        depth: u32,
        from_ref_type: wasmparser::RefType,
        to_ref_type: wasmparser::RefType,
        on_success: bool,
    ) -> Result<(), TranspileError> {
        // Pin the ref into a stable temp so the branch carries it on the taken
        // path and leaves the same value on the stack for fall-through, without
        // re-evaluating (and so re-allocating) the operand.
        let r = self.pop()?;
        self.freeze_trapping()?;
        let temp = self.fresh_temp();
        let rust_ty = super::super::rust_type(r.ty, self.ctx.type_kinds)?;
        let value = self.move_val(&r)?;
        self.line(format!("let {temp}: {rust_ty} = {value};"));
        // The condition tests the runtime type against `to_ref_type` (whose
        // nullability decides how null is treated). `br_on_cast` branches on a
        // match; `br_on_cast_fail` branches on the complement.
        let matches =
            self.gc_heap_test(&temp, to_ref_type.heap_type(), to_ref_type.is_nullable())?;
        let cond = if on_success {
            format!("i32::from({matches})")
        } else {
            format!("i32::from(!({matches}))")
        };
        // The fall-through type is the one *not* carried on the branch.
        let fallthrough_ty = if on_success {
            ValType::Ref(from_ref_type)
        } else {
            ValType::Ref(to_ref_type)
        };
        self.push(Val {
            code: temp,
            ty: fallthrough_ty,
            stable: true,
            may_trap: false,
        });
        self.branch(
            depth,
            Some(Val {
                code: cond,
                ty: ValType::I32,
                stable: true,
                may_trap: false,
            }),
        )
    }

    /// `ref.null` of a struct/array (or an abstract GC) heap type: push the
    /// managed null handle.
    pub(super) fn ref_null_gc(&mut self, type_index: u32) -> Result<(), TranspileError> {
        self.push(Val {
            code: "GcRef::Null".to_string(),
            ty: Self::concrete_ref_ty(type_index)?,
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `ref.eq`: pop two `eqref` handles and push `1`/`0` for identity equality.
    /// Two nulls are equal; two objects compare by `Rc` pointer identity on their
    /// shared slots; two `i31` handles compare by payload; any other mix (null vs
    /// object, i31 vs object, …) is unequal.
    pub(super) fn ref_eq(&mut self) -> Result<(), TranspileError> {
        let b = self.pop()?;
        let a = self.pop()?;
        let code = format!(
            "(match (&({}), &({})) {{ \
             (GcRef::Null, GcRef::Null) => 1i32, \
             (GcRef::I31(__x), GcRef::I31(__y)) => i32::from(__x == __y), \
             (GcRef::Obj {{ slots: __x, .. }}, GcRef::Obj {{ slots: __y, .. }}) => \
             i32::from(std::rc::Rc::ptr_eq(__x, __y)), \
             _ => 0i32 }})",
            a.code, b.code
        );
        self.push_expr(code, ValType::I32, false, a.may_trap || b.may_trap)
    }

    /// `extern.convert_any`: internalise an `anyref` into an `externref`. Null
    /// maps to the null externref (`u32::MAX`) and a host reference to the handle
    /// it came from. Any other handle is pushed onto the per-instance
    /// `extern_box`; its index, tagged with [`EXTERN_BOX_TAG`], is the externref,
    /// so `any.convert_extern` can recover the same handle.
    pub(super) fn extern_convert_any(&mut self) -> Result<(), TranspileError> {
        let a = self.pop()?;
        let code = extern_of_any(&a.code, "self.extern_box");
        self.materialize(code, ValType::EXTERNREF)
    }

    /// `any.convert_extern`: externalise an `externref` back into an `anyref`.
    /// The null externref (`u32::MAX`) maps to `GcRef::Null`, a tagged index of
    /// `extern_box` to the boxed handle, and every other value is a host
    /// reference (`GcRef::Host`). A host handle equal to a tagged index in use
    /// is taken for the boxed reference: both share the `u32`.
    pub(super) fn any_convert_extern(&mut self) -> Result<(), TranspileError> {
        let e = self.pop()?;
        let rt = RefType::new(
            true,
            HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::Any,
            },
        )
        .ok_or_else(|| TranspileError::unsupported("cannot form anyref type".into()))?;
        let code = any_of_extern(&e.code, "self.extern_box");
        self.materialize(code, ValType::Ref(rt))
    }

    /// `ref.as_non_null`: pop a nullable ref, trap on null, else pass the handle
    /// through typed as a non-null ref (still a `GcRef`).
    pub(super) fn ref_as_non_null(&mut self) -> Result<(), TranspileError> {
        let r = self.pop()?;
        let ty = r.ty;
        let (is_null, _) = self.null_test(ty, "__r")?;
        let fail = self.trap_or_panic(Rt::TrapNullReference, "ref.as_non_null on null");
        let code = format!(
            "{{ let __r = ({}); \
             if {is_null} {{ {fail} }} else {{ __r }} }}",
            self.move_val(&r)?
        );
        self.materialize(code, ty)
    }

    /// The Rust condition testing that the ref named `name` is null, plus the
    /// Rust type of the ref: a `funcref`/`externref`/typed funcref is a `u32`
    /// handle (`u32::MAX` is null), anything else a managed `GcRef`.
    fn null_test(&self, ty: ValType, name: &str) -> Result<(String, &'static str), TranspileError> {
        if super::super::rust_type(ty, self.ctx.type_kinds)? == "GcRef" {
            Ok((format!("matches!({name}, GcRef::Null)"), "GcRef"))
        } else {
            Ok((format!("{name} == u32::MAX"), "u32"))
        }
    }

    /// `br_on_null $l`: branch to `$l` when the popped ref is null (the ref is
    /// dropped, so the branch carries only the target block's other values), else
    /// fall through leaving the now-non-null ref on the stack.
    pub(super) fn br_on_null(&mut self, depth: u32) -> Result<(), TranspileError> {
        // Pin the ref into a stable temp: it is dropped on the null (taken) path
        // and pushed back for fall-through, so it must not be re-evaluated.
        let r = self.pop()?;
        self.freeze_trapping()?;
        let ty = r.ty;
        let temp = self.fresh_temp();
        let (is_null, rust_ty) = self.null_test(ty, &temp)?;
        let value = self.move_val(&r)?;
        self.line(format!("let {temp}: {rust_ty} = {value};"));
        // At this point the operand stack top is exactly the block's non-ref
        // results (the ref has been popped), so `branch` carries them on the null
        // path and leaves them for fall-through.
        self.branch(
            depth,
            Some(Val {
                code: format!("i32::from({is_null})"),
                ty: ValType::I32,
                stable: true,
                may_trap: false,
            }),
        )?;
        // Fall-through continues with the ref (non-null) back on the stack.
        self.push(Val {
            code: temp,
            ty,
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// `br_on_non_null $l`: branch to `$l` when the popped ref is non-null,
    /// carrying it (as non-null) plus the block's other values; else fall through
    /// with the ref dropped.
    pub(super) fn br_on_non_null(&mut self, depth: u32) -> Result<(), TranspileError> {
        let r = self.pop()?;
        self.freeze_trapping()?;
        let ty = r.ty;
        let temp = self.fresh_temp();
        let (is_null, rust_ty) = self.null_test(ty, &temp)?;
        let value = self.move_val(&r)?;
        self.line(format!("let {temp}: {rust_ty} = {value};"));
        // Push the ref back as the stack-top carried value so `branch` carries it
        // on the (non-null) taken path.
        self.push(Val {
            code: temp.clone(),
            ty,
            stable: true,
            may_trap: false,
        });
        self.branch(
            depth,
            Some(Val {
                code: format!("i32::from(!({is_null}))"),
                ty: ValType::I32,
                stable: true,
                may_trap: false,
            }),
        )?;
        // `branch` (br_if-style) left the ref on the stack for fall-through, but
        // `br_on_non_null` drops it on the null path, so remove it here.
        self.pop()?;
        Ok(())
    }
}

/// The allocation of a struct or array of type `type_index` holding `slots`, a
/// `Vec<GcSlot>` expression.
pub(crate) fn gc_obj(type_index: u32, slots: &str) -> String {
    format!(
        "GcRef::Obj {{ ty: {type_index}u32, \
         slots: std::rc::Rc::new(std::cell::RefCell::new({slots})) }}"
    )
}

/// `array.new`: `size` copies of the `GcSlot` expression `slot`.
pub(crate) fn gc_array_of(type_index: u32, slot: &str, size: &str) -> String {
    let obj = gc_obj(type_index, "vec![__v; __n]");
    format!("{{ let __v = {slot}; let __n = ({size}) as u32 as usize; {obj} }}")
}

/// `array.new_default`: `size` copies of the default slot.
pub(crate) fn gc_array_default(type_index: u32, default: &str, size: &str) -> String {
    let obj = gc_obj(type_index, &format!("vec![{default}; __n]"));
    format!("{{ let __n = ({size}) as u32 as usize; {obj} }}")
}

/// `extern.convert_any` of `value`, boxing into the vector `extern_box`.
pub(crate) fn extern_of_any(value: &str, extern_box: &str) -> String {
    // Borrow (not move) the operand: it may be a local reused afterwards.
    // The assert keeps a tagged index below the null externref.
    format!(
        "{{ match &({value}) {{ GcRef::Null => u32::MAX, GcRef::Host(__h) => *__h, \
         __x => {{ let __i = {extern_box}.len() as u32; \
         assert!(__i < !{EXTERN_BOX_TAG:#x}u32, \"too many externref conversions\"); \
         {extern_box}.push(__x.clone()); {EXTERN_BOX_TAG:#x}u32 | __i }} }} }}"
    )
}

/// `any.convert_extern` of `value`, reading the vector `extern_box`.
pub(crate) fn any_of_extern(value: &str, extern_box: &str) -> String {
    format!(
        "{{ let __e = ({value}); if __e == u32::MAX {{ GcRef::Null }} \
         else {{ match __e.checked_sub({EXTERN_BOX_TAG:#x}u32)\
         .and_then(|__i| {extern_box}.get(__i as usize)) {{ \
         Some(__x) => __x.clone(), None => GcRef::Host(__e) }} }} }}"
    )
}

/// Marks an `externref` that indexes `extern_box`, apart from the host's handles.
const EXTERN_BOX_TAG: u32 = 0x8000_0000;

/// Apply a packed field's sign/zero extension to a plain `i32` read, when the
/// operator requested it (`*.get_s`/`*.get_u`). A full-width read passes through
/// unchanged. Returns the (possibly wrapped) expression and its value type.
fn extend_packed(
    shape: &SlotShape,
    read: String,
    ty: ValType,
    ext: Option<bool>,
) -> (String, ValType) {
    match (shape, ext) {
        (SlotShape::Packed { shift, .. }, Some(true)) => {
            (format!("((({read}) << {shift}) >> {shift})"), ValType::I32)
        }
        (SlotShape::Packed { mask, .. }, Some(false)) => {
            (format!("(({read}) & {mask:#X})"), ValType::I32)
        }
        _ => (read, ty),
    }
}

/// For a heap type of a `u32`-handle hierarchy (func, extern), whether it is
/// the hierarchy's top (`Some(true)`) or bottom (`Some(false)`) type; `None` for
/// anything else.
fn u32_hierarchy_top(hty: HeapType) -> Option<bool> {
    match hty {
        HeapType::Abstract {
            ty: AbstractHeapType::Func | AbstractHeapType::Extern,
            ..
        } => Some(true),
        hty if is_bottom_u32_heap(hty) => Some(false),
        _ => None,
    }
}

/// Whether an exn-hierarchy heap type is the top (`exn`) rather than `noexn`.
fn top_of_exn(hty: HeapType) -> bool {
    matches!(
        hty,
        HeapType::Abstract {
            ty: AbstractHeapType::Exn,
            ..
        }
    )
}

/// Generated-code expression: the end `off + n` of a `n`-unit range starting at
/// `off`, trapping unless it lies within `len`. All operands are `usize`
/// (already zero-extended from the wasm `i32`), so the sum cannot wrap on
/// 64-bit hosts and the check also rejects `n == 0` with `off > len`.
///
/// `trap` is the cold typed trap function to call (`typed_traps`); `None` keeps the
/// string `panic!`.
fn range_end(off: &str, n: &str, len: &str, trap: Option<&str>) -> String {
    let fail = match trap {
        Some(trap) => format!("{trap}()"),
        None => "panic!(\"out of bounds array access\")".to_string(),
    };
    format!("{off}.checked_add({n}).filter(|__e| *__e <= {len}).unwrap_or_else(|| {fail})")
}

/// Generated-code statement: the [`range_end`] trap check alone, for ops that
/// index element by element and so need the up-front validation but not the end.
fn range_check(off: &str, n: &str, len: &str, trap: Option<&str>) -> String {
    format!("let _ = {};", range_end(off, n, len, trap))
}

/// Generated-code statements: bind `__o` to the `&RefCell` slots of the managed
/// object `r`, split in two so the operands above `r` can be evaluated between
/// them, before the null check traps. The first binds `r` by reference to `__g`
/// because `obj()` borrows from it: a temporary `r` (e.g. a call result) would
/// otherwise be dropped at the end of the `let` and the borrow would not compile.
/// The second traps on null via `GcRef::obj()`.
fn bind_obj(r: &str) -> (String, String) {
    (
        format!("let __g = &({r});"),
        "let __o = __g.obj();".to_string(),
    )
}
