//! `--cgu=N`: a function of a stateful module as a free function in a `mod`, so that `rustc`
//! gives each `mod` its own codegen unit (a method is placed by its self type, so every method
//! of `Instance` lands in one unit and LLVM runs on one thread).
//!
//! The function generator renders `&mut self` methods; [`split_function`] turns the text of one
//! function (its `funcN`, `funcN_tc` and `funcN_partK` items) into free functions taking
//! `__inst: &mut Instance<H>` and leaves a forwarding method for each public item, so the API
//! (`inst.funcN(..)`, the dispatch methods, the exports) is the same.

/// The name the instance goes by in a free function.
const INST: &str = "__inst";

use crate::TranspileError;

/// What the free functions of a module are generic over (see `host_generics`).
#[derive(Debug, Clone)]
pub(crate) struct CguPlan {
    /// Functions per `mod` of a single-file output.
    pub(crate) per: usize,
    /// The generic parameter with its bound, e.g. `H: Imports`; empty without a host.
    pub(crate) bound: String,
    /// The instance type, e.g. `Instance<H>`.
    pub(crate) named: String,
}

/// The two halves of one function: free functions (column 0) and the forwarding methods that
/// stay in the `impl` (column 0, the caller indents them).
pub(crate) struct Split {
    pub(crate) free: String,
    pub(crate) forwarders: String,
}

/// Convert the text of one function, rendered as methods with `line_prefix` of indentation.
///
/// The generator's output is relied on to have one shape: a signature on one line, `&mut self`
/// first, no `Self::path`, no char literal holding a `"`. A signature that does not parse is an
/// error rather than invalid Rust left for `rustc`.
pub(crate) fn split_function(
    fragment: &str,
    line_prefix: &str,
    plan: &CguPlan,
) -> Result<Split, TranspileError> {
    let mut free = String::with_capacity(fragment.len());
    let mut forwarders = String::new();
    for raw in fragment.lines() {
        let line = raw.strip_prefix(line_prefix).unwrap_or(raw);
        let is_signature = line.starts_with("fn ") || line.starts_with("pub fn ");
        if is_signature && Header::parse(line).is_none() {
            return Err(TranspileError::Internal(format!(
                "--cgu: cannot split the signature `{line}`"
            )));
        }
        if let Some(header) = Header::parse(line) {
            if header.public {
                header.push_forwarder(&mut forwarders);
            }
            rewrite_line(&header.free_line(plan), plan, &mut free);
        } else if line.contains("self") || line.contains("Self") {
            rewrite_line(line, plan, &mut free);
        } else {
            free.push_str(line);
        }
        free.push('\n');
    }
    Ok(Split { free, forwarders })
}

/// Append the free functions of a single-file output to `out`: one `mod cgu_{k}` per `per`
/// functions (`ends` marks where each function stops in `free`), then the `use`s that bring
/// them to the crate root, where the forwarding methods and the other modules look for them.
pub(crate) fn render_mods(free: &str, ends: &[usize], per: usize, out: &mut String) {
    let mut start = 0;
    let mut mods = 0;
    for group in ends.chunks(per.max(1)) {
        let Some(&end) = group.last() else { break };
        out.push_str(&format!(
            "\n{}\nmod cgu_{mods} {{\n#[allow(unused_imports)]\nuse super::*;\n",
            crate::codegen::ALLOW
        ));
        out.push_str(free.get(start..end).unwrap_or_default());
        out.push_str("}\n");
        start = end;
        mods += 1;
    }
    for k in 0..mods {
        out.push_str(&format!("#[allow(unused_imports)]\nuse cgu_{k}::*;\n"));
    }
}

/// The signature line of a method: `[pub ]fn name(&mut self, params)ret {`.
pub(crate) struct Header<'a> {
    pub(crate) public: bool,
    pub(crate) name: &'a str,
    /// Everything between the parentheses after `&mut self`, without the comma.
    pub(crate) params: &'a str,
    /// What follows the closing parenthesis: ` -> R {`.
    pub(crate) after: &'a str,
}

impl<'a> Header<'a> {
    pub(crate) fn parse(line: &'a str) -> Option<Self> {
        let (public, rest) = match line.strip_prefix("pub fn ") {
            Some(rest) => (true, rest),
            None => (false, line.strip_prefix("fn ")?),
        };
        let (name, rest) = rest.split_once('(')?;
        let rest = rest.strip_prefix("&mut self")?;
        let close = matching_paren(rest)?;
        let params = rest.get(..close)?.strip_prefix(", ").unwrap_or("");
        Some(Header {
            public,
            name,
            params,
            after: rest.get(close + 1..)?,
        })
    }

    fn free_line(&self, plan: &CguPlan) -> String {
        let generics = if plan.bound.is_empty() {
            String::new()
        } else {
            format!("<{}>", plan.bound)
        };
        let vis = if self.public { "pub " } else { "" };
        let sep = if self.params.is_empty() { "" } else { ", " };
        format!(
            "{vis}fn {}{generics}({INST}: &mut Self{sep}{}){}",
            self.name, self.params, self.after
        )
    }

    /// `#[inline] pub fn name(&mut self, params) ret { name(self, args) }`: the call resolves to
    /// the free function, which a method name does not shadow.
    fn push_forwarder(&self, out: &mut String) {
        let mut params = String::new();
        let mut args = String::new();
        for param in split_top_level(self.params) {
            let param = param.strip_prefix("mut ").unwrap_or(param);
            let name = param.split_once(':').map_or(param, |(name, _)| name.trim());
            params.push_str(", ");
            params.push_str(param);
            args.push_str(", ");
            args.push_str(name);
        }
        let ret = self.after.trim_end().trim_end_matches('{').trim_end();
        // a `--func-names` identifier, whose `__` trips the lint
        if self.name.contains("__") {
            out.push_str(crate::codegen::ALLOW_NAME);
            out.push('\n');
        }
        out.push_str(&format!(
            "#[inline]\npub fn {}(&mut self{params}){ret} {{ {}(self{args}) }}\n",
            self.name, self.name
        ));
    }
}

/// The offset of the `)` that closes a parameter list whose `(` is already consumed.
pub(crate) fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The comma-separated parts of a parameter list, ignoring commas inside brackets.
pub(crate) fn split_top_level(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(s.get(start..i).unwrap_or_default().trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = s.get(start..).unwrap_or_default().trim();
    if !last.is_empty() {
        parts.push(last);
    }
    parts
}

pub(crate) fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `self` becomes the instance parameter, `Self` the instance type, and `self.funcN(` a direct
/// call `funcN(__inst, ` (also `funcN_tc` and `funcN_partK`). String literals are left alone.
fn rewrite_line(line: &str, plan: &CguPlan, out: &mut String) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut copied = 0;
    let mut in_str = false;
    while let Some(&b) = bytes.get(i) {
        if in_str {
            match b {
                b'\\' => i += 1,
                b'"' => in_str = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if !is_ident_byte(b) {
            i += 1;
            continue;
        }
        let start = i;
        while bytes.get(i).is_some_and(|&b| is_ident_byte(b)) {
            i += 1;
        }
        let word = line.get(start..i).unwrap_or_default();
        let after_dot = start > 0 && bytes.get(start - 1) == Some(&b'.');
        if after_dot {
            continue;
        }
        match word {
            "self" => {
                out.push_str(line.get(copied..start).unwrap_or_default());
                copied = i;
                match direct_call(line.get(i..).unwrap_or_default()) {
                    Some((name, consumed, no_args)) => {
                        out.push_str(name);
                        out.push('(');
                        out.push_str(INST);
                        if !no_args {
                            out.push_str(", ");
                        }
                        i += consumed;
                        copied = i;
                    }
                    None => out.push_str(INST),
                }
            }
            "Self" => {
                out.push_str(line.get(copied..start).unwrap_or_default());
                out.push_str(&plan.named);
                copied = i;
            }
            _ => {}
        }
    }
    out.push_str(line.get(copied..).unwrap_or_default());
}

/// `rest` follows a `self`: `.funcN(`, `.funcN_tc(`, `.funcN_partK(` or the same after a
/// `--func-names` `funcN__name` gives the function name,
/// how many bytes the `.name(` takes and whether the call has no arguments.
fn direct_call(rest: &str) -> Option<(&str, usize, bool)> {
    let name_and_more = rest.strip_prefix('.')?;
    let digits = name_and_more.strip_prefix("func")?;
    let n_digits = digits.bytes().take_while(u8::is_ascii_digit).count();
    if n_digits == 0 {
        return None;
    }
    let mut end = "func".len() + n_digits;
    let tail = name_and_more.get(end..)?;
    if tail.starts_with("__") {
        // the name and any `_tc` / `_part{K}` after it are one identifier
        end += tail.bytes().take_while(|&b| is_ident_byte(b)).count();
    } else if tail.starts_with("_tc") {
        end += "_tc".len();
    } else if let Some(part) = tail.strip_prefix("_part") {
        let n = part.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        end += "_part".len() + n;
    }
    let after = name_and_more.get(end..)?;
    let args = after.strip_prefix('(')?;
    Some((
        name_and_more.get(..end)?,
        1 + end + 1,
        args.starts_with(')'),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> CguPlan {
        CguPlan {
            per: 500,
            bound: "H: Imports".into(),
            named: "Instance<H>".into(),
        }
    }

    #[test]
    fn a_method_becomes_a_free_function_and_a_forwarder() {
        let src = "    pub fn func5(&mut self, mut l0: i32, l1: i64) -> i32 {\n        let v0 = self.func6(l0);\n        self.w32(l0, 0, v0);\n        self.func7()\n    }\n";
        let split = split_function(src, "    ", &plan()).expect("splits");
        assert_eq!(
            split.free,
            "pub fn func5<H: Imports>(__inst: &mut Instance<H>, mut l0: i32, l1: i64) -> i32 {\n    let v0 = func6(__inst, l0);\n    __inst.w32(l0, 0, v0);\n    func7(__inst)\n}\n"
        );
        assert_eq!(
            split.forwarders,
            "#[inline]\npub fn func5(&mut self, l0: i32, l1: i64) -> i32 { func5(self, l0, l1) }\n"
        );
    }

    #[test]
    fn a_private_part_function_has_no_forwarder_and_a_tc_type_names_the_instance() {
        let src = "fn func5_part0(&mut self, st: &mut S5, __tc: &mut Tc<Self, (i32, i32)>) {\n    self.func5_part1(st, __tc);\n}\n";
        let split = split_function(src, "", &plan()).expect("splits");
        assert_eq!(split.forwarders, "");
        assert_eq!(
            split.free,
            "fn func5_part0<H: Imports>(__inst: &mut Instance<H>, st: &mut S5, __tc: &mut Tc<Instance<H>, (i32, i32)>) {\n    func5_part1(__inst, st, __tc);\n}\n"
        );
    }

    #[test]
    fn a_named_function_is_called_directly_and_its_forwarder_allows_the_name() {
        let src = "    pub fn func5__a_b(&mut self) {\n        self.func6__c_tc(1);\n        self.func7__d_part2(st);\n    }\n";
        let split = split_function(src, "    ", &plan()).expect("splits");
        assert_eq!(
            split.free,
            "pub fn func5__a_b<H: Imports>(__inst: &mut Instance<H>) {\n    func6__c_tc(__inst, 1);\n    func7__d_part2(__inst, st);\n}\n"
        );
        assert_eq!(
            split.forwarders,
            "#[allow(non_snake_case)]\n#[inline]\npub fn func5__a_b(&mut self) { func5__a_b(self) }\n"
        );
    }

    #[test]
    fn strings_and_other_receivers_are_left_alone() {
        let mut out = String::new();
        rewrite_line(
            "__s.func5(1); panic!(\"self {}\", x.self_); self.func9_tc(a)",
            &plan(),
            &mut out,
        );
        assert_eq!(
            out,
            "__s.func5(1); panic!(\"self {}\", x.self_); func9_tc(__inst, a)"
        );
    }

    #[test]
    fn a_signature_that_does_not_parse_is_an_error() {
        assert!(split_function("pub fn f(&self) {\n}\n", "", &plan()).is_err());
    }

    #[test]
    fn a_module_without_a_host_has_no_generics() {
        let plain = CguPlan {
            per: 1,
            bound: String::new(),
            named: "Instance".into(),
        };
        let split = split_function("pub fn func1(&mut self) {\n}\n", "", &plain).expect("splits");
        assert_eq!(split.free, "pub fn func1(__inst: &mut Instance) {\n}\n");
        assert_eq!(
            split.forwarders,
            "#[inline]\npub fn func1(&mut self) { func1(self) }\n"
        );
    }
}
