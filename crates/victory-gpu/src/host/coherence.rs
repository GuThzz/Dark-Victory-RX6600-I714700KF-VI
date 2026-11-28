//! Opt-in counters for the transport experiment. No per-page logs or locks.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum Metric {
    StaleNs,
    MergeNs,
    PageNs,
    ExaminedBytes,
    ExaminedDwords,
    Pages,
    Runs,
    SentBytes,
    WholeWordBytes,
    PartialEdges,
    UnmappedRead,
    Unwatched,
    NoJournal,
    Cap,
    NoSnapshot,
    CardBeforeNs,
    CardDeclareNs,
    CardGatherNs,
    CardSetupNs,
    CardCompareNs,
    RecordNs,
    PlanNs,
    FillNs,
    UploadBytes,
    Copies,
    ScatterWords,
    Dispatches,
    RehashDispatches,
    Barriers,
    PoolHit,
    PoolMiss,
    AllocFail,
    ScatterUnavailable,
    Count,
}

const NAMES: [&str; Metric::Count as usize] = [
    "stale_ns",
    "merge_ns",
    "page_ns",
    "examined_bytes",
    "examined_dwords",
    "pages",
    "runs",
    "under_bytes",
    "whole_word_bytes",
    "partial_edges",
    "unmapped_read",
    "unwatched",
    "no_journal",
    "cap",
    "no_snapshot",
    "card_before_ns",
    "card_declare_ns",
    "card_gather_ns",
    "card_setup_ns",
    "card_compare_ns",
    "record_ns",
    "plan_ns",
    "fill_ns",
    "upload_bytes",
    "copies",
    "scatter_words",
    "dispatches",
    "rehash_dispatches",
    "barriers",
    "pool_hit",
    "pool_miss",
    "alloc_fail",
    "scatter_unavailable",
];
static COUNTERS: [AtomicU64; Metric::Count as usize] =
    [const { AtomicU64::new(0) }; Metric::Count as usize];

// Buckets in microseconds: <250, <1,000, <4,000, <16,000, and longer.
static SETTLES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *ON.get_or_init(|| std::env::var_os("VICTORY_COHERENCE_STATS").is_some_and(|v| v == "1"))
}

pub(crate) fn add(metric: Metric, amount: u64) {
    if enabled() && amount != 0 {
        COUNTERS[metric as usize].fetch_add(amount, Relaxed);
    }
}

pub(crate) struct Timer(Metric, Option<Instant>);

pub(crate) fn time(metric: Metric) -> Timer {
    Timer(metric, enabled().then(Instant::now))
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            COUNTERS[self.0 as usize].fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        }
    }
}

pub(crate) fn stale_wait(us: u64) {
    if enabled() {
        SETTLES[0].fetch_add(1, Relaxed);
        SETTLES[1].fetch_add(us, Relaxed);
        SETTLES[2].fetch_max(us, Relaxed);
        let bucket = [250, 1_000, 4_000, 16_000].partition_point(|&limit| limit <= us);
        SETTLES[3 + bucket].fetch_add(1, Relaxed);
    }
}

pub(super) fn log(frames: f64) {
    if !enabled() {
        return;
    }
    let values = COUNTERS.each_ref().map(|n| n.swap(0, Relaxed));
    let [waits, wait_us, max_us, a, b, c, d, e] = SETTLES.each_ref().map(|n| n.swap(0, Relaxed));
    let counters = NAMES
        .iter()
        .zip(values)
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(frames, waits, wait_us, max_us, buckets = ?[a, b, c, d, e], %counters, "coherence transport interval");
}
