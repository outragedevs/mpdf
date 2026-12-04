//! When the wheel turns during a scroll run.
//!
//! A run is a warm-up (the app opens the PDF and settles), a scroll phase of evenly spaced wheel
//! notches, then an idle phase in which the counters keep recording so the app's quiet cost shows.

use serde::{Deserialize, Serialize};

/// The phases of one scroll run, in milliseconds after the run start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Time between launching the app and the first notch.
    pub warmup_ms: u32,
    /// Length of the scroll phase.
    pub scroll_ms: u32,
    /// Wheel notches sent per second during the scroll phase.
    pub notches_per_second: u32,
    /// Time recorded after the last notch, with no input.
    pub idle_ms: u32,
}

impl Default for Plan {
    fn default() -> Self {
        Self { warmup_ms: 5_000, scroll_ms: 20_000, notches_per_second: 20, idle_ms: 10_000 }
    }
}

/// Each notch's milliseconds after the run start, in order. A plan with no notches per second
/// or no scroll time has none.
#[cfg_attr(not(test), allow(dead_code, reason = "read by the Windows agent's wheel driver, which is not built yet"))]
pub fn wheel_offsets(plan: &Plan) -> Vec<u32> {
    let rate = u64::from(plan.notches_per_second);
    if rate == 0 {
        return Vec::new();
    }
    // u64 throughout: `scroll_ms * rate` overflows u32 for long runs at high rates.
    let count = u64::from(plan.scroll_ms).saturating_mul(rate) / 1_000;
    (0..count)
        .map(|i| {
            let offset = u64::from(plan.warmup_ms).saturating_add(i.saturating_mul(1_000) / rate);
            u32::try_from(offset).unwrap_or(u32::MAX)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_plan_sends_400_evenly_spaced_notches_after_the_warmup() {
        let offsets = wheel_offsets(&Plan::default());
        assert_eq!(offsets.len(), 400);
        assert_eq!(offsets[0], 5_000);
        assert!(offsets.windows(2).all(|w| w[1] - w[0] == 50));
        assert!(*offsets.last().unwrap() < 25_000);
    }
}
