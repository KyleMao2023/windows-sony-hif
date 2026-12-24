use heic_decoder::{ChromaUpsampling, ColorInfo, DecodedImage, RgbOptions, Thumbnails};
use std::ffi::c_void;
use std::ptr;
use std::slice;
use std::sync::OnceLock;

#[path = "../../../shared/buffer.rs"]
mod buffer;
#[path = "../../../shared/transfer.rs"]
mod transfer;
use buffer::{alloc_c_buf, free_c_buf};
#[cfg(test)]
use transfer::hlg_inv_oetf;
use transfer::{linear_rgb, render_rows, signal_lut};

#[repr(C)]
pub struct HeifWicDecoded {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub bits_per_channel: u32,
    pub bgra_ptr: *mut u8,
    pub bgra_len: usize,
    pub icc_ptr: *mut u8,
    pub icc_len: usize,
}

#[repr(C)]
pub struct HeifWicProbed {
    pub width: u32,
    pub height: u32,
    pub bits_per_channel: u32,
    pub icc_ptr: *mut u8,
    pub icc_len: usize,
    pub previews: *mut c_void,
}

#[inline]
fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

// Neutral desktop ITU-R BT.2100 / BT.2408 HLG viewing parameters:
// gamma=1.05 (ambient desktop display without artificial vivid boost),
// diffuse white (HLG 0.75, E=0.26496256) maps to 1.00 linear SDR white,
// target-gamut linear luminance Y drives a C1 rational shoulder above 0.30,
// followed by constant-hue gamut projection toward neutral anchor (0.70 * y_out)
// to prevent complementary-color cutout halos while preserving saturated sky/sunset hues.
const HLG_OOTF_GAMMA: f32 = 1.05;
const HLG_WHITE_TARGET: f32 = 1.00;
const HLG_DIFFUSE_WHITE_LINEAR: f32 = 0.26496256;
const BT2100_SHOULDER_KNEE: f32 = 0.30;
const BT2100_SHOULDER_HEAD: f32 = 1.0 - BT2100_SHOULDER_KNEE;
const BT2100_GAMUT_ANCHOR: f32 = 0.70;

fn hlg_ootf_gain_lut() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| {
        let hdr_scale = HLG_WHITE_TARGET / HLG_DIFFUSE_WHITE_LINEAR.powf(HLG_OOTF_GAMMA);
        let gamma_m1 = HLG_OOTF_GAMMA - 1.0;
        (0..=65535u32)
            .map(|i| {
                let s = i as f32 / 65535.0;
                let y = s * s;
                if y > 0.0 {
                    y.powf(gamma_m1) * hdr_scale
                } else {
                    0.0
                }
            })
            .collect()
    })
}

pub const HEIF_TONEMAP_BT2100: u32 = 0;
pub const HEIF_TONEMAP_REINHARD: u32 = HEIF_TONEMAP_BT2100;
pub const HEIF_TONEMAP_ACES_FILMIC: u32 = 1;

pub const HEIF_GAMUT_DISPLAY_P3: u32 = 0;
pub const HEIF_GAMUT_SRGB: u32 = 1;

const BT2020_TO_DISPLAY_P3: [[f32; 3]; 3] = [
    [1.3435783, -0.2821797, -0.0613986],
    [-0.0652975, 1.0757879, -0.0104905],
    [0.0028218, -0.0195985, 1.0167767],
];

// ITU-R BT.2087 linear BT.2020 (D65) -> Rec.709 / sRGB (D65)
const BT2020_TO_SRGB: [[f32; 3]; 3] = [
    [1.6604910, -0.5876411, -0.0728499],
    [-0.1245505, 1.1328999, -0.0083494],
    [-0.0181508, -0.1005789, 1.1187297],
];

// Linear Display P3 (D65) -> Rec.709 / sRGB (D65)
const DISPLAY_P3_TO_SRGB: [[f32; 3]; 3] = [
    [1.2249401, -0.2249401, 0.0000000],
    [-0.0420569, 1.0420569, 0.0000000],
    [-0.0196376, -0.0786361, 1.0982737],
];

// Stephen Hill / BakingLab ACES Fitted matrices (linear sRGB/Rec.709 <-> AP1-like working space)
const ACES_INPUT_MAT: [[f32; 3]; 3] = [
    [0.59719, 0.35458, 0.04823],
    [0.07600, 0.90834, 0.01566],
    [0.02840, 0.13383, 0.83777],
];

const ACES_OUTPUT_MAT: [[f32; 3]; 3] = [
    [1.60475, -0.53108, -0.07367],
    [-0.10208, 1.10813, -0.00605],
    [-0.00327, -0.07276, 1.07602],
];

// Linear Rec.709 / sRGB (D65) -> Display P3 (D65)
const SRGB_TO_DISPLAY_P3: [[f32; 3]; 3] = [
    [0.8224621, 0.1775380, 0.0000000],
    [0.0331942, 0.9668058, 0.0000000],
    [0.0170826, 0.0723974, 0.9105199],
];

// Zero-mean 4x4 Bayer ordered dithering offsets in [-15/32, +15/32] LSB.
const BAYER_4X4: [[f32; 4]; 4] = [
    [-15.0 / 32.0, 1.0 / 32.0, -11.0 / 32.0, 5.0 / 32.0],
    [9.0 / 32.0, -7.0 / 32.0, 13.0 / 32.0, -3.0 / 32.0],
    [-9.0 / 32.0, 7.0 / 32.0, -13.0 / 32.0, 3.0 / 32.0],
    [15.0 / 32.0, -1.0 / 32.0, 11.0 / 32.0, -5.0 / 32.0],
];

fn srgb_sqrt_lut_255() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| {
        const N: usize = 8192;
        (0..=N)
            .map(|i| {
                let s = i as f32 / N as f32;
                let lin = s * s;
                linear_to_srgb(lin) * 255.0
            })
            .collect()
    })
}

#[inline(always)]
fn linear_to_srgb_f255_fast(lut: &[f32], v: f32) -> f32 {
    let s = v.clamp(0.0, 1.0).sqrt();
    let fidx = s * 8192.0;
    let idx = (fidx as usize).min(8191);
    let frac = fidx - idx as f32;
    lut[idx] + (lut[idx + 1] - lut[idx]) * frac
}

#[inline(always)]
fn dither_to_u8(val_255: f32, dither: f32) -> u8 {
    // Round half up after the f32 dither, then saturate. f64 avoids rounding
    // the f32 predecessor of 0.5 up to 1 when adding the bias.
    (f64::from(val_255 + dither) + 0.5) as u8
}

// With no transfer/gamut change, v * 255/65535 = v/257. The Bayer
// numerator is odd, so no sample is exactly on a half-integer boundary.
#[inline(always)]
fn dither_signal(v: u16, bias: u32) -> u8 {
    ((u32::from(v) * 32 + bias) / (257 * 32)) as u8
}

#[inline(always)]
fn apply_mat3(m: &[[f32; 3]; 3], r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    (
        m[0][0] * r + m[0][1] * g + m[0][2] * b,
        m[1][0] * r + m[1][1] * g + m[1][2] * b,
        m[2][0] * r + m[2][1] * g + m[2][2] * b,
    )
}

#[inline(always)]
fn convert_primaries_to_srgb_unclamped(cp: u16, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    match cp {
        9 => apply_mat3(&BT2020_TO_SRGB, r, g, b),
        12 => apply_mat3(&DISPLAY_P3_TO_SRGB, r, g, b),
        _ => (r, g, b),
    }
}

#[inline(always)]
fn convert_primaries_unclamped(cp: u16, target_gamut: u32, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    if target_gamut == HEIF_GAMUT_SRGB {
        convert_primaries_to_srgb_unclamped(cp, r, g, b)
    } else if cp == 9 {
        apply_mat3(&BT2020_TO_DISPLAY_P3, r, g, b)
    } else {
        (r, g, b)
    }
}

#[inline(always)]
fn convert_primaries_linear(cp: u16, target_gamut: u32, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (or, og, ob) = convert_primaries_unclamped(cp, target_gamut, r, g, b);
    (or.clamp(0.0, 1.0), og.clamp(0.0, 1.0), ob.clamp(0.0, 1.0))
}

// Luminance-driven C1 rational shoulder above BT2100_SHOULDER_KNEE (0.30) +
// constant-hue gamut projection toward neutral anchor (0.70 * y_out).
// Avoids both max(R,G,B) complementary-color border halos and per-channel hue shifts.
#[inline(always)]
fn bt2100_shoulder_compress(r: f32, g: f32, b: f32, target_gamut: u32) -> (f32, f32, f32) {
    let (wr, wg, wb) = if target_gamut == HEIF_GAMUT_SRGB {
        (0.2126390_f32, 0.7151687_f32, 0.0721923_f32)
    } else {
        (0.2289746_f32, 0.6917385_f32, 0.0792869_f32)
    };
    let y = (wr * r + wg * g + wb * b).max(0.0);
    if y <= 1e-7 {
        return (0.0, 0.0, 0.0);
    }
    let y_out = if y <= BT2100_SHOULDER_KNEE {
        y
    } else {
        let d = y - BT2100_SHOULDER_KNEE;
        BT2100_SHOULDER_KNEE + BT2100_SHOULDER_HEAD * d / (d + BT2100_SHOULDER_HEAD)
    };
    let s = y_out / y;
    let cr = r * s;
    let cg = g * s;
    let cb = b * s;

    let a = (y_out * BT2100_GAMUT_ANCHOR).clamp(0.0, 1.0);
    let mut frac = 1.0_f32;
    let max_c = cr.max(cg).max(cb);
    if max_c > 1.0 && max_c > a {
        frac = frac.min((1.0 - a) / (max_c - a));
    }
    let min_c = cr.min(cg).min(cb);
    if min_c < 0.0 && a > min_c {
        frac = frac.min(a / (a - min_c));
    }
    frac = frac.clamp(0.0, 1.0);
    (
        (a + frac * (cr - a)).clamp(0.0, 1.0),
        (a + frac * (cg - a)).clamp(0.0, 1.0),
        (a + frac * (cb - a)).clamp(0.0, 1.0),
    )
}

#[inline(always)]
fn bt2100_hlg_tone_map(
    ootf_lut: &[f32],
    cp: u16,
    target_gamut: u32,
    yr: f32,
    yg: f32,
    yb: f32,
    sr: f32,
    sg: f32,
    sb: f32,
) -> (f32, f32, f32) {
    let y_lum = (yr * sr + yg * sg + yb * sb).clamp(0.0, 1.0);
    let ootf = ootf_lut[(y_lum.sqrt() * 65535.0 + 0.5) as usize];
    let (pr, pg, pb) = convert_primaries_unclamped(cp, target_gamut, sr, sg, sb);
    bt2100_shoulder_compress(pr * ootf, pg * ootf, pb * ootf, target_gamut)
}

#[inline(always)]
fn rrt_and_odt_fit(v: f32) -> f32 {
    let v = v.max(0.0);
    let a = v * (v + 0.0245786) - 0.000090537;
    let b = v * (0.983729 * v + 0.4329510) + 0.238081;
    a / b
}

#[inline(always)]
fn aces_filmic_tone_map(cp: u16, target_gamut: u32, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    // Convert source wide gamut directly to AP1 without intermediate gamut clipping
    let (r709, g709, b709) = convert_primaries_to_srgb_unclamped(cp, r, g, b);
    let (ar, ag, ab) = apply_mat3(&ACES_INPUT_MAT, r709, g709, b709);
    let tr = rrt_and_odt_fit(ar);
    let tg = rrt_and_odt_fit(ag);
    let tb = rrt_and_odt_fit(ab);
    let (sr, sg, sb) = apply_mat3(&ACES_OUTPUT_MAT, tr, tg, tb);
    if target_gamut == HEIF_GAMUT_DISPLAY_P3 {
        let (pr, pg, pb) = apply_mat3(&SRGB_TO_DISPLAY_P3, sr.max(0.0), sg.max(0.0), sb.max(0.0));
        (pr.clamp(0.0, 1.0), pg.clamp(0.0, 1.0), pb.clamp(0.0, 1.0))
    } else {
        (sr.clamp(0.0, 1.0), sg.clamp(0.0, 1.0), sb.clamp(0.0, 1.0))
    }
}

// Build a standard ICC v4.0 RGB matrix+TRC profile (D50 PCS, Bradford D65->D50, mluc, sRGB para).
fn build_icc_v4(desc: &str, r_xyz: [i32; 3], g_xyz: [i32; 3], b_xyz: [i32; 3]) -> Vec<u8> {
    fn push_be32(buf: &mut Vec<u8>, v: u32) {
        buf.extend_from_slice(&v.to_be_bytes());
    }
    fn push_be32_i(buf: &mut Vec<u8>, v: i32) {
        buf.extend_from_slice(&v.to_be_bytes());
    }
    fn push_be16(buf: &mut Vec<u8>, v: u16) {
        buf.extend_from_slice(&v.to_be_bytes());
    }
    fn pad4(buf: &mut Vec<u8>) {
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }
    fn make_xyz_tag(xyz: [i32; 3]) -> Vec<u8> {
        let mut b = Vec::with_capacity(20);
        b.extend_from_slice(b"XYZ ");
        push_be32(&mut b, 0);
        push_be32_i(&mut b, xyz[0]);
        push_be32_i(&mut b, xyz[1]);
        push_be32_i(&mut b, xyz[2]);
        b
    }
    fn make_chad_tag() -> Vec<u8> {
        // Bradford D65 -> D50 chromatic adaptation matrix in s15Fixed16
        const CHAD: [i32; 9] = [
            0x00010c42, 0x000005de, -0x00000cdb, // 1.04788, 0.02292, -0.05022
            0x00000793, 0x0000fd90, -0x0000045f, // 0.02959, 0.99048, -0.01707
            -0x0000025e, 0x000003dc, 0x0000c06e, // -0.00925, 0.01508, 0.75168
        ];
        let mut b = Vec::with_capacity(44);
        b.extend_from_slice(b"sf32");
        push_be32(&mut b, 0);
        for v in CHAD {
            push_be32_i(&mut b, v);
        }
        b
    }
    fn make_srgb_para_tag() -> Vec<u8> {
        // ICC v4 parametricCurveType functionType 3 (IEC 61966-2.1 sRGB TRC):
        // Y = (a*X + b)^g for X >= d, else c*X
        let mut b = Vec::with_capacity(32);
        b.extend_from_slice(b"para");
        push_be32(&mut b, 0); // reserved
        push_be16(&mut b, 3); // functionType = 3
        push_be16(&mut b, 0); // reserved
        push_be32_i(&mut b, 0x00026666); // g = 2.4
        push_be32_i(&mut b, 0x0000f2a7); // a = 1 / 1.055 (0.94786)
        push_be32_i(&mut b, 0x00000d59); // b = 0.055 / 1.055 (0.05214), a + b = 1.0
        push_be32_i(&mut b, 0x000013d0); // c = 1 / 12.92 (0.07739)
        push_be32_i(&mut b, 0x00000a5b); // d = 0.04045
        b
    }
    fn make_desc_tag(s: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"desc");
        push_be32(&mut b, 0);
        let ascii_len = (s.len() + 1) as u32;
        push_be32(&mut b, ascii_len);
        b.extend_from_slice(s.as_bytes());
        b.push(0);
        // Unicode language(4) + count(4) + scriptCode(2) + macCount(1) + macName(67)
        b.resize(b.len() + 78, 0);
        pad4(&mut b);
        b
    }
    fn make_text_tag(s: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"text");
        push_be32(&mut b, 0);
        b.extend_from_slice(s.as_bytes());
        b.push(0);
        pad4(&mut b);
        b
    }

    const D50_ICC: [i32; 3] = [0x0000f6d6, 0x00010000, 0x0000d32d];
    let para = make_srgb_para_tag();
    let tag_defs: [(&[u8; 4], Vec<u8>); 7] = [
        (b"desc", make_desc_tag(desc)),
        (b"cprt", make_text_tag("Public Domain")),
        (b"wtpt", make_xyz_tag(D50_ICC)),
        (b"chad", make_chad_tag()),
        (b"rXYZ", make_xyz_tag(r_xyz)),
        (b"gXYZ", make_xyz_tag(g_xyz)),
        (b"bXYZ", make_xyz_tag(b_xyz)),
    ];

    let tag_count: u32 = 10; // 7 above + rTRC/gTRC/bTRC sharing `para`
    let mut cur_off = 128u32 + 4 + tag_count * 12;
    let mut entries: Vec<([u8; 4], u32, u32)> = Vec::with_capacity(10);
    let mut blobs = Vec::new();

    for (sig, blob) in tag_defs {
        let sz = blob.len() as u32;
        entries.push((*sig, cur_off, sz));
        blobs.extend_from_slice(&blob);
        cur_off += sz;
    }

    let para_off = cur_off;
    let para_sz = para.len() as u32;
    blobs.extend_from_slice(&para);
    cur_off += para_sz;

    entries.push((*b"rTRC", para_off, para_sz));
    entries.push((*b"gTRC", para_off, para_sz));
    entries.push((*b"bTRC", para_off, para_sz));

    let total_size = cur_off;
    let mut icc = vec![0u8; 128];
    icc[0..4].copy_from_slice(&total_size.to_be_bytes());
    icc[8..12].copy_from_slice(&0x04000000u32.to_be_bytes()); // v4.0
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[24..26].copy_from_slice(&2026u16.to_be_bytes());
    icc[26..28].copy_from_slice(&1u16.to_be_bytes());
    icc[28..30].copy_from_slice(&1u16.to_be_bytes());
    icc[36..40].copy_from_slice(b"acsp");
    icc[68..72].copy_from_slice(&D50_ICC[0].to_be_bytes());
    icc[72..76].copy_from_slice(&D50_ICC[1].to_be_bytes());
    icc[76..80].copy_from_slice(&D50_ICC[2].to_be_bytes());
    icc[80..84].copy_from_slice(b"appl");

    push_be32(&mut icc, tag_count);
    for (sig, off, sz) in entries {
        icc.extend_from_slice(&sig);
        push_be32(&mut icc, off);
        push_be32(&mut icc, sz);
    }
    icc.extend_from_slice(&blobs);
    icc
}

fn display_p3_icc_profile() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        // Bradford D65->D50 adapted Display P3 primaries (rXYZ, gXYZ, bXYZ columns)
        build_icc_v4(
            "Display P3",
            [33759, 15807, -69],
            [19135, 45367, 2745],
            [10296, 4363, 51385],
        )
    })
}

fn srgb_icc_profile() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        // Bradford D65->D50 adapted sRGB (IEC 61966-2-1) primaries summing exactly to D50_ICC
        build_icc_v4(
            "sRGB IEC61966-2.1",
            [28578, 14582, 912],
            [25235, 46981, 6362],
            [9377, 3973, 46787],
        )
    })
}

/// Apply HDR tone-mapping (HLG / PQ) with neutral BT.2100 or ACES Filmic, convert gamut to target
/// (Display P3 or sRGB), encode with sRGB TRC and 4x4 Bayer ordered dithering -> 32bppBGRA.
fn tone_map_hdr_to_bgra8(
    img: &DecodedImage,
    ci: ColorInfo,
    tone_map: u32,
    target_gamut: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = img.width as u32;
    let h = img.height as u32;
    let premul = img.alpha.as_ref().is_some_and(|a| a.premultiplied);
    let cp = ci.color_primaries;
    let tc = ci.transfer_characteristics;

    let (yr, yg, yb) = if cp == 9 {
        (0.2627_f32, 0.6780_f32, 0.0593_f32)
    } else {
        (0.2126_f32, 0.7152_f32, 0.0722_f32)
    };
    let use_aces = tone_map == HEIF_TONEMAP_ACES_FILMIC;
    let is_hlg = tc == 18;

    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let input_table = signal_lut(tc);
    let ootf_table = if is_hlg && !use_aces {
        Some(hlg_ootf_gain_lut())
    } else {
        None
    };
    let srgb_table = srgb_sqrt_lut_255();

    render_rows(img, 4, &mut out, |x, y, src, a16, dst| {
        let (sr, sg, sb) = linear_rgb(input_table, tc, src, a16, premul);
        let (lr, lg, lb) = if use_aces {
            let gain = if is_hlg { 4.8_f32 } else { 1.15_f32 };
            aces_filmic_tone_map(cp, target_gamut, sr * gain, sg * gain, sb * gain)
        } else if is_hlg {
            bt2100_hlg_tone_map(
                ootf_table.unwrap(),
                cp,
                target_gamut,
                yr,
                yg,
                yb,
                sr,
                sg,
                sb,
            )
        } else {
            let (pr, pg, pb) = convert_primaries_unclamped(cp, target_gamut, sr, sg, sb);
            bt2100_shoulder_compress(pr, pg, pb, target_gamut)
        };

        let d = BAYER_4X4[y & 3][x & 3];
        dst[0] = dither_to_u8(linear_to_srgb_f255_fast(srgb_table, lb), d);
        dst[1] = dither_to_u8(linear_to_srgb_f255_fast(srgb_table, lg), d);
        dst[2] = dither_to_u8(linear_to_srgb_f255_fast(srgb_table, lr), d);
        dst[3] = ((a16 as u32 * 255 + 32767) / 65535) as u8;
    })
    .ok()?;

    Some((w, h, out))
}

/// Convert high-bit-depth image to dithered 8-bit/ch BGRA8 (32bppBGRA) row-by-row.
/// When `src_cp` requires a primaries transform into `target_gamut`, converts in linear light.
fn render_16_to_bgra8_dithered(
    img: &DecodedImage,
    src_cp: Option<u16>,
    target_gamut: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = img.width;
    let h = img.height;
    let mut out = vec![0u8; w * h * 4];
    let premul = img.alpha.as_ref().is_some_and(|a| a.premultiplied);
    let needs_gamut_convert = match (src_cp, target_gamut) {
        (Some(9), _) => true,
        (Some(12), HEIF_GAMUT_SRGB) => true,
        _ => false,
    };
    let srgb_in = needs_gamut_convert.then(|| signal_lut(13));
    let srgb_out = needs_gamut_convert.then(srgb_sqrt_lut_255);
    let cp_val = src_cp.unwrap_or(1);

    render_rows(img, 4, &mut out, |x, y, src, a16, dst| {
        let (mut r_u16, mut g_u16, mut b_u16) = (src[0], src[1], src[2]);
        if premul && a16 > 0 && a16 < 65535 {
            let a32 = a16 as u32;
            r_u16 = (((r_u16 as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
            g_u16 = (((g_u16 as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
            b_u16 = (((b_u16 as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
        }

        let d = BAYER_4X4[y & 3][x & 3];
        if let (Some(in_lut), Some(out_lut)) = (srgb_in, srgb_out) {
            let lr = in_lut[r_u16 as usize];
            let lg = in_lut[g_u16 as usize];
            let lb = in_lut[b_u16 as usize];
            let (pr, pg, pb) = convert_primaries_linear(cp_val, target_gamut, lr, lg, lb);
            dst[0] = dither_to_u8(linear_to_srgb_f255_fast(out_lut, pb), d);
            dst[1] = dither_to_u8(linear_to_srgb_f255_fast(out_lut, pg), d);
            dst[2] = dither_to_u8(linear_to_srgb_f255_fast(out_lut, pr), d);
        } else {
            let bias = ((d * 32.0 + 16.0) as u32) * 257;
            dst[0] = dither_signal(b_u16, bias);
            dst[1] = dither_signal(g_u16, bias);
            dst[2] = dither_signal(r_u16, bias);
        }
        dst[3] = ((a16 as u32 * 255 + 32767) / 65535) as u8;
    })
    .ok()?;

    Some((w as u32, h as u32, out))
}

unsafe fn encode_decoded_image(
    mut img: DecodedImage,
    tone_map: u32,
    target_gamut: u32,
    out: *mut HeifWicDecoded,
) -> i32 {

    let is_high_bpc = img.bit_depth_luma > 8 || img.bit_depth_chroma > 8;
    let embedded_icc = img.metadata.icc_profile.take();
    let ci_opt = img.color_info;

    let is_hdr_tc = embedded_icc.is_none()
        && ci_opt.map_or(false, |ci| {
            ci.transfer_characteristics == 18 || ci.transfer_characteristics == 16
        });

    let cp_no_icc = if embedded_icc.is_none() {
        ci_opt.map(|c| c.color_primaries)
    } else {
        None
    };

    let needs_sdr_gamut_convert = match (cp_no_icc, target_gamut) {
        (Some(9), _) => true,
        (Some(12), HEIF_GAMUT_SRGB) => true,
        _ => false,
    };

    let (w, h, bpc_out, bgra, synthesized_icc): (u32, u32, u32, Vec<u8>, Option<&'static [u8]>) =
        if is_hdr_tc {
            let ci = ci_opt.unwrap();
            let Some((w, h, buf)) = tone_map_hdr_to_bgra8(&img, ci, tone_map, target_gamut) else {
                return -3;
            };
            drop(img);
            let icc = if target_gamut == HEIF_GAMUT_SRGB {
                Some(srgb_icc_profile())
            } else {
                match ci.color_primaries {
                    9 | 12 => Some(display_p3_icc_profile()),
                    _ => None,
                }
            };
            (w, h, 8, buf, icc)
        } else if is_high_bpc || needs_sdr_gamut_convert {
            let Some((w, h, buf)) = render_16_to_bgra8_dithered(&img, cp_no_icc, target_gamut) else {
                return -3;
            };
            drop(img);
            let icc = if target_gamut == HEIF_GAMUT_SRGB {
                Some(srgb_icc_profile())
            } else {
                match cp_no_icc {
                    Some(9) | Some(12) => Some(display_p3_icc_profile()),
                    _ => None,
                }
            };
            (w, h, 8, buf, icc)
        } else {
            let rgba_res = img.to_rgba8().or_else(|_| {
                let prev = ci_opt.unwrap_or(ColorInfo {
                    color_primaries: 2,
                    transfer_characteristics: 2,
                    matrix_coefficients: 6,
                    full_range: true,
                });
                let fallback = ColorInfo {
                    color_primaries: prev.color_primaries,
                    transfer_characteristics: prev.transfer_characteristics,
                    matrix_coefficients: 6,
                    full_range: prev.full_range,
                };
                img.to_rgba8_with_options(&RgbOptions {
                    color: Some(fallback),
                    upsampling: ChromaUpsampling::Bilinear,
                })
            });

            let Ok(mut rgba) = rgba_res else {
                return -3;
            };

            let w = rgba.width as u32;
            let h = rgba.height as u32;
            let premul = rgba.premultiplied;

            if premul {
                for px in rgba.data.chunks_exact_mut(4) {
                    let r = px[0];
                    let g = px[1];
                    let b = px[2];
                    let a = px[3];
                    if a > 0 && a < 255 {
                        let a16 = a as u16;
                        px[0] = (((b as u16) * 255 + a16 / 2) / a16).min(255) as u8;
                        px[1] = (((g as u16) * 255 + a16 / 2) / a16).min(255) as u8;
                        px[2] = (((r as u16) * 255 + a16 / 2) / a16).min(255) as u8;
                    } else {
                        px[0] = b;
                        px[2] = r;
                    }
                }
            } else {
                for px in rgba.data.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
            }

            let icc = if target_gamut == HEIF_GAMUT_SRGB {
                Some(srgb_icc_profile())
            } else {
                match cp_no_icc {
                    Some(12) => Some(display_p3_icc_profile()),
                    _ => None,
                }
            };
            (w, h, 8, rgba.data, icc)
        };

    let (bgra_ptr, bgra_len) = alloc_c_buf(bgra);
    let icc_vec = embedded_icc.or_else(|| synthesized_icc.map(|s| s.to_vec()));
    let (icc_ptr, icc_len) = icc_vec.map_or((ptr::null_mut(), 0), alloc_c_buf);

    let bpp = if bpc_out == 16 { 8 } else { 4 };
    *out = HeifWicDecoded {
        width: w,
        height: h,
        stride: w * bpp,
        bits_per_channel: bpc_out,
        bgra_ptr,
        bgra_len,
        icc_ptr,
        icc_len,
    };

    0
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_decode_ex(
    input_ptr: *const u8,
    input_len: usize,
    tone_map: u32,
    target_gamut: u32,
    out: *mut HeifWicDecoded,
) -> i32 {
    if input_ptr.is_null() || input_len == 0 || out.is_null() {
        return -1;
    }

    let bytes = slice::from_raw_parts(input_ptr, input_len);
    let Ok(img) = heic_decoder::decode(bytes) else {
        return -2;
    };

    encode_decoded_image(img, tone_map, target_gamut, out)
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_has_thumbnail(input_ptr: *const u8, input_len: usize) -> bool {
    if input_ptr.is_null() || input_len < 12 {
        return false;
    }
    let bytes = slice::from_raw_parts(input_ptr, input_len);
    heic_decoder::has_thumbnail_header(bytes)
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_preview(
    previews: *const c_void,
    large: bool,
    out: *mut HeifWicDecoded,
) -> i32 {
    if previews.is_null() || out.is_null() {
        return -1;
    }
    let thumbs = &*(previews as *const Thumbnails);
    let Some(img) = thumbs.decode(large) else {
        return -2;
    };
    encode_decoded_image(img, HEIF_TONEMAP_BT2100, HEIF_GAMUT_SRGB, out)
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_decode(
    input_ptr: *const u8,
    input_len: usize,
    out: *mut HeifWicDecoded,
) -> i32 {
    heif_wic_decode_ex(
        input_ptr,
        input_len,
        HEIF_TONEMAP_BT2100,
        HEIF_GAMUT_DISPLAY_P3,
        out,
    )
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_probe(
    input_ptr: *const u8,
    input_len: usize,
    out: *mut HeifWicProbed,
) -> i32 {
    if input_ptr.is_null() || input_len == 0 || out.is_null() {
        return -1;
    }

    let bytes = slice::from_raw_parts(input_ptr, input_len);
    let Ok((info, meta, thumbs)) = heic_decoder::inspect(bytes) else {
        return -2;
    };
    if info.width == 0 || info.height == 0 {
        return -2;
    }

    let icc_vec = if let Some(icc) = meta.icc_profile {
        Some(icc)
    } else {
        match meta.color_info.map(|c| c.color_primaries) {
            Some(9) | Some(12) => Some(display_p3_icc_profile().to_vec()),
            _ => None,
        }
    };
    let (icc_ptr, icc_len) = icc_vec.map_or((ptr::null_mut(), 0), alloc_c_buf);
    let previews = if thumbs.is_empty() {
        ptr::null_mut()
    } else {
        Box::into_raw(Box::new(thumbs)).cast::<c_void>()
    };

    *out = HeifWicProbed {
        width: info.width as u32,
        height: info.height as u32,
        bits_per_channel: 8,
        icc_ptr,
        icc_len,
        previews,
    };

    0
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_probe_free(probed: *mut HeifWicProbed) {
    if probed.is_null() {
        return;
    }
    let p = &mut *probed;
    free_c_buf(&mut p.icc_ptr, &mut p.icc_len);
    if !p.previews.is_null() {
        drop(Box::from_raw(p.previews.cast::<Thumbnails>()));
        p.previews = ptr::null_mut();
    }
}

#[no_mangle]
pub unsafe extern "C" fn heif_wic_free(decoded: *mut HeifWicDecoded) {
    if decoded.is_null() {
        return;
    }
    let d = &mut *decoded;
    free_c_buf(&mut d.bgra_ptr, &mut d.bgra_len);
    free_c_buf(&mut d.icc_ptr, &mut d.icc_len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dither_matches_float_reference() {
        for d in BAYER_4X4.into_iter().flatten() {
            let bias = ((d * 32.0 + 16.0) as u32) * 257;
            for v in 0..=u16::MAX {
                let scaled = f32::from(v) * (255.0 / 65535.0);
                let expected = (scaled + d).round().clamp(0.0, 255.0) as u8;
                assert_eq!(dither_signal(v, bias), expected);
                assert_eq!(dither_to_u8(scaled, d), expected);
            }
        }
    }

    #[test]
    fn bt2100_neutral_curve_is_monotonic_accurate_and_preserves_warm_hue() {
        let ootf = hlg_ootf_gain_lut();
        let (r0, g0, b0) = bt2100_hlg_tone_map(ootf, 9, HEIF_GAMUT_DISPLAY_P3, 0.2627, 0.6780, 0.0593, 0.0, 0.0, 0.0);
        assert_eq!((r0, g0, b0), (0.0, 0.0, 0.0));

        // HLG 0.38 (~18% middle gray) stays close to 0.17 linear without ACES dark-toe crush.
        let e38 = hlg_inv_oetf(0.38);
        let (g38, _, _) = bt2100_hlg_tone_map(ootf, 9, HEIF_GAMUT_DISPLAY_P3, 0.2627, 0.6780, 0.0593, e38, e38, e38);
        assert!(g38 > 0.15 && g38 < 0.19, "HLG 0.38 neutral gray: {g38}");

        // HLG 0.75 diffuse white (Y=1.00) maps to 0.65 linear after C1 rational shoulder above 0.30.
        let e75 = hlg_inv_oetf(0.75);
        let (w75r, w75g, w75b) = bt2100_hlg_tone_map(ootf, 9, HEIF_GAMUT_DISPLAY_P3, 0.2627, 0.6780, 0.0593, e75, e75, e75);
        assert!((w75r - 0.6500).abs() < 0.005, "HLG 0.75 white: {w75r}");
        assert!((w75r - w75g).abs() < 1e-4 && (w75g - w75b).abs() < 1e-4);

        // Monotonic neutral ramp across 0..=1 in both Display P3 and sRGB.
        for gamut in [HEIF_GAMUT_DISPLAY_P3, HEIF_GAMUT_SRGB] {
            let mut prev = 0.0f32;
            for i in 0..=100 {
                let e = hlg_inv_oetf(i as f32 / 100.0);
                let (r, _, _) = bt2100_hlg_tone_map(ootf, 9, gamut, 0.2627, 0.6780, 0.0593, e, e, e);
                assert!(r >= prev - 1e-6 && r <= 1.0 + 1e-6);
                prev = r;
            }
        }

        // Warm sunset highlight (HLG BT.2020 [195, 164, 109]/255) preserves exact linear hue angle.
        let sr = hlg_inv_oetf(195.0 / 255.0);
        let sg = hlg_inv_oetf(164.0 / 255.0);
        let sb = hlg_inv_oetf(109.0 / 255.0);
        let (pr, pg, pb) = apply_mat3(&BT2020_TO_DISPLAY_P3, sr, sg, sb);
        let (or, og, ob) = bt2100_hlg_tone_map(ootf, 9, HEIF_GAMUT_DISPLAY_P3, 0.2627, 0.6780, 0.0593, sr, sg, sb);
        let expected_hue = (pr - pg) / (pg - pb);
        let actual_hue = (or - og) / (og - ob);
        assert!((actual_hue - expected_hue).abs() < 1e-4, "warm sunset hue drifted: {expected_hue} -> {actual_hue}");

        // Complementary-color sky/tree border regression (DSC06607.HIF):
        // averaging bright blue sky [0.89, 1.48, 2.10] and sunlit orange tree [1.34, 1.00, 0.75]
        // must remain smooth without a max(R,G,B) white cutout halo.
        let (sr1, sg1, sb1) = bt2100_shoulder_compress(0.89, 1.48, 2.10, HEIF_GAMUT_DISPLAY_P3);
        let (mr, mg, mb) = bt2100_shoulder_compress(1.115, 1.24, 1.425, HEIF_GAMUT_DISPLAY_P3);
        let (tr, tg, tb) = bt2100_shoulder_compress(1.34, 1.00, 0.75, HEIF_GAMUT_DISPLAY_P3);
        let y_sky = 0.2289746 * sr1 + 0.6917385 * sg1 + 0.0792869 * sb1;
        let y_mid = 0.2289746 * mr + 0.6917385 * mg + 0.0792869 * mb;
        let y_tree = 0.2289746 * tr + 0.6917385 * tg + 0.0792869 * tb;
        assert!(
            y_mid <= y_sky.max(y_tree) + 0.02,
            "complementary border halo detected: sky={y_sky:.3} mid={y_mid:.3} tree={y_tree:.3}"
        );
    }
}
