//! The title's own render scale, retargeted in the image before it is mapped.
//!
//! The blur the Full HD profile shows is not the upscaler's fault: it is the
//! input. The engine multiplies one private `f32` by the picture it aims at and
//! sizes colour, depth, motion vectors and the temporal jitter from that product,
//! so `1280x720 in, 1920x1080 out` is one constant (2/3) all the way down. The
//! only place a resolution can be raised honestly is that constant: telling the
//! upscaler a bigger input size without moving the engine's own product would
//! leave colour, depth and vectors the old size and the jitter out of step with
//! all of them.
//!
//! The constant lives in `.rdata`, which the loader maps read-only, so it is not
//! written. What is rewritten is the instruction that reads it:
//! `c5 fa 10 05 disp32` (`vmovss xmm0, [rip+disp32]`) is eight bytes, and its
//! displacement is aimed at a slot of alignment padding in `.text` that the build
//! leaves as `0xcc` bytes. Point the load at the slot, put the wanted scale in the
//! slot, and every size derived from it follows: colour, depth, vectors, jitter,
//! and the `max_render` the title then hands to FidelityFX itself.
//!
//! The private literal follows the RX 580 title profile and Belobug's resolution
//! patch (GPL-3.0-or-later).

use anyhow::{Context, Result, bail, ensure};
use victory_loader::PreparedImage;

/// The one build these addresses were read out of.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// `vmovss xmm0, [rip+…]`: the load of the scale, and the eight bytes of it.
const SERIES_S_LOAD: u32 = 0x028e_f6b2;
const SERIES_X_LOADS: [(u32, [u8; 8]); 2] = [
    (
        0x028e_f6a8,
        [0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03],
    ),
    (SERIES_S_LOAD, STOCK_LOAD),
];
const SCALE_SLOT: u32 = 0x028e_f6e4;
const STOCK_LOAD: [u8; 8] = [0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03];
/// Where the stock displacement lands: the `f32` the title really uses.
const SERIES_S_CONST: u32 = 0x0615_d95c;
/// Series S renders two thirds of the picture it is aimed at: 1920x1080 gives
/// the 1280x720 the upscaler is then asked to stretch.
const STOCK_SCALE: f32 = 2.0 / 3.0;
/// The picture the scale multiplies, for the profile this run aims at.
const OUTPUT: [u32; 2] = [1920, 1080];

/// `VICTORY_FSR_SCALE`: `native`, `1600x900`, a bare ratio, or the donor's
/// `ultra-performance`. Returns the scale written, or `None` when the title is
/// left exactly as shipped.
///
/// The caller must cache the patched image under a directory of its own: the
/// file `load` writes is named after the hash of the *original* bytes, so the
/// stock and the scaled image would be the same file name holding two
/// different programs.
pub(super) fn apply(image: &mut PreparedImage, console: crate::Console) -> Result<Option<f32>> {
    let Ok(value) = std::env::var("VICTORY_FSR_SCALE").or_else(|_| std::env::var("VICTORY_FSR"))
    else {
        return Ok(None);
    };
    let mode = value.trim().to_ascii_lowercase();
    if matches!(mode.as_str(), "" | "auto" | "off" | "stock") {
        return Ok(None);
    }
    let scale = parse_scale(&mode).with_context(|| format!("VICTORY_FSR_SCALE={value}"))?;
    if (scale - STOCK_SCALE).abs() < f32::EPSILON {
        return Ok(None);
    }
    ensure!(
        image.original_hash.to_hex().as_str() == BUILD,
        "no render-scale profile for this title build: the addresses are only \
         known for {BUILD}, and this image is {}",
        image.original_hash.to_hex()
    );
    let (loads, profile) = match console {
        // Both branches of the console test are rewritten for Series X, because
        // which one the title takes is its own business.
        crate::Console::SeriesX => (SERIES_X_LOADS.to_vec(), "Series X"),
        crate::Console::SeriesS => (vec![(SERIES_S_LOAD, STOCK_LOAD)], "Series S"),
    };
    let file_offset = |rva| {
        image
            .info
            .rva_to_file_offset(rva)
            .map(|offset| offset as usize)
            .with_context(|| format!("render-scale address {rva:#x} is not in the file"))
    };
    let at = loads
        .iter()
        .map(|&(rva, _)| file_offset(rva))
        .collect::<Result<Vec<_>>>()?;
    let slot = file_offset(SCALE_SLOT)?;
    if let Ok(constant) = file_offset(SERIES_S_CONST) {
        // The guard the profile was read against: the title's own 2/3.
        let found = image
            .bytes
            .get(constant..constant + 4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()));
        ensure!(
            found == Some(STOCK_SCALE),
            "the title's scale constant is {found:?}, not {STOCK_SCALE}: \
             this profile patches the wrong bytes"
        );
    }
    let wanted = apply_scale(&mut image.bytes, &at, &loads, SCALE_SLOT, slot, scale)?;
    let render = [
        (OUTPUT[0] as f32 * scale).round() as u32,
        (OUTPUT[1] as f32 * scale).round() as u32,
    ];
    println!(
        "fsr            render scale {scale:.6} applied ({profile}): {}x{} of the engine's own \
         picture, into {}x{}; {} of the title's scale loads retargeted",
        render[0],
        render[1],
        OUTPUT[0],
        OUTPUT[1],
        wanted
    );
    Ok(Some(scale))
}

/// The ratio the engine should multiply the target picture by.
fn parse_scale(mode: &str) -> Result<f32> {
    let named = match mode {
        "native" | "1:1" | "off-upscale" => 1.0,
        "ultra-performance" | "ultra_performance" | "ultra" => 1.0 / 3.0,
        "quality" | "1280x720" => STOCK_SCALE,
        "balanced" | "1440x810" => 0.75,
        "performance" | "1600x900" => 900.0 / 1080.0,
        "1920x1080" => 1.0,
        "960x540" => 0.5,
        other => {
            // A bare ratio, and `WxH` for anything the names do not cover.
            if let Some((w, h)) = other.split_once('x')
                && let (Ok(w), Ok(h)) = (w.trim().parse::<f64>(), h.trim().parse::<f64>())
            {
                let ratio = h / OUTPUT[1] as f64;
                ensure!(
                    (w / OUTPUT[0] as f64 - ratio).abs() < 0.01,
                    "{other} is not 16:9, which is what one scale can produce here"
                );
                ratio as f32
            } else {
                other
                    .parse::<f32>()
                    .with_context(|| format!("expected native, WxH or a ratio, got {other}"))?
            }
        }
    };
    ensure!(
        named.is_finite() && named > 0.02 && named <= 1.0,
        "scale {named}: this patch moves the engine's own product, which is at \
         most the picture it aims at (1.0)",
    );
    Ok(named)
}

/// Retargets every load of the constant at the slot holding `scale`. Refuses
/// to touch the image unless each load is still the byte pattern the profile
/// names and the slot is still padding. Returns how many were retargeted.
fn apply_scale(
    image: &mut [u8],
    at: &[usize],
    loads: &[(u32, [u8; 8])],
    slot_rva: u32,
    slot: usize,
    scale: f32,
) -> Result<usize> {
    ensure!(!loads.is_empty(), "the render-scale profile names no load");
    ensure!(
        image.get(slot..slot + 4) == Some(&[0xcc; 4]),
        "the render-scale profile does not match the title's literal slot"
    );
    for (&offset, &(_, stock)) in at.iter().zip(loads) {
        ensure!(
            image.get(offset..offset + 8) == Some(&stock),
            "the render-scale profile does not match the title's scale instruction"
        );
    }
    for (&offset, &(rva, _)) in at.iter().zip(loads) {
        let displacement = slot_rva as i64 - (rva as i64 + 8);
        let Ok(displacement) = i32::try_from(displacement) else {
            bail!("render-scale slot is out of reach of {rva:#x}");
        };
        image[offset + 4..offset + 8].copy_from_slice(&displacement.to_le_bytes());
    }
    image[slot..slot + 4].copy_from_slice(&scale.to_le_bytes());
    Ok(loads.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A patch that would break a build it was not read from is refused, and
    /// the bytes it refused to change are exactly what they were.
    #[test]
    fn a_mismatch_refuses_and_writes_nothing() {
        let mut image = [0x90; 64];
        image[..8].copy_from_slice(&STOCK_LOAD);
        image[50..54].fill(0xcc);
        let original = image;
        // The slot is no longer padding, and a load the profile did not read:
        // both refuse before any byte moves.
        assert!(apply_scale(&mut image, &[0], &[(0, STOCK_LOAD)], 50, 51, 0.8333).is_err());
        assert!(apply_scale(&mut image, &[16], &[(16, STOCK_LOAD)], 50, 50, 0.8333).is_err());
        assert_eq!(image, original);
        assert_eq!(
            apply_scale(&mut image, &[0], &[(0, STOCK_LOAD)], 50, 50, 0.8333).unwrap(),
            1
        );
        assert_eq!(&image[..4], &original[..4]);
        assert_eq!(&image[8..50], &original[8..50]);
        assert_eq!(i32::from_le_bytes(image[4..8].try_into().unwrap()), 42);
        assert_eq!(f32::from_le_bytes(image[50..54].try_into().unwrap()), 0.8333);
    }

    /// Both branches of the Series X test are rewritten: leaving one stock would
    /// make the picture's size depend on which branch the title walks.
    #[test]
    fn every_named_load_points_at_the_one_scale() {
        let mut image = [0x90; 64];
        let loads = [
            (0usize, SERIES_X_LOADS[0].0, SERIES_X_LOADS[0].1),
            (16, SERIES_X_LOADS[1].0, SERIES_X_LOADS[1].1),
        ];
        for &(at, _, stock) in &loads {
            image[at..at + 8].copy_from_slice(&stock);
        }
        image[50..54].fill(0xcc);
        let at: Vec<usize> = loads.iter().map(|&(at, _, _)| at).collect();
        let named: Vec<(u32, [u8; 8])> = loads.iter().map(|&(_, rva, stock)| (rva, stock)).collect();
        assert_eq!(apply_scale(&mut image, &at, &named, SCALE_SLOT, 50, 1.0).unwrap(), 2);
        for &(at, rva, _) in &loads {
            assert_eq!(
                i32::from_le_bytes(image[at + 4..at + 8].try_into().unwrap()),
                SCALE_SLOT as i32 - (rva as i32 + 8)
            );
        }
        assert_eq!(f32::from_le_bytes(image[50..54].try_into().unwrap()), 1.0);
    }

    #[test]
    fn the_names_are_the_sizes_the_profile_aims_at() {
        assert_eq!(parse_scale("native").unwrap(), 1.0);
        assert_eq!(parse_scale("quality").unwrap(), STOCK_SCALE);
        assert_eq!(parse_scale("1600x900").unwrap(), 900.0 / 1080.0);
        assert_eq!(parse_scale("1280x720").unwrap(), STOCK_SCALE);
        assert_eq!(parse_scale("0.75").unwrap(), 0.75);
        assert_eq!(parse_scale("ultra-performance").unwrap(), 1.0 / 3.0);
        // The scale is the engine's own product: it cannot exceed the picture.
        assert!(parse_scale("1.5").is_err());
        assert!(parse_scale("0").is_err());
        assert!(parse_scale("1920x1440").is_err(), "not 16:9");
        assert!(parse_scale("banana").is_err());
    }
}
