/// The payload of a trap raised by a runtime helper (`typed_traps`). It is raised
/// with `resume_unwind`, so downcast the `catch_unwind` payload to recognise it.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsTrap {
    IndirectCallTypeMismatch,
    OutOfBoundsTableAccess,
}
impl ::std::fmt::Display for Wasm2RsTrap {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(match self {
            Wasm2RsTrap::IndirectCallTypeMismatch => "indirect call type mismatch",
            Wasm2RsTrap::OutOfBoundsTableAccess => "out of bounds table access",
        })
    }
}
impl ::std::error::Error for Wasm2RsTrap {}

#[cold]
#[inline(never)]
fn trap_indirect_type_mismatch() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::IndirectCallTypeMismatch))
}

#[cold]
#[inline(never)]
fn trap_table_oob() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::OutOfBoundsTableAccess))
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

#[allow(dead_code)]
pub struct Instance {
    table: Vec<u32>,
    g0: i32,
    g1: i32,
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
impl Instance {
    pub fn new() -> Self {
        Self {
            table: {
                let mut t: Vec<u32> = vec![u32::MAX; 3];
                t[0] = 0u32;
                t[1] = 1u32;
                t
            },
            g0: 0i32,
            g1: 2i32,
        }
    }

    fn table(&self) -> &[u32] { &self.table }
    fn table_mut(&mut self) -> &mut Vec<u32> { &mut self.table }

    pub fn call_ref_t0(&mut self, f: u32, a0: i32) -> i32 {
        match f {
            0u32 => self.func0(a0),
            1u32 => self.func1(a0),
            _ => trap_indirect_type_mismatch(),
        }
    }

    pub fn calls(&self) -> i32 { self.g0 }

    pub fn set_calls(&mut self, v: i32) { self.g0 = v }

    pub fn apply(&mut self, a0: i32, a1: i32) -> i32 { self.func2(a0, a1) }

    // func0 /* $double */
    pub fn func0(&mut self, l0: i32) -> i32 {
        (l0).wrapping_mul(self.g1)
    }

    // func1 /* $negate */
    pub fn func1(&mut self, l0: i32) -> i32 {
        (0i32).wrapping_sub(l0)
    }

    pub fn func2(&mut self, l0: i32, l1: i32) -> i32 {
        self.g0 = (self.g0).wrapping_add(1i32);
        let v0 = *self.table().get((l0) as u32 as usize).unwrap_or_else(|| trap_table_oob());
        let v1: i32 = self.call_ref_t0(v0, l1);
        v1
    }
}
