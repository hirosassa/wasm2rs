//! Replaying what `link` cannot bridge by linking the modules into one instance.
//!
//! A table slot is an index into the functions of the module that owns the table, and
//! `Wasm2RsException` is a type of each generated module, so a table or an exception tag shared
//! between two instances has no meaning in the generated code. The linker of `src/link.rs` merges
//! modules into one (one function, table and tag space), where it does: a module that imports a
//! tag, or a function of a module that throws, is replayed as one program together
//! with the modules it imports from, and so is every module that imports from any of those.
//!
//! The providers are instantiated again inside the linked instance, so what they did before
//! the link (earlier assertions ran on their own instance) is not carried over. Later calls on
//! them, and on the module itself, run on the linked instance: each module of it is an alias
//! group whose `funcs` holds its exports' function indices in the linked module.
//!
//! This is link semantics, not instance semantics: modules that share a table are one
//! instance, so what is not expressible this way (a module instantiated twice, its start
//! function trapping after a provider's side effects) is skipped by the checks below or by
//! the linker's own refusals.

use std::collections::{HashMap, HashSet};

use wasm2rs::{LinkImportSources, LinkSource, LinkedModule};
use wasmparser::TypeRef;

use super::link::{Export, module_info};
use super::{Group, NO_TYPED_TRAP, NULL_REF_HELPER, TRAP_HELPER, TYPED_TRAP};

/// One module of a carrier group: its binary and, by import module name, the position of the
/// member that provides it.
pub(super) struct Member {
    wasm: Vec<u8>,
    providers: HashMap<String, usize>,
}

/// The registered groups a module imports from, by import module name.
pub(super) fn providers_of(
    wasm: &[u8],
    registry: &HashMap<String, usize>,
) -> HashMap<String, usize> {
    super::imported_modules(wasm)
        .into_iter()
        .filter_map(|name| registry.get(&name).map(|&g| (name, g)))
        .collect()
}

/// `providers` in group order, so the members (and the order their start functions run) do
/// not depend on the hash order.
fn in_group_order(providers: &HashMap<String, usize>) -> Vec<(&String, usize)> {
    let mut list: Vec<_> = providers.iter().map(|(n, &g)| (n, g)).collect();
    list.sort_by_key(|&(_, g)| g);
    list
}

/// Whether the module needs the linker: it imports a tag, or a function of a module
/// that throws, or anything of a module that is itself replayed linked.
pub(super) fn needs_link(wasm: &[u8], registry: &HashMap<String, usize>, groups: &[Group]) -> bool {
    wasmparser::Parser::new(0)
        .parse_all(wasm)
        .filter_map(Result::ok)
        .filter_map(|payload| match payload {
            wasmparser::Payload::ImportSection(reader) => Some(reader),
            _ => None,
        })
        .flat_map(|reader| reader.into_imports().flatten())
        .any(|import| {
            let Some(group) = registry.get(import.module).and_then(|&g| groups.get(g)) else {
                return false;
            };
            group.alias_of.is_some()
                || match import.ty {
                    TypeRef::Table(_) | TypeRef::Tag(_) => true,
                    TypeRef::Func(_) | TypeRef::FuncExact(_) => group.has_tags,
                    _ => false,
                }
        })
}

/// The modules to link, providers before what imports them.
#[derive(Default)]
struct Collected {
    members: Vec<Member>,
    /// Group -> its member position.
    at: HashMap<usize, usize>,
}

/// Add group `g` (after what it imports from) and return its member position. A group that is
/// already part of a carrier brings all of that carrier's modules, so they keep sharing one
/// instance.
fn collect(g: usize, groups: &[Group], c: &mut Collected) -> usize {
    if let Some(&m) = c.at.get(&g) {
        return m;
    }
    let group = &groups[g];
    if let Some((carrier, _)) = group.alias_of {
        let mut position: Vec<usize> = Vec::new();
        for member in &groups[carrier].members {
            // A member's providers come before it in the carrier.
            let providers = member
                .providers
                .iter()
                .map(|(name, &p)| (name.clone(), position[p]))
                .collect();
            c.members.push(Member {
                wasm: member.wasm.clone(),
                providers,
            });
            position.push(c.members.len() - 1);
        }
        for (other, group) in groups.iter().enumerate() {
            if let Some((c2, k)) = group.alias_of
                && c2 == carrier
            {
                c.at.insert(other, position[k]);
            }
        }
        return c.at[&g];
    }
    let mut providers = HashMap::new();
    for (name, p) in in_group_order(&group.providers) {
        providers.insert(name.clone(), collect(p, groups, c));
    }
    c.members.push(Member {
        wasm: group.wasm.clone(),
        providers,
    });
    let m = c.members.len() - 1;
    c.at.insert(g, m);
    m
}

/// What provides each import of `member`, from the exports of the modules before it.
fn sources_of(
    member: &Member,
    exports: &[HashMap<String, Export>],
) -> Result<LinkImportSources, String> {
    let mut sources = LinkImportSources::default();
    for payload in wasmparser::Parser::new(0).parse_all(&member.wasm) {
        let Ok(wasmparser::Payload::ImportSection(reader)) = payload else {
            continue;
        };
        for import in reader.into_imports().flatten() {
            let what = format!("{}.{}", import.module, import.name);
            let &module = member.providers.get(import.module).ok_or_else(|| {
                format!("import {what}: not a registered module, the linked modules cannot reach the host")
            })?;
            let export = exports
                .get(module)
                .and_then(|e| e.get(import.name))
                .ok_or_else(|| format!("import {what}: not exported"))?;
            match (import.ty, export) {
                (TypeRef::Func(_) | TypeRef::FuncExact(_), &Export::Func { index, .. }) => {
                    sources.funcs.push(LinkSource::Func { module, index });
                }
                (TypeRef::Global(_), &Export::Global { index, .. }) => {
                    sources.globals.push(LinkSource::Global { module, index });
                }
                (TypeRef::Memory(_), Export::Memory { .. }) => {
                    sources.memory = Some(LinkSource::Memory { module, index: 0 });
                }
                (TypeRef::Table(_), &Export::Table { index }) => {
                    sources.tables.push(LinkSource::Table { module, index });
                }
                (TypeRef::Tag(_), &Export::Tag { index }) => {
                    sources.tags.push(LinkSource::Tag { module, index });
                }
                _ => return Err(format!("import {what}: kind mismatch")),
            }
        }
    }
    Ok(sources)
}

/// The alias group of a module of a carrier, with the group that stood for the module before.
pub(super) type Alias = (Option<usize>, Group);

/// A carrier group, and the alias group of each module it stands for: `(group that stood for
/// the module, its alias)`. The last one is the module that was defined.
pub(super) struct Linked {
    pub(super) carrier: Group,
    pub(super) aliases: Vec<Alias>,
}

/// Link module `wasm` with everything it imports from (see the module docs). `module` is the
/// name of the carrier's `mod`.
pub(super) fn start_linked(
    wasm: Vec<u8>,
    module: &str,
    carrier_index: usize,
    registry: &HashMap<String, usize>,
    groups: &[Group],
) -> Result<Linked, String> {
    let mut collected = Collected::default();
    let mut providers = HashMap::new();
    for (name, g) in in_group_order(&providers_of(&wasm, registry)) {
        providers.insert(name.clone(), collect(g, groups, &mut collected));
    }
    // What imports from a module that is linked now would keep the instance it replaces, so it
    // is linked too, and so on.
    while let Some(dependent) = groups.iter().enumerate().position(|(i, g)| {
        g.alias_of.is_none()
            && g.trap.is_none()
            && !collected.at.contains_key(&i)
            && g.providers.values().any(|p| collected.at.contains_key(p))
    }) {
        collect(dependent, groups, &mut collected);
    }
    // The providers start afresh in the linked instance: what earlier calls did to them is lost.
    if let Some(&dirty) = collected.at.keys().find(|&&g| groups[g].dirty) {
        return Err(format!(
            "an earlier call changed the state of a module it imports from (group {dirty}), which the linked instance would not have"
        ));
    }
    let mut members = collected.members;
    members.push(Member {
        wasm: wasm.clone(),
        providers,
    });

    let infos: Vec<_> = members.iter().map(|m| module_info(&m.wasm)).collect();
    let mut mutating: Vec<HashSet<String>> = Vec::new();
    for member in &members {
        let set = mutating_exports(&member.wasm, false, |module, name| {
            member
                .providers
                .get(module)
                .is_some_and(|&p| mutating[p].contains(name))
        });
        mutating.push(set);
    }
    let exports: Vec<_> = infos.iter().map(|i| i.exports.clone()).collect();
    let mut modules = Vec::new();
    for (j, (member, info)) in members.iter().zip(&infos).enumerate() {
        let carried = if j == 0 {
            Vec::new()
        } else {
            info.exports
                .iter()
                .filter(|(_, e)| matches!(e, Export::Func { .. }))
                .map(|(name, _)| (name.clone(), carried_name(j, name)))
                .collect()
        };
        modules.push(LinkedModule {
            wasm: &member.wasm,
            sources: sources_of(member, &exports)?,
            carried,
        });
    }
    let (generated, linked_exports) =
        wasm2rs::transpile_linked_modules(&modules, &super::spec_options())
            .map_err(|e| format!("link failed: {e:?}"))?;
    let by_name: HashMap<&str, u32> = linked_exports
        .iter()
        .map(|(name, index)| (name.as_str(), *index))
        .collect();

    let stateful = generated.contains("pub struct Instance");
    let mut prelude = String::from(TRAP_HELPER);
    prelude.push_str(if generated.contains("enum Wasm2RsTrap") {
        TYPED_TRAP
    } else {
        NO_TYPED_TRAP
    });
    prelude.push_str(NULL_REF_HELPER);
    let instance_ty = "Instance";
    let carrier = Group {
        wasm,
        stateful,
        ctor: stateful.then(|| format!("{module}::Instance::new()")),
        instance_ty,
        funcs: HashMap::new(),
        exports: HashMap::new(),
        func_sigs: Vec::new(),
        func_imports: 0,
        has_tags: false,
        prelude,
        bridges: Default::default(),
        location: String::new(),
        trap: None,
        tainted: false,
        imports_from: Vec::new(),
        providers: HashMap::new(),
        linked_code: Some(generated),
        alias_of: None,
        mutating: HashSet::new(),
        dirty: false,
        members,
    };

    let mut aliases = Vec::new();
    let replaced: HashMap<usize, usize> = collected.at.iter().map(|(&g, &m)| (m, g)).collect();
    for (j, info) in infos.into_iter().enumerate() {
        let funcs = info
            .exports
            .iter()
            .filter(|(_, e)| matches!(e, Export::Func { .. }))
            .filter_map(|(name, _)| {
                let key = if j == 0 {
                    name.clone()
                } else {
                    carried_name(j, name)
                };
                by_name.get(key.as_str()).map(|&i| (name.clone(), i))
            })
            .collect();
        aliases.push((
            replaced.get(&j).copied(),
            Group {
                wasm: Vec::new(),
                stateful,
                ctor: None,
                instance_ty,
                funcs,
                exports: HashMap::new(),
                // Only a plain group is a provider of the bridge path (`needs_link`).
                func_sigs: Vec::new(),
                func_imports: 0,
                has_tags: false,
                prelude: String::new(),
                bridges: Default::default(),
                location: String::new(),
                trap: None,
                tainted: false,
                imports_from: Vec::new(),
                providers: HashMap::new(),
                linked_code: None,
                alias_of: Some((carrier_index, j)),
                mutating: mutating[j].clone(),
                dirty: false,
                members: Vec::new(),
            },
        ));
    }
    Ok(Linked { carrier, aliases })
}

fn carried_name(member: usize, name: &str) -> String {
    format!("m{member}_{name}")
}

/// The exports of a module whose call may change state that another module (or a later call)
/// can see: a store, a `global.set`, a table or memory update, a call of an import, or a call
/// of such a function. `call_indirect` counts when the table can hold a function that does:
/// every function the module can take the address of (a `plain` module's table holds nothing
/// else; a module already part of a carrier may share its table, so any `call_indirect` counts).
/// An imported function counts when `import_mutates(module, name)` says so (the host's do not).
pub(super) fn mutating_exports(
    wasm: &[u8],
    plain: bool,
    import_mutates: impl Fn(&str, &str) -> bool,
) -> HashSet<String> {
    use wasmparser::{ExternalKind, Operator, Payload};
    let mut imported_funcs: Vec<(String, String)> = Vec::new();
    // A table that is neither imported nor exported holds only this module's functions.
    let mut shared_table = false;
    let mut bodies: Vec<(Vec<usize>, bool, bool)> = Vec::new();
    let mut taken: Vec<usize> = Vec::new();
    let mut exports: Vec<(String, usize)> = Vec::new();
    for payload in wasmparser::Parser::new(0)
        .parse_all(wasm)
        .filter_map(Result::ok)
    {
        match payload {
            Payload::ImportSection(reader) => {
                for import in reader.into_imports().flatten() {
                    match import.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => {
                            imported_funcs
                                .push((import.module.to_string(), import.name.to_string()));
                        }
                        TypeRef::Table(_) => shared_table = true,
                        _ => {}
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader.into_iter().flatten() {
                    match export.kind {
                        ExternalKind::Func | ExternalKind::FuncExact => {
                            exports.push((export.name.to_string(), export.index as usize));
                        }
                        ExternalKind::Table => shared_table = true,
                        _ => {}
                    }
                }
            }
            Payload::ElementSection(reader) => {
                for element in reader.into_iter().flatten() {
                    match element.items {
                        wasmparser::ElementItems::Functions(funcs) => {
                            taken.extend(funcs.into_iter().flatten().map(|f| f as usize));
                        }
                        wasmparser::ElementItems::Expressions(_, exprs) => {
                            for expr in exprs.into_iter().flatten() {
                                for op in expr.get_operators_reader().into_iter().flatten() {
                                    if let Operator::RefFunc { function_index } = op {
                                        taken.push(function_index as usize);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Payload::GlobalSection(reader) => {
                for global in reader.into_iter().flatten() {
                    for op in global
                        .init_expr
                        .get_operators_reader()
                        .into_iter()
                        .flatten()
                    {
                        if let Operator::RefFunc { function_index } = op {
                            taken.push(function_index as usize);
                        }
                    }
                }
            }
            Payload::TableSection(reader) => {
                for table in reader.into_iter().flatten() {
                    if let wasmparser::TableInit::Expr(expr) = table.init {
                        for op in expr.get_operators_reader().into_iter().flatten() {
                            if let Operator::RefFunc { function_index } = op {
                                taken.push(function_index as usize);
                            }
                        }
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let (mut calls, mut own, mut indirect) = (Vec::new(), false, false);
                for op in body
                    .get_operators_reader()
                    .into_iter()
                    .flat_map(|r| r.into_iter().flatten())
                {
                    match op {
                        Operator::Call { function_index }
                        | Operator::ReturnCall { function_index } => {
                            calls.push(function_index as usize);
                        }
                        Operator::RefFunc { function_index } => taken.push(function_index as usize),
                        Operator::CallIndirect { .. } | Operator::ReturnCallIndirect { .. } => {
                            indirect = true;
                        }
                        // A function reference can come from anywhere (a global, an import).
                        Operator::CallRef { .. } | Operator::ReturnCallRef { .. } => own = true,
                        other => {
                            let name = format!("{other:?}");
                            own |= ["Store", "Rmw", "Cmpxchg"].iter().any(|n| name.contains(n))
                                || [
                                    "GlobalSet",
                                    "TableSet",
                                    "TableGrow",
                                    "TableFill",
                                    "TableCopy",
                                    "TableInit",
                                    "ElemDrop",
                                    "DataDrop",
                                    "MemoryGrow",
                                    "MemoryFill",
                                    "MemoryCopy",
                                    "MemoryInit",
                                    "StructSet",
                                    "ArraySet",
                                    "ArrayFill",
                                    "ArrayCopy",
                                    "ArrayInit",
                                ]
                                .iter()
                                .any(|n| name.starts_with(n));
                        }
                    }
                }
                bodies.push((calls, own, indirect));
            }
            _ => {}
        }
    }
    let imported = imported_funcs.len();
    let plain = plain || !shared_table;
    let mut mutates: Vec<bool> = imported_funcs
        .iter()
        .map(|(module, name)| import_mutates(module, name))
        .chain(bodies.iter().map(|(_, own, _)| *own))
        .collect();
    loop {
        let mut changed = false;
        for (k, (calls, _, indirect)) in bodies.iter().enumerate() {
            let f = imported + k;
            if mutates[f] {
                continue;
            }
            let reaches = |g: &usize| mutates.get(*g).copied().unwrap_or(true);
            if calls.iter().any(reaches) || (*indirect && (!plain || taken.iter().any(reaches))) {
                mutates[f] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    exports
        .into_iter()
        .filter(|(_, f)| mutates.get(*f).copied().unwrap_or(true))
        .map(|(name, _)| name)
        .collect()
}
