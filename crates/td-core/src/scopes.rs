/// Pure-Rust real-time video scopes (Histogram, Waveform Monitor, Vectorscope) & Pixel Inspector.
/// Each scope renders straight into a BGRA8 buffer ready for GPUI `RenderImage` display.

#[derive(Debug, Clone)]
pub struct PixelSample {
    pub x: u32,
    pub y: u32,
    /// Display 8-bit RGB+A after grade/color pipeline.
    pub display_rgba8: [u8; 4],
    /// Raw source float RGBA (true scene-linear HDR for EXR, normalized 0..1 for 8-bit).
    pub source_rgba_f32: [f32; 4],
    pub is_hdr_source: bool,
    pub luma: f32,
    pub hex: String,
}

#[derive(Debug, Clone)]
pub struct ScopeImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ViewerScopes {
    pub histogram: ScopeImage,
    pub waveform: ScopeImage,
    pub vectorscope: ScopeImage,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn blend_px(buf: &mut [u8], w: usize, h: usize, x: usize, y: usize, b: u8, g: u8, r: u8, add: bool) {
    if x >= w || y >= h {
        return;
    }
    let idx = (y * w + x) * 4;
    if add {
        buf[idx] = buf[idx].saturating_add(b);
        buf[idx + 1] = buf[idx + 1].saturating_add(g);
        buf[idx + 2] = buf[idx + 2].saturating_add(r);
        buf[idx + 3] = 255;
    } else {
        buf[idx] = b;
        buf[idx + 1] = g;
        buf[idx + 2] = r;
        buf[idx + 3] = 255;
    }
}

fn new_scope_canvas(w: usize, h: usize) -> Vec<u8> {
    let mut buf = vec![0u8; w * h * 4];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 22; // B
        px[1] = 20; // G
        px[2] = 20; // R
        px[3] = 255;
    }
    buf
}

fn draw_h_grid(buf: &mut [u8], w: usize, h: usize, y: usize, val: u8) {
    if y >= h {
        return;
    }
    for x in 0..w {
        let idx = (y * w + x) * 4;
        buf[idx] = val;
        buf[idx + 1] = val;
        buf[idx + 2] = val;
        buf[idx + 3] = 255;
    }
}

fn draw_v_grid(buf: &mut [u8], w: usize, h: usize, x: usize, val: u8) {
    if x >= w {
        return;
    }
    for y in 0..h {
        let idx = (y * w + x) * 4;
        buf[idx] = val;
        buf[idx + 1] = val;
        buf[idx + 2] = val;
        buf[idx + 3] = 255;
    }
}

/// Compute RGB+Luma Histogram, RGB/Luma Waveform Monitor, and Rec.709 Vectorscope from a display BGRA8 frame.
pub fn compute_viewer_scopes(bgra: &[u8], width: u32, height: u32) -> ViewerScopes {
    let w = width as usize;
    let h = height as usize;

    // Stride sampling keeps 4K/8K scope generation under ~2ms!
    let step_x = (w / 320).max(1);
    let step_y = (h / 240).max(1);

    let mut hist_r = [0u32; 256];
    let mut hist_g = [0u32; 256];
    let mut hist_b = [0u32; 256];
    let mut hist_y = [0u32; 256];

    const WF_W: usize = 256;
    const WF_H: usize = 128;
    let mut wf_r = vec![0u32; WF_W * WF_H];
    let mut wf_g = vec![0u32; WF_W * WF_H];
    let mut wf_b = vec![0u32; WF_W * WF_H];

    const VS_SIZE: usize = 176;
    let mut vs_r = vec![0u32; VS_SIZE * VS_SIZE];
    let mut vs_g = vec![0u32; VS_SIZE * VS_SIZE];
    let mut vs_b = vec![0u32; VS_SIZE * VS_SIZE];

    if w > 0 && h > 0 && bgra.len() >= w * h * 4 {
        let vs_half = (VS_SIZE as f32) * 0.5;
        let vs_radius = vs_half - 10.0;

        for y in (0..h).step_by(step_y) {
            let row_base = y * w * 4;
            for x in (0..w).step_by(step_x) {
                let idx = row_base + x * 4;
                let b = bgra[idx];
                let g = bgra[idx + 1];
                let r = bgra[idx + 2];

                let rf = r as f32 / 255.0;
                let gf = g as f32 / 255.0;
                let bf = b as f32 / 255.0;
                let yf = (0.2126 * rf + 0.7152 * gf + 0.0722 * bf).clamp(0.0, 1.0);
                let yi = (yf * 255.0) as usize;

                hist_r[r as usize] += 1;
                hist_g[g as usize] += 1;
                hist_b[b as usize] += 1;
                hist_y[yi] += 1;

                // Waveform coordinates
                let wx = (x * WF_W) / w.max(1);
                let wy_r = WF_H - 1 - ((r as usize * (WF_H - 1)) / 255);
                let wy_g = WF_H - 1 - ((g as usize * (WF_H - 1)) / 255);
                let wy_b = WF_H - 1 - ((b as usize * (WF_H - 1)) / 255);
                wf_r[wy_r * WF_W + wx] += 1;
                wf_g[wy_g * WF_W + wx] += 1;
                wf_b[wy_b * WF_W + wx] += 1;

                // Rec.709 Cb / Cr for Vectorscope (-0.5..+0.5)
                let cb = -0.1146 * rf - 0.3854 * gf + 0.5000 * bf;
                let cr = 0.5000 * rf - 0.4542 * gf - 0.0458 * bf;
                let vx = (vs_half + cb * 2.0 * vs_radius).round() as isize;
                let vy = (vs_half - cr * 2.0 * vs_radius).round() as isize;
                if vx >= 0 && vx < VS_SIZE as isize && vy >= 0 && vy < VS_SIZE as isize {
                    let vidx = (vy as usize) * VS_SIZE + (vx as usize);
                    vs_r[vidx] += r as u32;
                    vs_g[vidx] += g as u32;
                    vs_b[vidx] += b as u32;
                }
            }
        }
    }

    // 1. Render Histogram (256 x 120)
    const HIST_W: usize = 256;
    const HIST_H: usize = 120;
    let mut hist_buf = new_scope_canvas(HIST_W, HIST_H);
    for frac in [0.25, 0.5, 0.75] {
        draw_h_grid(&mut hist_buf, HIST_W, HIST_H, (HIST_H as f32 * frac) as usize, 40);
        draw_v_grid(&mut hist_buf, HIST_W, HIST_H, (HIST_W as f32 * frac) as usize, 40);
    }
    // Ignore extreme 0 and 255 spikes slightly for normalization so midtones remain readable
    let max_bin = (1..255)
        .map(|i| hist_r[i].max(hist_g[i]).max(hist_b[i]).max(hist_y[i]))
        .max()
        .unwrap_or(1)
        .max(1) as f32;

    for x in 0..HIST_W {
        let hr = ((hist_r[x] as f32 / max_bin).sqrt().min(1.0) * (HIST_H - 4) as f32) as usize;
        let hg = ((hist_g[x] as f32 / max_bin).sqrt().min(1.0) * (HIST_H - 4) as f32) as usize;
        let hb = ((hist_b[x] as f32 / max_bin).sqrt().min(1.0) * (HIST_H - 4) as f32) as usize;
        let hy = ((hist_y[x] as f32 / max_bin).sqrt().min(1.0) * (HIST_H - 4) as f32) as usize;

        for dy in 0..hr {
            blend_px(&mut hist_buf, HIST_W, HIST_H, x, HIST_H - 1 - dy, 0, 0, 145, true);
        }
        for dy in 0..hg {
            blend_px(&mut hist_buf, HIST_W, HIST_H, x, HIST_H - 1 - dy, 0, 145, 0, true);
        }
        for dy in 0..hb {
            blend_px(&mut hist_buf, HIST_W, HIST_H, x, HIST_H - 1 - dy, 165, 0, 0, true);
        }
        if hy > 0 {
            blend_px(
                &mut hist_buf,
                HIST_W,
                HIST_H,
                x,
                HIST_H - 1 - hy,
                210,
                210,
                210,
                false,
            );
        }
    }

    // 2. Render RGB Waveform (256 x 128)
    let mut wf_buf = new_scope_canvas(WF_W, WF_H);
    for ire in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let y = ((1.0 - ire) * (WF_H - 1) as f32) as usize;
        draw_h_grid(&mut wf_buf, WF_W, WF_H, y, 42);
    }
    let wf_max = wf_r
        .iter()
        .chain(wf_g.iter())
        .chain(wf_b.iter())
        .copied()
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let wf_scale = 255.0 / (wf_max.ln_1p().max(0.5));
    for y in 0..WF_H {
        for x in 0..WF_W {
            let i = y * WF_W + x;
            let vr = ((wf_r[i] as f32).ln_1p() * wf_scale).min(255.0) as u8;
            let vg = ((wf_g[i] as f32).ln_1p() * wf_scale).min(255.0) as u8;
            let vb = ((wf_b[i] as f32).ln_1p() * wf_scale).min(255.0) as u8;
            if vr > 0 || vg > 0 || vb > 0 {
                blend_px(&mut wf_buf, WF_W, WF_H, x, y, vb, vg, vr, true);
            }
        }
    }

    // 3. Render Vectorscope (176 x 176)
    let mut vs_buf = new_scope_canvas(VS_SIZE, VS_SIZE);
    let center = (VS_SIZE as f32) * 0.5;
    let radius = center - 10.0;
    // Draw outer circle + crosshairs + I-line (skin tone indicator)
    for deg in 0..360 {
        let rad = (deg as f32).to_radians();
        let cx = (center + rad.cos() * radius).round() as usize;
        let cy = (center + rad.sin() * radius).round() as usize;
        blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, cx, cy, 62, 62, 62, false);
        let cx2 = (center + rad.cos() * (radius * 0.5)).round() as usize;
        let cy2 = (center + rad.sin() * (radius * 0.5)).round() as usize;
        blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, cx2, cy2, 42, 42, 42, false);
    }
    draw_h_grid(&mut vs_buf, VS_SIZE, VS_SIZE, VS_SIZE / 2, 42);
    draw_v_grid(&mut vs_buf, VS_SIZE, VS_SIZE, VS_SIZE / 2, 42);

    // Skin-tone / I-line (~123 degrees from +Cb axis)
    let skin_angle = (-57.0_f32).to_radians();
    for step in 0..(radius as usize) {
        let sx = (center - skin_angle.sin() * step as f32).round() as usize;
        let sy = (center - skin_angle.cos() * step as f32).round() as usize;
        blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, sx, sy, 55, 85, 115, false);
    }

    // 6 broadcast Rec.709 color target markers (R, Mg, B, Cy, G, Yl at 75% saturation)
    let targets: [([f32; 3], [u8; 3]); 6] = [
        ([0.75, 0.0, 0.0], [60, 60, 220]),    // Red
        ([0.75, 0.0, 0.75], [210, 60, 210]),  // Magenta
        ([0.0, 0.0, 0.75], [220, 80, 60]),    // Blue
        ([0.0, 0.75, 0.75], [210, 210, 60]),  // Cyan
        ([0.0, 0.75, 0.0], [60, 220, 60]),    // Green
        ([0.75, 0.75, 0.0], [60, 220, 220]),  // Yellow
    ];
    for ([tr, tg, tb], [bb, bg, br]) in targets {
        let cb = -0.1146 * tr - 0.3854 * tg + 0.5000 * tb;
        let cr = 0.5000 * tr - 0.4542 * tg - 0.0458 * tb;
        let tx = (center + cb * 2.0 * radius).round() as usize;
        let ty = (center - cr * 2.0 * radius).round() as usize;
        for d in -3isize..=3 {
            let x1 = (tx as isize + d).max(0) as usize;
            let y1 = (ty as isize - 3).max(0) as usize;
            let y2 = (ty as isize + 3).max(0) as usize;
            blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, x1, y1, bb, bg, br, false);
            blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, x1, y2, bb, bg, br, false);
            let y3 = (ty as isize + d).max(0) as usize;
            let x_l = (tx as isize - 3).max(0) as usize;
            let x_r = (tx as isize + 3).max(0) as usize;
            blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, x_l, y3, bb, bg, br, false);
            blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, x_r, y3, bb, bg, br, false);
        }
    }

    // Plot chroma cloud
    let vs_max = vs_r
        .iter()
        .chain(vs_g.iter())
        .chain(vs_b.iter())
        .copied()
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let vs_gain = 255.0 / vs_max.ln_1p().max(1.0);
    for y in 0..VS_SIZE {
        for x in 0..VS_SIZE {
            let i = y * VS_SIZE + x;
            let sr = vs_r[i];
            let sg = vs_g[i];
            let sb = vs_b[i];
            if sr > 0 || sg > 0 || sb > 0 {
                let r = ((sr as f32).ln_1p() * vs_gain).min(255.0) as u8;
                let g = ((sg as f32).ln_1p() * vs_gain).min(255.0) as u8;
                let b = ((sb as f32).ln_1p() * vs_gain).min(255.0) as u8;
                blend_px(&mut vs_buf, VS_SIZE, VS_SIZE, x, y, b, g, r, true);
            }
        }
    }

    ViewerScopes {
        histogram: ScopeImage {
            width: HIST_W as u32,
            height: HIST_H as u32,
            bgra: hist_buf,
        },
        waveform: ScopeImage {
            width: WF_W as u32,
            height: WF_H as u32,
            bgra: wf_buf,
        },
        vectorscope: ScopeImage {
            width: VS_SIZE as u32,
            height: VS_SIZE as u32,
            bgra: vs_buf,
        },
    }
}

/// Sample exact display + source pixel values at `(x, y)`.
pub fn sample_pixel(
    display_bgra: &[u8],
    source_rgba_f32: Option<&[f32]>,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
) -> Option<PixelSample> {
    if width == 0 || height == 0 || x >= width || y >= height {
        return None;
    }
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    if idx + 3 >= display_bgra.len() {
        return None;
    }
    let b = display_bgra[idx];
    let g = display_bgra[idx + 1];
    let r = display_bgra[idx + 2];
    let a = display_bgra[idx + 3];

    let (source_rgba_f32, is_hdr_source) = match source_rgba_f32 {
        Some(fbuf) if idx + 3 < fbuf.len() => (
            [fbuf[idx], fbuf[idx + 1], fbuf[idx + 2], fbuf[idx + 3]],
            true,
        ),
        _ => (
            [
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            ],
            false,
        ),
    };

    let luma = 0.2126 * source_rgba_f32[0]
        + 0.7152 * source_rgba_f32[1]
        + 0.0722 * source_rgba_f32[2];

    Some(PixelSample {
        x,
        y,
        display_rgba8: [r, g, b, a],
        source_rgba_f32,
        is_hdr_source,
        luma,
        hex: format!("#{r:02X}{g:02X}{b:02X}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_scopes_and_samples_hdr_pixel() {
        // 16x16 frame with bright orange pixels
        let mut bgra = Vec::with_capacity(16 * 16 * 4);
        let mut hdr = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            bgra.extend_from_slice(&[40, 140, 240, 255]); // BGRA
            hdr.extend_from_slice(&[2.5, 0.8, 0.1, 1.0]); // Linear HDR RGBA
        }

        let scopes = compute_viewer_scopes(&bgra, 16, 16);
        assert_eq!(scopes.histogram.bgra.len(), 256 * 120 * 4);
        assert_eq!(scopes.waveform.bgra.len(), 256 * 128 * 4);
        assert_eq!(scopes.vectorscope.bgra.len(), 176 * 176 * 4);

        let sample = sample_pixel(&bgra, Some(&hdr), 16, 16, 4, 4).unwrap();
        assert_eq!(sample.hex, "#F08C28");
        assert!(sample.is_hdr_source);
        assert!((sample.source_rgba_f32[0] - 2.5).abs() < 1e-5);
    }
}
