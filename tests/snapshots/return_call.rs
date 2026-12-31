/// The payload of a trap raised by a runtime helper (`typed_traps`). It is raised
/// with `resume_unwind`, so downcast the `catch_unwind` payload to recognise it.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsTrap {
    IntegerDivideByZero,
}
impl ::std::fmt::Display for Wasm2RsTrap {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(match self {
            Wasm2RsTrap::IntegerDivideByZero => "integer divide by zero",
        })
    }
}
impl ::std::error::Error for Wasm2RsTrap {}

#[allow(dead_code)]
pub struct Tc<S, R>(Option<Box<dyn FnOnce(&mut S, &mut Tc<S, R>) -> R>>);
#[allow(dead_code)]
impl<S, R> Tc<S, R> {
    fn new() -> Self {
        Tc(None)
    }
    fn set(&mut self, f: impl FnOnce(&mut S, &mut Tc<S, R>) -> R + 'static) {
        self.0 = Some(Box::new(f));
    }
    fn run(&mut self, s: &mut S, mut r: R) -> R {
        while let Some(f) = self.0.take() {
            r = f(s, self);
        }
        r
    }
}

#[cold]
#[inline(never)]
fn trap_integer_divide_by_zero() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::IntegerDivideByZero))
}

#[inline(always)]
fn i32_rem_u(a: i32, b: i32) -> i32 {
    if b == 0 {
        trap_integer_divide_by_zero();
    }
    ((a as u32).wrapping_rem(b as u32)) as i32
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

// func0 /* $gcd */
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func0_tc(mut l0: i32, mut l1: i32, __tc: &mut Tc<(), i32>) -> i32 {
    'l0: loop {
        if l1 == 0 {
            return l0;
        }
        let v1: i32 = i32_rem_u(l0, l1);
        let v2: i32 = l1;
        l1 = v1;
        l0 = v2;
        continue 'l0;
    }
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func0(l0: i32, l1: i32) -> i32 {
    let mut __tc = Tc::new();
    let __r = func0_tc(l0, l1, &mut __tc);
    __tc.run(&mut (), __r)
}

// func1 /* $even */
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func1_tc(l0: i32, __tc: &mut Tc<(), i32>) -> i32 {
    if l0 == 0 {
        return 1i32;
    }
    let v0: i32 = (l0).wrapping_sub(1i32);
    __tc.set(move |__s, __tc| func2_tc(v0, __tc));
    return 0;
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func1(l0: i32) -> i32 {
    let mut __tc = Tc::new();
    let __r = func1_tc(l0, &mut __tc);
    __tc.run(&mut (), __r)
}

// func2 /* $odd */
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func2_tc(l0: i32, __tc: &mut Tc<(), i32>) -> i32 {
    if l0 == 0 {
        return 0i32;
    }
    let v0: i32 = (l0).wrapping_sub(1i32);
    __tc.set(move |__s, __tc| func1_tc(v0, __tc));
    return 0;
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func2(l0: i32) -> i32 {
    let mut __tc = Tc::new();
    let __r = func2_tc(l0, &mut __tc);
    __tc.run(&mut (), __r)
}
