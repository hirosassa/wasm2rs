//! Lane-wise SIMD runtime helpers: module-scope free functions over `u128`
//! (a v128), each splitting the register into lanes, applying a per-lane scalar
//! operation, and repacking. Unlike the scalar [`super::Rt`] helpers there are
//! many and they are highly regular, so they are described by a table ([`LANE`])
//! and generated from a single template rather than written out by hand. A
//! function tracks the ones it uses by name (`used_simd`), matching how it
//! tracks [`super::Helper`]/[`super::Rt`] dependencies.

use std::collections::HashSet;

/// A lane helper's operand shape, which fixes its signature and how each lane's
/// inputs are read.
#[derive(Clone, Copy)]
enum Shape {
    /// `fn(a: u128)` — one vector, read as `x` per lane.
    Unary,
    /// `fn(a: u128, b: u128)` — two vectors, read as `x` and `y` per lane.
    Binary,
    /// `fn(a: u128, s: i32)` — a vector and a scalar shift count, reduced to
    /// `k = s mod lane-width` once before the loop (wasm masks the count).
    Shift,
}

/// How a lane helper combines the bound lane value(s) into the per-lane result,
/// written in terms of `x` (and `y` for binary lanes, `k` for shifts).
enum Combine {
    /// Binary infix: `x <op> y` (e.g. `+`, `/`).
    Infix(&'static str),
    /// A method call: `x.<m>(y)` for binary lanes, `x.<m>()` for unary.
    Method(&'static str),
    /// A float unary method whose NaN result is quieted, since baseline x86_64
    /// returns a signaling NaN input unchanged (mirrors the scalar `quiet_f32`).
    QuietMethod(&'static str),
    /// wasm `min`/`max`: NaN-propagating, and for equal operands (notably ±0)
    /// picks by sign. `order` is `<` for min / `>` for max; `equal` chooses the
    /// winner when `x == y`. Mirrors the scalar `f32_min`/`f32_max` helpers.
    MinMax {
        equal: &'static str,
        order: &'static str,
    },
    /// A custom single expression in `x` and `y` (used for `pmin`/`pmax`).
    Expr(&'static str),
    /// wasm `avgr_u`: unsigned rounding average `(x + y + 1) / 2`. The sum is
    /// computed in `u32` (wide enough for u8/u16 lanes) to avoid overflow, then
    /// cast back to the lane type.
    Avgr,
    /// A lane comparison `x <op> y` yielding an all-ones lane mask when true and
    /// zero when false, as wasm's vector predicates require.
    Compare(&'static str),
    /// A shift `x <op> k` by the (pre-masked) scalar count.
    Shift(&'static str),
}

/// For equal (±0) operands, `min` keeps the negatively-signed lane, `max` the
/// positively-signed one.
const MIN_EQUAL: &str = "if x.is_sign_negative() { x } else { y }";
const MAX_EQUAL: &str = "if x.is_sign_negative() { y } else { x }";

/// One lane helper: `name` is the emitted function name, `elem` the Rust type a
/// lane is read as, `bytes` its width, `shape` its operand signature, and
/// `combine` how the lane result is formed. `elem` is signed for arithmetic
/// (wrapping add/sub/mul/neg are bit-identical for signed and unsigned) but
/// picks signedness to match the operation for comparisons/shifts, and is a
/// float type for float lanes.
struct Lane {
    name: &'static str,
    elem: &'static str,
    bytes: u32,
    shape: Shape,
    combine: Combine,
}

const fn lane(
    name: &'static str,
    elem: &'static str,
    bytes: u32,
    shape: Shape,
    combine: Combine,
) -> Lane {
    Lane {
        name,
        elem,
        bytes,
        shape,
        combine,
    }
}

/// All lane helpers, in a deterministic emission order. `#[rustfmt::skip]` keeps
/// each entry on one line so the table reads as a table (rustfmt would otherwise
/// explode the longer entries across several lines each).
#[rustfmt::skip]
const LANE: &[Lane] = &[
    // Integer wrapping arithmetic.
    lane("i8x16_add", "i8", 1, Shape::Binary, Combine::Method("wrapping_add")),
    lane("i16x8_add", "i16", 2, Shape::Binary, Combine::Method("wrapping_add")),
    lane("i32x4_add", "i32", 4, Shape::Binary, Combine::Method("wrapping_add")),
    lane("i64x2_add", "i64", 8, Shape::Binary, Combine::Method("wrapping_add")),
    lane("i8x16_sub", "i8", 1, Shape::Binary, Combine::Method("wrapping_sub")),
    lane("i16x8_sub", "i16", 2, Shape::Binary, Combine::Method("wrapping_sub")),
    lane("i32x4_sub", "i32", 4, Shape::Binary, Combine::Method("wrapping_sub")),
    lane("i64x2_sub", "i64", 8, Shape::Binary, Combine::Method("wrapping_sub")),
    lane("i16x8_mul", "i16", 2, Shape::Binary, Combine::Method("wrapping_mul")),
    lane("i32x4_mul", "i32", 4, Shape::Binary, Combine::Method("wrapping_mul")),
    lane("i64x2_mul", "i64", 8, Shape::Binary, Combine::Method("wrapping_mul")),
    lane("i8x16_neg", "i8", 1, Shape::Unary, Combine::Method("wrapping_neg")),
    lane("i16x8_neg", "i16", 2, Shape::Unary, Combine::Method("wrapping_neg")),
    lane("i32x4_neg", "i32", 4, Shape::Unary, Combine::Method("wrapping_neg")),
    lane("i64x2_neg", "i64", 8, Shape::Unary, Combine::Method("wrapping_neg")),
    // Integer saturating add/sub. Unlike wrapping these depend on signedness, so
    // `_s` reads signed lanes and `_u` unsigned; the method clamps to that range.
    lane("i8x16_add_sat_s", "i8", 1, Shape::Binary, Combine::Method("saturating_add")),
    lane("i8x16_add_sat_u", "u8", 1, Shape::Binary, Combine::Method("saturating_add")),
    lane("i16x8_add_sat_s", "i16", 2, Shape::Binary, Combine::Method("saturating_add")),
    lane("i16x8_add_sat_u", "u16", 2, Shape::Binary, Combine::Method("saturating_add")),
    lane("i8x16_sub_sat_s", "i8", 1, Shape::Binary, Combine::Method("saturating_sub")),
    lane("i8x16_sub_sat_u", "u8", 1, Shape::Binary, Combine::Method("saturating_sub")),
    lane("i16x8_sub_sat_s", "i16", 2, Shape::Binary, Combine::Method("saturating_sub")),
    lane("i16x8_sub_sat_u", "u16", 2, Shape::Binary, Combine::Method("saturating_sub")),
    // Q15 fixed-point rounding multiply: (a*b + 0x4000) >> 15, saturated to i16.
    // The product needs an i32 intermediate, so the lane read stays i16.
    lane("i16x8_q15mulr_sat_s", "i16", 2, Shape::Binary, Combine::Expr(
        "(((x as i32) * (y as i32) + 0x4000) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16",
    )),
    // Integer lane abs (wrapping, so iN::MIN maps to itself), unsigned rounding
    // average, and per-byte population count.
    lane("i8x16_abs", "i8", 1, Shape::Unary, Combine::Method("wrapping_abs")),
    lane("i16x8_abs", "i16", 2, Shape::Unary, Combine::Method("wrapping_abs")),
    lane("i32x4_abs", "i32", 4, Shape::Unary, Combine::Method("wrapping_abs")),
    lane("i64x2_abs", "i64", 8, Shape::Unary, Combine::Method("wrapping_abs")),
    lane("i8x16_avgr_u", "u8", 1, Shape::Binary, Combine::Avgr),
    lane("i16x8_avgr_u", "u16", 2, Shape::Binary, Combine::Avgr),
    // Integer lane min/max (`_s` reads signed lanes, `_u` unsigned).
    lane("i8x16_min_s", "i8", 1, Shape::Binary, Combine::Method("min")),
    lane("i8x16_min_u", "u8", 1, Shape::Binary, Combine::Method("min")),
    lane("i8x16_max_s", "i8", 1, Shape::Binary, Combine::Method("max")),
    lane("i8x16_max_u", "u8", 1, Shape::Binary, Combine::Method("max")),
    lane("i16x8_min_s", "i16", 2, Shape::Binary, Combine::Method("min")),
    lane("i16x8_min_u", "u16", 2, Shape::Binary, Combine::Method("min")),
    lane("i16x8_max_s", "i16", 2, Shape::Binary, Combine::Method("max")),
    lane("i16x8_max_u", "u16", 2, Shape::Binary, Combine::Method("max")),
    lane("i32x4_min_s", "i32", 4, Shape::Binary, Combine::Method("min")),
    lane("i32x4_min_u", "u32", 4, Shape::Binary, Combine::Method("min")),
    lane("i32x4_max_s", "i32", 4, Shape::Binary, Combine::Method("max")),
    lane("i32x4_max_u", "u32", 4, Shape::Binary, Combine::Method("max")),
    lane("i8x16_popcnt", "u8", 1, Shape::Unary, Combine::Expr("x.count_ones() as u8")),
    // Float arithmetic.
    lane("f32x4_add", "f32", 4, Shape::Binary, Combine::Infix("+")),
    lane("f64x2_add", "f64", 8, Shape::Binary, Combine::Infix("+")),
    lane("f32x4_sub", "f32", 4, Shape::Binary, Combine::Infix("-")),
    lane("f64x2_sub", "f64", 8, Shape::Binary, Combine::Infix("-")),
    lane("f32x4_mul", "f32", 4, Shape::Binary, Combine::Infix("*")),
    lane("f64x2_mul", "f64", 8, Shape::Binary, Combine::Infix("*")),
    lane("f32x4_div", "f32", 4, Shape::Binary, Combine::Infix("/")),
    lane("f64x2_div", "f64", 8, Shape::Binary, Combine::Infix("/")),
    lane("f32x4_min", "f32", 4, Shape::Binary, Combine::MinMax { equal: MIN_EQUAL, order: "<" }),
    lane("f64x2_min", "f64", 8, Shape::Binary, Combine::MinMax { equal: MIN_EQUAL, order: "<" }),
    lane("f32x4_max", "f32", 4, Shape::Binary, Combine::MinMax { equal: MAX_EQUAL, order: ">" }),
    lane("f64x2_max", "f64", 8, Shape::Binary, Combine::MinMax { equal: MAX_EQUAL, order: ">" }),
    lane("f32x4_pmin", "f32", 4, Shape::Binary, Combine::Expr("if y < x { y } else { x }")),
    lane("f64x2_pmin", "f64", 8, Shape::Binary, Combine::Expr("if y < x { y } else { x }")),
    lane("f32x4_pmax", "f32", 4, Shape::Binary, Combine::Expr("if x < y { y } else { x }")),
    lane("f64x2_pmax", "f64", 8, Shape::Binary, Combine::Expr("if x < y { y } else { x }")),
    // Float unary (per-lane method).
    lane("f32x4_sqrt", "f32", 4, Shape::Unary, Combine::QuietMethod("sqrt")),
    lane("f64x2_sqrt", "f64", 8, Shape::Unary, Combine::QuietMethod("sqrt")),
    lane("f32x4_ceil", "f32", 4, Shape::Unary, Combine::QuietMethod("ceil")),
    lane("f64x2_ceil", "f64", 8, Shape::Unary, Combine::QuietMethod("ceil")),
    lane("f32x4_floor", "f32", 4, Shape::Unary, Combine::QuietMethod("floor")),
    lane("f64x2_floor", "f64", 8, Shape::Unary, Combine::QuietMethod("floor")),
    lane("f32x4_trunc", "f32", 4, Shape::Unary, Combine::QuietMethod("trunc")),
    lane("f64x2_trunc", "f64", 8, Shape::Unary, Combine::QuietMethod("trunc")),
    lane("f32x4_nearest", "f32", 4, Shape::Unary, Combine::QuietMethod("round_ties_even")),
    lane("f64x2_nearest", "f64", 8, Shape::Unary, Combine::QuietMethod("round_ties_even")),
    // Integer lane comparisons (all-ones / zero mask). `_u` reads unsigned.
    lane("i8x16_eq", "i8", 1, Shape::Binary, Combine::Compare("==")),
    lane("i8x16_ne", "i8", 1, Shape::Binary, Combine::Compare("!=")),
    lane("i8x16_lt_s", "i8", 1, Shape::Binary, Combine::Compare("<")),
    lane("i8x16_lt_u", "u8", 1, Shape::Binary, Combine::Compare("<")),
    lane("i8x16_gt_s", "i8", 1, Shape::Binary, Combine::Compare(">")),
    lane("i8x16_gt_u", "u8", 1, Shape::Binary, Combine::Compare(">")),
    lane("i8x16_le_s", "i8", 1, Shape::Binary, Combine::Compare("<=")),
    lane("i8x16_le_u", "u8", 1, Shape::Binary, Combine::Compare("<=")),
    lane("i8x16_ge_s", "i8", 1, Shape::Binary, Combine::Compare(">=")),
    lane("i8x16_ge_u", "u8", 1, Shape::Binary, Combine::Compare(">=")),
    lane("i16x8_eq", "i16", 2, Shape::Binary, Combine::Compare("==")),
    lane("i16x8_ne", "i16", 2, Shape::Binary, Combine::Compare("!=")),
    lane("i16x8_lt_s", "i16", 2, Shape::Binary, Combine::Compare("<")),
    lane("i16x8_lt_u", "u16", 2, Shape::Binary, Combine::Compare("<")),
    lane("i16x8_gt_s", "i16", 2, Shape::Binary, Combine::Compare(">")),
    lane("i16x8_gt_u", "u16", 2, Shape::Binary, Combine::Compare(">")),
    lane("i16x8_le_s", "i16", 2, Shape::Binary, Combine::Compare("<=")),
    lane("i16x8_le_u", "u16", 2, Shape::Binary, Combine::Compare("<=")),
    lane("i16x8_ge_s", "i16", 2, Shape::Binary, Combine::Compare(">=")),
    lane("i16x8_ge_u", "u16", 2, Shape::Binary, Combine::Compare(">=")),
    lane("i32x4_eq", "i32", 4, Shape::Binary, Combine::Compare("==")),
    lane("i32x4_ne", "i32", 4, Shape::Binary, Combine::Compare("!=")),
    lane("i32x4_lt_s", "i32", 4, Shape::Binary, Combine::Compare("<")),
    lane("i32x4_lt_u", "u32", 4, Shape::Binary, Combine::Compare("<")),
    lane("i32x4_gt_s", "i32", 4, Shape::Binary, Combine::Compare(">")),
    lane("i32x4_gt_u", "u32", 4, Shape::Binary, Combine::Compare(">")),
    lane("i32x4_le_s", "i32", 4, Shape::Binary, Combine::Compare("<=")),
    lane("i32x4_le_u", "u32", 4, Shape::Binary, Combine::Compare("<=")),
    lane("i32x4_ge_s", "i32", 4, Shape::Binary, Combine::Compare(">=")),
    lane("i32x4_ge_u", "u32", 4, Shape::Binary, Combine::Compare(">=")),
    lane("i64x2_eq", "i64", 8, Shape::Binary, Combine::Compare("==")),
    lane("i64x2_ne", "i64", 8, Shape::Binary, Combine::Compare("!=")),
    lane("i64x2_lt_s", "i64", 8, Shape::Binary, Combine::Compare("<")),
    lane("i64x2_gt_s", "i64", 8, Shape::Binary, Combine::Compare(">")),
    lane("i64x2_le_s", "i64", 8, Shape::Binary, Combine::Compare("<=")),
    lane("i64x2_ge_s", "i64", 8, Shape::Binary, Combine::Compare(">=")),
    // Float lane comparisons (NaN makes only `!=` true).
    lane("f32x4_eq", "f32", 4, Shape::Binary, Combine::Compare("==")),
    lane("f32x4_ne", "f32", 4, Shape::Binary, Combine::Compare("!=")),
    lane("f32x4_lt", "f32", 4, Shape::Binary, Combine::Compare("<")),
    lane("f32x4_gt", "f32", 4, Shape::Binary, Combine::Compare(">")),
    lane("f32x4_le", "f32", 4, Shape::Binary, Combine::Compare("<=")),
    lane("f32x4_ge", "f32", 4, Shape::Binary, Combine::Compare(">=")),
    lane("f64x2_eq", "f64", 8, Shape::Binary, Combine::Compare("==")),
    lane("f64x2_ne", "f64", 8, Shape::Binary, Combine::Compare("!=")),
    lane("f64x2_lt", "f64", 8, Shape::Binary, Combine::Compare("<")),
    lane("f64x2_gt", "f64", 8, Shape::Binary, Combine::Compare(">")),
    lane("f64x2_le", "f64", 8, Shape::Binary, Combine::Compare("<=")),
    lane("f64x2_ge", "f64", 8, Shape::Binary, Combine::Compare(">=")),
    // Lane shifts by a scalar count. `shl`/`shr_u` read unsigned, `shr_s` signed.
    lane("i8x16_shl", "u8", 1, Shape::Shift, Combine::Shift("<<")),
    lane("i16x8_shl", "u16", 2, Shape::Shift, Combine::Shift("<<")),
    lane("i32x4_shl", "u32", 4, Shape::Shift, Combine::Shift("<<")),
    lane("i64x2_shl", "u64", 8, Shape::Shift, Combine::Shift("<<")),
    lane("i8x16_shr_s", "i8", 1, Shape::Shift, Combine::Shift(">>")),
    lane("i16x8_shr_s", "i16", 2, Shape::Shift, Combine::Shift(">>")),
    lane("i32x4_shr_s", "i32", 4, Shape::Shift, Combine::Shift(">>")),
    lane("i64x2_shr_s", "i64", 8, Shape::Shift, Combine::Shift(">>")),
    lane("i8x16_shr_u", "u8", 1, Shape::Shift, Combine::Shift(">>")),
    lane("i16x8_shr_u", "u16", 2, Shape::Shift, Combine::Shift(">>")),
    lane("i32x4_shr_u", "u32", 4, Shape::Shift, Combine::Shift(">>")),
    lane("i64x2_shr_u", "u64", 8, Shape::Shift, Combine::Shift(">>")),
];

/// A width-changing lane helper, where the source and result lane widths differ.
/// `in_elem`/`out_elem` are the source and result lane types (signed for `_s`,
/// unsigned for `_u`) and `in_bytes`/`out_bytes` their widths.
struct Wide {
    name: &'static str,
    in_elem: &'static str,
    out_elem: &'static str,
    in_bytes: u32,
    out_bytes: u32,
    kind: WideKind,
}

/// The two width-changing shapes.
enum WideKind {
    /// `extend_low`/`extend_high`: widen one vector's low or high half to double
    /// width. `off` is the source byte offset of that half (0 low, 8 high).
    Extend { off: u32 },
    /// `narrow`: saturate two vectors' (signed) source lanes to half width and
    /// concatenate, the first vector's lanes then the second's. `min`/`max` are
    /// the saturation bounds as `in_elem` literals.
    Narrow {
        min: &'static str,
        max: &'static str,
    },
    /// `trunc_sat_..._zero`/`demote_..._zero`: convert a single vector's lanes to
    /// a narrower width into the low lanes, zeroing the rest. Input driven like
    /// `Narrow`, but takes one vector and relies on the `as` cast (which saturates
    /// float-to-int: NaN to 0, out of range to the bounds) rather than clamping.
    NarrowZero,
    /// `extmul_low`/`extmul_high`: widen the low or high half (`off`) of both
    /// vectors' lanes and multiply pairwise. The product fits the wider lane.
    ExtMul { off: u32 },
    /// `extadd_pairwise`: widen and sum each adjacent lane pair of one vector.
    ExtAddPairwise,
    /// `dot`: per output lane, sum the two adjacent widened products of both
    /// vectors, wrapping on the (rare) overflow as wasm's two's-complement add.
    Dot,
}

const fn wide(
    name: &'static str,
    in_elem: &'static str,
    out_elem: &'static str,
    in_bytes: u32,
    out_bytes: u32,
    kind: WideKind,
) -> Wide {
    Wide {
        name,
        in_elem,
        out_elem,
        in_bytes,
        out_bytes,
        kind,
    }
}

/// All width-changing lane helpers, in emission order. `#[rustfmt::skip]` keeps
/// one entry per line, matching [`LANE`].
#[rustfmt::skip]
const WIDE: &[Wide] = &[
    wide("i16x8_extend_low_i8x16_s",  "i8",  "i16", 1, 2, WideKind::Extend { off: 0 }),
    wide("i16x8_extend_high_i8x16_s", "i8",  "i16", 1, 2, WideKind::Extend { off: 8 }),
    wide("i16x8_extend_low_i8x16_u",  "u8",  "u16", 1, 2, WideKind::Extend { off: 0 }),
    wide("i16x8_extend_high_i8x16_u", "u8",  "u16", 1, 2, WideKind::Extend { off: 8 }),
    wide("i32x4_extend_low_i16x8_s",  "i16", "i32", 2, 4, WideKind::Extend { off: 0 }),
    wide("i32x4_extend_high_i16x8_s", "i16", "i32", 2, 4, WideKind::Extend { off: 8 }),
    wide("i32x4_extend_low_i16x8_u",  "u16", "u32", 2, 4, WideKind::Extend { off: 0 }),
    wide("i32x4_extend_high_i16x8_u", "u16", "u32", 2, 4, WideKind::Extend { off: 8 }),
    wide("i64x2_extend_low_i32x4_s",  "i32", "i64", 4, 8, WideKind::Extend { off: 0 }),
    wide("i64x2_extend_high_i32x4_s", "i32", "i64", 4, 8, WideKind::Extend { off: 8 }),
    wide("i64x2_extend_low_i32x4_u",  "u32", "u64", 4, 8, WideKind::Extend { off: 0 }),
    wide("i64x2_extend_high_i32x4_u", "u32", "u64", 4, 8, WideKind::Extend { off: 8 }),
    wide("i8x16_narrow_i16x8_s", "i16", "i8",  2, 1, WideKind::Narrow { min: "i8::MIN as i16",  max: "i8::MAX as i16" }),
    wide("i8x16_narrow_i16x8_u", "i16", "u8",  2, 1, WideKind::Narrow { min: "0",               max: "u8::MAX as i16" }),
    wide("i16x8_narrow_i32x4_s", "i32", "i16", 4, 2, WideKind::Narrow { min: "i16::MIN as i32", max: "i16::MAX as i32" }),
    wide("i16x8_narrow_i32x4_u", "i32", "u16", 4, 2, WideKind::Narrow { min: "0",               max: "u16::MAX as i32" }),
    wide("i16x8_extmul_low_i8x16_s",  "i8",  "i16", 1, 2, WideKind::ExtMul { off: 0 }),
    wide("i16x8_extmul_high_i8x16_s", "i8",  "i16", 1, 2, WideKind::ExtMul { off: 8 }),
    wide("i16x8_extmul_low_i8x16_u",  "u8",  "u16", 1, 2, WideKind::ExtMul { off: 0 }),
    wide("i16x8_extmul_high_i8x16_u", "u8",  "u16", 1, 2, WideKind::ExtMul { off: 8 }),
    wide("i32x4_extmul_low_i16x8_s",  "i16", "i32", 2, 4, WideKind::ExtMul { off: 0 }),
    wide("i32x4_extmul_high_i16x8_s", "i16", "i32", 2, 4, WideKind::ExtMul { off: 8 }),
    wide("i32x4_extmul_low_i16x8_u",  "u16", "u32", 2, 4, WideKind::ExtMul { off: 0 }),
    wide("i32x4_extmul_high_i16x8_u", "u16", "u32", 2, 4, WideKind::ExtMul { off: 8 }),
    wide("i64x2_extmul_low_i32x4_s",  "i32", "i64", 4, 8, WideKind::ExtMul { off: 0 }),
    wide("i64x2_extmul_high_i32x4_s", "i32", "i64", 4, 8, WideKind::ExtMul { off: 8 }),
    wide("i64x2_extmul_low_i32x4_u",  "u32", "u64", 4, 8, WideKind::ExtMul { off: 0 }),
    wide("i64x2_extmul_high_i32x4_u", "u32", "u64", 4, 8, WideKind::ExtMul { off: 8 }),
    wide("i16x8_extadd_pairwise_i8x16_s", "i8",  "i16", 1, 2, WideKind::ExtAddPairwise),
    wide("i16x8_extadd_pairwise_i8x16_u", "u8",  "u16", 1, 2, WideKind::ExtAddPairwise),
    wide("i32x4_extadd_pairwise_i16x8_s", "i16", "i32", 2, 4, WideKind::ExtAddPairwise),
    wide("i32x4_extadd_pairwise_i16x8_u", "u16", "u32", 2, 4, WideKind::ExtAddPairwise),
    wide("i32x4_dot_i16x8_s", "i16", "i32", 2, 4, WideKind::Dot),
    // Float <-> integer lane conversions. Rust's `as` cast already saturates
    // float-to-int, so `trunc_sat` needs no extra clamp. Those whose output is
    // filled from the source's low bytes (4->4, or low-half 4->8) reuse
    // `Extend { off: 0 }`; the `_zero` variants (8->4, two lanes to the low half,
    // upper lanes zeroed) use `NarrowZero`.
    wide("i32x4_trunc_sat_f32x4_s", "f32", "i32", 4, 4, WideKind::Extend { off: 0 }),
    wide("i32x4_trunc_sat_f32x4_u", "f32", "u32", 4, 4, WideKind::Extend { off: 0 }),
    wide("f32x4_convert_i32x4_s",   "i32", "f32", 4, 4, WideKind::Extend { off: 0 }),
    wide("f32x4_convert_i32x4_u",   "u32", "f32", 4, 4, WideKind::Extend { off: 0 }),
    wide("f64x2_convert_low_i32x4_s", "i32", "f64", 4, 8, WideKind::Extend { off: 0 }),
    wide("f64x2_convert_low_i32x4_u", "u32", "f64", 4, 8, WideKind::Extend { off: 0 }),
    wide("f64x2_promote_low_f32x4",   "f32", "f64", 4, 8, WideKind::Extend { off: 0 }),
    wide("i32x4_trunc_sat_f64x2_s_zero", "f64", "i32", 8, 4, WideKind::NarrowZero),
    wide("i32x4_trunc_sat_f64x2_u_zero", "f64", "u32", 8, 4, WideKind::NarrowZero),
    wide("f32x4_demote_f64x2_zero",      "f64", "f32", 8, 4, WideKind::NarrowZero),
];

/// A lane-reducing helper `fn(a: u128) -> i32` that collapses a vector to a
/// scalar. `elem` is the signed lane type (so `bitmask` can test the sign bit
/// with `< 0`) and `bytes` its width.
struct Reduce {
    name: &'static str,
    elem: &'static str,
    bytes: u32,
    kind: ReduceKind,
}

/// The two lane-reducing shapes.
enum ReduceKind {
    /// `all_true`: 1 if every lane is non-zero, else 0.
    AllTrue,
    /// `bitmask`: gather each lane's sign bit into bit `lane index` of an i32.
    Bitmask,
}

const fn reduce(name: &'static str, elem: &'static str, bytes: u32, kind: ReduceKind) -> Reduce {
    Reduce {
        name,
        elem,
        bytes,
        kind,
    }
}

#[rustfmt::skip]
const REDUCE: &[Reduce] = &[
    reduce("i8x16_all_true", "i8",  1, ReduceKind::AllTrue),
    reduce("i16x8_all_true", "i16", 2, ReduceKind::AllTrue),
    reduce("i32x4_all_true", "i32", 4, ReduceKind::AllTrue),
    reduce("i64x2_all_true", "i64", 8, ReduceKind::AllTrue),
    reduce("i8x16_bitmask",  "i8",  1, ReduceKind::Bitmask),
    reduce("i16x8_bitmask",  "i16", 2, ReduceKind::Bitmask),
    reduce("i32x4_bitmask",  "i32", 4, ReduceKind::Bitmask),
    reduce("i64x2_bitmask",  "i64", 8, ReduceKind::Bitmask),
];

/// Helpers that are fixed functions rather than table entries (see the end of
/// [`render_simd_helpers`]).
const FIXED: &[&str] = &[
    "i8x16_swizzle",
    "i8x16_shuffle",
    "f32x4_relaxed_madd",
    "f32x4_relaxed_nmadd",
    "f64x2_relaxed_madd",
    "f64x2_relaxed_nmadd",
    "i16x8_relaxed_dot_i8x16_i7x16_s",
    "i32x4_relaxed_dot_i8x16_i7x16_add_s",
];

/// Whether `name` is a helper [`render_simd_helpers`] can emit. Operator
/// classification refers to helpers by name, so this catches a misspelling that
/// would otherwise emit a call to a function that is never defined.
pub(super) fn is_helper(name: &str) -> bool {
    LANE.iter().any(|l| l.name == name)
        || WIDE.iter().any(|w| w.name == name)
        || REDUCE.iter().any(|r| r.name == name)
        || FIXED.contains(&name)
}

/// Render the used lane helpers as module-scope free functions, in [`LANE`],
/// [`WIDE`], then [`REDUCE`] order, separated by blank lines. Empty string if
/// none are used.
pub(super) fn render_simd_helpers(used: &HashSet<&'static str>, intrinsics: bool) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for lane in LANE {
        if used.contains(lane.name) {
            blocks.push(lane_lines(lane, intrinsics).join("\n"));
        }
    }
    for w in WIDE {
        if used.contains(w.name) {
            blocks.push(wide_lines(w).join("\n"));
        }
    }
    for r in REDUCE {
        if used.contains(r.name) {
            blocks.push(reduce_lines(r).join("\n"));
        }
    }
    // Byte-permute helpers don't fit the tables above (they permute bytes rather
    // than apply a per-lane op), so each is a fixed self-contained function.
    // `i8x16.swizzle`: index the first vector by each byte of the second, yielding
    // 0 where the (unsigned) index is 16 or more.
    if used.contains("i8x16_swizzle") {
        blocks.push(
            include_str!("rt_src/i8x16_swizzle.rs")
                .trim_end()
                .to_string(),
        );
    }
    // `i8x16.shuffle`: pick each output byte from the 32-byte `a ++ b` window by the
    // constant index vector `idx` (baked in by the caller). A valid module only uses
    // indices `0..32`; any larger index yields 0, keeping the helper panic-free (the
    // transpiler does not pre-validate modules) like the other generated helpers.
    if used.contains("i8x16_shuffle") {
        blocks.push(
            include_str!("rt_src/i8x16_shuffle.rs")
                .trim_end()
                .to_string(),
        );
    }
    // Relaxed fused-multiply-add and dot-product helpers. These are ternary or
    // have differing lane widths with a per-lane clamp, so they fit neither the
    // per-lane table nor the widening table and are written as fixed functions.
    for &(name, elem, bytes, neg) in &[
        ("f32x4_relaxed_madd", "f32", 4, false),
        ("f32x4_relaxed_nmadd", "f32", 4, true),
        ("f64x2_relaxed_madd", "f64", 8, false),
        ("f64x2_relaxed_nmadd", "f64", 8, true),
    ] {
        if used.contains(name) {
            blocks.push(madd_lines(name, elem, bytes, neg).join("\n"));
        }
    }
    // `i16x8.relaxed_dot_i8x16_i7x16_s`: for each i16 lane, sum the two adjacent
    // signed-`i8` products, saturating the sum into `i16`. The second operand is
    // nominally `i7` (its top bit is where the relaxation applies); reading it as a
    // full signed `i8` is one permitted deterministic choice.
    if used.contains("i16x8_relaxed_dot_i8x16_i7x16_s") {
        blocks.push(
            include_str!("rt_src/i16x8_relaxed_dot.rs")
                .trim_end()
                .to_string(),
        );
    }
    // `i32x4.relaxed_dot_i8x16_i7x16_add_s`: each i32 lane sums the four adjacent
    // signed-`i8` products (two saturated `i16` dot results, then widened and added)
    // plus the corresponding `i32` accumulator lane, wrapping like `i32x4.add`.
    if used.contains("i32x4_relaxed_dot_i8x16_i7x16_add_s") {
        blocks.push(
            include_str!("rt_src/i32x4_relaxed_dot_add.rs")
                .trim_end()
                .to_string(),
        );
    }
    let mut out = blocks.join("\n\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// The unsigned integer type holding a full-width lane mask of `bytes` bytes.
fn umask(bytes: u32) -> &'static str {
    match bytes {
        1 => "u8",
        2 => "u16",
        4 => "u32",
        _ => "u64",
    }
}

/// The per-lane result expression in terms of the bound lane values `x` (and
/// `y` for binary lanes, `k` for shifts).
fn combine_expr(lane: &Lane) -> String {
    match lane.combine {
        Combine::Infix(op) => format!("x {op} y"),
        Combine::Method(m) => {
            if matches!(lane.shape, Shape::Binary) {
                format!("x.{m}(y)")
            } else {
                format!("x.{m}()")
            }
        }
        Combine::QuietMethod(m) => {
            debug_assert!(
                matches!(lane.shape, Shape::Unary),
                "QuietMethod is unary-only"
            );
            format!("{{ let r = x.{m}(); if r.is_nan() {{ r + r }} else {{ r }} }}")
        }
        Combine::MinMax { equal, order } => format!(
            "if x.is_nan() || y.is_nan() {{ {elem}::NAN }} \
             else if x == y {{ {equal} }} else if x {order} y {{ x }} else {{ y }}",
            elem = lane.elem,
        ),
        Combine::Expr(e) => e.to_string(),
        Combine::Avgr => format!("(((x as u32) + (y as u32) + 1) >> 1) as {}", lane.elem),
        Combine::Compare(op) => {
            format!("if x {op} y {{ {}::MAX }} else {{ 0 }}", umask(lane.bytes))
        }
        Combine::Shift(op) => format!("x {op} k"),
    }
}

/// The source lines of one lane helper: read each lane as `elem`, combine, and
/// write the result back, iterating over the 16 bytes in `bytes`-wide steps.
fn lane_lines(lane: &Lane, intrinsics: bool) -> Vec<String> {
    let sig = match lane.shape {
        Shape::Unary => "a: u128",
        Shape::Binary => "a: u128, b: u128",
        Shape::Shift => "a: u128, s: i32",
    };
    let mut lines = vec![format!("fn {}({sig}) -> u128 {{", lane.name)];
    let arch = if intrinsics {
        arch_blocks(lane)
    } else {
        Vec::new()
    };
    if arch.is_empty() {
        lines.extend(scalar_body(lane));
    } else {
        // The scalar loop stays as the fallback for every target without an
        // intrinsic path, so the helper compiles (and behaves identically)
        // anywhere.
        for (cfg, body) in &arch {
            lines.push(format!("    #[cfg({cfg})]"));
            lines.push("    {".to_string());
            lines.extend(body.iter().map(|l| format!("        {l}")));
            lines.push("    }".to_string());
        }
        let cfgs = arch
            .iter()
            .map(|(cfg, _)| *cfg)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("    #[cfg(not(any({cfgs})))]"));
        lines.push("    {".to_string());
        lines.extend(scalar_body(lane).into_iter().map(|l| format!("    {l}")));
        lines.push("    }".to_string());
    }
    lines.push("}".to_string());
    lines
}

/// The `cfg` predicates under which the intrinsic paths are emitted. Both name
/// the vector feature explicitly, so a soft-float target without it keeps the
/// scalar fallback.
const CFG_AARCH64: &str = "all(target_arch = \"aarch64\", target_feature = \"neon\")";
const CFG_X86_64: &str = "all(target_arch = \"x86_64\", target_feature = \"sse2\")";
/// SSE4.1 has `roundps`/`roundpd`, which LLVM already uses for the scalar loop,
/// so the SSE2 rounding emulation only helps (and is only emitted) without it.
const CFG_X86_64_NO_SSE41: &str =
    "all(target_arch = \"x86_64\", target_feature = \"sse2\", not(target_feature = \"sse4.1\"))";

/// An intrinsic path for one lane helper on one architecture: `prelude` binds
/// the operands as vectors (empty when `expr` converts them inline), `expr` is
/// the intrinsic call, and `invert` flips the result's bits (`!=`, `<=`, `>=`
/// derived from the opposite compare).
struct ArchOp {
    prelude: String,
    expr: String,
    invert: bool,
}

/// The `core::arch` bodies of a lane helper, each with the `cfg` it applies
/// under; empty when the op has no intrinsic mapping (shifts, float arithmetic
/// that LLVM already vectorizes, ...).
///
/// The only `unsafe` is `transmute` between `u128` and a 128-bit vector plus the
/// intrinsic calls. It is sound because the `cfg` guarantees the target feature
/// (so the intrinsics exist and are not UB), both sides are plain 16-byte
/// data (every bit pattern is valid), and the mapped ops are those whose lane
/// semantics are bit-identical to the scalar loop.
fn arch_blocks(lane: &Lane) -> Vec<(&'static str, Vec<String>)> {
    if lane.elem.starts_with('f') {
        return float_arch_blocks(lane);
    }
    let mut blocks = Vec::new();
    if let Some(op) = neon_op(lane) {
        blocks.push((CFG_AARCH64, arch_body("aarch64", &op)));
    }
    if let Some(op) = sse2_op(lane) {
        blocks.push((CFG_X86_64, arch_body("x86_64", &op)));
    }
    blocks
}

fn arch_body(arch: &str, op: &ArchOp) -> Vec<String> {
    let (not, turbofish) = if op.invert {
        ("!", "::<_, u128>")
    } else {
        ("", "")
    };
    vec![
        format!("use core::arch::{arch}::*;"),
        "use core::mem::transmute as t;".to_string(),
        "// SAFETY: the cfg guarantees the vector feature, and `t` only reinterprets".to_string(),
        "// 16 bytes of plain integer data.".to_string(),
        format!(
            "return {not}unsafe {{ {}{}t{turbofish}({}) }};",
            op.prelude,
            if op.prelude.is_empty() { "" } else { " " },
            op.expr
        ),
    ]
}

/// The float ops LLVM leaves scalar and that a measurement showed worth mapping
/// (`docs/float-simd.md`). A bare intrinsic differs from the scalar loop in NaN
/// bits (and, for SSE2 min/max, in zero signs), which the bodies fix up.
fn float_arch_blocks(lane: &Lane) -> Vec<(&'static str, Vec<String>)> {
    let f32 = lane.bytes == 4;
    let (neon, sse) = if f32 { ("f32", "ps") } else { ("f64", "pd") };
    let neon_ty = if f32 { "float32x4_t" } else { "float64x2_t" };
    let sse_ty = if f32 { "__m128" } else { "__m128d" };
    let elem = lane.elem;
    let neon_body = |binary: bool, statement: String, result: String| {
        let bind = if binary {
            format!("let (a, b): ({neon_ty}, {neon_ty}) = (t(a), t(b));")
        } else {
            format!("let a: {neon_ty} = t(a);")
        };
        float_arch_body("aarch64", neon_ty, vec![bind, statement], &result)
    };
    match &lane.combine {
        Combine::MinMax { order, .. } => {
            // SSE2 min/max return the second operand for two zeros, so both
            // operand orders are combined: OR keeps -0 (min), AND keeps +0 (max).
            let (op, join) = if *order == "<" {
                ("min", "or")
            } else {
                ("max", "and")
            };
            let ordered = if f32 { "u32" } else { "u64" };
            let neon_lines = neon_body(
                true,
                format!("let ordered = vandq_{ordered}(vceqq_{neon}(a, a), vceqq_{neon}(b, b));"),
                format!("vbslq_{neon}(ordered, v{op}q_{neon}(a, b), vdupq_n_{neon}({elem}::NAN))"),
            );
            let sse_lines = float_arch_body(
                "x86_64",
                sse_ty,
                vec![
                    format!("let (a, b): ({sse_ty}, {sse_ty}) = (t(a), t(b));"),
                    format!(
                        "let r = _mm_{join}_{sse}(_mm_{op}_{sse}(a, b), _mm_{op}_{sse}(b, a));"
                    ),
                    format!("let nan = _mm_cmpunord_{sse}(a, b);"),
                ],
                &format!(
                    "_mm_or_{sse}(_mm_andnot_{sse}(nan, r), _mm_and_{sse}(nan, _mm_set1_{sse}({elem}::NAN)))"
                ),
            );
            vec![(CFG_AARCH64, neon_lines), (CFG_X86_64, sse_lines)]
        }
        // x86_64 already uses `sqrtpd`; `f32x4.sqrt` is vectorized everywhere.
        Combine::QuietMethod("sqrt") if !f32 => vec![(
            CFG_AARCH64,
            neon_body(
                false,
                "let r = vsqrtq_f64(a);".to_string(),
                "vbslq_f64(vceqq_f64(r, r), r, vaddq_f64(r, r))".to_string(),
            ),
        )],
        Combine::QuietMethod(method @ ("ceil" | "floor" | "trunc" | "round_ties_even")) => {
            vec![(CFG_X86_64_NO_SSE41, sse2_rounding(f32, method))]
        }
        _ => Vec::new(),
    }
}

/// `ceil`/`floor`/`trunc`/`round_ties_even` in SSE2, which has no rounding
/// instruction. A magnitude below 2^23 (2^52 for `f64`) is rounded through
/// `cvtps2dq` (adding and subtracting 2^52), relying on the default
/// round-to-nearest mode like the scalar `rint`; anything else is already
/// integral, infinite or NaN and only needs its quiet bit. The sign is copied
/// back so that e.g. `ceil(-0.5)` is `-0.0`.
fn sse2_rounding(f32: bool, method: &str) -> Vec<String> {
    let (sse, ty) = if f32 {
        ("ps", "__m128")
    } else {
        ("pd", "__m128d")
    };
    let (limit, quiet) = if f32 {
        ("8388608.0", "f32::from_bits(0x0040_0000)")
    } else {
        (
            "4503599627370496.0",
            "f64::from_bits(0x0008_0000_0000_0000)",
        )
    };
    let nearest = if f32 {
        "_mm_cvtepi32_ps(_mm_cvtps_epi32(m))"
    } else {
        "_mm_sub_pd(_mm_add_pd(m, limit), limit)"
    };
    let mut lines = vec![
        format!("let a: {ty} = t(a);"),
        format!("let sign = _mm_set1_{sse}(-0.0);"),
        format!("let limit = _mm_set1_{sse}({limit});"),
        format!("let m = _mm_andnot_{sse}(sign, a);"),
        format!("let sg = _mm_and_{sse}(sign, a);"),
    ];
    let signed = |v: &str| format!("_mm_or_{sse}({v}, sg)");
    // `r` rounded toward zero, then stepped by one where that moved the wrong way.
    let trunc = if f32 {
        vec!["let r = _mm_cvtepi32_ps(_mm_cvttps_epi32(m));".to_string()]
    } else {
        vec![
            format!("let n = {nearest};"),
            "let r = _mm_sub_pd(n, _mm_and_pd(_mm_cmpgt_pd(n, m), one));".to_string(),
        ]
    };
    match method {
        "round_ties_even" => {
            lines.push(format!("let r = {};", signed(nearest)));
        }
        _ => {
            let step = match method {
                "floor" => Some(("sub", "gt")),
                "ceil" => Some(("add", "lt")),
                _ => None,
            };
            // The `f64` truncation and the floor/ceil step are its only users.
            if !f32 || step.is_some() {
                lines.push(format!("let one = _mm_set1_{sse}(1.0);"));
            }
            lines.extend(trunc);
            lines.push(format!("let r = {};", signed("r")));
            if let Some((step, cmp)) = step {
                lines.push(format!(
                    "let r = {};",
                    signed(&format!(
                        "_mm_{step}_{sse}(r, _mm_and_{sse}(_mm_cmp{cmp}_{sse}(r, a), one))"
                    ))
                ));
            }
        }
    }
    lines.extend([
        format!("let small = _mm_cmplt_{sse}(m, limit);"),
        format!(
            "let big = _mm_or_{sse}(a, _mm_and_{sse}(_mm_cmpunord_{sse}(a, a), _mm_set1_{sse}({quiet})));"
        ),
    ]);
    let result = format!("_mm_or_{sse}(_mm_and_{sse}(small, r), _mm_andnot_{sse}(small, big))");
    float_arch_body("x86_64", ty, lines, &result)
}

/// Wrap the statements of a float intrinsic path and `result`, its final vector
/// expression of type `ty`.
fn float_arch_body(arch: &str, ty: &str, statements: Vec<String>, result: &str) -> Vec<String> {
    let mut lines = vec![
        format!("use core::arch::{arch}::*;"),
        "use core::mem::transmute as t;".to_string(),
        "// SAFETY: the cfg guarantees the vector feature, and `t` only reinterprets".to_string(),
        "// 16 bytes of plain data, every bit pattern of which is valid.".to_string(),
        "return unsafe {".to_string(),
    ];
    lines.extend(statements.iter().map(|l| format!("    {l}")));
    lines.push(format!("    t::<{ty}, u128>({result})"));
    lines.push("};".to_string());
    lines
}

/// A lane's NEON type suffix: `i8` -> `s8`, `u8` -> `u8`.
fn neon_suffix(elem: &str) -> String {
    elem.replacen('i', "s", 1)
}

/// The NEON intrinsic for `lane`, or `None` when it is not a bit-identical
/// integer op (floats, shifts, i64 multiply, popcount, ...).
fn neon_op(lane: &Lane) -> Option<ArchOp> {
    let sfx = neon_suffix(lane.elem);
    let ab = "t(a), t(b)";
    let (name, args, invert) = match (&lane.combine, lane.shape) {
        (Combine::Method("wrapping_add"), _) => ("vaddq", ab, false),
        (Combine::Method("wrapping_sub"), _) => ("vsubq", ab, false),
        // NEON has no 64-bit lane multiply.
        (Combine::Method("wrapping_mul"), _) if lane.bytes < 8 => ("vmulq", ab, false),
        (Combine::Method("wrapping_neg"), _) => ("vnegq", "t(a)", false),
        (Combine::Method("wrapping_abs"), _) => ("vabsq", "t(a)", false),
        (Combine::Method("saturating_add"), _) => ("vqaddq", ab, false),
        (Combine::Method("saturating_sub"), _) => ("vqsubq", ab, false),
        (Combine::Avgr, _) => ("vrhaddq", ab, false),
        (Combine::Method("min"), _) => ("vminq", ab, false),
        (Combine::Method("max"), _) => ("vmaxq", ab, false),
        (Combine::Compare("=="), _) => ("vceqq", ab, false),
        (Combine::Compare("!="), _) => ("vceqq", ab, true),
        // NEON has no unsigned 64-bit ordering compare (wasm has none either).
        (Combine::Compare("<"), _) => ("vcltq", ab, false),
        (Combine::Compare(">"), _) => ("vcgtq", ab, false),
        (Combine::Compare("<="), _) => ("vcleq", ab, false),
        (Combine::Compare(">="), _) => ("vcgeq", ab, false),
        _ => return None,
    };
    Some(ArchOp {
        prelude: String::new(),
        expr: format!("{name}_{sfx}({args})"),
        invert,
    })
}

/// The SSE2 intrinsic for `lane`, or `None` when SSE2 lacks it (64-bit
/// compares, 32-bit multiply, abs, ...), in which case x86_64 keeps the scalar
/// loop.
fn sse2_op(lane: &Lane) -> Option<ArchOp> {
    let bits = lane.bytes * 8;
    let signed = lane.elem.starts_with('i');
    let sfx = if signed { "epi" } else { "epu" };
    let unary = matches!(lane.shape, Shape::Unary);
    let bind = if unary {
        "let a: __m128i = t(a);"
    } else {
        "let (a, b): (__m128i, __m128i) = (t(a), t(b));"
    };
    let plain = |expr: String, invert: bool| ArchOp {
        prelude: bind.to_string(),
        expr,
        invert,
    };
    match &lane.combine {
        Combine::Method("wrapping_add") => Some(plain(format!("_mm_add_epi{bits}(a, b)"), false)),
        Combine::Method("wrapping_sub") => Some(plain(format!("_mm_sub_epi{bits}(a, b)"), false)),
        Combine::Method("wrapping_mul") if lane.bytes == 2 => {
            Some(plain("_mm_mullo_epi16(a, b)".to_string(), false))
        }
        Combine::Method("wrapping_neg") => Some(plain(
            format!("_mm_sub_epi{bits}(_mm_setzero_si128(), a)"),
            false,
        )),
        // SSE2 saturating add/sub exist for 8- and 16-bit lanes only.
        Combine::Method("saturating_add") => {
            Some(plain(format!("_mm_adds_{sfx}{bits}(a, b)"), false))
        }
        Combine::Method("saturating_sub") => {
            Some(plain(format!("_mm_subs_{sfx}{bits}(a, b)"), false))
        }
        Combine::Avgr => Some(plain(format!("_mm_avg_epu{bits}(a, b)"), false)),
        // SSE2 only has unsigned 8-bit and signed 16-bit min/max.
        Combine::Method(m @ ("min" | "max"))
            if matches!((lane.bytes, signed), (1, false) | (2, true)) =>
        {
            Some(plain(format!("_mm_{m}_{sfx}{bits}(a, b)"), false))
        }
        // SSE2 has no 64-bit compare (`pcmpeqq`/`pcmpgtq` are SSE4).
        Combine::Compare(_) if lane.bytes == 8 => None,
        Combine::Compare("==") => Some(plain(format!("_mm_cmpeq_epi{bits}(a, b)"), false)),
        Combine::Compare("!=") => Some(plain(format!("_mm_cmpeq_epi{bits}(a, b)"), true)),
        Combine::Compare(op @ ("<" | ">" | "<=" | ">=")) => {
            // Only a signed greater-than exists: swap operands for `<`/`>=`,
            // invert for `<=`/`>=`, and bias unsigned lanes by the sign bit so
            // the signed compare orders them as unsigned.
            let (x, y) = if matches!(*op, ">" | "<=") {
                ("a", "b")
            } else {
                ("b", "a")
            };
            let invert = matches!(*op, "<=" | ">=");
            let prelude = if signed {
                bind.to_string()
            } else {
                format!(
                    "{bind} let bias = _mm_set1_epi{bits}(i{bits}::MIN); \
                     let (a, b) = (_mm_xor_si128(a, bias), _mm_xor_si128(b, bias));"
                )
            };
            Some(ArchOp {
                prelude,
                expr: format!("_mm_cmpgt_epi{bits}({x}, {y})"),
                invert,
            })
        }
        _ => None,
    }
}

/// The scalar per-lane loop (the body of a helper without intrinsics, or the
/// fallback beside them): read each lane as `elem`, combine, and write the
/// result back, iterating over the 16 bytes in `bytes`-wide steps.
fn scalar_body(lane: &Lane) -> Vec<String> {
    let &Lane {
        elem, bytes, shape, ..
    } = lane;
    let mut lines = vec!["    let a = a.to_le_bytes();".to_string()];
    match shape {
        Shape::Binary => lines.push("    let b = b.to_le_bytes();".to_string()),
        Shape::Shift => lines.push(format!("    let k = (s as u32) % {};", bytes * 8)),
        Shape::Unary => {}
    }
    lines.push("    let mut r = [0u8; 16];".to_string());
    lines.push("    let mut i = 0;".to_string());
    lines.push("    while i < 16 {".to_string());
    lines.push(format!(
        "        let x = {elem}::from_le_bytes(a[i..i + {bytes}].try_into().unwrap());"
    ));
    if matches!(shape, Shape::Binary) {
        lines.push(format!(
            "        let y = {elem}::from_le_bytes(b[i..i + {bytes}].try_into().unwrap());"
        ));
    }
    lines.push(format!(
        "        r[i..i + {bytes}].copy_from_slice(&({}).to_le_bytes());",
        combine_expr(lane)
    ));
    lines.push(format!("        i += {bytes};"));
    lines.push("    }".to_string());
    lines.push("    u128::from_le_bytes(r)".to_string());
    lines
}

/// The per-lane cast `x as out`. A float->float cast (`demote`/`promote`) also
/// quiets a NaN result: the hardware conversion does, but LLVM can fold a
/// promote/demote pair to the identity and leak a signaling NaN (see the scalar
/// `quiet_f32`).
fn lane_cast(in_elem: &str, out_elem: &str) -> String {
    let is_float = |t: &str| t.starts_with('f');
    if is_float(in_elem) && is_float(out_elem) {
        format!("{{ let c = x as {out_elem}; if c.is_nan() {{ c + c }} else {{ c }} }}")
    } else {
        format!("x as {out_elem}")
    }
}

/// The source lines of one width-changing helper. All but `Narrow` are output
/// driven (iterate output lanes, widen source lane(s), write). `Extend` casts
/// each source lane at offset `off` up to `out_elem`. `ExtMul` reads a matching
/// lane from both vectors at `off` and multiplies them widened. `ExtAddPairwise`
/// widens and sums each adjacent lane pair of one vector. `Dot` sums the two
/// adjacent widened products of both vectors, wrapping on overflow. `Narrow` is
/// input driven: it walks both inputs in `in_bytes` steps, saturating each lane
/// into `[min, max]` before casting down, writing the first vector's results to
/// the low 8 bytes and the second's to the high 8. `NarrowZero` is input driven
/// over one vector, casting each lane down (the `as` cast saturates float-to-int)
/// into the low lanes and leaving the upper lanes zero.
fn wide_lines(w: &Wide) -> Vec<String> {
    let &Wide {
        name,
        in_elem,
        out_elem,
        in_bytes,
        out_bytes,
        ..
    } = w;
    // The pairwise kinds (`ExtAddPairwise`, `Dot`) advance two source lanes per
    // output lane.
    let two = 2 * in_bytes;
    match w.kind {
        WideKind::Extend { off } => vec![
            format!("fn {name}(a: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            format!("    let mut s = {off};"),
            "    while o < 16 {".to_string(),
            format!(
                "        let x = {in_elem}::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        r[o..o + {out_bytes}].copy_from_slice(&({}).to_le_bytes());",
                lane_cast(in_elem, out_elem)
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {in_bytes};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
        WideKind::Narrow { min, max } => vec![
            format!("fn {name}(a: u128, b: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let b = b.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            "    let mut s = 0;".to_string(),
            "    while s < 16 {".to_string(),
            format!(
                "        let x = {in_elem}::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        r[o..o + {out_bytes}]\
                 .copy_from_slice(&(x.clamp({min}, {max}) as {out_elem}).to_le_bytes());"
            ),
            format!(
                "        let y = {in_elem}::from_le_bytes(b[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        r[o + 8..o + 8 + {out_bytes}]\
                 .copy_from_slice(&(y.clamp({min}, {max}) as {out_elem}).to_le_bytes());"
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {in_bytes};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
        WideKind::NarrowZero => vec![
            format!("fn {name}(a: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            "    let mut s = 0;".to_string(),
            "    while s < 16 {".to_string(),
            format!(
                "        let x = {in_elem}::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        r[o..o + {out_bytes}].copy_from_slice(&({}).to_le_bytes());",
                lane_cast(in_elem, out_elem)
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {in_bytes};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
        WideKind::ExtMul { off } => vec![
            format!("fn {name}(a: u128, b: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let b = b.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            format!("    let mut s = {off};"),
            "    while o < 16 {".to_string(),
            format!(
                "        let x = {in_elem}::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        let y = {in_elem}::from_le_bytes(b[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        r[o..o + {out_bytes}]\
                 .copy_from_slice(&((x as {out_elem}) * (y as {out_elem})).to_le_bytes());"
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {in_bytes};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
        WideKind::ExtAddPairwise => vec![
            format!("fn {name}(a: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            "    let mut s = 0;".to_string(),
            "    while o < 16 {".to_string(),
            format!(
                "        let x = {in_elem}::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap());"
            ),
            format!(
                "        let y = {in_elem}\
                 ::from_le_bytes(a[s + {in_bytes}..s + {two}].try_into().unwrap());"
            ),
            format!(
                "        r[o..o + {out_bytes}]\
                 .copy_from_slice(&((x as {out_elem}) + (y as {out_elem})).to_le_bytes());"
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {two};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
        WideKind::Dot => vec![
            format!("fn {name}(a: u128, b: u128) -> u128 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let b = b.to_le_bytes();".to_string(),
            "    let mut r = [0u8; 16];".to_string(),
            "    let mut o = 0;".to_string(),
            "    let mut s = 0;".to_string(),
            "    while o < 16 {".to_string(),
            format!(
                "        let a0 = {in_elem}\
                 ::from_le_bytes(a[s..s + {in_bytes}].try_into().unwrap()) as {out_elem};"
            ),
            format!(
                "        let b0 = {in_elem}\
                 ::from_le_bytes(b[s..s + {in_bytes}].try_into().unwrap()) as {out_elem};"
            ),
            format!(
                "        let a1 = {in_elem}\
                 ::from_le_bytes(a[s + {in_bytes}..s + {two}].try_into().unwrap()) as {out_elem};"
            ),
            format!(
                "        let b1 = {in_elem}\
                 ::from_le_bytes(b[s + {in_bytes}..s + {two}].try_into().unwrap()) as {out_elem};"
            ),
            format!(
                "        r[o..o + {out_bytes}]\
                 .copy_from_slice(&(a0 * b0).wrapping_add(a1 * b1).to_le_bytes());"
            ),
            format!("        o += {out_bytes};"),
            format!("        s += {two};"),
            "    }".to_string(),
            "    u128::from_le_bytes(r)".to_string(),
            "}".to_string(),
        ],
    }
}

/// The source lines of one lane-reducing helper. Both read each lane as the
/// signed `elem` in `bytes`-wide steps. `AllTrue` returns 0 as soon as a lane is
/// zero, 1 otherwise. `Bitmask` sets bit `n` of the result from lane `n`'s sign.
fn reduce_lines(r: &Reduce) -> Vec<String> {
    let &Reduce {
        name, elem, bytes, ..
    } = r;
    let read = format!("{elem}::from_le_bytes(a[i..i + {bytes}].try_into().unwrap())");
    match r.kind {
        ReduceKind::AllTrue => vec![
            format!("fn {name}(a: u128) -> i32 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let mut i = 0;".to_string(),
            "    while i < 16 {".to_string(),
            format!("        if {read} == 0 {{"),
            "            return 0;".to_string(),
            "        }".to_string(),
            format!("        i += {bytes};"),
            "    }".to_string(),
            "    1".to_string(),
            "}".to_string(),
        ],
        ReduceKind::Bitmask => vec![
            format!("fn {name}(a: u128) -> i32 {{"),
            "    let a = a.to_le_bytes();".to_string(),
            "    let mut m = 0i32;".to_string(),
            "    let mut i = 0;".to_string(),
            "    while i < 16 {".to_string(),
            format!("        if {read} < 0 {{"),
            format!("            m |= 1 << (i / {bytes});"),
            "        }".to_string(),
            format!("        i += {bytes};"),
            "    }".to_string(),
            "    m".to_string(),
            "}".to_string(),
        ],
    }
}

/// `f32x4`/`f64x2` `relaxed_madd`/`relaxed_nmadd`: a ternary per-lane op computing
/// `a*b + c` (`madd`) or `-(a*b) + c` (`nmadd`). Relaxed SIMD leaves fusion
/// (whether an intermediate rounding occurs) up to the implementation; this picks
/// the unfused form, evaluating `a*b` and the add as ordinary `f32`/`f64` ops.
fn madd_lines(name: &str, elem: &str, bytes: usize, neg: bool) -> Vec<String> {
    let prod = if neg { "-(x * y)" } else { "x * y" };
    vec![
        format!("fn {name}(a: u128, b: u128, c: u128) -> u128 {{"),
        "    let a = a.to_le_bytes();".to_string(),
        "    let b = b.to_le_bytes();".to_string(),
        "    let c = c.to_le_bytes();".to_string(),
        "    let mut r = [0u8; 16];".to_string(),
        "    let mut i = 0;".to_string(),
        "    while i < 16 {".to_string(),
        format!("        let x = {elem}::from_le_bytes(a[i..i + {bytes}].try_into().unwrap());"),
        format!("        let y = {elem}::from_le_bytes(b[i..i + {bytes}].try_into().unwrap());"),
        format!("        let z = {elem}::from_le_bytes(c[i..i + {bytes}].try_into().unwrap());"),
        format!("        r[i..i + {bytes}].copy_from_slice(&({prod} + z).to_le_bytes());"),
        format!("        i += {bytes};"),
        "    }".to_string(),
        "    u128::from_le_bytes(r)".to_string(),
        "}".to_string(),
    ]
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]
mod tests {
    use super::*;

    #[test]
    fn is_helper_accepts_each_table_and_the_fixed_names_only() {
        // Each table is checked on its own, so dropping one lookup is caught.
        assert!(LANE.iter().all(|l| is_helper(l.name)));
        assert!(WIDE.iter().all(|w| is_helper(w.name)));
        assert!(REDUCE.iter().all(|r| is_helper(r.name)));
        assert!(FIXED.iter().all(|f| is_helper(f)));
        assert!(!is_helper("no_such_helper"));
        assert!(!is_helper(""));
    }

    #[test]
    fn rendered_helpers_end_in_one_newline_and_none_renders_empty() {
        assert_eq!(render_simd_helpers(&HashSet::new(), false), "");
        let out = render_simd_helpers(&HashSet::from(["i8x16_swizzle"]), false);
        assert!(out.ends_with("}\n") && !out.ends_with("\n\n"), "{out:?}");
        let two = render_simd_helpers(&HashSet::from(["i8x16_swizzle", "i8x16_shuffle"]), false);
        assert!(two.contains("}\n\nfn "), "{two:?}");
    }

    #[test]
    fn lane_masks_are_as_wide_as_the_lane() {
        assert_eq!(umask(1), "u8");
        assert_eq!(umask(2), "u16");
        assert_eq!(umask(4), "u32");
        assert_eq!(umask(8), "u64");
    }

    /// The `return ...;` line of `name`'s intrinsic block under `cfg`, if it has one.
    fn intrinsic_return(name: &str, cfg: &str) -> Option<String> {
        let lane = LANE.iter().find(|l| l.name == name)?;
        let blocks = arch_blocks(lane);
        let (_, body) = blocks.iter().find(|(c, _)| *c == cfg)?;
        body.iter().find(|l| l.starts_with("return ")).cloned()
    }

    /// Asserts the block is one unsafe return of `call`, bit-inverted iff `inverted`.
    fn assert_intrinsic(name: &str, cfg: &str, call: &str, inverted: bool) {
        let line = intrinsic_return(name, cfg)
            .unwrap_or_else(|| panic!("{name} has no intrinsic path under {cfg}"));
        let head = if inverted {
            "return !unsafe {"
        } else {
            "return unsafe {"
        };
        assert!(line.starts_with(head), "{name}: {line}");
        assert!(line.contains(call), "{name}: expected `{call}` in {line}");
    }

    #[test]
    fn neon_maps_each_integer_op_to_its_intrinsic_on_the_lane_type() {
        let cases = [
            ("i8x16_add", "vaddq_s8(t(a), t(b))", false),
            ("i64x2_add", "vaddq_s64(t(a), t(b))", false),
            ("i16x8_sub", "vsubq_s16(t(a), t(b))", false),
            ("i64x2_sub", "vsubq_s64(t(a), t(b))", false),
            ("i16x8_mul", "vmulq_s16(t(a), t(b))", false),
            ("i32x4_mul", "vmulq_s32(t(a), t(b))", false),
            ("i16x8_neg", "vnegq_s16(t(a))", false),
            ("i64x2_neg", "vnegq_s64(t(a))", false),
            ("i32x4_abs", "vabsq_s32(t(a))", false),
            ("i64x2_abs", "vabsq_s64(t(a))", false),
            ("i8x16_add_sat_u", "vqaddq_u8(t(a), t(b))", false),
            ("i16x8_add_sat_s", "vqaddq_s16(t(a), t(b))", false),
            ("i8x16_sub_sat_s", "vqsubq_s8(t(a), t(b))", false),
            ("i16x8_sub_sat_u", "vqsubq_u16(t(a), t(b))", false),
            ("i8x16_avgr_u", "vrhaddq_u8(t(a), t(b))", false),
            ("i16x8_avgr_u", "vrhaddq_u16(t(a), t(b))", false),
            ("i8x16_min_s", "vminq_s8(t(a), t(b))", false),
            ("i32x4_max_u", "vmaxq_u32(t(a), t(b))", false),
            ("i8x16_eq", "vceqq_s8(t(a), t(b))", false),
            ("i64x2_eq", "vceqq_s64(t(a), t(b))", false),
            ("i32x4_ne", "vceqq_s32(t(a), t(b))", true),
            ("i64x2_ne", "vceqq_s64(t(a), t(b))", true),
            ("i8x16_lt_s", "vcltq_s8(t(a), t(b))", false),
            ("i16x8_lt_u", "vcltq_u16(t(a), t(b))", false),
            ("i32x4_gt_s", "vcgtq_s32(t(a), t(b))", false),
            ("i8x16_gt_u", "vcgtq_u8(t(a), t(b))", false),
            ("i16x8_le_s", "vcleq_s16(t(a), t(b))", false),
            ("i32x4_le_u", "vcleq_u32(t(a), t(b))", false),
            ("i8x16_ge_s", "vcgeq_s8(t(a), t(b))", false),
            ("i16x8_ge_u", "vcgeq_u16(t(a), t(b))", false),
        ];
        for (name, call, inverted) in cases {
            assert_intrinsic(name, CFG_AARCH64, call, inverted);
        }
    }

    #[test]
    fn neon_has_no_path_where_the_instruction_does_not_exist() {
        // No 64-bit lane multiply; popcount and the Q15 multiply are not one instruction.
        for name in ["i64x2_mul", "i8x16_popcnt", "i16x8_q15mulr_sat_s"] {
            assert_eq!(intrinsic_return(name, CFG_AARCH64), None, "{name}");
        }
    }

    #[test]
    fn sse2_sizes_the_intrinsic_by_lane_width_in_bits() {
        let cases = [
            ("i8x16_add", "_mm_add_epi8(a, b)", false),
            ("i16x8_add", "_mm_add_epi16(a, b)", false),
            ("i32x4_add", "_mm_add_epi32(a, b)", false),
            ("i64x2_add", "_mm_add_epi64(a, b)", false),
            ("i8x16_sub", "_mm_sub_epi8(a, b)", false),
            ("i64x2_sub", "_mm_sub_epi64(a, b)", false),
            ("i16x8_mul", "_mm_mullo_epi16(a, b)", false),
            ("i8x16_neg", "_mm_sub_epi8(_mm_setzero_si128(), a)", false),
            ("i32x4_neg", "_mm_sub_epi32(_mm_setzero_si128(), a)", false),
            ("i8x16_add_sat_s", "_mm_adds_epi8(a, b)", false),
            ("i16x8_add_sat_u", "_mm_adds_epu16(a, b)", false),
            ("i8x16_sub_sat_u", "_mm_subs_epu8(a, b)", false),
            ("i16x8_sub_sat_s", "_mm_subs_epi16(a, b)", false),
            ("i8x16_avgr_u", "_mm_avg_epu8(a, b)", false),
            ("i16x8_avgr_u", "_mm_avg_epu16(a, b)", false),
            ("i8x16_min_u", "_mm_min_epu8(a, b)", false),
            ("i16x8_max_s", "_mm_max_epi16(a, b)", false),
            ("i8x16_eq", "_mm_cmpeq_epi8(a, b)", false),
            ("i32x4_eq", "_mm_cmpeq_epi32(a, b)", false),
            ("i16x8_ne", "_mm_cmpeq_epi16(a, b)", true),
            ("i32x4_ne", "_mm_cmpeq_epi32(a, b)", true),
        ];
        for (name, call, inverted) in cases {
            assert_intrinsic(name, CFG_X86_64, call, inverted);
        }
    }

    #[test]
    fn sse2_derives_ordering_compares_from_signed_greater_than() {
        // `<`/`>=` swap the operands, `<=`/`>=` invert the mask.
        let cases = [
            ("i8x16_gt_s", "_mm_cmpgt_epi8(a, b)", false),
            ("i16x8_lt_s", "_mm_cmpgt_epi16(b, a)", false),
            ("i32x4_le_s", "_mm_cmpgt_epi32(a, b)", true),
            ("i8x16_ge_s", "_mm_cmpgt_epi8(b, a)", true),
        ];
        for (name, call, inverted) in cases {
            assert_intrinsic(name, CFG_X86_64, call, inverted);
            let line = intrinsic_return(name, CFG_X86_64).unwrap();
            assert!(!line.contains("bias"), "signed lanes need no bias: {line}");
        }
        // Unsigned lanes flip the sign bit of both operands first.
        for (name, call, inverted, bits) in [
            ("i8x16_lt_u", "_mm_cmpgt_epi8(b, a)", false, 8),
            ("i16x8_gt_u", "_mm_cmpgt_epi16(a, b)", false, 16),
            ("i32x4_ge_u", "_mm_cmpgt_epi32(b, a)", true, 32),
        ] {
            assert_intrinsic(name, CFG_X86_64, call, inverted);
            let line = intrinsic_return(name, CFG_X86_64).unwrap();
            assert!(
                line.contains(&format!("_mm_set1_epi{bits}(i{bits}::MIN)")),
                "{line}"
            );
        }
    }

    #[test]
    fn sse2_has_no_path_where_the_instruction_is_sse4_or_absent() {
        for name in [
            "i64x2_eq",
            "i64x2_ne",
            "i64x2_lt_s",
            "i64x2_ge_s",
            "i32x4_mul",
            "i64x2_mul",
            "i8x16_abs",
            "i32x4_abs",
            "i8x16_popcnt",
            // `pminsb`/`pminuw`/`pminsd`/... are SSE4.1.
            "i8x16_min_s",
            "i16x8_min_u",
            "i32x4_max_s",
        ] {
            assert_eq!(intrinsic_return(name, CFG_X86_64), None, "{name}");
        }
    }

    /// The whole intrinsic block of `name` under `cfg`, if it has one.
    fn intrinsic_block(name: &str, cfg: &str) -> Option<String> {
        let lane = LANE.iter().find(|l| l.name == name)?;
        let blocks = arch_blocks(lane);
        let (_, body) = blocks.iter().find(|(c, _)| *c == cfg)?;
        Some(body.join("\n"))
    }

    #[test]
    fn float_min_max_have_a_path_on_both_architectures() {
        for (name, neon, sse2) in [
            ("f32x4_min", "vminq_f32", "_mm_min_ps"),
            ("f32x4_max", "vmaxq_f32", "_mm_max_ps"),
            ("f64x2_min", "vminq_f64", "_mm_min_pd"),
            ("f64x2_max", "vmaxq_f64", "_mm_max_pd"),
        ] {
            for (cfg, call) in [(CFG_AARCH64, neon), (CFG_X86_64, sse2)] {
                let block = intrinsic_block(name, cfg).unwrap();
                assert!(block.contains(call), "{name}: {block}");
            }
        }
    }

    #[test]
    fn f64_sqrt_has_a_neon_path_only() {
        let block = intrinsic_block("f64x2_sqrt", CFG_AARCH64).unwrap();
        assert!(block.contains("vsqrtq_f64"), "{block}");
        assert_eq!(intrinsic_block("f64x2_sqrt", CFG_X86_64), None);
    }

    #[test]
    fn rounding_has_a_path_only_on_x86_64_without_sse41() {
        for op in ["ceil", "floor", "trunc", "nearest"] {
            for shape in ["f32x4", "f64x2"] {
                let name = format!("{shape}_{op}");
                assert!(
                    intrinsic_block(&name, CFG_X86_64_NO_SSE41).is_some(),
                    "{name}"
                );
                assert_eq!(intrinsic_block(&name, CFG_X86_64), None, "{name}");
                assert_eq!(intrinsic_block(&name, CFG_AARCH64), None, "{name}");
            }
        }
    }

    // An unused binding would fail a `-D warnings` build of the generated code.
    #[test]
    fn rounding_binds_one_only_when_it_uses_it() {
        for op in ["ceil", "floor", "trunc", "nearest"] {
            for shape in ["f32x4", "f64x2"] {
                let name = format!("{shape}_{op}");
                let block = intrinsic_block(&name, CFG_X86_64_NO_SSE41).unwrap();
                let binds = block.contains("let one =");
                let uses = block.contains(", one)");
                assert_eq!(binds, uses, "{name}: {block}");
            }
        }
    }

    #[test]
    fn float_ops_without_a_measured_gain_keep_the_scalar_loop() {
        for name in [
            "f32x4_add",
            "f64x2_add",
            "f32x4_sqrt",
            "f32x4_pmin",
            "f64x2_div",
        ] {
            let lane = LANE.iter().find(|l| l.name == name).unwrap();
            assert!(arch_blocks(lane).is_empty(), "{name}");
        }
    }
}
