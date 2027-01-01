//! Segment statics and the zero-edge trimming of active data segments.

use crate::codegen::{
    DATA_FILE_MIN_BYTES, DataFiles, DataSegment, ElemSegment, ModuleParts, SegOffset,
    data_include_line, data_static_line,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;

/// The part of an active data segment that is actually copied: `bytes` is the
/// segment without its leading and trailing zeros, `start` its offset into the
/// segment. An empty `bytes` means nothing needs copying at all.
pub(super) struct TrimmedData<'a> {
    pub(super) start: usize,
    pub(super) bytes: &'a [u8],
}

/// Which active data segments can skip their zero edges, indexed like
/// `parts.data` (`None` = copy the whole segment).
///
/// A segment's zeros are only unobservable when they land on the fresh,
/// zero-filled buffer of a memory the module creates, so a host-owned
/// (imported or shared) memory is never trimmed, nor is a linked module's
/// segment applied after an earlier module's start function, which may have
/// written anywhere. The segment must also lie
/// fully inside that buffer (a segment that overruns it has to keep trapping at
/// instantiation, however many of its bytes are zero), have a constant offset,
/// and no earlier segment of the same memory may overlap it or have an unknown
/// offset (a later zero must still overwrite an earlier byte).
pub(super) fn trimmed_data<'a>(parts: &ModuleParts<'a>) -> Vec<Option<TrimmedData<'a>>> {
    let mut written: HashMap<u32, WrittenSpans> = HashMap::new();
    let mut unknown: HashSet<u32> = HashSet::new();
    let after_start: Vec<_> = parts
        .linked
        .iter()
        .skip_while(|part| part.start.is_none())
        .skip(1)
        .map(|part| &part.data)
        .collect();
    parts
        .data
        .iter()
        .enumerate()
        .map(|(d, seg)| {
            let base = match seg.offset.as_ref()? {
                SegOffset::Const(value) => *value,
                SegOffset::Runtime { .. } => {
                    unknown.insert(seg.mem_index);
                    return None;
                }
            };
            let len = u64::try_from(seg.bytes.len()).ok()?;
            let end = base.checked_add(len)?;
            let overlaps = written
                .entry(seg.mem_index)
                .or_default()
                .overlap_then_add(base, end);
            let mem = parts.memories.get(usize::try_from(seg.mem_index).ok()?)?;
            let buffer = mem.min_bytes()?;
            if mem.imported
                || mem.shared
                || overlaps
                || unknown.contains(&seg.mem_index)
                || after_start.iter().any(|data| data.contains(&d))
                || end > buffer
            {
                return None;
            }
            let start = seg.bytes.iter().position(|&b| b != 0).unwrap_or(0);
            let stop = seg
                .bytes
                .iter()
                .rposition(|&b| b != 0)
                .map_or(start, |i| i.saturating_add(1));
            let bytes = seg.bytes.get(start..stop)?;
            Some(TrimmedData { start, bytes })
        })
        .collect()
}

/// Module-scope `static`s backing the data and element segments. Every data
/// segment's bytes live in `DATA{d}`: an active one is copied from it when the
/// instance is built (only its non-zero core, see [`trimmed_data`], and nothing
/// at all when that is empty), a passive one is kept as a `&'static` slice of it
/// so `memory.init` can copy from it on demand. Passive element segments
/// likewise back `table.init`.
pub(super) fn segment_statics(
    data: &[DataSegment<'_>],
    trimmed: &[Option<TrimmedData<'_>>],
    elements: &[ElemSegment],
    mut side: Option<&mut DataFiles>,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for (d, seg) in data.iter().enumerate() {
        let bytes = match trimmed.get(d).and_then(Option::as_ref) {
            Some(t) if t.bytes.is_empty() => continue,
            Some(t) => t.bytes,
            None => seg.bytes,
        };
        // A large segment's bytes go to a file `rustc` reads raw, instead of a
        // string literal it has to lex; `DATA{d}` keeps its type either way.
        match side.as_deref_mut() {
            Some(files) if bytes.len() >= DATA_FILE_MIN_BYTES => {
                let name = format!("data_{d}.bin");
                lines.push(data_include_line(d, &name, bytes.len()));
                files.push((name, bytes.to_vec()));
            }
            _ => lines.push(data_static_line(d, bytes)),
        }
    }
    for (e, seg) in elements.iter().enumerate() {
        if seg.offset.is_none() && !seg.declared && seg.gc_items.is_none() {
            let funcs_lit = seg
                .funcs
                .iter()
                .map(|f| format!("{f}u32"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "static ELEM{e}: [u32; {}] = [{funcs_lit}];",
                seg.funcs.len()
            ));
        }
    }
    lines
}

/// The byte ranges earlier data segments of one memory have written, answering "does this range
/// overlap any of them" in `O(log n)`: a module can carry tens of thousands of segments, and
/// scanning every earlier one per segment is quadratic.
///
/// Overlap is the strict `s < end && base < e` test, so a range that only touches another is not
/// an overlap and an empty range overlaps what strictly contains its point.
#[derive(Default)]
struct WrittenSpans {
    /// Non-empty ranges, start to end. A new range that overlaps some is merged into them, so
    /// the map stays sorted and disjoint and the ends grow with the starts.
    spans: BTreeMap<u64, u64>,
    /// Empty ranges (a zero-length segment), which `spans` cannot hold.
    points: BTreeSet<u64>,
}

impl WrittenSpans {
    /// Whether `base..end` overlaps a range added before, then records it.
    fn overlap_then_add(&mut self, base: u64, end: u64) -> bool {
        // Overlapping spans start before `end`, and the last of those ends the latest.
        let hit_span = self
            .spans
            .range(..end)
            .next_back()
            .is_some_and(|(_, &e)| base < e);
        if base >= end {
            self.points.insert(base);
            return hit_span;
        }
        let hit_point = self
            .points
            .range((Bound::Excluded(base), Bound::Excluded(end)))
            .next()
            .is_some();
        let (mut lo, mut hi) = (base, end);
        while let Some((&s, &e)) = self.spans.range(..hi).next_back() {
            if e <= lo {
                break;
            }
            self.spans.remove(&s);
            lo = lo.min(s);
            hi = hi.max(e);
        }
        self.spans.insert(lo, hi);
        hit_span || hit_point
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quadratic scan this replaced, as the oracle.
    fn naive(written: &mut Vec<(u64, u64)>, base: u64, end: u64) -> bool {
        let hit = written.iter().any(|&(s, e)| s < end && base < e);
        written.push((base, end));
        hit
    }

    #[test]
    fn touching_ranges_do_not_overlap_but_nested_ones_do() {
        let mut w = WrittenSpans::default();
        assert!(!w.overlap_then_add(10, 20));
        assert!(!w.overlap_then_add(20, 30));
        assert!(!w.overlap_then_add(0, 10));
        assert!(w.overlap_then_add(19, 21));
        assert!(w.overlap_then_add(5, 6));
    }

    #[test]
    fn an_empty_range_overlaps_only_what_strictly_contains_it() {
        let mut w = WrittenSpans::default();
        assert!(!w.overlap_then_add(10, 20));
        assert!(!w.overlap_then_add(10, 10));
        assert!(!w.overlap_then_add(20, 20));
        assert!(w.overlap_then_add(15, 15));
        // A later range strictly around an earlier empty one overlaps it.
        assert!(w.overlap_then_add(5, 11));
    }

    #[test]
    fn ranges_at_the_top_of_the_address_space() {
        let mut w = WrittenSpans::default();
        assert!(!w.overlap_then_add(u64::MAX, u64::MAX));
        assert!(!w.overlap_then_add(u64::MAX - 5, u64::MAX));
        assert!(w.overlap_then_add(u64::MAX - 1, u64::MAX - 1));
    }

    #[test]
    fn agrees_with_the_linear_scan_on_many_ranges() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        for _ in 0..200 {
            let (mut fast, mut slow) = (WrittenSpans::default(), Vec::new());
            for step in 0..60 {
                let base = next(80);
                // About a fifth are empty, the rest short.
                let end = base + if next(5) == 0 { 0 } else { next(12) };
                assert_eq!(
                    fast.overlap_then_add(base, end),
                    naive(&mut slow, base, end),
                    "step {step}: {base}..{end} after {slow:?}"
                );
            }
        }
    }
}
