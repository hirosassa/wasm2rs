// Which of the watched descriptors would not block (reading for tag 1, writing for 2),
// waiting up to `timeout` (`None`: forever) for one. Linux reports a FIFO whose writer
// closed to `poll`; macOS does not, but does to `select`.
#[cfg(all(unix, not(target_os = "macos")))]
fn wasi_poll_files(watched: &[(u64, u8, std::rc::Rc<std::fs::File>)], timeout: Option<std::time::Duration>) -> std::io::Result<Vec<bool>> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    #[cfg(target_os = "linux")]
    type Nfds = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type Nfds = std::ffi::c_uint;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: i32) -> i32;
    }
    // POLLIN = 1, POLLOUT = 4; a hang-up or an error is reported whatever was asked.
    // One entry per descriptor and direction: `poll` refuses more entries than the
    // descriptor limit.
    let mut fds: Vec<PollFd> = Vec::new();
    let mut entries = std::collections::HashMap::<(i32, i16), usize>::new();
    let slots: Vec<usize> = watched.iter().map(|w| {
        let (fd, events) = (w.2.as_raw_fd(), if w.1 == 1 { 1 } else { 4 });
        *entries.entry((fd, events)).or_insert_with(|| {
            fds.push(PollFd { fd, events, revents: 0 });
            fds.len() - 1
        })
    }).collect();
    let ms = timeout.map_or(-1, |t| t.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32);
    if unsafe { poll(fds.as_mut_ptr(), fds.len() as Nfds, ms) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(slots.iter().map(|&i| fds[i].revents != 0).collect())
}

#[cfg(target_os = "macos")]
fn wasi_poll_files(watched: &[(u64, u8, std::rc::Rc<std::fs::File>)], timeout: Option<std::time::Duration>) -> std::io::Result<Vec<bool>> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct TimeVal {
        sec: i64,
        usec: i32,
    }
    unsafe extern "C" {
        // The variant without the FD_SETSIZE (1024) limit.
        #[link_name = "select$DARWIN_EXTSN"]
        fn select(nfds: i32, read: *mut u32, write: *mut u32, except: *mut u32, timeout: *const TimeVal) -> i32;
    }
    let nfds = watched.iter().map(|w| w.2.as_raw_fd() + 1).max().unwrap_or(0);
    let mut read = vec![0u32; (nfds as usize).div_ceil(32)];
    let mut write = read.clone();
    for w in watched {
        let fd = w.2.as_raw_fd() as usize;
        let set = if w.1 == 1 { &mut read } else { &mut write };
        set[fd / 32] |= 1 << (fd % 32);
    }
    // Rounded up to a microsecond, and a day at most: `select` rejects a huge timeout, and
    // the caller waits again for the rest.
    let tv = timeout.map(|t| {
        let t = t.min(std::time::Duration::from_secs(86_400)) + std::time::Duration::from_nanos(999);
        TimeVal { sec: t.as_secs() as i64, usec: t.subsec_micros() as i32 }
    });
    let tv = tv.as_ref().map_or(std::ptr::null(), |t| t as *const TimeVal);
    if unsafe { select(nfds, read.as_mut_ptr(), write.as_mut_ptr(), std::ptr::null_mut(), tv) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(watched.iter().map(|w| {
        let fd = w.2.as_raw_fd() as usize;
        let set = if w.1 == 1 { &read } else { &write };
        set[fd / 32] & (1 << (fd % 32)) != 0
    }).collect())
}

// Off Unix no file can be opened, so there is only the timeout to wait for.
#[cfg(not(unix))]
fn wasi_poll_files(watched: &[(u64, u8, std::rc::Rc<std::fs::File>)], timeout: Option<std::time::Duration>) -> std::io::Result<Vec<bool>> {
    if watched.is_empty() {
        std::thread::sleep(timeout.unwrap_or_default());
    }
    Ok(vec![true; watched.len()])
}
