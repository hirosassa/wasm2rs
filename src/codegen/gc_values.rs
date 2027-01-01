//! How GC values are spelled in the generated code, shared by the function-body
//! operators and the constant expressions of global and table initializers.

use wasmparser::{StorageType, ValType};

use super::{CompositeKind, FieldInfo, is_u32_ref};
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
            StorageType::Val(ty) if is_u32_ref(ty, kinds)? => SlotShape::Func(ty),
            StorageType::Val(ty) => SlotShape::Val(ty),
        })
    }

    /// The `GcSlot` variant name for a full value type.
    pub(crate) fn val_variant(ty: ValType) -> &'static str {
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
    pub(crate) fn read(&self, slot: &str) -> Result<(String, ValType), TranspileError> {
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
    pub(crate) fn read_le_bytes(
        &self,
        seg: &str,
        base: &str,
    ) -> Result<(usize, String), TranspileError> {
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
    pub(crate) fn result_ty(&self) -> ValType {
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

/// The fields of struct type `type_index`.
pub(crate) fn struct_fields(
    kinds: &[CompositeKind],
    type_index: u32,
) -> Result<&[FieldInfo], TranspileError> {
    match kinds.get(type_index as usize) {
        Some(CompositeKind::Struct(fields)) => Ok(fields),
        _ => Err(TranspileError::unsupported(format!(
            "type {type_index} is not a struct"
        ))),
    }
}

/// The element field of array type `type_index`.
fn array_element(kinds: &[CompositeKind], type_index: u32) -> Result<&FieldInfo, TranspileError> {
    match kinds.get(type_index as usize) {
        Some(CompositeKind::Array(element)) => Ok(element),
        _ => Err(TranspileError::unsupported(format!(
            "type {type_index} is not an array"
        ))),
    }
}

/// The [`SlotShape`] backing array type `type_index`'s element.
pub(crate) fn array_element_shape(
    kinds: &[CompositeKind],
    type_index: u32,
) -> Result<SlotShape, TranspileError> {
    SlotShape::of(array_element(kinds, type_index)?.storage, kinds)
}

/// `ref.i31`: the low 31 bits of `value`.
pub(crate) fn gc_i31(value: &str) -> String {
    format!("GcRef::I31(({value}) & 0x7FFF_FFFFi32)")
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
    // Parentheses: a lone block is an `unused_braces` warning where flattening assigns it.
    format!(
        "(match &({value}) {{ GcRef::Null => u32::MAX, GcRef::Host(__h) => *__h, \
         __x => {{ let __i = {extern_box}.len() as u32; \
         assert!(__i < !{EXTERN_BOX_TAG:#x}u32, \"too many externref conversions\"); \
         {extern_box}.push(__x.clone()); {EXTERN_BOX_TAG:#x}u32 | __i }} }})"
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
