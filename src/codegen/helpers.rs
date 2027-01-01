use super::runtime::{source_lines, tpl_section};
use super::{Helper, WASM_MAX_PAGES, WASM_PAGE_SIZE, host_memory_methods};

/// The accessor pair `(mem(), mem_mut())` naming linear memory `mem`: memory 0
/// keeps the historic `mem`/`mem_mut` names (so index-0 code and WASI are
/// byte-for-byte unchanged), while memory `i > 0` uses `mem{i}`/`mem{i}_mut`.
pub(super) fn mem_accessor(mem: u32) -> (String, String) {
    if mem == 0 {
        ("mem".to_string(), "mem_mut".to_string())
    } else {
        (format!("mem{mem}"), format!("mem{mem}_mut"))
    }
}

/// The accessor pair `(table(), table_mut())` naming table `table`: table 0
/// keeps the historic `table`/`table_mut` names (so single-table output is
/// unchanged), while table `i > 0` uses `table{i}`/`table{i}_mut`.
pub(super) fn table_accessor(table: u32) -> (String, String) {
    if table == 0 {
        ("table".to_string(), "table_mut".to_string())
    } else {
        (format!("table{table}"), format!("table{table}_mut"))
    }
}

/// The instance method name of `helper` for linear memory `mem`: memory 0 keeps
/// the historic name (`r32`, `memory_grow`, …); memory `i > 0` appends `_m{i}`
/// so each memory owns a distinct set of helper methods (`r32_m1`, …).
pub(super) fn helper_method_name(helper: Helper, mem: u32) -> String {
    let base = helper_name(helper);
    if mem == 0 {
        base.to_string()
    } else {
        format!("{base}_m{mem}")
    }
}

pub(super) fn helper_name(helper: Helper) -> &'static str {
    match helper {
        // The scalar load/store helpers are the hottest methods in generated
        // code, so their names are terse: `r*` reads (loads), `w*` writes
        // (stores). The prefix cannot collide with locals (`l`), temporaries
        // (`v`), globals (`g`), or functions (`func`).
        Helper::LoadI32 => "r32",
        Helper::Load8U => "r8u",
        Helper::Load8S => "r8s",
        Helper::Load16U => "r16u",
        Helper::Load16S => "r16s",
        Helper::LoadI64 => "r64",
        Helper::LoadF32 => "rf32",
        Helper::LoadF64 => "rf64",
        Helper::Load8UI64 => "r8u64",
        Helper::Load8SI64 => "r8s64",
        Helper::Load16UI64 => "r16u64",
        Helper::Load16SI64 => "r16s64",
        Helper::Load32UI64 => "r32u64",
        Helper::Load32SI64 => "r32s64",
        Helper::StoreI32 => "w32",
        Helper::Store8 => "w8",
        Helper::Store16 => "w16",
        Helper::StoreI64 => "w64",
        Helper::StoreF32 => "wf32",
        Helper::StoreF64 => "wf64",
        Helper::Store8I64 => "w8_64",
        Helper::Store16I64 => "w16_64",
        Helper::Store32I64 => "w32_64",
        Helper::LoadV128 => "rv128",
        Helper::StoreV128 => "wv128",
        Helper::Load8Splat => "load8_splat",
        Helper::Load16Splat => "load16_splat",
        Helper::Load32Splat => "load32_splat",
        Helper::Load64Splat => "load64_splat",
        Helper::Load32Zero => "load32_zero",
        Helper::Load64Zero => "load64_zero",
        Helper::Load8x8S => "load8x8_s",
        Helper::Load8x8U => "load8x8_u",
        Helper::Load16x4S => "load16x4_s",
        Helper::Load16x4U => "load16x4_u",
        Helper::Load32x2S => "load32x2_s",
        Helper::Load32x2U => "load32x2_u",
        Helper::Load8Lane => "load8_lane",
        Helper::Load16Lane => "load16_lane",
        Helper::Load32Lane => "load32_lane",
        Helper::Load64Lane => "load64_lane",
        Helper::Store8Lane => "store8_lane",
        Helper::Store16Lane => "store16_lane",
        Helper::Store32Lane => "store32_lane",
        Helper::Store64Lane => "store64_lane",
        Helper::Grow => "memory_grow",
        Helper::MemoryFill => "memory_fill",
        Helper::MemoryCopy => "memory_copy",
        Helper::TableCopy => "table_copy",
        Helper::TableFill => "table_fill",
    }
}

/// All memory helpers, in a deterministic emission order.
pub(super) const HELPER_ORDER: [Helper; 50] = [
    Helper::LoadI32,
    Helper::Load8U,
    Helper::Load8S,
    Helper::Load16U,
    Helper::Load16S,
    Helper::LoadI64,
    Helper::LoadF32,
    Helper::LoadF64,
    Helper::Load8UI64,
    Helper::Load8SI64,
    Helper::Load16UI64,
    Helper::Load16SI64,
    Helper::Load32UI64,
    Helper::Load32SI64,
    Helper::StoreI32,
    Helper::Store8,
    Helper::Store16,
    Helper::StoreI64,
    Helper::StoreF32,
    Helper::StoreF64,
    Helper::Store8I64,
    Helper::Store16I64,
    Helper::Store32I64,
    Helper::LoadV128,
    Helper::StoreV128,
    Helper::Load8Splat,
    Helper::Load16Splat,
    Helper::Load32Splat,
    Helper::Load64Splat,
    Helper::Load32Zero,
    Helper::Load64Zero,
    Helper::Load8x8S,
    Helper::Load8x8U,
    Helper::Load16x4S,
    Helper::Load16x4U,
    Helper::Load32x2S,
    Helper::Load32x2U,
    Helper::Load8Lane,
    Helper::Load16Lane,
    Helper::Load32Lane,
    Helper::Load64Lane,
    Helper::Store8Lane,
    Helper::Store16Lane,
    Helper::Store32Lane,
    Helper::Store64Lane,
    Helper::Grow,
    Helper::MemoryFill,
    Helper::MemoryCopy,
    Helper::TableCopy,
    Helper::TableFill,
];

/// How a helper template's placeholders are rendered: the method name
/// (`@NAME`), the read and write accessors of the linear-memory bytes (`@R` /
/// `@W`), the address-space types (`@ADDR` / `@OFF` operand types and `@EA`, the
/// clamped effective-address expression, all selected by `memory64`), and
/// whether slice indexing drops its bounds check (`unsafe_memory`).
struct AccessCtx {
    name: String,
    read: String,
    write: String,
    unchecked: bool,
    /// `typed_traps`: an out-of-range access calls `trap_memory_oob` (a typed
    /// payload) instead of panicking on the slice index. Ignored when `unchecked`.
    typed: bool,
    memory64: bool,
}

impl AccessCtx {
    /// Render one template line. In unchecked mode every `@R[EXPR]` / `@W[EXPR]`
    /// slice access becomes a bounds-check-free `(*unsafe { ACCESSOR.get_unchecked[_mut](EXPR) })`.
    ///
    /// Wrapping the dereferenced `get_unchecked` result in parentheses reproduces
    /// the original indexing *place* expression, so the surrounding syntax — a
    /// leading `&`, a trailing `.try_into()`/`.copy_from_slice()`/`.fill()`, an `as`
    /// cast, or an assignment `=` — continues to type-check unchanged.
    /// `get_unchecked` accepts both a range (yielding `&[u8]`) and a single index
    /// (`&u8`), so one rewrite covers scalar, v128, lane and `memory.fill` helpers.
    fn render(&self, line: &str) -> String {
        let (addr, off, ea) = if self.memory64 {
            (
                "i64",
                "u64",
                "(addr as u64).saturating_add(offset).min(isize::MAX as u64) as usize",
            )
        } else {
            (
                "i32",
                "u32",
                // Clamped like a 64-bit one: on a 32-bit host a sum near `usize::MAX`
                // would overflow `a + N` before the bounds check.
                "(addr as u32 as u64 + offset as u64).min(isize::MAX as u64) as usize",
            )
        };
        let line = line
            .replace("@NAME", &self.name)
            .replace("@ADDR", addr)
            .replace("@OFF", off)
            .replace("@EA", ea);
        let line = if self.unchecked {
            let line = rewrite_index(&line, "@W", &self.write, "get_unchecked_mut", true);
            rewrite_index(&line, "@R", &self.read, "get_unchecked", true)
        } else if self.typed {
            let line = rewrite_index(&line, "@W", &self.write, "get_mut", false);
            rewrite_index(&line, "@R", &self.read, "get", false)
        } else {
            line
        };
        line.replace("@W", &self.write).replace("@R", &self.read)
    }

    fn render_all(&self, lines: Vec<String>) -> Vec<String> {
        lines.iter().map(|line| self.render(line)).collect()
    }
}

/// The source lines of one memory helper method for linear memory `mem`
/// (bounds-checked via indexing, so an out-of-range access panics — mirroring a
/// wasm trap).
///
/// The method is built from a placeholder template (see [`base_helper_lines`]),
/// widened for a 64-bit memory and made unchecked for `unsafe_memory` before the
/// placeholders are rendered with [`AccessCtx`]. Memory 0 keeps the historic
/// method name and `self.mem()`/`self.mem_mut()` accessors; memory `i > 0`
/// appends `_m{i}` to the name and uses `self.mem{i}()`/`self.mem{i}_mut()`, so
/// each memory owns an independent helper set.
pub(super) fn helper_lines(
    helper: Helper,
    mem: u32,
    max_pages: Option<u64>,
    host_max: bool,
    unsafe_memory: bool,
    typed_traps: bool,
    memory64: bool,
) -> Vec<String> {
    let base = base_helper_lines(helper, mem, max_pages, host_max);
    // Order matters: widening replaces the grow/fill/copy templates (scalar
    // accesses are widened later by `AccessCtx::render`), and the unchecked form
    // is derived from the (possibly widened) template.
    let base = if memory64 {
        widen_helper_lines(helper, mem, max_pages, host_max, base)
    } else {
        base
    };
    // `unsafe_memory` never covers table storage, so a table helper is still
    // checked (and typed) under it.
    let table_helper = matches!(helper, Helper::TableCopy | Helper::TableFill);
    let base = if unsafe_memory && !table_helper {
        unchecked_helper_lines(helper, base, memory64)
    } else if typed_traps {
        typed_helper_lines(helper, base)
    } else {
        base
    };
    let (get, get_mut) = mem_accessor(mem);
    AccessCtx {
        name: helper_method_name(helper, mem),
        read: format!("self.{get}()"),
        write: format!("self.{get_mut}()"),
        unchecked: unsafe_memory,
        typed: typed_traps,
        memory64,
    }
    .render_all(base)
}

/// The index conversion of an unchecked `memory_copy` parameter: its 32-bit
/// operands are `u32` parameters, a 64-bit memory's are `i64`.
fn copy_index(name: &str, memory64: bool) -> String {
    if memory64 {
        index_expr64(name)
    } else {
        format!("{name} as usize")
    }
}

/// Adapt a helper template for the opt-in `unsafe_memory` mode: the method is
/// marked `#[inline(always)]` (its slice accesses are made bounds-check-free
/// when [`AccessCtx::render`] runs with `unchecked`).
///
/// `memory.copy` uses `copy_within` (no `[..]` access to rewrite), so it is
/// swapped for an explicit `ptr::copy` (memmove, overlap-safe). `memory.grow`
/// and the `table_*` helpers touch no linear-memory slice, so they are returned
/// unchanged. An out-of-bounds access under this mode is undefined behaviour.
fn unchecked_helper_lines(helper: Helper, base: Vec<String>, memory64: bool) -> Vec<String> {
    match helper {
        // `copy_within` is bounds-checked and has no `@R[..]` to rewrite;
        // replace the whole body with an explicit memmove over raw pointers.
        Helper::MemoryCopy => vec![
            "#[inline(always)]".to_string(),
            if memory64 {
                "fn @NAME(&mut self, dest: i64, src: i64, len: i64) {".to_string()
            } else {
                "fn @NAME(&mut self, dest: u32, src: u32, len: u32) {".to_string()
            },
            format!("    let s = {};", copy_index("src", memory64)),
            format!("    let d = {};", copy_index("dest", memory64)),
            format!("    let n = {};", copy_index("len", memory64)),
            "    let p = @W.as_mut_ptr();".to_string(),
            "    // SAFETY: unsafe_memory opt-in; the range is assumed in-bounds. \
             `ptr::copy` is memmove, so overlapping source and destination copy \
             correctly."
                .to_string(),
            "    unsafe { core::ptr::copy(p.add(s), p.add(d), n); }".to_string(),
            "}".to_string(),
        ],
        // These touch no linear-memory slice, so there is nothing to make
        // unchecked: emit the safe template verbatim.
        Helper::Grow | Helper::TableCopy | Helper::TableFill => base,
        _ => {
            let mut out = Vec::with_capacity(base.len() + 1);
            out.push("#[inline(always)]".to_string());
            out.extend(base);
            out
        }
    }
}

/// Adapt a helper template for `typed_traps`: the slice accesses become checked
/// `get`s (see [`AccessCtx::render`]), and the helpers that bypass `@R[..]`/`@W[..]`
/// get an explicit range check. `memory.grow` touches no slice and is unchanged.
#[expect(
    clippy::expect_used,
    reason = "the index shape is fixed by the embedded mem_helpers.tpl, which tests cover"
)]
fn typed_helper_lines(helper: Helper, base: Vec<String>) -> Vec<String> {
    match helper {
        Helper::MemoryCopy => typed_copy_within(base, "trap_memory_oob"),
        Helper::TableCopy => typed_copy_within(base, "trap_table_oob"),
        Helper::TableFill => base
            .into_iter()
            .map(|line| match line.strip_prefix("    self.table_mut()[") {
                Some(rest) => {
                    let (range, tail) = rest.split_once(']').expect("an index closes on its line");
                    format!(
                        "    {}{tail}",
                        checked_place(
                            &format!("self.table_mut().get_mut({range})"),
                            "trap_table_oob"
                        )
                    )
                }
                None => line,
            })
            .collect(),
        _ => base,
    }
}

/// [`index_expr64`] for the unsigned `i32` operand `code` of a range: on a 32-bit
/// host the sum of two such operands overflows `usize` unless each is clamped.
/// On a 64-bit host the clamp compiles away.
pub(super) fn index_expr32(code: &str) -> String {
    format!("(({code}) as u32 as u64).min(isize::MAX as u64) as usize")
}

/// The Rust expression converting the wasm `i64` operand `code` of a 64-bit
/// memory to a `usize` index, clamped to `isize::MAX`: no linear memory is that
/// large, so the clamped index is always out of bounds (a trap), and small
/// offsets added to it by a helper cannot wrap around into a valid index.
pub(super) fn index_expr64(code: &str) -> String {
    format!("(({code}) as u64).min(isize::MAX as u64) as usize")
}

/// Widen a placeholder helper template to a 64-bit memory (memory64 proposal):
/// `memory.grow`/`fill`/`copy` take `i64` operands. Scalar load/store templates
/// need no rewrite — their `@ADDR`/`@OFF`/`@EA` placeholders resolve to `i64`/`u64`
/// and an effective address clamped like [`index_expr64`] (so an address whose sum
/// with the offset overflows `u64` still traps) in [`AccessCtx::render`].
fn widen_helper_lines(
    helper: Helper,
    mem: u32,
    max_pages: Option<u64>,
    host_max: bool,
    base: Vec<String>,
) -> Vec<String> {
    let owned = |lines: &[&str]| lines.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    match helper {
        Helper::Grow => {
            let mut lines = vec![
                "fn @NAME(&mut self, delta: i64) -> i64 {".to_string(),
                format!("    let old_pages = (@R.len() / {WASM_PAGE_SIZE}) as u64;"),
                "    let Some(new_pages) = old_pages.checked_add(delta as u64) else {".to_string(),
                "        return -1;".to_string(),
                "    };".to_string(),
            ];
            // The declared maximum, when any, bounds growth before the (possibly
            // huge) allocation is attempted.
            // An imported memory is bounded by its exporter's maximum, which the host reports.
            if host_max {
                lines.push(format!(
                    "    if self.imports.{}().is_some_and(|max| new_pages > max) {{",
                    host_memory_methods(mem).2
                ));
                lines.push("        return -1;".to_string());
                lines.push("    }".to_string());
            } else if let Some(max) = max_pages {
                lines.push(format!("    if new_pages > {max} {{"));
                lines.push("        return -1;".to_string());
                lines.push("    }".to_string());
            }
            lines.extend([
                format!("    let Some(new_len) = new_pages.checked_mul({WASM_PAGE_SIZE}) else {{"),
                "        return -1;".to_string(),
                "    };".to_string(),
                "    let Ok(new_len) = usize::try_from(new_len) else {".to_string(),
                "        return -1;".to_string(),
                "    };".to_string(),
                // A failed allocation reports -1 (as the spec allows) instead of
                // aborting the process.
                "    let extra = new_len - @R.len();".to_string(),
                "    if @W.try_reserve_exact(extra).is_err() {".to_string(),
                "        return -1;".to_string(),
                "    }".to_string(),
                "    @W.resize(new_len, 0);".to_string(),
                "    old_pages as i64".to_string(),
                "}".to_string(),
            ]);
            lines
        }
        Helper::MemoryFill => owned(&[
            "fn @NAME(&mut self, dest: i64, val: i32, len: i64) {",
            "    let d = (dest as u64).min(isize::MAX as u64) as usize;",
            "    let n = (len as u64).min(isize::MAX as u64) as usize;",
            "    @W[d..d + n].fill(val as u8);",
            "}",
        ]),
        Helper::MemoryCopy => owned(&[
            "fn @NAME(&mut self, dest: i64, src: i64, len: i64) {",
            "    let s = (src as u64).min(isize::MAX as u64) as usize;",
            "    let d = (dest as u64).min(isize::MAX as u64) as usize;",
            "    let n = (len as u64).min(isize::MAX as u64) as usize;",
            "    @W.copy_within(s..s + n, d);",
            "}",
        ]),
        Helper::TableCopy | Helper::TableFill => base,
        _ => base,
    }
}

/// Replace each `{placeholder}[EXPR]` in `line` with a parenthesised place
/// expression over `ACCESSOR.METHOD(EXPR)`: `(*unsafe { .. })` when `unchecked`,
/// else `(*.. .unwrap_or_else(|| trap_memory_oob()))` (the `typed_traps` form,
/// whose `get`/`get_mut` returns an `Option`). A helper-template index never
/// contains `[`/`]`, so the matching `]` is simply the next one.
#[expect(
    clippy::expect_used,
    reason = "a helper-template index is always closed on its line (see the doc above)"
)]
pub(super) fn rewrite_index(
    line: &str,
    placeholder: &str,
    accessor: &str,
    method: &str,
    unchecked: bool,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let open = format!("{placeholder}[");
    while let Some(pos) = rest.find(&open) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + open.len()..];
        let close = after
            .find(']')
            .expect("a memory-helper index is always closed on the same line");
        let expr = &after[..close];
        out.push_str(&if unchecked {
            format!("(*unsafe {{ {accessor}.{method}({expr}) }})")
        } else {
            checked_place(&format!("{accessor}.{method}({expr})"), "trap_memory_oob")
        });
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The place expression of an `Option`-returning `get`/`get_mut` call that raises
/// the typed trap `trap_fn` when out of range (`typed_traps`).
pub(super) fn checked_place(call: &str, trap_fn: &str) -> String {
    format!("(*{call}.unwrap_or_else(|| {trap_fn}()))")
}

/// Under `typed_traps`, make a `copy_within` in a bulk helper template an explicit
/// range check calling `trap_fn` first (the slice method's own panic carries no
/// typed payload); other lines pass through. Handles both operand shapes the
/// templates use (`s..s + n`).
fn typed_copy_within(lines: Vec<String>, trap_fn: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len() + 3);
    for line in lines {
        let parsed = line.trim().strip_suffix(");").and_then(|l| {
            let (acc, args) = l.split_once(".copy_within(")?;
            let (range, dest) = args.rsplit_once(", ")?;
            Some((acc.to_string(), range.to_string(), dest.to_string()))
        });
        let Some((acc, range, dest)) = parsed else {
            out.push(line);
            continue;
        };
        out.push(format!("    let r = {range};"));
        out.push(format!(
            "    if r.end > {acc}.len() || {dest}.checked_add(r.end - r.start).map_or(true, |e| e > {acc}.len()) {{"
        ));
        out.push(format!("        {trap_fn}();"));
        out.push("    }".to_string());
        out.push(format!("    {acc}.copy_within(r, {dest});"));
    }
    out
}

/// The lines of one memory helper method for a `shared` module (single defined
/// memory 0 backed by a `SharedMemory`). A slice of the shared bytes is bound
/// once right after the signature (`SharedMemory::bytes`, no lock) and both
/// placeholder accessors render as it. The method name and signature are
/// unchanged (`fn r32(&self, ...)`, …); a store helper keeps its `&mut self`.
/// `memory.grow` is replaced by a call that raises the shared length instead of
/// resizing; `table_*` helpers touch no memory, so they are emitted verbatim.
pub(super) fn shared_helper_lines(helper: Helper) -> Vec<String> {
    // A shared memory the module defines is bounded by its reservation
    // (`SharedMemory::with_max`, enforced in `SharedMemory::grow`); an imported
    // shared memory relies on the reservation the host made. Either way the
    // template's per-memory bound is not used here.
    let base = base_helper_lines(helper, 0, None, false);
    let ctx = AccessCtx {
        name: helper_name(helper).to_string(),
        read: "__m".to_string(),
        write: "__m".to_string(),
        unchecked: false,
        typed: false,
        memory64: false,
    };
    if matches!(helper, Helper::TableCopy | Helper::TableFill) {
        return ctx.render_all(base);
    }
    // The length is shared state raised atomically, bounded by the reservation.
    if helper == Helper::Grow {
        return vec![
            ctx.render("fn @NAME(&mut self, delta: i32) -> i32 {"),
            "    self.memory.grow(delta as u32)".to_string(),
            "}".to_string(),
        ];
    }
    // Stores index through `IndexMut`, which needs a `mut` binding (the view is a
    // `Copy` raw-pointer struct, not a `&mut [u8]`).
    let binding = if base.first().is_some_and(|sig| sig.contains("&mut self")) {
        "    let mut __m = self.memory.bytes();"
    } else {
        "    let __m = self.memory.bytes();"
    };
    let mut out = Vec::with_capacity(base.len() + 1);
    for (i, line) in base.iter().enumerate() {
        // The signature line is first; the slice is bound immediately after it,
        // before any memory access.
        out.push(ctx.render(line));
        if i == 0 {
            out.push(binding.to_string());
        }
    }
    out
}

/// The placeholder template lines of one memory helper method: `@NAME` is the
/// method name, `@R` / `@W` the read / write accessors of the memory bytes, and
/// `@ADDR` / `@OFF` / `@EA` the address operand types and effective address.
#[expect(
    clippy::expect_used,
    reason = "every memory helper but `Grow` has a section in mem_helpers.tpl, which tests cover"
)]
fn base_helper_lines(
    helper: Helper,
    mem: u32,
    max_pages: Option<u64>,
    host_max: bool,
) -> Vec<String> {
    match helper {
        // `delta` is an unsigned page count. Growth past the memory's own bound,
        // `min(declared maximum, wasm32 limit of 65536 pages = 4 GiB)`, fails
        // before anything is resized, returning -1 as the wasm spec requires.
        Helper::Grow => vec![
            "fn @NAME(&mut self, delta: i32) -> i32 {".to_string(),
            format!("    let old_pages = (@R.len() / {WASM_PAGE_SIZE}) as u64;"),
            "    let new_pages = old_pages + (delta as u32 as u64);".to_string(),
            if host_max {
                format!(
                    "    if new_pages > self.imports.{}().map_or({WASM_MAX_PAGES}, |m| m.min({WASM_MAX_PAGES})) {{",
                    host_memory_methods(mem).2
                )
            } else {
                format!(
                    "    if new_pages > {} {{",
                    max_pages.map_or(WASM_MAX_PAGES, |m| m.min(WASM_MAX_PAGES))
                )
            },
            "        return -1;".to_string(),
            "    }".to_string(),
            // `new_pages * 65536` can reach 2^32, which wraps a 32-bit `usize`; a
            // length the host cannot index reports -1. A failed allocation also
            // reports -1 (as the spec allows) instead of aborting the process; an
            // overcommitting allocator can still accept the reservation.
            format!("    let Ok(new_len) = usize::try_from(new_pages * {WASM_PAGE_SIZE}) else {{"),
            "        return -1;".to_string(),
            "    };".to_string(),
            "    let extra = new_len - @R.len();".to_string(),
            "    if @W.try_reserve_exact(extra).is_err() {".to_string(),
            "        return -1;".to_string(),
            "    }".to_string(),
            "    @W.resize(new_len, 0);".to_string(),
            "    old_pages as i32".to_string(),
            "}".to_string(),
        ],
        _ => source_lines(
            mem_helper_template(helper_name(helper))
                .expect("every memory helper but `Grow` has a section in mem_helpers.tpl"),
        ),
    }
}

/// The template of the memory helper method `name`: the section that starts at
/// its `//# name` line and runs to the next blank line (see `mem_helpers.tpl`).
fn mem_helper_template(name: &str) -> Option<&'static str> {
    tpl_section(
        include_str!("rt_src/mem_helpers.tpl"),
        &format!("//# {name}\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_helper_but_grow_has_exactly_one_template_section() {
        let sections = include_str!("rt_src/mem_helpers.tpl")
            .lines()
            .filter(|l| l.starts_with("//# "))
            .count();
        assert_eq!(sections, HELPER_ORDER.len() - 1);
        for helper in HELPER_ORDER.into_iter().filter(|h| *h != Helper::Grow) {
            let lines = base_helper_lines(helper, 0, None, false);
            assert!(
                lines
                    .first()
                    .is_some_and(|l| l.starts_with("fn @NAME(") && l.ends_with('{')),
                "{}",
                helper_name(helper)
            );
            assert_eq!(lines.last().map(String::as_str), Some("}"));
        }
    }

    #[test]
    fn rendered_helpers_never_leak_a_placeholder() {
        for helper in HELPER_ORDER {
            let mut rendered = shared_helper_lines(helper);
            for mem in [0, 1] {
                for unsafe_memory in [false, true] {
                    for memory64 in [false, true] {
                        rendered.extend(helper_lines(
                            helper,
                            mem,
                            Some(5),
                            false,
                            unsafe_memory,
                            false,
                            memory64,
                        ));
                    }
                }
            }
            for line in rendered {
                assert!(!line.contains('@'), "{}: {line}", helper_name(helper));
            }
        }
    }

    #[test]
    fn address_templates_use_placeholders_not_32bit_literals() {
        for helper in HELPER_ORDER {
            for line in base_helper_lines(helper, 0, Some(5), false) {
                assert!(
                    !line.contains("addr: i32") && !line.contains("offset: u32"),
                    "{}: {line}",
                    helper_name(helper)
                );
                assert!(
                    !line.contains("addr as u32"),
                    "{}: {line}",
                    helper_name(helper)
                );
            }
        }
    }

    #[test]
    fn a_host_bounded_grow_asks_its_own_memory_for_the_maximum() {
        for (mem, method) in [(0, "memory_max_pages"), (2, "memory2_max_pages")] {
            for memory64 in [false, true] {
                let lines = helper_lines(Helper::Grow, mem, None, true, false, false, memory64);
                let src = lines.join("\n");
                assert!(src.contains(&format!("self.imports.{method}()")), "{src}");
            }
        }
    }

    #[test]
    fn memory64_widens_every_address_operand() {
        let widened = ["Grow", "MemoryFill", "MemoryCopy", "TableCopy", "TableFill"];
        for helper in HELPER_ORDER {
            let narrow = helper_lines(helper, 0, None, false, false, false, false).join("\n");
            let wide = helper_lines(helper, 0, None, false, false, false, true).join("\n");
            if narrow.contains("addr: i32") {
                assert!(
                    wide.contains("addr: i64, offset: u64"),
                    "{}",
                    helper_name(helper)
                );
                assert!(
                    wide.contains("saturating_add(offset)"),
                    "{}",
                    helper_name(helper)
                );
                assert!(!wide.contains("addr: i32") && !wide.contains("addr as u32"));
            } else {
                assert!(
                    !wide.contains("addr:") || widened.contains(&helper_name(helper)),
                    "{}",
                    helper_name(helper)
                );
            }
        }
    }
}
