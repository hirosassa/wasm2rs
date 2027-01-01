// The preview1 path functions resolve a guest path below a directory handle, one component
// at a time with `openat(O_NOFOLLOW)`, and then act on the final name with an `*at` call
// on that handle. The check and the use are one walk, so nothing that is swapped for a
// symlink afterwards can lead out of the preopen. `std` exposes none of this, so the libc
// entry points are declared here (they are already linked by `std`). On a target whose
// open-flag values are not listed, `WASI_AT` is false and every path function fails with
// ENOTSUP instead of falling back to a racy check.
// The open-flag values of a target, in the order: O_DIRECTORY, O_NOFOLLOW, O_CLOEXEC, O_CREAT,
// O_EXCL, O_TRUNC, the flag for a handle that needs no read permission (Linux `O_PATH`; macOS
// `O_EXEC`, which with O_DIRECTORY is `O_SEARCH`), AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW; then the
// `utimensat` `tv_nsec` markers UTIME_NOW and UTIME_OMIT. Only the targets whose values and
// `dirent` layout were checked are listed (64-bit Linux and arm64 macOS).
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "riscv64")))]
const WASI_FLAGS: [i32; 11] = [0o200000, 0o400000, 0o2000000, 0o100, 0o200, 0o1000, 0o10000000, 0x200, 0x100, 0x3fff_ffff, 0x3fff_fffe];
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const WASI_FLAGS: [i32; 11] = [0o40000, 0o100000, 0o2000000, 0o100, 0o200, 0o1000, 0o10000000, 0x200, 0x100, 0x3fff_ffff, 0x3fff_fffe];
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const WASI_FLAGS: [i32; 11] = [0x100000, 0x100, 0x1000000, 0x200, 0x800, 0x400, 0x40000000, 0x80, 0x20, -1, -2];
#[cfg(not(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "riscv64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
)))]
const WASI_FLAGS: [i32; 11] = [0; 11];
const WASI_AT: bool = Self::WASI_FLAGS[0] != 0;
const WASI_O_NONBLOCK: i32 = if cfg!(target_os = "macos") { 0x4 } else { 0o4000 };
const WASI_O_APPEND: i32 = if cfg!(target_os = "macos") { 0x8 } else { 0o2000 };
const WASI_O_DIRECTORY: i32 = Self::WASI_FLAGS[0];
const WASI_O_NOFOLLOW: i32 = Self::WASI_FLAGS[1];
const WASI_O_CLOEXEC: i32 = Self::WASI_FLAGS[2];
const WASI_O_CREAT: i32 = Self::WASI_FLAGS[3];
const WASI_O_EXCL: i32 = Self::WASI_FLAGS[4];
const WASI_O_TRUNC: i32 = Self::WASI_FLAGS[5];
const WASI_O_SEARCH: i32 = Self::WASI_FLAGS[6];
const WASI_AT_REMOVEDIR: i32 = Self::WASI_FLAGS[7];
const WASI_AT_SYMLINK_NOFOLLOW: i32 = Self::WASI_FLAGS[8];
const WASI_UTIME_NOW: i32 = Self::WASI_FLAGS[9];
const WASI_UTIME_OMIT: i32 = Self::WASI_FLAGS[10];

/// Whether a guest path asks for a directory: lexical containment drops the trailing `/` or
/// `/.`, so each function applies the rule to the path as given.
fn wasi_names_dir(path: &str) -> bool {
    path.ends_with('/') || path.ends_with("/.")
}

/// Whether the final name of a guest path is a `.` (`.`, `x/.`, also `x/./`), which
/// containment drops too: Linux creates, removes, renames and replaces nothing through such a
/// name. A bare `.` counts as well, so that the answer does not depend on the host (macOS
/// says EINVAL, not EBUSY, to renaming it).
fn wasi_ends_in_dot(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    path == "." || path.ends_with("/.")
}

/// A path with a final `.` (which containment dropped) names the directory before it: it must
/// be there and may be searched, as looking `.` up in it requires.
#[cfg(unix)]
fn wasi_dot_dir(at: &(std::fs::File, std::ffi::CString)) -> Result<(), i32> {
    let search = Self::WASI_O_DIRECTORY | Self::WASI_O_SEARCH;
    let dir = Self::wasi_openat(&at.0, &at.1, search, 0).map_err(|e| Self::wasi_errno(&e))?;
    Self::wasi_may_search(&dir)
}

/// Whether a name may be looked up in `dir`. Linux `O_PATH` opens a directory without search
/// permission, so holding a handle does not answer this.
#[cfg(unix)]
fn wasi_may_search(dir: &std::fs::File) -> Result<(), i32> {
    let search = Self::WASI_O_DIRECTORY | Self::WASI_O_SEARCH;
    Self::wasi_openat(dir, c".", search, 0).map_err(|e| Self::wasi_errno(&e))?;
    Ok(())
}

/// Linux walks the first path of a two-path call as far as its final name before it looks at
/// the second, which takes search permission on the directory holding that name (for a final
/// `.`, the directory before it).
#[cfg(unix)]
fn wasi_walk_to_name(at: &(std::fs::File, std::ffi::CString), path: &str) -> Result<(), i32> {
    if Self::wasi_ends_in_dot(path) { Self::wasi_dot_dir(at) } else { Self::wasi_may_search(&at.0) }
}

/// `rel` (already lexically contained: normal components only) below the preopen, as the
/// directory that holds its final name and that name. A symlink met on the way is read
/// and its target spliced into the walk, so it may lead anywhere inside the preopen but
/// not out (`..` past the root is ENOTCAPABLE, 76). An absolute target restarts the walk at
/// the preopen root, so `/b` means `<preopen>/b`. With `follow` a symlink as the final
/// name is resolved too; without it the name is returned as is.
#[cfg(unix)]
fn wasi_resolve(&self, rel: &std::path::Path, follow: bool) -> Result<(std::fs::File, std::ffi::CString), i32> {
    use std::os::unix::ffi::OsStrExt;
    if !Self::WASI_AT {
        return Err(58);
    }
    // `dir` is the handle the walk is in; `parents` are the ones above it, popped by `..`. None
    // of them is read, and a lookup needs search permission only, so neither does opening them.
    use std::os::unix::fs::OpenOptionsExt;
    let search = Self::WASI_O_DIRECTORY | Self::WASI_O_SEARCH;
    let mut dir = std::fs::OpenOptions::new().read(true).custom_flags(search).open(&self.wasi_preopen).map_err(|e| Self::wasi_errno(&e))?;
    // Kept for absolute symlink targets, so the restart is the directory the walk began in even if the
    // preopen path is renamed or the cwd changes meanwhile.
    let root = dir.try_clone().map_err(|e| Self::wasi_errno(&e))?;
    let mut parents: Vec<std::fs::File> = Vec::new();
    let mut pending: Vec<Vec<u8>> = rel.components().rev().map(|c| c.as_os_str().as_bytes().to_vec()).collect();
    let mut links = 0;
    while let Some(name) = pending.pop() {
        if name.is_empty() || name == b"." {
            continue;
        }
        if name == b".." {
            let parent = parents.pop().ok_or(76)?;
            // Ask before leaving: `locked/..` must not pass.
            Self::wasi_may_search(&dir)?;
            dir = parent;
            continue;
        }
        let cname = std::ffi::CString::new(name).map_err(|_| 28)?;
        let target = if pending.is_empty() {
            // The final name is handed back as is unless it is a symlink to follow.
            if !follow {
                return Ok((dir, cname));
            }
            match Self::wasi_readlinkat(&dir, &cname) {
                Ok(target) => target,
                Err(_) => return Ok((dir, cname)),
            }
        } else {
            match Self::wasi_openat(&dir, &cname, search, 0) {
                Ok(sub) => {
                    parents.push(std::mem::replace(&mut dir, sub));
                    continue;
                }
                // Not a directory: a symlink is spliced in; anything else fails with the open's error.
                Err(open_err) => match Self::wasi_readlinkat(&dir, &cname) {
                    Ok(target) => target,
                    Err(_) => return Err(Self::wasi_errno(&open_err)),
                },
            }
        };
        links += 1;
        if links > 40 {
            return Err(32);
        }
        // An absolute target is read against the preopen root (chroot-like): the walk restarts at the
        // preopen handle, so `..` in it still cannot climb out, and nothing outside is ever reached.
        if target.first() == Some(&b'/') {
            dir = root.try_clone().map_err(|e| Self::wasi_errno(&e))?;
            parents.clear();
        }
        pending.extend(target.split(|&b| b == b'/').rev().map(<[u8]>::to_vec));
    }
    Ok((dir, std::ffi::CString::from(c".")))
}

/// `openat(dir, leaf, flags | O_NOFOLLOW | O_CLOEXEC, mode)`: the leaf is never followed.
#[cfg(unix)]
fn wasi_openat(dir: &std::fs::File, leaf: &std::ffi::CStr, flags: i32, mode: u32) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    unsafe extern "C" {
        fn openat(dirfd: i32, path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    }
    let fd = unsafe { openat(dir.as_raw_fd(), leaf.as_ptr(), flags | Self::WASI_O_NOFOLLOW | Self::WASI_O_CLOEXEC, mode) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// `wasi_openat` for `path_open`. Creating a file that may already exist is `O_EXCL` first and a plain
/// open on EEXIST (retried when the file vanishes in between): a concurrent `O_CREAT | O_NOFOLLOW`
/// of one name can fail with ENOENT (seen on macOS), and `O_EXCL` never follows a symlink either.
#[cfg(unix)]
fn wasi_open_file(dir: &std::fs::File, leaf: &std::ffi::CStr, flags: i32, mode: u32) -> std::io::Result<std::fs::File> {
    if flags & Self::WASI_O_CREAT != 0 && flags & Self::WASI_O_EXCL == 0 {
        for _ in 0..4 {
            match Self::wasi_openat(dir, leaf, flags | Self::WASI_O_EXCL, mode) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    match Self::wasi_openat(dir, leaf, flags & !Self::WASI_O_CREAT, mode) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        r => return r,
                    }
                }
                r => return r,
            }
        }
    }
    Self::wasi_openat(dir, leaf, flags, mode)
}

#[cfg(unix)]
fn wasi_check(r: i32) -> std::io::Result<()> {
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(unix)]
fn wasi_mkdirat(dir: &std::fs::File, leaf: &std::ffi::CStr) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn mkdirat(dirfd: i32, path: *const std::ffi::c_char, mode: u32) -> i32;
    }
    Self::wasi_check(unsafe { mkdirat(dir.as_raw_fd(), leaf.as_ptr(), 0o777) })
}

#[cfg(unix)]
fn wasi_unlinkat(dir: &std::fs::File, leaf: &std::ffi::CStr, remove_dir: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn unlinkat(dirfd: i32, path: *const std::ffi::c_char, flags: i32) -> i32;
    }
    let flags = if remove_dir { Self::WASI_AT_REMOVEDIR } else { 0 };
    Self::wasi_check(unsafe { unlinkat(dir.as_raw_fd(), leaf.as_ptr(), flags) })
}

#[cfg(unix)]
fn wasi_renameat(from: &(std::fs::File, std::ffi::CString), to: &(std::fs::File, std::ffi::CString)) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn renameat(from_fd: i32, from: *const std::ffi::c_char, to_fd: i32, to: *const std::ffi::c_char) -> i32;
    }
    Self::wasi_check(unsafe { renameat(from.0.as_raw_fd(), from.1.as_ptr(), to.0.as_raw_fd(), to.1.as_ptr()) })
}

#[cfg(unix)]
fn wasi_linkat(from: &(std::fs::File, std::ffi::CString), to: &(std::fs::File, std::ffi::CString)) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn linkat(from_fd: i32, from: *const std::ffi::c_char, to_fd: i32, to: *const std::ffi::c_char, flags: i32) -> i32;
    }
    Self::wasi_check(unsafe { linkat(from.0.as_raw_fd(), from.1.as_ptr(), to.0.as_raw_fd(), to.1.as_ptr(), 0) })
}

#[cfg(unix)]
fn wasi_symlinkat(target: &std::ffi::CStr, dir: &std::fs::File, leaf: &std::ffi::CStr) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn symlinkat(target: *const std::ffi::c_char, dirfd: i32, path: *const std::ffi::c_char) -> i32;
    }
    Self::wasi_check(unsafe { symlinkat(target.as_ptr(), dir.as_raw_fd(), leaf.as_ptr()) })
}

/// The target of the symlink `leaf`; an error when it is not one.
#[cfg(unix)]
fn wasi_readlinkat(dir: &std::fs::File, leaf: &std::ffi::CStr) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn readlinkat(dirfd: i32, path: *const std::ffi::c_char, buf: *mut u8, len: usize) -> isize;
    }
    let mut buf = vec![0u8; 4096];
    let n = unsafe { readlinkat(dir.as_raw_fd(), leaf.as_ptr(), buf.as_mut_ptr(), buf.len()) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(buf)
}

/// The WASI filetype and size of `leaf` itself (a symlink is 7, sized as its target path). Like
/// lstat(2), it needs no permission on the file: Linux opens it with `O_PATH`.
#[cfg(all(unix, not(all(target_os = "macos", target_arch = "aarch64"))))]
fn wasi_statat(dir: &std::fs::File, leaf: &std::ffi::CStr) -> std::io::Result<(u8, u64)> {
    let meta = Self::wasi_openat(dir, leaf, Self::WASI_O_SEARCH, 0)?.metadata()?;
    let filetype = if meta.is_dir() { 3u8 } else if meta.is_file() { 4u8 } else if meta.is_symlink() { 7u8 } else { 0u8 };
    Ok((filetype, meta.len()))
}

/// The WASI filetype and size of `leaf` itself. macOS has no `O_PATH`, and any other open
/// needs read permission, so this is `fstatat`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn wasi_statat(dir: &std::fs::File, leaf: &std::ffi::CStr) -> std::io::Result<(u8, u64)> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn fstatat(dirfd: i32, path: *const std::ffi::c_char, buf: *mut u8, flags: i32) -> i32;
    }
    // `struct stat` of arm64 macOS: 144 bytes, `st_mode` (u16) at 4, `st_size` (i64) at 96.
    let mut st = [0u8; 144];
    Self::wasi_check(unsafe { fstatat(dir.as_raw_fd(), leaf.as_ptr(), st.as_mut_ptr(), Self::WASI_AT_SYMLINK_NOFOLLOW) })?;
    let filetype = match u16::from_ne_bytes([st[4], st[5]]) & 0o170000 {
        0o040000 => 3u8,
        0o100000 => 4u8,
        0o120000 => 7u8,
        _ => 0u8,
    };
    let mut size = [0u8; 8];
    size.copy_from_slice(&st[96..104]);
    Ok((filetype, u64::from_ne_bytes(size)))
}

/// Sets the times of `leaf` itself (a symlink is not followed) without opening it: an open
/// blocks on a FIFO with no writer and needs read permission. `fl` is a validated preview1
/// `fst_flags`; `atim` and `mtim` are nanoseconds since the epoch.
#[cfg(unix)]
fn wasi_utimensat(dir: &std::fs::File, leaf: &std::ffi::CStr, fl: u32, atim: u64, mtim: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn utimensat(dirfd: i32, path: *const std::ffi::c_char, times: *const [i64; 2], flags: i32) -> i32;
    }
    // A `timespec` is (tv_sec, tv_nsec), both 64 bits wide on every target in `WASI_FLAGS`.
    let spec = |set: u32, set_now: u32, ns: u64| {
        if fl & set != 0 {
            [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64]
        } else if fl & set_now != 0 {
            [0, i64::from(Self::WASI_UTIME_NOW)]
        } else {
            [0, i64::from(Self::WASI_UTIME_OMIT)]
        }
    };
    let times = [spec(1, 2, atim), spec(4, 8, mtim)];
    Self::wasi_check(unsafe { utimensat(dir.as_raw_fd(), leaf.as_ptr(), times.as_ptr(), Self::WASI_AT_SYMLINK_NOFOLLOW) })
}

/// The entries of an open directory as (inode, name, WASI filetype), without `.` and `..`.
#[cfg(unix)]
fn wasi_list_dir(dir: &std::fs::File) -> std::io::Result<Vec<(u64, Vec<u8>, u8)>> {
    if !Self::WASI_AT {
        return Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
    }
    use std::os::fd::{FromRawFd, IntoRawFd};
    #[cfg(target_os = "macos")]
    const TYPE_AT: usize = 20;
    #[cfg(not(target_os = "macos"))]
    const TYPE_AT: usize = 18;
    unsafe extern "C" {
        fn fdopendir(fd: i32) -> *mut std::ffi::c_void;
        fn readdir(dir: *mut std::ffi::c_void) -> *const u8;
        fn rewinddir(dir: *mut std::ffi::c_void);
        fn closedir(dir: *mut std::ffi::c_void) -> i32;
    }
    let fd = dir.try_clone()?.into_raw_fd();
    let d = unsafe { fdopendir(fd) };
    if d.is_null() {
        let err = std::io::Error::last_os_error();
        drop(unsafe { std::fs::File::from_raw_fd(fd) });
        return Err(err);
    }
    unsafe { rewinddir(d) };
    let mut out = Vec::new();
    loop {
        let ent = unsafe { readdir(d) };
        if ent.is_null() {
            break;
        }
        let ino = u64::from_ne_bytes(unsafe { std::ptr::read_unaligned(ent as *const [u8; 8]) });
        let ftype = unsafe { *ent.add(TYPE_AT) };
        let name = unsafe { std::ffi::CStr::from_ptr(ent.add(TYPE_AT + 1) as *const std::ffi::c_char) }.to_bytes().to_vec();
        if name == b"." || name == b".." {
            continue;
        }
        out.push((ino, name, match ftype { 4 => 3u8, 8 => 4, 10 => 7, _ => 0 }));
    }
    unsafe { closedir(d) };
    Ok(out)
}

// No `openat` family off Unix: `wasi_resolve` fails every path function with ENOTSUP (58) before
// any of these is reached, so they only keep the callers compiling. The preopen name, the
// descriptor I/O and the stdio shims do not depend on them.
#[cfg(not(unix))]
fn wasi_resolve(&self, _rel: &std::path::Path, _follow: bool) -> Result<(std::fs::File, std::ffi::CString), i32> {
    Err(58)
}
#[cfg(not(unix))]
fn wasi_dot_dir(_at: &(std::fs::File, std::ffi::CString)) -> Result<(), i32> {
    Err(58)
}
#[cfg(not(unix))]
fn wasi_walk_to_name(_at: &(std::fs::File, std::ffi::CString), _path: &str) -> Result<(), i32> {
    Err(58)
}
#[cfg(not(unix))]
fn wasi_unsupported<T>() -> std::io::Result<T> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}
#[cfg(not(unix))]
fn wasi_openat(_dir: &std::fs::File, _leaf: &std::ffi::CStr, _flags: i32, _mode: u32) -> std::io::Result<std::fs::File> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_open_file(_dir: &std::fs::File, _leaf: &std::ffi::CStr, _flags: i32, _mode: u32) -> std::io::Result<std::fs::File> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_mkdirat(_dir: &std::fs::File, _leaf: &std::ffi::CStr) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_unlinkat(_dir: &std::fs::File, _leaf: &std::ffi::CStr, _remove_dir: bool) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_renameat(_from: &(std::fs::File, std::ffi::CString), _to: &(std::fs::File, std::ffi::CString)) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_linkat(_from: &(std::fs::File, std::ffi::CString), _to: &(std::fs::File, std::ffi::CString)) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_symlinkat(_target: &std::ffi::CStr, _dir: &std::fs::File, _leaf: &std::ffi::CStr) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_readlinkat(_dir: &std::fs::File, _leaf: &std::ffi::CStr) -> std::io::Result<Vec<u8>> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_statat(_dir: &std::fs::File, _leaf: &std::ffi::CStr) -> std::io::Result<(u8, u64)> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_utimensat(_dir: &std::fs::File, _leaf: &std::ffi::CStr, _fl: u32, _atim: u64, _mtim: u64) -> std::io::Result<()> {
    Self::wasi_unsupported()
}
#[cfg(not(unix))]
fn wasi_list_dir(_dir: &std::fs::File) -> std::io::Result<Vec<(u64, Vec<u8>, u8)>> {
    Self::wasi_unsupported()
}
