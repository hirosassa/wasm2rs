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
//!   `call_ref_tN` dispatcher.
//! - `wasm2rs_part{k}`: a share of the functions, each with one more parameter
//!   `F: Funcs<H>`; a call to another function is `F::funcN(__inst, ..)`.
//! - `wasm2rs_top`: `struct Top` implementing `Funcs<H>` (it names the part of each function and
//!   holds the dispatchers), `trait Api` for the methods of `Instance` that need them (`new`, the
//!   exports, `funcN`) and whatever followed the functions (the glue of a component). It is the
//!   crate the program is built from: append `fn main` to it, or depend on it.
//!
//! Every call is static: `F` is `Top`, so LLVM sees direct calls once the top crate
//! instantiates the generic code. The methods that moved to `Api` need `use Api;` where they are
//! called. Only the text of a `--cgu` output of a stateful module is understood; anything else
//! is an error.

use crate::TranspileError;
use crate::codegen::{Header, matching_paren, split_top_level};

/// One crate of the split output, in build order (the core, the parts, the top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateSource {
    /// The crate name, which is also the name `extern crate` and `--extern` use.
    pub name: String,
    /// Its `lib.rs`.
    pub source: String,
}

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
const NO_HOST: Generics = Generics {
    decl: "",
    args: "",
    full: "",
};

/// A function of the module: its `fn` line parsed, and its text.
struct Func<'a> {
    name: &'a str,
    /// `l0: i32, mut l1: i32`
    params: &'a str,
    /// ` -> i32` or empty
    ret: &'a str,
    lines: &'a [&'a str],
}

/// An item of `impl Instance`: attributes and the `fn`.
struct Item<'a> {
    name: &'a str,
    lines: &'a [&'a str],
}

/// Split `source`, the output of a transpilation with `cgu > 0` (a single file, or a component
/// with its glue), into the crates described in the [module documentation](self).
///
/// `parts` is the number of `wasm2rs_part{k}` crates, at least 1. The functions are dealt out in
/// order, `1/parts` of the lines each.
///
/// # Errors
/// `TranspileError::Internal` when `source` is not a `--cgu` output of a stateful module in one
/// file.
pub fn split_crates(source: &str, parts: usize) -> Result<Vec<CrateSource>, TranspileError> {
    if parts == 0 {
        return Err(fail("the number of crates is 0"));
    }
    let lines: Vec<&str> = source.split('\n').collect();
    let find = |from: usize, pred: &dyn Fn(&str) -> bool| {
        lines
            .iter()
            .enumerate()
            .skip(from)
            .find_map(|(i, l)| pred(l).then_some(i))
    };
    let inst = find(0, &|l| l.starts_with("pub struct Instance"))
        .ok_or_else(|| fail("no `Instance`: a module without state has no functions to move"))?;
    let generics = if lines.get(inst).is_some_and(|l| l.contains("<H: Imports>")) {
        &HOST
    } else if lines
        .get(inst)
        .is_some_and(|l| l.starts_with("pub struct Instance {"))
    {
        &NO_HOST
    } else {
        return Err(fail("`Instance` has generics this does not know"));
    };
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
    let first_cgu = find(impl_end, &|l| l.starts_with("mod cgu_0 {"))
        .ok_or_else(|| fail("no `mod cgu_0`: run the transpiler with `--cgu`"))?;
    let mut tail_start = find(first_cgu, &|l| l.starts_with("use cgu_0::*;"))
        .ok_or_else(|| fail("no `use cgu_0::*;`"))?;
    while tail_start > 0 && lines.get(tail_start - 1).is_some_and(|l| l.starts_with("#[")) {
        tail_start -= 1;
    }
    let slice = |a: usize, b: usize| lines.get(a..b).unwrap_or_default();
    let impl_attr = slice(impl_line.saturating_sub(1), impl_line);
    let items = impl_items(slice(impl_line + 1, impl_end))?;
    let funcs = functions(slice(first_cgu, tail_start), generics)?;

    let mut core_items = Vec::new();
    let mut top_items = Vec::new();
    for item in &items {
        let name = item.name;
        if name == "new"
            || name.starts_with("call_ref_t")
            || item.lines.iter().any(|l| calls_function(l))
        {
            top_items.push(item);
        } else {
            core_items.push(item);
        }
    }

    let mut dispatchers: Vec<(&str, &str, &str, &Item)> = Vec::new();
    for item in top_items.iter().filter(|i| i.name.starts_with("call_ref_t")) {
        let fn_line = item
            .lines
            .iter()
            .find(|l| l.contains("fn "))
            .ok_or_else(|| fail("a dispatcher without a `fn` line"))?;
        let h = Header::parse(fn_line.trim_start())
            .ok_or_else(|| fail(format!("cannot read the signature `{fn_line}`")))?;
        dispatchers.push((h.name, h.params, h.after, item));
    }

    let mut out = Vec::with_capacity(parts + 2);
    out.push(CrateSource {
        name: CORE_CRATE.into(),
        source: render_core(
            slice(0, hdr_end),
            slice(hdr_end, impl_line.saturating_sub(1)),
            impl_attr,
            &core_items,
            slice(impl_end + 1, first_cgu.saturating_sub(1)),
            &funcs,
            &dispatchers,
            generics,
        ),
    });

    // `parts` runs of functions of about the same number of lines
    let total: usize = funcs.iter().map(|f| f.lines.len()).sum();
    let per = total.div_ceil(parts).max(1);
    let mut part_of = Vec::with_capacity(funcs.len());
    let mut bodies = vec![String::new(); parts];
    let mut acc = 0usize;
    for f in &funcs {
        let k = (acc / per).min(parts - 1);
        acc += f.lines.len();
        part_of.push(k);
        if let Some(body) = bodies.get_mut(k) {
            render_func(f, generics, body)?;
        }
    }
    for (k, body) in bodies.into_iter().enumerate() {
        out.push(CrateSource {
            name: part_crate(k),
            source: format!(
                "#![allow(warnings)]\nextern crate {CORE_CRATE}; use {CORE_CRATE}::*;\n{body}"
            ),
        });
    }

    out.push(CrateSource {
        name: TOP_CRATE.into(),
        source: render_top(
            &funcs,
            &part_of,
            &dispatchers,
            &top_items,
            slice(tail_start, lines.len()),
            generics,
            parts,
        )?,
    });
    Ok(out)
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

/// Whether the line calls a function of the module on `self`: `self.funcN(`,
/// `self.call_ref_tN(` or `funcN(self`.
fn calls_function(line: &str) -> bool {
    if line.contains("self.func") || line.contains("self.call_ref_t") {
        return true;
    }
    line.match_indices("(self").any(|(at, _)| {
        let ident: String = line
            .get(..at)
            .unwrap_or_default()
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        ident.starts_with("func")
    })
}

/// The items of `impl Instance`: a method with its attributes, as `lines`.
fn impl_items<'a>(body: &'a [&'a str]) -> Result<Vec<Item<'a>>, TranspileError> {
    let mut items = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let line = body.get(i).copied().unwrap_or_default();
        let starts = line.starts_with("    #[")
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
            i += 1;
        }
        let fn_line = body.get(i).copied().unwrap_or_default();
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
        let (name, rest) = rest
            .split_once(generics.full)
            .or_else(|| rest.split_once('('))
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
    for line in lines {
        let mut text = (*line).to_string();
        if in_literal {
            in_literal = !ends_literal(line);
        } else if line.starts_with("static DATA") {
            text = format!("pub {line}");
            in_literal = !ends_literal(line);
        } else if ["fn ", "struct ", "enum ", "const ", "type "]
            .iter()
            .any(|p| line.starts_with(p))
        {
            in_struct = line.starts_with("struct ") && line.ends_with('{');
            text = format!("pub {line}");
        } else if line.starts_with("pub struct ") {
            in_struct = line.ends_with('{');
        } else if in_struct && *line == "}" {
            in_struct = false;
        } else if in_struct {
            if let Some(field) = line.strip_prefix("    ") {
                if !field.starts_with("pub ") && !field.starts_with('#') {
                    text = format!("    pub {field}");
                }
            }
        }
        out.push_str(&text);
        out.push('\n');
    }
}

#[allow(clippy::too_many_arguments)]
fn render_core(
    header: &[&str],
    inst_struct: &[&str],
    impl_attr: &[&str],
    core_items: &[&Item],
    externs: &[&str],
    funcs: &[Func],
    dispatchers: &[(&str, &str, &str, &Item)],
    g: &Generics,
) -> String {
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
            match l.strip_prefix("    fn ") {
                Some(rest) => s.push_str(&format!("    pub fn {rest}\n")),
                None => {
                    s.push_str(l);
                    s.push('\n');
                }
            }
        }
    }
    s.push_str("}\n");
    publicize(externs, &mut s);
    s.push_str(&format!(
        "pub trait Funcs{}: Sized {{\n",
        if g.full.is_empty() { "" } else { "<H: Imports>" }
    ));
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
            params_of(params),
            ret_text(ret)
        ));
    }
    s.push_str("}\n");
    s
}

/// `funcN(__inst` and `__inst.call_ref_tN(` become calls through `F`.
fn route_calls(body: &str, out: &mut String) {
    let bytes = body.as_bytes();
    let mut copied = 0;
    let mut i = 0;
    while let Some(off) = body.get(i..).and_then(|r| r.find("__inst")) {
        let at = i + off;
        let after = body.get(at + 6..).unwrap_or_default();
        i = at + 6;
        if let Some(rest) = after.strip_prefix(".call_ref_t") {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 && rest.get(digits..).is_some_and(|r| r.starts_with('(')) {
                let name_end = at + 6 + ".call_ref_t".len() + digits;
                out.push_str(body.get(copied..at).unwrap_or_default());
                out.push_str("F::call_ref_t");
                out.push_str(body.get(at + 6 + ".call_ref_t".len()..name_end).unwrap_or_default());
                out.push_str("(__inst, ");
                copied = name_end + 1;
                i = copied;
            }
            continue;
        }
        // `funcN(__inst`: the identifier before the parenthesis
        if at == 0 || bytes.get(at - 1) != Some(&b'(') {
            continue;
        }
        let ident_end = at - 1;
        let mut start = ident_end;
        while start > 0 && bytes.get(start - 1).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            start -= 1;
        }
        let ident = body.get(start..ident_end).unwrap_or_default();
        let before = if start == 0 { b' ' } else { bytes.get(start - 1).copied().unwrap_or(b' ') };
        if ident.starts_with("func") && before != b'.' && before != b':' {
            out.push_str(body.get(copied..start).unwrap_or_default());
            out.push_str("F::");
            copied = start;
        }
    }
    out.push_str(body.get(copied..).unwrap_or_default());
}

fn render_func(f: &Func, g: &Generics, out: &mut String) -> Result<(), TranspileError> {
    let (first, rest) = f
        .lines
        .split_first()
        .ok_or_else(|| fail("an empty function"))?;
    out.push_str(&format!(
        "pub fn {}<{}F: Funcs{}>(__inst: &mut Instance{}{}){} {{\n",
        f.name,
        g.decl,
        g.args,
        g.args,
        params_of_keep_mut(f.params),
        f.ret
    ));
    let _ = first;
    let body = rest.join("\n");
    route_calls(&body, out);
    out.push('\n');
    Ok(())
}

/// `-> R` as ` -> R`, nothing as nothing.
fn ret_text(ret: &str) -> String {
    if ret.is_empty() { String::new() } else { format!(" {ret}") }
}

/// `from` as a whole word replaced by `to`.
fn replace_word(text: &str, from: &str, to: &str) -> String {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(from) {
        let (before, after) = rest.split_at(at);
        let tail = after.get(from.len()..).unwrap_or_default();
        let whole = before.bytes().last().is_none_or(|b| !is_ident(b))
            && tail.bytes().next().is_none_or(|b| !is_ident(b));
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

fn render_top(
    funcs: &[Func],
    part_of: &[usize],
    dispatchers: &[(&str, &str, &str, &Item)],
    top_items: &[&Item],
    tail: &[&str],
    g: &Generics,
    parts: usize,
) -> Result<String, TranspileError> {
    let mut s = String::from("#![allow(warnings)]\n");
    s.push_str(&format!("extern crate {CORE_CRATE}; use {CORE_CRATE}::*;\n"));
    for k in 0..parts {
        s.push_str(&format!("extern crate {};\n", part_crate(k)));
    }
    let funcs_trait = format!("Funcs{}", g.args);
    s.push_str("pub struct Top;\n");
    s.push_str(&format!("impl{} {funcs_trait} for Top {{\n", g.full));
    for (f, k) in funcs.iter().zip(part_of) {
        let args = args_of(f.params);
        s.push_str(&format!(
            "    #[inline] fn {}(__inst: &mut Instance{}{}){} {{ {}::{}::<{}Top>(__inst{args}) }}\n",
            f.name,
            g.args,
            params_of(f.params),
            f.ret,
            part_crate(*k),
            f.name,
            if g.args.is_empty() { "" } else { "H, " },
        ));
    }
    for (name, params, after, item) in dispatchers {
        let ret = after.trim_end().trim_end_matches('{').trim_end();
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
            params_of(params),
            ret_text(ret),
            via_funcs(&replace_word(&inner, "self", "__inst"), "__inst", &funcs_trait)
        ));
    }
    s.push_str("}\n");

    // the methods that need the functions: `Api`, implemented for `Instance`
    let mut sigs = String::new();
    let mut bodies = String::new();
    for item in top_items.iter().filter(|i| !i.name.starts_with("call_ref_t")) {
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
        for (n, l) in item.lines.iter().enumerate() {
            let text = if n == fi {
                format!("    {}", fn_line.trim_start().trim_start_matches("pub "))
            } else {
                (*l).to_string()
            };
            bodies.push_str(&via_funcs(&text, "self", &funcs_trait));
            bodies.push('\n');
        }
    }
    s.push_str(&format!("pub trait Api{}: Sized {{\n{sigs}}}\n", g.full));
    s.push_str(&format!(
        "impl{} Api{} for Instance{} {{\n{bodies}}}\n",
        g.full, g.args, g.args
    ));

    let mut in_mod = false;
    for l in tail.iter().filter(|l| !l.starts_with("use cgu_")) {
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

/// In text that calls `recv.funcN(..)`, `funcN(recv, ..)` and `recv.call_ref_tN(..)`, `recv`
/// being the instance: the same calls through `Funcs`.
fn via_funcs(text: &str, recv: &str, funcs_trait: &str) -> String {
    let qual = format!("<Top as {funcs_trait}>::");
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    // `recv.funcN(` and `recv.call_ref_tN(`
    let method = format!("{recv}.");
    let mut pass1 = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&method) {
        let (before, after) = rest.split_at(at);
        let tail = after.get(method.len()..).unwrap_or_default();
        let name_len = tail.bytes().take_while(|&b| is_ident(b)).count();
        let name = tail.get(..name_len).unwrap_or_default();
        let after_name = tail.get(name_len..).unwrap_or_default();
        let boundary = before.bytes().last().is_none_or(|b| !is_ident(b));
        if boundary
            && (name.starts_with("func") || name.starts_with("call_ref_t"))
            && after_name.starts_with('(')
        {
            pass1.push_str(before);
            pass1.push_str(&qual);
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
        let start = before.bytes().rev().take_while(|&b| is_ident(b)).count();
        let ident_at = before.len() - start;
        let ident = before.get(ident_at..).unwrap_or_default();
        let prev = before.get(..ident_at).and_then(|b| b.bytes().last());
        let qualified = prev.is_some_and(|b| b == b'.' || b == b':' || b == b'>');
        out.push_str(before.get(..ident_at).unwrap_or_default());
        if ident.starts_with("func") && !qualified {
            out.push_str(&qual);
        }
        out.push_str(ident);
        out.push_str(&call);
        rest = after.get(call.len()..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}
