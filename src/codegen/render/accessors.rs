//! The `memory`/`table` accessor methods of `impl Instance`.

use crate::TranspileError;
use crate::codegen::helpers::table_accessor;
use crate::codegen::{ModuleCtx, ModuleParts, host_memory_methods, index_u32, table_elem_rust};

/// The host API of `TranspileOptions::fuel`: set, refill (saturating) and read the budget.
pub(super) fn fuel_accessor_lines() -> Vec<String> {
    [
        "",
        "pub fn set_fuel(&mut self, fuel: u64) { self.fuel = fuel; }",
        "pub fn add_fuel(&mut self, fuel: u64) { self.fuel = self.fuel.saturating_add(fuel); }",
        "pub fn fuel(&self) -> u64 { self.fuel }",
    ]
    .map(str::to_string)
    .to_vec()
}

/// The host API of `TranspileOptions::epoch`: the shared counter, its bump, and the deadline.
pub(super) fn epoch_accessor_lines() -> Vec<String> {
    [
        "",
        "pub fn epoch(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> { self.epoch.clone() }",
        "pub fn bump_epoch(&self) { self.epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }",
        "pub fn set_epoch_deadline(&mut self, deadline: u64) { self.epoch_deadline = deadline; }",
        "pub fn epoch_deadline(&self) -> u64 { self.epoch_deadline }",
    ]
    .map(str::to_string)
    .to_vec()
}

/// The uniform memory accessors (`mem`/`mem_mut`/`memory` for memory 0, then
/// `mem{i}`/`mem{i}_mut`/`memory{i}`), so the load/store/bulk helpers read the
/// same regardless of whether a memory is defined (a field) or imported (lent by
/// the host). A shared module emits none of these — its helpers use
/// `self.memory.bytes()` directly — so the accessor set is empty there.
pub(super) fn memory_accessor_lines(
    parts: &ModuleParts<'_>,
    ctx: &ModuleCtx<'_>,
) -> Result<Vec<String>, TranspileError> {
    let mut inner: Vec<String> = Vec::new();
    for (i, m) in parts
        .memories
        .iter()
        .enumerate()
        .filter(|_| !ctx.memory.shared)
    {
        let (get, get_mut, pub_get) = if i == 0 {
            (
                "mem".to_string(),
                "mem_mut".to_string(),
                "memory".to_string(),
            )
        } else {
            (
                format!("mem{i}"),
                format!("mem{i}_mut"),
                format!("memory{i}"),
            )
        };
        let (borrow, borrow_mut) = if m.host_lent() {
            let (host_get, host_get_mut, _) = host_memory_methods(index_u32(i)?);
            (
                format!("self.imports.{host_get}()"),
                format!("self.imports.{host_get_mut}()"),
            )
        } else {
            let field = if i == 0 {
                "memory".to_string()
            } else {
                format!("memory{i}")
            };
            (format!("&self.{field}"), format!("&mut self.{field}"))
        };
        inner.push(String::new());
        inner.push(format!("fn {get}(&self) -> &[u8] {{ {borrow} }}"));
        inner.push(format!(
            "fn {get_mut}(&mut self) -> &mut Vec<u8> {{ {borrow_mut} }}"
        ));
        // Public accessor so a host embedding this `Instance` can marshal bytes
        // into and out of linear memory (e.g. write an RPC request buffer and
        // read the response). `&mut` covers both reads and writes since a host
        // driving the module already holds it mutably.
        inner.push(format!(
            "pub fn {pub_get}(&mut self) -> &mut Vec<u8> {{ {borrow_mut} }}"
        ));
    }
    Ok(inner)
}

/// The uniform table accessors (`table`/`table_mut`), mirroring the memory ones:
/// a defined table is a field, an imported one is lent by the host through the
/// `Imports` trait. Empty when the module declares no table.
pub(super) fn table_accessor_lines(
    parts: &ModuleParts<'_>,
    ctx: &ModuleCtx<'_>,
) -> Result<Vec<String>, TranspileError> {
    let mut inner: Vec<String> = Vec::new();
    for (i, t) in parts
        .table
        .into_iter()
        .chain(parts.extra_tables)
        .enumerate()
    {
        let (get, get_mut) = table_accessor(index_u32(i)?);
        let (borrow, borrow_mut) = if t.imported {
            (
                format!("self.imports.{get}()"),
                format!("self.imports.{get_mut}()"),
            )
        } else {
            (format!("&self.{get}"), format!("&mut self.{get}"))
        };
        inner.push(String::new());
        let elem = table_elem_rust(t.element, ctx.type_kinds);
        inner.push(format!("fn {get}(&self) -> &[{elem}] {{ {borrow} }}"));
        inner.push(format!(
            "fn {get_mut}(&mut self) -> &mut Vec<{elem}> {{ {borrow_mut} }}"
        ));
    }
    Ok(inner)
}
