/// The payload of a trap raised by a runtime helper (`typed_traps`). It is raised
/// with `resume_unwind`, so downcast the `catch_unwind` payload to recognise it.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsTrap {
}
impl ::std::fmt::Display for Wasm2RsTrap {
    fn fmt(&self, _: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        match *self {}
    }
}
impl ::std::error::Error for Wasm2RsTrap {}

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
pub fn func0(mut l0: i32) -> i32 {
    let mut pc: usize = 82;
    'sm: loop {
        match pc {
            1 => {
                return l0;
            }
            82 => {
                if l0 == 0 { pc = 1; continue 'sm; }
                l0 = (l0).wrapping_add(1i32);
                pc = 1;
            }
            _ => unreachable!(),
        }
    }
}
