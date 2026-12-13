//! Locking by itself when the computer slept or its clock went backwards.
//!
//! A computer that wakes from sleep or hibernation may be in other hands, and a clock put back could be someone
//! replaying the waits of the password counter. Every [`TICK`] the core compares how much time passed by the system
//! clock and by the monotonic one: if either jumped by more than [`SLEPT_AFTER`] (Linux's monotonic clock stops
//! while suspended, so the system clock jumps ahead; Windows' keeps counting, so both jump), or the system clock went
//! back by more than [`BACK_BY`] against the monotonic one, the open session is locked and the UI is told
//! (`AppEvent::Locked`). Same code on Windows and Linux, with no system events to hook.

use std::time::{Duration, Instant, SystemTime};

/// How often the clocks are compared.
pub const TICK: Duration = Duration::from_secs(5);
/// A gap this long between two ticks means the computer slept (or the process was stopped).
pub const SLEPT_AFTER: Duration = Duration::from_secs(60);
/// The system clock going back this much against the monotonic one is someone turning it back (small corrections
/// by the time service are far below).
pub const BACK_BY: Duration = Duration::from_secs(2);

/// Why the session was locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jump {
    Slept,
    ClockBack,
}

/// The verdict for one tick: `wall` is how far the system clock moved (negative if back), in ms; `mono` how far
/// the monotonic clock moved.
pub fn judge(wall_ms: i128, mono: Duration) -> Option<Jump> {
    let mono_ms = i128::try_from(mono.as_millis()).unwrap_or(i128::MAX);
    if wall_ms < mono_ms - BACK_BY.as_millis() as i128 {
        return Some(Jump::ClockBack);
    }
    let slept = SLEPT_AFTER.as_millis() as i128;
    if mono_ms > slept || wall_ms > mono_ms + slept {
        return Some(Jump::Slept);
    }
    None
}

/// How far the system clock moved from `before` to `after`, in ms (negative if it went back).
fn wall_moved(before: SystemTime, after: SystemTime) -> i128 {
    match after.duration_since(before) {
        Ok(ahead) => i128::try_from(ahead.as_millis()).unwrap_or(i128::MAX),
        Err(back) => -i128::try_from(back.duration().as_millis()).unwrap_or(i128::MAX),
    }
}

/// Watches the clocks for the rest of the run and calls `on_jump` (awaited) at each jump.
pub async fn watch<F, Fut>(on_jump: F)
where
    F: Fn(Jump) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (mut wall, mut mono) = (SystemTime::now(), Instant::now());
    loop {
        tokio::time::sleep(TICK).await;
        let (now_wall, now_mono) = (SystemTime::now(), Instant::now());
        let jump = judge(wall_moved(wall, now_wall), now_mono.duration_since(mono));
        (wall, mono) = (now_wall, now_mono);
        if let Some(jump) = jump {
            log::warn!("[lock] {jump:?}: locking the open profile");
            on_jump(jump).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_tick_is_nothing() {
        assert_eq!(judge(5_000, Duration::from_secs(5)), None);
        assert_eq!(judge(5_900, Duration::from_millis(5_100)), None, "small corrections");
        assert_eq!(judge(4_000, Duration::from_secs(5)), None, "a second back is a correction");
        assert_eq!(judge(30_000, Duration::from_secs(30)), None, "a busy machine, under a minute");
    }

    #[test]
    fn sleeping_is_seen_on_either_clock() {
        // Linux: the monotonic clock stood still while suspended, the system clock moved on.
        assert_eq!(judge(3_600_000, Duration::from_secs(5)), Some(Jump::Slept));
        // Windows: both moved on.
        assert_eq!(judge(3_600_000, Duration::from_secs(3_600)), Some(Jump::Slept));
    }

    #[test]
    fn a_clock_turned_back_is_seen() {
        assert_eq!(judge(-86_400_000, Duration::from_secs(5)), Some(Jump::ClockBack));
        assert_eq!(judge(1_000, Duration::from_secs(5)), Some(Jump::ClockBack), "4 s behind the monotonic clock");
        let now = SystemTime::now();
        assert_eq!(wall_moved(now, now - Duration::from_secs(3)), -3_000);
        assert_eq!(wall_moved(now, now + Duration::from_secs(3)), 3_000);
    }
}
