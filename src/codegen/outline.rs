//! Moves runs of sibling statements of a huge function body into immediately-called closures
//! ([`TranspileOptions::outline`](crate::TranspileOptions::outline)).
//!
//! `rustc` borrow-checks one function body at a time, and its dataflow state is about
//! locals x basic blocks: one 25 000-line function (146 000 MIR locals, 71 000 blocks) made up
//! 2.3 GB of the 8.9 GB peak of the Python component. A closure is a body of its own, so the
//! same code in closures of a few hundred lines needs a small fraction of that, and LLVM
//! inlines a closure called once.
//!
//! A run is outlined when
//! - nothing in it is a `try`, `suspend`, `checkpoint` or `switch` (they have closures and escape
//!   handling of their own),
//! - a `let` in it is not used after it (the closure would hide the binding), and
//! - every `return`/`break`/`continue`/`br_table` arm that leaves it can be passed back through
//!   the closure's result: `Ok(code)` for a branch (`0` = fell through), `Err(result)` for a
//!   `return`.

use std::collections::{HashMap, HashSet};

use super::ir::{Exit, FrameKind, Node, OutlinedNode, RegionNode};

/// Outline `nodes` (a function body, whose tail expression is `tail`) in closures of about
/// `threshold` lines. `ret` is the Rust type of the function's result (`()` for none).
pub(crate) fn outline_body(nodes: Vec<Node>, threshold: usize, ret: &str, tail: &str) -> Vec<Node> {
    if threshold == 0 {
        return nodes;
    }
    level(nodes, threshold, ret, tail)
}

fn level(mut nodes: Vec<Node>, t: usize, ret: &str, tail: &str) -> Vec<Node> {
    if total(&nodes) <= t {
        return nodes;
    }
    for node in &mut nodes {
        if let Node::Region(region) = node {
            region.body = level(std::mem::take(&mut region.body), t, ret, "");
            if let Some(els) = region.els.as_mut() {
                *els = level(std::mem::take(els), t, ret, "");
            }
        }
    }
    chunk(nodes, t, ret, tail)
}

/// Group the eligible runs of `nodes` into closures.
fn chunk(nodes: Vec<Node>, t: usize, ret: &str, tail: &str) -> Vec<Node> {
    let n = nodes.len();
    let sizes: Vec<usize> = nodes.iter().map(size).collect();
    let mut prefix = Vec::with_capacity(n.saturating_add(1));
    prefix.push(0usize);
    for s in &sizes {
        prefix.push(prefix.last().copied().unwrap_or(0).saturating_add(*s));
    }
    let decls: Vec<Vec<String>> = nodes.iter().map(declared_names).collect();
    let names: HashSet<&str> = decls.iter().flatten().map(String::as_str).collect();
    // The last node (`n` for the tail expression) that mentions a name a `let` declares.
    let mut last_use: HashMap<&str, usize> = HashMap::new();
    // (with no `let` at this level there is nothing to look for)
    for (i, node) in nodes.iter().enumerate().filter(|_| !names.is_empty()) {
        visit_text(node, &mut |text| {
            idents(text, &mut |id| {
                if let Some(name) = names.get(id) {
                    last_use.insert(name, i);
                }
            })
        });
    }
    idents(tail, &mut |id| {
        if let Some(name) = names.get(id) {
            last_use.insert(name, n);
        }
    });
    // One past the last node that uses a name this node declares (`0` when it declares none):
    // a cut at or after it leaves no such name in use. A node whose names live longer than a
    // closure is meant to hold stays outside.
    let reach: Vec<usize> = decls
        .iter()
        .enumerate()
        .map(|(i, names)| {
            names
                .iter()
                .filter_map(|name| last_use.get(name.as_str()))
                .map(|&last| last.max(i) + 1)
                .max()
                .unwrap_or(0)
        })
        .collect();
    let eligible: Vec<bool> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            let long_lived =
                prefix[reach[i].min(n)].saturating_sub(prefix[i]) > t.saturating_mul(2);
            // The last node stays out: it may be where a body that ends in a `return` or a trap
            // diverges, which `rustc` would no longer see through a closure.
            !long_lived && i + 1 < n && is_outlinable(node)
        })
        .collect();
    let mut slots: Vec<Option<Node>> = nodes.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(n);
    let mut s = 0usize;
    while s < n {
        let mut e = s;
        let mut run = 0usize;
        let mut reach_max = 0usize;
        let mut cut = None;
        while e < n && eligible[e] {
            run += sizes[e];
            reach_max = reach_max.max(reach[e]);
            e += 1;
            // After `e - 1` no name of the run is used any more.
            if reach_max <= e {
                cut = Some((e, run));
                if run >= t {
                    break;
                }
            }
        }
        match cut {
            Some((p, run)) if run >= t / 2 => {
                let body: Vec<Node> = slots[s..p].iter_mut().filter_map(Option::take).collect();
                out.push(outline(body, ret));
                s = p;
            }
            _ => {
                out.extend(slots[s].take());
                s += 1;
            }
        }
    }
    out
}

/// Wrap `body` in a closure, turning the branches that leave it into exit codes.
fn outline(mut body: Vec<Node>, ret: &str) -> Node {
    let mut inside = HashSet::new();
    labels(&body, &mut inside);
    let mut exits: Vec<(usize, bool)> = Vec::new();
    let mut returns = false;
    retarget(&mut body, &inside, &mut exits, &mut returns);
    Node::Outlined(Box::new(OutlinedNode {
        body,
        exits: exits
            .into_iter()
            .map(|(label, is_loop)| Exit {
                label,
                is_loop,
                via: None,
            })
            .collect(),
        ret: returns.then(|| ret.to_string()),
        ret_nested: false,
    }))
}

/// The exit code of a branch to `label`, `1`-based, adding it to `exits` when new.
fn code(exits: &mut Vec<(usize, bool)>, label: usize, is_loop: bool) -> u32 {
    let at = exits
        .iter()
        .position(|&e| e == (label, is_loop))
        .unwrap_or_else(|| {
            exits.push((label, is_loop));
            exits.len() - 1
        });
    u32::try_from(at.saturating_add(1)).unwrap_or(u32::MAX)
}

/// Rewrite every branch to a label outside `inside`, and every function `return`, so it leaves
/// the closure through its result.
fn retarget(
    nodes: &mut [Node],
    inside: &HashSet<usize>,
    exits: &mut Vec<(usize, bool)>,
    returns: &mut bool,
) {
    for node in nodes {
        match node {
            Node::Br { label, is_loop } if !inside.contains(label) => {
                let k = code(exits, *label, *is_loop);
                *node = Node::Term(format!("return Ok({k});"));
            }
            Node::BrIf {
                cond,
                label,
                is_loop,
                assigns,
            } if !inside.contains(label) => {
                let k = code(exits, *label, *is_loop);
                let mut body: Vec<Node> = assigns
                    .iter()
                    .map(|(var, value)| Node::Line(format!("{var} = {value};")))
                    .collect();
                body.push(Node::Term(format!("return Ok({k});")));
                *node = Node::Region(RegionNode {
                    kind: FrameKind::If,
                    label: usize::MAX,
                    targeted: false,
                    reachable_at_end: true,
                    cond: Some(std::mem::take(cond)),
                    body,
                    els: None,
                });
            }
            Node::BrTable { arms, .. } => {
                for arm in arms {
                    if !inside.contains(&arm.label) {
                        arm.exit = Some(code(exits, arm.label, arm.is_loop));
                    }
                }
            }
            Node::Region(region) => {
                retarget(&mut region.body, inside, exits, returns);
                if let Some(els) = region.els.as_mut() {
                    retarget(els, inside, exits, returns);
                }
            }
            Node::Term(text) if return_operand(text).is_some() => {
                *returns = true;
                let value = return_operand(text)
                    .unwrap_or_default()
                    .trim_end_matches(';')
                    .trim();
                *text = if value.is_empty() {
                    "return Err(());".to_string()
                } else {
                    format!("return Err({value});")
                };
            }
            Node::Outlined(inner) => {
                for exit in &mut inner.exits {
                    if exit.via.is_none() && !inside.contains(&exit.label) {
                        exit.via = Some(code(exits, exit.label, exit.is_loop));
                    }
                }
                if inner.ret.is_some() {
                    *returns = true;
                    inner.ret_nested = true;
                }
            }
            _ => {}
        }
    }
}

/// Every label a region in `nodes` declares.
fn labels(nodes: &[Node], into: &mut HashSet<usize>) {
    for node in nodes {
        match node {
            Node::Region(region) => {
                into.insert(region.label);
                labels(&region.body, into);
                if let Some(els) = &region.els {
                    labels(els, into);
                }
            }
            Node::Outlined(inner) => labels(&inner.body, into),
            _ => {}
        }
    }
}

/// Whether `node` can sit in a closure (see the module docs).
fn is_outlinable(node: &Node) -> bool {
    let mut inside = HashSet::new();
    if matches!(node, Node::Line(_) | Node::Let(_) | Node::Term(_)) {
        return outlinable(node, &inside);
    }
    labels(std::slice::from_ref(node), &mut inside);
    outlinable(node, &inside)
}

fn outlinable(node: &Node, inside: &HashSet<usize>) -> bool {
    match node {
        Node::Line(text) => line_is_outlinable(text, inside),
        Node::Let(binding) => line_is_outlinable(binding.text(), inside),
        Node::Term(text) => {
            balanced(text)
                && jumps_stay_inside(text, inside)
                && (return_operand(text).is_some() || !has_ident(text, "return"))
        }
        Node::Br { .. } | Node::BrIf { .. } | Node::BrTable { .. } => true,
        // Not rewritten by `retarget`, so its target has to stay in the closure.
        Node::ArmBr { label, .. } => inside.contains(label),
        Node::Region(region) => {
            region.body.iter().all(|n| outlinable(n, inside))
                && region
                    .els
                    .as_ref()
                    .is_none_or(|els| els.iter().all(|n| outlinable(n, inside)))
        }
        Node::Outlined(_) => true,
        Node::Try(_) | Node::Suspend { .. } | Node::Checkpoint { .. } | Node::Switch { .. } => {
            false
        }
    }
}

/// Whether the statement `text` can sit in a closure.
fn line_is_outlinable(text: &str, inside: &HashSet<usize>) -> bool {
    balanced(text) && jumps_stay_inside(text, inside) && !has_ident(text, "return")
}

/// What follows `return` when `text` is a `return` statement of the function.
fn return_operand(text: &str) -> Option<&str> {
    text.strip_prefix("return")
        .filter(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
        .map(str::trim)
}

/// Whether the braces of `text` close: a statement that opens a block another node closes (the
/// `if` a `try` dispatch emits as several lines) cannot sit in a closure alone.
fn balanced(text: &str) -> bool {
    let (open, close) = text.bytes().fold((0usize, 0usize), |(o, c), b| match b {
        b'{' => (o + 1, c),
        b'}' => (o, c + 1),
        _ => (o, c),
    });
    open == close
}

/// Whether every `break 'lN` / `continue 'lN` written in `text` targets a label in `inside`.
fn jumps_stay_inside(text: &str, inside: &HashSet<usize>) -> bool {
    for key in ["break '", "continue '"] {
        for (at, _) in text.match_indices(key) {
            let rest = &text[at + key.len()..];
            let digits: String = rest
                .strip_prefix('l')
                .unwrap_or("")
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            match digits.parse::<usize>() {
                Ok(label) if inside.contains(&label) => {}
                _ => return false,
            }
        }
    }
    true
}

/// The names a `let` statement at the top of a node binds.
fn declared_names(node: &Node) -> Vec<String> {
    let text = match node {
        Node::Line(text) => text,
        // `let _` declares nothing.
        Node::Let(binding) => {
            return binding
                .vars()
                .filter(|var| var.name != "_")
                .map(|var| var.name.to_string())
                .collect();
        }
        _ => return Vec::new(),
    };
    let Some(rest) = text.strip_prefix("let ") else {
        return Vec::new();
    };
    let pattern = rest.split([':', '=']).next().unwrap_or("");
    let mut names = Vec::new();
    idents(pattern, &mut |id| {
        if id != "mut" {
            names.push(id.to_string());
        }
    });
    names
}

/// Call `f` with every statement text of `node` (conditions, selectors and assignments too).
fn visit_text(node: &Node, f: &mut dyn FnMut(&str)) {
    match node {
        Node::Line(text) | Node::Term(text) => f(text),
        Node::Let(binding) => f(binding.text()),
        Node::Br { .. } | Node::ArmBr { .. } => {}
        Node::BrIf { cond, assigns, .. } => {
            f(cond);
            for (var, value) in assigns {
                f(var);
                f(value);
            }
        }
        Node::BrTable { selector, arms } => {
            f(selector);
            for arm in arms {
                for (var, value) in &arm.assigns {
                    f(var);
                    f(value);
                }
            }
        }
        Node::Region(region) => {
            if let Some(cond) = &region.cond {
                f(cond);
            }
            for n in region.body.iter().chain(region.els.iter().flatten()) {
                visit_text(n, f);
            }
        }
        Node::Outlined(inner) => inner.body.iter().for_each(|n| visit_text(n, f)),
        // not outlined itself, but a name it uses is still in use
        Node::Try(t) => {
            f(&t.exc_var);
            for n in &t.body {
                visit_text(n, f);
            }
            for arm in &t.catches {
                arm.binds.iter().for_each(|b| f(b));
                arm.body.iter().for_each(|n| visit_text(n, f));
            }
        }
        Node::Suspend { .. } | Node::Checkpoint { .. } | Node::Switch { .. } => {}
    }
}

/// Call `f` with each identifier in `text`.
fn idents<'a>(text: &'a str, f: &mut dyn FnMut(&'a str)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            // not a field, method or path segment (`self.l1`, `Foo::l1`), but the end of a
            // range (`0..l1`) is a use
            let at = |back: usize| start.checked_sub(back).and_then(|p| bytes.get(p)).copied();
            let (p1, p2) = (at(1), at(2));
            let member =
                (p1 == Some(b'.') && p2 != Some(b'.')) || (p1 == Some(b':') && p2 == Some(b':'));
            if !member && &text[start..i] != "_" {
                f(&text[start..i]);
            }
        } else {
            i += 1;
        }
    }
}

fn has_ident(text: &str, wanted: &str) -> bool {
    let mut found = false;
    idents(text, &mut |id| found |= id == wanted);
    found
}

/// The rendered line count of `node`.
fn size(node: &Node) -> usize {
    match node {
        Node::Line(_) | Node::Let(_) | Node::Term(_) | Node::Br { .. } | Node::ArmBr { .. } => 1,
        Node::BrIf { assigns, .. } => 1 + assigns.len() + usize::from(!assigns.is_empty()) * 2,
        Node::BrTable { arms, .. } => 2 + arms.len(),
        Node::Region(region) => 2 + total(&region.body) + region.els.as_deref().map_or(0, total),
        Node::Outlined(inner) => 2 + total(&inner.body),
        Node::Try(_) | Node::Suspend { .. } | Node::Checkpoint { .. } | Node::Switch { .. } => 1,
    }
}

fn total(nodes: &[Node]) -> usize {
    nodes.iter().map(size).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&str> {
        let mut ids = Vec::new();
        idents(text, &mut |id| ids.push(id));
        ids
    }

    #[test]
    fn a_field_or_path_segment_is_not_a_local_but_the_end_of_a_range_is() {
        assert_eq!(found("self.l1 = Foo::l2(v3)"), ["self", "Foo", "v3"]);
        assert_eq!(found("0..l1"), ["l1"]);
        assert_eq!(found("a..=b"), ["a", "b"]);
    }

    #[test]
    fn a_discarded_let_declares_nothing() {
        let discard = Node::Line("let _ = self.r32(l0, 0);".into());
        assert!(declared_names(&discard).is_empty());
        let tuple = Node::Line("let (mut l1, l2): (i32, i32) = (0, 0);".into());
        assert_eq!(declared_names(&tuple), ["l1", "l2"]);
        assert_eq!(found("_ => {}"), Vec::<&str>::new());
    }

    #[test]
    fn only_a_return_statement_is_a_return() {
        assert!(return_operand("return;").is_some());
        assert!(return_operand("return 5i32;").is_some());
        assert!(return_operand("return (a, b);").is_some());
        assert!(return_operand("return_call_thing();").is_none());
        assert!(return_operand("panic!(\"x\");").is_none());
    }

    #[test]
    fn a_line_that_opens_a_block_is_not_balanced() {
        assert!(balanced("if x { y(); }"));
        assert!(!balanced("if __out == 1u32 {"));
        assert!(!balanced("}"));
    }
}
