use std::ptr;
use std::slice;
use std::sync::OnceLock;

pub const MODE_32F_LINEAR_HDR: u32 = 0;
pub const MODE_16U_TONEMAPPED: u32 = 1;
pub const MODE_16U_RAW_SIGNAL: u32 = 2;

#[repr(C)]
pub struct SonyHifProbe {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u32,
    pub color_primaries: u16,
    pub transfer_characteristics: u16,
    pub is_hdr: u32,
}

#[repr(C)]
pub struct SonyHifDecoded {
    pub width: u32,
    pub height: u32,
    pub planes: u32,
    pub depth: u32, // 16 or 32
    pub has_alpha: u32,
    pub pixel_ptr: *mut u8,
    pub pixel_len: usize,
    pub icc_ptr: *mut u8,
    pub icc_len: usize,
    pub exif_ptr: *mut u8,
    pub exif_len: usize,
    pub xmp_ptr: *mut u8,
    pub xmp_len: usize,
}

#[path = "../../../shared/transfer.rs"]
mod transfer;
use transfer::{linear_rgb, render_rows, signal_lut};
#[cfg(test)]
use transfer::hlg_inv_oetf;

#[inline]
fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

// HLG OOTF for Photoshop's 32-bit linear output. Keep the power function
// on toolchains where the system powf has not been compared exhaustively.
const GAIN_SHIFT: u32 = 12;
const GAIN_FIRST: u32 = 100 << 23; // 2^-27, below the black cutoff
const GAIN_END: u32 = 128 << 23; // 2.0

fn hlg_power_table() -> &'static [f64] {
    if !cfg!(all(target_arch = "x86_64", target_os = "windows", target_env = "gnu")) {
        return &[];
    }
    static TABLE: OnceLock<Vec<f64>> = OnceLock::new();
    TABLE.get_or_init(|| {
        ((GAIN_FIRST >> GAIN_SHIFT)..=(GAIN_END >> GAIN_SHIFT))
            .map(|i| f64::from(f32::from_bits(i << GAIN_SHIFT)).powf(f64::from(0.2_f32)))
            .collect()
    })
}

#[inline(always)]
fn hlg_power(table: &[f64], y: f32) -> f32 {
    if y <= 1e-8 {
        return 0.0;
    }
    if table.is_empty() || y >= 2.0 {
        return y.powf(0.2);
    }
    // 2048 equal intervals per binary exponent. For x^p, p=0.2, the chord
    // underestimates by at most p(1-p)/(8 * 2048^2) < 4.77e-9 relative.
    // Leave margin for f64 math. If the endpoints round differently, use powf.
    const STEP: u32 = 1 << GAIN_SHIFT;
    let bits = y.to_bits() - GAIN_FIRST;
    let i = (bits >> GAIN_SHIFT) as usize;
    let fraction = f64::from(bits & (STEP - 1)) / f64::from(STEP);
    let a = table[i];
    let v = a + (table[i + 1] - a) * fraction;
    let low = (v * (1.0 - 1e-12)) as f32;
    let high = (v * (1.0 + 5e-9)) as f32;
    if low == high { low } else { y.powf(0.2) }
}

// Neutral desktop ITU-R BT.2100 / BT.2408 HLG viewing parameters for 16-bit tone-mapped mode:
// gamma=1.05 (ambient desktop display), diffuse white (HLG 0.75) -> 1.00 linear,
// native-gamut luminance Y drives a C1 rational shoulder above 0.30, followed by constant-hue
// gamut projection toward neutral anchor (0.70 * y_out) to prevent complementary-color halos.
const HLG_TM_GAMMA: f32 = 1.05;
const HLG_TM_WHITE_TARGET: f32 = 1.00;
const HLG_DIFFUSE_WHITE_LINEAR: f32 = 0.26496256;
const BT2100_SHOULDER_KNEE: f32 = 0.30;
const BT2100_SHOULDER_HEAD: f32 = 1.0 - BT2100_SHOULDER_KNEE;
const BT2100_GAMUT_ANCHOR: f32 = 0.70;

fn hlg_tm_ootf_gain_lut() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| {
        let hdr_scale = HLG_TM_WHITE_TARGET / HLG_DIFFUSE_WHITE_LINEAR.powf(HLG_TM_GAMMA);
        let gamma_m1 = HLG_TM_GAMMA - 1.0;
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

#[inline(always)]
fn bt2100_shoulder_compress(r: f32, g: f32, b: f32, yr: f32, yg: f32, yb: f32) -> (f32, f32, f32) {
    let y = (yr * r + yg * g + yb * b).max(0.0);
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

fn srgb_sqrt_lut_ps16() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| {
        const N: usize = 8192;
        (0..=N)
            .map(|i| {
                let s = i as f32 / N as f32;
                let lin = s * s;
                linear_to_srgb(lin) * 32768.0
            })
            .collect()
    })
}

#[inline(always)]
fn linear_to_srgb_ps16_fast(lut: &[f32], v: f32) -> u16 {
    let s = v.clamp(0.0, 1.0).sqrt();
    let fidx = s * 8192.0;
    let idx = (fidx as usize).min(8191);
    let frac = fidx - idx as f32;
    let val = lut[idx] + (lut[idx + 1] - lut[idx]) * frac;
    (f64::from(val.min(32768.0)) + 0.5) as u16
}

// Build ICC v4.0 RGB matrix+TRC profile (D50 PCS, Bradford D65->D50, desc/text/para)
// When `is_linear` is true, TRC uses parametricType 0 gamma = 1.0 (required for PS 32-bit RGB).
fn build_icc_v4(
    desc: &str,
    r_xyz: [i32; 3],
    g_xyz: [i32; 3],
    b_xyz: [i32; 3],
    is_linear: bool,
) -> Vec<u8> {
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
        const CHAD: [i32; 9] = [
            0x00010c42, 0x000005de, -0x00000cdb,
            0x00000793, 0x0000fd90, -0x0000045f,
            -0x0000025e, 0x000003dc, 0x0000c06e,
        ];
        let mut b = Vec::with_capacity(44);
        b.extend_from_slice(b"sf32");
        push_be32(&mut b, 0);
        for v in CHAD {
            push_be32_i(&mut b, v);
        }
        b
    }
    fn make_para_tag(is_linear: bool) -> Vec<u8> {
        let mut b = Vec::with_capacity(32);
        b.extend_from_slice(b"para");
        push_be32(&mut b, 0);
        if is_linear {
            push_be16(&mut b, 0); // functionType = 0 (Y = X^gamma)
            push_be16(&mut b, 0);
            push_be32_i(&mut b, 0x00010000); // gamma = 1.0
        } else {
            push_be16(&mut b, 3); // functionType = 3 (sRGB IEC 61966-2.1)
            push_be16(&mut b, 0);
            push_be32_i(&mut b, 0x00026666); // g = 2.4
            push_be32_i(&mut b, 0x0000f2a7); // a = 1 / 1.055
            push_be32_i(&mut b, 0x00000d59); // b = 0.055 / 1.055
            push_be32_i(&mut b, 0x000013d0); // c = 1 / 12.92
            push_be32_i(&mut b, 0x00000a5b); // d = 0.04045
        }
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
    let para = make_para_tag(is_linear);
    let tag_defs: [(&[u8; 4], Vec<u8>); 7] = [
        (b"desc", make_desc_tag(desc)),
        (b"cprt", make_text_tag("Public Domain")),
        (b"wtpt", make_xyz_tag(D50_ICC)),
        (b"chad", make_chad_tag()),
        (b"rXYZ", make_xyz_tag(r_xyz)),
        (b"gXYZ", make_xyz_tag(g_xyz)),
        (b"bXYZ", make_xyz_tag(b_xyz)),
    ];

    let tag_count: u32 = 10;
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
    icc[8..12].copy_from_slice(&0x04000000u32.to_be_bytes());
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

fn bt2020_linear_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        build_icc_v4(
            "Rec. 2020 (Linear RGB Profile)",
            [44137, 18287, -127],
            [10857, 44259, 1965],
            [8195, 2989, 52223],
            true,
        )
    })
}

fn bt2020_srgb_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        build_icc_v4(
            "ITU-R BT.2020 (sRGB TRC)",
            [44137, 18287, -127],
            [10857, 44259, 1965],
            [8195, 2989, 52223],
            false,
        )
    })
}

fn display_p3_linear_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        build_icc_v4(
            "Display P3 (Linear RGB Profile)",
            [33759, 15807, -69],
            [19135, 45367, 2745],
            [10296, 4363, 51385],
            true,
        )
    })
}

fn display_p3_srgb_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        build_icc_v4(
            "Display P3",
            [33759, 15807, -69],
            [19135, 45367, 2745],
            [10296, 4363, 51385],
            false,
        )
    })
}

fn srgb_linear_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        // Bradford D65->D50 sRGB primaries
        build_icc_v4(
            "sRGB IEC61966-2.1 (Linear RGB Profile)",
            [0x6fa2, 0x38f5, 0x0390],
            [0x6299, 0xb785, 0x18da],
            [0x24a0, 0x0f84, 0xb6cf],
            true,
        )
    })
}

fn srgb_icc() -> &'static [u8] {
    static ICC: OnceLock<Vec<u8>> = OnceLock::new();
    ICC.get_or_init(|| {
        build_icc_v4(
            "sRGB IEC61966-2.1",
            [0x6fa2, 0x38f5, 0x0390],
            [0x6299, 0xb785, 0x18da],
            [0x24a0, 0x0f84, 0xb6cf],
            false,
        )
    })
}

// Reset EXIF IFD0 Orientation tag (0x0112) to 1 because pixels are already rotated by heic-decoder.
fn patch_exif_orientation_to_1(exif: &mut [u8]) {
    if exif.len() < 8 {
        return;
    }
    let le = if &exif[0..4] == b"II*\0" {
        true
    } else if &exif[0..4] == b"MM\0*" {
        false
    } else {
        return;
    };
    let r16 = |b: &[u8], off: usize| -> u16 {
        if le {
            u16::from_le_bytes([b[off], b[off + 1]])
        } else {
            u16::from_be_bytes([b[off], b[off + 1]])
        }
    };
    let r32 = |b: &[u8], off: usize| -> u32 {
        if le {
            u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
        } else {
            u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
        }
    };
    let ifd_off = r32(exif, 4) as usize;
    if ifd_off + 2 > exif.len() {
        return;
    }
    let count = r16(exif, ifd_off) as usize;
    for i in 0..count {
        let e = ifd_off + 2 + i * 12;
        if e + 12 > exif.len() {
            break;
        }
        let tag = r16(exif, e);
        let typ = r16(exif, e + 2);
        let cnt = r32(exif, e + 4);
        if tag == 0x0112 && typ == 3 && cnt == 1 {
            if le {
                exif[e + 8] = 1;
                exif[e + 9] = 0;
            } else {
                exif[e + 8] = 0;
                exif[e + 9] = 1;
            }
            break;
        }
    }
}

fn scan_probe_boxes(buf: &[u8], info: &mut SonyHifProbe, rot_deg: &mut u32) {
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let mut sz = u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as u64;
        let tp = &buf[off + 4..off + 8];
        let mut hdr = 8usize;
        if sz == 1 && off + 16 <= buf.len() {
            sz = u64::from_be_bytes([
                buf[off + 8],
                buf[off + 9],
                buf[off + 10],
                buf[off + 11],
                buf[off + 12],
                buf[off + 13],
                buf[off + 14],
                buf[off + 15],
            ]);
            hdr = 16;
        } else if sz == 0 {
            sz = (buf.len() - off) as u64;
        }
        if sz < hdr as u64 || off + (sz as usize) > buf.len() {
            break;
        }
        let end = off + sz as usize;
        let payload = &buf[off + hdr..end];

        if tp == b"meta" && payload.len() >= 4 {
            scan_probe_boxes(&payload[4..], info, rot_deg);
        } else if tp == b"iprp" || tp == b"ipco" {
            scan_probe_boxes(payload, info, rot_deg);
        } else if tp == b"ispe" && payload.len() >= 12 {
            let w = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let h = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
            if w > info.width && h > 0 {
                info.width = w;
                info.height = h;
            }
        } else if tp == b"irot" && !payload.is_empty() {
            *rot_deg = ((payload[0] & 3) as u32) * 90;
        } else if tp == b"hvcC" && payload.len() >= 18 {
            let bd = ((payload[17] & 0x07) as u32) + 8;
            if bd > info.bit_depth {
                info.bit_depth = bd;
            }
        } else if tp == b"colr" && payload.len() >= 11 && &payload[0..4] == b"nclx" {
            info.color_primaries = u16::from_be_bytes([payload[4], payload[5]]);
            info.transfer_characteristics = u16::from_be_bytes([payload[6], payload[7]]);
        }
        off = end;
    }
}

#[no_mangle]
pub unsafe extern "C" fn sony_hif_probe(
    input_ptr: *const u8,
    input_len: usize,
    out_probe: *mut SonyHifProbe,
) -> i32 {
    if input_ptr.is_null() || input_len < 12 || out_probe.is_null() {
        return -1;
    }
    let bytes = slice::from_raw_parts(input_ptr, input_len);
    let mut probe = SonyHifProbe {
        width: 0,
        height: 0,
        bit_depth: 8,
        color_primaries: 1,
        transfer_characteristics: 13,
        is_hdr: 0,
    };
    let mut rot_deg = 0u32;
    // Limit fast header scan to first 256 KB
    let scan_len = bytes.len().min(256 * 1024);
    scan_probe_boxes(&bytes[..scan_len], &mut probe, &mut rot_deg);
    if rot_deg == 90 || rot_deg == 270 {
        std::mem::swap(&mut probe.width, &mut probe.height);
    }
    if probe.transfer_characteristics == 18 || probe.transfer_characteristics == 16 {
        probe.is_hdr = 1;
    }
    *out_probe = probe;
    0
}

#[path = "../../../shared/buffer.rs"]
mod buffer;
use buffer::{alloc_c_buf, free_c_buf};

#[no_mangle]
pub unsafe extern "C" fn sony_hif_decode(
    input_ptr: *const u8,
    input_len: usize,
    mode: u32,
    preview: bool,
    out: *mut SonyHifDecoded,
) -> i32 {
    if input_ptr.is_null() || input_len == 0 || out.is_null() {
        return -1;
    }
    let bytes = slice::from_raw_parts(input_ptr, input_len);
    let embedded = if preview && mode == MODE_16U_TONEMAPPED {
        heic_decoder::inspect(bytes).ok().and_then(|(_, meta, previews)| {
            let mut img = previews.decode(true)?;
            img.metadata.exif = meta.exif;
            img.metadata.xmp = meta.xmp;
            Some(img)
        })
    } else {
        None
    };
    let Ok(mut img) = embedded.map_or_else(|| heic_decoder::decode(bytes), Ok) else {
        return -2;
    };

    let ci_opt = img.color_info;
    let cp = ci_opt.map(|c| c.color_primaries).unwrap_or(1);
    let tc = ci_opt.map(|c| c.transfer_characteristics).unwrap_or(13);
    let embedded_icc = img.metadata.icc_profile.take();

    let w = img.width as u32;
    let h = img.height as u32;
    let has_alpha = img.alpha.is_some();
    let metadata = std::mem::take(&mut img.metadata);
    let planes: u32 = if has_alpha { 4 } else { 3 };
    let premul = img.alpha.as_ref().is_some_and(|a| a.premultiplied);
    const INV_65535: f32 = 1.0 / 65535.0;

    let (yr, yg, yb) = match cp {
        9 => (0.2627_f32, 0.6780_f32, 0.0593_f32),
        12 => (0.2289746_f32, 0.6917385_f32, 0.0792869_f32),
        _ => (0.2126390_f32, 0.7151687_f32, 0.0721923_f32),
    };

    let (depth_out, pixel_bytes, synthesized_icc): (u32, Vec<u8>, Option<&'static [u8]>) =
        match mode {
            MODE_32F_LINEAR_HDR => {
                // Output interleaved f32 RGB or RGBA linear scene light in native gamut.
                // HLG uses ITU-R BT.2408 OOTF (gamma=1.2, 75% diffuse white = 1.0, peak = 4.9261).
                let out_floats = (w as usize) * (h as usize) * (planes as usize);
                let mut out_bytes = vec![0u8; out_floats * 4];
                let input_table = signal_lut(tc);
                let power = (tc == 18).then(hlg_power_table);
                let result = render_rows(&img, planes as usize * 4, &mut out_bytes, |_, _, src, a16, dst| {
                    let af = a16 as f32 * INV_65535;
                    let (mut lr, mut lg, mut lb) = linear_rgb(input_table, tc, src, a16, premul);
                    if let Some(table) = power {
                        let y = (yr * lr + yg * lg + yb * lb).max(0.0);
                        let gain = (1000.0 / 203.0) * hlg_power(table, y);
                        lr *= gain;
                        lg *= gain;
                        lb *= gain;
                    }
                    dst[..4].copy_from_slice(&lr.to_le_bytes());
                    dst[4..8].copy_from_slice(&lg.to_le_bytes());
                    dst[8..12].copy_from_slice(&lb.to_le_bytes());
                    if has_alpha {
                        dst[12..16].copy_from_slice(&af.to_le_bytes());
                    }
                });
                if result.is_err() { return -3; }

                let icc = match cp {
                    9 => Some(bt2020_linear_icc()),
                    12 => Some(display_p3_linear_icc()),
                    _ => Some(srgb_linear_icc()),
                };
                (32, out_bytes, icc)
            }
            _ => {
                // Raw signal and non-HDR inputs share the same Photoshop 16-bit scaling.
                let out_u16s = (w as usize) * (h as usize) * (planes as usize);
                let mut out_bytes = vec![0u8; out_u16s * 2];
                let is_hdr_tc = mode == MODE_16U_TONEMAPPED && embedded_icc.is_none() && (tc == 18 || tc == 16);
                let input_table = is_hdr_tc.then(|| signal_lut(tc));
                let ootf_table = if is_hdr_tc && tc == 18 { Some(hlg_tm_ootf_gain_lut()) } else { None };
                let srgb_table = if is_hdr_tc { srgb_sqrt_lut_ps16() } else { &[] };
                let result = render_rows(&img, planes as usize * 2, &mut out_bytes, |_, _, src, a16, dst| {
                    let (r16, g16, b16) = if let Some(input) = input_table {
                        let (sr, sg, sb) = linear_rgb(input, tc, src, a16, premul);
                        let (lr, lg, lb) = if tc == 18 {
                            let y_lum = (yr * sr + yg * sg + yb * sb).clamp(0.0, 1.0);
                            let ootf = ootf_table.unwrap()[(y_lum.sqrt() * 65535.0 + 0.5) as usize];
                            bt2100_shoulder_compress(sr * ootf, sg * ootf, sb * ootf, yr, yg, yb)
                        } else {
                            bt2100_shoulder_compress(sr, sg, sb, yr, yg, yb)
                        };
                        (
                            linear_to_srgb_ps16_fast(srgb_table, lr),
                            linear_to_srgb_ps16_fast(srgb_table, lg),
                            linear_to_srgb_ps16_fast(srgb_table, lb),
                        )
                    } else {
                        let (mut r, mut g, mut b) = (src[0], src[1], src[2]);
                        if premul && a16 > 0 && a16 < 65535 {
                            let a32 = a16 as u32;
                            r = (((r as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
                            g = (((g as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
                            b = (((b as u32) * 65535 + a32 / 2) / a32).min(65535) as u16;
                        }
                        (
                            r.div_ceil(2),
                            g.div_ceil(2),
                            b.div_ceil(2),
                        )
                    };

                    dst[..2].copy_from_slice(&r16.to_le_bytes());
                    dst[2..4].copy_from_slice(&g16.to_le_bytes());
                    dst[4..6].copy_from_slice(&b16.to_le_bytes());
                    if has_alpha {
                        let a_ps = a16.div_ceil(2);
                        dst[6..8].copy_from_slice(&a_ps.to_le_bytes());
                    }
                });
                if result.is_err() { return -3; }

                let icc = if embedded_icc.is_some() {
                    None
                } else {
                    match cp {
                        9 => Some(bt2020_srgb_icc()),
                        12 => Some(display_p3_srgb_icc()),
                        _ => Some(srgb_icc()),
                    }
                };
                (16, out_bytes, icc)
            }
        };

    drop(img);

    // Note: in 32-bit float linear mode, do NOT reuse an embedded gamma ICC; use the linear ICC.
    let icc_vec = if mode == MODE_32F_LINEAR_HDR {
        synthesized_icc.map(|s| s.to_vec())
    } else {
        embedded_icc.or_else(|| synthesized_icc.map(|s| s.to_vec()))
    };

    let exif_vec = metadata.exif.map(|mut e| {
        patch_exif_orientation_to_1(&mut e);
        e
    });
    let xmp_vec = metadata.xmp;

    let (pixel_ptr, pixel_len) = alloc_c_buf(pixel_bytes);
    let (icc_ptr, icc_len) = icc_vec.map_or((ptr::null_mut(), 0), alloc_c_buf);
    let (exif_ptr, exif_len) = exif_vec.map_or((ptr::null_mut(), 0), alloc_c_buf);
    let (xmp_ptr, xmp_len) = xmp_vec.map_or((ptr::null_mut(), 0), alloc_c_buf);

    *out = SonyHifDecoded {
        width: w,
        height: h,
        planes,
        depth: depth_out,
        has_alpha: if has_alpha { 1 } else { 0 },
        pixel_ptr,
        pixel_len,
        icc_ptr,
        icc_len,
        exif_ptr,
        exif_len,
        xmp_ptr,
        xmp_len,
    };

    0
}

#[no_mangle]
pub unsafe extern "C" fn sony_hif_free(decoded: *mut SonyHifDecoded) {
    if decoded.is_null() {
        return;
    }
    let d = &mut *decoded;
    free_c_buf(&mut d.pixel_ptr, &mut d.pixel_len);
    free_c_buf(&mut d.icc_ptr, &mut d.icc_len);
    free_c_buf(&mut d.exif_ptr, &mut d.exif_len);
    free_c_buf(&mut d.xmp_ptr, &mut d.xmp_len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlg_power_matches_powf() {
        let table = hlg_power_table();
        assert_eq!(hlg_power(table, 0.0), 0.0);
        assert_eq!(hlg_power(table, 1e-8), 0.0);
        for bits in ((1e-8_f32.to_bits() + 1)..=GAIN_END).step_by(997) {
            let y = f32::from_bits(bits);
            assert_eq!(hlg_power(table, y), y.powf(0.2));
        }
        assert_eq!(hlg_power(table, 2.0), 2.0_f32.powf(0.2));
    }

    #[test]
    fn bt2100_16bit_tonemap_is_monotonic_neutral_and_hue_preserving() {
        let ootf = hlg_tm_ootf_gain_lut();
        let (yr, yg, yb) = (0.2627_f32, 0.6780_f32, 0.0593_f32);
        let mut prev = 0.0f32;
        for i in 0..=100 {
            let e = hlg_inv_oetf(i as f32 / 100.0);
            let y = e.clamp(0.0, 1.0);
            let gain = ootf[(y.sqrt() * 65535.0 + 0.5) as usize];
            let (r, g, b) = bt2100_shoulder_compress(e * gain, e * gain, e * gain, yr, yg, yb);
            assert!(r >= prev - 1e-6 && r <= 1.0 + 1e-6);
            assert!((r - g).abs() < 1e-6 && (g - b).abs() < 1e-6);
            prev = r;
        }
        // Warm highlight preserves exact native BT.2020 linear hue angle across shoulder + gamut projection.
        let sr = hlg_inv_oetf(195.0 / 255.0);
        let sg = hlg_inv_oetf(164.0 / 255.0);
        let sb = hlg_inv_oetf(109.0 / 255.0);
        let y = (yr * sr + yg * sg + yb * sb).clamp(0.0, 1.0);
        let gain = ootf[(y.sqrt() * 65535.0 + 0.5) as usize];
        let (or, og, ob) = bt2100_shoulder_compress(sr * gain, sg * gain, sb * gain, yr, yg, yb);
        let expected_hue = (sr - sg) / (sg - sb);
        let actual_hue = (or - og) / (og - ob);
        assert!((actual_hue - expected_hue).abs() < 1e-4, "warm hue drifted: {expected_hue} -> {actual_hue}");
        // Complementary-color sky/tree border regression: no white cutout halo.
        let (sr1, sg1, sb1) = bt2100_shoulder_compress(0.89, 1.48, 2.10, yr, yg, yb);
        let (mr, mg, mb) = bt2100_shoulder_compress(1.115, 1.24, 1.425, yr, yg, yb);
        let (tr, tg, tb) = bt2100_shoulder_compress(1.34, 1.00, 0.75, yr, yg, yb);
        let y_sky = yr * sr1 + yg * sg1 + yb * sb1;
        let y_mid = yr * mr + yg * mg + yb * mb;
        let y_tree = yr * tr + yg * tg + yb * tb;
        assert!(
            y_mid <= y_sky.max(y_tree) + 0.02,
            "complementary border halo detected: sky={y_sky:.3} mid={y_mid:.3} tree={y_tree:.3}"
        );
    }
}
