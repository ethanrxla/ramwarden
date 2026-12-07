//! Guards that stop the trimming rungs (reclaim and page-out) from trimming
//! forever.
//!
//! # Why
//!
//! On 2026-12-06 the Windows ladder reclaimed and paged out Brave, ChatGPT,
//! Kiro, VS Code and even Task Manager every 1–4 seconds for hours: 424
//! `reclaim brave` lines in one hour, with 13 GB of RAM available. Commit
//! charge held the pressure estimate at the page-out rung, trimming cannot
//! lower commit, and nothing in the ladder noticed that its actions were not
//! working. Brave ended up with 3.6 GB private and 115 MB resident, one renderer
//! faulting 28,600 times a second, and Windows closed it as hung.
//!
//! Choosing the trimming rungs from trimmable pressure alone
//! ([`ramwarden_platform::Pressure::trimmable`]) removes that cause. These
//! guards are the second line, for any pressure trimming fails to move:
//!
//! * [`Backoff`] — if a 10-second window of trimming has not brought pressure
//!   down, stop trimming for a while, doubling each time it fails again. Rising
//!   pressure lifts the pause: the ladder must never reach tabs or suspend
//!   while the cheaper trimming rungs sit out a timer.
//! * [`Cooldown`] — never trim the same target twice within five minutes
//!   unless the trimming rung has risen. Tidy already trims once per quiet
//!   period; this gives the ladder the same restraint.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::ladder::Rung;

/// How long to trim before judging whether it helped: one time constant of
/// the 10-second average the rungs read, the shortest span in which an effect
/// could show at all.
pub const EFFECT_WINDOW: Duration = Duration::from_secs(10);

/// The fall in trimmable pressure, over one window, that counts as working.
pub const MEANINGFUL_DROP: f64 = 0.10;

/// The first pause after trimming did not help. Doubles on each further
/// failure, up to [`MAX_BACKOFF`].
pub const FIRST_BACKOFF: Duration = Duration::from_secs(30);
pub const MAX_BACKOFF: Duration = Duration::from_secs(600);

/// How long a trimmed target is left alone, unless pressure gets worse.
pub const COOLDOWN: Duration = Duration::from_secs(300);

/// The note on a trimming rung that is backing off. Constant, so history
/// records the refusal once rather than every tick.
pub const BACKING_OFF: &str = "backing off: trimming has not lowered pressure";

/// Effectiveness back-off for the trimming rungs.
#[derive(Clone, Debug, Default)]
pub struct Backoff {
    /// When the current window started, and the pressure then.
    baseline: Option<(Instant, f64)>,
    delay: Duration,
    until: Option<Instant>,
    /// The ladder rung in force when the pause began.
    armed_at: Option<Rung>,
}

impl Backoff {
    /// Whether the trimming rungs may run at `now`, with the ladder at `rung`.
    ///
    /// A pause holds only while pressure stays where it was when the pause
    /// began. If the ladder has climbed since — reclaim to page-out, or into
    /// tabs and above — the pause is lifted and a fresh window starts, so the
    /// cheap rungs always run before the costly ones.
    pub fn allows(&mut self, now: Instant, rung: Rung) -> bool {
        if self.armed_at.is_some_and(|armed| rung > armed) {
            self.reset();
        }
        self.until.is_none_or(|until| now >= until)
    }

    /// Record that the trimming rungs ran at `now`, with trimmable pressure
    /// `pressure` and the ladder at `rung`. Once a full window has passed since
    /// the baseline, judge it: a meaningful fall clears the back-off, anything
    /// else extends it.
    pub fn ran(&mut self, now: Instant, pressure: f64, rung: Rung) {
        match self.baseline {
            None => self.baseline = Some((now, pressure)),
            Some((at, before)) if now.saturating_duration_since(at) >= EFFECT_WINDOW => {
                if pressure <= before * (1.0 - MEANINGFUL_DROP) {
                    self.delay = Duration::ZERO;
                    self.until = None;
                    self.armed_at = None;
                } else {
                    self.delay = if self.delay.is_zero() {
                        FIRST_BACKOFF
                    } else {
                        (self.delay * 2).min(MAX_BACKOFF)
                    };
                    self.until = Some(now + self.delay);
                    self.armed_at = Some(rung);
                }
                self.baseline = Some((now, pressure));
            }
            Some(_) => {}
        }
    }

    /// Pressure has left the trimming band: start afresh next time.
    pub fn reset(&mut self) {
        *self = Backoff::default();
    }
}

/// Per-target cooldown. Keys are opaque: the ladder uses `group:<label>` for
/// group reclaim and `pid:<pid>` for page-out.
#[derive(Clone, Debug, Default)]
pub struct Cooldown {
    last: HashMap<String, (Instant, Rung)>,
}

impl Cooldown {
    /// Whether `key` may be trimmed at `rung` now: never trimmed, cooled down,
    /// or the rung has risen since.
    pub fn allows(&self, key: &str, rung: Rung, now: Instant) -> bool {
        match self.last.get(key) {
            None => true,
            Some((at, then)) => rung > *then || now.saturating_duration_since(*at) >= COOLDOWN,
        }
    }

    pub fn record(&mut self, key: String, rung: Rung, now: Instant) {
        self.last.insert(key, (now, rung));
    }

    /// Forget targets whose cooldown is over, so the map stays small.
    pub fn prune(&mut self, now: Instant) {
        self.last
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < COOLDOWN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn trimming_that_works_is_never_held_back() {
        let mut b = Backoff::default();
        let t0 = Instant::now();
        for k in 0..60u64 {
            let now = t0 + s(k);
            assert!(b.allows(now, Rung::Reclaim), "tick {k}");
            b.ran(now, 9.0 * 0.98f64.powi(k as i32), Rung::Reclaim);
        }
    }

    #[test]
    fn the_pause_doubles_and_is_capped() {
        let mut b = Backoff::default();
        let t0 = Instant::now();
        b.ran(t0, 6.0, Rung::PageOut);
        let mut now = t0 + EFFECT_WINDOW;
        let mut expected = FIRST_BACKOFF;
        for _ in 0..8 {
            b.ran(now, 6.0, Rung::PageOut);
            assert!(!b.allows(now + expected - s(1), Rung::PageOut));
            assert!(b.allows(now + expected, Rung::PageOut));
            now += expected;
            expected = (expected * 2).min(MAX_BACKOFF);
        }
        assert_eq!(b.delay, MAX_BACKOFF);
    }

    #[test]
    fn a_reset_clears_the_back_off() {
        let mut b = Backoff::default();
        let t0 = Instant::now();
        b.ran(t0, 6.0, Rung::Reclaim);
        b.ran(t0 + EFFECT_WINDOW, 6.0, Rung::Reclaim);
        assert!(!b.allows(t0 + EFFECT_WINDOW + s(1), Rung::Reclaim));
        b.reset();
        assert!(b.allows(t0 + EFFECT_WINDOW + s(1), Rung::Reclaim));
    }

    #[test]
    fn a_higher_rung_lifts_the_pause() {
        let mut b = Backoff::default();
        let t0 = Instant::now();
        b.ran(t0, 3.0, Rung::Reclaim);
        b.ran(t0 + EFFECT_WINDOW, 3.0, Rung::Reclaim);
        let paused = t0 + EFFECT_WINDOW + s(1);
        assert!(!b.allows(paused, Rung::Reclaim));
        assert!(b.allows(paused, Rung::PageOut));
        // Lifted means a fresh start, not a one-tick exception.
        assert!(b.allows(paused, Rung::Reclaim));
    }

    #[test]
    fn a_cooled_target_waits_unless_the_rung_rises() {
        let mut c = Cooldown::default();
        let t0 = Instant::now();
        c.record("group:brave".into(), Rung::Reclaim, t0);
        assert!(!c.allows("group:brave", Rung::Reclaim, t0 + s(299)));
        assert!(c.allows("group:brave", Rung::PageOut, t0 + s(1)));
        assert!(c.allows("group:brave", Rung::Reclaim, t0 + COOLDOWN));
        assert!(c.allows("group:discord", Rung::Reclaim, t0));
        c.prune(t0 + COOLDOWN);
        assert!(c.last.is_empty());
    }
}
