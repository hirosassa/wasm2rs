//! Out-of-range accesses on a 32-bit host, where `usize` is as narrow as a wasm32
//! address: with overflow checks on, every one must be the wasm trap, not an
//! "attempt to add with overflow" panic from computing the accessed range (#609).
//!
//! The programs run natively for `i686-unknown-linux-gnu` when that target and a
//! 32-bit linker are installed (CI sets `WASM2RS_REQUIRE_HOST32=1`). On any other
//! host, `WASM2RS_HOST32_MIRI=1 cargo test --test it host32` interprets them with
//! nightly Miri instead. Otherwise the test is skipped.

use std::process::Command;

use wasm2rs::{TranspileOptions, Transpiler};

const TARGET: &str = "i686-unknown-linux-gnu";

/// `(name, signature, body, arguments)` of one out-of-range access per export; the
/// body takes its operands from the parameters `0..`.
type Case = (&'static str, &'static str, &'static str, &'static [i32]);

const ACCESSES: &[Case] = &[
    (
        "load_max",
        "",
        "i32.const -1 i32.load offset=0xffffffff drop",
        &[],
    ),
    ("load", "i32", "local.get 0 i32.load drop", &[-2]),
    (
        "load8",
        "i32",
        "local.get 0 i32.load8_u offset=0xffffffff drop",
        &[-1],
    ),
    ("store", "i32", "local.get 0 i64.const 0 i64.store", &[-4]),
    ("v128_load", "i32", "local.get 0 v128.load drop", &[-8]),
    ("splat", "i32", "local.get 0 v128.load16_splat drop", &[-1]),
    ("extend", "i32", "local.get 0 v128.load32x2_s drop", &[-4]),
    (
        "load_lane",
        "i32",
        "local.get 0 v128.const i64x2 0 0 v128.load32_lane 1 drop",
        &[-2],
    ),
    (
        "store_lane",
        "i32",
        "local.get 0 v128.const i64x2 0 0 v128.store64_lane 1",
        &[-4],
    ),
    (
        "fill_dest",
        "i32 i32",
        "local.get 0 i32.const 0 local.get 1 memory.fill",
        &[-1, 2],
    ),
    (
        "fill_len",
        "i32 i32",
        "local.get 0 i32.const 0 local.get 1 memory.fill",
        &[2, -1],
    ),
    (
        "copy_src",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 memory.copy",
        &[0, -1, 2],
    ),
    (
        "copy_dest",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 memory.copy",
        &[-1, 0, 2],
    ),
    (
        "init_src",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 memory.init $d",
        &[0, -1, 2],
    ),
    (
        "init_dest",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 memory.init $d",
        &[-1, 0, 2],
    ),
];

/// Accesses that need a memory or tables of the module's own.
const OWNED: &[Case] = &[
    (
        "cross_copy",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 memory.copy $m1 $m0",
        &[0, -1, 2],
    ),
    (
        "table_fill",
        "i32 i32",
        "local.get 0 ref.null func local.get 1 table.fill $t0",
        &[-1, 2],
    ),
    (
        "table_copy",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.copy $t0 $t0",
        &[0, -1, 2],
    ),
    (
        "table_init",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.init $t0 $e",
        &[-1, 0, 2],
    ),
    (
        "table1_fill",
        "i32 i32",
        "local.get 0 ref.null func local.get 1 table.fill $t1",
        &[-1, 2],
    ),
    (
        "table1_copy",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.copy $t1 $t1",
        &[-1, 0, 2],
    ),
    (
        "across_copy",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.copy $t1 $t0",
        &[0, -1, 2],
    ),
    (
        "gc_fill",
        "i32 i32",
        "local.get 0 ref.null any local.get 1 table.fill $g",
        &[-1, 2],
    ),
    (
        "gc_copy",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.copy $g $g",
        &[0, -1, 2],
    ),
    (
        "gc_init",
        "i32 i32 i32",
        "local.get 0 local.get 1 local.get 2 table.init $g $ge",
        &[-1, 0, 2],
    ),
];

fn module(fields: &str, cases: &[Case]) -> String {
    let funcs: String = cases
        .iter()
        .map(|(name, params, body, _)| {
            format!("(func (export \"{name}\") (param {params}) {body})\n")
        })
        .collect();
    format!("(module {fields}\n{funcs})")
}

/// The transpiled `wat` with a `main` running `body`, where `check(name, f)`
/// requires `f` to end in the wasm trap of an out-of-range access.
fn program(wat: &str, body: &str, typed: bool) -> String {
    let wasm = wat::parse_str(wat).expect("valid wat");
    let options = TranspileOptions::default().with_typed_traps(typed);
    let generated = Transpiler::new(options)
        .transpile(&wasm)
        .expect("transpile ok");
    let check = if typed {
        "let r = wasm2rs_catch(f); \
         assert!(matches!(r, Err(Wasm2RsError::Trap(_))), \"{name}: {r:?}\");"
    } else {
        "let e = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err(name); \
         let text = e.downcast_ref::<String>().map(String::as_str)\
             .or_else(|| e.downcast_ref::<&str>().copied()).unwrap_or_default(); \
         assert!(text.contains(\"out of range\") || text.contains(\"out of bounds\"), \
             \"{name}: {text}\");"
    };
    format!(
        "{generated}\nfn check<R: std::fmt::Debug>(name: &str, f: impl FnOnce() -> R) {{ {check} }}\n\
         fn main() {{\n{body}}}\n"
    )
}

/// One call of each export, in order.
fn calls(cases: &[Case]) -> String {
    let calls: String = cases
        .iter()
        .enumerate()
        .map(|(i, (name, _, _, args))| {
            let args: Vec<String> = args.iter().map(|a| format!("{a}i32")).collect();
            format!("check(\"{name}\", || inst.func{i}({}));\n", args.join(", "))
        })
        .collect();
    format!("let mut inst = Instance::new();\n{calls}")
}

fn programs() -> Vec<(String, String)> {
    let plain = module("(memory 1) (data $d \"abcd\")", ACCESSES);
    let shared = module("(memory 1 1 shared) (data $d \"abcd\")", ACCESSES);
    let owned = module(
        "(memory $m0 1) (memory $m1 1) (table $t0 2 funcref) (table $t1 2 funcref) \
         (table $g 2 anyref) (elem $e func) (elem $ge anyref)",
        OWNED,
    );
    let atomics: &[Case] = &[
        (
            "atomic_load",
            "i32",
            "local.get 0 i32.atomic.load offset=0xfffffffc drop",
            &[-4],
        ),
        (
            "atomic_rmw",
            "i32",
            "local.get 0 i64.const 1 i64.atomic.rmw.add drop",
            &[-8],
        ),
    ];
    let unshared = module("(memory 1)", atomics);
    let mut out = Vec::new();
    for typed in [true, false] {
        for (name, wat, cases) in [
            ("plain", &plain, ACCESSES),
            ("shared", &shared, ACCESSES),
            ("owned", &owned, OWNED),
            ("atomics", &unshared, atomics),
        ] {
            out.push((
                format!("{name}_{typed}"),
                program(wat, &calls(cases), typed),
            ));
        }
        // An active segment past 4 GiB traps at instantiation.
        let segment = "(module (memory 1) (data (i32.const -2) \"abcd\"))";
        out.push((
            format!("segment_{typed}"),
            program(
                segment,
                "check(\"segment\", || drop(Instance::new()));\n",
                typed,
            ),
        ));
    }
    out
}

/// Whether this host builds an executable for [`TARGET`]: it needs the target's
/// standard library and a linker with the 32-bit libraries.
fn target_links() -> bool {
    let dir = crate::common::scratch_dir("host32_probe");
    std::fs::write(dir.join("probe.rs"), "fn main() {}").expect("write probe");
    Command::new("rustc")
        .current_dir(&dir)
        .args(["--target", TARGET, "probe.rs"])
        .output()
        .expect("run rustc")
        .status
        .success()
}

fn run_native(name: &str, source: &str) {
    let dir = crate::common::scratch_dir(&format!("host32_{name}"));
    std::fs::write(dir.join("gen.rs"), source).expect("write source");
    let out = Command::new("rustc")
        .current_dir(&dir)
        .args(["--edition", "2024", "--target", TARGET])
        .args(["-C", "overflow-checks=on", "gen.rs", "-o", "gen"])
        .output()
        .expect("run rustc");
    assert!(
        out.status.success(),
        "{name} does not build for {TARGET}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.join("gen")).output().expect("run program");
    assert!(
        run.status.success(),
        "{name}:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

fn run_miri(name: &str, source: &str) {
    let dir = crate::common::scratch_dir(&format!("host32_{name}"));
    std::fs::create_dir_all(dir.join("src")).expect("create src");
    std::fs::write(dir.join("src/main.rs"), source).expect("write source");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"host32\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n",
    )
    .expect("write manifest");
    // `rustup run` rather than `cargo +nightly`: under `cargo test`, `cargo` on the
    // path is the running toolchain's, not the rustup proxy.
    let run = Command::new("rustup")
        .current_dir(&dir)
        .args(["run", "nightly", "cargo", "miri", "run", "--target", TARGET])
        .env_remove("CARGO")
        .env_remove("RUSTC")
        .env_remove("RUSTDOC")
        .output()
        .expect("run cargo miri");
    assert!(
        run.status.success(),
        "{name}:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn out_of_range_accesses_trap_on_a_32_bit_host() {
    let miri = std::env::var_os("WASM2RS_HOST32_MIRI").is_some();
    let native = cfg!(all(target_os = "linux", target_arch = "x86_64")) && target_links();
    if !miri && !native {
        assert!(
            std::env::var_os("WASM2RS_REQUIRE_HOST32").is_none(),
            "WASM2RS_REQUIRE_HOST32 is set, but {TARGET} programs cannot run here"
        );
        eprintln!("skipping: {TARGET} programs cannot run here (see tests/it/host32.rs)");
        return;
    }
    let run = if miri { run_miri } else { run_native };
    for (name, source) in programs() {
        run(&name, &source);
    }
}
