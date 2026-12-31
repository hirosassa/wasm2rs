//! The WASI and helper methods of `impl Instance`.

use super::Layout;
use super::threads::{pthread_create_js_lines, thread_spawn_lines};
use crate::codegen::helpers::{HELPER_ORDER, helper_lines, shared_helper_lines};
use crate::codegen::wasi::{
    WasiAccess, confine_lines, guest_range_lines, iov_loop_lines, poll_files_lines,
    raises_typed_memory_trap,
};
use crate::codegen::{Helper, ImportInfo, WasiFn};
use std::collections::HashSet;

/// The native WASI functions as inherent methods backed by `self.mem()`, each
/// recognised kind emitted once in first-import order.
pub(super) fn wasi_method_lines(
    imports: &[ImportInfo],
    layout: &Layout,
    shared: bool,
    memory64: bool,
    typed_trap_type: bool,
    typed_traps: bool,
    epoch: bool,
) -> Vec<String> {
    let typed = raises_typed_memory_trap(imports, typed_traps);
    let wasi_files = layout.wasi_files;
    let access = WasiAccess {
        shared_memory: shared,
        locked_fds: layout.wasi_threads && wasi_files,
        wide: memory64,
        epoch,
        typed,
    };
    let mut inner: Vec<String> = Vec::new();
    let mut wasi_emitted: Vec<WasiFn> = Vec::new();
    if imports
        .iter()
        .any(|im| im.wasi.is_some_and(WasiFn::confines_path))
    {
        inner.extend(confine_lines());
    }
    if imports.iter().any(|im| im.wasi.is_some()) {
        inner.extend(guest_range_lines(typed));
    }
    if imports
        .iter()
        .any(|im| im.wasi.is_some_and(WasiFn::uses_iov_loops))
    {
        inner.push(String::new());
        inner.extend(iov_loop_lines(wasi_files, access));
    }
    if wasi_files && imports.iter().any(|im| im.wasi == Some(WasiFn::PollOneoff)) {
        inner.push(String::new());
        inner.extend(poll_files_lines());
    }
    for im in imports {
        if let Some(w) = im.wasi
            && !wasi_emitted.contains(&w)
        {
            wasi_emitted.push(w);
            inner.push(String::new());
            // `thread_spawn_lines` clones the `Arc` itself rather than locking it.
            let body = if w == WasiFn::ThreadSpawn {
                thread_spawn_lines(layout, typed_trap_type)
            } else if w == WasiFn::PthreadCreateJs {
                pthread_create_js_lines(layout, typed_trap_type)
            } else {
                w.lines(wasi_files, access)
            };
            inner.extend(body);
        }
    }
    inner
}

/// The used memory-access helper methods, grouped by memory index (0 first, so
/// the historic single-memory helpers keep their position) then in the canonical
/// `HELPER_ORDER` within each memory. A shared module (single memory 0) emits
/// the variants that lock `self.memory.bytes()` instead of borrowing.
pub(super) fn helper_method_lines(
    used: &HashSet<(Helper, u32)>,
    memories: &[crate::codegen::MemInfo],
    memory_shared: bool,
    unsafe_memory: bool,
    typed_traps: bool,
) -> Vec<String> {
    let mut inner: Vec<String> = Vec::new();
    let mut mem_indices: Vec<u32> = used.iter().map(|(_, mem)| *mem).collect();
    mem_indices.sort_unstable();
    mem_indices.dedup();
    for mem in mem_indices {
        for helper in HELPER_ORDER {
            if used.contains(&(helper, mem)) {
                inner.push(String::new());
                // Table helpers touch no memory, so a shared module renders them
                // like any other (needed to type their traps); without
                // `typed_traps` they keep the shared path, unchanged.
                let table_helper = matches!(helper, Helper::TableCopy | Helper::TableFill);
                if memory_shared && !(typed_traps && table_helper) {
                    // The shared-memory backend reads `self.memory.bytes()` per
                    // body; unchecked access is not wired through it, so
                    // `unsafe_memory` does not apply to a shared memory.
                    inner.extend(shared_helper_lines(helper));
                } else {
                    // `memories` is the same index-ordered sequence `ctx.memory.is64`
                    // is derived from; each memory's `memory.grow` is bounded by
                    // its own maximum.
                    let info = memories.get(mem as usize);
                    let is64 = info.is_some_and(|m| m.memory64);
                    let max_pages = info.and_then(|m| m.max_pages);
                    let host_max = info.is_some_and(|m| m.host_max);
                    inner.extend(helper_lines(
                        helper,
                        mem,
                        max_pages,
                        host_max,
                        unsafe_memory,
                        typed_traps,
                        is64,
                    ));
                }
            }
        }
    }
    inner
}
