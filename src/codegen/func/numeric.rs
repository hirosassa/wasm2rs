use wasmparser::ValType;

use super::super::{
    Rt, Val, condition_code, i32_literal, i64_literal, rt_name, rust_type, unsigned_type,
};
use crate::TranspileError;

impl<'a> super::FuncGen<'a> {
    // ----- constants -------------------------------------------------------

    /// Push an `i32.const`: `i32::MIN` needs the associated constant (see
    /// [`i32_literal`]), every other value is a plain suffixed literal.
    pub(super) fn const_i32(&mut self, value: i32) {
        self.push(Val {
            code: i32_literal(value),
            ty: ValType::I32,
            stable: true,
            may_trap: false,
        });
    }

    /// Push an `i64.const` (mirrors [`const_i32`](Self::const_i32)).
    pub(super) fn const_i64(&mut self, value: i64) {
        self.push(Val {
            code: i64_literal(value),
            ty: ValType::I64,
            stable: true,
            may_trap: false,
        });
    }

    /// Push an `f32.const` from its exact bit pattern, so NaN/inf round-trip.
    pub(super) fn const_f32(&mut self, bits: u32) {
        self.push(Val {
            code: format!("f32::from_bits({bits}u32)"),
            ty: ValType::F32,
            stable: true,
            may_trap: false,
        });
    }

    /// Push an `f64.const` from its exact bit pattern (see
    /// [`const_f32`](Self::const_f32)).
    pub(super) fn const_f64(&mut self, bits: u64) {
        self.push(Val {
            code: format!("f64::from_bits({bits}u64)"),
            ty: ValType::F64,
            stable: true,
            may_trap: false,
        });
    }

    // ----- numeric operators -----------------------------------------------
    pub(super) fn binop_method(&mut self, method: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        // Arithmetic/bitwise results keep the operand type (i32 or i64). The
        // receiver is parenthesised: a bare negative-constant receiver such as
        // `-2i32` would otherwise bind as `-(2i32.method(..))`, because a method
        // call has higher precedence than unary minus in Rust.
        self.push_combined(
            // `concat` sizes the buffer exactly up front, unlike `format!`.
            ["(", &lhs.code, ").", method, "(", &rhs.code, ")"].concat(),
            lhs.ty,
            &[&lhs, &rhs],
        )
    }

    pub(super) fn binop_infix(&mut self, op: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        self.push_combined(
            ["(", &lhs.code, " ", op, " ", &rhs.code, ")"].concat(),
            lhs.ty,
            &[&lhs, &rhs],
        )
    }

    pub(super) fn compare_zero(&mut self) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.push_combined(format!("i32::from({} == 0)", a.code), ValType::I32, &[&a])
    }

    pub(super) fn compare_signed(&mut self, op: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        self.push_combined(
            format!("i32::from({} {op} {})", lhs.code, rhs.code),
            ValType::I32,
            &[&lhs, &rhs],
        )
    }

    pub(super) fn compare_unsigned(&mut self, op: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        // The operands are reinterpreted as the unsigned integer of their width.
        let unsigned = unsigned_type(lhs.ty)?;
        self.push_combined(
            format!(
                "i32::from(({} as {unsigned}) {op} ({} as {unsigned}))",
                lhs.code, rhs.code
            ),
            ValType::I32,
            &[&lhs, &rhs],
        )
    }

    /// A shift or rotate: `(lhs).method(rhs as u32)`. `wrapping_shl`/`wrapping_shr`
    /// and `rotate_left`/`rotate_right` all take the count mod the bit width, so
    /// this matches wasm's masked shift/rotate count for both i32 and i64. The
    /// receiver is parenthesised so a negative-constant `lhs` (e.g. the `-2` in
    /// dlmalloc's `map & rotl(-2, idx)` bin-map clears) lowers as
    /// `(-2i32).rotate_left(..)` rather than `-(2i32.rotate_left(..))` — rotation
    /// does not commute with negation, so the unparenthesised form miscompiles.
    pub(super) fn shift_op(&mut self, method: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        self.push_combined(
            format!("({}).{method}({} as u32)", lhs.code, rhs.code),
            lhs.ty,
            &[&lhs, &rhs],
        )
    }

    /// Bind a possibly-trapping expression (integer div/rem) to a temporary at
    /// exactly this program point, so the trap fires in program order and is
    /// not lost if the value is later dropped or skipped by a branch. Pushes
    /// the resulting stable temporary. This mirrors how `call`/`memory_grow`
    /// materialise their side-effecting results.
    ///
    /// Operands still on the stack were pushed before `code`'s own operands, so
    /// any that can trap are frozen first: wasm runs them before this op, and
    /// which trap fires depends on that order. Pure deferred reads stay inline.
    pub(super) fn materialize(&mut self, code: String, ty: ValType) -> Result<(), TranspileError> {
        self.freeze_trapping()?;
        let name = self.fresh_temp();
        self.line(format!(
            "let {name}: {} = {code};",
            rust_type(ty, self.ctx.type_kinds)?
        ));
        self.push(Val {
            code: name,
            ty,
            stable: true,
            may_trap: false,
        });
        Ok(())
    }

    /// Push a div/rem result: inline when the divisor is a constant that can
    /// never trap (see [`const_divisor`]), otherwise pinned by `materialize`.
    /// `signed` also rules out `-1`, which makes `iN::MIN / -1` overflow.
    fn push_div_rem(
        &mut self,
        code: String,
        lhs: &Val,
        rhs: &Val,
        signed: bool,
    ) -> Result<(), TranspileError> {
        match const_divisor(rhs) {
            Some(d) if d != 0 && !(signed && d == -1) => {
                self.push_combined(code, lhs.ty, &[lhs, rhs])
            }
            _ => self.materialize(code, lhs.ty),
        }
    }

    /// Signed division. Rust's `/` panics on both a zero divisor and
    /// `iN::MIN / -1`, matching the two wasm `div_s` traps.
    pub(super) fn div_signed(&mut self) -> Result<(), TranspileError> {
        if self.ctx.typed_traps {
            return self.typed_div_rem(Rt::I32DivS, Rt::I64DivS, true);
        }
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        // Parenthesised: this can now be inlined next to a higher-precedence `as`.
        let code = format!("({} / {})", lhs.code, rhs.code);
        self.push_div_rem(code, &lhs, &rhs, true)
    }

    /// Signed remainder. `wrapping_rem` panics on a zero divisor and yields 0
    /// for `iN::MIN % -1`, matching wasm `rem_s`.
    pub(super) fn rem_signed(&mut self) -> Result<(), TranspileError> {
        if self.ctx.typed_traps {
            return self.typed_div_rem(Rt::I32RemS, Rt::I64RemS, true);
        }
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        let code = format!("({}).wrapping_rem({})", lhs.code, rhs.code);
        self.push_div_rem(code, &lhs, &rhs, true)
    }

    /// Unsigned division (`op` = `/`) or remainder (`op` = `%`): reinterpret both
    /// operands as the unsigned integer of their width, apply `op` (which panics
    /// on a zero divisor), then reinterpret back to the signed type.
    pub(super) fn div_rem_unsigned(&mut self, op: &str) -> Result<(), TranspileError> {
        if self.ctx.typed_traps {
            return if op == "/" {
                self.typed_div_rem(Rt::I32DivU, Rt::I64DivU, false)
            } else {
                self.typed_div_rem(Rt::I32RemU, Rt::I64RemU, false)
            };
        }
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        let unsigned = unsigned_type(lhs.ty)?;
        let signed = rust_type(lhs.ty, self.ctx.type_kinds)?;
        let code = format!(
            "(({} as {unsigned}) {op} ({} as {unsigned})) as {signed}",
            lhs.code, rhs.code
        );
        self.push_div_rem(code, &lhs, &rhs, false)
    }

    /// Division/remainder under `typed_traps`: a call to the explicit-check helper of
    /// the operand width (`i32` or `i64` variant), so the trap is a typed payload
    /// rather than one of Rust's built-in `/` panics. Materialised like the
    /// untyped form unless the divisor is a trap-free constant.
    fn typed_div_rem(&mut self, rt32: Rt, rt64: Rt, signed: bool) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        let rt = if lhs.ty == ValType::I64 { rt64 } else { rt32 };
        self.used_rt.insert(rt);
        let code = format!("{}({}, {})", rt_name(rt), lhs.code, rhs.code);
        self.push_div_rem(code, &lhs, &rhs, signed)
    }

    /// A logical (unsigned) shift right: shift the unsigned reinterpretation so
    /// the high bits fill with zero, then reinterpret back to the signed type.
    /// Shifts do not trap, so the value stays a (stable) inline expression.
    pub(super) fn unsigned_shift(&mut self, method: &str) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        let unsigned = unsigned_type(lhs.ty)?;
        let signed = rust_type(lhs.ty, self.ctx.type_kinds)?;
        self.push_combined(
            format!(
                "(({} as {unsigned}).{method}({} as u32) as {signed})",
                lhs.code, rhs.code
            ),
            lhs.ty,
            &[&lhs, &rhs],
        )
    }

    /// A binary call to a free-function runtime helper `name(lhs, rhs)` (used
    /// for float `min`/`max`, whose wasm semantics differ from Rust's). The
    /// helpers are pure, so the result stays stable when both operands are.
    pub(super) fn call_rt_binop(&mut self, rt: Rt) -> Result<(), TranspileError> {
        let rhs = self.pop()?;
        let lhs = self.pop()?;
        self.used_rt.insert(rt);
        self.push_combined(
            format!("{}({}, {})", rt_name(rt), lhs.code, rhs.code),
            lhs.ty,
            &[&lhs, &rhs],
        )
    }

    /// A wide-arithmetic operator: the pure helper `rt` takes two i64 operands (four for add/sub) and
    /// returns the `(lo, hi)` pair, bound to two temporaries at this point (as a
    /// multi-value call is) so `hi` ends up on top of the stack.
    pub(super) fn call_rt_wide(&mut self, rt: Rt) -> Result<(), TranspileError> {
        let arity = if matches!(rt, Rt::I64Add128 | Rt::I64Sub128) {
            4
        } else {
            2
        };
        // Binding the call to a line evaluates its operands here; pin earlier deferred
        // (possibly trapping) operands first so wasm's evaluation order holds.
        self.freeze_survivors(arity)?;
        let mut args = Vec::with_capacity(arity);
        for _ in 0..arity {
            args.push(self.pop()?);
        }
        args.reverse();
        let args: Vec<&str> = args.iter().map(|a| a.code.as_str()).collect();
        self.used_rt.insert(rt);
        let (prefix, temps) = self.result_binding(&[ValType::I64, ValType::I64])?;
        self.line([prefix.as_str(), rt_name(rt), "(", &args.join(", "), ");"].concat());
        self.push_temps(temps);
        Ok(())
    }

    /// A unary call to a pure free-function runtime helper `name(operand)`
    /// yielding `result_ty` (used for the lane-splat helpers). The helper is
    /// pure, so the result stays stable when the operand is.
    pub(super) fn call_rt_unop(
        &mut self,
        rt: Rt,
        result_ty: ValType,
    ) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.used_rt.insert(rt);
        self.push_combined(format!("{}({})", rt_name(rt), a.code), result_ty, &[&a])
    }

    /// A unary call to a possibly-trapping runtime helper (the non-saturating
    /// float->int truncations, which trap on NaN or an out-of-range operand).
    /// Like div/rem the result is materialised here so the trap fires in
    /// program order rather than being lost if the value is later dropped.
    pub(super) fn call_rt_unop_trapping(
        &mut self,
        rt: Rt,
        ty: ValType,
    ) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.used_rt.insert(rt);
        self.materialize(format!("{}({})", rt_name(rt), a.code), ty)
    }

    /// A float rounding op (`floor`/`ceil`/`trunc`/`round_ties_even`): the
    /// method call wrapped in the quieting helper, so a NaN result is always
    /// quiet regardless of the host's rounding implementation.
    pub(super) fn unop_round(&mut self, method: &str) -> Result<(), TranspileError> {
        let a = self.pop()?;
        let rt = quiet_rt(a.ty);
        self.used_rt.insert(rt);
        self.push_combined(
            format!("{}(({}).{method}())", rt_name(rt), a.code),
            a.ty,
            &[&a],
        )
    }

    /// A unary method call `(operand).method()` (float math like `abs`, `sqrt`).
    /// The receiver is parenthesised so a negative-constant operand does not bind
    /// as `-(lit.method())` (a method call outranks unary minus in Rust).
    pub(super) fn unop_method(&mut self, method: &str) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.push_combined(format!("({}).{method}()", a.code), a.ty, &[&a])
    }

    /// wasm's bit-counting unary ops (`clz`/`ctz`/`popcnt`). Rust's
    /// `leading_zeros`/`trailing_zeros`/`count_ones` match wasm's semantics
    /// exactly — including `clz(0)` and `ctz(0)` returning the full width — but
    /// return `u32`, so the count is cast back to the operand's integer type.
    pub(super) fn bit_count(&mut self, ty: ValType, method: &str) -> Result<(), TranspileError> {
        let target = rust_type(ty, self.ctx.type_kinds)?;
        // Parenthesise the receiver: a negative-constant operand must lower as
        // `(-2i32).leading_zeros()`, not `-(2i32.leading_zeros())`.
        self.convert(ty, |x| format!("(({x}).{method}() as {target})"))
    }

    /// Floating-point negation, parenthesised so it composes as a subexpression.
    pub(super) fn unop_neg(&mut self) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.push_combined(format!("(-{})", a.code), a.ty, &[&a])
    }

    /// A unary numeric conversion: pop one operand, build the converted
    /// expression from its code via `make`, and push it with `result_ty`. Used
    /// for wrap/extend, int<->float conversions, demote/promote, reinterpret
    /// and the saturating truncations — all pure and non-trapping.
    pub(super) fn convert(
        &mut self,
        result_ty: ValType,
        make: impl FnOnce(&str) -> String,
    ) -> Result<(), TranspileError> {
        let a = self.pop()?;
        self.push_combined(make(&a.code), result_ty, &[&a])
    }

    /// A single `operand as target` cast (`target` is the Rust primitive name),
    /// pushing the result as `result_ty`.
    pub(super) fn cast_as(
        &mut self,
        result_ty: ValType,
        target: &str,
    ) -> Result<(), TranspileError> {
        self.convert(result_ty, |x| format!("({x} as {target})"))
    }

    /// A float->float cast (`demote`/`promote`) whose NaN result is quieted. The
    /// hardware conversion quiets a signaling NaN, but LLVM folds
    /// `(x as f64) as f32` to `x`, leaking the signaling NaN (seen on x86_64), so
    /// the quiet bit is set explicitly. Non-NaN results are untouched.
    pub(super) fn cast_quieted(
        &mut self,
        result_ty: ValType,
        target: &str,
    ) -> Result<(), TranspileError> {
        let rt = quiet_rt(result_ty);
        self.used_rt.insert(rt);
        self.convert(result_ty, |x| format!("{}(({x} as {target}))", rt_name(rt)))
    }

    /// A cast that first reinterprets `operand as via` and then casts the result
    /// `as target`. Used for unsigned int<->float conversions and byte/half-word
    /// sign extension.
    pub(super) fn cast_through(
        &mut self,
        result_ty: ValType,
        via: &str,
        target: &str,
    ) -> Result<(), TranspileError> {
        self.convert(result_ty, |x| format!("(({x} as {via}) as {target})"))
    }

    /// A float->int reinterpret: read the operand's raw bits and cast them to the
    /// signed integer `target` of the same width.
    pub(super) fn reinterpret(
        &mut self,
        result_ty: ValType,
        target: &str,
    ) -> Result<(), TranspileError> {
        self.convert(result_ty, |x| format!("({x}.to_bits() as {target})"))
    }

    /// Return `val` unchanged, unless evaluating it can trap: then bind it to a
    /// `let` temp now so the trap happens even if the value is later discarded.
    pub(super) fn evaluated(&mut self, val: Val) -> Result<Val, TranspileError> {
        if !val.may_trap {
            return Ok(val);
        }
        self.materialize(val.code, val.ty)?;
        self.pop()
    }

    pub(super) fn select(&mut self) -> Result<(), TranspileError> {
        let cond = self.pop()?;
        let b = self.pop()?;
        let a = self.pop()?;
        // Both operands are evaluated in wasm, whatever the condition picks. An
        // operand that can trap would vanish with the arm that is not taken, so
        // run it into a temp first (in operand order).
        let a = self.evaluated(a)?;
        let b = self.evaluated(b)?;
        // Each arm consumes its operand by value, so a `GcRef` arm must clone
        // (see `move_val`): the arms may read the same live local place, and a
        // moved handle could not be read again afterwards.
        let (a_code, b_code) = (self.move_val(&a)?, self.move_val(&b)?);
        // Parenthesised so the `if` expression composes safely when this value
        // is later embedded in a larger expression (e.g. as an operator arm).
        self.push_combined(
            format!(
                "(if {} {{ {a_code} }} else {{ {b_code} }})",
                condition_code(&cond.code),
            ),
            a.ty,
            &[&cond, &a, &b],
        )
    }
}

/// The NaN-quieting runtime helper for a float type.
fn quiet_rt(ty: ValType) -> Rt {
    if ty == ValType::F32 {
        Rt::QuietF32
    } else {
        Rt::QuietF64
    }
}

/// The value of `v` if it is exactly an `iN.const` literal as rendered by
/// `i32_literal`/`i64_literal`. `iN::MIN` renders as an associated constant and
/// is deliberately not recognised: it stays on the (always safe) trapping path.
fn const_divisor(v: &Val) -> Option<i64> {
    v.code
        .strip_suffix("i32")
        .or_else(|| v.code.strip_suffix("i64"))?
        .parse()
        .ok()
}
