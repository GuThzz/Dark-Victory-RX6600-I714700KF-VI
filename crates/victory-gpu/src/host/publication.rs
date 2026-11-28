//! Candidate producers for reads observed at the compatibility boundary.
//! An overlap with a shader declaration does not prove a shader wrote bytes.
use super::Sent;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy)]
struct Write {
    capture: usize,
    from: usize,
    to: usize,
    submission: u64,
    host_fence: u64,
    shadow: Option<u64>,
    physical: Option<crate::inplace::PhysicalRange>,
    kind: &'static str,
    seen: u8,
}

#[derive(Clone, Copy)]
struct Signal {
    capture: usize,
    address: usize,
    value: u64,
    host_fence: u64,
    address_exposed: bool,
    seen: u8,
}

static WRITES: Mutex<VecDeque<Write>> = Mutex::new(VecDeque::new());
static SIGNALS: Mutex<VecDeque<Signal>> = Mutex::new(VecDeque::new());

pub(crate) fn active() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_PUBLICATION_TRACE")) && crate::timeline::on()
}

pub(super) fn record(sent: &Sent, host_fence: u64) {
    if !active() {
        return;
    }
    let mut writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let capture = crate::timeline::capture_epoch();
    let mut add = |from, to, shadow, kind| {
        if from < to {
            if writes.len() == 4096 {
                writes.pop_front();
            }
            writes.push_back(Write {
                capture, from, to, submission: sent.number, host_fence, shadow,
                physical: crate::inplace::physical_range(from, to - from), kind, seen: 0,
            });
        }
    };
    for (shadow, ranges) in &sent.back {
        for &(from, to) in ranges {
            add(from, to, Some(shadow.id()), "shader write declaration");
        }
    }
    for &(from, to) in &sent.texture_back_ranges {
        add(from, to, None, "texture readback");
    }
    for &(from, _, size) in &sent.writes {
        add(from, from.saturating_add(size), None, "bottom-of-pipe write");
    }
}

pub(super) fn signal(address: usize, value: u64, host_fence: u64) {
    if active() {
        let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        if signals.len() == 512 {
            signals.pop_front();
        }
        signals.push_back(Signal {
            capture: crate::timeline::capture_epoch(), address, value, host_fence,
            address_exposed: crate::fence::gpu_address_exposed(address), seen: 0,
        });
    }
}

pub(crate) fn memory(consumer: &'static str, from: usize, bytes: usize, met: Option<bool>) {
    if !active() {
        return;
    }
    let to = from.saturating_add(bytes);
    let physical = crate::inplace::physical_range(from, bytes);
    let capture = crate::timeline::capture_epoch();
    let phase = match met {
        Some(true) => 1,
        Some(false) => 2,
        None if consumer == "resource Map exposes a CPU alias" => 8,
        None => 4,
    };
    let candidate = {
        let mut writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let overlaps = |r: &Write| {
            r.capture == capture && match (physical, r.physical) {
                (Some(read), Some(write)) => read.backing == write.backing
                    && read.offset < write.offset.saturating_add((r.to - r.from) as u64)
                    && write.offset < read.offset.saturating_add(bytes as u64),
                (None, None) => r.from < to && from < r.to,
                _ => false,
            }
        };
        // Prefer a concrete store for a value check over a broad declaration.
        let concrete = if met.is_some() {
            writes.iter().rposition(|r| overlaps(r) && r.kind == "bottom-of-pipe write")
        } else {
            None
        };
        let found = concrete.or_else(|| writes.iter().rposition(overlaps));
        let Some(found) = found.and_then(|i| writes.get_mut(i)) else { return };
        if found.seen & phase != 0 {
            return;
        }
        found.seen |= phase;
        *found
    };
    tracing::info!(
        consumer, address = %format_args!("{from:#x}"), bytes, ?met,
        producer = candidate.kind, producer_from = %format_args!("{:#x}", candidate.from),
        producer_to = %format_args!("{:#x}", candidate.to), shadow = ?candidate.shadow,
        read_mapping = ?physical, write_mapping = ?candidate.physical,
        submission = candidate.submission, host_fence = candidate.host_fence,
        relay_retired = candidate.submission <= super::FINISHED.load(std::sync::atomic::Ordering::Acquire),
        capture, frame = crate::queue::presented(), tick = crate::timeline::ticks(),
        "observed publication overlap"
    );
}

pub(crate) fn fence(address: usize, observed: u64, wanted: Option<u64>) {
    if !active() {
        return;
    }
    let capture = crate::timeline::capture_epoch();
    let signal = {
        let mut signals = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(signal) = signals.iter_mut().rev().find(|s| {
            s.capture == capture && address == s.address && wanted.map_or(s.value == observed, |value| s.value >= value)
        }) else { return };
        let phase = if wanted.is_some_and(|value| observed < value) { 2 } else { 1 };
        if signal.seen & phase != 0 {
            return;
        }
        signal.seen |= phase;
        *signal
    };
    tracing::info!(
        fence = %format_args!("{address:#x}"), observed, ?wanted,
        queued_value = signal.value, host_fence = signal.host_fence,
        address_exposed = signal.address_exposed,
        capture, frame = crate::queue::presented(), tick = crate::timeline::ticks(),
        "observed queued fence consumer"
    );
}
