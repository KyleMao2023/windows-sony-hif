//! Shared input transfer functions for the WIC and Photoshop static libraries.
use std::sync::OnceLock;

#[inline]
pub(super) fn hlg_inv_oetf(v: f32) -> f32 {
    const A: f32 = 0.17883277;
    const B: f32 = 1.0 - 4.0 * A;
    const C: f32 = 0.55991073;
    if v <= 0.5 {
        (v * v) / 3.0
    } else {
        (((v - C) / A).exp() + B) / 12.0
    }
}

#[inline]
fn pq_eotf_sdr_norm(v: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let vp = v.clamp(0.0, 1.0).powf(1.0 / M2);
    let num = (vp - C1).max(0.0);
    let den = (C2 - C3 * vp).max(1e-7);
    let y = (num / den).powf(1.0 / M1);
    y * (10000.0 / 203.0)
}

#[inline]
fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn signal_lut(tc: u16) -> &'static [f32] {
    static HLG: OnceLock<Vec<f32>> = OnceLock::new();
    static PQ: OnceLock<Vec<f32>> = OnceLock::new();
    static SDR: OnceLock<Vec<f32>> = OnceLock::new();
    // Keep the same division vs reciprocal multiplication as the original paths.
    match tc {
        18 => HLG.get_or_init(|| {
            (0..=65535)
                .map(|i| hlg_inv_oetf(i as f32 / 65535.0))
                .collect()
        }),
        16 => PQ.get_or_init(|| {
            (0..=65535)
                .map(|i| pq_eotf_sdr_norm(i as f32 * (1.0 / 65535.0)))
                .collect()
        }),
        _ => SDR.get_or_init(|| {
            (0..=65535)
                .map(|i| srgb_to_linear(i as f32 * (1.0 / 65535.0)))
                .collect()
        }),
    }
}

#[inline(always)]
pub(super) fn linear_rgb(
    lut: &[f32],
    tc: u16,
    rgb: &[u16],
    alpha: u16,
    premul: bool,
) -> (f32, f32, f32) {
    if premul && alpha != 0 && alpha != u16::MAX {
        // Unpremultiplication can land between table entries.
        const INV: f32 = 1.0 / 65535.0;
        let channel = |v: u16| {
            let x = (v as f32 * INV / (alpha as f32 * INV)).min(1.0);
            match tc {
                18 => hlg_inv_oetf(x),
                16 => pq_eotf_sdr_norm(x),
                _ => srgb_to_linear(x),
            }
        };
        (channel(rgb[0]), channel(rgb[1]), channel(rgb[2]))
    } else {
        (
            lut[rgb[0] as usize],
            lut[rgb[1] as usize],
            lut[rgb[2] as usize],
        )
    }
}

// Photos with no auxiliary alpha use RGB triples. Preserve the RGBA path
// (including premultiplication) for other HEIF producers.
pub(super) fn render_rows(
    img: &heic_decoder::DecodedImage,
    bpp: usize,
    out: &mut [u8],
    pixel: impl Fn(usize, usize, &[u16], u16, &mut [u8]) + Sync,
) -> heic_decoder::Result<()> {
    let mut render = |options: &heic_decoder::RgbOptions| {
        if img.alpha.is_some() {
            img.map_rgb16_rows::<4>(options, img.width * bpp, out, |y, src, dst| {
                for (x, (rgb, p)) in src.iter().zip(dst.chunks_exact_mut(bpp)).enumerate() {
                    pixel(x, y, rgb, rgb[3], p);
                }
            })
        } else {
            img.map_rgb16_rows::<3>(options, img.width * bpp, out, |y, src, dst| {
                for (x, (rgb, p)) in src.iter().zip(dst.chunks_exact_mut(bpp)).enumerate() {
                    pixel(x, y, rgb, u16::MAX, p);
                }
            })
        }
    };
    // Keep the historical BT.601 fallback for unsupported matrix codes.
    let mut options = heic_decoder::RgbOptions::default();
    match render(&options) {
        Err(heic_decoder::HeifError::Unsupported(_)) => {
            let mut color = img.color_info.unwrap_or_default();
            color.matrix_coefficients = 6;
            options.color = Some(color);
            render(&options)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tables_match_signal_math() {
        for (tc, func) in [
            (13, srgb_to_linear as fn(f32) -> f32),
            (16, pq_eotf_sdr_norm),
        ] {
            let table = signal_lut(tc);
            for (i, &v) in table.iter().enumerate() {
                assert_eq!(v, func(i as f32 * (1.0 / 65535.0)));
            }
            let (r, g, b) = linear_rgb(table, tc, &[0, 1024, 8192], 2048, true);
            assert_eq!((r, g, b), (func(0.0), func(0.5), func(1.0)));
        }
    }
}
