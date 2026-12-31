#[allow(dead_code)]
#[derive(Clone)]
struct Wasm2RsException {
    tag: u32,
    values: Vec<u64>,
    // The `exnref` payload values: `values` holds an index into this vector for
    // each of them (`None` is a null reference).
    exns: Vec<Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>>,
}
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
    /// The guest threw an exception that nothing caught; `tag` is its index
    /// in the module's tag index space.
    Exception { tag: u32 },
}
impl ::std::fmt::Display for Wasm2RsError {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        match self {
            Wasm2RsError::Trap(trap) => ::std::fmt::Display::fmt(trap, f),
            Wasm2RsError::Exception { tag } => {
                write!(f, "uncaught wasm exception (tag {tag})")
            }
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
    let payload = match payload.downcast::<Wasm2RsException>() {
        Ok(exception) => return Err(Wasm2RsError::Exception { tag: exception.tag }),
        Err(other) => other,
    };
    ::std::panic::resume_unwind(payload)
}

// func0 /* $check */
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func0(l0: i32) -> i32 {
    if l0 < 0i32 {
        { let mut __exns = Vec::new(); ::std::panic::resume_unwind(Box::new(Wasm2RsException { tag: 0u32, values: vec![(l0) as u32 as u64], exns: __exns })); }
    }
    l0
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func1(l0: i32) -> i32 {
    let mut __returning: bool = false;
    let mut __rv0: i32 = 0;
    let mut v0: i32 = 0;
    'l0: {
        'l1: {
            match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                let v1: i32 = func0(l0);
                __rv0 = v1;
                __returning = true;
                return;
            })) {
                Ok(()) => {}
                Err(__exc2) => {
                    let __tag = match __exc2.downcast_ref::<Wasm2RsException>() {
                        Some(__e) => __e.tag,
                        None => ::std::panic::resume_unwind(__exc2),
                    };
                    match __tag {
                        0u32 => {
                            let __hv2_0: i32 = __exc2.downcast_ref::<Wasm2RsException>().unwrap().values[0] as u32 as i32;
                            v0 = __hv2_0;
                            break 'l0;
                        }
                        _ => {
                            break 'l1;
                        }
                    }
                }
            }
            if __returning {
            return __rv0;
            }
            unreachable!();
        }
        v0 = -1i32;
    }
    v0
}
