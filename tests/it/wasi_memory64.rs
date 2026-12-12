//! The native preview1 shims in a memory64 module. Guest addresses and `size_t`
//! values are `i64` there (the wasm64 C ABI), so an `iovec` is 16 bytes, a
//! `size_t` out-parameter is 8 bytes, and an address above 4 GiB is a real
//! address, not a wrapped one. A signature of the wrong width for the module's
//! memory is not bound to a native body: it goes to the host trait.

use std::process::Command;

use crate::common;

fn compile(test: &str, wat: &str, extra: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    let name = format!("wasm2rs_wasi64_{test}");
    let bin = common::build(&name, &format!("{generated}\n{extra}\n"));
    (bin, common::scratch_dir(&name))
}

fn run_ok(bin: &std::path::Path, dir: &std::path::Path, what: &str) {
    let status = Command::new(bin)
        .current_dir(dir)
        .status()
        .expect("run generated binary");
    assert!(status.success(), "{what} assertions failed");
}

// One 16-byte iovec at 0 ({ ptr = 16, len = 12 }) over "hello, wasi\n"; the
// 8-byte `nwritten` goes to 32. Imports: fd_write = 0, `run` = 1.
const HELLO: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "fd_write"
        (func $fd_write (param i32 i64 i64 i64) (result i32)))
      (memory i64 1)
      (data (i64.const 0) "\10\00\00\00\00\00\00\00\0c\00\00\00\00\00\00\00")
      (data (i64.const 16) "hello, wasi\n")
      (func (export "run") (result i32)
        i32.const 1 i64.const 0 i64.const 1 i64.const 32 call $fd_write))
    "#;

#[test]
fn fd_write_reads_16_byte_iovecs_and_stores_an_8_byte_count() {
    let generated =
        wasm2rs::transpile(&wat::parse_str(HELLO).expect("valid wat")).expect("transpile ok");
    assert!(
        !generated.contains("trait Imports"),
        "expected a native fd_write:\n{generated}"
    );
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func1(), 0);
    let count = u64::from_le_bytes(i.mem()[32..40].try_into().unwrap());
    assert_eq!(count, 12);
}
";
    let (bin, dir) = compile("hello", HELLO, extra);
    let out = Command::new(&bin).output().expect("run generated binary");
    assert!(out.status.success(), "binary exited with failure");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello, wasi\n");
    drop(dir);
}

// The iovec at 0 is valid, but the pointer to it is 2^32: truncated to 32 bits
// it would be address 0 and the call would succeed.
#[test]
fn an_address_above_4_gib_is_not_wrapped_to_low_memory() {
    common::expect_trap(
        "wasi64_high_address",
        r#"(module
          (import "wasi_snapshot_preview1" "fd_write"
            (func $fd_write (param i32 i64 i64 i64) (result i32)))
          (memory i64 1)
          (data (i64.const 0) "\10\00\00\00\00\00\00\00\01\00\00\00\00\00\00\00")
          (func (export "run") (result i32)
            i32.const 1 i64.const 0x100000000 i64.const 1 i64.const 100 call $fd_write))"#,
        "let mut m = Instance::new(); m.func1();",
    );
}

// args_sizes_get(0, 8), args_get(64, 128) and environ_sizes_get(16, 24): the
// counts are 8 bytes and `argv` holds 8-byte pointers. `run` is function 3.
const ARGS: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "args_sizes_get"
        (func $asg (param i64 i64) (result i32)))
      (import "wasi_snapshot_preview1" "args_get"
        (func $ag (param i64 i64) (result i32)))
      (import "wasi_snapshot_preview1" "environ_sizes_get"
        (func $esg (param i64 i64) (result i32)))
      (memory i64 1)
      (func (export "run") (result i32)
        (i32.or
          (i32.or
            (call $asg (i64.const 0) (i64.const 8))
            (call $ag (i64.const 64) (i64.const 128)))
          (call $esg (i64.const 16) (i64.const 24)))))
    "#;

#[test]
fn args_and_environ_use_pointer_width_counts_and_argv_entries() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func3(), 0);
    let word = |at: usize| u64::from_le_bytes(i.mem()[at..at + 8].try_into().unwrap());
    let arg0 = std::env::args().next().unwrap();
    assert_eq!(word(0), 1, \"argc\");
    assert_eq!(word(8), arg0.len() as u64 + 1, \"argv_buf_size\");
    assert_eq!(word(64), 128, \"argv[0] is an 8-byte pointer into argv_buf\");
    assert_eq!(&i.mem()[128..128 + arg0.len()], arg0.as_bytes());
    assert_eq!(i.mem()[128 + arg0.len()], 0, \"NUL terminator\");
    assert_eq!(word(16), std::env::vars().count() as u64, \"environ count\");
}
";
    let (bin, dir) = compile("args", ARGS, extra);
    run_ok(&bin, &dir, "args/environ");
}

// A file round trip. Imports: path_open = 0, fd_prestat_get = 1, fd_write = 2,
// fd_read = 3, fd_readdir = 4, fd_seek = 5; `run` = 6 returns the OR of every
// errno. Layout: iovec {256, 5} at 0, iovec {800, 16} at 32, "hello" at 256,
// "data.txt" at 512; prestat at 64, opened fd at 600, nwritten at 700, newoffset
// at 720, nread at 740, bufused at 760, dirents at 900.
const FILES: &str = r#"
    (module
      (import "wasi_snapshot_preview1" "path_open"
        (func $po (param i32 i32 i64 i64 i32 i64 i64 i32 i64) (result i32)))
      (import "wasi_snapshot_preview1" "fd_prestat_get"
        (func $pg (param i32 i64) (result i32)))
      (import "wasi_snapshot_preview1" "fd_write"
        (func $wr (param i32 i64 i64 i64) (result i32)))
      (import "wasi_snapshot_preview1" "fd_read"
        (func $rd (param i32 i64 i64 i64) (result i32)))
      (import "wasi_snapshot_preview1" "fd_readdir"
        (func $rdir (param i32 i64 i64 i64 i64) (result i32)))
      (import "wasi_snapshot_preview1" "fd_seek"
        (func $sk (param i32 i64 i32 i64) (result i32)))
      (memory i64 1)
      (data (i64.const 0) "\00\01\00\00\00\00\00\00\05\00\00\00\00\00\00\00")
      (data (i64.const 32) "\20\03\00\00\00\00\00\00\10\00\00\00\00\00\00\00")
      (data (i64.const 256) "hello")
      (data (i64.const 512) "data.txt")
      (func (export "run") (result i32)
        (local $e i32)
        (local.set $e (call $pg (i32.const 3) (i64.const 64)))
        ;; oflags CREAT|TRUNC, rights_base FD_WRITE
        (local.set $e (i32.or (local.get $e)
          (call $po (i32.const 3) (i32.const 0) (i64.const 512) (i64.const 8)
                    (i32.const 9) (i64.const 64) (i64.const 0) (i32.const 0) (i64.const 600))))
        (local.set $e (i32.or (local.get $e)
          (call $wr (i32.load (i64.const 600)) (i64.const 0) (i64.const 1) (i64.const 700))))
        (local.set $e (i32.or (local.get $e)
          (call $sk (i32.load (i64.const 600)) (i64.const 0) (i32.const 0) (i64.const 720))))
        (local.set $e (i32.or (local.get $e)
          (call $rd (i32.load (i64.const 600)) (i64.const 32) (i64.const 1) (i64.const 740))))
        (local.set $e (i32.or (local.get $e)
          (call $rdir (i32.const 3) (i64.const 900) (i64.const 512) (i64.const 0) (i64.const 760))))
        (local.get $e)))
    "#;

#[test]
fn file_shims_use_pointer_width_records() {
    let extra = "\
fn main() {
    let mut i = Instance::new();
    assert_eq!(i.func6(), 0, \"every call succeeds\");
    let word = |at: usize| u64::from_le_bytes(i.mem()[at..at + 8].try_into().unwrap());
    assert_eq!(i.mem()[64], 0, \"prestat tag: directory\");
    assert_eq!(word(72), 1, \"prestat name length is a size_t after the tag\");
    assert_eq!(u32::from_le_bytes(i.mem()[600..604].try_into().unwrap()), 4);
    assert_eq!(word(700), 5, \"nwritten\");
    assert_eq!(word(720), 0, \"newoffset\");
    assert_eq!(word(740), 5, \"nread\");
    assert_eq!(&i.mem()[800..805], b\"hello\");
    // \".\", \"..\" and \"data.txt\": a 24-byte header plus the name each.
    assert_eq!(word(760), (24 + 1) + (24 + 2) + (24 + 8), \"bufused\");
}
";
    let (bin, dir) = compile("files", FILES, extra);
    // A stale file from an earlier run would only make the TRUNC meaningful.
    let _ = std::fs::remove_file(dir.join("data.txt"));
    run_ok(&bin, &dir, "file shims");
    assert_eq!(
        std::fs::read(dir.join("data.txt")).expect("data.txt exists"),
        b"hello"
    );
}

#[test]
fn a_signature_of_the_other_width_goes_to_the_host() {
    // i64 pointers in a memory32 module, and i32 pointers in a memory64 one.
    for wat in [
        r#"(module
          (import "wasi_snapshot_preview1" "fd_write"
            (func (param i32 i64 i64 i64) (result i32)))
          (memory 1))"#,
        r#"(module
          (import "wasi_snapshot_preview1" "fd_write"
            (func (param i32 i32 i32 i32) (result i32)))
          (memory i64 1))"#,
    ] {
        let generated =
            wasm2rs::transpile(&wat::parse_str(wat).expect("valid wat")).expect("transpile ok");
        assert!(
            generated.contains("trait Imports"),
            "expected the host trait:\n{generated}"
        );
    }
}

/// Every preview1 function the native subset implements, as a memory64 module
/// declares it: `P` is a guest address or `size_t` (`i64` here), `i` an `i32`
/// and `j` a fixed-width `i64`. Written out by hand rather than derived from the
/// recogniser, so a width the recogniser gets wrong is caught.
const WIDE_SIGNATURES: &[(&str, &str)] = &[
    ("proc_exit", "i"),
    ("fd_write", "iPPP"),
    ("fd_read", "iPPP"),
    ("fd_close", "i"),
    ("fd_seek", "ijiP"),
    ("fd_fdstat_get", "iP"),
    ("args_sizes_get", "PP"),
    ("args_get", "PP"),
    ("environ_sizes_get", "PP"),
    ("environ_get", "PP"),
    ("clock_time_get", "ijP"),
    ("random_get", "PP"),
    ("path_open", "iiPPijjiP"),
    ("fd_prestat_get", "iP"),
    ("fd_prestat_dir_name", "iPP"),
    ("fd_filestat_get", "iP"),
    ("sched_yield", ""),
    ("clock_res_get", "iP"),
    ("fd_pread", "iPPjP"),
    ("fd_pwrite", "iPPjP"),
    ("path_filestat_get", "iiPPP"),
    ("path_create_directory", "iPP"),
    ("path_remove_directory", "iPP"),
    ("path_unlink_file", "iPP"),
    ("path_rename", "iPPiPP"),
    ("path_symlink", "PPiPP"),
    ("path_link", "iiPPiPP"),
    ("fd_readdir", "iPPjP"),
    ("fd_tell", "iP"),
    ("fd_sync", "i"),
    ("fd_datasync", "i"),
    ("fd_advise", "ijji"),
    ("fd_allocate", "ijj"),
    ("fd_filestat_set_size", "ij"),
    ("fd_filestat_set_times", "ijji"),
    ("path_filestat_set_times", "iiPPjji"),
    ("path_readlink", "iPPPPP"),
    ("fd_fdstat_set_flags", "ii"),
    ("fd_fdstat_set_rights", "ijj"),
    ("fd_renumber", "ii"),
    ("poll_oneoff", "PPPP"),
    ("sock_accept", "iiP"),
    ("sock_recv", "iPPiPP"),
    ("sock_send", "iPPiP"),
    ("sock_shutdown", "ii"),
    ("proc_raise", "i"),
];

#[test]
fn every_native_function_has_a_compiling_memory64_form() {
    let mut imports = String::new();
    for (name, sig) in WIDE_SIGNATURES {
        let params: String = sig
            .chars()
            .map(|c| if c == 'i' { " i32" } else { " i64" })
            .collect();
        let params = if params.is_empty() {
            String::new()
        } else {
            format!(" (param{params})")
        };
        imports.push_str(&format!(
            "(import \"wasi_snapshot_preview1\" \"{name}\" (func{params} (result i32)))\n"
        ));
    }
    // `proc_exit` has no result.
    let imports = imports.replace(
        "\"proc_exit\" (func (param i32) (result i32))",
        "\"proc_exit\" (func (param i32))",
    );
    let wat = format!("(module\n{imports}(memory i64 1))");
    let generated =
        wasm2rs::transpile(&wat::parse_str(&wat).expect("valid wat")).expect("transpile ok");
    assert!(
        !generated.contains("trait Imports"),
        "every function should be native:\n{generated}"
    );
    common::compile_run("wasi64_every_function", &wat, "let _ = Instance::new();");
}
