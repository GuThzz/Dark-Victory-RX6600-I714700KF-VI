//! Experimental two-intermediate-frame presentation on the normal DXGI chain.

use super::*;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::core::s;

mod display;

use display::Display;

const SOURCE: &str = include_str!("multi.hlsl");
const SLOTS: usize = 4;
pub(super) const BUFFERS: u32 = 4;
/// The images a packet holds: one rendered and up to three interpolated, which
/// is what `4` asks for.
pub(super) const IMAGES: usize = 4;
const SRVS: u32 = 5;

/// How many images the run wants shown for every frame the title rendered.
/// `3` and `4` interpolate two or three of our own between the rendered pair;
/// anything else leaves the presentation to FidelityFX, which shows one.
fn multiplier() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = std::env::var("VICTORY_FRAMEGEN_MULTIPLIER").unwrap_or_default();
        match asked.as_str() {
            "3" => 3,
            "4" => 4,
            _ => 2,
        }
    })
}

/// The images of ours between two rendered frames: one fewer than the multiplier.
fn intermediates() -> usize {
    (multiplier().saturating_sub(1) as usize).min(IMAGES - 1)
}

pub(super) fn requested() -> bool {
    multiplier() >= 3
}

/// One refresh of the panel, in microseconds. Every present waits for one, and
/// the next present discards what is still queued (`FLIP_DISCARD`), so an image
/// the schedule gives less than a refresh to is a frame nobody ever sees.
fn retrace_us() -> u64 {
    static RETRACE: OnceLock<u64> = OnceLock::new();
    *RETRACE.get_or_init(|| 1_000_000 / u64::from(crate::dxgi::display_refresh().clamp(24, 480)))
}

/// How many of the wanted images fit between two rendered frames, and the
/// refresh of the panel each one waits for: `offset` is in whole refreshes from
/// the start of the packet, the rendered frame being the last of them.
///
/// Two images aimed at one refresh lose the earlier one to `FLIP_DISCARD`, and
/// images bunched at the start of the interval leave the panel holding the
/// rendered frame for the rest of it. Both look like a burst of quick images
/// and then a frame that will not move. So the interval is measured in whole
/// refreshes and those are handed out across all the images, which is what
/// `round(i * span / images)` does: the leftover refreshes fall between the
/// images instead of all after them.
pub(super) fn cadence(period: Duration, wanted: usize, retrace_us: u64) -> (usize, [u32; IMAGES]) {
    let retrace_us = retrace_us.max(1);
    let span = (period.as_micros() as u64 / retrace_us) as usize;
    let count = wanted.min(span.saturating_sub(1));
    if count == 0 {
        return (0, [0; IMAGES]);
    }
    let images = (count + 1) as u64;
    let mut offsets = [0; IMAGES];
    for (i, offset) in offsets.iter_mut().enumerate().take(count + 1) {
        *offset = ((2 * i as u64 * span as u64 + images) / (2 * images)) as u32;
    }
    (count, offsets)
}

/// Whether to read the title's motion vectors the other way around. FidelityFX
/// is told which convention the game uses; this interpolator was written for one
/// of them, and `VICTORY_FG_MV=1` asks for the other.
fn reversed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_MV").is_ok_and(|value| value == "1"))
}

/// How far around the vector's answer the interpolator hunts for the sample that
/// really matches, as a fraction of the motion itself (`VICTORY_FG_HUNT`, 0: only
/// where the vector says). Hunting is what takes the trail off a fast object.
fn hunt() -> f32 {
    static REACH: OnceLock<f32> = OnceLock::new();
    *REACH.get_or_init(|| {
        std::env::var("VICTORY_FG_HUNT").ok().and_then(|value| value.parse().ok()).unwrap_or(0.5)
    })
}

type Plane<'a> = (&'a ID3D12Resource, D3D12_RESOURCE_STATES, DXGI_FORMAT);

pub(super) struct Scene<'a> {
    pub(super) color: &'a ID3D12Resource,
    pub(super) state: D3D12_RESOURCE_STATES,
    pub(super) overlay: Option<Plane<'a>>,
}

struct Slot {
    list: HostList,
    heap: ID3D12DescriptorHeap,
    submitted: u64,
}

struct History {
    texture: ID3D12Resource,
    format: DXGI_FORMAT,
    size: [u32; 2],
    frame: Option<(u64, crate::framegen::FrameInputs)>,
}

pub(super) struct Interpolator {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    slots: Vec<Slot>,
    increment: usize,
    history: Option<History>,
    format: DXGI_FORMAT,
    display: Option<Display>,
    last: Option<Instant>,
    period: Option<Duration>,
}

// SAFETY: D3D12 objects are free-threaded. The presenter serializes access,
// and a slot's descriptors and list are reused after its submission lands.
unsafe impl Send for Interpolator {}

impl Interpolator {
    pub(super) fn new(host: &Host, format: DXGI_FORMAT) -> windows::core::Result<Self> {
        let (root, pipeline) = crate::compose::pipeline(host, format, SOURCE, s!("ps"))?;
        let slots = (0..SLOTS).map(|_| {
            let list = host.new_list()?;
            list.close();
            // SAFETY: allocating a dedicated shader-visible heap on a live device.
            let heap = unsafe { host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SRVS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })? };
            Ok(Slot { list, heap, submitted: 0 })
        }).collect::<windows::core::Result<Vec<_>>>()?;
        // SAFETY: querying a live device.
        let increment = unsafe { host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        tracing::info!(multiplier = multiplier(), "experimental interpolated frame generation presenter ready");
        Ok(Self {
            root, pipeline, slots, increment: increment as usize, history: None, format,
            display: None, last: None, period: None,
        })
    }

    pub(super) fn attach(
        &mut self, host: &Host, queue: &ID3D12CommandQueue, chain: &IDXGISwapChain3,
        size: [u32; 2], format: DXGI_FORMAT,
    ) -> windows::core::Result<()> {
        if self.format != format {
            *self = Self::new(host, format)?;
        }
        if self.display.is_none() {
            self.display = Some(Display::start(host, queue, chain, size, format)?);
            tracing::info!(?size, "experimental 3x presentation worker ready");
        }
        Ok(())
    }

    pub(super) fn detach(&mut self) {
        self.display = None;
        self.invalidate();
    }

    pub(super) fn output(&self) -> Option<display::Output> {
        self.display.as_ref()?.output()
    }

    pub(super) fn invalidate(&mut self) {
        if let Some(history) = &mut self.history {
            history.frame = None;
        }
        self.last = None;
        self.period = None;
    }

    /// Records the actual scene that the next frame will interpolate from.
    /// The graphics queue orders this write after both reads of the old image.
    pub(super) fn remember(
        &mut self,
        host: &Host,
        list: &HostList,
        scene: &Scene<'_>,
        frame: u64,
        input: Option<&crate::framegen::Inputs>,
    ) -> windows::core::Result<()> {
        let Some(input) = input else { self.invalidate(); return Ok(()) };
        // SAFETY: live presentation source.
        let mut desc = unsafe { scene.color.GetDesc() };
        if crate::compose::view(&desc).is_none() || desc.MipLevels != 1 {
            self.invalidate();
            return Ok(());
        }
        let size = [desc.Width as u32, desc.Height];
        if self.history.as_ref().is_none_or(|history| history.size != size || history.format != desc.Format) {
            desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut texture = None;
            // SAFETY: the previous colour has the same dimensions and copy format.
            unsafe {
                host.device.CreateCommittedResource(
                    &heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, None, &mut texture,
                )?;
            }
            let texture = texture.ok_or_else(windows::core::Error::empty)?;
            self.history = Some(History { texture, format: desc.Format, size, frame: None });
        }
        let history = self.history.as_mut().unwrap();
        let sample = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let dst = D3D12_RESOURCE_STATE_COPY_DEST;
        list.keep(&history.texture);
        // SAFETY: open graphics list and both textures are kept until execution.
        unsafe {
            if scene.state != src {
                list.list.ResourceBarrier(&[transition(scene.color, scene.state, src)]);
            }
            list.list.ResourceBarrier(&[transition(&history.texture, sample, dst)]);
            list.list.CopyResource(&history.texture, scene.color);
            list.list.ResourceBarrier(&[transition(&history.texture, dst, sample)]);
            if scene.state != src {
                list.list.ResourceBarrier(&[transition(scene.color, src, scene.state)]);
            }
        }
        history.frame = Some((frame, input.frame));
        Ok(())
    }

    /// Prepares up to two images on the render queue. Only the display
    /// worker waits for time and calls DXGI.
    pub(super) fn interpolate(
        &mut self,
        host: &Host,
        output: &mut display::Output,
        scene: &Scene<'_>,
        input: &crate::framegen::Inputs,
        frame: u64,
    ) {
        let now = Instant::now();
        let Some(elapsed) = self.last.replace(now).map(|at| at.elapsed()) else { return };
        if elapsed > Duration::from_millis(180) {
            self.period = None;
            return;
        }
        let period = self.period.map_or(elapsed, |previous| previous.mul_f64(0.75) + elapsed.mul_f64(0.25));
        self.period = Some(period);
        let Some(history) = &self.history else { return };
        let Some((last, previous)) = history.frame else { return };
        if input.frame.reset || frame != last + 1 || input.frame.flags != previous.flags
            || input.frame.render != previous.render || !crate::memory_budget::current().staging_can_grow()
        {
            return;
        }
        let Some((views, mut settings)) = views(scene, history, input, previous) else {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("interpolated frame generation: incompatible presentation input format or size"));
            return;
        };
        let finished = FINISHED.load(Ordering::Acquire);
        let free = self.slots.iter().filter(|slot| slot.submitted <= finished).count();
        // A frame that took the best part of a second to render is not worth
        // three guesses about what happened while it was coming.
        let wanted = intermediates().min(free);
        let wanted = if elapsed > Duration::from_millis(160) { wanted.min(1) } else { wanted };
        let (generated, offsets) = cadence(period, wanted, retrace_us());
        for (i, slot) in self.slots.iter_mut().filter(|slot| slot.submitted <= finished).take(generated).enumerate() {
            settings[8] = (i + 1) as f32 / (generated + 1) as f32;
            slot.record(host, &self.root, &self.pipeline, self.increment, scene, input, &views, &settings, output.image(i), history.size);
            slot.submitted = host.execute_own(&slot.list);
        }
        if generated > 0 {
            output.period = period;
            output.offsets = offsets;
            output.retrace = Duration::from_micros(retrace_us());
            output.generated = generated;
        }
    }
}

type View<'a> = (Option<&'a ID3D12Resource>, DXGI_FORMAT);

fn views<'a>(
    scene: &Scene<'a>,
    history: &'a History,
    input: &'a crate::framegen::Inputs,
    previous: crate::framegen::FrameInputs,
) -> Option<([View<'a>; SRVS as usize], [f32; 12])> {
    // SAFETY: live resources held by this present and by Inputs.
    let (color, motion, depth) = unsafe { (scene.color.GetDesc(), input.motion.texture.GetDesc(), input.depth.texture.GetDesc()) };
    if color.Format != history.format || color.Width != u64::from(history.size[0]) || color.Height != history.size[1] {
        return None;
    }
    let color = crate::compose::view(&color)?;
    let motion_format = match motion.Format.0 {
        15 | 16 => DXGI_FORMAT_R32G32_FLOAT,
        33 | 34 => DXGI_FORMAT_R16G16_FLOAT,
        35 | 37 => motion.Format,
        _ => return None,
    };
    let depth_format = match depth.Format.0 {
        19 | 21 => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        39 | 41 => DXGI_FORMAT_R32_FLOAT,
        44 | 46 => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        53 | 56 => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    };
    let render = input.frame.render;
    let motion_size = if input.frame.flags & 2 != 0 { history.size } else { render };
    let rect = |desc: &D3D12_RESOURCE_DESC, size: [u32; 2]| {
        (desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && desc.DepthOrArraySize == 1 && desc.SampleDesc.Count == 1
            && !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
            && size[0] > 0 && size[1] > 0 && u64::from(size[0]) <= desc.Width && size[1] <= desc.Height)
            .then(|| [size[0] as f32 / desc.Width as f32, size[1] as f32 / desc.Height as f32])
    };
    let motion_rect = rect(&motion, motion_size)?;
    let depth_rect = rect(&depth, render)?;
    let mut motion_scale = std::array::from_fn::<_, 2, _>(|i| input.frame.motion_scale[i] / motion_size[i] as f32);
    let mut jitter = if input.frame.flags & 4 != 0 {
        std::array::from_fn(|i| (previous.jitter[i] - input.frame.jitter[i]) / render[i] as f32)
    } else {
        [0.0; 2]
    };
    if reversed() {
        // Both terms make up one displacement, so both turn around with it.
        motion_scale.iter_mut().for_each(|scale| *scale = -*scale);
        jitter.iter_mut().for_each(|offset| *offset = -*offset);
    }
    if motion_scale.iter().chain(&jitter).any(|value| !value.is_finite()) {
        return None;
    }
    let ui = scene.overlay.map_or((None, DXGI_FORMAT_R8G8B8A8_UNORM), |(texture, _, format)| (Some(texture), format));
    Some(([
        (Some(&history.texture), color), (Some(scene.color), color),
        (Some(&input.motion.texture), motion_format), (Some(&input.depth.texture), depth_format), ui,
    ], [
        motion_scale[0], motion_scale[1], motion_rect[0], motion_rect[1],
        depth_rect[0], depth_rect[1], jitter[0], jitter[1],
        0.0, f32::from(scene.overlay.is_some()), f32::from(input.frame.flags & 8 != 0), hunt(),
    ]))
}

impl Slot {
    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        host: &Host,
        root: &ID3D12RootSignature,
        pipeline: &ID3D12PipelineState,
        increment: usize,
        scene: &Scene<'_>,
        input: &crate::framegen::Inputs,
        views: &[View<'_>; SRVS as usize],
        settings: &[f32; 12],
        back: &ID3D12Resource,
        [width, height]: [u32; 2],
    ) {
        self.list.reset();
        self.list.keep(back);
        let shader = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let present = D3D12_RESOURCE_STATE_PRESENT;
        self.list.settle(&input.depth, shader.0 as u32);
        self.list.settle(&input.motion, shader.0 as u32);
        let list = &self.list.list;
        let mut changes = Vec::with_capacity(2);
        if scene.state != shader {
            changes.push((scene.color, scene.state));
        }
        if let Some((over, state, _)) = scene.overlay && state != shader {
            changes.push((over, state));
        }
        // SAFETY: the private list and descriptor heap are available after
        // their previous fence. All sources are retained by this submission.
        unsafe {
            let cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
            for (i, &(source, format)) in views.iter().enumerate() {
                if let Some(texture) = source {
                    self.list.keep(texture);
                }
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                host.device.CreateShaderResourceView(source, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * increment });
            }
            let mut pre = changes.iter().map(|&(texture, state)| transition(texture, state, shader)).collect::<Vec<_>>();
            pre.push(transition(back, present, target));
            list.ResourceBarrier(&pre);
            list.OMSetRenderTargets(1, Some(&host.rtv(Some(back), None)), false, None);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetGraphicsRootSignature(root);
            list.SetGraphicsRootDescriptorTable(0, self.heap.GetGPUDescriptorHandleForHeapStart());
            list.SetGraphicsRoot32BitConstants(1, settings.len() as u32, settings.as_ptr().cast(), 0);
            list.SetPipelineState(pipeline);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }]);
            list.DrawInstanced(3, 1, 0, 0);
            let mut post = changes.iter().map(|&(texture, state)| transition(texture, shader, state)).collect::<Vec<_>>();
            post.push(transition(back, target, present));
            list.ResourceBarrier(&post);
        }
        self.list.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_image_needs_a_refresh_of_its_own() {
        let sixty = 16_666;
        // A tenth of a second between rendered frames is six refreshes, and a
        // 4x run takes four images: they go at 0, 2, 3 and 5 of them, so each
        // one is held for a refresh and none is dropped by the next present.
        assert_eq!(cadence(Duration::from_millis(100), 3, sixty).1, [0, 2, 3, 5]);
        assert_eq!(cadence(Duration::from_millis(100), 3, sixty).0, 3);
        // Forty milliseconds fits one image at 60 Hz: two would need three
        // refreshes and the interval has two, so the second image would be
        // shown at the same time as the rendered frame and dropped.
        let (count, at) = cadence(Duration::from_millis(40), 3, sixty);
        assert_eq!(count, 1);
        assert_eq!(&at[..2], &[0, 1]);
        // Frames faster than the panel are the panel's own business.
        assert_eq!(cadence(Duration::from_millis(8), 3, sixty).0, 0);
    }

    #[test]
    fn the_interval_is_spread_over_the_images_instead_of_bunched() {
        // 85 ms between rendered frames is five refreshes, and a 3x run takes
        // three images plus the rendered one: 0, 2 and 3 refreshes, leaving two
        // for the next packet. Bunched at 0 and 1 the rendered frame would sit
        // alone for the last three refreshes, which is the hold people see.
        let (count, at) = cadence(Duration::from_millis(85), 2, 16_666);
        assert_eq!(count, 2);
        assert_eq!(&at[..3], &[0, 2, 3]);
        // Never two images in the same refresh, however the interval falls out.
        for ms in 17..400 {
            let (count, at) = cadence(Duration::from_millis(ms), 3, 16_666);
            assert!(at[..count + 1].windows(2).all(|pair| pair[1] > pair[0]), "{ms} ms: {at:?}");
        }
        // A 200 Hz panel has a refresh for everything the multiplier asks for.
        assert_eq!(cadence(Duration::from_millis(80), 3, 5_000).1, [0, 4, 8, 12]);
    }

    #[test]
    fn the_packet_only_holds_as_many_images_as_it_counts() {
        // `image(i)` is a surface of the packet, and the rendered frame is the
        // last of them: four images is the most a 4x run can ask for.
        assert_eq!(IMAGES, 4);
        assert!(intermediates() < IMAGES);
    }

    #[test]
    fn compiles_interpolator_on_d3d12() {
        if let Some(host) = super::super::host() {
            Interpolator::new(host, DXGI_FORMAT_R8G8B8A8_UNORM).expect("interpolation pipeline");
        }
    }
}
