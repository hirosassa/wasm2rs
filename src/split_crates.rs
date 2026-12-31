//! `--split-crates=N`: the functions of a `--cgu` output in `N` crates, so that no `rustc`
//! process holds the front end (parse, type check, MIR, borrow check) of the whole module.
//!
//! A module of 2 M lines needs 8 GB of front end in one crate; the functions are free functions
//! generic over the host (`fn funcN<H: Imports>(__inst: &mut Instance<H>, ..)`), so a crate
//! that holds a quarter of them needs about a quarter of it, and the crate that finally
//! instantiates them only decodes their MIR. The call graph is not acyclic, so the crates
//! cannot call each other. They go through a trait instead:
//!
//! - `wasm2rs_core`: the `Imports` trait, `Instance` with its fields and memory/table helpers,
//!   and `trait Funcs<H>` with one associated function per function of the module and per
//!   `call_ref_tN` dispatcher, per step function of continuations and per method of `ROUTED`.
//! - `wasm2rs_part{k}`: a share of the functions, each with one more parameter
//!   `F: Funcs<H>`; a call to another function is `F::funcN(__inst, ..)`.
//! - `wasm2rs_top`: `struct Top` implementing `Funcs<H>` (it names the part of each function and
//!   holds the dispatchers), `trait Api` for the methods of `Instance` that need them (`new`, the
//!   exports, `funcN`, `cont_step`) and whatever followed the functions (the glue of a
//!   component). It is the crate the program is built from: append `fn main` to it, or depend on
//!   it.
//!
//! Every call is static: `F` is `Top`, so LLVM sees direct calls once the top crate
//! instantiates the generic code. The methods that moved to `Api` need `use Api;` where they are
//! called. Only the text of a `--cgu` output of a stateful module is understood; anything else
//! is an error.

use crate::TranspileError;
use crate::codegen::{Header, is_ident_byte, matching_paren, split_top_level};

/// One crate of the split output, in build order (the core, the parts, the top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateSource {
    /// The crate name, which is also the name `extern crate` and `--extern` use.
    pub name: String,
    /// Its `lib.rs`.
    pub source: String,
    /// The crates it needs (`--extern`): none for the core, the core for a part, all the others
    /// for the top.
    pub deps: Vec<String>,
}

/// The lines of functions a part puts in one `mod` (a target: a function is never cut, and
/// the `mod`s are private, re-exported by `pub use`). The top crate instantiates the generic
/// functions of a part, and `rustc` gives the instances of one `mod` of another crate one codegen
/// unit: a part in one `mod` is one huge unit, and the unit count of the top crate would not
/// matter (#520). The CLI's `build.sh` builds the top crate with `-C codegen-units=64`, tuned
/// with this size: retune them together.
const LINES_PER_CGU: usize = 25_000;

/// The name of the first crate (`wasm2rs_core`), the one every other crate depends on.
pub const CORE_CRATE: &str = "wasm2rs_core";
/// The name of the last crate (`wasm2rs_top`), which depends on all the others.
pub const TOP_CRATE: &str = "wasm2rs_top";

fn fail(what: impl std::fmt::Display) -> TranspileError {
    TranspileError::Internal(format!("--split-crates: {what}"))
}

/// What `Instance` is generic over: the host (`<H: Imports>`) or nothing.
struct Generics {
    /// `H: Imports,` or empty: the declaration, with a trailing comma for a list that goes on.
    decl: &'static str,
    /// `<H>` or empty: the arguments of `Instance`, `Funcs` and `Api`.
    args: &'static str,
    /// `<H: Imports>` or empty.
    full: &'static str,
}

const HOST: Generics = Generics {
    decl: "H: Imports, ",
    args: "<H>",
    full: "<H: Imports>",
};
/// A host of a module that spawns threads: each thread gets a clone of it.
const THREAD_HOST: Generics = Generics {
    decl: "H: Imports + Clone + Send + 'static, ",
    args: "<H>",
    full: "<H: Imports + Clone + Send + 'static>",
};
const NO_HOST: Generics = Generics {
    decl: "",
    args: "",
    full: "",
};

/// A method of `Funcs` that is not a function (`call_ref_tN` or one of `ROUTED`): its name, parameters after `&mut self`, what follows them, the item.
type Dispatcher<'a> = (&'a str, &'a str, &'a str, &'a Item<'a>);

/// A function of the module: its `fn` line parsed, and its text.
struct Func<'a> {
    name: &'a str,
    /// `l0: i32, mut l1: i32`
    params: &'a str,
    /// ` -> i32` or empty
    ret: &'a str,
    /// The attribute lines above the `fn` (the cold ones of `--hot-funcs` among them).
    attrs: &'a [&'a str],
    lines: &'a [&'a str],
}

/// An item of `impl Instance`: attributes and the `fn`.
struct Item<'a> {
    name: &'a str,
    lines: &'a [&'a str],
}

/// Split `source`, the output of a transpilation with `cgu > 0` (a single file, or a component
/// with its glue), into the crates described in the module documentation.
///
/// `parts` is the number of `wasm2rs_part{k}` crates, at least 1. The functions are dealt out by
/// estimated cost (`assign_parts`), so that the few huge ones do not end up in one part (#582),
/// and a part keeps their order in the module.
///
/// A module without state is returned as it is, as the one crate `wasm2rs_top`.
///
/// Build the last crate with `-C codegen-units=64` (the parts are written as `mod`s of about
/// 25 000 lines, which are its codegen units): at the default 16 its peak memory is higher than
/// with one `mod` per part (#520).
///
/// # Errors
/// `TranspileError::Internal` when `source` is not a `--cgu` output of a stateful module in one
/// file.
pub fn split_crates(source: &str, parts: usize) -> Result<Vec<CrateSource>, TranspileError> {
    if parts == 0 {
        return Err(fail("the number of crates is 0"));
    }
    let lines = split_lines(source)?;
    let find = |from: usize, pred: &dyn Fn(&str) -> bool| {
        lines
            .iter()
            .enumerate()
            .skip(from)
            .find_map(|(i, l)| pred(l).then_some(i))
    };
    // a module without state has free functions already, which `rustc` does not hold against
    // each other: one crate, the text as it is
    let Some(inst) = find(0, &|l| l.starts_with("pub struct Instance")) else {
        return Ok(vec![CrateSource {
            name: TOP_CRATE.into(),
            source: source.into(),
            deps: Vec::new(),
        }]);
    };
    let generics = [&HOST, &THREAD_HOST]
        .into_iter()
        .find(|g| lines.get(inst).is_some_and(|l| l.contains(g.full)))
        .or_else(|| {
            lines
                .get(inst)
                .is_some_and(|l| l.starts_with("pub struct Instance {"))
                .then_some(&NO_HOST)
        })
        .ok_or_else(|| fail("`Instance` has generics this does not know"))?;
    let hdr_end = if inst > 0 && lines.get(inst - 1).is_some_and(|l| l.starts_with("#[")) {
        inst - 1
    } else {
        inst
    };
    let impl_line = find(inst, &|l| {
        l.starts_with("impl") && l.ends_with("Instance<H> {") || l == "impl Instance {"
    })
    .ok_or_else(|| fail("no `impl Instance`"))?;
    let impl_end = find(impl_line, &|l| l == "}").ok_or_else(|| fail("`impl Instance` ends"))?;
    // a module without functions has no `mod cgu_0`: the rest of the text is the tail
    let (first_cgu, mut tail_start) = match find(impl_end, &|l| l.starts_with("mod cgu_0 {")) {
        Some(first) => {
            let uses = find(first, &|l| l.starts_with("use cgu_0::*;"))
                .ok_or_else(|| fail("no `use cgu_0::*;`"))?;
            (first, uses)
        }
        None => (impl_end + 1, impl_end + 1),
    };
    tail_start -= attrs_at_end(lines.get(first_cgu..tail_start).unwrap_or_default()).len();
    let slice = |a: usize, b: usize| lines.get(a..b).unwrap_or_default();
    let is_attr = |i: usize| lines.get(i).is_some_and(|l| l.starts_with("#["));
    if !is_attr(impl_line.saturating_sub(1)) {
        return Err(fail("`impl Instance` has no attribute line above it"));
    }
    if first_cgu > impl_end + 1 && !is_attr(first_cgu - 1) {
        return Err(fail("`mod cgu_0` has no attribute line above it"));
    }
    let impl_attr = slice(impl_line.saturating_sub(1), impl_line);
    let items = impl_items(slice(impl_line + 1, impl_end))?;
    let funcs = functions(slice(first_cgu, tail_start), generics)?;

    // `new`, the methods of `Funcs` (the parts call them through it, even a `cont_step` that has
    // no body to step) and what calls a function go to the top crate, and so does what calls one
    // of those
    let mut in_top: Vec<bool> = items
        .iter()
        .map(|item| {
            item.name == "new"
                || is_in_funcs(item.name)
                || item.lines.iter().any(|l| calls_function(l))
        })
        .collect();
    // the methods each item calls on `self`, or on the sibling instance `t` of a new thread,
    // found once
    let callees: Vec<Vec<&str>> = items
        .iter()
        .map(|item| {
            let mut names = Vec::new();
            for l in item.lines {
                for recv in ["self.", "t."] {
                    for (at, _) in l.match_indices(recv) {
                        let before = l.get(..at).unwrap_or_default();
                        if before.bytes().last().is_some_and(is_ident_byte) {
                            continue;
                        }
                        let rest = l.get(at + recv.len()..).unwrap_or_default();
                        let len = rest.bytes().take_while(|&b| is_ident_byte(b)).count();
                        if rest.get(len..).is_some_and(|r| r.starts_with('(')) {
                            names.push(rest.get(..len).unwrap_or_default());
                        }
                    }
                }
            }
            names
        })
        .collect();
    loop {
        let top_names: std::collections::HashSet<&str> = items
            .iter()
            .zip(&in_top)
            .filter(|(_, top)| **top)
            .map(|(item, _)| item.name)
            .collect();
        let mut moved = false;
        for (flag, names) in in_top.iter_mut().zip(&callees) {
            if !*flag && names.iter().any(|n| top_names.contains(n)) {
                *flag = true;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    let mut top_items: Vec<&Item> = Vec::new();
    let mut core_items: Vec<&Item> = Vec::new();
    for (item, top) in items.iter().zip(&in_top) {
        if *top {
            top_items.push(item);
        } else {
            core_items.push(item);
        }
    }

    let mut dispatchers: Vec<Dispatcher> = Vec::new();
    for item in top_items.iter().filter(|i| is_in_funcs(i.name)) {
        let fn_line = item
            .lines
            .iter()
            .find(|l| l.contains("fn "))
            .ok_or_else(|| fail("a method of `Funcs` without a `fn` line"))?;
        let h = Header::parse(fn_line.trim_start())
            .ok_or_else(|| fail(format!("cannot read the signature `{fn_line}`")))?;
        dispatchers.push((h.name, h.params, h.after, item));
    }

    // each part gets about the same estimated cost, not the same number of lines (#582): a few
    // huge functions are most of the `rustc` time and memory of a module
    let sizes: Vec<usize> = funcs.iter().map(|f| f.lines.len()).collect();
    let part_of = assign_parts(&sizes, parts);
    // the functions of a part keep their order in the module
    let mut runs: Vec<Vec<&Func>> = vec![Vec::new(); parts];
    for (f, &k) in funcs.iter().zip(&part_of) {
        runs.get_mut(k)
            .ok_or_else(|| fail("a function was given a part that does not exist"))?
            .push(f);
    }

    // the core, the parts and the top crate are independent texts: one thread for each of the
    // core and the top, and the parts on the workers of `render_parts`
    let core_text = CoreText {
        header: slice(0, hdr_end),
        inst_struct: slice(hdr_end, impl_line.saturating_sub(1)),
        impl_attr,
        items: &core_items,
        externs: slice(impl_end + 1, first_cgu.saturating_sub(1)),
        funcs: &funcs,
        dispatchers: &dispatchers,
    };
    let (core, part_texts, top) = std::thread::scope(|scope| {
        let core = scope.spawn(|| render_core(&core_text, generics));
        let top = scope.spawn(|| {
            render_top(
                &funcs,
                &part_of,
                &dispatchers,
                &top_items,
                slice(tail_start, lines.len()),
                generics,
                parts,
            )
        });
        let part_texts = render_parts(&runs, generics);
        (core.join(), part_texts, top.join())
    });
    let panicked = || fail("a render thread panicked");
    let core = core.map_err(|_| panicked())?;
    let part_texts = part_texts?;
    let top = top.map_err(|_| panicked())??;

    let mut out = Vec::with_capacity(parts + 2);
    out.push(CrateSource {
        name: CORE_CRATE.into(),
        deps: Vec::new(),
        source: core,
    });
    for (k, source) in part_texts.into_iter().enumerate() {
        out.push(CrateSource {
            name: part_crate(k),
            deps: vec![CORE_CRATE.to_string()],
            source,
        });
    }
    let deps = out.iter().map(|c| c.name.clone()).collect();
    out.push(CrateSource {
        name: TOP_CRATE.into(),
        deps,
        source: top,
    });
    Ok(out)
}

/// `source.split('\n')` collected, with the scan spread over the cores: the source is cut at
/// newlines into one piece per worker, and the pieces' lines are joined in order.
fn split_lines(source: &str) -> Result<Vec<&str>, TranspileError> {
    split_lines_in(source, 1 << 20)
}

/// [`split_lines`] with pieces of at least `min_piece` bytes.
fn split_lines_in(source: &str, min_piece: usize) -> Result<Vec<&str>, TranspileError> {
    let jobs = cores().min(source.len() / min_piece.max(1));
    if jobs <= 1 {
        return Ok(source.split('\n').collect());
    }
    // each cut is just after a newline, so a piece holds whole lines and the empty line the
    // last one ends with is the first of the next piece
    let mut pieces: Vec<&str> = Vec::with_capacity(jobs);
    let mut rest = source;
    for k in 1..jobs {
        let want = source.len() / jobs * k;
        let from = want.saturating_sub(source.len() - rest.len());
        let cut = rest
            .get(from..)
            .and_then(|r| r.find('\n'))
            .map_or(rest.len(), |at| from + at + 1);
        let (piece, tail) = rest.split_at(cut);
        pieces.push(piece);
        rest = tail;
    }
    pieces.push(rest);
    let split: Vec<Vec<&str>> = map_on_threads(pieces, |p| {
        p.split_inclusive('\n')
            .map(|l| l.strip_suffix('\n').unwrap_or(l))
            .collect()
    })
    .into_iter()
    .map(|w| w.map_err(|_| fail("a line-splitting thread panicked")))
    .collect::<Result<_, _>>()?;
    let mut lines = Vec::with_capacity(split.iter().map(Vec::len).sum::<usize>() + 1);
    lines.extend(split.into_iter().flatten());
    // `split('\n')` ends with the (possibly empty) text after the last newline
    if source.ends_with('\n') {
        lines.push("");
    }
    Ok(lines)
}

/// The text of each part crate. The parts do not depend on each other, so they are rendered on
/// up to one thread per core.
fn render_parts(runs: &[Vec<&Func>], g: &Generics) -> Result<Vec<String>, TranspileError> {
    let jobs = cores().min(runs.len());
    if jobs <= 1 {
        return runs.iter().map(|run| render_part(run, g)).collect();
    }
    // the parts differ in cost, so each worker takes the next unrendered one
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, Result<String, TranspileError>)> = Vec::with_capacity(runs.len());
    for mine in map_on_threads(0..jobs, |_| {
        let mut mine = Vec::new();
        loop {
            let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(run) = runs.get(k) else { break };
            mine.push((k, render_part(run, g)));
        }
        mine
    }) {
        match mine {
            Ok(mine) => done.extend(mine),
            Err(_) => done.push((usize::MAX, Err(fail("a part worker panicked")))),
        }
    }
    done.sort_by_key(|(k, _)| *k);
    done.into_iter().map(|(_, text)| text).collect()
}

/// The number of threads worth running at once.
fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// `f` of each item, each on its own scoped thread, in the order of `items`.
fn map_on_threads<T: Send, R: Send>(
    items: impl IntoIterator<Item = T>,
    f: impl Fn(T) -> R + Sync,
) -> Vec<std::thread::Result<R>> {
    let f = &f;
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .into_iter()
            .map(|item| scope.spawn(move || f(item)))
            .collect();
        workers.into_iter().map(|w| w.join()).collect()
    })
}

/// One part crate: the header, then `mod cgu_j` blocks of about `LINES_PER_CGU` lines.
fn render_part(funcs: &[&Func], g: &Generics) -> Result<String, TranspileError> {
    let mut text =
        format!("#![allow(warnings)]\nextern crate {CORE_CRATE}; use {CORE_CRATE}::*;\n");
    let (mut mods, mut in_last) = (0usize, LINES_PER_CGU);
    for f in funcs {
        if in_last >= LINES_PER_CGU {
            if mods > 0 {
                text.push_str(&format!("}}\npub use cgu_{}::*;\n", mods - 1));
            }
            text.push_str(&format!("mod cgu_{mods} {{\nuse super::*;\n"));
            mods += 1;
            in_last = 0;
        }
        in_last += f.lines.len();
        render_func(f, g, &mut text)?;
    }
    if mods > 0 {
        text.push_str(&format!("}}\npub use cgu_{}::*;\n", mods - 1));
    }
    Ok(text)
}

/// The size at which the extra cost of `func_cost` equals the size: `rustc` borrow-checks one
/// body with state of about locals x blocks, so a big function costs more than its size
/// (measurements: docs/rustc-memory.md, #582).
const COST_KNEE: u64 = 10_000;

/// The estimated cost of a function of `lines` lines, in lines: `lines + lines^2 / COST_KNEE`.
fn func_cost(lines: usize) -> u64 {
    // a `u64`, so that the square of a 93 000-line function does not wrap on a 32-bit target
    let n = u64::try_from(lines).unwrap_or(u64::MAX);
    n.saturating_add(n.saturating_mul(n) / COST_KNEE)
}

/// The part (`0..parts`, `parts` at least 1) of each function, `sizes` being their numbers of
/// lines: the greedy longest-processing-time rule, the most costly function first to the part
/// with the least cost so far, ties to the lowest part and the lowest function. The heaviest
/// part is at most the mean plus the heaviest function, and the result depends on `sizes` only.
fn assign_parts(sizes: &[usize], parts: usize) -> Vec<usize> {
    let mut order: Vec<(usize, usize)> = sizes.iter().copied().enumerate().collect();
    order.sort_by_key(|&(i, n)| (std::cmp::Reverse(n), i));
    let mut load = vec![0u64; parts];
    let mut part_of = vec![0usize; sizes.len()];
    for (i, n) in order {
        if let (Some((k, l)), Some(slot)) = (
            load.iter_mut().enumerate().min_by_key(|(_, l)| **l),
            part_of.get_mut(i),
        ) {
            *l = l.saturating_add(func_cost(n));
            *slot = k;
        }
    }
    part_of
}

/// The name of the crate of part `k`.
pub fn part_crate(k: usize) -> String {
    format!("wasm2rs_part{k}")
}

/// Whether `line` ends a `b"..."` literal (an unescaped quote, then `;`).
fn ends_literal(line: &str) -> bool {
    let Some(rest) = line.strip_suffix("\";") else {
        return false;
    };
    let slashes = rest.bytes().rev().take_while(|&b| b == b'\\').count();
    slashes % 2 == 0
}

/// The other methods of `Instance` that need the functions and that the functions call: what a
/// `resume` calls, and the imports that run exports. They are in `Api`, and in `Funcs` for the
/// parts. No export can take these names (see `export_names`).
const ROUTED: [&str; 4] = [
    "cont_step",
    "wasi_thread_spawn",
    "emscripten_pthread_create_js",
    "emscripten_init_main_thread_js",
];

/// Whether the method `name` of an `impl Instance` in the top crate is also one of `Funcs`.
fn is_in_funcs(name: &str) -> bool {
    name.starts_with("call_ref_t") || ROUTED.contains(&name)
}

/// Whether `name`, called as a method of the instance, goes through `Funcs`.
fn is_routed_method(name: &str) -> bool {
    is_free_function(name) || is_in_funcs(name)
}

/// Whether the line calls a function of the module on `self`: `self.funcN(`,
/// `self.call_ref_tN(`, `self.cont_step_funcN(`, `funcN(self` or `cont_step_funcN(self`.
fn calls_function(line: &str) -> bool {
    if !line.contains("self") {
        return false;
    }
    if ["self.func", "self.call_ref_t", "self.cont_step_func"]
        .iter()
        .any(|call| line.contains(call))
    {
        return true;
    }
    line.match_indices("(self").any(|(at, _)| {
        let before = line.get(..at).unwrap_or_default();
        let start = before
            .bytes()
            .rev()
            .take_while(|&b| is_ident_byte(b))
            .count();
        before
            .get(before.len() - start..)
            .is_some_and(is_free_function)
    })
}

/// Whether `ident` names a free function of a `cgu_k` mod.
fn is_free_function(ident: &str) -> bool {
    ident.starts_with("func") || ident.starts_with("cont_step_func")
}

/// The items of `impl Instance`: a method or a one-line `const`, with its attributes, as `lines`.
fn impl_items<'a>(body: &'a [&'a str]) -> Result<Vec<Item<'a>>, TranspileError> {
    let mut items = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let line = body.get(i).copied().unwrap_or_default();
        let starts = line.starts_with("    #[")
            || line.starts_with("    const ")
            || line.starts_with("    pub fn ")
            || line.starts_with("    fn ")
            || line.starts_with("    pub unsafe fn ")
            || line.starts_with("    unsafe fn ");
        if !starts {
            i += 1;
            continue;
        }
        let start = i;
        while body.get(i).is_some_and(|l| l.starts_with("    #[")) {
            // a long `#[cfg(..)]` is wrapped over several lines
            while body.get(i).is_some_and(|l| !l.trim_end().ends_with(']')) {
                i += 1;
            }
            i += 1;
        }
        let fn_line = body.get(i).copied().unwrap_or_default();
        // a one-line `const NAME: T = ...;` (the runtime's `WASI_*`, possibly under `#[cfg]`)
        if let Some(name) = fn_line
            .strip_prefix("    const ")
            .filter(|_| fn_line.trim_end().ends_with(';'))
            .and_then(|r| r.split(':').next())
        {
            let lines = body.get(start..=i).ok_or_else(|| fail("a const ends"))?;
            items.push(Item { name, lines });
            i += 1;
            continue;
        }
        let after = fn_line
            .trim_start()
            .trim_start_matches("pub ")
            .trim_start_matches("unsafe ");
        let name = after
            .strip_prefix("fn ")
            .and_then(|r| r.split(['(', '<']).next())
            .ok_or_else(|| fail(format!("cannot read the method `{fn_line}`")))?;
        if fn_line.trim_end().ends_with('{') {
            while body.get(i).is_some_and(|l| *l != "    }") {
                i += 1;
            }
        } else if !fn_line.trim_end().ends_with('}') {
            return Err(fail(format!("a method over several lines: `{fn_line}`")));
        }
        let lines = body.get(start..=i).ok_or_else(|| fail("a method ends"))?;
        items.push(Item { name, lines });
        i += 1;
    }
    Ok(items)
}

/// The attribute lines `lines` ends with.
fn attrs_at_end<'a>(lines: &'a [&'a str]) -> &'a [&'a str] {
    lines
        .rsplit(|l| !l.starts_with("#["))
        .next()
        .unwrap_or_default()
}

/// The functions of the `mod cgu_k` blocks: every item at column 0 that starts with `fn`.
fn functions<'a>(
    region: &'a [&'a str],
    generics: &Generics,
) -> Result<Vec<Func<'a>>, TranspileError> {
    let mut funcs = Vec::new();
    let mut i = 0;
    while i < region.len() {
        let line = region.get(i).copied().unwrap_or_default();
        if !(line.starts_with("pub fn ") || line.starts_with("fn ")) {
            i += 1;
            continue;
        }
        let start = i;
        while region.get(i).is_some_and(|l| *l != "}") {
            i += 1;
        }
        let rest = line.trim_start_matches("pub ").trim_start_matches("fn ");
        let (name, rest) = if generics.full.is_empty() {
            rest.split_once('(')
        } else {
            rest.split_once(generics.full)
        }
        .ok_or_else(|| fail(format!("cannot read the signature `{line}`")))?;
        let rest = rest
            .strip_prefix('(')
            .unwrap_or(rest)
            .strip_prefix("__inst: &mut Instance")
            .and_then(|r| r.strip_prefix(generics.args))
            .ok_or_else(|| fail(format!("a function with another shape: `{line}`")))?;
        let close =
            matching_paren(rest).ok_or_else(|| fail(format!("unbalanced signature `{line}`")))?;
        let params = rest
            .get(..close)
            .unwrap_or_default()
            .strip_prefix(", ")
            .unwrap_or("");
        let ret = rest
            .get(close + 1..)
            .unwrap_or_default()
            .strip_suffix(" {")
            .ok_or_else(|| fail(format!("a signature that does not end in `{{`: `{line}`")))?;
        let lines = region
            .get(start..=i)
            .ok_or_else(|| fail("a function ends"))?;
        funcs.push(Func {
            attrs: attrs_at_end(region.get(..start).unwrap_or_default()),
            name,
            params,
            ret,
            lines,
        });
        i += 1;
    }
    Ok(funcs)
}

/// `(name, type)` of each parameter: `mut l1: i32` is `("l1", "i32")`.
fn param_list(params: &str) -> Vec<(&str, &str)> {
    split_top_level(params)
        .into_iter()
        .filter_map(|p| {
            let (name, ty) = p.split_once(':')?;
            Some((name.trim().trim_start_matches("mut "), ty.trim()))
        })
        .collect()
}

fn args_of(params: &str) -> String {
    param_list(params)
        .iter()
        .map(|(n, _)| format!(", {n}"))
        .collect()
}

fn params_of(params: &str) -> String {
    param_list(params)
        .iter()
        .map(|(n, t)| format!(", {n}: {t}"))
        .collect()
}

/// `pub ` in front of what the other crates reach, in the lines that are not inside a `b"..."`.
fn publicize(lines: &[&str], out: &mut String) {
    let mut in_literal = false;
    let mut in_struct = false;
    let mut in_inherent = false;
    for line in lines {
        let mut text = (*line).to_string();
        if in_literal {
            in_literal = !ends_literal(line);
        } else if line.starts_with("static ") {
            text = format!("pub {line}");
            in_literal = line.contains("= *b\"") && !ends_literal(line);
        } else if ["fn ", "struct ", "enum ", "const ", "type "]
            .iter()
            .any(|p| line.starts_with(p))
        {
            in_struct = line.starts_with("struct ") && line.ends_with('{');
            text = format!("pub {line}");
        } else if line.starts_with("pub struct ") {
            in_struct = line.ends_with('{');
            if let Some(public) = publicize_fields(line) {
                text = public;
            }
        } else if in_struct && *line == "}" {
            in_struct = false;
        } else if line.starts_with("impl") && line.ends_with('{') {
            in_inherent = !line.contains(" for ");
        } else if *line == "}" {
            in_inherent = false;
        } else if let Some(method) = line.strip_prefix("    fn ").filter(|_| in_inherent) {
            text = format!("    pub fn {method}");
        } else if let Some(field) = line.strip_prefix("    ").filter(|f| {
            in_struct && !f.starts_with("pub ") && !f.starts_with('#') && !f.starts_with("//")
        }) {
            text = format!("    pub {field}");
        }
        out.push_str(&text);
        out.push('\n');
    }
}

/// A struct written on one line, `pub struct ContFrame1 { pc: u32, .. }`, with `pub` on each of
/// its fields; `None` for any other line.
fn publicize_fields(line: &str) -> Option<String> {
    let (head, body) = line.split_once(" { ")?;
    let fields: Vec<String> = split_top_level(body.strip_suffix(" }")?)
        .iter()
        .map(|f| format!("pub {f}"))
        .collect();
    Some(format!("{head} {{ {} }}", fields.join(", ")))
}

/// What the core crate is made of.
#[derive(Clone, Copy)]
struct CoreText<'a> {
    header: &'a [&'a str],
    inst_struct: &'a [&'a str],
    impl_attr: &'a [&'a str],
    items: &'a [&'a Item<'a>],
    externs: &'a [&'a str],
    funcs: &'a [Func<'a>],
    dispatchers: &'a [Dispatcher<'a>],
}

fn render_core(c: &CoreText, g: &Generics) -> String {
    let CoreText {
        header,
        inst_struct,
        impl_attr,
        items: core_items,
        externs,
        funcs,
        dispatchers,
    } = *c;
    let mut s = String::from("#![allow(warnings)]\n");
    publicize(header, &mut s);
    publicize(inst_struct, &mut s);
    for l in impl_attr {
        s.push_str(l);
        s.push('\n');
    }
    s.push_str(&format!("impl{} Instance{} {{\n", g.full, g.args));
    for item in core_items {
        for l in item.lines {
            // an item that is private in the generated text is reached from the other crates
            if let Some(rest) = l.strip_prefix("    fn ") {
                s.push_str(&format!("    pub fn {rest}\n"));
            } else if let Some(rest) = l.strip_prefix("    const ") {
                s.push_str(&format!("    pub const {rest}\n"));
            } else {
                s.push_str(l);
                s.push('\n');
            }
        }
    }
    s.push_str("}\n");
    publicize(externs, &mut s);
    s.push_str(&format!("pub trait Funcs{}: Sized {{\n", g.full));
    for f in funcs {
        s.push_str(&format!(
            "    fn {}(__inst: &mut Instance{}{}){};\n",
            f.name,
            g.args,
            params_of(f.params),
            f.ret
        ));
    }
    for (name, params, after, _) in dispatchers {
        let ret = after.trim_end().trim_end_matches('{').trim_end();
        s.push_str(&format!(
            "    fn {name}(__inst: &mut Instance{}{}){};\n",
            g.args,
            params_of(&sub_self(params, g)),
            ret_text(&sub_self(ret, g))
        ));
    }
    s.push_str("}\n");
    s
}

fn render_func(f: &Func, g: &Generics, out: &mut String) -> Result<(), TranspileError> {
    let rest = f.lines.get(1..).ok_or_else(|| fail("an empty function"))?;
    for attr in f.attrs {
        out.push_str(attr);
        out.push('\n');
    }
    out.push_str(&format!(
        "pub fn {}<{}F: Funcs{}>(__inst: &mut Instance{}{}){} {{\n",
        f.name,
        g.decl,
        g.args,
        g.args,
        params_of_keep_mut(f.params),
        f.ret
    ));
    let body = rest.join("\n");
    // `__s` is the instance in the closures of a tail call
    let routed = via_funcs(&body, "__inst", "F::");
    out.push_str(&via_funcs(&routed, "__s", "F::"));
    out.push('\n');
    Ok(())
}

/// `Self`, the instance in a method, as the type in a trait of the functions.
fn sub_self(text: &str, g: &Generics) -> String {
    replace_word(text, "Self", &format!("Instance{}", g.args))
}

/// `-> R` as ` -> R`, nothing as nothing.
fn ret_text(ret: &str) -> String {
    if ret.is_empty() {
        String::new()
    } else {
        format!(" {ret}")
    }
}

/// `from` as a whole word replaced by `to`.
fn replace_word(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(from) {
        let (before, after) = rest.split_at(at);
        let tail = after.get(from.len()..).unwrap_or_default();
        let whole = before.bytes().last().is_none_or(|b| !is_ident_byte(b))
            && tail.bytes().next().is_none_or(|b| !is_ident_byte(b));
        out.push_str(before);
        out.push_str(if whole { to } else { from });
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// The parameter list as written (`mut l1: i32` keeps its `mut`), with a leading comma.
fn params_of_keep_mut(params: &str) -> String {
    if params.is_empty() {
        String::new()
    } else {
        format!(", {params}")
    }
}

/// The `Funcs` methods of `Top`, one line per function, built on up to one thread per core.
fn render_top_funcs(
    funcs: &[Func],
    part_of: &[usize],
    g: &Generics,
) -> Result<String, TranspileError> {
    let line = |f: &Func, k: usize, s: &mut String| {
        let args = args_of(f.params);
        s.push_str(&format!(
            "    #[inline] fn {}(__inst: &mut Instance{}{}){} {{ {}::{}::<{}Top>(__inst{args}) }}\n",
            f.name,
            g.args,
            params_of(f.params),
            f.ret,
            part_crate(k),
            f.name,
            if g.args.is_empty() { "" } else { "H, " },
        ));
    };
    let jobs = cores().min(funcs.len() / 4096);
    let chunk = funcs.len().div_ceil(jobs.max(1)).max(1);
    let chunks = funcs.chunks(chunk).zip(part_of.chunks(chunk));
    let texts: Vec<String> = map_on_threads(chunks, |(fs, ks)| {
        let mut s = String::new();
        for (f, k) in fs.iter().zip(ks) {
            line(f, *k, &mut s);
        }
        s
    })
    .into_iter()
    .map(|w| w.map_err(|_| fail("a `Funcs` rendering thread panicked")))
    .collect::<Result<_, _>>()?;
    Ok(texts.concat())
}

/// The signatures of the methods that need the functions, and their bodies as `Api` implements
/// them for `Instance`.
fn render_api(top_items: &[&Item], qual: &str) -> Result<(String, String), TranspileError> {
    let mut sigs = String::new();
    let mut bodies = String::new();
    for item in top_items
        .iter()
        .filter(|i| !i.name.starts_with("call_ref_t"))
    {
        let fi = item
            .lines
            .iter()
            .position(|l| l.contains("fn "))
            .ok_or_else(|| fail("a method without a `fn` line"))?;
        let fn_line = item.lines.get(fi).copied().unwrap_or_default();
        let sig = fn_line
            .trim_start()
            .trim_start_matches("pub ")
            .split(" {")
            .next()
            .unwrap_or_default();
        sigs.push_str(&format!("    {sig};\n"));
        let mut text = String::new();
        for (n, l) in item.lines.iter().enumerate() {
            if n == fi {
                text.push_str("    ");
                text.push_str(fn_line.trim_start().trim_start_matches("pub "));
            } else {
                text.push_str(l);
            }
            text.push('\n');
        }
        bodies.push_str(&via_funcs(&text, "self", qual));
    }
    Ok((sigs, bodies))
}

/// The methods of `Funcs` that are not functions, as `Top` implements them: a dispatcher
/// (`call_ref_tN`) with its body, a method of `ROUTED` by calling the one of `Api`.
fn render_dispatchers(
    dispatchers: &[Dispatcher],
    g: &Generics,
    qual: &str,
) -> Result<String, TranspileError> {
    let mut s = String::new();
    for (name, params, after, item) in dispatchers {
        let ret = after.trim_end().trim_end_matches('{').trim_end();
        if ROUTED.contains(name) {
            let args = args_of(params);
            s.push_str(&format!(
                "    fn {name}(__inst: &mut Instance{}{}){} {{ __inst.{name}({}) }}\n",
                g.args,
                params_of(params),
                ret_text(ret),
                args.strip_prefix(", ").unwrap_or_default()
            ));
            continue;
        }
        let fi = item
            .lines
            .iter()
            .position(|l| l.contains("fn "))
            .ok_or_else(|| fail("a dispatcher without a `fn` line"))?;
        let inner = item
            .lines
            .get(fi + 1..item.lines.len().saturating_sub(1))
            .unwrap_or_default()
            .join("\n");
        s.push_str(&format!(
            "    fn {name}(__inst: &mut Instance{}{}){} {{\n{}\n    }}\n",
            g.args,
            params_of(&sub_self(params, g)),
            ret_text(&sub_self(ret, g)),
            via_funcs(
                &sub_self(&replace_word(&inner, "self", "__inst"), g),
                "__inst",
                qual
            )
        ));
    }
    Ok(s)
}

fn render_top(
    funcs: &[Func],
    part_of: &[usize],
    dispatchers: &[Dispatcher],
    top_items: &[&Item],
    tail: &[&str],
    g: &Generics,
    parts: usize,
) -> Result<String, TranspileError> {
    let mut s = String::from("#![allow(warnings)]\n");
    s.push_str(&format!(
        "extern crate {CORE_CRATE}; use {CORE_CRATE}::*;\n"
    ));
    for k in 0..parts {
        s.push_str(&format!("extern crate {};\n", part_crate(k)));
    }
    let funcs_trait = format!("Funcs{}", g.args);
    let qual = format!("<Top as {funcs_trait}>::");
    s.push_str("pub struct Top;\n");
    s.push_str(&format!("impl{} {funcs_trait} for Top {{\n", g.full));
    // the three texts are independent: the methods of `Funcs`, the dispatchers, and `Api`
    let (funcs_text, dispatchers_text, api) = std::thread::scope(|scope| {
        let funcs_text = scope.spawn(|| render_top_funcs(funcs, part_of, g));
        let api = scope.spawn(|| render_api(top_items, &qual));
        let dispatchers_text = render_dispatchers(dispatchers, g, &qual);
        (funcs_text.join(), dispatchers_text, api.join())
    });
    let panicked = || fail("a render thread panicked");
    s.push_str(&funcs_text.map_err(|_| panicked())??);
    s.push_str(&dispatchers_text?);
    s.push_str("}\n");

    let (sigs, bodies) = api.map_err(|_| panicked())??;
    s.push_str(&format!("pub trait Api{}: Sized {{\n{sigs}}}\n", g.full));
    s.push_str(&format!(
        "impl{} Api{} for Instance{} {{\n{bodies}}}\n",
        g.full, g.args, g.args
    ));

    let mut in_mod = false;
    // the `use cgu_k::*;` lines and the attribute above each
    let kept: Vec<&&str> = tail
        .iter()
        .enumerate()
        .filter(|(i, l)| {
            !l.starts_with("use cgu_")
                && !(l.starts_with("#[allow(unused_imports)]")
                    && tail.get(i + 1).is_some_and(|n| n.starts_with("use cgu_")))
        })
        .map(|(_, l)| l)
        .collect();
    for l in kept {
        s.push_str(l);
        s.push('\n');
        // a module of the glue finds `Api` through its own `use`, which `super::*` brings in
        if l.ends_with(" {") && (l.starts_with("mod ") || l.starts_with("pub mod ")) {
            in_mod = true;
        } else if in_mod && !l.trim_start().starts_with("#![") {
            in_mod = false;
            s.push_str("    #[allow(unused_imports)] use super::Api;\n");
        }
    }
    Ok(s)
}

/// In text that calls `funcN(recv, ..)` or a method of `is_routed_method` on `recv`, the
/// instance: the same calls through `Funcs`.
fn via_funcs(text: &str, recv: &str, qual: &str) -> String {
    // `recv.funcN(` and `recv.call_ref_tN(`
    let method = format!("{recv}.");
    let mut pass1 = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&method) {
        let (before, after) = rest.split_at(at);
        let tail = after.get(method.len()..).unwrap_or_default();
        let name_len = tail.bytes().take_while(|&b| is_ident_byte(b)).count();
        let name = tail.get(..name_len).unwrap_or_default();
        let after_name = tail.get(name_len..).unwrap_or_default();
        let boundary = before.bytes().last().is_none_or(|b| !is_ident_byte(b));
        if boundary && is_routed_method(name) && after_name.starts_with('(') {
            pass1.push_str(before);
            pass1.push_str(qual);
            pass1.push_str(name);
            pass1.push('(');
            pass1.push_str(recv);
            let inner = after_name.get(1..).unwrap_or_default();
            if !inner.starts_with(')') {
                pass1.push_str(", ");
            }
            rest = inner;
        } else {
            pass1.push_str(before);
            pass1.push_str(&method);
            rest = tail;
        }
    }
    pass1.push_str(rest);
    // `funcN(recv`
    let call = format!("({recv}");
    let mut out = String::with_capacity(pass1.len());
    let mut rest = pass1.as_str();
    while let Some(at) = rest.find(&call) {
        let (before, after) = rest.split_at(at);
        let start = before
            .bytes()
            .rev()
            .take_while(|&b| is_ident_byte(b))
            .count();
        let ident_at = before.len() - start;
        let ident = before.get(ident_at..).unwrap_or_default();
        let prev = before.get(..ident_at).and_then(|b| b.bytes().last());
        let qualified = prev.is_some_and(|b| b == b'.' || b == b':' || b == b'>');
        out.push_str(before.get(..ident_at).unwrap_or_default());
        if is_free_function(ident) && !qualified {
            out.push_str(qual);
        }
        out.push_str(ident);
        out.push_str(&call);
        rest = after.get(call.len()..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_matches_split_for_every_piece_size() {
        for source in [
            "",
            "\n",
            "a",
            "a\n",
            "a\n\n\nb",
            "one\ntwo\nthree\n",
            "no newline at all, but a long run of text",
            "\n\n\n\n",
        ] {
            let want: Vec<&str> = source.split('\n').collect();
            for min_piece in 1..=8 {
                assert_eq!(
                    split_lines_in(source, min_piece).unwrap(),
                    want,
                    "{source:?} in pieces of {min_piece}"
                );
            }
        }
    }

    #[test]
    fn split_lines_rejoin_to_the_source_for_a_many_line_source() {
        let source: String = (0..200).map(|i| format!("line {i}\n")).collect();
        for min_piece in [1, 7, 64, 500] {
            let lines = split_lines_in(&source, min_piece).unwrap();
            assert_eq!(lines.join("\n"), source, "pieces of {min_piece}");
        }
    }

    #[test]
    fn a_literal_ends_at_an_unescaped_quote_and_semicolon() {
        assert!(ends_literal("\";"));
        assert!(ends_literal("abc\";"));
        // An even run of backslashes escapes itself, so the quote is real.
        assert!(ends_literal("abc\\\\\";"));
        // An odd run escapes the quote: the literal continues.
        assert!(!ends_literal("abc\\\";"));
        assert!(!ends_literal("abc\\\\\\\";"));
        // No `";` suffix at all.
        assert!(!ends_literal("abc\""));
        assert!(!ends_literal("abc;"));
    }

    #[test]
    fn publicize_leaves_a_multi_line_byte_literal_untouched() {
        let lines = [
            "static DATA: [u8; 4] = *b\"fn x\\\\\"\\",
            "fn inside_the_literal(\\\\\";",
            "fn real() {}",
        ];
        let mut out = String::new();
        publicize(&lines, &mut out);
        let got: Vec<&str> = out.lines().collect();
        // The static is public; the `fn` text inside the literal is data, not an item.
        assert!(got[0].starts_with("pub static "), "{got:?}");
        assert_eq!(got.get(1), Some(&lines[1]));
        assert_eq!(got.get(2), Some(&"pub fn real() {}"), "{got:?}");
    }

    /// The cost of the part `assign_parts` gives to part `k`.
    fn load_of(sizes: &[usize], part_of: &[usize], k: usize) -> u64 {
        sizes
            .iter()
            .zip(part_of)
            .filter(|(_, p)| **p == k)
            .map(|(n, _)| func_cost(*n))
            .sum()
    }

    #[test]
    fn a_huge_function_gets_a_part_to_itself() {
        let mut sizes = vec![93_000];
        sizes.extend(std::iter::repeat_n(1_000, 60));
        let part_of = assign_parts(&sizes, 4);
        let giant = part_of[0];
        assert_eq!(part_of.iter().filter(|&&k| k == giant).count(), 1);
    }

    #[test]
    fn the_heaviest_part_is_within_the_greedy_bound() {
        // the LPT bound: no more than the mean load plus the heaviest function
        for (sizes, parts) in [
            (
                vec![93_000, 56_000, 54_000, 28_000, 17_000, 400, 300, 200],
                8,
            ),
            ((1..=500).map(|i| i * 7 % 1_300 + 1).collect::<Vec<_>>(), 8),
            (vec![5, 5, 5, 5, 5, 5, 5], 3),
            (vec![10_000; 9], 4),
        ] {
            let part_of = assign_parts(&sizes, parts);
            assert_eq!(part_of.len(), sizes.len());
            let total: u64 = sizes.iter().map(|&n| func_cost(n)).sum();
            let max_item = sizes.iter().map(|&n| func_cost(n)).max().unwrap();
            let bound = total.div_ceil(parts as u64) + max_item;
            for k in 0..parts {
                assert!(
                    load_of(&sizes, &part_of, k) <= bound,
                    "part {k} of {sizes:?}"
                );
            }
        }
    }

    #[test]
    fn the_assignment_is_deterministic_and_stays_in_range() {
        let sizes: Vec<usize> = (0..300).map(|i| i % 17 * 40 + 3).collect();
        let a = assign_parts(&sizes, 5);
        assert_eq!(a, assign_parts(&sizes, 5));
        assert!(a.iter().all(|&k| k < 5));
    }

    #[test]
    fn equal_costs_go_to_the_lowest_part_first_and_nothing_is_nothing() {
        assert_eq!(assign_parts(&[7, 7, 7], 3), [0, 1, 2]);
        assert_eq!(assign_parts(&[], 3), Vec::<usize>::new());
    }

    #[test]
    fn a_cost_grows_faster_than_the_size_of_a_big_function() {
        assert!(func_cost(40_000) > 4 * func_cost(10_000));
    }
}
