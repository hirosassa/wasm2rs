//! Cross-module linking for the spec harness: `register` and imports that name
//! another module of the same `.wast` file.
//!
//! Every module of a file is a `mod g{N}` of one generated program and its `Instance` lives
//! in `main` as an `Rc<RefCell<..>>`, so a later module's `Host` can hold the instances it
//! imports from (`x{N}` fields) and forward each import to them:
//!
//! - a function import calls the exporter's `func{N}`;
//! - a global import goes through accessors added to the exporter's `mod` (the fields are
//!   private to it);
//! - a memory import lends the exporter's own `Vec<u8>` (a raw pointer: the host trait hands
//!   out `&[u8]` / `&mut Vec<u8>` borrowed from `self`, which a `RefCell` cannot do).
//!
//! What this cannot express is reported as the skip reason instead: a table (a slot holds an
//! index into the *owning* module's functions, so a table shared between modules has no
//! meaning), tags, shared memories and anything that needs a GC type check.

use std::collections::{BTreeMap, HashMap};

use super::Group;

/// What a module exports that another module can import, by export name.
#[derive(Clone, Debug)]
pub(super) enum Export {
    /// An exported function. `defined` is false for a re-exported import, which has no
    /// `func{N}` method.
    Func { index: u32, defined: bool },
    /// An exported global; `rust_ty` is `None` for a reference type.
    Global {
        index: u32,
        rust_ty: Option<&'static str>,
        mutable: bool,
        defined: bool,
    },
    /// The exported memory 0, with its declared maximum (in pages).
    Memory {
        shared: bool,
        memory64: bool,
        maximum: Option<u64>,
    },
    /// An exported table, only shared by linking the modules into one (see `linked`).
    Table { index: u32 },
    /// An exported exception tag, likewise.
    Tag { index: u32 },
    /// A further memory: not bridged.
    Other,
}

/// What the linker needs to know about a module, read from its binary.
pub(super) struct ModuleInfo {
    /// Signature of every function (imports first), as text comparable across modules.
    pub(super) func_sigs: Vec<String>,
    pub(super) exports: HashMap<String, Export>,
    /// How many functions are imports: they come first in the function index space.
    pub(super) func_imports: u32,
    /// The module defines or imports a tag: it can throw exceptions.
    pub(super) has_tags: bool,
}

fn rust_ty(ty: wasmparser::ValType) -> Option<&'static str> {
    use wasmparser::ValType;
    match ty {
        ValType::I32 => Some("i32"),
        ValType::I64 => Some("i64"),
        ValType::F32 => Some("f32"),
        ValType::F64 => Some("f64"),
        ValType::V128 => Some("u128"),
        ValType::Ref(_) => None,
    }
}

pub(super) fn func_sig(ty: &wasmparser::SubType) -> String {
    match &ty.composite_type.inner {
        wasmparser::CompositeInnerType::Func(f) => {
            format!("{:?}->{:?}", f.params(), f.results())
        }
        _ => String::new(),
    }
}

pub(super) fn module_info(wasm: &[u8]) -> ModuleInfo {
    use wasmparser::{ExternalKind, Payload, TypeRef};
    let mut type_sigs: Vec<String> = Vec::new();
    let mut func_sigs: Vec<String> = Vec::new();
    let mut func_imports = 0u32;
    // (value type, mutable, defined) of every global; `shared` of every memory.
    let mut globals: Vec<(wasmparser::ValType, bool, bool)> = Vec::new();
    let mut memories: Vec<(bool, bool, Option<u64>)> = Vec::new();
    let mut exports = HashMap::new();
    let mut has_tags = false;
    for payload in wasmparser::Parser::new(0)
        .parse_all(wasm)
        .filter_map(Result::ok)
    {
        match payload {
            Payload::TypeSection(reader) => {
                for group in reader.into_iter().flatten() {
                    type_sigs.extend(group.types().map(func_sig));
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader.into_imports().flatten() {
                    match import.ty {
                        TypeRef::Func(t) | TypeRef::FuncExact(t) => {
                            func_sigs.push(type_sigs.get(t as usize).cloned().unwrap_or_default());
                            func_imports += 1;
                        }
                        TypeRef::Global(g) => globals.push((g.content_type, g.mutable, false)),
                        TypeRef::Memory(m) => memories.push((m.shared, m.memory64, m.maximum)),
                        TypeRef::Tag(_) => has_tags = true,
                        _ => {}
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for t in reader.into_iter().flatten() {
                    func_sigs.push(type_sigs.get(t as usize).cloned().unwrap_or_default());
                }
            }
            Payload::TagSection(_) => has_tags = true,
            Payload::MemorySection(reader) => {
                memories.extend(
                    reader
                        .into_iter()
                        .flatten()
                        .map(|m| (m.shared, m.memory64, m.maximum)),
                );
            }
            Payload::GlobalSection(reader) => {
                for g in reader.into_iter().flatten() {
                    globals.push((g.ty.content_type, g.ty.mutable, true));
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader.into_iter().flatten() {
                    let index = export.index;
                    let value = match export.kind {
                        ExternalKind::Func | ExternalKind::FuncExact => Export::Func {
                            index,
                            defined: index >= func_imports,
                        },
                        ExternalKind::Global => {
                            let (ty, mutable, defined) = globals
                                .get(index as usize)
                                .copied()
                                .unwrap_or((wasmparser::ValType::I32, false, false));
                            Export::Global {
                                index,
                                rust_ty: rust_ty(ty),
                                mutable,
                                defined,
                            }
                        }
                        ExternalKind::Memory if index == 0 => {
                            let (shared, memory64, maximum) =
                                memories.first().copied().unwrap_or_default();
                            Export::Memory {
                                shared,
                                memory64,
                                maximum,
                            }
                        }
                        ExternalKind::Table => Export::Table { index },
                        ExternalKind::Tag => Export::Tag { index },
                        _ => Export::Other,
                    };
                    exports.insert(export.name.to_string(), value);
                }
            }
            _ => {}
        }
    }
    ModuleInfo {
        func_sigs,
        exports,
        func_imports,
        has_tags,
    }
}

/// The imports of one module that were resolved against other modules of the file.
#[derive(Default)]
pub(super) struct Links {
    /// Exporter group -> its qualified `Instance` type: the `Host` holds each as `x{N}`.
    pub(super) exporters: BTreeMap<usize, String>,
    /// Function import index -> (exporter, exported function index, exporter is stateful).
    funcs: HashMap<usize, (usize, u32, bool)>,
    /// `Imports` method name -> body, for globals and the memory.
    bodies: HashMap<String, String>,
    /// The imported memory's maximum is the exporter's, reported through `memory_max_pages`.
    pub(super) memory_max: Option<Option<u64>>,
    /// Accessors to add to an exporter's `mod`: (group, name, code).
    pub(super) bridges: Vec<(usize, String, String)>,
}

impl Links {
    /// The body of the `Imports` method `name`, whose declaration is `decl`
    /// (`fn import0(&mut self, a0: i32) -> i32`), if the import is linked.
    pub(super) fn body(&self, name: &str, decl: &str) -> Option<String> {
        if let Some(body) = self.bodies.get(name) {
            return Some(body.clone());
        }
        let index = name.strip_prefix("import")?.parse::<usize>().ok()?;
        let &(exporter, func, stateful) = self.funcs.get(&index)?;
        let args = decl
            .split_once('(')
            .and_then(|(_, rest)| rest.rsplit_once(')'))
            .map(|(params, _)| params)
            .unwrap_or_default()
            .split(',')
            .filter_map(|p| p.split_once(':').map(|(name, _)| name.trim().to_string()))
            .collect::<Vec<_>>()
            .join(", ");
        Some(if stateful {
            format!("self.x{exporter}.borrow_mut().func{func}({args})")
        } else {
            format!("super::g{exporter}::func{func}({args})")
        })
    }
}

/// The module being linked: its type signatures and how many of each import it has seen.
pub(super) struct ImportCursor<'a> {
    pub(super) type_sigs: &'a [String],
    pub(super) funcs: usize,
    pub(super) globals: usize,
}

/// Qualified `Instance` type of group `exporter` as seen from a sibling `mod`.
fn qualified_instance(exporter: usize, group: &Group) -> String {
    if group.instance_ty == "Instance" {
        format!("super::g{exporter}::Instance")
    } else {
        format!("super::g{exporter}::Instance<super::g{exporter}::Host>")
    }
}

/// Resolve `import` (module `M`, name `f`) against the registered group named `M`, recording
/// the host forwarding in `links`. `Err` is the reason the import cannot be replayed.
pub(super) fn resolve_import(
    import: &wasmparser::Import<'_>,
    cursor: &mut ImportCursor<'_>,
    registry: &HashMap<String, usize>,
    groups: &[Group],
    links: &mut Links,
) -> Result<(), String> {
    use wasmparser::TypeRef;
    let what = format!("{}.{}", import.module, import.name);
    // The cursor advances for every import, so a rejected one still counts.
    let func_index = cursor.funcs;
    let global_index = cursor.globals;
    match import.ty {
        TypeRef::Func(_) | TypeRef::FuncExact(_) => cursor.funcs += 1,
        TypeRef::Global(_) => cursor.globals += 1,
        _ => {}
    }
    let &exporter = registry.get(import.module).ok_or_else(|| {
        format!("module has imports: {what} is not a registered module (or it was skipped)")
    })?;
    let group = groups
        .get(exporter)
        .ok_or_else(|| format!("import {what}: unknown module"))?;
    if group.alias_of.is_some() {
        return Err(format!(
            "import {what}: the module is part of a linked instance, which an instantiation check cannot import from"
        ));
    }
    let export = group
        .exports
        .get(import.name)
        .ok_or_else(|| format!("import {what}: not exported"))?;
    match (import.ty, export) {
        (TypeRef::Func(t) | TypeRef::FuncExact(t), &Export::Func { index, defined }) => {
            if !defined {
                return Err(format!("import {what}: re-exports an imported function"));
            }
            // `Wasm2RsException` is a type of each generated module, so an exception thrown
            // by another module is not one to the importer: its `catch` and `catch_all`
            // would not see it.
            if group.has_tags {
                return Err(format!(
                    "import {what}: exceptions do not cross a module boundary"
                ));
            }
            let want = cursor.type_sigs.get(t as usize);
            let have = group.func_sigs.get(index as usize);
            if want != have {
                return Err(format!("import {what}: function type differs"));
            }
            links
                .funcs
                .insert(func_index, (exporter, index, group.stateful));
            note_exporter(links, exporter, group);
            Ok(())
        }
        (
            TypeRef::Global(g),
            &Export::Global {
                index,
                rust_ty: Some(ty),
                mutable,
                defined,
            },
        ) => {
            if !defined {
                return Err(format!("import {what}: re-exports an imported global"));
            }
            if rust_ty(g.content_type) != Some(ty) || g.mutable != mutable {
                return Err(format!("import {what}: global type differs"));
            }
            let get = format!("__get_g{index}");
            links.bridges.push((
                exporter,
                get.clone(),
                format!(
                    "pub fn {get}(i: &{}) -> {ty} {{ i.g{index} }}",
                    group.instance_ty
                ),
            ));
            links.bodies.insert(
                format!("get_global{global_index}"),
                format!("super::g{exporter}::{get}(&self.x{exporter}.borrow())"),
            );
            if mutable {
                let set = format!("__set_g{index}");
                links.bridges.push((
                    exporter,
                    set.clone(),
                    format!(
                        "pub fn {set}(i: &mut {}, v: {ty}) {{ i.g{index} = v; }}",
                        group.instance_ty
                    ),
                ));
                links.bodies.insert(
                    format!("set_global{global_index}"),
                    format!("super::g{exporter}::{set}(&mut self.x{exporter}.borrow_mut(), v);"),
                );
            }
            note_exporter(links, exporter, group);
            Ok(())
        }
        (TypeRef::Global(_), Export::Global { rust_ty: None, .. }) => {
            Err(format!("import {what}: reference-typed global"))
        }
        (
            TypeRef::Memory(m),
            &Export::Memory {
                shared,
                memory64,
                maximum,
            },
        ) => {
            if m.shared || shared || m.memory64 != memory64 {
                return Err(format!("import {what}: shared or mixed-width memory"));
            }
            if links.bodies.contains_key("memory") {
                return Err(format!("import {what}: more than one memory import"));
            }
            // `memory.grow` is bounded by the exporter's maximum, not the importer's declared one.
            links.memory_max = Some(maximum);
            // The exporter's `Vec<u8>` is lent through a raw pointer (see the module docs).
            links.bodies.insert(
                "memory".into(),
                format!("unsafe {{ &*(*self.x{exporter}.as_ptr()).memory() }}"),
            );
            links.bodies.insert(
                "memory_mut".into(),
                format!("unsafe {{ (*self.x{exporter}.as_ptr()).memory() }}"),
            );
            note_exporter(links, exporter, group);
            Ok(())
        }
        (TypeRef::Table(_), _) => Err(format!(
            "import {what}: a table shared between modules is not supported"
        )),
        (TypeRef::Tag(_), _) => Err(format!("import {what}: tags are not supported")),
        _ => Err(format!("import {what}: kind mismatch")),
    }
}

/// A stateless exporter has no instance to hold: its functions are free functions.
fn note_exporter(links: &mut Links, exporter: usize, group: &Group) {
    if !group.stateful {
        return;
    }
    links
        .exporters
        .entry(exporter)
        .or_insert_with(|| qualified_instance(exporter, group));
}
