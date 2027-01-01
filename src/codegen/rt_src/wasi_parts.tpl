// Fragments that several bodies in `wasi_fns.tpl` share. A body pulls one in with
// a `@name(arg, ...)@` directive (see `wasi::expand_parts`): on a line of its own
// the directive is replaced by the fragment's lines, inside a line by its single
// line. `@1@`..`@4@` stand for the directive's arguments. A fragment is a
// section that runs to the next blank line, `//# <name>` or, when it depends on
// the module, `//# <name> files` / `//# <name> locked`. Like `wasi_fns.tpl` this
// is not compiled here; the e2e tests compile the rendered methods.

// Read a UTF-8 path from linear memory at (ptr `@2@`, len `@3@`), lexically
// contain it, and bind the result — resolved against the instance's preopen
// root — to a local named `@1@`, the directory handle that holds the final name and that name
// (a `(File, CString)`). An absolute path, a `..` escape, or a symlink
// resolving outside the preopen (`wasi_resolve`, with `@4@` deciding whether the
// final component is resolved) returns ENOTCAPABLE (76); invalid UTF-8 returns
// EINVAL (28) and an empty path ENOENT (44). The scratch locals are derived from `@1@`, so two uses in one body
// (e.g. `path_rename`) do not collide.
//# contain
    let @1@_p = @2@ as u32 as usize;
    let @1@_len = @3@ as u32 as usize;
    let @1@_raw = @MEM@[Self::wasi_span(@1@_p as u64, @1@_len as u64)].to_vec();
    let @1@_s = match std::str::from_utf8(&@1@_raw) { Ok(s) => s.to_owned(), Err(_) => return 28 };
    // An empty path names nothing; lexical containment would read it as the preopen.
    if @1@_s.is_empty() {
        return 44;
    }
    let mut @1@_rel = std::path::PathBuf::new();
    for comp in std::path::Path::new(&@1@_s).components() {
        match comp {
            std::path::Component::Normal(c) => @1@_rel.push(c),
            std::path::Component::CurDir => {}
            _ => return 76,
        }
    }
    let @1@ = match self.wasi_resolve(&@1@_rel, @4@) { Ok(r) => r, Err(e) => return e };

// After `contain(@1@, ..)`: a path with a trailing `/` must name a directory (ENOTDIR).
//# require_dir
    if Self::wasi_names_dir(&@1@_s) {
        match Self::wasi_statat(&@1@.0, &@1@.1) {
            Ok((3, _)) => {}
            Ok(_) => return 54,
            Err(e) => return Self::wasi_errno(&e),
        }
    }

// After `contain(@1@, ..)` with the final name followed for a final `.`: such a path looks `.`
// up in a directory, which must be there and may be searched.
//# search_dot
    if Self::wasi_ends_in_dot(&@1@_s) {
        if let Err(e) = Self::wasi_dot_dir(&@1@) {
            return e;
        }
    }

// After `contain(@1@, ..)` of a name about to be created: none is made with a trailing `/`,
// which only a directory may carry (EEXIST if the name is taken, else why it is not there).
// A final `.` needs the directory before it, so `@1@` must be resolved with its final name
// followed in that case.
//# new_name
    if Self::wasi_ends_in_dot(&@1@_s) {
        return match Self::wasi_dot_dir(&@1@) { Ok(()) => 20, Err(e) => e };
    }
    if Self::wasi_names_dir(&@1@_s) {
        return match Self::wasi_statat(&@1@.0, &@1@.1) { Ok(_) => 20, Err(e) => Self::wasi_errno(&e) };
    }

// Bind `fl` to the `fst_flags` in `@1@` and validate them (bit 0 ATIM, 1 ATIM_NOW,
// 2 MTIM, 3 MTIM_NOW; a set and its `_NOW` twin conflict).
//# fst_flags
    let fl = @1@ as u32;
    if fl > 15 || (fl & 1 != 0 && fl & 2 != 0) || (fl & 4 != 0 && fl & 8 != 0) {
        return 28;
    }

// Build `times` from `fl` (see `fst_flags`) and the nanosecond timestamps in `@1@`
// (atim) / `@2@` (mtim). An unset side is left unchanged.
//# times
    let now = std::time::SystemTime::now();
    let mut times = std::fs::FileTimes::new();
    if fl & 1 != 0 {
        times = times.set_accessed(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(@1@ as u64));
    } else if fl & 2 != 0 {
        times = times.set_accessed(now);
    }
    if fl & 4 != 0 {
        times = times.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(@2@ as u64));
    } else if fl & 8 != 0 {
        times = times.set_modified(now);
    }

// A Rust `bool` expression: whether descriptor `@1@` (an `i32`) is open. Stdio is
// always open; with a file table so are the preopen (3) and the live slots.
//# open files
(0..=3).contains(&@1@) || @FDS@.get((@1@ as u32 as usize).wrapping_sub(4)).is_some_and(|s| s.is_some())

//# open
(0..=2).contains(&@1@)

// Insert `(@1@, @2@)` into the descriptor table as `idx`. When the table is
// locked the slot search and the insertion must run under one guard: two threads
// could otherwise take the same slot, and a guard in a `match` scrutinee must not
// be locked again in its arms.
//# alloc_fd locked
    let idx = {
        let mut fds = @FDS@;
        fds.alloc((@1@, @2@))
    };

//# alloc_fd
    let idx = @FDS@.alloc((@1@, @2@));

// A `size_t` (`@2@`, a `usize`) stored at guest address `@1@` (an expression
// that `as u64` converts): 4 bytes in a memory32 module, 8 in a memory64 one.
// A narrow count saturates, since a short count is always legal. Use inline,
// followed by `;`.
//# put_size
@MEM_MUT@[Self::wasi_span(@1@ as u64, 4)].copy_from_slice(&u32::try_from(@2@).unwrap_or(u32::MAX).to_le_bytes())

//# put_size wide
@MEM_MUT@[Self::wasi_span(@1@ as u64, 8)].copy_from_slice(&(@2@ as u64).to_le_bytes())

// A guest pointer `@2@` (a `u64`) stored at guest address `@1@` (a `u64`): an
// element of an `argv`/`environ` array.
//# put_ptr
@MEM_MUT@[Self::wasi_span(@1@, 4)].copy_from_slice(&(@2@ as u32).to_le_bytes())

//# put_ptr wide
@MEM_MUT@[Self::wasi_span(@1@, 8)].copy_from_slice(&@2@.to_le_bytes())

// The size of a guest pointer in bytes, i.e. of one `argv` element.
//# ptr_bytes
4

//# ptr_bytes wide
8

// The size of an `iovec` (`{ buf: *u8, buf_len: size_t }`).
//# iovec_bytes
8

//# iovec_bytes wide
16

// `ptr` and `len` of the `iovec` in `rec`, as `u64`s.
//# iovec_fields
        let ptr = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]) as u64;
        let len = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]) as u64;

//# iovec_fields wide
        let ptr = u64::from_le_bytes([rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]]);
        let len = u64::from_le_bytes([rec[8], rec[9], rec[10], rec[11], rec[12], rec[13], rec[14], rec[15]]);

// Write the `prestat` of a directory preopen whose name is `@1@` bytes long
// (a `usize`) at guest address `@2@` (a `usize`): `{ tag: u8 = 0 (dir),
// pr_name_len: size_t }`, 8 bytes in a memory32 module and 16 in a memory64 one.
//# prestat
    let mut pre = [0u8; 8];
    pre[4..8].copy_from_slice(&u32::try_from(@1@).unwrap_or(u32::MAX).to_le_bytes());
    @MEM_MUT@[Self::wasi_span(@2@ as u64, 8)].copy_from_slice(&pre);

//# prestat wide
    let mut pre = [0u8; 16];
    pre[8..16].copy_from_slice(&(@1@ as u64).to_le_bytes());
    @MEM_MUT@[Self::wasi_span(@2@ as u64, 16)].copy_from_slice(&pre);

// `poll_oneoff` on the open descriptor `fd`: a file of the table is waited on (through a
// duplicate, so the table is not locked meanwhile; one per descriptor, so repeating a
// subscription cannot run the host out of them); stdio and the preopen are reported ready
// at once.
//# watch files
    let file = match dups.get(&fd) {
        Some(f) => Some(Ok(f.clone())),
        None => @FDS@.get((fd as u32 as usize).wrapping_sub(4)).and_then(|s| s.as_ref()).map(|t| t.0.try_clone().map(std::rc::Rc::new)),
    };
    match file {
        Some(Ok(f)) => {
            dups.insert(fd, f.clone());
            watched.push((userdata, tag, f));
        }
        Some(Err(e)) => events.push((userdata, tag, Self::wasi_errno(&e) as u16)),
        None => events.push((userdata, tag, 0)),
    }

//# watch
    events.push((userdata, tag, 0));

// Block until the earliest clock is due (not at all when an event is already there) and
// bind `wait`, the time up to which a clock counts as due.
//# wait
    let wait = if events.is_empty() {
        clocks.iter().map(|c| c.1).min().unwrap_or_default()
    } else {
        std::time::Duration::ZERO
    };
    if !wait.is_zero() {
        @SLEEP@
    }

//# wait files
    // `None` waits for a descriptor alone: there is no clock and no event yet.
    let limit = if events.is_empty() {
        clocks.iter().map(|c| c.1).min()
    } else {
        Some(std::time::Duration::ZERO)
    };
    let start = std::time::Instant::now();
    let polled = loop {
        let left = limit.map(|l| l.saturating_sub(start.elapsed()));
        @EPOCH_CHECK@
        match Self::wasi_poll_files(&watched, @SLICE@) {
            Ok(ready) if ready.contains(&true) || left == Some(std::time::Duration::ZERO) => break Ok(ready),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => break Err(Self::wasi_errno(&e) as u16),
        }
    };
    let before = events.len();
    for (i, &(userdata, tag, _)) in watched.iter().enumerate() {
        match &polled {
            Ok(ready) if ready[i] => events.push((userdata, tag, 0)),
            Ok(_) => {}
            Err(errno) => events.push((userdata, tag, *errno)),
        }
    }
    let wait = if events.len() > before { start.elapsed() } else { limit.unwrap_or_default() };

// The host's `(O_SYNC, O_DSYNC)`. Linux's `O_SYNC` includes the `O_DSYNC` bit.
//# sync_flags
    let (o_sync, o_dsync): (i32, i32) = if cfg!(target_os = "macos") { (0x80, 0x400000) } else { (0o4010000, 0o10000) };

// `wanted`, the host open flags for the DSYNC (2), RSYNC (8) and SYNC (16) bits of the
// `fdflags` in `@1@`. Linux's `O_RSYNC` is `O_SYNC`; macOS has none, so RSYNC is ENOTSUP
// there. Needs `sync_flags`.
//# wanted_sync
    if @1@ & 0x8 != 0 && cfg!(target_os = "macos") {
        return 58;
    }
    let mut wanted = 0;
    if @1@ & 0x2 != 0 {
        wanted |= o_dsync;
    }
    if @1@ & 0x18 != 0 {
        wanted |= o_sync;
    }

// Bind `wanted`, the `fdflags` in `@1@` as `read_fdflags` would report them: Linux's
// `O_RSYNC` is `O_SYNC`, which includes `O_DSYNC`, so there all three read back as SYNC.
//# as_read_back
    let wanted = if @1@ & 0x18 != 0 && cfg!(target_os = "linux") { (@1@ & !0xa) | 0x10 } else { @1@ };

// Bind `fdflags` to what `F_GETFL` says about the raw descriptor `@1@`: APPEND (1),
// DSYNC (2), NONBLOCK (4) and SYNC (16). Only targets whose values were checked are
// asked; elsewhere, and for a closed descriptor, none are reported. Needs `sync_flags`.
//# read_fdflags
    #[cfg(unix)]
    let fdflags: u8 = {
        unsafe extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        }
        let macos = cfg!(target_os = "macos");
        let checked = cfg!(any(
            target_os = "macos",
            all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64", target_arch = "arm", target_arch = "aarch64", target_arch = "riscv32", target_arch = "riscv64"))
        ));
        // F_GETFL = 3
        let fl = if checked { unsafe { fcntl(@1@, 3) } } else { -1 };
        let mut bits = 0;
        if fl >= 0 {
            if fl & if macos { 0x8 } else { 0o2000 } != 0 {
                bits |= 1;
            }
            if fl & if macos { 0x4 } else { 0o4000 } != 0 {
                bits |= 4;
            }
            // Linux's `O_SYNC` has the `O_DSYNC` bit, so it reads back as SYNC alone.
            if fl & o_sync == o_sync {
                bits |= 16;
            }
            if fl & o_dsync != 0 && (macos || fl & o_sync != o_sync) {
                bits |= 2;
            }
        }
        bits
    };
    #[cfg(not(unix))]
    let fdflags: u8 = {
        let _ = (@1@, o_sync, o_dsync);
        0
    };

//# watched files
    let mut watched: Vec<(u64, u8, std::rc::Rc<std::fs::File>)> = Vec::new();
    let mut dups = std::collections::HashMap::<i32, std::rc::Rc<std::fs::File>>::new();

// Empty, so it must stay at the end of the file: a section runs to the next blank line.
//# watched
