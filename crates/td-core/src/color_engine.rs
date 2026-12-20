use std::fs;
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ColorError {
    #[error("Failed to read LUT file: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid .cube LUT format: {0}")]
    InvalidLut(String),
}

/// Built-in pure-Rust display/view color transforms (zero C++ OpenColorIO dependencies).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ColorViewTransform {
    #[default]
    Bypass,
    LinearToSrgb,
    Rec709,
    AcesFilmic,
    Agx,
}

impl ColorViewTransform {
    pub const ALL: [ColorViewTransform; 5] = [
        Self::Bypass,
        Self::LinearToSrgb,
        Self::Rec709,
        Self::AcesFilmic,
        Self::Agx,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Bypass => "Bypass (sRGB)",
            Self::LinearToSrgb => "Linear -> sRGB",
            Self::Rec709 => "Rec.709",
            Self::AcesFilmic => "ACES Filmic",
            Self::Agx => "AgX",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Bypass => "Bypass",
            Self::LinearToSrgb => "Lin->sRGB",
            Self::Rec709 => "Rec.709",
            Self::AcesFilmic => "ACES",
            Self::Agx => "AgX",
        }
    }
}

/// Channel isolation modes for inspecting individual channels or alpha masks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChannelView {
    #[default]
    Rgb,
    Red,
    Green,
    Blue,
    Alpha,
    Luma,
}

impl ChannelView {
    pub const ALL: [ChannelView; 6] = [
        Self::Rgb,
        Self::Red,
        Self::Green,
        Self::Blue,
        Self::Alpha,
        Self::Luma,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Red => "R",
            Self::Green => "G",
            Self::Blue => "B",
            Self::Alpha => "A",
            Self::Luma => "Y",
        }
    }
}

/// Per-viewer real-time grade & display transform settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradeSettings {
    /// Exposure offset in photographic stops (`-6.0..=+6.0`), applied as `2^exposure_ev`.
    pub exposure_ev: f32,
    /// Display gamma (`0.2..=4.0`, neutral = `1.0`).
    pub gamma: f32,
    pub channel: ChannelView,
    pub transform: ColorViewTransform,
    pub lut_enabled: bool,
}

impl Default for GradeSettings {
    fn default() -> Self {
        Self {
            exposure_ev: 0.0,
            gamma: 1.0,
            channel: ChannelView::Rgb,
            transform: ColorViewTransform::Bypass,
            lut_enabled: true,
        }
    }
}

impl GradeSettings {
    pub fn is_identity(&self, has_active_lut: bool) -> bool {
        self.exposure_ev.abs() < 1e-4
            && (self.gamma - 1.0).abs() < 1e-4
            && self.channel == ChannelView::Rgb
            && self.transform == ColorViewTransform::Bypass
            && !(self.lut_enabled && has_active_lut)
    }
}

#[derive(Debug, Clone)]
pub enum CubeLutData {
    Lut1D { size: usize, table: Vec<[f32; 3]> },
    Lut3D { size: usize, table: Vec<[f32; 3]> },
}

/// Parsed Adobe/Resolve `.cube` 1D or 3D LUT with trilinear interpolation.
#[derive(Debug, Clone)]
pub struct CubeLut {
    pub title: String,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub data: CubeLutData,
}

impl CubeLut {
    pub fn from_file(path: &Path) -> Result<Self, ColorError> {
        let text = fs::read_to_string(path)?;
        let fallback_title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Custom LUT".into());
        Self::parse(&text, &fallback_title)
    }

    pub fn parse(text: &str, fallback_title: &str) -> Result<Self, ColorError> {
        let mut title = fallback_title.to_string();
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut size_1d: Option<usize> = None;
        let mut size_3d: Option<usize> = None;
        let mut entries: Vec<[f32; 3]> = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("TITLE") {
                let cleaned = rest.trim().trim_matches('"').trim();
                if !cleaned.is_empty() {
                    title = cleaned.to_string();
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("LUT_1D_SIZE") {
                size_1d = rest.trim().parse::<usize>().ok();
                continue;
            }
            if let Some(rest) = line.strip_prefix("LUT_3D_SIZE") {
                size_3d = rest.trim().parse::<usize>().ok();
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MIN") {
                let vals: Vec<f32> = rest
                    .split_whitespace()
                    .filter_map(|t| t.parse::<f32>().ok())
                    .collect();
                if vals.len() >= 3 {
                    domain_min = [vals[0], vals[1], vals[2]];
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MAX") {
                let vals: Vec<f32> = rest
                    .split_whitespace()
                    .filter_map(|t| t.parse::<f32>().ok())
                    .collect();
                if vals.len() >= 3 {
                    domain_max = [vals[0], vals[1], vals[2]];
                }
                continue;
            }
            // Skip other metadata keywords like LUT_1D_INPUT_RANGE or SHAPER
            let mut parts = line.split_whitespace();
            if let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next())
                && let (Ok(r), Ok(g), Ok(bl)) = (a.parse::<f32>(), b.parse::<f32>(), c.parse::<f32>())
            {
                entries.push([r, g, bl]);
            }
        }

        if let Some(n) = size_3d {
            let expected = n.saturating_mul(n).saturating_mul(n);
            if n < 2 || entries.len() < expected {
                return Err(ColorError::InvalidLut(format!(
                    "Expected {expected} entries for {n}^3 3D LUT, found {}",
                    entries.len()
                )));
            }
            entries.truncate(expected);
            return Ok(Self {
                title,
                domain_min,
                domain_max,
                data: CubeLutData::Lut3D {
                    size: n,
                    table: entries,
                },
            });
        }

        if let Some(n) = size_1d {
            if n < 2 || entries.len() < n {
                return Err(ColorError::InvalidLut(format!(
                    "Expected {n} entries for 1D LUT, found {}",
                    entries.len()
                )));
            }
            entries.truncate(n);
            return Ok(Self {
                title,
                domain_min,
                domain_max,
                data: CubeLutData::Lut1D {
                    size: n,
                    table: entries,
                },
            });
        }

        Err(ColorError::InvalidLut(
            "Missing LUT_3D_SIZE or LUT_1D_SIZE header".into(),
        ))
    }

    pub fn size_label(&self) -> String {
        match &self.data {
            CubeLutData::Lut1D { size, .. } => format!("1D ({size})"),
            CubeLutData::Lut3D { size, .. } => format!("3D ({size}^3)"),
        }
    }

    #[inline]
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let norm = |v: f32, lo: f32, hi: f32| -> f32 {
            let span = (hi - lo).max(1e-6);
            ((v - lo) / span).clamp(0.0, 1.0)
        };
        let nr = norm(rgb[0], self.domain_min[0], self.domain_max[0]);
        let ng = norm(rgb[1], self.domain_min[1], self.domain_max[1]);
        let nb = norm(rgb[2], self.domain_min[2], self.domain_max[2]);

        match &self.data {
            CubeLutData::Lut1D { size, table } => {
                let max_i = (*size - 1) as f32;
                let sample = |v: f32, ch: usize| -> f32 {
                    let pos = v * max_i;
                    let i0 = (pos.floor() as usize).min(*size - 1);
                    let i1 = (i0 + 1).min(*size - 1);
                    let t = pos - i0 as f32;
                    table[i0][ch] * (1.0 - t) + table[i1][ch] * t
                };
                [sample(nr, 0), sample(ng, 1), sample(nb, 2)]
            }
            CubeLutData::Lut3D { size, table } => {
                // Standard .cube layout: R varies fastest, then G, then B
                let n = *size;
                let max_i = (n - 1) as f32;
                let xr = nr * max_i;
                let xg = ng * max_i;
                let xb = nb * max_i;

                let r0 = (xr.floor() as usize).min(n - 1);
                let g0 = (xg.floor() as usize).min(n - 1);
                let b0 = (xb.floor() as usize).min(n - 1);
                let r1 = (r0 + 1).min(n - 1);
                let g1 = (g0 + 1).min(n - 1);
                let b1 = (b0 + 1).min(n - 1);

                let fr = xr - r0 as f32;
                let fg = xg - g0 as f32;
                let fb = xb - b0 as f32;

                let idx = |r: usize, g: usize, b: usize| -> [f32; 3] {
                    table[r + g * n + b * n * n]
                };

                let c000 = idx(r0, g0, b0);
                let c100 = idx(r1, g0, b0);
                let c010 = idx(r0, g1, b0);
                let c110 = idx(r1, g1, b0);
                let c001 = idx(r0, g0, b1);
                let c101 = idx(r1, g0, b1);
                let c011 = idx(r0, g1, b1);
                let c111 = idx(r1, g1, b1);

                let mut out = [0.0f32; 3];
                for ch in 0..3 {
                    let c00 = c000[ch] * (1.0 - fr) + c100[ch] * fr;
                    let c10 = c010[ch] * (1.0 - fr) + c110[ch] * fr;
                    let c01 = c001[ch] * (1.0 - fr) + c101[ch] * fr;
                    let c11 = c011[ch] * (1.0 - fr) + c111[ch] * fr;
                    let c0 = c00 * (1.0 - fg) + c10 * fg;
                    let c1 = c01 * (1.0 - fg) + c11 * fg;
                    out[ch] = c0 * (1.0 - fb) + c1 * fb;
                }
                out
            }
        }
    }
}

#[inline]
pub fn linear_to_srgb_channel(x: f32) -> f32 {
    let v = x.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn srgb_to_linear_channel(x: f32) -> f32 {
    let v = x.clamp(0.0, 1.0);
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_rec709_channel(x: f32) -> f32 {
    let v = x.clamp(0.0, 1.0);
    if v < 0.018 {
        4.5 * v
    } else {
        1.099 * v.powf(0.45) - 0.099
    }
}

/// Fitted ACES RRT+ODT curve (Stephen Hill / Krzysztof Narkowicz studio approximation)
/// with Linear sRGB -> AP1 input and AP1 -> Linear sRGB output matrices.
#[inline]
fn aces_filmic_rgb(rgb: [f32; 3]) -> [f32; 3] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);

    // sRGB linear -> ACES RRT input matrix
    let ir = 0.59719 * r + 0.35458 * g + 0.04823 * b;
    let ig = 0.07600 * r + 0.90834 * g + 0.01566 * b;
    let ib = 0.02840 * r + 0.13383 * g + 0.83777 * b;

    let rrt = |v: f32| -> f32 {
        let a = v * (v + 0.024_578_6) - 0.000_090_537;
        let d = v * (0.983_729 * v + 0.432_951) + 0.238_081;
        a / d
    };
    let ar = rrt(ir);
    let ag = rrt(ig);
    let ab = rrt(ib);

    // ACES ODT -> Linear sRGB output matrix
    let or = 1.60475 * ar - 0.53108 * ag - 0.07367 * ab;
    let og = -0.10208 * ar + 1.10813 * ag - 0.00605 * ab;
    let ob = -0.00327 * ar - 0.07276 * ag + 1.07602 * ab;

    [
        linear_to_srgb_channel(or),
        linear_to_srgb_channel(og),
        linear_to_srgb_channel(ob),
    ]
}

/// Blender-style AgX display transform (inset matrix -> log2 sigmoid -> outset matrix -> sRGB).
#[inline]
fn agx_rgb(rgb: [f32; 3]) -> [f32; 3] {
    let r = rgb[0].max(0.0);
    let g = rgb[1].max(0.0);
    let b = rgb[2].max(0.0);

    // AgX inset matrix (desaturates highlights cleanly like film)
    let ir = 0.842_479_06 * r + 0.078_433_6 * g + 0.079_223_75 * b;
    let ig = 0.042_328_24 * r + 0.878_468_64 * g + 0.079_166_13 * b;
    let ib = 0.042_375_65 * r + 0.078_433_6 * g + 0.879_143 * b;

    // Log2 encoding over [-12.47393, 4.026069] EV
    const MIN_EV: f32 = -12.473_93;
    const MAX_EV: f32 = 4.026_069;
    let log_enc = |v: f32| -> f32 {
        let lv = v.max(1e-10).log2().clamp(MIN_EV, MAX_EV);
        (lv - MIN_EV) / (MAX_EV - MIN_EV)
    };

    // 6th-order polynomial fit of AgX default contrast curve (Troy Sobotka / Benjamin Wrensch)
    let poly = |x: f32| -> f32 {
        let x2 = x * x;
        let x4 = x2 * x2;
        (15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
            - 0.00232)
            .clamp(0.0, 1.0)
    };

    let pr = poly(log_enc(ir));
    let pg = poly(log_enc(ig));
    let pb = poly(log_enc(ib));

    // AgX outset matrix
    let or = 1.196_879 * pr - 0.098_020_88 * pg - 0.099_029_74 * pb;
    let og = -0.052_896_85 * pr + 1.151_903_2 * pg - 0.098_961_18 * pb;
    let ob = -0.052_971_63 * pr - 0.098_043_45 * pg + 1.151_073_7 * pb;

    // AgX polynomial output is already display-encoded (gamma ~2.2); clamp cleanly
    [or.clamp(0.0, 1.0), og.clamp(0.0, 1.0), ob.clamp(0.0, 1.0)]
}

/// Evaluate the full color pipeline for a single RGBA float pixel, returning display RGBA `0.0..=1.0`.
#[inline]
pub fn evaluate_pixel_display(
    rgba: [f32; 4],
    grade: &GradeSettings,
    lut: Option<&CubeLut>,
) -> [f32; 4] {
    let gain = if grade.exposure_ev.abs() < 1e-4 {
        1.0
    } else {
        2.0_f32.powf(grade.exposure_ev)
    };
    let mut rgb = [rgba[0] * gain, rgba[1] * gain, rgba[2] * gain];
    let alpha = rgba[3].clamp(0.0, 1.0);

    rgb = match grade.transform {
        ColorViewTransform::Bypass => [
            rgb[0].clamp(0.0, 1.0),
            rgb[1].clamp(0.0, 1.0),
            rgb[2].clamp(0.0, 1.0),
        ],
        ColorViewTransform::LinearToSrgb => [
            linear_to_srgb_channel(rgb[0]),
            linear_to_srgb_channel(rgb[1]),
            linear_to_srgb_channel(rgb[2]),
        ],
        ColorViewTransform::Rec709 => [
            linear_to_rec709_channel(rgb[0]),
            linear_to_rec709_channel(rgb[1]),
            linear_to_rec709_channel(rgb[2]),
        ],
        ColorViewTransform::AcesFilmic => aces_filmic_rgb(rgb),
        ColorViewTransform::Agx => agx_rgb(rgb),
    };

    if grade.lut_enabled
        && let Some(l) = lut
    {
        rgb = l.apply(rgb);
    }

    if (grade.gamma - 1.0).abs() > 1e-4 {
        let inv_g = 1.0 / grade.gamma.clamp(0.1, 10.0);
        rgb = [
            rgb[0].clamp(0.0, 1.0).powf(inv_g),
            rgb[1].clamp(0.0, 1.0).powf(inv_g),
            rgb[2].clamp(0.0, 1.0).powf(inv_g),
        ];
    }

    let out_rgb = match grade.channel {
        ChannelView::Rgb => rgb,
        ChannelView::Red => [rgb[0], rgb[0], rgb[0]],
        ChannelView::Green => [rgb[1], rgb[1], rgb[1]],
        ChannelView::Blue => [rgb[2], rgb[2], rgb[2]],
        ChannelView::Alpha => [alpha, alpha, alpha],
        ChannelView::Luma => {
            let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            [y, y, y]
        }
    };

    [
        out_rgb[0].clamp(0.0, 1.0),
        out_rgb[1].clamp(0.0, 1.0),
        out_rgb[2].clamp(0.0, 1.0),
        1.0, // Always opaque in viewport so black alpha pixels still display cleanly
    ]
}

/// Convert an RGBA f32 buffer to display BGRA8 bytes in parallel across all CPU cores.
pub fn apply_grade_f32_to_bgra(
    rgba_f32: &[f32],
    grade: &GradeSettings,
    lut: Option<&CubeLut>,
) -> Vec<u8> {
    let pixel_count = rgba_f32.len() / 4;
    let mut bgra = vec![0u8; pixel_count * 4];

    bgra.par_chunks_mut(4096 * 4)
        .enumerate()
        .for_each(|(chunk_idx, out_chunk)| {
            let start_px = chunk_idx * 4096;
            let count = out_chunk.len() / 4;
            for i in 0..count {
                let src_base = (start_px + i) * 4;
                let dst_base = i * 4;
                let rgba = [
                    rgba_f32[src_base],
                    rgba_f32[src_base + 1],
                    rgba_f32[src_base + 2],
                    rgba_f32[src_base + 3],
                ];
                let d = evaluate_pixel_display(rgba, grade, lut);
                out_chunk[dst_base] = (d[2] * 255.0 + 0.5) as u8; // B
                out_chunk[dst_base + 1] = (d[1] * 255.0 + 0.5) as u8; // G
                out_chunk[dst_base + 2] = (d[0] * 255.0 + 0.5) as u8; // R
                out_chunk[dst_base + 3] = 255; // A
            }
        });

    bgra
}

/// Convert an 8-bit BGRA frame (e.g. from FFmpeg video decode) through the grade pipeline in parallel.
pub fn apply_grade_bgra8_to_bgra(
    src_bgra: &[u8],
    grade: &GradeSettings,
    lut: Option<&CubeLut>,
) -> Vec<u8> {
    if grade.is_identity(lut.is_some()) {
        return src_bgra.to_vec();
    }
    let needs_linear_input = matches!(
        grade.transform,
        ColorViewTransform::AcesFilmic
            | ColorViewTransform::Agx
            | ColorViewTransform::Rec709
            | ColorViewTransform::LinearToSrgb
    );
    let mut out = vec![0u8; src_bgra.len()];

    out.par_chunks_mut(4096 * 4)
        .enumerate()
        .for_each(|(chunk_idx, out_chunk)| {
            let start_byte = chunk_idx * 4096 * 4;
            let count = out_chunk.len() / 4;
            for i in 0..count {
                let b_idx = i * 4;
                let s_idx = start_byte + b_idx;
                let mut r = src_bgra[s_idx + 2] as f32 / 255.0;
                let mut g = src_bgra[s_idx + 1] as f32 / 255.0;
                let mut b = src_bgra[s_idx] as f32 / 255.0;
                let a = src_bgra[s_idx + 3] as f32 / 255.0;

                if needs_linear_input {
                    r = srgb_to_linear_channel(r);
                    g = srgb_to_linear_channel(g);
                    b = srgb_to_linear_channel(b);
                }

                let d = evaluate_pixel_display([r, g, b, a], grade, lut);
                out_chunk[b_idx] = (d[2] * 255.0 + 0.5) as u8;
                out_chunk[b_idx + 1] = (d[1] * 255.0 + 0.5) as u8;
                out_chunk[b_idx + 2] = (d[0] * 255.0 + 0.5) as u8;
                out_chunk[b_idx + 3] = 255;
            }
        });

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates_3d_cube_lut_with_trilinear_interpolation() {
        // Simple 2x2x2 identity + R/B channel swap LUT
        let cube = r#"
# Test 3D LUT
TITLE "Swap RB"
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
0.0 0.0 0.0
0.0 0.0 1.0
0.0 1.0 0.0
0.0 1.0 1.0
1.0 0.0 0.0
1.0 0.0 1.0
1.0 1.0 0.0
1.0 1.0 1.0
"#;
        let lut = CubeLut::parse(cube, "fallback").unwrap();
        assert_eq!(lut.title, "Swap RB");
        let out = lut.apply([0.8, 0.4, 0.2]);
        assert!((out[0] - 0.2).abs() < 1e-4);
        assert!((out[1] - 0.4).abs() < 1e-4);
        assert!((out[2] - 0.8).abs() < 1e-4);
    }

    #[test]
    fn aces_and_agx_map_hdr_highlights_gracefully() {
        let hdr = [4.0, 2.0, 1.0, 1.0];
        let aces = evaluate_pixel_display(
            hdr,
            &GradeSettings {
                transform: ColorViewTransform::AcesFilmic,
                ..Default::default()
            },
            None,
        );
        let agx = evaluate_pixel_display(
            hdr,
            &GradeSettings {
                transform: ColorViewTransform::Agx,
                ..Default::default()
            },
            None,
        );
        for ch in 0..3 {
            assert!(aces[ch] > 0.5 && aces[ch] <= 1.0);
            assert!(agx[ch] > 0.5 && agx[ch] <= 1.0);
        }
        // Exposure +1 EV doubles linear luminance before clipping
        let mid_0 = evaluate_pixel_display(
            [0.18, 0.18, 0.18, 1.0],
            &GradeSettings {
                transform: ColorViewTransform::LinearToSrgb,
                ..Default::default()
            },
            None,
        );
        let mid_plus1 = evaluate_pixel_display(
            [0.18, 0.18, 0.18, 1.0],
            &GradeSettings {
                exposure_ev: 1.0,
                transform: ColorViewTransform::LinearToSrgb,
                ..Default::default()
            },
            None,
        );
        assert!(mid_plus1[0] > mid_0[0] + 0.12);
    }
}
