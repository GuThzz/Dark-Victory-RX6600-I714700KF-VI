//! Placement for CPU-owned buffer snapshots. Guest addresses and shader
//! writable resources never enter this allocator.
use super::*;
use std::sync::atomic::AtomicU64;

const CHUNK: u64 = 256 << 10;
const MAX_LOCAL: u64 = 32 << 20;
const MAX_IDLE: u64 = 4 << 20;

/// Drains write-combining stores on the thread that produced them, before
/// the submitting thread can send commands reading the mapping.
pub(super) fn publish_writes() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is available on x86-64.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

#[derive(Clone, Copy)]
pub(super) enum Usage {
    RootConstants,
    TransportSource,
}

impl Usage {
    fn label(self) -> &'static str {
        match self {
            Self::RootConstants => "root constants",
            Self::TransportSource => "coherence transport source",
        }
    }
}

pub(super) fn constants_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_GPU_UPLOAD_CONSTANTS").is_none_or(|value| value != "0")
    })
}

static LOCAL: AtomicU64 = AtomicU64::new(0);
static RETRY_AFTER: AtomicU64 = AtomicU64::new(0);
static POOL: Mutex<Spare<LocalBuffer>> = Mutex::new(Spare::new());
// Chunks created, pooled chunks reused, snapshots, snapshot bytes, fallbacks,
// repeated-list fence waits and their microseconds.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(super) struct LocalBuffer {
    pub(super) buffer: ID3D12Resource,
    pub(super) data: usize,
    _charge: Charge,
}

struct Charge(u64);

impl Drop for Charge {
    fn drop(&mut self) {
        LOCAL.fetch_sub(self.0, Ordering::Relaxed);
    }
}

fn fits(memory: Option<[u64; 4]>, next: u64) -> bool {
    memory.is_some_and(|[budget, used, ..]| {
        let limit = (budget / 10 * 8).min(budget.saturating_sub(256 << 20));
        used < limit && next <= limit - used
    })
}

pub(super) fn allocate(host: &Host, size: u64, usage: Usage) -> Option<LocalBuffer> {
    let now = now_ms();
    if !host.mapped_card_memory() || now < RETRY_AFTER.load(Ordering::Relaxed) {
        return None;
    }
    let budget = crate::memory_budget::current();
    if budget.local_limited || !fits(budget.video, MAX_LOCAL) {
        RETRY_AFTER.fetch_max(now + 250, Ordering::Relaxed);
        return None;
    }
    // Account for the committed allocation's minimum alignment.
    let charged =
        size.checked_next_multiple_of(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64)?;
    if LOCAL
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            used.checked_add(charged)
                .filter(|&total| total <= MAX_LOCAL)
        })
        .is_err()
    {
        RETRY_AFTER.fetch_max(now + 250, Ordering::Relaxed);
        return None;
    }
    let charge = Charge(charged);
    let Some((buffer, data)) = host.mapped_card_buffer(size) else {
        RETRY_AFTER.fetch_max(now + 1_000, Ordering::Relaxed);
        return None;
    };
    let kind = usage.label();
    name(&buffer, || format!("GPU upload {kind}"));
    STATS[0].fetch_add(1, Ordering::Relaxed);
    Some(LocalBuffer {
        buffer,
        data: data as usize,
        _charge: charge,
    })
}

#[cfg(feature = "diagnostics")]
pub(super) fn allocated_bytes() -> u64 {
    LOCAL.load(Ordering::Relaxed)
}

pub(super) fn trim(memory: Option<[u64; 4]>, ram: Option<u64>) {
    if LOCAL.load(Ordering::Relaxed) != 0
        && (!fits(memory, CHUNK) || ram.is_some_and(|bytes| bytes < 512 << 20))
    {
        let idle = std::mem::replace(
            &mut *POOL.lock().unwrap_or_else(|e| e.into_inner()),
            Spare::new(),
        );
        drop(idle);
    }
}

/// Only this list can write its chunks. Commands bind their GPU VA directly.
#[derive(Default)]
pub(super) struct Constants {
    chunks: Mutex<Vec<LocalBuffer>>,
    used: AtomicU64,
    fence: AtomicU64,
}

impl Constants {
    pub(super) fn take(&self, host: &Host, len: u64) -> Option<(u64, *mut u8)> {
        let len = len.max(1).checked_next_multiple_of(256)?;
        if len > CHUNK {
            return None;
        }
        let mut chunks = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        let at = self.used.load(Ordering::Relaxed);
        let offset = at % CHUNK;
        let (chunk, offset) = if offset + len > CHUNK || at / CHUNK >= chunks.len() as u64 {
            let spare = POOL.lock().unwrap_or_else(|e| e.into_inner()).take(CHUNK);
            let buffer = match spare {
                Some(buffer) => {
                    STATS[1].fetch_add(1, Ordering::Relaxed);
                    buffer
                }
                None => allocate(host, CHUNK, Usage::RootConstants)?,
            };
            chunks.push(buffer);
            (chunks.len() as u64 - 1, 0)
        } else {
            (at / CHUNK, offset)
        };
        self.used
            .store(chunk * CHUNK + offset + len, Ordering::Relaxed);
        let chosen = &chunks[chunk as usize];
        // SAFETY: the list retains the buffer through its last execution.
        let gpu = unsafe { chosen.buffer.GetGPUVirtualAddress() };
        Some((gpu + offset, (chosen.data + offset as usize) as *mut u8))
    }

    pub(super) fn submitted(&self, fence: u64) {
        if self.used.load(Ordering::Relaxed) != 0 {
            self.fence.store(fence, Ordering::Relaxed);
        }
    }

    pub(super) fn in_use(&self) -> bool {
        self.used.load(Ordering::Relaxed) != 0
    }

    pub(super) fn bytes(&self) -> u64 {
        self.used.load(Ordering::Relaxed).div_ceil(CHUNK) * CHUNK
    }

    pub(super) fn wait(&self, host: &Host) {
        let fence = self.fence.load(Ordering::Relaxed);
        if fence == 0 {
            return;
        }
        // SAFETY: this is the direct queue's fence. A null event blocks the
        // caller until the value is reached.
        unsafe {
            let completed = host.fence.GetCompletedValue();
            if completed == u64::MAX {
                fail(format_args!(
                    "device removed before reusing root constant upload memory"
                ));
            }
            if completed < fence {
                let began = std::time::Instant::now();
                if let Err(error) = host.fence.SetEventOnCompletion(fence, HANDLE::default()) {
                    fail(format_args!(
                        "waiting for root constant upload memory failed ({error})"
                    ));
                }
                if host.fence.GetCompletedValue() == u64::MAX {
                    fail(format_args!(
                        "device removed while waiting for root constant upload memory"
                    ));
                }
                STATS[5].fetch_add(1, Ordering::Relaxed);
                STATS[6].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                stood(began);
            }
        }
    }

    pub(super) fn recycle(&self) {
        self.used.store(0, Ordering::Relaxed);
        self.fence.store(0, Ordering::Relaxed);
        let chunks = std::mem::take(&mut *self.chunks.lock().unwrap_or_else(|e| e.into_inner()));
        if chunks.is_empty() {
            return;
        }
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let retired: Vec<_> = chunks
            .into_iter()
            .filter_map(|chunk| pool.give(chunk, CHUNK, MAX_IDLE))
            .collect();
        drop(pool);
        drop(retired);
    }
}

impl Drop for Constants {
    fn drop(&mut self) {
        if self.fence.load(Ordering::Relaxed) != 0
            && let Some(host) = host()
        {
            self.wait(host);
        }
        self.recycle();
    }
}

pub(super) fn note(len: u64, local: bool) {
    if local {
        STATS[2].fetch_add(1, Ordering::Relaxed);
        STATS[3].fetch_add(len, Ordering::Relaxed);
    } else {
        STATS[4].fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn log() {
    let [created, reused, snapshots, bytes, fallback, waits, wait_us] =
        STATS.each_ref().map(|stat| stat.swap(0, Ordering::Relaxed));
    if created | reused | snapshots | fallback | waits != 0 {
        tracing::info!(
            created,
            reused,
            snapshots,
            bytes,
            fallback,
            waits,
            wait_us,
            allocated_bytes = LOCAL.load(Ordering::Relaxed),
            "GPU upload buffers"
        );
    }
}

/// A list's upload buffer, with the mapping it was made with: `usize` rather
/// than a pointer so that the pool of them can be a static.
pub(super) struct Upload {
    pub(super) buffer: ID3D12Resource,
    data: usize,
    /// The bytes it was made with, which is at least what was asked and what
    /// the pool counts: the list may use all of it.
    pub(super) size: u64,
    /// Whether the card writes it (`Host::shared_buffer`), which is a
    /// different heap than the CPU's upload one.
    shared: bool,
}

impl Upload {
    /// The CPU pointer the list fills.
    pub(super) fn at(&self) -> *mut u8 {
        self.data as *mut u8
    }
}

/// The most bytes of one kept upload buffer: bigger ones are the texture
/// pool's staging to reuse (`crate::pool::staging`), and holding a few large
/// ones is what the memory is short of.
const UPLOAD_SPARE_MAX_ONE: u64 = 32 << 20;
/// The most bytes of them kept while no list holds any, and half of it while
/// the PC's memory is short.
const UPLOAD_SPARE: u64 = 128 << 20;

/// Upload buffers no list holds, and their bytes.
static SPARED: Mutex<Vec<Upload>> = Mutex::new(Vec::new());
static SPARED_BYTES: AtomicU64 = AtomicU64::new(0);
// Upload buffers made, taken from the pool, and given back and not kept.
static SPARE_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether a buffer of `size` bytes left by a list is kept for the next one:
/// the pool has `budget` bytes in all, `kept` of them used, and the buffer has
/// `held` owners. One a descriptor slot, a held submission or another list
/// still holds is never kept: the next list would write under whoever reads it
/// (victory-amd #13, where the buffer was pooled while held twice and the run
/// lost the device with it).
fn upload_is_spare(size: u64, budget: u64, kept: u64, held: u32) -> bool {
    budget != 0
        && size <= UPLOAD_SPARE_MAX_ONE
        && kept.saturating_add(size) <= budget
        && held == 1
}

/// The bytes a buffer of `size` asked for is made with: powers of two up to
/// 1 MiB and MiB steps above it, so that the next list's ask finds the same
/// buffer again.
fn upload_alloc_size(size: u64) -> u64 {
    let size = size.max(4096);
    if size <= 1 << 20 {
        size.next_power_of_two()
    } else {
        size.next_multiple_of(1 << 20)
    }
}

/// The bytes of upload buffers to keep while no list holds them: kept by
/// default, and `VICTORY_UPLOAD_POOL=0` gives them back
/// (`VICTORY_UPLOAD_SPARE_MB` sets the bytes instead, 0: none), then up to
/// [`UPLOAD_SPARE`], half of it with less than 2 GiB of headroom, none with
/// less than 256 MiB and none for two seconds after an allocation failed — the
/// buffers the run could not make are not the ones it should be holding for
/// later.
///
/// Before, every list made its upload buffers anew and freed them at its reset
/// — hundreds of committed buffers a second while the world streamed, which is
/// what kept commit headroom low enough for the trimming to latch on (the loop
/// victory-amd ecd57c1 and eb7ca47 broke).
pub(super) fn spare_budget() -> u64 {
    static ASKED: OnceLock<Option<u64>> = OnceLock::new();
    if let Some(mb) = *ASKED.get_or_init(|| {
        std::env::var("VICTORY_UPLOAD_SPARE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    }) {
        return mb << 20;
    }
    if !crate::toggled!("VICTORY_UPLOAD_POOL") || crate::memory_budget::keeping_is_risky() {
        return 0;
    }
    match crate::memory_budget::last_sample().system_headroom() {
        Some(bytes) if bytes < 256 << 20 => 0,
        Some(bytes) if bytes < 2 << 30 => UPLOAD_SPARE / 2,
        _ => UPLOAD_SPARE,
    }
}

/// An upload buffer of at least `size` bytes, for a list: a kept one
/// ([`spare_budget`]) or a new one of [`upload_alloc_size`] bytes.
pub(super) fn take_upload(host: &Host, size: u64, shared: bool) -> Option<Upload> {
    if spare_budget() != 0 {
        let mut spares = SPARED.lock().unwrap_or_else(|e| e.into_inner());
        // The smallest that fits, and none much bigger: a 4 KiB ask should not
        // spend a 4 MiB buffer a large upload needs.
        let max_fit = size.saturating_mul(2).max(256 << 10);
        let found = spares.iter().position(|u| u.shared == shared && u.size >= size && u.size <= max_fit);
        if let Some(at) = found {
            let kept = spares.swap_remove(at);
            SPARED_BYTES.fetch_sub(kept.size, Ordering::Relaxed);
            SPARE_STATS[1].fetch_add(1, Ordering::Relaxed);
            return Some(kept);
        }
    }
    let alloc = upload_alloc_size(size);
    let (buffer, data) = if shared { host.shared_buffer(alloc)? } else { host.upload_buffer(alloc)? };
    name(&buffer, || format!("list upload {alloc:#x}"));
    SPARE_STATS[0].fetch_add(1, Ordering::Relaxed);
    Some(Upload { buffer, data: data as usize, size: alloc, shared })
}

/// A list is done with `uploads` (its submission ran and it was reset, or it
/// was dropped): kept for the next list, or freed.
pub(super) fn give_uploads(uploads: Vec<Upload>) {
    if uploads.is_empty() {
        return;
    }
    let budget = spare_budget();
    let mut freed = Vec::new();
    {
        let mut spares = SPARED.lock().unwrap_or_else(|e| e.into_inner());
        for upload in uploads {
            // (Read past the interface's own: what keeps it is the question
            // of whether anyone else is still looking at its bytes.)
            let held = references(&upload.buffer);
            let bytes = SPARED_BYTES.load(Ordering::Relaxed);
            if upload_is_spare(upload.size, budget, bytes, held) {
                SPARED_BYTES.fetch_add(upload.size, Ordering::Relaxed);
                spares.push(upload);
            } else {
                SPARE_STATS[2].fetch_add(1, Ordering::Relaxed);
                freed.push(upload);
            }
        }
    }
    // COM releases, outside the pool's lock.
    drop(freed);
}

/// Gives kept upload buffers back beyond `budget`: what the sweep does while
/// the PC's memory is short, so that the pool shrinks without waiting for a
/// list to hand one back.
pub(super) fn trim_spares(budget: u64) {
    let gone = {
        let mut spares = SPARED.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = SPARED_BYTES.load(Ordering::Relaxed);
        if spares.is_empty() || bytes <= budget {
            return;
        }
        let mut n = 0;
        let mut left = bytes;
        while n < spares.len() && left > budget {
            left = left.saturating_sub(spares[n].size);
            n += 1;
        }
        SPARED_BYTES.store(left, Ordering::Relaxed);
        spares.drain(..n).collect::<Vec<_>>()
    };
    drop(gone);
}

/// For the memory line: upload buffers made since the start, taken from the
/// pool, given back and not kept, and the bytes kept now.
#[cfg(feature = "diagnostics")]
pub(super) fn spare_stats() -> [u64; 4] {
    [
        SPARE_STATS[0].load(Ordering::Relaxed),
        SPARE_STATS[1].load(Ordering::Relaxed),
        SPARE_STATS[2].load(Ordering::Relaxed),
        SPARED_BYTES.load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spare_uploads_are_kept_only_within_their_budget() {
        let mib = 1 << 20;
        // Nothing is kept until the pool is asked for (budget 0), nor past its
        // bytes, nor one something else still holds.
        assert!(!upload_is_spare(4096, 0, 0, 1));
        assert!(upload_is_spare(4096, 128 * mib, 0, 1));
        assert!(!upload_is_spare(4096, 128 * mib, 128 * mib, 1));
        assert!(!upload_is_spare(4 * mib, 2 * mib, 0, 1));
        assert!(!upload_is_spare(64 * mib, 128 * mib, 0, 1), "bigger than one may be");
        assert!(!upload_is_spare(4096, 128 * mib, 0, 2), "a slot holds it");
        assert!(upload_is_spare(1, 128 * mib, 128 * mib - 1, 1), "the last byte of the budget");
    }

    #[test]
    fn spare_uploads_round_up_to_sizes_that_get_reused() {
        assert_eq!(upload_alloc_size(0), 4096);
        assert_eq!(upload_alloc_size(100), 4096, "a buffer's minimum");
        assert_eq!(upload_alloc_size(5000), 8192);
        assert_eq!(upload_alloc_size(1 << 20), 1 << 20);
        assert_eq!(upload_alloc_size((1 << 20) + 1), 2 << 20);
        assert_eq!(upload_alloc_size(3 << 20), 3 << 20);
    }

    #[test]
    fn local_budget_reserves_streaming_headroom() {
        let mib = 1 << 20;
        assert!(!fits(None, 1));
        assert!(!fits(Some([128 * mib, 0, 0, 0]), 1));
        assert!(fits(Some([8 << 30, 6 << 30, 0, 0]), CHUNK));
        assert!(!fits(Some([8 << 30, 7 << 30, 0, 0]), CHUNK));
    }

    #[test]
    #[ignore = "requires a hardware D3D12 GPU with GPU upload support"]
    fn hardware_upload_equivalence_and_fence() {
        let host = create().expect("D3D12 host");
        let supported = host.mapped_card_memory();
        if let Some(adapter) = &host.adapter {
            // SAFETY: description of the device's own adapter.
            let desc = unsafe { adapter.GetDesc1() }.unwrap();
            let name = String::from_utf16_lossy(&desc.Description);
            println!("adapter={}", name.trim_end_matches('\0'));
        }
        println!(
            "GPUUploadHeapSupported={supported} DXGI bytes={:?}",
            host.video_memory()
        );
        if !supported {
            return;
        }

        let constants = Constants::default();
        let input = (0..CHUNK as usize)
            .map(|i| ((i * 19) ^ (i >> 4)) as u8)
            .collect::<Vec<_>>();
        let (gpu, to) = constants.take(&host, 64 << 10).expect("GPU upload chunk");
        let (gpu2, to2) = constants.take(&host, 101).expect("same GPU upload chunk");
        assert_eq!(gpu % 256, 0);
        assert_eq!(gpu2 - gpu, 64 << 10);
        let local = constants.chunks.lock().unwrap()[0].buffer.clone();
        let (system, system_data) = host.upload_buffer(CHUNK).unwrap();
        let out = host.read_back_buffer(CHUNK).unwrap();
        let mut props = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: live buffers, separate test queue and fence, only the
        // readback buffer is read after GPU completion.
        unsafe {
            local.GetHeapProperties(Some(&mut props), None).unwrap();
            assert_eq!(props.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
            assert_eq!(local.GetDesc().Flags, D3D12_RESOURCE_FLAG_NONE);
            let copy = |data, offset, count| {
                std::ptr::copy_nonoverlapping(input.as_ptr().add(offset), data, count);
            };
            copy(to, 1, 64 << 10);
            copy(to2, 17, 101);
            publish_writes();
            copy(system_data, 1, 64 << 10);
            copy(system_data.add(64 << 10), 17, 101);
            publish_writes();

            let allocator: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .unwrap();
            let bytes = (64 << 10) + 101;
            list.CopyBufferRegion(&out, 0, &local, 0, bytes);
            list.CopyBufferRegion(&out, bytes, &system, 0, bytes);
            list.Close().unwrap();
            let gate: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue.Wait(&gate, 1).unwrap();
            host.queue
                .ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue.Signal(&host.fence, 1).unwrap();
            constants.submitted(1);
            assert_eq!(host.fence.GetCompletedValue(), 0);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    gate.Signal(1).unwrap();
                });
                constants.wait(&host);
                assert_eq!(host.fence.GetCompletedValue(), 1);
            });
            let mut data = std::ptr::null_mut();
            out.Map(0, None, Some(&mut data)).unwrap();
            let all = std::slice::from_raw_parts(data.cast::<u8>(), 2 * bytes as usize);
            let (actual, reference) = all.split_at(bytes as usize);
            assert_eq!(actual, reference);
            assert_eq!(&actual[..64 << 10], &input[1..1 + (64 << 10)]);
            assert_eq!(&actual[64 << 10..], &input[17..118]);
            out.Unmap(0, None);

            for size in [256, 4096, 64 << 10] {
                for scattered in [false, true] {
                    for (kind, data) in [("UPLOAD", system_data), ("GPU_UPLOAD", to)] {
                        let count = (CHUNK as usize / size).min(4096);
                        let mut trials = [0; 7];
                        for ns in &mut trials {
                            let start = std::time::Instant::now();
                            for i in 0..count {
                                let slot = if scattered { i * 7919 % count } else { i };
                                let offset = slot * size;
                                copy(data.add(offset), offset, size);
                            }
                            publish_writes();
                            *ns = start.elapsed().as_nanos() / count as u128;
                        }
                        trials.sort_unstable();
                        println!(
                            "{kind} size={size} scattered={scattered} write_ns={}",
                            trials[3]
                        );
                    }
                }
            }
        }
        // The list owned the chunks until the queue finished. Reset makes
        // its bytes available to the pool again.
        drop(local);
        constants.recycle();
        assert_eq!(constants.bytes(), 0);
        assert!(!constants.in_use());
    }
}
