//! A bounded mailbox from the renderer to the swap-chain owner. Rendered
//! images stay alive until the display queue has finished copying them.

use super::*;
use std::sync::{Arc, Condvar};
use std::thread::JoinHandle;

const SETS: usize = 2;
const IMAGES: usize = 3;

struct Surfaces([ID3D12Resource; IMAGES]);
// SAFETY: D3D12 resources are free-threaded. A packet crosses queues in
// COMMON, with the render and display fences bracketing its use.
unsafe impl Send for Surfaces {}

struct Packet {
    surfaces: Surfaces,
    rendered: u64,
    generated: usize,
    period: Duration,
    queued: Instant,
}

#[derive(Default)]
struct Mailbox {
    free: Vec<Surfaces>,
    pending: Option<Packet>,
    dropped: u64,
    stopped: bool,
}

#[derive(Default)]
struct Shared {
    mailbox: Mutex<Mailbox>,
    changed: Condvar,
}

pub(in crate::host) struct Output {
    surfaces: Option<Surfaces>,
    shared: Arc<Shared>,
    pub(super) generated: usize,
    pub(super) period: Duration,
}

impl Output {
    pub(super) fn image(&self, index: usize) -> &ID3D12Resource {
        &self.surfaces.as_ref().expect("an output owns its set").0[index]
    }

    pub(in crate::host) fn native(&self) -> &ID3D12Resource {
        self.image(IMAGES - 1)
    }

    pub(in crate::host) fn publish(mut self, rendered: u64) {
        let packet = Packet {
            surfaces: self.surfaces.take().expect("an output owns its set"),
            rendered, generated: self.generated, period: self.period, queued: Instant::now(),
        };
        let mut box_ = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(older) = box_.pending.replace(packet) {
            box_.free.push(older.surfaces);
            box_.dropped += 1;
        }
        self.shared.changed.notify_one();
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(surfaces) = self.surfaces.take() {
            self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner()).free.push(surfaces);
        }
    }
}

pub(super) struct Display {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Display {
    pub(super) fn start(
        host: &Host, queue: &ID3D12CommandQueue, chain: &IDXGISwapChain3,
        size: [u32; 2], format: DXGI_FORMAT,
    ) -> windows::core::Result<Self> {
        let shared = Arc::new(Shared::default());
        {
            let mut box_ = shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
            for _ in 0..SETS {
                box_.free.push(Surfaces([
                    surface(&host.device, size, format)?, surface(&host.device, size, format)?,
                    surface(&host.device, size, format)?,
                ]));
            }
        }
        let worker = Worker::new(host, queue, chain, shared.clone())?;
        let worker = std::thread::Builder::new().name("victory paced present".into()).spawn(move || {
            if let Err(error) = worker.run() {
                tracing::warn!(%error, "paced present worker failed");
            }
        }).map_err(|_| windows::core::Error::empty())?;
        Ok(Self { shared, worker: Some(worker) })
    }

    pub(super) fn output(&self) -> Option<Output> {
        let mut box_ = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
        if box_.stopped {
            return None;
        }
        // There can be one active packet and one queued packet. An older
        // queued packet may be superseded. Its writes share the render queue
        // with this frame, and the display queue hasn't read either packet.
        let surfaces = box_.free.pop().or_else(|| {
            let older = box_.pending.take()?;
            box_.dropped += 1;
            Some(older.surfaces)
        })?;
        Some(Output { surfaces: Some(surfaces), shared: self.shared.clone(), generated: 0, period: Duration::ZERO })
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        {
            let mut box_ = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
            box_.stopped = true;
            self.shared.changed.notify_all();
        }
        if let Some(thread) = self.worker.take() {
            let _ = thread.join();
        }
    }
}

fn surface(device: &ID3D12Device, [width, height]: [u32; 2], format: DXGI_FORMAT) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width), Height: height, DepthOrArraySize: 1, MipLevels: 1,
        Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let mut resource = None;
    // SAFETY: the descriptions and output slot live through the call.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource)?;
    }
    resource.ok_or_else(windows::core::Error::empty)
}

struct Worker {
    shared: Arc<Shared>,
    chain: IDXGISwapChain3,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    render: ID3D12Fence,
    output: ID3D12Fence,
    signal: u64,
    previous_real: Option<Instant>,
    count_started: Instant,
    native: u64,
    generated: u64,
    skipped: u64,
    worst_late_us: u64,
    last_accepted: Option<Instant>,
    accepted_gaps_us: Vec<u64>,
}

// SAFETY: the swap chain and command allocator are used only on this thread
// while it is running. The render fence and the graphics objects are free-threaded.
unsafe impl Send for Worker {}

impl Worker {
    fn new(host: &Host, queue: &ID3D12CommandQueue, chain: &IDXGISwapChain3, shared: Arc<Shared>) -> windows::core::Result<Self> {
        // SAFETY: creating free-threaded objects on a live device.
        unsafe {
            let allocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            Ok(Self {
                shared, chain: chain.clone(), queue: queue.clone(), allocator, list, render: host.fence.clone(),
                output: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?, signal: 0,
                previous_real: None, count_started: Instant::now(), native: 0, generated: 0, skipped: 0, worst_late_us: 0, last_accepted: None, accepted_gaps_us: Vec::new(),
            })
        }
    }

    fn run(mut self) -> windows::core::Result<()> {
        loop {
            let packet = {
                let mailbox = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
                let mut mailbox = self.shared.changed.wait_while(mailbox, |m| !m.stopped && m.pending.is_none())
                    .unwrap_or_else(|error| error.into_inner());
                if mailbox.stopped {
                    return Ok(());
                }
                mailbox.pending.take().expect("a packet was queued")
            };
            // Wait only on the display thread. A newer pending packet is
            // allowed to replace another while the render fence is running.
            // SAFETY: live render fence; zero denotes a synchronous render.
            if packet.rendered != 0 {
                unsafe { self.render.SetEventOnCompletion(packet.rendered, HANDLE::default())? };
            }
            self.show(&packet)?;
            self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner()).free.push(packet.surfaces);
            self.report();
        }
    }

    fn wait_until(&self, deadline: Instant) -> bool {
        let mailbox = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
        let wait = deadline.saturating_duration_since(Instant::now());
        let (mailbox, _) = self.shared.changed.wait_timeout_while(mailbox, wait, |m| !m.stopped && Instant::now() < deadline)
            .unwrap_or_else(|error| error.into_inner());
        !mailbox.stopped
    }

    fn show(&mut self, packet: &Packet) -> windows::core::Result<()> {
        let now = Instant::now();
        let mut count = packet.generated;
        if packet.queued.elapsed() > packet.period && count != 0 {
            self.skipped += count as u64;
            count = 0;
        }
        let spacing = if count == 0 { Duration::ZERO } else { packet.period / (count as u32 + 1) };
        let first = self.previous_real.map_or(now, |at| now.max(at + spacing));
        let deadlines = deadlines(first, spacing, count);
        for (i, &due) in deadlines.iter().take(count + 1).enumerate() {
            if !self.wait_until(due) {
                return Ok(());
            }
            let late = due.elapsed();
            self.worst_late_us = self.worst_late_us.max(late.as_micros() as u64);
            let real = i == count;
            if !real && late > spacing / 2 {
                self.skipped += 1;
                continue;
            }
            let image = if real { IMAGES - 1 } else { i };
            if let Some(accepted) = self.flip(&packet.surfaces.0[image], real)? {
                if let Some(previous) = self.last_accepted.replace(accepted) {
                    self.accepted_gaps_us.push((accepted - previous).as_micros() as u64);
                }
                if real {
                    self.native += 1;
                    self.previous_real = Some(accepted);
                } else {
                    self.generated += 1;
                }
            } else if real {
                self.previous_real = None;
            } else {
                self.skipped += 1;
            }
        }
        Ok(())
    }

    fn flip(&mut self, source: &ID3D12Resource, real: bool) -> windows::core::Result<Option<Instant>> {
        let common = D3D12_RESOURCE_STATE_COMMON;
        let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let dst = D3D12_RESOURCE_STATE_COPY_DEST;
        // SAFETY: this worker owns the swap chain and waits for its fence
        // before resetting the allocator or releasing the copied packet.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            let back: ID3D12Resource = self.chain.GetBuffer(self.chain.GetCurrentBackBufferIndex())?;
            self.list.ResourceBarrier(&[transition(source, common, src), transition(&back, common, dst)]);
            self.list.CopyResource(&back, source);
            self.list.ResourceBarrier(&[transition(source, src, common), transition(&back, dst, common)]);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            let result = self.chain.Present(1, if real { DXGI_PRESENT(0) } else { DXGI_PRESENT_DO_NOT_WAIT });
            let accepted = (result.0 == 0).then(Instant::now);
            self.signal += 1;
            self.queue.Signal(&self.output, self.signal)?;
            self.output.SetEventOnCompletion(self.signal, HANDLE::default())?;
            Ok(accepted)
        }
    }

    fn report(&mut self) {
        let seconds = self.count_started.elapsed().as_secs_f64();
        if seconds >= 5.0 {
            let dropped = {
                let mut mailbox = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
                std::mem::take(&mut mailbox.dropped)
            };
            self.accepted_gaps_us.sort_unstable();
            let count = self.accepted_gaps_us.len();
            let accepted_gap_p95_us = count.checked_sub(1).map_or(0, |_| self.accepted_gaps_us[(count * 95).div_ceil(100) - 1]);
            tracing::info!(
                real_fps = self.native as f64 / seconds,
                generated_fps = self.generated as f64 / seconds,
                skipped = self.skipped, dropped, accepted_gap_p95_us, worst_late_us = self.worst_late_us,
                "experimental frame generation sample (DXGI accepted presents)"
            );
            self.count_started = Instant::now();
            self.native = 0;
            self.generated = 0;
            self.skipped = 0;
            self.worst_late_us = 0;
            self.accepted_gaps_us.clear();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut box_ = self.shared.mailbox.lock().unwrap_or_else(|error| error.into_inner());
        box_.stopped = true;
        self.shared.changed.notify_all();
    }
}

fn deadlines(first: Instant, spacing: Duration, count: usize) -> [Instant; IMAGES] {
    std::array::from_fn(|index| first + spacing * index.min(count) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_presents_can_span_more_than_twelve_refreshes() {
        let first = Instant::now();
        let at = deadlines(first, Duration::from_millis(36), 2);
        assert_eq!(at[1] - at[0], Duration::from_millis(36));
        assert_eq!(at[2] - at[0], Duration::from_millis(72));
    }
}
