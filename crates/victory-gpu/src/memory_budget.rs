//! Shared, short-lived DXGI and system memory sample. Admission uses
//! headroom and hysteresis; the OS remains the owner of residency.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MIB: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Budget {
    pub(crate) physical: Option<u64>,
    pub(crate) commit: Option<u64>,
    pub(crate) video: Option<[u64; 4]>,
    pub(crate) system_limited: bool,
    pub(crate) local_limited: bool,
}

impl Budget {
    fn observed(self, system: Option<[u64; 2]>, video: Option<[u64; 4]>) -> Self {
        let (physical, commit, system_limited) = match system {
            None => (self.physical, self.commit, self.system_limited),
            Some([physical, commit]) => {
                let (phys_floor, commit_floor) = if self.system_limited {
                    (768 * MIB, 1280 * MIB)
                } else {
                    (384 * MIB, 640 * MIB)
                };
                (Some(physical), Some(commit), physical < phys_floor || commit < commit_floor)
            }
        };
        let video = video.or(self.video);
        let local_limited = video.filter(|v| v[0] != 0).is_some_and(|[budget, usage, ..]| {
            usage >= budget / 100 * if self.local_limited { 91 } else { 97 }
        });
        Self { physical, commit, video, system_limited, local_limited }
    }

    pub(crate) fn system_headroom(self) -> Option<u64> {
        self.physical.zip(self.commit).map(|(physical, commit)| physical.min(commit))
    }

    pub(crate) fn staging_can_grow(self) -> bool {
        !self.system_limited
            && self.video.is_none_or(|[_, _, budget, used]| budget == 0 || used < budget / 100 * 94)
    }

    pub(crate) fn prefetch_bytes(self, ceiling: u64) -> u64 {
        if !self.staging_can_grow() || self.local_limited {
            return 0;
        }
        let headroom = self.system_headroom().unwrap_or(4 * ceiling);
        ceiling.min(headroom.saturating_sub(streaming_scratch_bytes()) / 8)
    }
}

static LAST: Mutex<Budget> = Mutex::new(Budget {
    physical: None, commit: None, video: None, system_limited: false, local_limited: false,
});

/// Inspection leaves the admission policy and its sampling cadence alone.
pub(crate) fn last_sample() -> Budget {
    *LAST.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn current() -> Budget {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT.load(Relaxed);
    if now >= next && NEXT.compare_exchange(next, now.saturating_add(125), Relaxed, Relaxed).is_ok() {
        // Only the sampled values and the hysteresis state use the lock.
        let system = crate::host::system_memory_available();
        let video = crate::host::host().and_then(|host| host.video_memory());
        let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
        *last = last.observed(system, video);
        *last
    } else {
        *LAST.lock().unwrap_or_else(|error| error.into_inner())
    }
}

static STREAM_SCRATCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn streaming_scratch_bytes() -> u64 {
    STREAM_SCRATCH.load(Relaxed)
}

fn stream_limit(budget: Budget) -> u64 {
    budget.system_headroom().map_or(u64::MAX, |headroom| headroom / 16)
}

/// Use the latest Windows sample, keeping DXGI calls outside scheduler locks.
pub fn streaming_scratch_limit() -> u64 {
    stream_limit(last_sample())
}

/// Transient bytes reserved for a decode or scatter request while its worker runs.
#[must_use]
pub struct StreamingScratch(u64);

pub fn streaming_scratch(bytes: u64) -> StreamingScratch {
    STREAM_SCRATCH.fetch_add(bytes, Relaxed);
    StreamingScratch(bytes)
}

impl Drop for StreamingScratch {
    fn drop(&mut self) {
        STREAM_SCRATCH.fetch_sub(self.0, Relaxed);
    }
}

static NATIVE_FRAME_US: AtomicU64 = AtomicU64::new(0);

pub(crate) fn observe_native_frame(us: u64) {
    let _ = NATIVE_FRAME_US.fetch_update(Relaxed, Relaxed, |old| {
        let us = us.min(250_000);
        Some(if old == 0 { us } else { (old * 7 + us) / 8 })
    });
}

pub(crate) fn copy_batch_bytes(maximum: u64) -> u64 {
    let budget = current();
    let frame = NATIVE_FRAME_US.load(Relaxed);
    if !budget.staging_can_grow() {
        maximum / 4
    } else if frame > 60_000 {
        maximum / 2
    } else {
        maximum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_pressure_limits_require_headroom_before_reopening() {
        let base = Budget::default();
        let constrained = base.observed(Some([300 * MIB, 4 << 30]), Some([8000, 7800, 5000, 4000]));
        assert!(constrained.system_limited && constrained.local_limited);
        assert_eq!(constrained.prefetch_bytes(96 * MIB), 0);
        let between = constrained.observed(Some([600 * MIB, 1100 * MIB]), Some([8000, 7500, 5000, 4000]));
        assert!(between.system_limited && between.local_limited);
        let recovered = between.observed(Some([900 * MIB, 1800 * MIB]), Some([8000, 7000, 5000, 4000]));
        assert!(!recovered.system_limited && !recovered.local_limited);
        assert_eq!(recovered.prefetch_bytes(96 * MIB), 96 * MIB);
    }

    #[test]
    fn streaming_admission_leaves_headroom_for_the_title() {
        assert_eq!(stream_limit(Budget::default()), u64::MAX);
        let budget = Budget::default().observed(Some([8 << 30, 256 << 20]), None);
        assert_eq!(stream_limit(budget), 16 << 20);
    }

    #[test]
    fn nonlocal_budget_guards_speculative_staging() {
        let budget = Budget::default().observed(Some([4 << 30, 4 << 30]), Some([8000, 4000, 1000, 955]));
        assert!(!budget.staging_can_grow());
        assert!(!budget.local_limited);
    }
}
