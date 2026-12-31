/// The payload of a trap raised by a runtime helper (`typed_traps`). It is raised
/// with `resume_unwind`, so downcast the `catch_unwind` payload to recognise it.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsTrap {
    InvalidConversionToInteger,
    IntegerOverflow,
    IntegerDivideByZero,
}
impl ::std::fmt::Display for Wasm2RsTrap {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(match self {
            Wasm2RsTrap::InvalidConversionToInteger => "invalid conversion to integer",
            Wasm2RsTrap::IntegerOverflow => "integer overflow",
            Wasm2RsTrap::IntegerDivideByZero => "integer divide by zero",
        })
    }
}
impl ::std::error::Error for Wasm2RsTrap {}

#[cold]
#[inline(never)]
fn trap_invalid_conversion() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::InvalidConversionToInteger))
}

#[cold]
#[inline(never)]
fn trap_integer_overflow() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::IntegerOverflow))
}

#[cold]
#[inline(never)]
fn trap_integer_divide_by_zero() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::IntegerDivideByZero))
}

#[inline(always)]
fn i64_div_s(a: i64, b: i64) -> i64 {
    if b == 0 {
        trap_integer_divide_by_zero();
    }
    if a == i64::MIN && b == -1 {
        trap_integer_overflow();
    }
    a.wrapping_div(b)
}

fn i32_trunc_f64_s(x: f64) -> i32 {
    if x.is_nan() {
        trap_invalid_conversion();
    }
    if !(x > -2147483649.0f64 && x < 2147483648.0f64) {
        trap_integer_overflow();
    }
    x as i32
}

/// Why a call under [`wasm2rs_catch`] failed.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsError {
    /// The guest trapped.
    Trap(Wasm2RsTrap),
}
impl ::std::fmt::Display for Wasm2RsError {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        match self {
            Wasm2RsError::Trap(trap) => ::std::fmt::Display::fmt(trap, f),
        }
    }
}
impl ::std::error::Error for Wasm2RsError {}

/// Runs `f`, such as `|| Instance::new(host)` or `|| instance.func0()`, and
/// returns a trap of the guest or an exception it did not catch as `Err`. Any
/// other panic (of a host function, or a bug) resumes unwinding.
///
/// An `Instance` whose call failed is not rolled back: its memory and globals
/// (the shadow stack pointer among them) stay as the guest left them, so drop
/// it. `proc_exit`, a trap on a spawned thread and a native stack overflow end
/// the process instead; nothing is caught under `panic = "abort"`.
#[allow(dead_code)]
pub fn wasm2rs_catch<R>(f: impl FnOnce() -> R) -> Result<R, Wasm2RsError> {
    let payload = match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(f)) {
        Ok(value) => return Ok(value),
        Err(payload) => payload,
    };
    let payload = match payload.downcast::<Wasm2RsTrap>() {
        Ok(trap) => return Err(Wasm2RsError::Trap(*trap)),
        Err(other) => other,
    };
    ::std::panic::resume_unwind(payload)
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func0(l0: i32) -> i32 {
    let (mut l1, mut l2): (i32, i32) = (0, 0);
    'l0: {
        'l1: loop {
            if (l1 as u32) >= (l0 as u32) { break 'l0; }
            l1 = (l1).wrapping_add(1i32);
            l2 = (l2).wrapping_add(l1);
            continue 'l1;
        }
    }
    l2
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func1(l0: i64, l1: i64) -> i64 {
    let mut v0: i64 = 0;
    if l1 == 0 {
        v0 = (l0).rotate_left(7i64 as u32);
    } else {
        let v1: i64 = i64_div_s(l0, l1);
        v0 = v1;
    }
    v0
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func2(l0: f64) -> i32 {
    let v0: i32 = i32_trunc_f64_s(if l0 < f64::from_bits(0u64) { f64::from_bits(0u64) } else { l0 });
    v0
}
