//! Rust identifiers for `TranspileOptions::named_exports`: an export name is
//! sanitised into a snake_case identifier, then kept clear of Rust keywords and of
//! every name the generated code already defines, and made unique.

use std::collections::HashSet;

use super::helpers::{HELPER_ORDER, helper_name};
use super::runtime::is_rt_name;
use super::wasi::WasiFn;

/// Rust keywords (strict, reserved and `self`-like) that cannot be used as a
/// plain identifier.
const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where",
    "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "gen",
];

/// Names defined by the generated code itself, besides the pattern-based ones
/// handled in [`is_reserved`].
const FIXED: &[&str] = &[
    "new",
    "with_memory",
    "with_host",
    "memory",
    "shared_memory",
    "with_preopen_root",
    "imports",
    "main",
    "mem",
    "mem_mut",
    "table",
    "table_mut",
    "emscripten_call_start",
    "wasi_thread_start",
    "_emscripten_thread_init",
    "_emscripten_tls_init",
    "_emscripten_thread_exit",
    "emscripten_stack_set_limits",
    "_emscripten_stack_restore",
];

/// `name` as a snake_case Rust identifier: camelCase words are split, anything
/// that is not alphanumeric becomes `_` (a run of separators other than `_` one `_`), a leading digit gets a `_` prefix and an
/// empty or all-underscore result becomes `export`.
pub(super) fn sanitize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_lower_or_digit = false;
    let mut after_separator = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower_or_digit {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            prev_lower_or_digit = c.is_ascii_lowercase() || c.is_ascii_digit();
            after_separator = false;
        } else {
            // A literal `_` is kept; any other run of separators (`][`) is one `_`.
            if c == '_' || !after_separator {
                out.push('_');
            }
            after_separator = c != '_';
            prev_lower_or_digit = false;
        }
    }
    if out.chars().all(|c| c == '_') {
        return "export".to_string();
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// `name` as a snake_case identifier that is also not a Rust keyword (a keyword gets a
/// trailing `_`), for a name that is not matched against the generated code's own
/// members, e.g. a parameter or a record field of a typed host trait.
pub(crate) fn plain_ident(name: &str) -> String {
    let ident = sanitize(name);
    if KEYWORDS.contains(&ident.as_str()) {
        format!("{ident}_")
    } else {
        ident
    }
}

/// The longest `name` section name kept in an identifier: a mangled Rust or C++ symbol can
/// run to kilobytes.
const MAX_FUNC_NAME_LEN: usize = 64;

/// The identifier `TranspileOptions::func_names` gives function `index`, named `name`:
/// `func{index}__{name}`, unique because it keeps the index. `None` when the name has no
/// ASCII alphanumeric to show.
pub(super) fn named_func_ident(index: u32, name: &str) -> Option<String> {
    if !name.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let mut ident = plain_ident(name);
    ident.truncate(MAX_FUNC_NAME_LEN);
    Some(format!("func{index}__{ident}"))
}

/// Whether `name` has the form of a [`named_func_ident`].
fn is_named_func_ident(name: &str) -> bool {
    name.strip_prefix("func")
        .and_then(|rest| rest.split_once("__"))
        .is_some_and(|(index, _)| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `func_names` renames the `named_exports` wrapper of `export`, to keep it out of the
/// identifiers of the functions.
pub(crate) fn func_names_moves_export(export: &str) -> bool {
    is_named_func_ident(&sanitize(export))
}

/// Whether `name` starts with a prefix the generated code reserves.
fn has_reserved_prefix(name: &str) -> bool {
    ["wasi_", "cont_", "call_ref_t"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// The host API `TranspileOptions::fuel` adds to `Instance`; reserved only when it is on, so
/// the output without the option never depends on it.
pub(crate) const FUEL_API: &[&str] = &["fuel", "set_fuel", "add_fuel"];

/// The host API `TranspileOptions::epoch` adds to `Instance`; reserved only when it is on.
pub(crate) const EPOCH_API: &[&str] = &[
    "epoch",
    "bump_epoch",
    "set_epoch_deadline",
    "epoch_deadline",
];

/// The names of the host API the enabled options add to `Instance`, which an export
/// wrapper must not take.
pub(crate) fn host_api_names(fuel: bool, epoch: bool) -> Vec<&'static str> {
    let fuel_api = if fuel { FUEL_API } else { &[] };
    let epoch_api = if epoch { EPOCH_API } else { &[] };
    fuel_api.iter().chain(epoch_api).copied().collect()
}

/// Whether `name` is already a member the generated code defines (an inherent
/// method or a module-scope function), so a wrapper of that name would clash.
pub(super) fn is_reserved(name: &str) -> bool {
    if KEYWORDS.contains(&name) || FIXED.contains(&name) {
        return true;
    }
    // `func{N}` (and its `func{N}_part{k}` dispatch parts), `import{N}`,
    // `mem{N}`/`mem{N}_mut`, `memory{N}`, `table{N}`/`table{N}_mut`.
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let numbered = |prefix: &str| {
        name.strip_prefix(prefix).is_some_and(|rest| {
            let rest = rest.strip_suffix("_mut").unwrap_or(rest);
            // `func{N}_tc` is the trampolined body of a tail-calling function.
            let rest = match rest.strip_suffix("_tc") {
                Some(index) if prefix == "func" => index,
                _ => rest,
            };
            let rest = match rest.split_once("_part") {
                Some((index, part)) if prefix == "func" && all_digits(part) => index,
                _ => rest,
            };
            all_digits(rest)
        })
    };
    if ["func", "import", "mem", "memory", "table"]
        .iter()
        .any(|p| numbered(p))
    {
        return true;
    }
    if has_reserved_prefix(name) || WasiFn::ALL.iter().any(|w| w.method() == name) {
        return true;
    }
    // A memory helper (`r32`, `memory_grow`, …), possibly specialised to memory
    // `i > 0` (`r32_m1`), or a runtime helper.
    let base = name
        .rsplit_once("_m")
        .filter(|(_, d)| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        .map_or(name, |(b, _)| b);
    HELPER_ORDER.iter().any(|h| helper_name(*h) == base) || is_rt_name(name)
}

/// Assigns each export (name, function index) a unique, valid, non-clashing
/// identifier, in order. A keyword or generated-member clash appends `_` (or, for
/// a reserved prefix, prepends `export_`); a name already handed out appends
/// `_{function index}`. The `host_api` names (see [`host_api_names`]) count as members too.
pub(crate) fn assign<'a>(
    exports: impl IntoIterator<Item = (&'a str, u32)>,
    host_api: &[&str],
) -> Vec<String> {
    assign_beside_functions(exports, host_api, false)
}

/// [`assign`] for a module that may have [`named_func_ident`]s (`func_names`), which an
/// export wrapper must not take either.
pub(super) fn assign_beside_functions<'a>(
    exports: impl IntoIterator<Item = (&'a str, u32)>,
    host_api: &[&str],
    func_names: bool,
) -> Vec<String> {
    let func_ident = |n: &str| func_names && is_named_func_ident(n);
    assign_with(
        exports.into_iter().map(|(n, i)| (sanitize(n), i)),
        |n| is_reserved(n) || host_api.contains(&n) || func_ident(n),
        |n| has_reserved_prefix(n) || func_ident(n),
        "export_",
    )
}

/// Unique identifiers for already-sanitised names: a name `reserved` rejects gets
/// `_` appended (or `moved_prefix` prepended when a trailing `_` would not help,
/// i.e. a reserved prefix), and a name already handed out appends `_{index}`.
fn assign_with(
    names: impl IntoIterator<Item = (String, u32)>,
    reserved: impl Fn(&str) -> bool,
    prefix_reserved: impl Fn(&str) -> bool,
    moved_prefix: &str,
) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (mut ident, index) in names {
        if reserved(&ident) {
            // A reserved prefix survives a trailing `_`, so move the name out of it.
            if prefix_reserved(&ident) {
                ident.insert_str(0, moved_prefix);
            } else {
                ident.push('_');
            }
        }
        while used.contains(&ident) {
            ident = format!("{ident}_{index}");
        }
        used.insert(ident.clone());
        out.push(ident);
    }
    out
}

/// An import's `Imports` method name: `{module}_{field}` with a version suffix
/// (`@0.2.0`) dropped from the module, snake_cased, runs of `_` collapsed and the
/// ends trimmed; `import` when nothing is left.
fn import_ident(module: &str, field: &str) -> String {
    let module = module.split('@').next().unwrap_or(module);
    let part = |s: &str| {
        // `sanitize` maps a symbol-only name to `export`; here it is just empty.
        if s.chars().any(|c| c.is_ascii_alphanumeric()) {
            sanitize(s)
        } else {
            String::new()
        }
    };
    let joined = format!("{}_{}", part(module), part(field));
    let mut out = String::with_capacity(joined.len());
    for c in joined.chars() {
        if c != '_' || !out.ends_with('_') {
            out.push(c);
        }
    }
    let out = out.trim_matches('_');
    if out.is_empty() {
        "import".to_string()
    } else if out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{out}")
    } else {
        out.to_string()
    }
}

/// The prefix `import_ident` gives to the functions of the interface `module`
/// (`wasi:filesystem/types@0.2.0` is `wasi_filesystem_types`).
pub(crate) fn interface_ident(module: &str) -> String {
    import_ident(module, "")
}

/// Whether `name` is `{prefix}{digits}`, e.g. the generated `get_global0`.
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// `Imports` method names for `(module, field, function index)` imports, in order
/// (`TranspileOptions::named_imports`). Kept clear of keywords, the other trait
/// members (`memory`, `memory_max_pages`, `memory{i}`, `table`, `table{i}`, `get_global{k}`, `call_ref_t{n}`, ...; the `Instance`'s own
/// members are in another namespace and cannot clash) and each
/// other.
pub(crate) fn assign_import_names<'a>(
    imports: impl IntoIterator<Item = (&'a str, &'a str, u32)>,
) -> Vec<String> {
    assign_with(
        imports.into_iter().map(|(m, f, i)| (import_ident(m, f), i)),
        |n| {
            KEYWORDS.contains(&n)
                || [
                    "memory",
                    "memory_mut",
                    "memory_max_pages",
                    "table",
                    "table_mut",
                ]
                .contains(&n)
                || numbered(n, "get_global")
                || numbered(n, "set_global")
                || numbered(n, "table")
                || numbered(n, "memory")
                || [("memory", "_mut"), ("memory", "_max_pages")]
                    .iter()
                    .any(|(p, suffix)| n.strip_suffix(suffix).is_some_and(|t| numbered(t, p)))
                || n.strip_suffix("_mut").is_some_and(|t| numbered(t, "table"))
                || n.starts_with("call_ref_t")
        },
        |n| n.starts_with("call_ref_t"),
        "import_",
    )
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn sanitize_makes_snake_case_identifiers() {
        assert_eq!(sanitize("add"), "add");
        assert_eq!(sanitize("my-func"), "my_func");
        assert_eq!(sanitize("myFunc"), "my_func");
        assert_eq!(sanitize("HTTPServer"), "httpserver");
        assert_eq!(sanitize("1st"), "_1st");
        assert_eq!(sanitize(""), "export");
        assert_eq!(sanitize("--"), "export");
        assert_eq!(sanitize("a.b"), "a_b");
    }

    #[test]
    fn sanitize_collapses_a_run_of_separators() {
        // The core exports of an async lift: `[callback][async-lift]name`.
        assert_eq!(
            sanitize("[callback][async-lift]slow"),
            "_callback_async_lift_slow"
        );
        // A literal `_` is not a separator run: C names keep their underscores.
        assert_eq!(sanitize("__wasm_call_ctors"), "__wasm_call_ctors");
        assert_eq!(sanitize("__heap_base"), "__heap_base");
    }

    #[test]
    fn import_names_avoid_the_imported_memory_methods() {
        // Imported memory `i > 0` adds `memory{i}`/`memory{i}_mut`/`memory{i}_max_pages`.
        let names = assign_import_names([
            ("memory1", "", 0),
            ("memory2", "mut", 1),
            ("memory3", "max_pages", 2),
        ]);
        for n in &names {
            assert!(
                !["memory1", "memory2_mut", "memory3_max_pages"].contains(&n.as_str()),
                "import named like a memory method: {names:?}"
            );
        }
    }

    #[test]
    fn import_names_avoid_the_imported_table_methods() {
        // Imported table `i > 0` adds `table{i}`/`table{i}_mut` to the `Imports` trait.
        let names = assign_import_names([("table1", "", 0), ("table2", "mut", 1)]);
        for n in &names {
            assert!(
                n != "table1" && n != "table2_mut",
                "import named like a table method: {names:?}"
            );
        }
    }

    #[test]
    fn reserved_covers_keywords_members_and_helpers() {
        for name in [
            "type",
            "new",
            "memory",
            "func0",
            "func12",
            "func0_tc",
            "trap_call_stack_exhausted",
            "table1_mut",
            "r32",
            "r32_m2",
        ] {
            assert!(is_reserved(name), "{name}");
        }
        for name in ["add", "func", "funcs", "table_x", "run"] {
            assert!(!is_reserved(name), "{name}");
        }
    }

    #[test]
    fn reserved_covers_the_emscripten_import_bridge_methods() {
        // Exporting one of these under `--named-exports` would redefine the
        // `impl Instance` method of the same name (E0592).
        for name in [
            "emscripten_get_now",
            "emscripten_noop0",
            "emscripten_noop1",
            "emscripten_noop2",
            "emscripten_resize_heap",
            "emscripten_init_main_thread_js",
            "emscripten_pthread_create_js",
        ] {
            assert!(is_reserved(name), "{name}");
        }
    }

    #[test]
    fn every_wasi_fn_method_is_reserved() {
        for w in WasiFn::ALL {
            assert!(is_reserved(w.method()), "{w:?}: {}", w.method());
        }
    }

    #[test]
    fn wasi_fn_all_lists_every_variant() {
        let src = include_str!("wasi.rs");
        let body = src
            .split("pub(crate) enum WasiFn {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("WasiFn enum");
        let declared: Vec<&str> = body
            .lines()
            .filter_map(|l| l.strip_prefix("    ")?.strip_suffix(','))
            .filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric()))
            .collect();
        let listed: Vec<String> = WasiFn::ALL.iter().map(|w| format!("{w:?}")).collect();
        assert_eq!(declared, listed);
    }

    /// Export names built from real-world shapes, reserved names and noise.
    fn pseudo_random_names() -> Vec<String> {
        let atoms = [
            "add",
            "run",
            "new",
            "type",
            "func0",
            "func3_tc",
            "table1_mut",
            "r32",
            "r32_m1",
            "wasi_x",
            "cont_y",
            "call_ref_t3",
            "emscripten_get_now",
            "emscripten_noop0",
            "_emscripten_tls_init",
            "myFunc",
            "my-func",
            "a.b",
            "1st",
            "",
            "--",
            "_",
            "x",
            "[callback][async-lift]slow",
            "memory",
            "main",
            "wasi_fd_write",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        (0..400)
            .map(|_| {
                let parts = next() % 3 + 1;
                (0..parts)
                    .map(|_| atoms[usize::try_from(next()).unwrap() % atoms.len()])
                    .collect::<Vec<_>>()
                    .join(if next() % 2 == 0 { "" } else { "-" })
            })
            .collect()
    }

    #[test]
    fn assign_output_is_unique_valid_and_not_reserved() {
        let names = pseudo_random_names();
        for chunk in names.chunks(12) {
            let exports: Vec<(&str, u32)> = chunk
                .iter()
                .enumerate()
                .map(|(i, n)| (n.as_str(), u32::try_from(i).unwrap()))
                .collect();
            let got = assign(exports.iter().copied(), &[]);
            assert_eq!(got.len(), exports.len());
            let unique: HashSet<&String> = got.iter().collect();
            assert_eq!(unique.len(), got.len(), "{chunk:?} -> {got:?}");
            for ident in &got {
                assert!(!is_reserved(ident), "{chunk:?} -> {ident}");
                assert!(
                    ident.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        // A lone `_` is the wildcard, not an identifier.
                        && ident != "_",
                    "invalid identifier {ident:?} from {chunk:?}"
                );
            }
        }
    }

    #[test]
    fn reserved_suffixes_belong_to_the_prefix_that_generates_them() {
        // `_tc` and `_part{k}` are only generated for `func{N}`.
        for name in ["func3_tc", "func3_part2", "func3_part2_mut"] {
            assert!(is_reserved(name), "{name}");
        }
        // A non-numeric part is not a dispatch part, and no other prefix has parts or a `_tc`.
        for name in [
            "func3_partx",
            "func3_part",
            "mem0_tc",
            "memory1_tc",
            "mem0_part1",
        ] {
            assert!(!is_reserved(name), "{name}");
        }
    }

    #[test]
    fn specialised_memory_helpers_need_a_numeric_memory_suffix() {
        assert!(is_reserved("r32_m1"));
        // `_m` alone and `_m` + a non-number are plain names, not a memory specialisation.
        assert!(!is_reserved("r32_m"));
        assert!(!is_reserved("r32_mx"));
        assert!(!is_reserved("r32_m1x"));
    }

    #[test]
    fn import_names_keep_a_global_accessor_stem_without_an_index() {
        // Only `get_global{k}` / `set_global{k}` are trait members, not the bare stem.
        for stem in ["get_global", "set_global"] {
            let got = assign_import_names([("", stem, 0)]);
            assert_eq!(got, [stem], "{stem}");
        }
        let got = assign_import_names([("", "get_global_x", 0), ("", "tablex_mut", 1)]);
        assert_eq!(got, ["get_global_x", "tablex_mut"]);
        let got = assign_import_names([("", "get_global2", 0)]);
        assert_eq!(got, ["get_global2_"]);
    }

    #[test]
    fn assign_terminates_for_prefix_reserved_names() {
        let got = assign(
            [
                ("wasi_x", 1),
                ("cont_y", 2),
                ("call_ref_t3", 3),
                ("wasi_x", 4),
            ],
            &[],
        );
        assert_eq!(
            got,
            [
                "export_wasi_x",
                "export_cont_y",
                "export_call_ref_t3",
                "export_wasi_x_4"
            ]
        );
        assert!(got.iter().all(|n| !is_reserved(n)));
    }

    #[test]
    fn import_names_of_symbol_only_parts_never_say_export() {
        let got = assign_import_names([("env", "--", 0), ("..", "f", 1), ("-", "-", 2)]);
        assert_eq!(got, ["env", "f", "import"]);
    }

    #[test]
    fn import_names_are_collapsed_versionless_and_unique() {
        let got = assign_import_names([
            ("wasi:io/streams@0.2.0", "[method]output-stream.write", 0),
            ("env", "log", 1),
            ("", "memory", 2),
            ("x", "get_global0", 3),
            ("a", "b", 4),
            ("a_b", "", 5),
            ("", "", 6),
        ]);
        assert_eq!(
            got,
            [
                "wasi_io_streams_method_output_stream_write",
                "env_log",
                "memory_",
                "x_get_global0",
                "a_b",
                "a_b_5",
                "import"
            ]
        );
    }

    #[test]
    fn fuel_api_names_are_reserved_only_with_fuel() {
        let exports = [("fuel", 1), ("set_fuel", 2), ("add_fuel", 3)];
        assert_eq!(assign(exports, &[]), ["fuel", "set_fuel", "add_fuel"]);
        assert_eq!(
            assign(exports, &host_api_names(true, false)),
            ["fuel_", "set_fuel_", "add_fuel_"]
        );
    }

    #[test]
    fn epoch_api_names_are_reserved_only_with_epoch() {
        let exports = [("epoch", 1), ("bump_epoch", 2)];
        assert_eq!(assign(exports, &[]), ["epoch", "bump_epoch"]);
        assert_eq!(
            assign(exports, &host_api_names(false, true)),
            ["epoch_", "bump_epoch_"]
        );
    }

    #[test]
    fn function_identifiers_are_reserved_only_with_func_names() {
        let exports = [("func1__x", 1), ("func__x", 2)];
        assert_eq!(assign(exports, &[]), ["func1__x", "func__x"]);
        assert_eq!(
            assign_beside_functions(exports, &[], true),
            ["export_func1__x", "func__x"]
        );
    }

    #[test]
    fn a_function_identifier_keeps_the_index_and_bounds_the_name() {
        assert_eq!(
            named_func_ident(3, "parseHeader").as_deref(),
            Some("func3__parse_header")
        );
        assert_eq!(named_func_ident(3, "type").as_deref(), Some("func3__type_"));
        assert_eq!(named_func_ident(3, "::<>"), None);
        assert_eq!(named_func_ident(3, ""), None);
        let long = "a".repeat(1000);
        let ident = named_func_ident(3, &long).expect("named");
        assert_eq!(ident.len(), "func3__".len() + MAX_FUNC_NAME_LEN);
    }

    #[test]
    fn assign_keeps_names_unique() {
        let got = assign([("a.b", 3), ("a_b", 4), ("type", 5), ("a_b", 6)], &[]);
        assert_eq!(got, ["a_b", "a_b_4", "type_", "a_b_6"]);
    }
}
