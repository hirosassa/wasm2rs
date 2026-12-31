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

#[allow(dead_code)]
struct S0 {
    pc: usize,
    l0: i32,
    bank_i32: [i32; 1],
}
impl Default for S0 {
    fn default() -> Self {
        Self {
            pc: 0,
            l0: Default::default(),
            bank_i32: [Default::default(); 1],
        }
    }
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
pub fn func0(l0: i32) -> i32 {
    let mut st = S0 { pc: 0, l0, ..Default::default() };
    loop {
        let __step = match st.pc / 16 {
            0 => func0_part0(&mut st),
            1 => func0_part1(&mut st),
            2 => func0_part2(&mut st),
            _ => unreachable!(),
        };
        if let Some(__ret) = __step {
            return __ret;
        }
    }
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
fn func0_part0(st: &mut S0) -> Option<i32> {
    loop {
        match st.pc {
            0 => {
                st.bank_i32[0] = 0;
                match (st.l0) as u32 { 0u32 => { st.pc = 43; } 1u32 => { st.pc = 42; } 2u32 => { st.pc = 41; } 3u32 => { st.pc = 40; } 4u32 => { st.pc = 39; } 5u32 => { st.pc = 38; } 6u32 => { st.pc = 37; } 7u32 => { st.pc = 36; } 8u32 => { st.pc = 35; } 9u32 => { st.pc = 34; } 10u32 => { st.pc = 33; } 11u32 => { st.pc = 32; } 12u32 => { st.pc = 31; } 13u32 => { st.pc = 30; } 14u32 => { st.pc = 29; } 15u32 => { st.pc = 28; } 16u32 => { st.pc = 27; } 17u32 => { st.pc = 26; } 18u32 => { st.pc = 25; } 19u32 => { st.pc = 24; } 20u32 => { st.pc = 23; } 21u32 => { st.pc = 22; } 22u32 => { st.pc = 21; } 23u32 => { st.pc = 20; } 24u32 => { st.pc = 19; } 25u32 => { st.pc = 18; } 26u32 => { st.pc = 17; } 27u32 => { st.pc = 16; } 28u32 => { st.pc = 15; } 29u32 => { st.pc = 14; } 30u32 => { st.pc = 13; } 31u32 => { st.pc = 12; } 32u32 => { st.pc = 11; } 33u32 => { st.pc = 10; } 34u32 => { st.pc = 9; } 35u32 => { st.pc = 8; } 36u32 => { st.pc = 7; } 37u32 => { st.pc = 6; } 38u32 => { st.pc = 5; } 39u32 => { st.pc = 4; } 40u32 => { st.pc = 3; } _ => { st.pc = 2; } }
            }
            1 => {
                return Some(st.bank_i32[0]);
            }
            2 => {
                st.bank_i32[0] = 999i32;
                st.pc = 1;
            }
            3 => {
                st.bank_i32[0] = 40i32;
                st.pc = 1;
            }
            4 => {
                st.bank_i32[0] = 39i32;
                st.pc = 1;
            }
            5 => {
                st.bank_i32[0] = 38i32;
                st.pc = 1;
            }
            6 => {
                st.bank_i32[0] = 37i32;
                st.pc = 1;
            }
            7 => {
                st.bank_i32[0] = 36i32;
                st.pc = 1;
            }
            8 => {
                st.bank_i32[0] = 35i32;
                st.pc = 1;
            }
            9 => {
                st.bank_i32[0] = 34i32;
                st.pc = 1;
            }
            10 => {
                st.bank_i32[0] = 33i32;
                st.pc = 1;
            }
            11 => {
                st.bank_i32[0] = 32i32;
                st.pc = 1;
            }
            12 => {
                st.bank_i32[0] = 31i32;
                st.pc = 1;
            }
            13 => {
                st.bank_i32[0] = 30i32;
                st.pc = 1;
            }
            14 => {
                st.bank_i32[0] = 29i32;
                st.pc = 1;
            }
            15 => {
                st.bank_i32[0] = 28i32;
                st.pc = 1;
            }
            _ => return None,
        }
    }
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
fn func0_part1(st: &mut S0) -> Option<i32> {
    loop {
        match st.pc {
            16 => {
                st.bank_i32[0] = 27i32;
                st.pc = 1;
            }
            17 => {
                st.bank_i32[0] = 26i32;
                st.pc = 1;
            }
            18 => {
                st.bank_i32[0] = 25i32;
                st.pc = 1;
            }
            19 => {
                st.bank_i32[0] = 24i32;
                st.pc = 1;
            }
            20 => {
                st.bank_i32[0] = 23i32;
                st.pc = 1;
            }
            21 => {
                st.bank_i32[0] = 22i32;
                st.pc = 1;
            }
            22 => {
                st.bank_i32[0] = 21i32;
                st.pc = 1;
            }
            23 => {
                st.bank_i32[0] = 20i32;
                st.pc = 1;
            }
            24 => {
                st.bank_i32[0] = 19i32;
                st.pc = 1;
            }
            25 => {
                st.bank_i32[0] = 18i32;
                st.pc = 1;
            }
            26 => {
                st.bank_i32[0] = 17i32;
                st.pc = 1;
            }
            27 => {
                st.bank_i32[0] = 16i32;
                st.pc = 1;
            }
            28 => {
                st.bank_i32[0] = 15i32;
                st.pc = 1;
            }
            29 => {
                st.bank_i32[0] = 14i32;
                st.pc = 1;
            }
            30 => {
                st.bank_i32[0] = 13i32;
                st.pc = 1;
            }
            31 => {
                st.bank_i32[0] = 12i32;
                st.pc = 1;
            }
            _ => return None,
        }
    }
}
#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
fn func0_part2(st: &mut S0) -> Option<i32> {
    loop {
        match st.pc {
            32 => {
                st.bank_i32[0] = 11i32;
                st.pc = 1;
            }
            33 => {
                st.bank_i32[0] = 10i32;
                st.pc = 1;
            }
            34 => {
                st.bank_i32[0] = 9i32;
                st.pc = 1;
            }
            35 => {
                st.bank_i32[0] = 8i32;
                st.pc = 1;
            }
            36 => {
                st.bank_i32[0] = 7i32;
                st.pc = 1;
            }
            37 => {
                st.bank_i32[0] = 6i32;
                st.pc = 1;
            }
            38 => {
                st.bank_i32[0] = 5i32;
                st.pc = 1;
            }
            39 => {
                st.bank_i32[0] = 4i32;
                st.pc = 1;
            }
            40 => {
                st.bank_i32[0] = 3i32;
                st.pc = 1;
            }
            41 => {
                st.bank_i32[0] = 2i32;
                st.pc = 1;
            }
            42 => {
                st.bank_i32[0] = 1i32;
                st.pc = 1;
            }
            43 => {
                st.bank_i32[0] = 0i32;
                st.pc = 1;
            }
            _ => return None,
        }
    }
}
