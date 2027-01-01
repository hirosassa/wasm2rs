//! The generated preview1 shims must type-check for a Windows target (hirosassa/googlesql-rs#239):
//! the transpiled guest is compiled on the user's machine, so a `std::os::unix` path in the
//! runtime code breaks every Windows build. Only a metadata build for `x86_64-pc-windows-msvc`
//! is made (no linker needed), on any host that has the target installed. CI installs it and
//! sets `WASM2RS_REQUIRE_WINDOWS_CHECK=1`, so a missing target fails there instead of skipping.

use std::process::Command;

const TARGET: &str = "x86_64-pc-windows-msvc";

/// The preview1 imports whose native shims touch the file system or the OS.
const IMPORTS: &[(&str, &str)] = &[
    ("fd_prestat_get", "i32 i32"),
    ("fd_prestat_dir_name", "i32 i32 i32"),
    ("path_open", "i32 i32 i32 i32 i32 i64 i64 i32 i32"),
    ("fd_read", "i32 i32 i32 i32"),
    ("fd_write", "i32 i32 i32 i32"),
    ("fd_pread", "i32 i32 i32 i64 i32"),
    ("fd_pwrite", "i32 i32 i32 i64 i32"),
    ("fd_readdir", "i32 i32 i32 i64 i32"),
    ("fd_seek", "i32 i64 i32 i32"),
    ("fd_tell", "i32 i32"),
    ("fd_close", "i32"),
    ("fd_fdstat_get", "i32 i32"),
    ("fd_fdstat_set_flags", "i32 i32"),
    ("fd_filestat_get", "i32 i32"),
    ("fd_filestat_set_size", "i32 i64"),
    ("fd_filestat_set_times", "i32 i64 i64 i32"),
    ("fd_sync", "i32"),
    ("fd_renumber", "i32 i32"),
    ("poll_oneoff", "i32 i32 i32 i32"),
    ("clock_time_get", "i32 i64 i32"),
    ("random_get", "i32 i32"),
    ("path_create_directory", "i32 i32 i32"),
    ("path_remove_directory", "i32 i32 i32"),
    ("path_unlink_file", "i32 i32 i32"),
    ("path_rename", "i32 i32 i32 i32 i32 i32"),
    ("path_symlink", "i32 i32 i32 i32 i32"),
    ("path_link", "i32 i32 i32 i32 i32 i32 i32"),
    ("path_readlink", "i32 i32 i32 i32 i32 i32"),
    ("path_filestat_get", "i32 i32 i32 i32 i32"),
    ("path_filestat_set_times", "i32 i32 i32 i32 i64 i64 i32"),
];

fn wat() -> String {
    let mut imports = String::new();
    let mut calls = String::new();
    for (i, (name, params)) in IMPORTS.iter().enumerate() {
        imports += &format!(
            "(import \"wasi_snapshot_preview1\" \"{name}\" (func $f{i} (param {params}) (result i32)))\n"
        );
        let zeros: String = params
            .split(' ')
            .map(|t| format!("({t}.const 0) "))
            .collect();
        calls += &format!("(drop (call $f{i} {zeros}))\n");
    }
    format!("(module {imports} (memory 1) (func (export \"run\") {calls}))")
}

fn target_installed() -> bool {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .expect("run rustc");
    let sysroot = String::from_utf8(sysroot.stdout).expect("utf-8 sysroot");
    std::path::Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(TARGET)
        .is_dir()
}

#[test]
fn generated_wasi_shims_type_check_on_windows() {
    if !target_installed() {
        assert!(
            std::env::var_os("WASM2RS_REQUIRE_WINDOWS_CHECK").is_none(),
            "WASM2RS_REQUIRE_WINDOWS_CHECK is set, but the {TARGET} target is not installed"
        );
        eprintln!("skipping: the {TARGET} target is not installed");
        return;
    }
    let wasm = wat::parse_str(wat()).expect("valid wat");
    let generated = wasm2rs::transpile(&wasm).expect("transpile ok");
    let dir = crate::common::scratch_dir("wasi_windows_check");
    let src = dir.join("gen.rs");
    std::fs::write(&src, format!("{generated}\nfn main() {{}}\n")).expect("write source");
    let out = Command::new("rustc")
        .args(["--edition", "2024", "--target", TARGET, "--emit=metadata"])
        .args(["-D", "warnings", "--crate-type", "bin"])
        .arg("-o")
        .arg(dir.join("gen.rmeta"))
        .arg(&src)
        .output()
        .expect("run rustc");
    assert!(
        out.status.success(),
        "the generated code does not compile for {TARGET}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
