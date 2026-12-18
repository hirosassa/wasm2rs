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
}

impl State {
    const fn new() -> Self {
        State {
            started: None,
            phases: Vec::new(),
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
}

const HOT_NAMES: [&str; 4] = [
    "  per function: render (cpu)",
    "  per function: strip parens (cpu)",
    "  per function: cgu split (cpu)",
    "  consume (concat, in order)",
];
static HOT_NANOS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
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
    }
}
