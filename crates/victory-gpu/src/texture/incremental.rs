//! Submission-time texture updates for a resident, title-filled texture.
//! The direct queue sees immutable copies of changed subresources.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::Staging;
use crate::host::{Host, HostList};
use crate::resource::HostTexture;

#[derive(Clone)]
pub(crate) struct Pending {
    staging: Arc<Staging>,
    copy: Arc<HostTexture>,
}

pub(crate) struct Update {
    pub(crate) copy: Arc<HostTexture>,
    source: ID3D12Resource,
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}

pub(super) fn track_refresh(staging: &Staging) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_PARTIAL_TEXTURE_UPLOADS"))
        && staging.uploaded.load(Relaxed)
        && !staging.once.load(Relaxed)
        && !staging.on_demand
        && staging.first == 0
        && staging.level0 == 0
        && !staging.source_spans.is_empty()
        && staging.source_spans.iter().all(Option::is_some)
}

pub(super) fn eligible(staging: &Staging, copy: &HostTexture) -> bool {
    track_refresh(staging)
        && copy.flags() & 7 == 0
        && !copy.grown.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn queue(list: &HostList, staging: Arc<Staging>, copy: Arc<HostTexture>) {
    list.defer_texture(staging.clone());
    list.defer_texture_upload(Pending { staging, copy });
}

fn changed<'a>(
    staged: &'a [Option<blake3::Hash>],
    scheduled: &'a [Option<blake3::Hash>],
) -> impl Iterator<Item = usize> + 'a {
    staged.iter().enumerate().filter_map(|(index, version)| {
        let already = version.is_some() && scheduled.get(index) == Some(version);
        (!already).then_some(index)
    })
}

impl Pending {
    pub(crate) fn prepare(&self, host: &Host, list: &HostList) -> Option<Update> {
        use std::sync::atomic::Ordering::Relaxed;
        let staging = &self.staging;
        let mut last = staging.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.staged_versions.len() != staging.footprints.len()
            || last.staged_versions.iter().any(Option::is_none)
        {
            return None;
        }

        let mut bytes = 0u64;
        let mut parts = Vec::new();
        for index in changed(&last.staged_versions, &last.scheduled_versions) {
            let footprint = staging.footprints[index];
            let pitch = u64::from(footprint.Footprint.RowPitch);
            let rows = u64::from(staging.rows[index]);
            let depth = u64::from(footprint.Footprint.Depth);
            let len = (pitch * rows * depth).min(staging.bytes - footprint.Offset);
            let start = bytes.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
            bytes = start + len;
            let subresource = staging.first - staging.level0 + index as u32;
            parts.push((
                subresource,
                D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: start,
                    ..footprint
                },
                footprint.Offset,
                len,
            ));
        }
        if parts.is_empty() {
            return None;
        }
        let (source, base, data) = list.texture_upload(host, bytes)?;
        for (_, footprint, from, len) in &parts {
            // SAFETY: both mappings are live and distinct, and the ranges
            // were computed from checked D3D12 footprints and buffer sizes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    staging.data.add(*from as usize),
                    data.add(footprint.Offset as usize),
                    *len as usize,
                );
            }
        }
        // Prelude and consumer are recorded on the same queue under the
        // submission lock. The immutable source is held by the consumer.
        last.scheduled_versions = last.staged_versions.clone();
        drop(last);
        staging.note_held();
        staging.dirty.store(false, Relaxed);
        COPIES[0].fetch_add(parts.len() as u64, Relaxed);
        COPIES[1].fetch_add(bytes, Relaxed);
        Some(Update {
            copy: self.copy.clone(),
            source,
            parts: parts
                .into_iter()
                .map(|(index, mut layout, _, _)| {
                    layout.Offset += base;
                    (index, layout)
                })
                .collect(),
        })
    }
}

impl Update {
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) {
        record_parts(list, &self.copy.texture, &self.source, &self.parts);
    }
}

pub(crate) fn record_parts(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    source: &ID3D12Resource,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) {
    for &(index, footprint) in parts {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: borrowed COM references owned by this update.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: index,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        // SAFETY: the prelude transitioned the resource to COPY_DEST.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

pub(crate) static COPIES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(test)]
mod tests {
    #[test]
    fn only_unscheduled_versions_are_copied() {
        let a = Some(blake3::hash(b"before"));
        let b = Some(blake3::hash(b"after"));
        assert_eq!(
            super::changed(&[a, b, a, None], &[a, a, a, None]).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(super::changed(&[a, b], &[]).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(super::changed(&[b, a], &[b, a]).count(), 0);
    }
}
