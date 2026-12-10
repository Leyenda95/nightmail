//! The two privacy modes: how long the copies of sent mail and the read and
//! delete marks wait before they go up to the server. One mode per profile, kept in its encrypted store (`meta` key
//! [`PRIVACY_MODE_KEY`], absent = «Privado»), held by the session in [`Privacy`] and read at every draw.
//!
//! - **«Privado»** (the default, [`ModeTimings::PRIVATE`]): a sent copy goes 1 to 10 minutes after its mail, a read or
//!   delete mark 30 seconds to 3 minutes after the change. Nothing goes at the moment the user acts.
//! - **«Máxima privacidad»** ([`ModeTimings::MAXIMUM`]): the long waits of before, copies 5 minutes to 6 hours after
//!   their mail, marks 5 to 60 minutes after the change.
//!
//! Only the waits depend on the mode. What a single request shows (formats, sizes, routes, the poll cadence, the
//! retries) is the same in both, so no request marks a profile as one of the few in «Máxima privacidad».
//!
//! **The lock** works the same way in both modes: the work already allowed goes on behind the lock screen, and the
//! copies already scheduled go at their own moment, never earlier. In «Máxima privacidad» that work stops
//! [`MAXIMUM_LOCK_WORK_MAX`] after the lock at the latest; what would go later waits for the next opening or unlock.
//! «Privado» has no such limit: its own window bounds the work (no copy waits more than 10 minutes).
//!
//! **Switching** ([`Privacy::set`], after the store's `switch_privacy_mode`) is treated as a new opening under the new
//! numbers, without the opening's picks: the draws held in memory are dropped, and what waits in the store is drawn
//! again ([`switched_copy_due`], [`pulled_mark_at`]). Nothing is sent because of the switch itself, and a copy waiting
//! after a failure keeps its retry moment.

use std::sync::Mutex;

use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncGuard};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::read_marks::ReadMarksConfig;
use super::schedule::Draw;
use super::sent_copies::SentCopyConfig;

/// The store's `meta` key of the profile's mode.
pub const PRIVACY_MODE_KEY: &str = "privacy_mode";

/// In «Máxima privacidad» the lock's work stops at most this long after the lock.
pub const MAXIMUM_LOCK_WORK_MAX: Duration = Duration::from_secs(15 * 60);

/// Without a limit on the lock's work («Privado»), how long past the copies' window it still sends: a mail delivered
/// just after the lock (its send was in flight) gets its copy behind the lock screen too.
pub const LOCK_SEND_MARGIN: Duration = Duration::from_secs(2 * 60);

/// A profile's privacy mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum PrivacyMode {
    /// «Privado»: short waits (the default).
    #[default]
    Private,
    /// «Máxima privacidad»: long waits.
    Maximum,
}

impl PrivacyMode {
    /// How the mode is kept in the store's `meta`.
    pub fn meta_value(self) -> &'static [u8] {
        match self {
            Self::Private => b"private",
            Self::Maximum => b"maximum",
        }
    }

    /// The mode kept in the store's `meta`: anything but «Máxima privacidad» (absent, or unknown) is «Privado».
    pub fn from_meta(value: Option<&[u8]>) -> Self {
        match value {
            Some(b"maximum") => Self::Maximum,
            _ => Self::Private,
        }
    }
}

/// Everything a mode decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeTimings {
    /// When the copies of sent mail go ([`super::sent_copies`]).
    pub sent_copies: SentCopyConfig,
    /// When the read and delete marks go ([`super::read_marks`]).
    pub read_marks: ReadMarksConfig,
    /// The longest a downloaded copy envelope's read mark is set ahead. A switch to this mode pulls the marks set
    /// further ahead back within it.
    pub copy_mark_delay_max: Duration,
    /// The lock's work stops this long after the lock at the latest. `None`: no limit but the copies' own window
    /// (`sent_copies.max_delay`, plus [`LOCK_SEND_MARGIN`]): the copies due later than that after the lock wait for the
    /// next opening.
    pub lock_work_max: Option<Duration>,
}

impl ModeTimings {
    /// «Privado».
    pub const PRIVATE: Self = Self {
        sent_copies: SentCopyConfig::PRIVATE,
        read_marks: ReadMarksConfig::PRIVATE,
        copy_mark_delay_max: Duration::from_secs(20 * 60),
        lock_work_max: None,
    };

    /// «Máxima privacidad»: the timings from before the modes.
    pub const MAXIMUM: Self = Self {
        sent_copies: SentCopyConfig::MAXIMUM,
        read_marks: ReadMarksConfig::MAXIMUM,
        copy_mark_delay_max: super::sent_copies::COPY_MARK_DELAY_MAX,
        lock_work_max: Some(MAXIMUM_LOCK_WORK_MAX),
    };

    /// How far after the lock the lock's work may still send a copy. Without a limit: the copies' window and a margin,
    /// so the copy of a mail whose delivery was still in flight at the lock is in it too.
    pub fn lock_horizon(&self) -> Duration {
        self.lock_work_max.unwrap_or(self.sent_copies.max_delay + LOCK_SEND_MARGIN)
    }
}

/// The timings of both modes (tests inject their own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivacyPresets {
    pub private: ModeTimings,
    pub maximum: ModeTimings,
}

impl PrivacyPresets {
    pub const DEFAULT: Self = Self { private: ModeTimings::PRIVATE, maximum: ModeTimings::MAXIMUM };

    pub fn of(&self, mode: PrivacyMode) -> ModeTimings {
        match mode {
            PrivacyMode::Private => self.private,
            PrivacyMode::Maximum => self.maximum,
        }
    }
}

impl Default for PrivacyPresets {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A session's privacy mode and the timings of both modes: read at every draw.
#[derive(Debug)]
pub struct Privacy {
    presets: PrivacyPresets,
    mode: Mutex<PrivacyMode>,
    /// How many times the mode changed in this session.
    switches: AtomicU64,
    /// Held by a switch from before its store transaction until the new mode is in use, and by each draw of a copy's
    /// moment until it is stored ([`Privacy::guard`]): a moment is never drawn under one mode and stored after the
    /// switch to the other, and two switches never leave the store and the session in different modes.
    switching: AsyncMutex<()>,
}

impl Privacy {
    pub fn new(presets: PrivacyPresets, mode: PrivacyMode) -> Self {
        Self { presets, mode: Mutex::new(mode), switches: AtomicU64::new(0), switching: AsyncMutex::new(()) }
    }

    /// Serialises the switches, and the draws of a copy's moment with them (see `switching`).
    pub async fn guard(&self) -> AsyncGuard<'_, ()> {
        self.switching.lock().await
    }

    pub fn mode(&self) -> PrivacyMode {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The timings of the mode now.
    pub fn timings(&self) -> ModeTimings {
        self.presets.of(self.mode())
    }

    /// The timings of `mode`, whichever is in use.
    pub fn timings_of(&self, mode: PrivacyMode) -> ModeTimings {
        self.presets.of(mode)
    }

    pub fn sent_copies(&self) -> SentCopyConfig {
        self.timings().sent_copies
    }

    pub fn read_marks(&self) -> ReadMarksConfig {
        self.timings().read_marks
    }

    /// Uses `mode` from now on. Whether it changed.
    pub fn set(&self, mode: PrivacyMode) -> bool {
        let mut current = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        if *current == mode {
            return false;
        }
        *current = mode;
        self.switches.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// How many times the mode changed in this session.
    pub fn switches(&self) -> u64 {
        self.switches.load(Ordering::SeqCst)
    }
}

impl Default for Privacy {
    fn default() -> Self {
        Self::new(PrivacyPresets::DEFAULT, PrivacyMode::Private)
    }
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// A switch to the mode of `copies` at `now` (local Unix seconds): the new moment of copies waiting for `due`. A
/// moment already past is drawn again in the window from now, in both modes, so no copy is left overdue (it would go
/// at once, because of the switch). Otherwise, into «Privado» a moment only comes closer, `min(due, now + window)`;
/// into «Máxima privacidad» it is drawn again in the window from now.
pub fn switched_copy_due(to: PrivacyMode, copies: &SentCopyConfig, due: i64, now: i64, draw: Draw) -> i64 {
    let at = now.saturating_add(seconds(draw(copies.min_delay, copies.max_delay)));
    match to {
        PrivacyMode::Private if due > now => due.min(at),
        PrivacyMode::Private | PrivacyMode::Maximum => at,
    }
}

/// A switch into «Privado» at `now` (the marks' clock): a mark set ahead to `at` is pulled back within the copy
/// marks' window, `min(at, now + [0, max])`. (Into «Máxima privacidad» the marks keep their moment.)
pub fn pulled_mark_at(max: Duration, at: i64, now: i64, draw: Draw) -> i64 {
    at.min(now.saturating_add(seconds(draw(Duration::ZERO, max))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn least(min: Duration, _max: Duration) -> Duration {
        min
    }

    fn most(_min: Duration, max: Duration) -> Duration {
        max
    }

    const MINUTE: Duration = Duration::from_secs(60);
    const NOW: i64 = 1_000_000;

    #[test]
    fn a_profile_without_a_mode_is_private_and_each_mode_round_trips() {
        assert_eq!(PrivacyMode::from_meta(None), PrivacyMode::Private);
        assert_eq!(PrivacyMode::from_meta(Some(b"something else")), PrivacyMode::Private);
        for mode in [PrivacyMode::Private, PrivacyMode::Maximum] {
            assert_eq!(PrivacyMode::from_meta(Some(mode.meta_value())), mode);
        }
        assert_eq!(PrivacyMode::default(), PrivacyMode::Private);
        assert_eq!(serde_json::to_string(&PrivacyMode::Maximum).unwrap(), "\"maximum\"");
    }

    #[test]
    fn each_mode_selects_its_own_timings() {
        let privacy = Privacy::default();
        assert_eq!(privacy.mode(), PrivacyMode::Private);
        let private = privacy.timings();
        assert_eq!((private.sent_copies.min_delay, private.sent_copies.max_delay), (MINUTE, 10 * MINUTE));
        assert_eq!(private.read_marks.min_age, Duration::from_secs(30));
        assert_eq!((private.read_marks.later_min, private.read_marks.later_max), (Duration::from_secs(30), 3 * MINUTE));
        assert_eq!(private.lock_work_max, None);
        assert_eq!(private.lock_horizon(), 12 * MINUTE, "bounded by its own window, and the margin");
        assert!(privacy.set(PrivacyMode::Maximum));
        assert!(!privacy.set(PrivacyMode::Maximum), "already in it");
        assert_eq!(privacy.switches(), 1);
        let maximum = privacy.timings();
        assert_eq!((maximum.sent_copies.min_delay, maximum.sent_copies.max_delay), (5 * MINUTE, 6 * 60 * MINUTE));
        assert_eq!((maximum.read_marks.later_min, maximum.read_marks.later_max), (5 * MINUTE, 60 * MINUTE));
        assert_eq!(maximum.lock_work_max, Some(15 * MINUTE));
        assert_eq!(maximum.lock_horizon(), 15 * MINUTE);
        assert_eq!(privacy.sent_copies(), SentCopyConfig::MAXIMUM);
        assert_eq!(privacy.read_marks(), ReadMarksConfig::MAXIMUM);
    }

    /// Every «Privado» floor at or below the 1-minute batch minimum, so a 1-minute batch can go.
    #[test]
    fn no_private_floor_is_above_the_one_minute_batch_minimum() {
        let private = ModeTimings::PRIVATE;
        let copies = private.sent_copies;
        assert_eq!(copies.min_delay, MINUTE);
        assert!(copies.trigger_min_age <= copies.min_delay, "copy age at an opening");
        assert!(copies.gap_min <= copies.min_delay, "gap between deliveries");
        assert!(private.read_marks.min_age <= copies.min_delay, "marks");
        assert!(private.read_marks.later_min <= copies.min_delay);
        assert!(private.read_marks.lock_gap_min <= copies.min_delay);
        assert_eq!(copies.retry_max, SentCopyConfig::MAXIMUM.retry_max, "retries: the same in both modes");
        assert_eq!(copies.retry_base, SentCopyConfig::MAXIMUM.retry_base);
        assert_eq!(copies.trigger_max, SentCopyConfig::MAXIMUM.trigger_max);
    }

    #[test]
    fn a_switch_into_private_only_brings_moments_closer() {
        let private = SentCopyConfig::PRIVATE;
        let far = NOW + 5 * 3600;
        assert_eq!(switched_copy_due(PrivacyMode::Private, &private, far, NOW, most), NOW + 600);
        assert_eq!(switched_copy_due(PrivacyMode::Private, &private, NOW + 90, NOW, most), NOW + 90, "already sooner");
        assert_eq!(switched_copy_due(PrivacyMode::Private, &private, NOW - 90, NOW, least), NOW + 60, "past: drawn");
        assert_eq!(switched_copy_due(PrivacyMode::Private, &private, NOW, NOW, most), NOW + 600, "due now: drawn");
        let maximum = SentCopyConfig::MAXIMUM;
        assert_eq!(switched_copy_due(PrivacyMode::Maximum, &maximum, NOW + 90, NOW, least), NOW + 300, "drawn again");
        assert_eq!(switched_copy_due(PrivacyMode::Maximum, &maximum, NOW + 90, NOW, most), NOW + 6 * 3600);
        let max = ModeTimings::PRIVATE.copy_mark_delay_max;
        assert_eq!(pulled_mark_at(max, NOW + 3 * 3600, NOW, most), NOW + 1200);
        assert_eq!(pulled_mark_at(max, NOW + 60, NOW, most), NOW + 60);
        assert_eq!(pulled_mark_at(max, NOW + 3 * 3600, NOW, least), NOW);
    }
}
