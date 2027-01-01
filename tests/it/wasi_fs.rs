//! Integration tests for the WASI filesystem subset: `path_open`,
//! `fd_prestat_get`, `fd_prestat_dir_name`, and the file-backed variants of
//! `fd_read`/`fd_write`/`fd_seek`/`fd_close`.
//!
//! A module that imports any of the preopen/`path_open` functions gains a real
//! file-descriptor table on its `Instance` and routes descriptors >= 4 to
//! `std::fs::File`s opened *within a single preopened directory* (fd 3, name
//! ".", the process's current directory). Paths that are absolute or escape the
//! preopen via ".." are rejected (ENOTCAPABLE). The generated Rust is compiled
//! with `rustc -D warnings` and run as a real child process against real files
//! in a temp directory (no mocking).

use std::process::Command;

/// Compile the transpiled module plus a trailing `extra` (`fn main`) block,
/// returning both the binary path and the temp directory it lives in (used as
/// the child's working directory so `path_open` resolves against real files).
fn compile(test: &str, wat: &str, extra: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");

    let program = format!("{generated}\n{extra}\n");
    let bin = crate::common::build(&format!("wasm2rs_wasifs_{test}"), &program);
    let dir = crate::common::scratch_dir(&format!("wasm2rs_wasifs_{test}"));
    (bin, dir)
}

// fd_prestat_get/fd_prestat_dir_name advertise exactly one preopened directory
// (fd 3, name "."). `run` writes fd 3's prestat at 0 and its name at 16, then
// returns the errno of probing fd 4 (which must be EBADF so libc stops).
const PRESTAT: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "fd_prestat_get"
        (func $pg (param i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_prestat_dir_name"
        (func $pn (param i32 i32 i32) (result i32)))
      (memory 1)
      (func (export "run") (result i32)
        (drop (call $pg (i32.const 3) (i32.const 0)))
        (drop (call $pn (i32.const 3) (i32.const 16) (i32.const 8)))
        (call $pg (i32.const 4) (i32.const 32))))
    "#;

#[test]
fn fd_prestat_advertises_one_preopen_dir() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    // Probing fd 4 must report EBADF so wasi-libc stops scanning preopens.
    assert_eq!(i.func2(), 8);
    assert_eq!(i.mem()[0], 0, \"fd 3 should be a preopen directory (tag 0)\");
    let name_len = u32::from_le_bytes([i.mem()[4], i.mem()[5], i.mem()[6], i.mem()[7]]);
    assert_eq!(name_len, 1, \"the preopen name \\\".\\\" is one byte\");
    assert_eq!(i.mem()[16], b'.', \"the preopen dir name is \\\".\\\"\");
}
";
    let (bin, dir) = compile("prestat", PRESTAT, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "prestat assertions failed");
}

// path_open opens a real file in the preopen dir and fd_read reads it. The path
// "input.txt" lives at offset 100; an iovec at 0 points at offset 200 (cap 64);
// the opened fd is stored at 300. `open_and_read` returns the read errno and
// stores the byte count at offset 8.
const OPEN_READ: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_read"
        (func $rd (param i32 i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (data (i32.const 0) "\c8\00\00\00\40\00\00\00")
      (func (export "open_and_read") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (call $rd (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i32.const 8))))
    "#;

#[test]
fn path_open_then_fd_read_reads_a_real_file() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    let errno = i.func2();
    assert_eq!(errno, 0, \"read should succeed\");
    // The freshly opened file gets the first free descriptor, 4.
    let fd = u32::from_le_bytes([i.mem()[300], i.mem()[301], i.mem()[302], i.mem()[303]]);
    assert_eq!(fd, 4, \"first opened file descriptor should be 4\");
    let n = u32::from_le_bytes([i.mem()[8], i.mem()[9], i.mem()[10], i.mem()[11]]) as usize;
    assert_eq!(&i.mem()[200..200 + n], b\"file-contents-123\\n\");
}
";
    let (bin, dir) = compile("open_read", OPEN_READ, extra);
    std::fs::write(dir.join("input.txt"), b"file-contents-123\n").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "path_open+fd_read assertions failed");
}

// path_open with O_CREAT|O_TRUNC creates a file, fd_write persists bytes, and
// fd_close releases it. "out.txt" at 100; iovec at 0 -> offset 200 (len 9);
// the 9 bytes "persisted" at 200. `run` returns the fd_close errno.
const CREATE_WRITE: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_write"
        (func $wr (param i32 i32 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_close"
        (func $cl (param i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "out.txt")
      (data (i32.const 0) "\c8\00\00\00\09\00\00\00")
      (data (i32.const 200) "persisted")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 7)
                        (i32.const 9) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 300)))
        (drop (call $wr (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i32.const 308)))
        (call $cl (i32.load (i32.const 300)))))
    "#;

#[test]
fn path_open_create_then_fd_write_persists_to_disk() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func3(), 0, \"close should succeed\");
}
";
    let (bin, dir) = compile("create_write", CREATE_WRITE, extra);
    let out_path = dir.join("out.txt");
    let _ = std::fs::remove_file(&out_path);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "create/write/close failed");
    let written = std::fs::read(&out_path).expect("output file should exist");
    assert_eq!(written, b"persisted");
}

// fd_filestat_get reports an opened file's size and type. Opens "input.txt"
// then writes its 64-byte filestat at offset 400; `run` returns the errno.
const FILESTAT: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_filestat_get"
        (func $fs (param i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (call $fs (i32.load (i32.const 300)) (i32.const 400))))
    "#;

#[test]
fn fd_filestat_get_reports_file_size_and_type() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, \"filestat should succeed\");
    assert_eq!(i.mem()[416], 4, \"a regular file has filetype 4\");
    let size = u64::from_le_bytes([
        i.mem()[432], i.mem()[433], i.mem()[434], i.mem()[435],
        i.mem()[436], i.mem()[437], i.mem()[438], i.mem()[439],
    ]);
    assert_eq!(size, 10, \"file size in bytes\");
}
";
    let (bin, dir) = compile("filestat", FILESTAT, extra);
    std::fs::write(dir.join("input.txt"), b"0123456789").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_filestat_get assertions failed");
}

// With a file table, fd_fdstat_get must describe opened files and the preopen
// directory (not just stdio) — Rust's `File::open` calls it right after
// `path_open`, so returning EBADF there would break every real file open.
// Opens "input.txt" (fd 4) and writes fd 4's fdstat at 400 and fd 3's at 424.
const FDSTAT_FILE: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_fdstat_get"
        (func $fd (param i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (drop (call $fd (i32.const 3) (i32.const 424)))
        (call $fd (i32.load (i32.const 300)) (i32.const 400))))
    "#;

#[test]
fn fd_fdstat_get_describes_open_files_and_the_preopen_dir() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, \"fdstat on an open file should succeed\");
    assert_eq!(i.mem()[400], 4, \"an opened file has filetype 4 (regular file)\");
    assert_eq!(i.mem()[424], 3, \"the preopen fd 3 has filetype 3 (directory)\");
}
";
    let (bin, dir) = compile("fdstat_file", FDSTAT_FILE, extra);
    std::fs::write(dir.join("input.txt"), b"hi").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_fdstat_get file assertions failed");
}

// path_open must refuse to escape the preopen directory. "../escape" resolves
// above the preopen root, so it returns ENOTCAPABLE (76) without opening.
const ESCAPE: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "../escape")
      (func (export "run") (result i32)
        (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                  (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300))))
    "#;

#[test]
fn path_open_rejects_parent_directory_escape() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 76, \"escaping the preopen must return ENOTCAPABLE\");
}
";
    let (bin, dir) = compile("escape", ESCAPE, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "escape rejection assertions failed");
}

// fd_pread reads at an explicit offset without moving the file position. Opens
// "input.txt", then preads at offset 5 into an iovec (offset 0 -> buffer 200,
// cap 64); `run` returns the errno and stores the byte count at offset 8.
const PREAD: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_pread"
        (func $pr (param i32 i32 i32 i64 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (data (i32.const 0) "\c8\00\00\00\40\00\00\00")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (call $pr (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i64.const 5) (i32.const 8))))
    "#;

#[test]
fn fd_pread_reads_at_an_offset() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, \"pread should succeed\");
    let n = u32::from_le_bytes([i.mem()[8], i.mem()[9], i.mem()[10], i.mem()[11]]) as usize;
    assert_eq!(&i.mem()[200..200 + n], b\"contents-123\\n\", \"pread reads from offset 5\");
}
";
    let (bin, dir) = compile("pread", PREAD, extra);
    std::fs::write(dir.join("input.txt"), b"file-contents-123\n").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_pread assertions failed");
}

// fd_pwrite writes at an explicit offset without moving the file position
// (`write_at`). Opens an existing writable "pout.txt", pwrites "XYZ" (iovec at
// 0 -> buffer 200, len 3) at offset 4, and stores the byte count at 308.
const PWRITE: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_pwrite"
        (func $pw (param i32 i32 i32 i64 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "pout.txt")
      (data (i32.const 0) "\c8\00\00\00\03\00\00\00")
      (data (i32.const 200) "XYZ")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 8)
                        (i32.const 0) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 300)))
        (call $pw (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i64.const 4) (i32.const 308))))
    "#;

#[test]
fn fd_pwrite_writes_at_an_offset() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, \"pwrite should succeed\");
    let n = u32::from_le_bytes([i.mem()[308], i.mem()[309], i.mem()[310], i.mem()[311]]);
    assert_eq!(n, 3, \"three bytes written\");
}
";
    let (bin, dir) = compile("pwrite", PWRITE, extra);
    let out_path = dir.join("pout.txt");
    std::fs::write(&out_path, b"AAAAAAAAAA").expect("seed output file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_pwrite assertions failed");
    let written = std::fs::read(&out_path).expect("output file should exist");
    assert_eq!(written, b"AAAAXYZAAA", "pwrite overwrites bytes 4..7");
}

// path_filestat_get stats a path within the preopen without opening it, so it
// needs no file-descriptor table. It writes a 64-byte filestat at offset 400
// for "input.txt"; `run` returns the errno.
const PATH_FILESTAT: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_filestat_get"
        (func $pf (param i32 i32 i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (func (export "run") (result i32)
        (call $pf (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9) (i32.const 400))))
    "#;

#[test]
fn path_filestat_get_reports_size_and_type_without_opening() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"path_filestat_get should succeed\");
    assert_eq!(i.mem()[416], 4, \"a regular file has filetype 4\");
    let size = u64::from_le_bytes([
        i.mem()[432], i.mem()[433], i.mem()[434], i.mem()[435],
        i.mem()[436], i.mem()[437], i.mem()[438], i.mem()[439],
    ]);
    assert_eq!(size, 10, \"file size in bytes\");
}
";
    let (bin, dir) = compile("path_filestat", PATH_FILESTAT, extra);
    std::fs::write(dir.join("input.txt"), b"0123456789").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "path_filestat_get assertions failed");
}

#[test]
fn path_filestat_get_rejects_parent_directory_escape() {
    // Like path_open, a path escaping the preopen via ".." is ENOTCAPABLE (76).
    let wat = r#"
        (module
          (import "wasi_snapshot_preview1" "path_filestat_get"
            (func $pf (param i32 i32 i32 i32 i32) (result i32)))
          (memory 1)
          (data (i32.const 100) "../escape")
          (func (export "run") (result i32)
            (call $pf (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9) (i32.const 400))))
        "#;
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 76, \"escaping the preopen must return ENOTCAPABLE\");
}
";
    let (bin, dir) = compile("path_filestat_escape", wat, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(
        status.success(),
        "path_filestat_get escape rejection failed"
    );
}

// path_create_directory makes a directory within the preopen without a file
// table. "newdir" (6 bytes) at offset 100; `run` returns the errno.
const CREATE_DIR: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_create_directory"
        (func $md (param i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "newdir")
      (func (export "run") (result i32)
        (call $md (i32.const 3) (i32.const 100) (i32.const 6))))
    "#;

#[test]
fn path_create_directory_makes_a_dir() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"create_directory should succeed\");
}
";
    let (bin, dir) = compile("create_dir", CREATE_DIR, extra);
    let made = dir.join("newdir");
    let _ = std::fs::remove_dir(&made);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "create_directory assertions failed");
    assert!(made.is_dir(), "the directory should exist on disk");
    let _ = std::fs::remove_dir(&made);
}

// path_remove_directory removes an (empty) directory within the preopen.
// "rmdir" (5 bytes) at offset 100; `run` returns the errno.
const RM_DIR: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_remove_directory"
        (func $rd (param i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "rmdir")
      (func (export "run") (result i32)
        (call $rd (i32.const 3) (i32.const 100) (i32.const 5))))
    "#;

#[test]
fn path_remove_directory_removes_a_dir() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"remove_directory should succeed\");
}
";
    let (bin, dir) = compile("rm_dir", RM_DIR, extra);
    let target = dir.join("rmdir");
    std::fs::create_dir_all(&target).expect("seed dir");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "remove_directory assertions failed");
    assert!(!target.exists(), "the directory should be gone");
}

// path_unlink_file deletes a regular file within the preopen. "victim.txt"
// (10 bytes) at offset 100; `run` returns the errno.
const UNLINK: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_unlink_file"
        (func $ul (param i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "victim.txt")
      (func (export "run") (result i32)
        (call $ul (i32.const 3) (i32.const 100) (i32.const 10))))
    "#;

#[test]
fn path_unlink_file_deletes_a_file() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"unlink_file should succeed\");
}
";
    let (bin, dir) = compile("unlink", UNLINK, extra);
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"delete me").expect("seed file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "unlink_file assertions failed");
    assert!(!victim.exists(), "the file should be gone");
}

// path_rename renames a file within the preopen (both dirfds are 3). "old.txt"
// (7 bytes) at 100 and "new.txt" (7 bytes) at 120; `run` returns the errno.
const RENAME: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_rename"
        (func $mv (param i32 i32 i32 i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "old.txt")
      (data (i32.const 120) "new.txt")
      (func (export "run") (result i32)
        (call $mv (i32.const 3) (i32.const 100) (i32.const 7)
                  (i32.const 3) (i32.const 120) (i32.const 7))))
    "#;

#[test]
fn path_rename_moves_a_file() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"rename should succeed\");
}
";
    let (bin, dir) = compile("rename", RENAME, extra);
    let old = dir.join("old.txt");
    let new = dir.join("new.txt");
    let _ = std::fs::remove_file(&new);
    std::fs::write(&old, b"renamed-contents").expect("seed file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "rename assertions failed");
    assert!(!old.exists(), "the old name should be gone");
    assert_eq!(
        std::fs::read(&new).expect("renamed file should exist"),
        b"renamed-contents",
    );
    let _ = std::fs::remove_file(&new);
}

// path_symlink creates a symlink within the preopen. The target "input.txt"
// (9 bytes, link *contents*, not containment-checked) is at 100; the link path
// "link.txt" (8 bytes) at 120; `run` returns the errno.
const SYMLINK: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_symlink"
        (func $sl (param i32 i32 i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (data (i32.const 120) "link.txt")
      (func (export "run") (result i32)
        (call $sl (i32.const 100) (i32.const 9) (i32.const 3) (i32.const 120) (i32.const 8))))
    "#;

#[test]
fn path_symlink_creates_a_symlink() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, \"symlink should succeed\");
}
";
    let (bin, dir) = compile("symlink", SYMLINK, extra);
    let link = dir.join("link.txt");
    let _ = std::fs::remove_file(&link);
    std::fs::write(dir.join("input.txt"), b"target-data").expect("seed target");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "symlink assertions failed");
    let meta = std::fs::symlink_metadata(&link).expect("link should exist");
    assert!(
        meta.file_type().is_symlink(),
        "link.txt should be a symlink"
    );
    assert_eq!(
        std::fs::read_link(&link).expect("read_link"),
        std::path::Path::new("input.txt"),
        "the symlink target is stored verbatim",
    );
    assert_eq!(
        std::fs::read(&link).expect("read through symlink"),
        b"target-data",
    );
    let _ = std::fs::remove_file(&link);
}

#[test]
fn path_create_directory_rejects_parent_directory_escape() {
    // Like path_open, a path escaping the preopen via ".." is ENOTCAPABLE (76).
    let wat = r#"
        (module
          (import "wasi_snapshot_preview1" "path_create_directory"
            (func $md (param i32 i32 i32) (result i32)))
          (memory 1)
          (data (i32.const 100) "../escape")
          (func (export "run") (result i32)
            (call $md (i32.const 3) (i32.const 100) (i32.const 9))))
        "#;
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 76, \"escaping the preopen must return ENOTCAPABLE\");
}
";
    let (bin, dir) = compile("create_dir_escape", wat, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "create_directory escape rejection failed");
}

// fd_readdir on the preopen fd 3 enumerates the current directory. The listing
// must contain the synthetic "." and ".." plus a real marker file on disk.
// Buffer at 1000 (len 4096); bufused stored at 400; `run` returns the errno.
// Importing fd_readdir alone still provisions the file table (it forces it).
const READDIR_FD3: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "fd_readdir"
        (func $rd (param i32 i32 i32 i64 i32) (result i32)))
      (memory 1)
      (func (export "run") (result i32)
        (call $rd (i32.const 3) (i32.const 1000) (i32.const 4096) (i64.const 0) (i32.const 400))))
    "#;

#[test]
fn fd_readdir_on_preopen_lists_current_dir() {
    let extra = r#"
fn parse(mem: &[u8], base: usize, bufused: usize) -> Vec<(String, u8)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 24 <= bufused {
        let hb = base + off;
        let namlen =
            u32::from_le_bytes([mem[hb + 16], mem[hb + 17], mem[hb + 18], mem[hb + 19]]) as usize;
        let dtype = mem[hb + 20];
        if off + 24 + namlen > bufused {
            break;
        }
        off += 24;
        let name = String::from_utf8(mem[base + off..base + off + namlen].to_vec()).unwrap();
        off += namlen;
        out.push((name, dtype));
    }
    out
}

fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, "readdir on fd 3 should succeed");
    let bufused =
        u32::from_le_bytes([i.mem()[400], i.mem()[401], i.mem()[402], i.mem()[403]]) as usize;
    let names: Vec<String> = parse(i.mem(), 1000, bufused)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(names.iter().any(|n| n == "."), "listing must contain .");
    assert!(names.iter().any(|n| n == ".."), "listing must contain ..");
    assert!(
        names.iter().any(|n| n == "marker.txt"),
        "listing must contain the marker file, got {names:?}"
    );
}
"#;
    let (bin, dir) = compile("readdir_fd3", READDIR_FD3, extra);
    std::fs::write(dir.join("marker.txt"), b"m").expect("write marker file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_readdir fd 3 assertions failed");
}

// fd_readdir enumerates a directory opened via path_open. A subdir "rd" holds
// "a.txt" (file), "b.txt" (file), and "sub" (dir). path_open("rd") yields fd 4;
// fd_readdir(4) packs dirents into a 512-byte buffer at 1000, storing bufused
// at 400. The listing must be exactly {".","..","a.txt","b.txt","sub"} with the
// right filetypes (directory=3, regular file=4).
const READDIR_SUBDIR: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_readdir"
        (func $rd (param i32 i32 i32 i64 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "rd")
      (func (export "run") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 2)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (call $rd (i32.load (i32.const 300)) (i32.const 1000) (i32.const 512) (i64.const 0) (i32.const 400))))
    "#;

#[test]
fn fd_readdir_lists_an_opened_subdirectory_with_filetypes() {
    let extra = r#"
fn parse(mem: &[u8], base: usize, bufused: usize) -> Vec<(String, u8)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 24 <= bufused {
        let hb = base + off;
        let namlen =
            u32::from_le_bytes([mem[hb + 16], mem[hb + 17], mem[hb + 18], mem[hb + 19]]) as usize;
        let dtype = mem[hb + 20];
        if off + 24 + namlen > bufused {
            break;
        }
        off += 24;
        let name = String::from_utf8(mem[base + off..base + off + namlen].to_vec()).unwrap();
        off += namlen;
        out.push((name, dtype));
    }
    out
}

fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "readdir on the opened subdir should succeed");
    let bufused =
        u32::from_le_bytes([i.mem()[400], i.mem()[401], i.mem()[402], i.mem()[403]]) as usize;
    let mut got = parse(i.mem(), 1000, bufused);
    got.sort();
    let mut want = vec![
        (".".to_string(), 3u8),
        ("..".to_string(), 3u8),
        ("a.txt".to_string(), 4u8),
        ("b.txt".to_string(), 4u8),
        ("sub".to_string(), 3u8),
    ];
    want.sort();
    assert_eq!(got, want, "readdir listing mismatch");
}
"#;
    let (bin, dir) = compile("readdir_subdir", READDIR_SUBDIR, extra);
    let rd = dir.join("rd");
    let _ = std::fs::remove_dir_all(&rd);
    std::fs::create_dir_all(rd.join("sub")).expect("seed subdir");
    std::fs::write(rd.join("a.txt"), b"a").expect("seed a.txt");
    std::fs::write(rd.join("b.txt"), b"b").expect("seed b.txt");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_readdir subdir assertions failed");
    let _ = std::fs::remove_dir_all(&rd);
}

// fd_readdir paginates: with a 40-byte buffer that holds one full record plus a
// truncated next header, the guest resumes from the last complete entry's
// `d_next` cookie until a call comes back un-truncated (bufused < buf_len). The
// accumulated set must still be the full directory. `open` opens "rd" (fd at
// 300); `readdir` takes a cookie and reads at buffer 1000 (len 40), bufused 400.
const READDIR_PAGED: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_readdir"
        (func $rd (param i32 i32 i32 i64 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "rd")
      (func (export "open") (result i32)
        (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 2)
                  (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
      (func (export "readdir") (param i64) (result i32)
        (call $rd (i32.load (i32.const 300)) (i32.const 1000) (i32.const 40) (local.get 0) (i32.const 400))))
    "#;

#[test]
fn fd_readdir_paginates_across_a_small_buffer() {
    let extra = r#"
fn main() {
    const BUF: usize = 1000;
    const BUF_LEN: usize = 40;
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "open should succeed");
    let mut cookie: i64 = 0;
    let mut all: Vec<String> = Vec::new();
    loop {
        assert_eq!(i.func3(cookie), 0, "readdir page should succeed");
        let bufused =
            u32::from_le_bytes([i.mem()[400], i.mem()[401], i.mem()[402], i.mem()[403]]) as usize;
        let mut off = 0usize;
        let mut last_next: Option<i64> = None;
        while off + 24 <= bufused {
            let hb = BUF + off;
            let dnext = u64::from_le_bytes([
                i.mem()[hb], i.mem()[hb + 1], i.mem()[hb + 2], i.mem()[hb + 3],
                i.mem()[hb + 4], i.mem()[hb + 5], i.mem()[hb + 6], i.mem()[hb + 7],
            ]) as i64;
            let namlen = u32::from_le_bytes([
                i.mem()[hb + 16], i.mem()[hb + 17], i.mem()[hb + 18], i.mem()[hb + 19],
            ]) as usize;
            if off + 24 + namlen > bufused {
                break;
            }
            off += 24;
            all.push(String::from_utf8(i.mem()[BUF + off..BUF + off + namlen].to_vec()).unwrap());
            off += namlen;
            last_next = Some(dnext);
        }
        if bufused < BUF_LEN {
            break;
        }
        match last_next {
            Some(n) => cookie = n,
            None => panic!("buffer too small to hold even one entry"),
        }
    }
    all.sort();
    let mut want = vec![
        ".".to_string(),
        "..".to_string(),
        "a.txt".to_string(),
        "b.txt".to_string(),
        "sub".to_string(),
    ];
    want.sort();
    assert_eq!(all, want, "paginated readdir lost or duplicated entries");
}
"#;
    let (bin, dir) = compile("readdir_paged", READDIR_PAGED, extra);
    let rd = dir.join("rd");
    let _ = std::fs::remove_dir_all(&rd);
    std::fs::create_dir_all(rd.join("sub")).expect("seed subdir");
    std::fs::write(rd.join("a.txt"), b"a").expect("seed a.txt");
    std::fs::write(rd.join("b.txt"), b"b").expect("seed b.txt");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_readdir pagination assertions failed");
    let _ = std::fs::remove_dir_all(&rd);
}

// path_link creates a hard link within the preopen (both dirfds are 3, both
// paths contained). "orig.txt" (8 bytes) at 100 and "hard.txt" (8 bytes) at
// 120; `run` returns the errno. The link must share the original's contents.
const LINK: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_link"
        (func $ln (param i32 i32 i32 i32 i32 i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "orig.txt")
      (data (i32.const 120) "hard.txt")
      (func (export "run") (result i32)
        (call $ln (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 8)
                  (i32.const 3) (i32.const 120) (i32.const 8))))
    "#;

#[test]
fn path_link_creates_a_hard_link() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, "path_link should succeed");
}
"#;
    let (bin, dir) = compile("link", LINK, extra);
    let orig = dir.join("orig.txt");
    let hard = dir.join("hard.txt");
    let _ = std::fs::remove_file(&hard);
    std::fs::write(&orig, b"linked-contents").expect("seed original");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "path_link assertions failed");
    assert_eq!(
        std::fs::read(&hard).expect("hard link should exist"),
        b"linked-contents",
    );
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        std::fs::metadata(&orig).expect("orig meta").ino(),
        std::fs::metadata(&hard).expect("hard meta").ino(),
        "a hard link shares the original's inode",
    );
    let _ = std::fs::remove_file(&hard);
}

// `with_preopen_root` re-points the single preopen away from the process CWD.
// `fd_prestat_dir_name` must then advertise the configured name (its byte
// length in the prestat), so wasi-libc maps guest paths against that root.
#[test]
fn with_preopen_root_advertises_the_configured_name() {
    let extra = "\
fn main() {
    let mut i = Instance::new().with_preopen_root(\"root_sub\");
    assert_eq!(i.func2(), 8, \"probing fd 4 must report EBADF\");
    assert_eq!(i.mem()[0], 0, \"fd 3 should be a preopen directory (tag 0)\");
    let name_len = u32::from_le_bytes([i.mem()[4], i.mem()[5], i.mem()[6], i.mem()[7]]);
    assert_eq!(name_len, 8, \"the preopen name \\\"root_sub\\\" is eight bytes\");
    assert_eq!(&i.mem()[16..24], b\"root_sub\", \"the preopen dir name is the configured root\");
}
";
    let (bin, dir) = compile("preopen_name", PRESTAT, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "custom preopen name assertions failed");
}

// With a custom preopen root, `path_open` resolves the guest path *within that
// root*, not the process CWD. The file lives at `<cwd>/root_sub/input.txt`; the
// child runs from `<cwd>`, so only a root redirect finds it (the default "."
// preopen would look for `<cwd>/input.txt`, which does not exist).
#[test]
fn with_preopen_root_redirects_path_open() {
    let extra = "\
fn main() {
    let mut i = Instance::new().with_preopen_root(\"root_sub\");
    let errno = i.func2();
    assert_eq!(errno, 0, \"read through the custom preopen root should succeed\");
    let n = u32::from_le_bytes([i.mem()[8], i.mem()[9], i.mem()[10], i.mem()[11]]) as usize;
    assert_eq!(&i.mem()[200..200 + n], b\"under-the-root\\n\");
}
";
    let (bin, dir) = compile("preopen_open", OPEN_READ, extra);
    let root = dir.join("root_sub");
    std::fs::create_dir_all(&root).expect("create preopen root");
    std::fs::write(root.join("input.txt"), b"under-the-root\n").expect("write input file");
    let _ = std::fs::remove_file(dir.join("input.txt"));
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(
        status.success(),
        "custom preopen path_open assertions failed"
    );
}

#[test]
fn fd_readdir_rejects_a_bogus_fd() {
    // A descriptor that was never opened is EBADF (8).
    let wat = r#"
        (module
          (import "wasi_snapshot_preview1" "fd_readdir"
            (func $rd (param i32 i32 i32 i64 i32) (result i32)))
          (memory 1)
          (func (export "run") (result i32)
            (call $rd (i32.const 99) (i32.const 1000) (i32.const 512) (i64.const 0) (i32.const 400))))
        "#;
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 8, "readdir on a bogus fd must return EBADF");
}
"#;
    let (bin, dir) = compile("readdir_bogus", wat, extra);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "fd_readdir bogus fd assertions failed");
}

// ---------------------------------------------------------------------------
// fd_tell, fd_sync/fd_datasync, fd_advise, fd_allocate, fd_filestat_set_size,
// fd_filestat_set_times, path_filestat_set_times, path_readlink,
// fd_fdstat_set_flags/rights and fd_renumber.
//
// Every module opens "f.txt" (fd 4) through `path_open` with the descriptor
// stored at 300; the exported-in-order helper functions then exercise one WASI
// call each and return its errno. The generated `main` calls them by index
// (`func{N}`, N = number of imports + position).
// ---------------------------------------------------------------------------

/// `path_open("f.txt")` for read+write, the new fd stored at 300.
const OPEN_F: &str = "(drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 5)
                        (i32.const 0) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 300)))";
const FD_F: &str = "(i32.load (i32.const 300))";
const PATH_OPEN_IMPORT: &str = r#"(import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))"#;

/// Compile `wat`, let `seed` prepare the temp directory, then run the
/// generated `main` there and require it to succeed.
fn exec(
    test: &str,
    wat: &str,
    extra: &str,
    seed: impl FnOnce(&std::path::Path),
) -> std::path::PathBuf {
    let (bin, dir) = compile(test, wat, extra);
    seed(&dir);
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "{test}: generated main assertions failed");
    dir
}

fn fs_module(imports: &str, funcs: &str) -> String {
    format!(
        r#"(module
      {PATH_OPEN_IMPORT}
      {imports}
      (memory 1)
      (data (i32.const 100) "f.txt")
      (data (i32.const 110) "g.txt")
      (data (i32.const 120) "link")
      (data (i32.const 140) "../x")
      {funcs})"#
    )
}

#[test]
fn fd_tell_reports_the_current_offset() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_seek"
             (func $seek (param i32 i64 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_tell"
             (func $tell (param i32 i32) (result i32)))"#,
        &format!(
            r#"(func (export "run") (result i32)
                 {OPEN_F}
                 (drop (call $seek {FD_F} (i64.const 5) (i32.const 0) (i32.const 308)))
                 (call $tell {FD_F} (i32.const 316)))
               (func (export "stdio") (result i32)
                 (call $tell (i32.const 1) (i32.const 316)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func3(), 0, "tell on an open file succeeds");
    let off = u64::from_le_bytes(i.mem()[316..324].try_into().unwrap());
    assert_eq!(off, 5, "tell reports the offset set by seek");
    assert_eq!(i.func4(), 70, "stdio is not seekable (ESPIPE)");
}
"#;
    exec("fd_tell", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"hello, world!").expect("seed");
    });
}

#[test]
fn fd_sync_and_datasync_flush_files_and_accept_stdio() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_sync" (func $sync (param i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_datasync" (func $dsync (param i32) (result i32)))"#,
        &format!(
            r#"(func (export "file") (result i32)
                 {OPEN_F}
                 (i32.or (call $sync {FD_F}) (call $dsync {FD_F})))
               (func (export "stdio") (result i32)
                 (i32.or (call $sync (i32.const 1)) (call $dsync (i32.const 2))))
               (func (export "bad") (result i32) (call $sync (i32.const 99)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func3(), 0, "sync/datasync on a file succeed");
    assert_eq!(i.func4(), 0, "stdio sync is a no-op success");
    assert_eq!(i.func5(), 8, "unknown fd is EBADF");
}
"#;
    exec("fd_sync", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"data").expect("seed");
    });
}

#[test]
fn fd_advise_validates_fd_and_advice() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_advise"
             (func $adv (param i32 i64 i64 i32) (result i32)))"#,
        &format!(
            r#"(func (export "ok") (result i32)
                 {OPEN_F}
                 (call $adv {FD_F} (i64.const 0) (i64.const 4) (i32.const 0)))
               (func (export "bad_advice") (result i32)
                 (call $adv (i32.const 4) (i64.const 0) (i64.const 4) (i32.const 9)))
               (func (export "bad_fd") (result i32)
                 (call $adv (i32.const 99) (i64.const 0) (i64.const 4) (i32.const 0)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "advice on an open file is accepted");
    assert_eq!(i.func3(), 28, "advice > 5 is EINVAL");
    assert_eq!(i.func4(), 8, "unknown fd is EBADF");
}
"#;
    exec("fd_advise", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"data").expect("seed");
    });
}

#[test]
fn fd_allocate_grows_but_never_shrinks() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_allocate"
             (func $alloc (param i32 i64 i64) (result i32)))"#,
        &format!(
            r#"(func (export "grow") (result i32)
                 {OPEN_F}
                 (call $alloc {FD_F} (i64.const 4) (i64.const 6)))
               (func (export "no_shrink") (result i32)
                 (call $alloc {FD_F} (i64.const 0) (i64.const 1)))
               (func (export "stdio") (result i32)
                 (call $alloc (i32.const 1) (i64.const 0) (i64.const 1)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    assert_eq!(i.func3(), 0, "a range inside the file leaves its size alone");
    assert_eq!(i.func4(), 70, "stdio is ESPIPE");
}
"#;
    let dir = exec("fd_allocate", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"abc").expect("seed");
    });
    assert_eq!(std::fs::metadata(dir.join("f.txt")).unwrap().len(), 10);
}

#[test]
fn fd_filestat_set_size_truncates_and_extends() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_filestat_set_size"
             (func $sz (param i32 i64) (result i32)))"#,
        &format!(
            r#"(func (export "shrink") (result i32)
                 {OPEN_F}
                 (call $sz {FD_F} (i64.const 2)))
               (func (export "grow") (result i32)
                 (call $sz {FD_F} (i64.const 8)))
               (func (export "stdio") (result i32)
                 (call $sz (i32.const 1) (i64.const 0)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    assert_eq!(i.func3(), 0);
    assert_eq!(i.func4(), 70, "stdio cannot be resized");
}
"#;
    let dir = exec("fd_set_size", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"abcdef").expect("seed");
    });
    assert_eq!(
        std::fs::read(dir.join("f.txt")).unwrap(),
        b"ab\0\0\0\0\0\0",
        "truncated to 2 then zero-extended to 8",
    );
}

#[test]
fn fd_filestat_set_times_sets_explicit_times() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_filestat_set_times"
             (func $st (param i32 i64 i64 i32) (result i32)))"#,
        &format!(
            r#"(func (export "set") (result i32)
                 {OPEN_F}
                 (call $st {FD_F} (i64.const 4000000000000000000) (i64.const 1700000000000000000)
                           (i32.const 5)))
               (func (export "conflict") (result i32)
                 (call $st {FD_F} (i64.const 0) (i64.const 0) (i32.const 3)))
               (func (export "stdio") (result i32)
                 (call $st (i32.const 1) (i64.const 0) (i64.const 0) (i32.const 1)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    assert_eq!(i.func3(), 28, "ATIM and ATIM_NOW together are EINVAL");
    assert_eq!(i.func4(), 70, "stdio has no settable times");
}
"#;
    let dir = exec("fd_set_times", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
    read_like_a_bystander(&dir.join("f.txt"));
    let meta = std::fs::metadata(dir.join("f.txt")).unwrap();
    let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    assert_eq!(meta.accessed().unwrap(), at(4_000_000_000));
    assert_eq!(meta.modified().unwrap(), at(1_700_000_000));
}

#[test]
fn path_filestat_set_times_sets_times_and_guards_paths() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_filestat_set_times"
             (func $pst (param i32 i32 i32 i32 i64 i64 i32) (result i32)))"#,
        r#"(func (export "set") (result i32)
             (call $pst (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                        (i64.const 4000000000000000000) (i64.const 1700000000000000000) (i32.const 5)))
           (func (export "nofollow_symlink") (result i32)
             (call $pst (i32.const 3) (i32.const 0) (i32.const 120) (i32.const 4)
                        (i64.const 0) (i64.const 0) (i32.const 5)))
           (func (export "escape") (result i32)
             (call $pst (i32.const 3) (i32.const 1) (i32.const 140) (i32.const 4)
                        (i64.const 0) (i64.const 0) (i32.const 5)))
           (func (export "missing") (result i32)
             (call $pst (i32.const 3) (i32.const 1) (i32.const 110) (i32.const 5)
                        (i64.const 0) (i64.const 0) (i32.const 5)))
           (func (export "missing_unchanged") (result i32)
             (call $pst (i32.const 3) (i32.const 1) (i32.const 110) (i32.const 5)
                        (i64.const 0) (i64.const 0) (i32.const 0)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    assert_eq!(i.func3(), 58, "NOFOLLOW on a symlink cannot be honoured (ENOTSUP)");
    assert_eq!(i.func4(), 76, "escaping the preopen is ENOTCAPABLE");
    assert_eq!(i.func5(), 44, "a missing path is ENOENT");
    assert_eq!(i.func6(), 44, "a missing path is ENOENT even with no time to set");
}
"#;
    let dir = exec("path_set_times", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
        let _ = std::fs::remove_file(d.join("g.txt"));
        let _ = std::fs::remove_file(d.join("link"));
        std::os::unix::fs::symlink("f.txt", d.join("link")).expect("symlink");
    });
    read_like_a_bystander(&dir.join("f.txt"));
    let meta = std::fs::metadata(dir.join("f.txt")).unwrap();
    let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    assert_eq!(meta.accessed().unwrap(), at(4_000_000_000));
    assert_eq!(meta.modified().unwrap(), at(1_700_000_000));
}

/// Like [`exec`], but kills the binary after a minute, so a guest call that blocks the
/// host fails the test instead of hanging it.
fn exec_bounded(
    test: &str,
    wat: &str,
    extra: &str,
    seed: impl FnOnce(&std::path::Path),
) -> std::path::PathBuf {
    let (bin, dir) = compile(test, wat, extra);
    seed(&dir);
    let mut child = Command::new(&bin)
        .current_dir(&dir)
        .spawn()
        .expect("run generated binary");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll generated binary") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            child.kill().expect("kill hung binary");
            child.wait().expect("reap hung binary");
            panic!("{test}: the generated binary blocked");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success(), "{test}: generated main assertions failed");
    dir
}

// Setting times must not open the file: opening a FIFO with no writer for reading blocks,
// and a file without read permission cannot be opened although its owner may set its times.
const PATH_SET_TIMES: &str = r#"(import "wasi_snapshot_preview1" "path_filestat_set_times"
     (func $pst (param i32 i32 i32 i32 i64 i64 i32) (result i32)))"#;
const SET_TIMES_FUNCS: &str = r#"
    (func (export "follow") (result i32)
      (call $pst (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                 (i64.const 4000000000000000000) (i64.const 1700000000000000000) (i32.const 5)))
    (func (export "nofollow") (result i32)
      (call $pst (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 5)
                 (i64.const 4100000000000000000) (i64.const 0) (i32.const 1)))"#;
const SET_TIMES_MAIN: &str = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "setting both times");
    assert_eq!(i.func3(), 0, "setting only atim");
}
"#;

fn seed_fifo(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let made = Command::new("mkfifo").arg(path).status();
    assert!(made.expect("run mkfifo").success(), "mkfifo failed");
}

// The access times the tests set are in the future (2096), newer than any modification time
// they pair with. An access time older than the modification or change time is moved to now by
// the next read (APFS, Linux `relatime`), and Spotlight or a virus scanner may read a scratch
// file at any moment (#637). Not a nearer date: the tests would fail once it had passed.

/// Reads a file or lists a directory, as Spotlight or a virus scanner may at any moment:
/// the times a test sets must survive that. Refusals are ignored.
fn read_like_a_bystander(path: &std::path::Path) {
    let meta = std::fs::metadata(path).unwrap();
    if meta.is_file() {
        let _ = std::fs::read(path);
    } else if meta.is_dir() {
        let _ = std::fs::read_dir(path).map(|entries| entries.count());
    }
}

fn assert_set_times(path: &std::path::Path) {
    read_like_a_bystander(path);
    let meta = std::fs::metadata(path).unwrap();
    let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    assert_eq!(meta.accessed().unwrap(), at(4_100_000_000));
    assert_eq!(
        meta.modified().unwrap(),
        at(1_700_000_000),
        "an unset time is kept"
    );
}

#[test]
fn path_filestat_set_times_does_not_block_on_a_fifo() {
    let wat = fs_module(PATH_SET_TIMES, SET_TIMES_FUNCS);
    let dir = exec_bounded("set_times_fifo", &wat, SET_TIMES_MAIN, |d| {
        seed_fifo(&d.join("f.txt"));
    });
    assert_set_times(&dir.join("f.txt"));
}

// The other path functions that open a handle on the way or on the final name: a stat
// (`O_PATH` / `O_NONBLOCK`) and a FIFO met as a directory (`O_DIRECTORY`) return at once.
#[test]
fn path_lookups_do_not_block_on_a_fifo() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_filestat_get"
             (func $stat (param i32 i32 i32 i32 i32) (result i32)))"#,
        r#"(data (i32.const 160) "f.txt/x")
           (func (export "stat") (result i32)
             (call $stat (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5) (i32.const 400)))
           (func (export "through") (result i32)
             (call $stat (i32.const 3) (i32.const 1) (i32.const 160) (i32.const 7) (i32.const 400)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    assert_eq!(i.func3(), 54, "a FIFO is not a directory (ENOTDIR)");
}
"#;
    exec_bounded("stat_fifo", &wat, extra, |d| seed_fifo(&d.join("f.txt")));
}

#[test]
fn path_filestat_set_times_needs_no_read_permission() {
    use std::os::unix::fs::PermissionsExt;
    let wat = fs_module(PATH_SET_TIMES, SET_TIMES_FUNCS);
    let dir = exec_bounded("set_times_unreadable", &wat, SET_TIMES_MAIN, |d| {
        let _ = std::fs::remove_file(d.join("f.txt"));
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
        std::fs::set_permissions(d.join("f.txt"), std::fs::Permissions::from_mode(0o000))
            .expect("chmod");
    });
    assert_set_times(&dir.join("f.txt"));
}

// stat(2) needs search permission on the parent only, so neither may the guest's stat.
#[test]
fn path_filestat_get_needs_no_read_permission() {
    use std::os::unix::fs::PermissionsExt;
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_filestat_get"
             (func $stat (param i32 i32 i32 i32 i32) (result i32)))"#,
        r#"(data (i32.const 160) "d")
           (func (export "file") (result i32)
             (call $stat (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5) (i32.const 400)))
           (func (export "dir") (result i32)
             (call $stat (i32.const 3) (i32.const 1) (i32.const 160) (i32.const 1) (i32.const 500)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "stat of an unreadable file");
    assert_eq!(i.mem()[416], 4, "regular file");
    assert_eq!(u64::from_le_bytes(i.mem()[432..440].try_into().unwrap()), 10);
    assert_eq!(i.func3(), 0, "stat of an unreadable directory");
    assert_eq!(i.mem()[516], 3, "directory");
}
"#;
    let set_mode = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    // Restored on a failing run too: `cargo clean` cannot remove a mode-000 directory.
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let mut restore = None;
    exec_bounded("stat_unreadable", &wat, extra, |d| {
        let _ = std::fs::remove_file(d.join("f.txt"));
        std::fs::write(d.join("f.txt"), b"0123456789").expect("seed");
        set_mode(&d.join("f.txt"), 0o000);
        // A scratch directory may be left from an earlier run.
        if d.join("d").is_dir() {
            set_mode(&d.join("d"), 0o755);
        } else {
            std::fs::create_dir(d.join("d")).expect("seed dir");
        }
        set_mode(&d.join("d"), 0o000);
        restore = Some(Restore(d.join("d")));
    });
}

// path_open with fdflags NONBLOCK: opening a FIFO with no writer returns at once, a read
// that would block is EAGAIN, and the flag is reported and can be cleared. "f.txt" at 100
// is the FIFO; a read+write open (rights 66) is its own writer, so a read finds no data.
#[test]
fn path_open_nonblock_does_not_block_on_a_fifo() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_read" (func $rd (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_get" (func $get (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_set_flags"
             (func $set (param i32 i32) (result i32)))"#,
        r#"(data (i32.const 0) "\c8\00\00\00\40\00\00\00")
           (func $open (param $rights i64) (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                       (i32.const 0) (local.get $rights) (i64.const 0) (i32.const 4) (i32.const 300)))
           (func (export "open_reader") (result i32) (call $open (i64.const 2)))
           (func (export "open_both") (result i32) (call $open (i64.const 66)))
           (func (export "read") (result i32)
             (call $rd (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i32.const 8)))
           (func (export "get") (result i32)
             (call $get (i32.load (i32.const 300)) (i32.const 400)))
           (func (export "set") (param i32) (result i32)
             (call $set (i32.load (i32.const 300)) (local.get 0)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func5(), 0, "a read-only open with no writer returns");
    i.mem_mut()[8] = 0xff;
    assert_eq!(i.func7(), 0, "and reads as end of file");
    assert_eq!(i.mem()[8], 0);
    assert_eq!(i.func6(), 0);
    assert_eq!(i.func7(), 6, "a read that would block is EAGAIN");
    assert_eq!(i.func8(), 0);
    assert_eq!(i.mem()[402], 4, "fdstat reports NONBLOCK");
    assert_eq!(i.func9(2), 58, "DSYNC still cannot be set");
    assert_eq!(i.func9(0), 0, "NONBLOCK can be cleared");
    assert_eq!(i.func8(), 0);
    assert_eq!(i.mem()[402], 0);
    assert_eq!(i.func9(4), 0, "and set again");
    assert_eq!(i.func8(), 0);
    assert_eq!(i.mem()[402], 4);
    assert_eq!(i.func7(), 6);
}
"#;
    exec_bounded("open_nonblock_fifo", &wat, extra, |d| {
        seed_fifo(&d.join("f.txt"))
    });
}

// path_open with fdflags APPEND: every write goes to the end of the file, wherever the
// cursor is. The flag is reported, and can be cleared and set again.
#[test]
fn path_open_append_writes_at_the_end_of_the_file() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_write" (func $wr (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_seek"
             (func $seek (param i32 i64 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_get" (func $get (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_set_flags"
             (func $set (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_pwrite"
             (func $pwr (param i32 i32 i32 i64 i32) (result i32)))"#,
        r#"(data (i32.const 0) "\c8\00\00\00\02\00\00\00")
           (data (i32.const 200) "XY")
           (func (export "open") (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                       (i32.const 0) (i64.const 64) (i64.const 0) (i32.const 1) (i32.const 300)))
           (func (export "write") (result i32)
             (call $wr (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i32.const 8)))
           (func (export "rewind") (result i32)
             (call $seek (i32.load (i32.const 300)) (i64.const 0) (i32.const 0) (i32.const 320)))
           (func (export "get") (result i32)
             (call $get (i32.load (i32.const 300)) (i32.const 400)))
           (func (export "set") (param i32) (result i32)
             (call $set (i32.load (i32.const 300)) (local.get 0)))
           (func (export "pwrite") (result i32)
             (call $pwr (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i64.const 2)
                        (i32.const 8)))"#,
    );
    let extra = r#"
fn main() {
    let read = || std::fs::read_to_string("f.txt").unwrap();
    let mut i = Instance::new();
    assert_eq!(i.func6(), 0, "open");
    assert_eq!(i.func7(), 0);
    assert_eq!(read(), "helloXY", "the first write appends");
    assert_eq!(i.func8(), 0);
    assert_eq!(i.func7(), 0);
    assert_eq!(read(), "helloXYXY", "and so does a write after a seek");
    assert_eq!(i.func9(), 0);
    assert_eq!(i.mem()[402], 1, "fdstat reports APPEND");
    assert_eq!(i.func10(0), 0, "APPEND can be cleared");
    assert_eq!(i.func9(), 0);
    assert_eq!(i.mem()[402], 0);
    assert_eq!(i.func8(), 0);
    assert_eq!(i.func7(), 0);
    assert_eq!(read(), "XYlloXYXY", "a write then goes to the cursor");
    assert_eq!(i.func10(5), 0, "APPEND and NONBLOCK together");
    assert_eq!(i.func9(), 0);
    assert_eq!(i.mem()[402], 5);
    assert_eq!(i.func7(), 0);
    assert_eq!(read(), "XYlloXYXYXY");
    // pwrite on an APPEND descriptor is left to the host: Linux appends, macOS does not.
    assert_eq!(i.func11(), 0);
    let expected = if cfg!(target_os = "linux") { "XYlloXYXYXYXY" } else { "XYXYoXYXYXY" };
    assert_eq!(read(), expected);
}
"#;
    exec_bounded("open_append", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"hello").expect("seed");
    });
}

// path_open with fdflags DSYNC (2), RSYNC (8) and SYNC (16): the file is opened with the
// host's matching flag, which `fd_fdstat_get` reads back from the descriptor. macOS has no
// O_RSYNC, so RSYNC is ENOTSUP there, before the open has any effect. Linux's O_RSYNC is
// O_SYNC and reads back as SYNC. `set_flags` cannot change these, so it takes only the
// ones the descriptor already has.
#[test]
fn path_open_sync_flags_reach_the_descriptor() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_fdstat_get" (func $get (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_set_flags"
             (func $set (param i32 i32) (result i32)))"#,
        r#"(func (export "open") (param $fdflags i32) (param $oflags i32) (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                       (local.get $oflags) (i64.const 64) (i64.const 0) (local.get $fdflags)
                       (i32.const 300)))
           (func (export "get") (result i32)
             (call $get (i32.load (i32.const 300)) (i32.const 400)))
           (func (export "set") (param i32) (result i32)
             (call $set (i32.load (i32.const 300)) (local.get 0)))"#,
    );
    let extra = r#"
fn main() {
    let macos = cfg!(target_os = "macos");
    let mut i = Instance::new();
    let mut reported = |fdflags: i32| {
        assert_eq!(i.func3(fdflags, 0), 0, "open with fdflags {fdflags}");
        assert_eq!(i.func4(), 0);
        let got = i.mem()[402] as i32;
        assert_eq!(i.func5(got), 0, "the reported flags {got} can be set again");
        assert_eq!(i.func5(fdflags), 0, "so can the requested ones, {fdflags}");
        let other = if got == 0 { 2 } else { 0 };
        assert_eq!(i.func5(other), 58, "fdflags {fdflags} cannot change to {other}");
        got
    };
    assert_eq!(reported(0), 0);
    assert_eq!(reported(2), 2, "DSYNC");
    assert_eq!(reported(16), 16, "SYNC");
    assert_eq!(reported(16 | 1), 16 | 1, "SYNC with APPEND");
    if macos {
        assert_eq!(reported(2 | 16), 2 | 16);
        assert_eq!(i.func3(8, 8), 58, "RSYNC is ENOTSUP");
        assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x", "and nothing was truncated");
    } else {
        assert_eq!(reported(8), 16, "RSYNC");
        assert_eq!(reported(2 | 16), 16);
    }
}
"#;
    exec("open_sync_flags", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
}

// path_open with an fdflags bit preview1 does not define is ENOTSUP, as for
// fd_fdstat_set_flags, before the open has any effect.
#[test]
fn path_open_rejects_undefined_fdflags() {
    let wat = fs_module(
        "",
        r#"(func (export "open") (param $fdflags i32) (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                       (i32.const 8) (i64.const 64) (i64.const 0) (local.get $fdflags)
                       (i32.const 300)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    for fdflags in [0x20, 0x8000, 0x20 | 1] {
        assert_eq!(i.func1(fdflags), 58, "fdflags {fdflags:#x}");
        assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x", "nothing was truncated");
    }
}
"#;
    exec("open_undefined_fdflags", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
}

// fd_fdstat_get reports the descriptor flags of stdio too, e.g. APPEND for a `>>`
// redirect. The descriptor is shared with whoever started the program, so
// fd_fdstat_set_flags never changes it: only the flags it already has are accepted.
#[cfg(unix)]
#[test]
fn stdio_fdstat_reports_the_descriptor_flags() {
    const IMPORTS: &str = r#"
        (import "wasi_snapshot_preview1" "fd_fdstat_get" (func $get (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_fdstat_set_flags"
          (func $set (param i32 i32) (result i32)))"#;
    const FUNCS: &str = r#"
        (func (export "get") (param i32) (result i32) (call $get (local.get 0) (i32.const 400)))
        (func (export "set") (param i32 i32) (result i32)
          (call $set (local.get 0) (local.get 1)))"#;
    // With a file table (`path_open` imported) and without one.
    let with_files = fs_module(IMPORTS, FUNCS);
    let without = format!("(module {IMPORTS} (memory 1) {FUNCS})");
    for (name, wat, get) in [
        ("stdio_fdflags_files", with_files, 3),
        ("stdio_fdflags", without, 2),
    ] {
        let set = get + 1;
        let extra = format!(
            r#"
fn main() {{
    use std::os::fd::{{AsFd, AsRawFd}};
    use std::os::unix::fs::OpenOptionsExt;
    unsafe extern "C" {{
        fn dup2(from: i32, to: i32) -> i32;
    }}
    let macos = cfg!(target_os = "macos");
    let (nonblock, sync) = if macos {{ (0x4, 0x80) }} else {{ (0o4000, 0o4010000) }};
    let mut i = Instance::new();
    for (append, custom, want) in [(false, 0, 0), (true, 0, 1), (false, nonblock, 4), (true, sync, 17)] {{
        let mut open = std::fs::OpenOptions::new();
        let file = open.write(true).append(append).custom_flags(custom).open("f.txt").unwrap();
        for fd in 0..=2 {{
            // stderr carries the assertion messages, so it is put back afterwards.
            let saved = std::io::stderr().as_fd().try_clone_to_owned().unwrap();
            assert_eq!(unsafe {{ dup2(file.as_raw_fd(), fd) }}, fd);
            let got = (i.func{get}(fd), i.mem()[402] as i32);
            let same = i.func{set}(fd, want);
            let changed = i.func{set}(fd, want ^ 1);
            // Linux's O_RSYNC is O_SYNC, so asking for RSYNC instead of SYNC changes nothing.
            let rsync = i.func{set}(fd, (want & !16) | 8);
            let after = (i.func{get}(fd), i.mem()[402] as i32);
            assert_eq!(unsafe {{ dup2(saved.as_raw_fd(), 2) }}, 2);
            assert_eq!(got, (0, want), "fd {{fd}}");
            assert_eq!(same, 0, "fd {{fd}}: the current flags {{want}} are accepted");
            assert_eq!(changed, 58, "fd {{fd}}: a change is ENOTSUP");
            let has_sync = !macos && want & 16 != 0;
            assert_eq!(rsync, if has_sync {{ 0 }} else {{ 58 }}, "fd {{fd}}: RSYNC on {{want}}");
            assert_eq!(after, (0, want), "fd {{fd}}: and nothing changed");
        }}
    }}
}}
"#
        );
        exec(name, &wat, &extra, |d| {
            std::fs::write(d.join("f.txt"), b"x").expect("seed");
        });
    }
}

/// `poll_oneoff` subscriptions as WAT string bytes: `(userdata, tag, value)`, where `value`
/// is the fd of an `fd_read` (1) / `fd_write` (2) one, or the timeout in ms of a clock (0).
fn poll_subs(subs: &[(u8, u8, u64)]) -> String {
    let mut out = String::new();
    for &(userdata, tag, value) in subs {
        let mut sub = [0u8; 48];
        sub[0] = userdata;
        sub[8] = tag;
        if tag == 0 {
            sub[16] = 1; // the monotonic clock
            sub[24..32].copy_from_slice(&(value * 1_000_000).to_le_bytes());
        } else {
            sub[16..20].copy_from_slice(&(value as u32).to_le_bytes());
        }
        out.extend(sub.iter().map(|b| format!("\\{b:02x}")));
    }
    out
}

/// A module over the FIFO "f.txt", opened (NONBLOCK) as fd 4. `poll(ptr, n)` returns the
/// event count (or minus the errno) and `first()` the first event's userdata.
fn poll_fifo_module() -> String {
    let timed_read = poll_subs(&[(1, 0, 100), (2, 1, 4)]);
    let read_only = poll_subs(&[(2, 1, 4)]);
    let timed_write = poll_subs(&[(1, 0, 100), (3, 2, 4)]);
    fs_module(
        r#"(import "wasi_snapshot_preview1" "poll_oneoff"
             (func $poll (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_read" (func $rd (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_write" (func $wr (param i32 i32 i32 i32) (result i32)))"#,
        &format!(
            r#"(data (i32.const 0) "\c8\00\00\00\00\10\00\00")
               (data (i32.const 1000) "{timed_read}")
               (data (i32.const 1200) "{read_only}")
               (data (i32.const 1300) "{timed_write}")
               (func $open (param $rights i64) (result i32)
                 (call $po (i32.const 3) (i32.const 1) (i32.const 100) (i32.const 5)
                           (i32.const 0) (local.get $rights) (i64.const 0) (i32.const 4) (i32.const 300)))
               (func (export "open_reader") (result i32) (call $open (i64.const 2)))
               (func (export "open_both") (result i32) (call $open (i64.const 66)))
               (func (export "poll") (param i32 i32) (result i32) (local $e i32)
                 (local.set $e (call $poll (local.get 0) (i32.const 2000) (local.get 1) (i32.const 9000)))
                 (if (result i32) (local.get $e)
                   (then (i32.sub (i32.const 0) (local.get $e)))
                   (else (i32.load (i32.const 9000)))))
               (func (export "first") (result i32) (i32.load8_u (i32.const 2000)))
               (func (export "read") (result i32)
                 (call $rd (i32.const 4) (i32.const 0) (i32.const 1) (i32.const 8)))
               (func (export "write") (result i32)
                 (call $wr (i32.const 4) (i32.const 0) (i32.const 1) (i32.const 8)))"#
        ),
    )
}

// poll_oneoff waits on the descriptor itself: a FIFO with nothing to read (or no room) is
// not ready, so the clock fires; with no clock the call blocks until data arrives.
#[test]
fn poll_oneoff_waits_until_an_opened_fifo_is_ready() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    let wait = std::time::Duration::from_millis(100);
    assert_eq!(i.func6(), 0, "open");
    let start = std::time::Instant::now();
    assert_eq!(i.func7(1000, 2), 1);
    assert_eq!(i.func8(), 1, "no data: the clock fires");
    assert!(start.elapsed() >= wait);

    assert_eq!(i.func10(), 0);
    assert_eq!(i.func7(1000, 2), 1);
    assert_eq!(i.func8(), 2, "data: the read is ready");
    assert_eq!(i.func9(), 0);

    let start = std::time::Instant::now();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(wait);
        std::fs::write("f.txt", b"z").unwrap();
    });
    assert_eq!(i.func7(1200, 1), 1, "no clock: blocks until data arrives");
    assert_eq!(i.func8(), 2);
    assert!(start.elapsed() >= wait);
    writer.join().unwrap();
    assert_eq!(i.func9(), 0);

    assert_eq!(i.func7(1300, 2), 1);
    assert_eq!(i.func8(), 3, "room: the write is ready");
    while i.func10() == 0 {}
    assert_eq!(i.func7(1300, 2), 1);
    assert_eq!(i.func8(), 1, "a full FIFO: the clock fires");
}
"#;
    exec_bounded("poll_fifo", &poll_fifo_module(), extra, |d| {
        seed_fifo(&d.join("f.txt"))
    });
}

// The host's descriptor limit does not bound the number of subscriptions on one file.
#[test]
fn poll_oneoff_takes_more_subscriptions_than_the_descriptor_limit() {
    let extra = r#"
#[repr(C)]
struct Limit {
    cur: u64,
    max: u64,
}
unsafe extern "C" {
    fn getrlimit(resource: i32, limit: *mut Limit) -> i32;
    fn setrlimit(resource: i32, limit: *const Limit) -> i32;
}
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func6(), 0, "open");
    let nofile = if cfg!(target_os = "linux") { 7 } else { 8 };
    let mut limit = Limit { cur: 0, max: 0 };
    assert_eq!(unsafe { getrlimit(nofile, &mut limit) }, 0);
    limit.cur = 32;
    assert_eq!(unsafe { setrlimit(nofile, &limit) }, 0);
    for sub in i.mem_mut()[10_000..10_000 + 64 * 48].chunks_exact_mut(48) {
        sub[8] = 2; // fd_write
        sub[16] = 4;
    }
    assert_eq!(i.func7(10_000, 64), 64);
    for (n, event) in i.mem()[2000..2000 + 64 * 32].chunks_exact(32).enumerate() {
        assert!(event[8..10] == [0, 0], "event {n}: errno {}", event[8]);
    }
}
"#;
    exec_bounded("poll_many_subs", &poll_fifo_module(), extra, |d| {
        seed_fifo(&d.join("f.txt"))
    });
}

// A read end whose writer has come and gone is ready (the read reports end of file), also
// once nothing is left to read; one that never had a writer is not.
#[test]
fn poll_oneoff_reports_a_fifo_whose_writer_closed() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func5(), 0, "open");
    assert_eq!(i.func7(1000, 2), 1);
    assert_eq!(i.func8(), 1, "never had a writer: the clock fires");
    drop(std::fs::File::options().write(true).open("f.txt").unwrap());
    assert_eq!(i.func7(1200, 1), 1);
    assert_eq!(i.func8(), 2);
    i.mem_mut()[8] = 0xff;
    assert_eq!(i.func9(), 0);
    assert_eq!(i.mem()[8], 0, "end of file");
}
"#;
    exec_bounded("poll_fifo_closed", &poll_fifo_module(), extra, |d| {
        seed_fifo(&d.join("f.txt"))
    });
}

// Looking a name up needs search permission on a directory, not read permission, so neither
// may the walk: the preopen itself, `d` and `d/e` are all search-only (or write and search).
#[test]
fn path_functions_work_below_search_only_directories() {
    use std::os::unix::fs::PermissionsExt;
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_filestat_get"
             (func $stat (param i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_create_directory"
             (func $mkdir (param i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_remove_directory"
             (func $rmdir (param i32 i32 i32) (result i32)))"#,
        r#"(data (i32.const 160) "d/e/f")
           (data (i32.const 170) "d/e/new")
           (data (i32.const 180) "d/link")
           (data (i32.const 190) "d/out/x")
           (data (i32.const 200) "d/back")
           (func $st (param $path i32) (param $len i32) (result i32)
             (call $stat (i32.const 3) (i32.const 1) (local.get $path) (local.get $len) (i32.const 400)))
           (func (export "stat") (result i32) (call $st (i32.const 160) (i32.const 5)))
           (func (export "through_link") (result i32) (call $st (i32.const 180) (i32.const 6)))
           (func (export "open") (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 160) (i32.const 5)
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
           (func (export "mkdir") (result i32)
             (call $mkdir (i32.const 3) (i32.const 170) (i32.const 7)))
           (func (export "rmdir") (result i32)
             (call $rmdir (i32.const 3) (i32.const 170) (i32.const 7)))
           (func (export "escape") (result i32) (call $st (i32.const 190) (i32.const 7)))
           (func (export "back") (result i32) (call $st (i32.const 200) (i32.const 6)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func5(), 0, "stat");
    assert_eq!(i.func6(), 0, "a symlink in a search-only directory is followed");
    assert_eq!(i.func7(), 0, "open");
    assert_eq!(i.func8(), 0, "mkdir");
    assert_eq!(i.func9(), 0, "rmdir");
    assert_eq!(i.func10(), 76, "a symlink still cannot leave the preopen");
    assert_eq!(i.func11(), 2, "`..` out of an unsearchable directory is refused");
}
"#;
    let set_mode = |path: std::path::PathBuf, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            for dir in ["", "d", "d/e", "d/locked"] {
                let mode = std::fs::Permissions::from_mode(0o755);
                let _ = std::fs::set_permissions(self.0.join(dir), mode);
            }
        }
    }
    let mut restore = None;
    exec_bounded("search_only", &wat, extra, |d| {
        // A scratch directory may be left from an earlier run.
        drop(Restore(d.to_path_buf()));
        std::fs::create_dir_all(d.join("d/e")).expect("seed dirs");
        std::fs::write(d.join("d/e/f"), b"x").expect("seed");
        std::fs::create_dir_all(d.join("d/locked")).expect("seed locked");
        let _ = std::fs::remove_file(d.join("d/back"));
        std::os::unix::fs::symlink("locked/..", d.join("d/back")).expect("symlink");
        let _ = std::fs::remove_file(d.join("d/link"));
        std::os::unix::fs::symlink("e/f", d.join("d/link")).expect("symlink");
        let _ = std::fs::remove_file(d.join("d/out"));
        std::os::unix::fs::symlink("../..", d.join("d/out")).expect("symlink");
        restore = Some(Restore(d.to_path_buf()));
        set_mode(d.join("d/locked"), 0o000);
        set_mode(d.join("d/e"), 0o333);
        set_mode(d.join("d"), 0o111);
        set_mode(d.to_path_buf(), 0o111);
    });
}

#[test]
fn path_readlink_returns_the_target_and_truncates() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_readlink"
             (func $rl (param i32 i32 i32 i32 i32 i32) (result i32)))"#,
        r#"(func (export "full") (result i32)
             (call $rl (i32.const 3) (i32.const 120) (i32.const 4)
                       (i32.const 400) (i32.const 64) (i32.const 500)))
           (func (export "short") (result i32)
             (call $rl (i32.const 3) (i32.const 120) (i32.const 4)
                       (i32.const 600) (i32.const 3) (i32.const 700)))
           (func (export "not_a_link") (result i32)
             (call $rl (i32.const 3) (i32.const 100) (i32.const 5)
                       (i32.const 400) (i32.const 64) (i32.const 500)))
           (func (export "escape") (result i32)
             (call $rl (i32.const 3) (i32.const 140) (i32.const 4)
                       (i32.const 400) (i32.const 64) (i32.const 500)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0);
    let used = u32::from_le_bytes(i.mem()[500..504].try_into().unwrap());
    assert_eq!(used, 5);
    assert_eq!(&i.mem()[400..405], b"f.txt");
    assert_eq!(i.func3(), 0);
    let used = u32::from_le_bytes(i.mem()[700..704].try_into().unwrap());
    assert_eq!(used, 3, "the result is truncated to the buffer");
    assert_eq!(&i.mem()[600..603], b"f.t");
    assert_eq!(i.func4(), 28, "a regular file is not a link (EINVAL)");
    assert_eq!(i.func5(), 76, "escaping the preopen is ENOTCAPABLE");
}
"#;
    exec("path_readlink", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
        let _ = std::fs::remove_file(d.join("link"));
        std::os::unix::fs::symlink("f.txt", d.join("link")).expect("symlink");
    });
}

#[test]
fn fd_fdstat_set_flags_and_rights() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_fdstat_set_flags"
             (func $flags (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_set_rights"
             (func $rights (param i32 i64 i64) (result i32)))"#,
        &format!(
            r#"(func (export "clear_flags") (result i32)
                 {OPEN_F}
                 (call $flags {FD_F} (i32.const 0)))
               (func (export "dsync") (result i32)
                 (call $flags {FD_F} (i32.const 2)))
               (func (export "bad_fd") (result i32)
                 (call $flags (i32.const 99) (i32.const 0)))
               (func (export "rights") (result i32)
                 (call $rights {FD_F} (i64.const 0) (i64.const 0)))
               (func (export "rights_bad_fd") (result i32)
                 (call $rights (i32.const 99) (i64.const 0) (i64.const 0)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func3(), 0, "clearing flags is a no-op success");
    assert_eq!(i.func4(), 58, "DSYNC cannot be honoured (ENOTSUP)");
    assert_eq!(i.func5(), 8, "unknown fd is EBADF");
    assert_eq!(i.func6(), 0, "rights are not tracked, so narrowing succeeds");
    assert_eq!(i.func7(), 8, "unknown fd is EBADF");
}
"#;
    exec("fd_set_flags", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
}

#[test]
fn fd_renumber_moves_a_descriptor_over_another() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_renumber" (func $ren (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_fdstat_get" (func $fdstat (param i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_filestat_get" (func $fstat (param i32 i32) (result i32)))"#,
        &format!(
            r#"(func (export "renumber") (result i32)
                 {OPEN_F}
                 (drop (call $po (i32.const 3) (i32.const 0) (i32.const 110) (i32.const 5)
                        (i32.const 0) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 304)))
                 (call $ren (i32.load (i32.const 300)) (i32.load (i32.const 304))))
               (func (export "old_fd_closed") (result i32)
                 (call $fdstat (i32.load (i32.const 300)) (i32.const 400)))
               (func (export "target_is_f") (result i32)
                 (call $fstat (i32.load (i32.const 304)) (i32.const 448)))
               (func (export "stdio") (result i32) (call $ren (i32.const 1) (i32.const 2)))
               (func (export "unknown") (result i32) (call $ren (i32.const 99) (i32.const 100)))"#
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func4(), 0, "renumber of two open files succeeds");
    assert_eq!(i.func5(), 8, "the source descriptor is closed afterwards");
    assert_eq!(i.func6(), 0);
    let size = u64::from_le_bytes(i.mem()[480..488].try_into().unwrap());
    assert_eq!(size, 4, "the target descriptor now refers to f.txt (4 bytes)");
    assert_eq!(i.func7(), 58, "stdio descriptors cannot be renumbered (ENOTSUP)");
    assert_eq!(i.func8(), 8, "unknown descriptors are EBADF");
}
"#;
    exec("fd_renumber", &wat, extra, |d| {
        std::fs::write(d.join("f.txt"), b"AAAA").expect("seed f");
        std::fs::write(d.join("g.txt"), b"BB").expect("seed g");
    });
}

// A guest-created symlink must not carry later path operations out of the
// preopen. `esc -> ../<outside>` is a *relative* target (so
// creating it is legal), but resolving through it lands outside the preopen:
// reading, creating, or truncating there must be ENOTCAPABLE, as must opening
// a dangling symlink whose target is outside (O_CREAT would create it).
// An absolute symlink target is refused up front.
#[test]
fn guest_created_symlink_cannot_escape_the_preopen() {
    // The preopen is a sibling of `outside` (both live in the scratch root), so the relative
    // target `../<outside>` reaches the real directory that holds the seeded secret.
    let outside = crate::common::scratch_dir("so");
    let name = outside
        .file_name()
        .and_then(|n| n.to_str())
        .expect("utf-8 scratch dir name")
        .to_owned();
    let (esc_target, dang_target) = (format!("../{name}"), format!("../{name}/new2"));
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_symlink"
             (func $sl (param i32 i32 i32 i32 i32) (result i32)))
           (data (i32.const 200) "esc")
           (data (i32.const 210) "@ESC@")
           (data (i32.const 240) "esc/secret.txt")
           (data (i32.const 260) "esc/new.txt")
           (data (i32.const 280) "dang")
           (data (i32.const 290) "@DANG@")
           (data (i32.const 330) "/etc")
           (data (i32.const 340) "abs")"#,
        r#"(func (export "mk_esc") (result i32)
             (call $sl (i32.const 210) (i32.const @ESC_LEN@) (i32.const 3) (i32.const 200) (i32.const 3)))
           (func (export "read_through") (result i32)
             (call $po (i32.const 3) (i32.const 0) (i32.const 240) (i32.const 14)
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 400)))
           (func (export "create_through") (result i32)
             (call $po (i32.const 3) (i32.const 0) (i32.const 260) (i32.const 11)
                       (i32.const 1) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 400)))
           (func (export "mk_dangling") (result i32)
             (call $sl (i32.const 290) (i32.const @DANG_LEN@) (i32.const 3) (i32.const 280) (i32.const 4)))
           (func (export "create_dangling") (result i32)
             (call $po (i32.const 3) (i32.const 1) (i32.const 280) (i32.const 4)
                       (i32.const 1) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 400)))
           (func (export "create_dangling_nofollow") (result i32)
             (call $po (i32.const 3) (i32.const 0) (i32.const 280) (i32.const 4)
                       (i32.const 1) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 400)))
           (func (export "mk_abs") (result i32)
             (call $sl (i32.const 330) (i32.const 4) (i32.const 3) (i32.const 340) (i32.const 3)))"#,
    )
    .replace("@ESC_LEN@", &esc_target.len().to_string())
    .replace("@DANG_LEN@", &dang_target.len().to_string())
    .replace("@ESC@", &esc_target)
    .replace("@DANG@", &dang_target);
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func2(), 0, "a relative symlink target may be created");
    assert_eq!(i.func3(), 76, "reading through an escaping symlink must be ENOTCAPABLE");
    assert_eq!(i.func4(), 76, "creating through an escaping symlink must be ENOTCAPABLE");
    assert_eq!(i.func5(), 0);
    assert_eq!(i.func6(), 76, "creating via a dangling escaping symlink must be ENOTCAPABLE");
    assert_eq!(i.func7(), 32, "without SYMLINK_FOLLOW a dangling escaping symlink is ELOOP");
    assert_eq!(i.func8(), 76, "an absolute symlink target must be ENOTCAPABLE");
}
"#;
    std::fs::write(outside.join("secret.txt"), b"secret").expect("seed secret");
    let _ = std::fs::remove_file(outside.join("new.txt"));
    let _ = std::fs::remove_file(outside.join("new2"));
    let dir = exec("symlink_escape", &wat, extra, |d| {
        for n in ["esc", "dang", "abs"] {
            let _ = std::fs::remove_file(d.join(n));
        }
    });
    assert!(!outside.join("new.txt").exists(), "nothing created outside");
    assert!(!outside.join("new2").exists(), "nothing created outside");
    assert!(std::fs::symlink_metadata(dir.join("abs")).is_err());
}

// fd_readdir lists through the open directory descriptor, so swapping its path for a symlink
// after the open must not let it list outside the preopen: open "d", remove it, put `d -> ..` in
// its place, then readdir the still-open fd. It lists the (now empty) directory it holds: only
// the synthetic `.` and `..` records (25 + 26 bytes), none of the entries of `..`.
#[test]
fn fd_readdir_on_a_swapped_directory_fd_cannot_escape() {
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_create_directory"
             (func $mk (param i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_remove_directory"
             (func $rm (param i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_symlink"
             (func $sl (param i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_readdir"
             (func $rd (param i32 i32 i32 i64 i32) (result i32)))
           (data (i32.const 200) "d")
           (data (i32.const 210) "..")"#,
        r#"(func (export "setup") (result i32)
             (drop (call $mk (i32.const 3) (i32.const 200) (i32.const 1)))
             (call $po (i32.const 3) (i32.const 0) (i32.const 200) (i32.const 1)
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 400)))
           (func (export "swap") (result i32)
             (drop (call $rm (i32.const 3) (i32.const 200) (i32.const 1)))
             (call $sl (i32.const 210) (i32.const 2) (i32.const 3) (i32.const 200) (i32.const 1)))
           (func (export "list") (result i32)
             (call $rd (i32.const 4) (i32.const 500) (i32.const 256) (i64.const 0) (i32.const 404)))"#,
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func5(), 0);
    assert_eq!(i.func6(), 0);
    assert_eq!(i.func7(), 0, "readdir lists the directory the fd holds");
    let used = u32::from_le_bytes([i.mem()[404], i.mem()[405], i.mem()[406], i.mem()[407]]);
    assert_eq!(used, 25 + 26, "only `.` and `..`, nothing from the swapped-in target");
}
"#;
    exec("readdir_swap", &wat, extra, |d| {
        let _ = std::fs::remove_dir(d.join("d"));
        let _ = std::fs::remove_file(d.join("d"));
    });
}

// path_open hands out the lowest free descriptor (POSIX), and a descriptor
// freed by fd_close or by being the source of an fd_renumber is reused.
// func3 = open "input.txt" -> its fd, func4 = close(fd), func5 = renumber(from, to).
const FD_REUSE: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_close"
        (func $cl (param i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_renumber"
        (func $rn (param i32 i32) (result i32)))
      (memory 1)
      (data (i32.const 100) "input.txt")
      (func (export "open") (result i32)
        (drop (call $po (i32.const 3) (i32.const 0) (i32.const 100) (i32.const 9)
                        (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
        (i32.load (i32.const 300)))
      (func (export "close") (param i32) (result i32) (call $cl (local.get 0)))
      (func (export "renumber") (param i32 i32) (result i32)
        (call $rn (local.get 0) (local.get 1))))
    "#;

#[test]
fn path_open_reuses_the_lowest_freed_descriptor() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!((i.func3(), i.func3(), i.func3()), (4, 5, 6));
    assert_eq!(i.func4(5), 0);
    assert_eq!(i.func4(4), 0);
    assert_eq!(i.func4(4), 0, \"closing twice is a no-op, not a second free slot\");
    assert_eq!(i.func3(), 4, \"the lowest freed descriptor comes back first\");
    assert_eq!(i.func3(), 5);
    assert_eq!(i.func3(), 7, \"no gap left: a fresh descriptor\");
    assert_eq!(i.func5(7, 4), 0);
    assert_eq!(i.func3(), 7, \"the renumbered source slot is free again\");
    assert_eq!(i.func4(6), 0);
    assert_eq!(i.func4(40), 0, \"closing an unopened descriptor frees nothing\");
    assert_eq!(i.func3(), 6);
}
";
    let (bin, dir) = compile("fd_reuse", FD_REUSE, extra);
    std::fs::write(dir.join("input.txt"), b"x").expect("write input file");
    let status = Command::new(&bin)
        .current_dir(&dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "descriptor reuse assertions failed");
}

// Resolution must not be check-then-use: while the guest opens `d/f.txt`, a sibling thread flips
// the symlink `d` between a directory inside the preopen (`inner`) and one outside it. Every open
// must see the inner file or be refused; never the secret behind the escaping target.
#[test]
fn path_open_survives_a_symlink_swapped_between_check_and_use() {
    let outside = crate::common::scratch_dir("race_outside");
    let name = outside
        .file_name()
        .and_then(|n| n.to_str())
        .expect("utf-8 scratch dir name")
        .to_owned();
    std::fs::write(outside.join("f.txt"), b"SECRET").expect("seed secret");
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "fd_read"
             (func $rd (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_close"
             (func $cl (param i32) (result i32)))
           (data (i32.const 0) "\c8\00\00\00\10\00\00\00")
           (data (i32.const 400) "d/f.txt")"#,
        r#"(func (export "read_df") (result i32)
             (local $e i32)
             (local.set $e (call $po (i32.const 3) (i32.const 0) (i32.const 400) (i32.const 7)
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 300)))
             (if (local.get $e) (then (return (local.get $e))))
             (local.set $e (call $rd (i32.load (i32.const 300)) (i32.const 0) (i32.const 1) (i32.const 8)))
             (drop (call $cl (i32.load (i32.const 300))))
             (local.get $e))"#,
    );
    let extra = format!(
        r#"
fn main() {{
    use std::sync::atomic::{{AtomicBool, Ordering}};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let flipper = {{
        let stop = stop.clone();
        std::thread::spawn(move || {{
            let targets = ["inner".to_string(), "../{name}".to_string()];
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) {{
                let _ = std::fs::remove_file("tmp");
                std::os::unix::fs::symlink(&targets[k % 2], "tmp").expect("tmp link");
                std::fs::rename("tmp", "d").expect("swap d");
                k += 1;
            }}
        }})
    }};
    let mut i = Instance::new();
    let mut opened = 0;
    for _ in 0..20000 {{
        if i.func3() == 0 {{
            opened += 1;
            let n = u32::from_le_bytes([i.mem()[8], i.mem()[9], i.mem()[10], i.mem()[11]]) as usize;
            let got = i.mem()[200..200 + n].to_vec();
            assert_eq!(got, b"inner", "opened a file outside the preopen");
        }}
    }}
    stop.store(true, Ordering::Relaxed);
    flipper.join().expect("flipper");
    assert!(opened > 0, "the inner directory was never opened");
}}
"#
    );
    exec("race_swap", &wat, &extra, |d| {
        let _ = std::fs::remove_file(d.join("d"));
        let _ = std::fs::remove_dir_all(d.join("inner"));
        std::fs::create_dir(d.join("inner")).expect("inner");
        std::fs::write(d.join("inner/f.txt"), b"inner").expect("seed inner");
    });
}

// Resolving below directory handles still follows a symlink that stays inside the preopen: as a
// middle component, as the final name, with a `..` in its target, and a loop ends in ELOOP (32).
#[test]
fn symlinks_inside_the_preopen_are_followed_and_loops_end() {
    let open = |off: u32, len: u32| {
        format!(
            "(call $po (i32.const 3) (i32.const 1) (i32.const {off}) (i32.const {len})
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 400))"
        )
    };
    let wat = fs_module(
        r#"(data (i32.const 200) "ln_dir/f.txt")
           (data (i32.const 220) "ln_file")
           (data (i32.const 230) "sub/up")
           (data (i32.const 240) "loop")
           (data (i32.const 250) "trail")"#,
        &format!(
            r#"(func (export "mid") (result i32) {})
               (func (export "last") (result i32) {})
               (func (export "dotdot_target") (result i32) {})
               (func (export "looped") (result i32) {})
               (func (export "trailing_slash") (result i32) {})"#,
            open(200, 12),
            open(220, 7),
            open(230, 6),
            open(240, 4),
            open(250, 5),
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, "a symlink to a directory as a middle component");
    assert_eq!(i.func2(), 0, "a symlink as the final name");
    assert_eq!(i.func3(), 0, "a symlink whose target climbs and comes back inside");
    assert_eq!(i.func4(), 32, "a symlink loop is ELOOP");
    assert_eq!(i.func5(), 0, "a symlink to a directory with a trailing slash opens the directory");
}
"#;
    exec("symlinks_inside", &wat, extra, |d| {
        for n in ["sub", "ln_dir", "ln_file", "loop", "trail"] {
            let _ = std::fs::remove_dir_all(d.join(n));
            let _ = std::fs::remove_file(d.join(n));
        }
        std::fs::create_dir(d.join("sub")).expect("sub");
        std::fs::write(d.join("sub/f.txt"), b"x").expect("f");
        std::os::unix::fs::symlink("sub", d.join("ln_dir")).expect("ln_dir");
        std::os::unix::fs::symlink("sub/f.txt", d.join("ln_file")).expect("ln_file");
        std::os::unix::fs::symlink("../ln_file", d.join("sub/up")).expect("up");
        std::os::unix::fs::symlink("loop", d.join("loop")).expect("loop");
        std::os::unix::fs::symlink("sub/", d.join("trail")).expect("trail");
    });
}

// An absolute symlink target met below the preopen is read against the preopen root (macOS
// `/usr/share/zoneinfo` is one, under a `/` preopen): `a -> /b` opens `<preopen>/b`, also as a middle
// component and via a chain. It still cannot lead out: `..` past the root is ENOTCAPABLE (76), a target
// naming a host path is read inside the preopen (ENOENT, never the host file), and a loop is ELOOP (32).
#[test]
fn absolute_symlink_targets_resolve_against_the_preopen_root() {
    let open = |off: u32, len: u32| {
        format!(
            "(call $po (i32.const 3) (i32.const 1) (i32.const {off}) (i32.const {len})
                       (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 400))"
        )
    };
    let wat = fs_module(
        r#"(data (i32.const 200) "abs_file")
           (data (i32.const 210) "abs_dir/f.txt")
           (data (i32.const 230) "chain")
           (data (i32.const 240) "abs_up")
           (data (i32.const 250) "abs_host")
           (data (i32.const 260) "abs_loop")
           (data (i32.const 270) "sub/abs_back")"#,
        &format!(
            r#"(func (export "file") (result i32) {})
               (func (export "mid") (result i32) {})
               (func (export "chain") (result i32) {})
               (func (export "up") (result i32) {})
               (func (export "host") (result i32) {})
               (func (export "looped") (result i32) {})
               (func (export "from_subdir") (result i32) {})"#,
            open(200, 8),
            open(210, 13),
            open(230, 5),
            open(240, 6),
            open(250, 8),
            open(260, 8),
            open(270, 12),
        ),
    );
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0, "a final absolute symlink is read against the preopen");
    assert_eq!(i.func2(), 0, "an absolute symlink to a directory as a middle component");
    assert_eq!(i.func3(), 0, "a chain of absolute and relative symlinks");
    assert_eq!(i.func4(), 76, "`/..` in an absolute target cannot climb out of the preopen");
    assert_eq!(i.func5(), 44, "a host path is looked up inside the preopen, not on the host");
    assert_eq!(i.func6(), 32, "an absolute symlink loop is ELOOP");
    assert_eq!(i.func7(), 0, "an absolute target found in a subdirectory restarts at the root");
}
"#;
    exec("abs_symlinks", &wat, extra, |d| {
        for n in [
            "b", "abs_file", "abs_dir", "chain", "abs_up", "abs_host", "abs_loop", "sub", "real",
        ] {
            let _ = std::fs::remove_dir_all(d.join(n));
            let _ = std::fs::remove_file(d.join(n));
        }
        std::fs::create_dir(d.join("real")).expect("real");
        std::fs::write(d.join("real/f.txt"), b"x").expect("f");
        std::fs::write(d.join("b"), b"x").expect("b");
        std::os::unix::fs::symlink("/b", d.join("abs_file")).expect("abs_file");
        std::os::unix::fs::symlink("/real", d.join("abs_dir")).expect("abs_dir");
        std::os::unix::fs::symlink("abs_file", d.join("chain")).expect("chain");
        std::os::unix::fs::symlink("/../b", d.join("abs_up")).expect("abs_up");
        std::os::unix::fs::symlink("/etc/hosts", d.join("abs_host")).expect("abs_host");
        std::os::unix::fs::symlink("/abs_loop", d.join("abs_loop")).expect("abs_loop");
        std::fs::create_dir(d.join("sub")).expect("sub");
        std::os::unix::fs::symlink("/b", d.join("sub/abs_back")).expect("abs_back");
    });
}

// `open(dirflags, oflags) -> errno` for `path`.
fn open_module(path: &str) -> String {
    fs_module(
        "",
        &format!(
            r#"(data (i32.const 200) "{path}")
               (func (export "open") (param $dirflags i32) (param $oflags i32) (result i32)
                 (call $po (i32.const 3) (local.get $dirflags) (i32.const 200) (i32.const {len})
                           (local.get $oflags)
                           ;; a directory cannot be opened with the write right
                           (select (i64.const 2) (i64.const 64)
                                   (i32.and (local.get $oflags) (i32.const 2)))
                           (i64.const 0) (i32.const 0) (i32.const 300)))"#,
            len = path.len(),
        ),
    )
}

// path_open's DIRECTORY oflag refuses anything but a directory, before any effect.
#[cfg(unix)]
#[test]
fn path_open_directory_refuses_a_regular_file() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(1, 0x2), 54, "ENOTDIR");
    // directory | trunc, and directory | creat which preview1 cannot satisfy.
    assert_ne!(i.func1(1, 0x2 | 0x8), 0);
    assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x", "nothing was truncated");
    assert_eq!(i.func1(1, 0x2 | 0x1), 28, "EINVAL");
}
"#;
    exec("open_directory_file", &open_module("f.txt"), extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
    let missing = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(1, 0x2 | 0x1), 28);
    assert!(!std::path::Path::new("f.txt").exists(), "nothing was created");
    std::fs::create_dir("f.txt").unwrap();
    assert_eq!(i.func1(1, 0x2), 0, "a directory opens");
}
"#;
    exec(
        "open_directory_missing",
        &open_module("f.txt"),
        missing,
        |_| {},
    );
}

// Without SYMLINK_FOLLOW a final symlink is ELOOP, and its target is left alone.
#[cfg(unix)]
#[test]
fn path_open_follows_a_final_symlink_only_when_asked() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    // trunc, then creat | trunc: both must leave the target alone.
    for oflags in [0, 0x8, 0x1 | 0x8] {
        assert_eq!(i.func1(0, oflags), 32, "ELOOP for oflags {oflags:#x}");
        assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x");
    }
    assert_eq!(i.func1(1, 0), 0, "SYMLINK_FOLLOW reaches the target");
}
"#;
    exec("open_nofollow", &open_module("link"), extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
        std::os::unix::fs::symlink("f.txt", d.join("link")).expect("symlink");
    });
}

// EXCL alone creates nothing.
#[cfg(unix)]
#[test]
fn path_open_excl_without_creat_does_not_create() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(1, 0x4), 44, "ENOENT");
    assert!(!std::path::Path::new("f.txt").exists(), "nothing was created");
    std::fs::write("f.txt", "x").unwrap();
    assert_eq!(i.func1(1, 0x4), 0, "an existing file opens");
}
"#;
    exec("open_excl_only", &open_module("f.txt"), extra, |_| {});
}

// An oflags bit preview1 does not define is ENOTSUP, as for fdflags.
#[test]
fn path_open_rejects_undefined_oflags() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    for oflags in [0x10, 0x8000, 0x10 | 0x8] {
        assert_eq!(i.func1(1, oflags), 58, "oflags {oflags:#x}");
        assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x", "nothing was truncated");
    }
}
"#;
    exec("open_undefined_oflags", &open_module("f.txt"), extra, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
}

// CREAT | EXCL never follows a final symlink, even with SYMLINK_FOLLOW: the name exists.
#[cfg(unix)]
#[test]
fn path_open_creat_excl_does_not_create_through_a_dangling_symlink() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    for dirflags in [0, 1] {
        assert_eq!(i.func1(dirflags, 0x1 | 0x4), 20, "EEXIST for dirflags {dirflags}");
        assert!(!std::path::Path::new("f.txt").exists(), "nothing was created");
    }
}
"#;
    exec("open_excl_dangling", &open_module("link"), extra, |d| {
        std::os::unix::fs::symlink("f.txt", d.join("link")).expect("symlink");
    });
}

// A trailing `/` names a directory: a final symlink is followed without SYMLINK_FOLLOW,
// as POSIX does, and a file is ENOTDIR.
#[cfg(unix)]
#[test]
fn path_open_trailing_slash_names_a_directory() {
    let extra = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(0, 0x2), 0, "a symlink to a directory followed by a slash");
    assert_eq!(i.func1(0, 0), 31, "followed, so the write right is EISDIR");
}
"#;
    for (test, path) in [
        ("open_slash_link", "link/"),
        ("open_slash_dot_link", "link/."),
    ] {
        exec(test, &open_module(path), extra, |d| {
            std::fs::create_dir(d.join("sub")).expect("sub");
            std::os::unix::fs::symlink("sub", d.join("link")).expect("symlink");
        });
    }
    let file = r#"
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(1, 0x8), 54, "ENOTDIR");
    assert_eq!(std::fs::read_to_string("f.txt").unwrap(), "x", "nothing was truncated");
    assert_eq!(i.func1(1, 0x1), 28, "EINVAL");
}
"#;
    exec("open_slash_file", &open_module("f.txt/"), file, |d| {
        std::fs::write(d.join("f.txt"), b"x").expect("seed");
    });
}

// `stat(lookupflags) -> errno` for `path`, the filestat written at 400.
fn stat_module(path: &str) -> String {
    fs_module(
        r#"(import "wasi_snapshot_preview1" "path_filestat_get"
             (func $st (param i32 i32 i32 i32 i32) (result i32)))"#,
        &format!(
            r#"(data (i32.const 200) "{path}")
               (func (export "stat") (param $flags i32) (result i32)
                 (call $st (i32.const 3) (local.get $flags) (i32.const 200) (i32.const {len})
                           (i32.const 400)))"#,
            len = path.len(),
        ),
    )
}

// `stat(flags)` as `(errno, filetype, size)`.
const STAT_HELPER: &str = r#"
fn stat(i: &mut Instance, flags: i32) -> (i32, u8, u64) {
    let rc = i.func2(flags);
    let size = u64::from_le_bytes(i.mem()[432..440].try_into().unwrap());
    (rc, i.mem()[416], size)
}
"#;

// Without SYMLINK_FOLLOW a final symlink is described itself (filetype 7, the target's length).
#[cfg(unix)]
#[test]
fn path_filestat_get_follows_a_final_symlink_only_when_asked() {
    let extra = format!(
        r#"{STAT_HELPER}
fn main() {{
    let mut i = Instance::new();
    assert_eq!(stat(&mut i, 0), (0, 7, 5), "the link itself");
    assert_eq!(stat(&mut i, 1), (0, 4, 3), "the target");
}}
"#
    );
    exec("stat_nofollow", &stat_module("link"), &extra, |d| {
        std::fs::write(d.join("f.txt"), b"abc").expect("seed");
        std::os::unix::fs::symlink("f.txt", d.join("link")).expect("symlink");
    });
}

// A link leading nowhere or out of the preopen can be described, but not followed.
#[cfg(unix)]
#[test]
fn path_filestat_get_describes_a_link_it_would_not_follow() {
    for (test, target, errno) in [
        ("stat_dangling", "missing", 44),
        ("stat_escaping", "../outside", 76),
    ] {
        let extra = format!(
            r#"{STAT_HELPER}
fn main() {{
    let mut i = Instance::new();
    assert_eq!(stat(&mut i, 0), (0, 7, {len}), "the link itself");
    assert_eq!(stat(&mut i, 1).0, {errno});
}}
"#,
            len = target.len(),
        );
        exec(test, &stat_module("link"), &extra, |d| {
            std::os::unix::fs::symlink(target, d.join("link")).expect("symlink");
        });
    }
}

// A trailing `/` follows a final symlink and asks for a directory.
#[cfg(unix)]
#[test]
fn path_filestat_get_trailing_slash_names_a_directory() {
    for (test, path, errno) in [
        ("stat_slash_link", "dirlink/", 0),
        ("stat_slash_dot_link", "dirlink/.", 0),
        ("stat_slash_file", "f.txt/", 54),
        ("stat_slash_filelink", "filelink/", 54),
        ("stat_slash_missing", "g.txt/", 44),
    ] {
        let extra = format!(
            r#"{STAT_HELPER}
fn main() {{
    let mut i = Instance::new();
    for flags in [0, 1] {{
        let (rc, filetype, _) = stat(&mut i, flags);
        assert_eq!(rc, {errno}, "flags {{flags}}");
        assert!(rc != 0 || filetype == 3, "filetype {{filetype}}");
    }}
}}
"#
        );
        exec(test, &stat_module(path), &extra, |d| {
            std::fs::create_dir(d.join("sub")).expect("sub");
            std::fs::write(d.join("f.txt"), b"x").expect("seed");
            std::os::unix::fs::symlink("sub", d.join("dirlink")).expect("dirlink");
            std::os::unix::fs::symlink("f.txt", d.join("filelink")).expect("filelink");
        });
    }
}

#[cfg(unix)]
#[test]
fn path_filestat_set_times_trailing_slash_names_a_directory() {
    for (test, path, errno) in [
        ("times_slash_link", "dirlink/", 0),
        ("times_slash_file", "f.txt/", 54),
    ] {
        let wat = fs_module(
            r#"(import "wasi_snapshot_preview1" "path_filestat_set_times"
                 (func $pst (param i32 i32 i32 i32 i64 i64 i32) (result i32)))"#,
            &format!(
                r#"(data (i32.const 200) "{path}")
                   (func (export "set") (result i32)
                     (call $pst (i32.const 3) (i32.const 0) (i32.const 200) (i32.const {len})
                                (i64.const 4000000000000000000) (i64.const 0) (i32.const 1)))"#,
                len = path.len(),
            ),
        );
        let extra = format!(
            r#"fn main() {{
    assert_eq!(Instance::new().func2(), {errno});
}}
"#
        );
        let dir = exec(test, &wat, &extra, |d| {
            std::fs::create_dir(d.join("sub")).expect("sub");
            std::fs::write(d.join("f.txt"), b"x").expect("seed");
            std::os::unix::fs::symlink("sub", d.join("dirlink")).expect("dirlink");
        });
        let future = std::time::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000);
        let accessed = |name| {
            std::fs::metadata(dir.join(name))
                .unwrap()
                .accessed()
                .unwrap()
        };
        assert_eq!(accessed("sub") == future, errno == 0, "{test}");
        assert_ne!(accessed("f.txt"), future, "{test}");
    }
}

// path_link's old path: a trailing `/` follows a final symlink and asks for a directory, which
// cannot be hard-linked, so nothing is ever created.
#[cfg(unix)]
#[test]
fn path_link_trailing_slash_names_a_directory() {
    for (test, path, errno) in [
        ("link_slash_file", "f.txt/", 54),
        ("link_slash_filelink", "filelink/", 54),
        // EPERM: linking a directory
        ("link_slash_dirlink", "dirlink/", 63),
    ] {
        let wat = fs_module(
            r#"(import "wasi_snapshot_preview1" "path_link"
                 (func $pl (param i32 i32 i32 i32 i32 i32 i32) (result i32)))"#,
            &format!(
                r#"(data (i32.const 200) "{path}")
                   (data (i32.const 220) "new")
                   (func (export "link") (result i32)
                     (call $pl (i32.const 3) (i32.const 0) (i32.const 200) (i32.const {len})
                               (i32.const 3) (i32.const 220) (i32.const 3)))"#,
                len = path.len(),
            ),
        );
        let extra = format!(
            r#"fn main() {{
    assert_eq!(Instance::new().func2(), {errno});
    assert!(std::fs::symlink_metadata("new").is_err(), "nothing was created");
}}
"#
        );
        exec(test, &wat, &extra, |d| {
            std::fs::create_dir(d.join("sub")).expect("sub");
            std::fs::write(d.join("f.txt"), b"x").expect("seed");
            std::os::unix::fs::symlink("sub", d.join("dirlink")).expect("dirlink");
            std::os::unix::fs::symlink("f.txt", d.join("filelink")).expect("filelink");
        });
    }
}

const PATH_ARG_NAMES: [&str; 35] = [
    "f.txt",
    "f.txt/",
    "g.txt/",
    "sub/",
    "sub2/",
    "filelink/",
    "dirlink/",
    "x",
    "x/",
    "sub2",
    "sub",
    "sub/.",
    "sub/.//",
    "f.txt/.",
    "g/.",
    "dirlink/.",
    "outlink/.",
    "./.",
    "y/.",
    "sub2/.",
    ".",
    "./",
    "",
    "locked/.",
    "locked/./",
    "dangling/.",
    "filelink/.",
    "locked/",
    "locked/x",
    "nox/.",
    "nox/x",
    "f.txt/x",
    "g/x",
    "g",
    "dangling",
];

/// The path functions as exports over `(path, len)` pairs, every name of `PATH_ARG_NAMES` in
/// memory, and `at(name)` in the generated program giving its pair.
fn path_args_program(main: &str) -> (String, String) {
    let mut data = String::new();
    let mut arms = String::new();
    let mut off = 1000;
    for name in PATH_ARG_NAMES {
        data.push_str(&format!(r#"(data (i32.const {off}) "{name}")"#));
        arms.push_str(&format!("{name:?} => ({off}, {}), ", name.len()));
        off += name.len();
    }
    let wat = fs_module(
        r#"(import "wasi_snapshot_preview1" "path_unlink_file"
             (func $unlink (param i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_rename"
             (func $rename (param i32 i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_symlink"
             (func $symlink (param i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_readlink"
             (func $readlink (param i32 i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_link"
             (func $link (param i32 i32 i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_filestat_get"
             (func $st (param i32 i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_filestat_set_times"
             (func $pst (param i32 i32 i32 i32 i64 i64 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_create_directory"
             (func $mkdir (param i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "path_remove_directory"
             (func $rmdir (param i32 i32 i32) (result i32)))"#,
        &format!(
            r#"{data}
            (func (export "unlink") (param $p i32) (param $n i32) (result i32)
              (call $unlink (i32.const 3) (local.get $p) (local.get $n)))
            (func (export "rename") (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32)
              (call $rename (i32.const 3) (local.get $p) (local.get $n)
                            (i32.const 3) (local.get $q) (local.get $m)))
            (func (export "symlink") (param $p i32) (param $n i32) (result i32)
              (call $symlink (i32.const 100) (i32.const 5) (i32.const 3) (local.get $p) (local.get $n)))
            (func (export "readlink") (param $p i32) (param $n i32) (result i32)
              (call $readlink (i32.const 3) (local.get $p) (local.get $n)
                              (i32.const 600) (i32.const 64) (i32.const 700)))
            (func (export "link") (param $flags i32) (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32)
              (call $link (i32.const 3) (local.get $flags) (local.get $p) (local.get $n)
                          (i32.const 3) (local.get $q) (local.get $m)))
            (func (export "open") (param $flags i32) (param $p i32) (param $n i32) (result i32)
              (call $po (i32.const 3) (local.get $flags) (local.get $p) (local.get $n)
                        (i32.const 0) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 300)))
            (func (export "stat") (param $flags i32) (param $p i32) (param $n i32) (result i32)
              (call $st (i32.const 3) (local.get $flags) (local.get $p) (local.get $n) (i32.const 400)))
            (func (export "times") (param $flags i32) (param $p i32) (param $n i32) (result i32)
              (call $pst (i32.const 3) (local.get $flags) (local.get $p) (local.get $n)
                         (i64.const 4000000000000000000) (i64.const 0) (i32.const 1)))
            (func (export "mkdir") (param $p i32) (param $n i32) (result i32)
              (call $mkdir (i32.const 3) (local.get $p) (local.get $n)))
            (func (export "rmdir") (param $p i32) (param $n i32) (result i32)
              (call $rmdir (i32.const 3) (local.get $p) (local.get $n)))
            (func (export "symlink_empty_target") (param $p i32) (param $n i32) (result i32)
              (call $symlink (i32.const 100) (i32.const 0) (i32.const 3) (local.get $p) (local.get $n)))
            (func (export "open_as") (param $p i32) (param $n i32) (param $oflags i32) (param $rights i64) (result i32)
              (call $po (i32.const 3) (i32.const 0) (local.get $p) (local.get $n)
                        (local.get $oflags) (local.get $rights) (i64.const 0) (i32.const 0) (i32.const 300)))"#
        ),
    );
    let extra = format!(
        r#"fn at(name: &str) -> (i32, i32) {{
    match name {{ {arms}_ => unreachable!() }}
}}
fn main() {{
    let mut i = Instance::new();
{main}
}}
"#
    );
    (wat, extra)
}

fn seed_path_args(d: &std::path::Path) {
    std::fs::create_dir(d.join("sub")).expect("sub");
    std::fs::write(d.join("f.txt"), b"x").expect("seed");
    std::os::unix::fs::symlink("sub", d.join("dirlink")).expect("dirlink");
    std::os::unix::fs::symlink("f.txt", d.join("filelink")).expect("filelink");
}

// A trailing `/` asks for a directory: nothing else is removed, renamed, read or created.
#[cfg(unix)]
#[test]
fn path_functions_honour_a_trailing_slash() {
    let (wat, extra) = path_args_program(
        r#"    let unlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func10(p, n) };
    assert_eq!(unlink(&mut i, "f.txt/"), 54);
    assert_eq!(unlink(&mut i, "filelink/"), 54);
    assert_eq!(unlink(&mut i, "dirlink/"), 54);
    assert_eq!(unlink(&mut i, "g.txt/"), 44);
    assert_eq!(unlink(&mut i, "sub/"), 31, "a directory is not unlinked");

    let rename = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func11(p, n, q, m) };
    assert_eq!(rename(&mut i, "f.txt/", "x"), 54);
    assert_eq!(rename(&mut i, "f.txt", "x/"), 54);
    assert_eq!(rename(&mut i, "filelink/", "x"), 54);
    assert_eq!(rename(&mut i, "g.txt/", "x"), 44);

    let (p, n) = at("x/");
    assert_eq!(i.func12(p, n), 44, "symlink");
    let (p, n) = at("f.txt/");
    assert_eq!(i.func12(p, n), 20, "symlink over a name");

    let readlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func13(p, n) };
    assert_eq!(readlink(&mut i, "dirlink/"), 28, "followed to a directory");
    assert_eq!(readlink(&mut i, "filelink/"), 54);
    assert_eq!(readlink(&mut i, "f.txt/"), 54);

    let link = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func14(0, p, n, q, m) };
    assert_eq!(link(&mut i, "f.txt", "x/"), 44);
    assert_eq!(link(&mut i, "f.txt", "f.txt/"), 20);

    for name in ["f.txt", "filelink", "dirlink", "sub"] {
        assert!(std::fs::symlink_metadata(name).is_ok(), "{name} is still there");
    }
    assert!(std::fs::symlink_metadata("x").is_err(), "nothing was created");
    assert_eq!(rename(&mut i, "sub/", "sub2/"), 0, "a directory may be renamed");
    assert!(std::fs::metadata("sub2").expect("sub2").is_dir());"#,
    );
    exec("path_trailing_slash", &wat, &extra, seed_path_args);
}

// A final `.` is not a name to create, remove, rename or replace: Linux refuses it. The
// directory before it must be there, and a symlink leading to it is not followed out.
#[cfg(unix)]
#[test]
fn path_functions_refuse_a_final_dot() {
    let (wat, extra) = path_args_program(
        r#"    let mkdir = |i: &mut Instance, p| { let (p, n) = at(p); i.func18(p, n) };
    let rmdir = |i: &mut Instance, p| { let (p, n) = at(p); i.func19(p, n) };
    let rename = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func11(p, n, q, m) };
    for (name, mk, rm) in [
        ("sub/.", 20, 28),
        ("sub/.//", 20, 28),
        ("dirlink/.", 20, 28),
        (".", 20, 28),
        ("./", 20, 28),
        ("./.", 20, 28),
        ("f.txt/.", 54, 54),
        ("g/.", 44, 44),
        ("outlink/.", 76, 76),
    ] {
        assert_eq!(mkdir(&mut i, name), mk, "mkdir {name}");
        assert_eq!(rmdir(&mut i, name), rm, "rmdir {name}");
    }
    assert_eq!(rename(&mut i, "sub/.", "x"), 10);
    assert_eq!(rename(&mut i, "dirlink/.", "x"), 10);
    assert_eq!(rename(&mut i, "f.txt", "sub/."), 10);
    assert_eq!(rename(&mut i, "sub2", "sub/."), 10);
    assert_eq!(rename(&mut i, "f.txt/.", "x"), 54);
    assert_eq!(rename(&mut i, "g/.", "x"), 44);
    assert_eq!(rename(&mut i, "f.txt", "y/."), 44);
    for name in [".", "./"] {
        assert_eq!(rename(&mut i, name, "x"), 10, "rename {name}");
        assert_eq!(rename(&mut i, "f.txt", name), 10, "rename onto {name}");
    }
    assert_eq!(rename(&mut i, "outlink/.", "x"), 76);
    assert_eq!(rename(&mut i, "f.txt", "outlink/."), 76);

    for name in ["f.txt", "sub", "sub2", "dirlink", "outlink"] {
        assert!(std::fs::symlink_metadata(name).is_ok(), "{name} is still there");
    }
    for name in ["g", "x", "y"] {
        assert!(std::fs::symlink_metadata(name).is_err(), "{name} was not created");
    }"#,
    );
    exec("path_final_dot", &wat, &extra, |d| {
        seed_path_args(d);
        std::fs::create_dir(d.join("sub2")).expect("sub2");
        std::os::unix::fs::symlink("..", d.join("outlink")).expect("outlink");
    });
}

// The errnos are Linux's on every host; on Linux the same calls are made natively as well, so
// that what is expected of the shims is what the kernel answers.
#[cfg(unix)]
#[test]
fn path_functions_answer_linux_errnos() {
    let (wat, extra) = path_args_program(
        r#"    let unlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func10(p, n) };
    let rename = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func11(p, n, q, m) };
    let symlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func12(p, n) };
    let readlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func13(p, n) };
    let link = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func14(0, p, n, q, m) };
    let mkdir = |i: &mut Instance, p| { let (p, n) = at(p); i.func18(p, n) };
    let rmdir = |i: &mut Instance, p| { let (p, n) = at(p); i.func19(p, n) };

    // An empty path names nothing.
    let (p, n) = at("");
    assert_eq!(i.func15(0, p, n), 44, "open");
    assert_eq!(i.func16(0, p, n), 44, "stat");
    assert_eq!(i.func17(0, p, n), 44, "set_times");
    assert_eq!(mkdir(&mut i, ""), 44);
    assert_eq!(rmdir(&mut i, ""), 44);
    assert_eq!(unlink(&mut i, ""), 44);
    assert_eq!(symlink(&mut i, ""), 44);
    assert_eq!(readlink(&mut i, ""), 44);
    assert_eq!(rename(&mut i, "", "x"), 44);
    assert_eq!(rename(&mut i, "f.txt", ""), 44);
    assert_eq!(link(&mut i, "", "x"), 44);
    assert_eq!(link(&mut i, "f.txt", ""), 44);
    let (p, n) = at("x");
    assert_eq!(i.func20(p, n), 44, "symlink to an empty target");

    // A final `.`: a directory is not unlinked (EISDIR) and its name is taken (EEXIST).
    for (name, un, new) in [
        ("sub/.", 31, 20),
        ("sub/.//", 31, 20),
        ("dirlink/.", 31, 20),
        (".", 31, 20),
        ("f.txt/.", 54, 54),
        ("filelink/.", 54, 54),
        ("g/.", 44, 44),
        ("dangling/.", 44, 44),
        ("outlink/.", 76, 76),
    ] {
        assert_eq!(unlink(&mut i, name), un, "unlink {name}");
        assert_eq!(symlink(&mut i, name), new, "symlink {name}");
        assert_eq!(link(&mut i, "f.txt", name), new, "link {name}");
    }

    // Looking `.` up needs search permission on the directory before it (EACCES). Root has it
    // anyway, and then there is nothing to refuse.
    let refused = std::fs::metadata("locked/.").is_err();
    for name in ["locked/.", "locked/./"].into_iter().filter(|_| refused) {
        assert_eq!(mkdir(&mut i, name), 2, "mkdir {name}");
        assert_eq!(rmdir(&mut i, name), 2, "rmdir {name}");
        assert_eq!(unlink(&mut i, name), 2, "unlink {name}");
        assert_eq!(symlink(&mut i, name), 2, "symlink {name}");
        assert_eq!(link(&mut i, "f.txt", name), 2, "link {name}");
        assert_eq!(rename(&mut i, name, "x"), 2, "rename {name}");
        assert_eq!(rename(&mut i, "f.txt", name), 2, "rename onto {name}");
    }

    #[cfg(target_os = "linux")]
    {
        use std::fs;
        let errno = |r: std::io::Result<()>| r.err().and_then(|e| e.raw_os_error());
        let (enoent, eacces, eexist, enotdir, eisdir) = (Some(2), Some(13), Some(17), Some(20), Some(21));
        assert_eq!(errno(fs::create_dir("")), enoent);
        assert_eq!(errno(fs::remove_dir("")), enoent);
        assert_eq!(errno(fs::remove_file("")), enoent);
        assert_eq!(errno(fs::remove_file("sub/.")), eisdir);
        assert_eq!(errno(fs::remove_file("dirlink/.")), eisdir);
        assert_eq!(errno(fs::remove_file(".")), eisdir);
        assert_eq!(errno(fs::remove_file("f.txt/.")), enotdir);
        assert_eq!(errno(fs::hard_link("f.txt", "sub/.")), eexist);
        assert_eq!(errno(fs::hard_link("f.txt", "dirlink/.")), eexist);
        assert_eq!(errno(fs::hard_link("f.txt", "f.txt/.")), enotdir);
        assert_eq!(errno(std::os::unix::fs::symlink("t", "g/.")), enoent);
        assert_eq!(errno(std::os::unix::fs::symlink("", "x")), enoent);
        if refused {
            assert_eq!(errno(fs::create_dir("locked/.")), eacces);
            assert_eq!(errno(fs::remove_dir("locked/.")), eacces);
            assert_eq!(errno(fs::remove_file("locked/.")), eacces);
            assert_eq!(errno(fs::rename("locked/.", "x")), eacces);
        }
    }

    for name in ["f.txt", "sub", "dirlink", "filelink", "outlink", "dangling", "locked"] {
        assert!(std::fs::symlink_metadata(name).is_ok(), "{name} is still there");
    }
    for name in ["g", "x"] {
        assert!(std::fs::symlink_metadata(name).is_err(), "{name} was not created");
    }"#,
    );
    let mut restore = None;
    exec("path_linux_errnos", &wat, &extra, |d| {
        seed_path_args(d);
        std::os::unix::fs::symlink("..", d.join("outlink")).expect("outlink");
        std::os::unix::fs::symlink("nothing", d.join("dangling")).expect("dangling");
        restore = Some(Restricted::create(d.join("locked"), 0o000));
    });
}

/// A directory seeded with a restrictive mode, opened up again on drop, on a failing run too:
/// `cargo clean` cannot remove a mode-000 directory.
#[cfg(unix)]
struct Restricted(std::path::PathBuf);

#[cfg(unix)]
impl Restricted {
    fn create(dir: std::path::PathBuf, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir(&dir).expect("restricted dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).expect("chmod");
        Self(dir)
    }
}

#[cfg(unix)]
impl Drop for Restricted {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

// Looking a final `.` up needs search permission on the directory before it, and a call with two
// paths walks the first one to the directory holding its final name before it looks at the second.
// On Linux the calls are made natively too (utimensat aside: it walks like stat).
#[cfg(unix)]
#[test]
fn path_functions_search_in_linux_order() {
    let (wat, extra) = path_args_program(
        r#"    let stat = |i: &mut Instance, f, p| { let (p, n) = at(p); i.func16(f, p, n) };
    let times = |i: &mut Instance, f, p| { let (p, n) = at(p); i.func17(f, p, n) };
    let readlink = |i: &mut Instance, p| { let (p, n) = at(p); i.func13(p, n) };
    let link = |i: &mut Instance, f, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func14(f, p, n, q, m) };
    let rename = |i: &mut Instance, a, b| { let (p, n) = at(a); let (q, m) = at(b); i.func11(p, n, q, m) };

    // Root may search anything, and then there is nothing to refuse.
    let refused = std::fs::metadata("locked/.").is_err();
    // `locked` has no permission at all; `nox` may be read and written, but not searched.
    let dots: &[&str] = if refused { &["locked/.", "locked/./", "nox/."] } else { &[] };
    for &name in dots {
        for f in [0, 1] {
            assert_eq!(stat(&mut i, f, name), 2, "stat {f} {name}");
            assert_eq!(times(&mut i, f, name), 2, "set_times {f} {name}");
            assert_eq!(link(&mut i, f, name, "x"), 2, "link {f} {name}");
        }
        assert_eq!(readlink(&mut i, name), 2, "readlink {name}");
    }
    // A trailing `/` alone looks nothing up in the directory.
    assert_eq!(stat(&mut i, 0, "locked/"), 0);

    if refused {
        for name in ["locked/x", "nox/x"] {
            assert_eq!(rename(&mut i, "sub/.", name), 2, "rename onto {name}");
            assert_eq!(rename(&mut i, name, "sub/."), 2, "rename {name}");
            assert_eq!(rename(&mut i, name, "f.txt/x"), 2, "rename {name}, bad new path");
            assert_eq!(rename(&mut i, name, ""), 2, "rename {name}, empty new path");
        }
        assert_eq!(rename(&mut i, "locked/.", "f.txt/x"), 2);
    }
    // `path_open` looks `.` up too, whatever is asked of the file; only CREAT|DIRECTORY is
    // refused ahead of the lookup. (oflags: CREAT 1, DIRECTORY 2, EXCL 4, TRUNC 8.)
    let (read, write) = (2i64, 64i64);
    for &name in dots {
        let (p, n) = at(name);
        for (oflags, rights) in [(0, read), (0, write), (2, read), (1, read), (1, write), (5, write), (8, write)] {
            assert_eq!(i.func21(p, n, oflags, rights), 2, "open {name} {oflags} {rights}");
        }
        assert_eq!(i.func21(p, n, 3, read), 28, "open {name} CREAT|DIRECTORY");
    }

    // `path_link` looks its old path up in full before it looks at the new one.
    if refused {
        for name in ["locked/x", "nox/x"] {
            assert_eq!(link(&mut i, 0, name, "f.txt/x"), 2, "link {name}, bad new path");
            assert_eq!(link(&mut i, 0, name, ""), 2, "link {name}, empty new path");
        }
    }
    for new in ["f.txt/x", "sub/.", "sub/"] {
        assert_eq!(link(&mut i, 0, "g", new), 44, "link g {new}");
    }
    // A dangling symlink is there unless it is followed.
    assert_eq!(link(&mut i, 0, "dangling", "f.txt/x"), 54);
    assert_eq!(link(&mut i, 1, "dangling", "f.txt/x"), 44);

    // The first path's walk fails before the second path is looked at, empty or not.
    assert_eq!(rename(&mut i, "g/.", "f.txt/x"), 44);
    assert_eq!(rename(&mut i, "f.txt/x", "locked/."), 54);
    assert_eq!(rename(&mut i, "f.txt/x", ""), 54);
    assert_eq!(link(&mut i, 0, "f.txt/x", ""), 54);
    assert_eq!(rename(&mut i, "g/x", ""), 44);
    // And the second path's fails where the first one's walk succeeds.
    assert_eq!(rename(&mut i, "sub/.", ""), 44);
    assert_eq!(rename(&mut i, "g", ""), 44);
    assert_eq!(rename(&mut i, "sub/.", "f.txt/x"), 54);

    // A searchable directory is looked up as before.
    assert_eq!(stat(&mut i, 0, "sub/."), 0);
    assert_eq!(times(&mut i, 0, "sub/."), 0);
    assert_eq!(readlink(&mut i, "sub/."), 28);
    assert_eq!(link(&mut i, 0, "sub/.", "x"), 63);
    let (p, n) = at("sub/.");
    assert_eq!(i.func21(p, n, 0, read), 0);
    assert_eq!(i.func21(p, n, 2, read), 0);
    assert_eq!(i.func21(p, n, 0, write), 31);
    let (p, n) = at("locked/");
    if refused {
        assert_eq!(i.func21(p, n, 0, write), 31, "no lookup in the directory for a `/` alone");
    }

    #[cfg(target_os = "linux")]
    {
        use std::fs;
        fn errno<T>(r: std::io::Result<T>) -> Option<i32> { r.err().and_then(|e| e.raw_os_error()) }
        let (enoent, eacces, enotdir) = (Some(2), Some(13), Some(20));
        for &name in dots {
            assert_eq!(errno(fs::metadata(name)), eacces, "stat {name}");
            assert_eq!(errno(fs::symlink_metadata(name)), eacces, "lstat {name}");
            assert_eq!(errno(fs::read_link(name)), eacces, "readlink {name}");
            assert_eq!(errno(fs::hard_link(name, "x")), eacces, "link {name}");
        }
        assert_eq!(errno(fs::metadata("locked/")), None);
        for &name in dots {
            let mut o = fs::OpenOptions::new();
            assert_eq!(errno(o.read(true).open(name)), eacces, "open {name}");
            assert_eq!(errno(o.write(true).open(name)), eacces, "open to write {name}");
            assert_eq!(errno(o.truncate(true).open(name)), eacces, "open to truncate {name}");
            assert_eq!(errno(o.truncate(false).create(true).open(name)), eacces, "open to create {name}");
            assert_eq!(errno(o.create_new(true).open(name)), eacces, "open a new {name}");
        }
        if refused {
            for name in ["locked/x", "nox/x"] {
                assert_eq!(errno(fs::rename("sub/.", name)), eacces);
                assert_eq!(errno(fs::rename(name, "sub/.")), eacces);
                assert_eq!(errno(fs::rename(name, "f.txt/x")), eacces);
                assert_eq!(errno(fs::rename(name, "")), eacces);
            }
            assert_eq!(errno(fs::rename("locked/.", "f.txt/x")), eacces);
        }
        if refused {
            for name in ["locked/x", "nox/x"] {
                assert_eq!(errno(fs::hard_link(name, "f.txt/x")), eacces);
                assert_eq!(errno(fs::hard_link(name, "")), eacces);
            }
        }
        for new in ["f.txt/x", "sub/.", "sub/"] {
            assert_eq!(errno(fs::hard_link("g", new)), enoent, "link g {new}");
        }
        assert_eq!(errno(fs::hard_link("dangling", "f.txt/x")), enotdir);
        assert_eq!(errno(fs::rename("g/.", "f.txt/x")), enoent);
        assert_eq!(errno(fs::rename("f.txt/x", "locked/.")), enotdir);
        assert_eq!(errno(fs::rename("f.txt/x", "")), enotdir);
        assert_eq!(errno(fs::hard_link("f.txt/x", "")), enotdir);
        assert_eq!(errno(fs::rename("g/x", "")), enoent);
        assert_eq!(errno(fs::rename("sub/.", "")), enoent);
        assert_eq!(errno(fs::rename("g", "")), enoent);
        assert_eq!(errno(fs::rename("sub/.", "f.txt/x")), enotdir);
    }"#,
    );
    let mut restore = Vec::new();
    exec("path_search_order", &wat, &extra, |d| {
        seed_path_args(d);
        std::os::unix::fs::symlink("nothing", d.join("dangling")).expect("dangling");
        restore.push(Restricted::create(d.join("locked"), 0o000));
        restore.push(Restricted::create(d.join("nox"), 0o600));
    });
}

// An undefined lookupflags bit is EINVAL, as in wasmtime, before anything is done.
#[cfg(unix)]
#[test]
fn path_functions_reject_undefined_lookupflags() {
    let (wat, extra) = path_args_program(
        r#"    let (p, n) = at("f.txt");
    let (q, m) = at("x");
    for flags in [2, 3, 0x100, i32::MIN] {
        assert_eq!(i.func14(flags, p, n, q, m), 28, "link {flags:#x}");
        assert_eq!(i.func15(flags, p, n), 28, "open {flags:#x}");
        assert_eq!(i.func16(flags, p, n), 28, "stat {flags:#x}");
        assert_eq!(i.func17(flags, p, n), 28, "set_times {flags:#x}");
    }
    assert!(std::fs::symlink_metadata("x").is_err(), "nothing was created");
    let future = std::time::UNIX_EPOCH + std::time::Duration::from_secs(4_000_000_000);
    assert_ne!(std::fs::metadata("f.txt").unwrap().accessed().unwrap(), future);"#,
    );
    exec("path_lookupflags", &wat, &extra, seed_path_args);
}
