//! One edit's phases from its event to its bytes written, as a table
//! (`PHITEX_TEX_TIME`): the watch begins it at the edit's event, each
//! step on the way marks the end of its phase ([`lap`]), work counted
//! inside a phase on other threads is noted beside it ([`note`]), and
//! the watch prints it when the event goes out ([`end`]). The cold
//! `build` command begins one at the process's start and prints it when
//! its files are written.

use crate::exec::LockWait as _;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Line {
    start: Instant,
    /// The start on the system clock, seconds since the epoch (to tell
    /// the process's start and exit apart from its table outside it).
    epoch: f64,
    last: Instant,
    /// (phase, time, a note within the phase after it rather than a lap)
    rows: Vec<(String, Duration, bool)>,
}

static LINE: Mutex<Option<Line>> = Mutex::new(None);

fn with(f: impl FnOnce(&mut Line)) {
    let mut g = LINE.locked();
    if let Some(l) = g.as_mut() {
        f(l);
    }
}

/// An edit's timeline begins at `t`, its event (with `PHITEX_TEX_TIME`).
pub fn begin_at(t: Instant) {
    if !crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    *LINE.locked() = Some(Line {
        start: t,
        epoch: now.saturating_sub(t.elapsed()).as_secs_f64(),
        last: t,
        rows: Vec::new(),
    });
}

/// Whether a timeline is going on.
pub fn active() -> bool {
    LINE.locked().is_some()
}

/// When the timeline going on began.
pub(crate) fn start() -> Option<Instant> {
    LINE.locked().as_ref().map(|l| l.start)
}

/// The phase `name` ends now (its time: since the last phase ended).
pub fn lap(name: &str) {
    with(|l| {
        let now = Instant::now();
        l.rows.push((name.to_owned(), now - l.last, false));
        l.last = now;
    });
}

/// Within the phase going on: `name` took `d` (other threads' work, or
/// a part of it), shown under that phase.
pub fn note(name: &str, d: Duration) {
    with(|l| l.rows.push((name.to_owned(), d, true)));
}

/// The timeline printed (phases of 0.3 ms or more, and the rest summed)
/// and ended.
pub fn end(label: &str) {
    let Some(l) = LINE.locked().take() else {
        return;
    };
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    // (`PHITEX_TIMELINE_ALL`: every phase shown, however short)
    let min = if crate::exec::prof_flag!("PHITEX_TIMELINE_ALL") {
        Duration::ZERO
    } else {
        Duration::from_micros(300)
    };
    let total = l.last - l.start;
    // (and where each lies, for `bench/par106/serial.py`)
    if min.is_zero() {
        crate::exec::flush_later();
        let mut at = Duration::ZERO;
        for (name, d, _) in l.rows.iter().filter(|r| !r.2) {
            eprintln!("lap: {:.3} {:.3} {name}", ms(at), ms(at + *d));
            at += *d;
        }
    }
    let mut out = format!("timeline ({label}): {:.2} ms from its start\n", ms(total));
    let mut small = (Duration::ZERO, 0usize);
    // (a note is shown under the phase it was made in: the next lap)
    let mut pending = String::new();
    for (name, d, is_note) in &l.rows {
        if *is_note {
            if *d >= min {
                let _ = writeln!(pending, "               . {name} {:.2} ms", ms(*d));
            }
            continue;
        }
        if *d >= min {
            let _ = writeln!(out, "  {:>9.2} ms  {name}", ms(*d));
        } else {
            small.0 += *d;
            small.1 += 1;
        }
        out.push_str(&pending);
        pending.clear();
    }
    out.push_str(&pending);
    let _ = writeln!(
        out,
        "  {:>9.2} ms  ({} phases under 0.3 ms)",
        ms(small.0),
        small.1
    );
    let _ = write!(
        out,
        "  clock: from {:.6} to {:.6} (seconds since the epoch)",
        l.epoch,
        l.epoch + total.as_secs_f64()
    );
    eprintln!("{out}");
}
