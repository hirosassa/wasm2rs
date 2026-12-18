//! Per-phase timing of a transpile, for `--time`.
//!
//! Off by default: until [`enable`] is called every probe is one relaxed atomic load, with no
//! clock read and no lock, so a normal run pays nothing. The codegen phases run on worker
//! threads, so a phase is a sum over every call (`cpu`: summed thread time, which can exceed the
//! wall time) or the wall time of one span.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::new());

struct State {
    started: Option<Instant>,
    /// In order of first use.
    phases: Vec<(&'static str, Duration)>,
    /// Busy time (inside function generation) of each finished worker thread.
    worker_busy: Vec<Duration>,
}

impl State {
    const fn new() -> Self {
        State {
            started: None,
            phases: Vec::new(),
            worker_busy: Vec::new(),
        }
    }
}

fn state() -> std::sync::MutexGuard<'static, State> {
    // A panicking worker must not hide the timings of the others.
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Start recording; [`report`] counts the total from here.
pub fn enable() {
    state().started = Some(Instant::now());
    ENABLED.store(true, Ordering::Relaxed);
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// A running measurement; [`Span::end`] adds its elapsed time to a phase.
#[derive(Clone, Copy)]
pub(crate) struct Span(Option<Instant>);

/// The phases timed once per function on every worker thread. They sum into atomics, so the
/// probes never contend on the lock of the coarse phases (which would inflate what they time).
#[derive(Clone, Copy)]
pub(crate) enum Hot {
    Render,
    StripParens,
    CguSplit,
    Consume,
    /// Inside `Consume`: `deps.merge`.
    ConsumeMerge,
    /// Inside `Consume`: appending the piece to the output buffer.
    ConsumeConcat,
    /// Inside `Consume`: handing a finished chunk to the sink (split output only).
    ConsumeEmit,
    /// Outside `Consume`: the consumer freeing a piece it has taken.
    PieceDrop,
    /// The consumer sleeping until the next piece in order lands: generation is the limit.
    ConsumerWait,
    /// A worker sleeping because it is past the window or the byte budget: consumption is
    /// the limit.
    WorkerThrottle,
    /// The first, discarded generation of a function that is then regenerated flattened.
    Regen,
}

const HOT_NAMES: [&str; 11] = [
    "  per function: render (cpu)",
    "  per function: strip parens (cpu)",
    "  per function: cgu split (cpu)",
    "  consume (concat, in order)",
    "    of which deps.merge",
    "    of which concat (append to the output buffer)",
    "  emit (chunk flush, incl. the last)",
    "  freeing consumed pieces (outside consume)",
    "  consumer waiting for a piece",
    "  workers throttled (cpu)",
    "  discarded first pass of regenerated fns (cpu)",
];
static HOT_NANOS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
/// Functions regenerated because a tail-call variant would flatten.
static REGEN_COUNT: AtomicU64 = AtomicU64::new(0);
/// Upper bounds (ns) of the per-function generation time buckets; the last is unbounded.
const BUCKET_LIMITS_NS: [u64; 5] = [10_000, 100_000, 1_000_000, 10_000_000, 100_000_000];
const BUCKET_NAMES: [&str; 6] = ["<10us", "<100us", "<1ms", "<10ms", "<100ms", ">=100ms"];
static BUCKET_COUNT: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static BUCKET_NANOS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// The slowest function packed in one word so a single `fetch_max` keeps its time and index
/// together: its nanoseconds above [`MAX_INDEX_BITS`], its index below.
static MAX_FUNCTION: AtomicU64 = AtomicU64::new(0);
const MAX_INDEX_BITS: u32 = 24;
const MAX_INDEX_MASK: u64 = (1 << MAX_INDEX_BITS) - 1;
/// The coarse phase the hot ones are listed under.
const HOT_PARENT: &str = "codegen (wall)";

impl Span {
    pub(crate) fn start() -> Self {
        Span(enabled().then(Instant::now))
    }

    pub(crate) fn end_hot(self, phase: Hot) {
        if let (Some(t), Some(total)) = (self.0, HOT_NANOS.get(phase as usize)) {
            let nanos = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
            total.fetch_add(nanos, Ordering::Relaxed);
        }
    }

    /// Time since [`start`](Self::start); zero when timing is off.
    pub(crate) fn elapsed(self) -> Duration {
        self.0.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// Ends a whole function's generation, feeding the time distribution.
    pub(crate) fn end_function(self, index: usize) {
        let Some(t) = self.0 else {
            return;
        };
        let nanos = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let bucket = BUCKET_LIMITS_NS
            .iter()
            .position(|limit| nanos < *limit)
            .unwrap_or(BUCKET_LIMITS_NS.len());
        if let (Some(count), Some(total)) = (BUCKET_COUNT.get(bucket), BUCKET_NANOS.get(bucket)) {
            count.fetch_add(1, Ordering::Relaxed);
            total.fetch_add(nanos, Ordering::Relaxed);
        }
        let index = u64::try_from(index).unwrap_or(u64::MAX).min(MAX_INDEX_MASK);
        let nanos = nanos.min(u64::MAX >> MAX_INDEX_BITS);
        MAX_FUNCTION.fetch_max((nanos << MAX_INDEX_BITS) | index, Ordering::Relaxed);
    }

    /// [`start`](Self::start), first listing `phase` so that a phase that contains others is
    /// reported ahead of them. For the coarse phases only: it takes the lock.
    fn start_listed(phase: &'static str) -> Self {
        let span = Self::start();
        if span.0.is_some() {
            add(phase, Duration::ZERO);
        }
        span
    }

    pub(crate) fn end(self, phase: &'static str) {
        if let Some(t) = self.0 {
            add(phase, t.elapsed());
        }
    }
}

/// Counts one function regenerated because its tail-call variant would flatten.
pub(crate) fn count_regen() {
    if enabled() {
        REGEN_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// A worker thread reports the time it spent generating, to show how evenly the work spread.
pub(crate) fn worker_done(busy: Duration) {
    if enabled() {
        state().worker_busy.push(busy);
    }
}

/// Adds the time from [`scope`] to its end (the drop) to a phase.
#[must_use = "the phase ends when this is dropped"]
pub struct Scope(Span, &'static str);

impl Drop for Scope {
    fn drop(&mut self) {
        self.0.end(self.1);
    }
}

/// Time the rest of the enclosing block into `phase`.
pub fn scope(phase: &'static str) -> Scope {
    Scope(Span::start_listed(phase), phase)
}

/// Run `f`, adding its duration to `phase`.
pub fn time<T>(phase: &'static str, f: impl FnOnce() -> T) -> T {
    let span = Span::start_listed(phase);
    let out = f();
    span.end(phase);
    out
}

fn add(phase: &'static str, d: Duration) {
    let mut s = state();
    match s.phases.iter_mut().find(|(name, _)| *name == phase) {
        Some((_, total)) => *total += d,
        None => s.phases.push((phase, d)),
    }
}

/// The report, one `name: milliseconds` line per phase in order of first use, then the total
/// since [`enable`]. Empty when timing is off. Phases whose name ends in `(cpu)` sum across
/// worker threads; the rest are wall time. A phase can contain another (`write` runs inside
/// `consume` of a split output), so the lines do not add up to the total.
pub fn report() -> String {
    if !enabled() {
        return String::new();
    }
    let s = state();
    let mut out = String::from("wasm2rs timing (ms):\n");
    for (name, d) in &s.phases {
        out.push_str(&format!("  {name}: {:.1}\n", d.as_secs_f64() * 1e3));
        if *name == HOT_PARENT {
            for (hot, total) in HOT_NAMES.iter().zip(&HOT_NANOS) {
                let ms = total.load(Ordering::Relaxed) as f64 / 1e6;
                out.push_str(&format!("  {hot}: {ms:.1}\n"));
            }
            push_codegen_detail(&mut out, &s.worker_busy);
        }
    }
    if let Some(t) = s.started {
        out.push_str(&format!(
            "  total: {:.1}\n",
            t.elapsed().as_secs_f64() * 1e3
        ));
    }
    out
}

/// The regeneration count, the per-function time distribution and the worker balance.
fn push_codegen_detail(out: &mut String, worker_busy: &[Duration]) {
    let regen = REGEN_COUNT.load(Ordering::Relaxed);
    out.push_str(&format!("  regenerated (tc flatten) functions: {regen}\n"));
    let mut total_fns = 0u64;
    for ((name, count), nanos) in BUCKET_NAMES.iter().zip(&BUCKET_COUNT).zip(&BUCKET_NANOS) {
        let count = count.load(Ordering::Relaxed);
        total_fns = total_fns.saturating_add(count);
        let ms = nanos.load(Ordering::Relaxed) as f64 / 1e6;
        out.push_str(&format!(
            "  per function {name}: {count} fns, {ms:.1} ms (cpu)\n"
        ));
    }
    let slowest = MAX_FUNCTION.load(Ordering::Relaxed);
    let slowest_ms = (slowest >> MAX_INDEX_BITS) as f64 / 1e6;
    let slowest_index = slowest & MAX_INDEX_MASK;
    out.push_str(&format!(
        "  slowest function: {slowest_ms:.1} ms (index {slowest_index}) of {total_fns} fns\n"
    ));
    if let (Some(min), Some(max)) = (worker_busy.iter().min(), worker_busy.iter().max()) {
        out.push_str(&format!(
            "  worker busy: {} workers, min {:.1} / max {:.1} ms\n",
            worker_busy.len(),
            min.as_secs_f64() * 1e3,
            max.as_secs_f64() * 1e3,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The state is process-wide, so one test walks the whole life cycle.
    #[test]
    fn records_nothing_until_enabled_then_sums_each_phase() {
        assert!(!enabled());
        assert_eq!(time("a", || 7), 7);
        assert_eq!(report(), "");
        assert!(state().phases.is_empty());

        enable();
        time("a", || std::thread::sleep(Duration::from_millis(2)));
        time("b", || ());
        time("a", || std::thread::sleep(Duration::from_millis(2)));
        let names: Vec<_> = state()
            .phases
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| matches!(*n, "a" | "b"))
            .collect();
        assert_eq!(names, ["a", "b"]);
        let a = state()
            .phases
            .iter()
            .find(|(n, _)| *n == "a")
            .map(|(_, d)| *d)
            .unwrap_or_default();
        assert!(a >= Duration::from_millis(4), "a = {a:?}");
        let text = report();
        assert!(text.starts_with("wasm2rs timing (ms):\n"), "{text}");
        assert!(text.contains("\n  a: "), "{text}");
        assert!(text.contains("\n  b: ") && text.ends_with('\n'), "{text}");
        assert!(text.contains("  total: "), "{text}");

        // The codegen detail hangs off the `codegen (wall)` line.
        time("codegen (wall)", || ());
        count_regen();
        Span::start().end_function(7);
        worker_done(Duration::from_millis(3));
        let text = report();
        assert!(
            text.contains("  regenerated (tc flatten) functions: "),
            "{text}"
        );
        assert!(text.contains("  per function <10us: "), "{text}");
        assert!(text.contains("of which concat"), "{text}");
        assert!(text.contains("freeing consumed pieces"), "{text}");
        assert!(text.contains("  slowest function: "), "{text}");
        assert!(text.contains("  worker busy: "), "{text}");
    }
}
