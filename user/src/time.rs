//! Monotonic time since boot (PIT-based, ~10 ms resolution).

use crate::sys;

pub fn uptime_ms() -> u64 {
    sys::uptime().0
}

pub fn ticks() -> u64 {
    sys::uptime().1
}

pub fn sleep_ms(ms: u64) {
    let _ = sys::sleep_ms(ms);
}

/// "1h 02m 03.45s" style formatting helper.
pub struct Duration(pub u64);

impl core::fmt::Display for Duration {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let ms = self.0;
        let (hours, minutes) = (ms / 3_600_000, ms / 60_000 % 60);
        let (seconds, centis) = (ms / 1000 % 60, ms % 1000 / 10);
        if hours > 0 {
            write!(
                formatter,
                "{hours}h {minutes:02}m {seconds:02}.{centis:02}s"
            )
        } else if minutes > 0 {
            write!(formatter, "{minutes}m {seconds:02}.{centis:02}s")
        } else {
            write!(formatter, "{seconds}.{centis:02}s")
        }
    }
}
