/// The payload of a trap raised by a runtime helper (`typed_traps`). It is raised
/// with `resume_unwind`, so downcast the `catch_unwind` payload to recognise it.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wasm2RsTrap {
    OutOfBoundsMemoryAccess,
}
impl ::std::fmt::Display for Wasm2RsTrap {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(match self {
            Wasm2RsTrap::OutOfBoundsMemoryAccess => "out of bounds memory access",
        })
    }
}
impl ::std::error::Error for Wasm2RsTrap {}

#[cold]
#[inline(never)]
fn trap_memory_oob() -> ! {
    ::std::panic::resume_unwind(Box::new(Wasm2RsTrap::OutOfBoundsMemoryAccess))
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

static DATA0: [u8; 5] = *b"hello";
static DATA1: [u8; 5] = *b"world";
#[allow(dead_code)]
pub struct Instance {
    memory: Vec<u8>,
    data1: &'static [u8],
}

#[allow(dead_code, unused_variables, unused_assignments, unused_mut, unused_parens, unconditional_recursion, unconditional_panic)]
impl Instance {
    pub fn new() -> Self {
        Self {
            memory: {
                let mut m: Vec<u8> = vec![0u8; 65536];
                m[16..21].copy_from_slice(&DATA0);
                m
            },
            data1: &DATA1,
        }
    }

    fn mem(&self) -> &[u8] { &self.memory }
    fn mem_mut(&mut self) -> &mut Vec<u8> { &mut self.memory }
    pub fn memory(&mut self) -> &mut Vec<u8> { &mut self.memory }

    fn r8u(&self, addr: i32, offset: u32) -> i32 {
        let a = (addr as u32 as u64 + offset as u64).min(isize::MAX as u64) as usize;
        (*self.mem().get(a).unwrap_or_else(|| trap_memory_oob())) as i32
    }

    fn r64(&self, addr: i32, offset: u32) -> i64 {
        let a = (addr as u32 as u64 + offset as u64).min(isize::MAX as u64) as usize;
        i64::from_le_bytes((*self.mem().get(a..a + 8).unwrap_or_else(|| trap_memory_oob())).try_into().unwrap())
    }

    fn w8(&mut self, addr: i32, offset: u32, value: i32) {
        let a = (addr as u32 as u64 + offset as u64).min(isize::MAX as u64) as usize;
        (*self.mem_mut().get_mut(a).unwrap_or_else(|| trap_memory_oob())) = value as u8;
    }

    fn memory_grow(&mut self, delta: i32) -> i32 {
        let old_pages = (self.mem().len() / 65536) as u64;
        let new_pages = old_pages + (delta as u32 as u64);
        if new_pages > 2 {
            return -1;
        }
        let Ok(new_len) = usize::try_from(new_pages * 65536) else {
            return -1;
        };
        let extra = new_len - self.mem().len();
        if self.mem_mut().try_reserve_exact(extra).is_err() {
            return -1;
        }
        self.mem_mut().resize(new_len, 0);
        old_pages as i32
    }

    fn memory_fill(&mut self, dest: u32, val: i32, len: u32) {
        let d = (dest as u64).min(isize::MAX as u64) as usize;
        let n = (len as u64).min(isize::MAX as u64) as usize;
        (*self.mem_mut().get_mut(d..d + n).unwrap_or_else(|| trap_memory_oob())).fill(val as u8);
    }

    fn memory_copy(&mut self, dest: u32, src: u32, len: u32) {
        let s = (src as u64).min(isize::MAX as u64) as usize;
        let d = (dest as u64).min(isize::MAX as u64) as usize;
        let n = (len as u64).min(isize::MAX as u64) as usize;
        let r = s..s + n;
        if r.end > self.mem_mut().len() || d.checked_add(r.end - r.start).map_or(true, |e| e > self.mem_mut().len()) {
            trap_memory_oob();
        }
        self.mem_mut().copy_within(r, d);
    }

    pub fn func0(&mut self, l0: i32) -> i64 {
        self.w8(l0, 0, self.r8u(l0, 16));
        self.r64(l0, 8)
    }

    pub fn func1(&mut self, l0: i32, l1: i32, l2: i32) {
        self.memory_fill((l0) as u32, 0i32, (l2) as u32);
        self.memory_copy((l0) as u32, (l1) as u32, (l2) as u32);
        { let seg = self.data1; let n = ((5i32) as u32 as u64).min(isize::MAX as u64) as usize; let s = ((0i32) as u32 as u64).min(isize::MAX as u64) as usize; let d = ((l0) as u32 as u64).min(isize::MAX as u64) as usize; (*self.mem_mut().get_mut(d..d + n).unwrap_or_else(|| trap_memory_oob())).copy_from_slice(&(*seg.get(s..s + n).unwrap_or_else(|| trap_memory_oob()))); }
        self.data1 = &[];
    }

    pub fn func2(&mut self, l0: i32) -> i32 {
        let v0: i32 = self.memory_grow(l0);
        let v1: i32 = (self.mem().len() / 65536) as i32;
        v1
    }
}
