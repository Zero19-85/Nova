//! NVENC preset / adaptive-quantisation benchmark at the Xbox's 4K120 HDR10
//! settings. A live diagnostic, not a unit test: it needs the NVIDIA GPU.
//!
//! ```text
//! cargo test -p nova-server --release --lib encode_bench -- --ignored --nocapture
//! ```
//!
//! `NOVA_BENCH_CONFIGS="1:off,4:spatial"` limits the run to the listed
//! `preset:aq` pairs (aq = off | spatial | temporal | both).
//! `NOVA_BENCH_STILL_DUPS=900` lengthens the still test (default 240), which
//! is what shows the intra-refresh sweep: its first wave starts ~300 frames
//! after a keyframe, so it cannot affect post-keyframe convergence.
//!
//! **Results on the RTX 5070, driver 621.47 (2026-12-10)** — see CLAUDE.md
//! "NVENC preset and AQ benchmark" for the table and the decision.
//!
//! **What it measures, per configuration**
//!
//! - **Time**: wall time of `Encoder::encode_frame` — colour conversion,
//!   NVENC and the bitstream lock, the span the capture thread blocks on —
//!   over 600 panning frames paced at 120 fps like the capture loop. Against
//!   the 8.33 ms frame budget.
//! - **Quality**: NVENC's reconstructed frames (what a decoder displays, see
//!   `SetReconOutput` in the shim) against the encoder's own P010 input, as
//!   10-bit luma PSNR and SSIM per region of a synthetic test card, plus
//!   chroma PSNR. Sharpness lives in the text and texture regions, banding in
//!   the sky and shadow gradients.
//! - **Still convergence**: after motion and a still second, a keyframe on
//!   the still picture (the 🧊 still-screen keyframe), then duplicates — how
//!   many frames until three in a row come out under budget/32, which is
//!   `StaticRefine`'s convergence test in lib.rs.
//!
//! The test card is synthetic so that runs are reproducible: wide gradients,
//! a near-black shadow ramp, 1-px text on dark and light backgrounds, a
//! multi-octave noise texture, and bright HDR highlights up to 1000 nits. It
//! is harder than a desktop and easier than film grain; read the numbers as
//! differences between configurations, not as absolute picture quality.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};

use crate::config::{AQ_SPATIAL, AQ_TEMPORAL};
use crate::encoder::{self, Codec, Encoder, EncoderConfig};

const W: u32 = 3840;
const H: u32 = 2160;
const FPS: i32 = 120;
/// The Xbox 4K120 HDR10 preset's negotiated ceiling (nova.log: `NVENC READY
/// (hevc/HDR10/Main10 @ 3840x2160, 83488 Kbps, 120 fps)`).
const KBPS: i32 = 83_488;
/// Pan speed: 7 px/frame = 840 px/s, a brisk camera pan at 120 fps.
const PAN_DX: u32 = 7;
const CANVAS_W: u32 = W * 2;

const TIMING_FRAMES: usize = 600;
const TIMING_WARMUP: usize = 10;
const QUALITY_FRAMES: usize = 200;
const QUALITY_FROM: usize = 40;
const QUALITY_EVERY: usize = 8;
const STILL_DUPS: usize = 240;

/// Rows of the test card, in frame coordinates (the pan is horizontal only).
const REGIONS: [(&str, u32, u32); 5] = [
    ("sky", 0, 540),
    ("shadow", 540, 810),
    ("text", 810, 1215),
    ("texture", 1215, 1620),
    ("hdr", 1620, 2160),
];

// ── Test card ──────────────────────────────────────────────────────────────

fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

fn hash2(x: u32, y: u32, seed: u32) -> u32 {
    hash(x.wrapping_mul(0x9e37_79b9) ^ hash(y.wrapping_add(seed.wrapping_mul(0x85eb_ca6b))))
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / (1u32 << 24) as f32
}

/// Bilinear value noise in [0, 1] with lattice spacing `cell` pixels.
fn value_noise(x: u32, y: u32, cell: u32, seed: u32) -> f32 {
    let (cx, cy) = (x / cell, y / cell);
    let fx = (x % cell) as f32 / cell as f32;
    let fy = (y % cell) as f32 / cell as f32;
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let v = |i: u32, j: u32| unit(hash2(cx + i, cy + j, seed));
    let top = v(0, 0) + (v(1, 0) - v(0, 0)) * sx;
    let bottom = v(0, 1) + (v(1, 1) - v(0, 1)) * sx;
    top + (bottom - top) * sy
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// One pixel of the canvas, linear scRGB (1.0 = 80 nits; SDR white in an HDR
/// session is 3.5 = 280 nits, Nova's `sdr_white_nits` default).
fn card_pixel(x: u32, y: u32) -> [f32; 3] {
    let t = x as f32 / CANVAS_W as f32;
    match y {
        // Sky: a wide two-axis gradient, 40-280 nits with a hue shift.
        0..=539 => {
            let s = y as f32 / 540.0;
            let c = lerp3([0.25, 0.45, 1.10], [1.60, 0.90, 0.40], (0.7 * t + 0.3 * s).min(1.0));
            let k = 0.9 + 0.6 * (1.0 - s);
            [c[0] * k, c[1] * k, c[2] * k]
        }
        // Shadow: a near-black ramp, 0.2-9 nits — where 10-bit PQ banding shows.
        540..=809 => {
            let s = (y - 540) as f32 / 270.0;
            let l = 0.003 + 0.10 * t.powf(1.5) + 0.01 * s;
            [l * 0.9, l * 0.95, l]
        }
        // Text: 1-px glyphs on 8x16 cells, light-on-dark then dark-on-light.
        810..=1214 => {
            let dark_bg = y < 1012;
            let (cx, cy) = (x / 8, (y - 810) / 16);
            let (gx, gy) = (x % 8, (y - 810) % 16);
            let h = hash2(cx, cy, 7);
            let ink = h % 7 != 0 && (1..=5).contains(&gx) && (4..=12).contains(&gy)
                && (hash2(cx * 64 + gx, cy * 64 + gy, h) & 3) == 0;
            let (bg, fg) = if dark_bg { (0.15, 3.5) } else { (3.5, 0.10) };
            let l = if ink { fg } else { bg };
            [l, l, l]
        }
        // Texture: four octaves of value noise, foliage-like.
        1215..=1619 => {
            let n = 0.4 * value_noise(x, y, 32, 1) + 0.3 * value_noise(x, y, 12, 2)
                + 0.2 * value_noise(x, y, 5, 3) + 0.1 * value_noise(x, y, 2, 4);
            let k = 0.2 + 2.2 * n;
            [0.35 * k, 0.65 * k, 0.22 * k]
        }
        // HDR: textured grey with 1000-nit discs and 480-nit hard-edged bars.
        _ => {
            let base = 1.0 * (0.85 + 0.3 * value_noise(x, y, 16, 5));
            let (lx, ly) = (x / 256, (y - 1620) / 180);
            let h = hash2(lx, ly, 9);
            let (ox, oy) = (lx * 256 + 128, (y - 1620) / 180 * 180 + 1620 + 90);
            let r = 10.0 + (h % 31) as f32;
            let d = ((x as f32 - ox as f32).powi(2) + (y as f32 - oy as f32).powi(2)).sqrt();
            if h % 3 == 0 && d < r {
                let e = ((r - d) / 2.0).min(1.0);
                let l = base + (12.5 - base) * e;
                return [l, l * 0.97, l * 0.9];
            }
            if h % 3 == 1 && (x % 256) >= 40 && (x % 256) < 60 && (y % 180) < 150 {
                return [6.0, 6.0, 6.0];
            }
            [base, base, base * 1.03]
        }
    }
}

/// The busy scenario replaces the texture band with one of these each frame,
/// so that band is never predictable from the last picture (foliage in wind,
/// film grain, particles). The rest of the card keeps panning. This is what
/// puts the encoder under rate pressure; the plain card fits in ~6% of the
/// per-frame budget and so says little about how bits are shared out.
const BUSY_Y0: u32 = 1215;
const BUSY_Y1: u32 = 1620;
const BUSY_VARIANTS: u32 = 8;

fn make_busy(device: &ID3D11Device) -> Vec<ID3D11Texture2D> {
    let h = BUSY_Y1 - BUSY_Y0;
    (0..BUSY_VARIANTS)
        .map(|k| {
            let mut px = vec![0u16; (W * h * 4) as usize];
            for y in 0..h {
                for x in 0..W {
                    let s = 100 + k * 10;
                    let n = 0.4 * value_noise(x, y, 24, s) + 0.3 * value_noise(x, y, 9, s + 1)
                        + 0.2 * value_noise(x, y, 4, s + 2) + 0.1 * value_noise(x, y, 2, s + 3);
                    let l = 0.2 + 2.2 * n;
                    let i = ((y * W + x) * 4) as usize;
                    px[i] = f32_to_f16(0.35 * l);
                    px[i + 1] = f32_to_f16(0.65 * l);
                    px[i + 2] = f32_to_f16(0.22 * l);
                    px[i + 3] = f32_to_f16(1.0);
                }
            }
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr().cast(), SysMemPitch: W * 8, SysMemSlicePitch: 0 };
            texture(device, W, h, Some(&init))
        })
        .collect()
}

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    let half = sign as u32 | ((exp as u32) << 10) | (mant >> 13);
    // Round to nearest; a carry into the exponent is the correct result.
    (half + ((mant >> 12) & 1)) as u16
}

fn make_canvas(device: &ID3D11Device) -> ID3D11Texture2D {
    let mut px = vec![0u16; (CANVAS_W * H * 4) as usize];
    for y in 0..H {
        for x in 0..CANVAS_W {
            let c = card_pixel(x, y);
            let i = ((y * CANVAS_W + x) * 4) as usize;
            px[i] = f32_to_f16(c[0]);
            px[i + 1] = f32_to_f16(c[1]);
            px[i + 2] = f32_to_f16(c[2]);
            px[i + 3] = f32_to_f16(1.0);
        }
    }
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: px.as_ptr().cast(),
        SysMemPitch: CANVAS_W * 8,
        SysMemSlicePitch: 0,
    };
    texture(device, CANVAS_W, H, Some(&init))
}

fn texture(device: &ID3D11Device, width: u32, height: u32, init: Option<&D3D11_SUBRESOURCE_DATA>) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: 0,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, init.map(|d| d as *const _), Some(&mut tex)) }
        .expect("CreateTexture2D");
    tex.expect("texture")
}

// ── Scoring ────────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
struct Quality {
    /// Per region: (sum of squared error, samples, sum of block SSIM, blocks).
    regions: [(f64, f64, f64, f64); 5],
    y_sse: f64,
    y_n: f64,
    uv_sse: f64,
    uv_n: f64,
}

fn psnr(sse: f64, n: f64) -> f64 {
    if sse == 0.0 { return 99.0; }
    10.0 * (1023.0f64 * 1023.0 / (sse / n)).log10()
}

impl Quality {
    fn add(&mut self, src: &[u16], rec: &[u16]) {
        let (w, h) = (W as usize, H as usize);
        let y10 = |v: u16| (v >> 6) as f64;
        for (r, &(_, y0, y1)) in REGIONS.iter().enumerate() {
            let (mut sse, mut n) = (0.0, 0.0);
            for y in y0 as usize..y1 as usize {
                for x in 0..w {
                    let d = y10(src[y * w + x]) - y10(rec[y * w + x]);
                    sse += d * d;
                    n += 1.0;
                }
            }
            // SSIM on non-overlapping 8x8 luma blocks.
            let (c1, c2) = ((0.01f64 * 1023.0).powi(2), (0.03f64 * 1023.0).powi(2));
            let (mut ssim, mut blocks) = (0.0, 0.0);
            for by in (y0 as usize..y1 as usize - 7).step_by(8) {
                for bx in (0..w - 7).step_by(8) {
                    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0, 0.0, 0.0, 0.0, 0.0);
                    for yy in by..by + 8 {
                        for xx in bx..bx + 8 {
                            let a = y10(src[yy * w + xx]);
                            let b = y10(rec[yy * w + xx]);
                            sa += a; sb += b; saa += a * a; sbb += b * b; sab += a * b;
                        }
                    }
                    let (ma, mb) = (sa / 64.0, sb / 64.0);
                    let va = saa / 64.0 - ma * ma;
                    let vb = sbb / 64.0 - mb * mb;
                    let cov = sab / 64.0 - ma * mb;
                    ssim += ((2.0 * ma * mb + c1) * (2.0 * cov + c2))
                        / ((ma * ma + mb * mb + c1) * (va + vb + c2));
                    blocks += 1.0;
                }
            }
            let e = &mut self.regions[r];
            e.0 += sse; e.1 += n; e.2 += ssim; e.3 += blocks;
            self.y_sse += sse;
            self.y_n += n;
        }
        let uv = w * h;
        for i in uv..uv + uv / 2 {
            let d = y10(src[i]) - y10(rec[i]);
            self.uv_sse += d * d;
            self.uv_n += 1.0;
        }
    }
}

// ── Runs ───────────────────────────────────────────────────────────────────

struct Bench {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    canvas: ID3D11Texture2D,
    frame: ID3D11Texture2D,
    /// Busy variants of the texture band, one per frame in rotation.
    busy: Vec<ID3D11Texture2D>,
    busy_on: bool,
    out: Vec<u8>,
}

impl Bench {
    fn show(&self, offset: u32) {
        let b = D3D11_BOX { left: offset, top: 0, front: 0, right: offset + W, bottom: H, back: 1 };
        unsafe { self.ctx.CopySubresourceRegion(&self.frame, 0, 0, 0, 0, &self.canvas, 0, Some(&b as *const _)) };
        if self.busy_on {
            // A new, unpredictable texture band every frame: rate pressure.
            let v = &self.busy[(offset / PAN_DX) as usize % self.busy.len()];
            let bb = D3D11_BOX { left: 0, top: 0, front: 0, right: W, bottom: BUSY_Y1 - BUSY_Y0, back: 1 };
            unsafe { self.ctx.CopySubresourceRegion(&self.frame, 0, 0, BUSY_Y0, 0, v, 0, Some(&bb as *const _)) };
        }
    }

    fn encoder(&self, preset: i32, aq: i32, intra_refresh: bool, recon: bool) -> Encoder {
        encoder::set_encoder_tuning(preset, aq, 0);
        encoder::set_intra_refresh_allowed(intra_refresh);
        encoder::set_ltr_allowed(false);
        encoder::set_deep_dpb_authorized(false);
        encoder::set_bench_recon_output(recon);
        let cfg = EncoderConfig { width: W as i32, height: H as i32, fps: FPS, bitrate_kbps: KBPS,
                                  codec: Codec::Hevc, is_hdr: true };
        let enc = Encoder::new(&self.device, cfg).expect("Encoder::new");
        encoder::set_bench_recon_output(false);
        enc
    }
}

struct Timing {
    ms: Vec<f64>,
    bytes: Vec<usize>,
    qp: Vec<u32>,
}

fn timing_pass(b: &mut Bench, preset: i32, aq: i32) -> Timing {
    let mut enc = b.encoder(preset, aq, true, false);
    let slot = Duration::from_secs_f64(1.0 / FPS as f64);
    let mut deadline = Instant::now() + slot;
    let mut t = Timing { ms: vec![], bytes: vec![], qp: vec![] };
    for i in 0..TIMING_FRAMES {
        b.show(i as u32 * PAN_DX);
        let start = Instant::now();
        let n = enc.encode_frame(&b.frame, &mut b.out, i as u64 + 1);
        let took = start.elapsed();
        assert!(n > 0, "encode_frame returned {n}");
        if i >= TIMING_WARMUP {
            t.ms.push(took.as_secs_f64() * 1000.0);
            t.bytes.push(n as usize);
            t.qp.push(encoder::last_frame_avg_qp());
        }
        // Pace like the capture loop: sleep to ~1 ms before the slot, then spin.
        let now = Instant::now();
        if deadline > now + Duration::from_millis(1) {
            std::thread::sleep(deadline - now - Duration::from_millis(1));
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        deadline += slot;
    }
    enc.cleanup();
    t
}

fn quality_pass(b: &mut Bench, preset: i32, aq: i32) -> Option<Quality> {
    let mut enc = b.encoder(preset, aq, true, true);
    let plane = (W * H * 3 / 2) as usize;
    let (mut src, mut rec) = (vec![0u16; plane], vec![0u16; plane]);
    let mut q = Quality::default();
    for i in 0..QUALITY_FRAMES {
        b.show(i as u32 * PAN_DX);
        let n = enc.encode_frame(&b.frame, &mut b.out, i as u64 + 1);
        assert!(n > 0, "encode_frame returned {n}");
        if i >= QUALITY_FROM && (i - QUALITY_FROM) % QUALITY_EVERY == 0 {
            let r = encoder::bench_read_planes(&mut src, &mut rec);
            if r != 0 {
                println!("   quality: no reconstructed frames (BenchReadPlanes {r}) — skipped");
                enc.cleanup();
                return None;
            }
            q.add(&src, &rec);
        }
    }
    enc.cleanup();
    Some(q)
}

/// Motion, a still second, a keyframe on the still picture, then duplicates.
/// Returns the duplicate sizes after that keyframe.
fn still_pass(b: &mut Bench, preset: i32, aq: i32, intra_refresh: bool) -> Vec<usize> {
    let mut enc = b.encoder(preset, aq, intra_refresh, false);
    let mut idx = 1u64;
    let mut encode = |b: &mut Bench, enc: &Encoder| {
        let n = enc.encode_frame(&b.frame, &mut b.out, idx);
        idx += 1;
        assert!(n > 0, "encode_frame returned {n}");
        n as usize
    };
    for i in 0..60 {
        b.show(i * PAN_DX);
        encode(b, &enc);
    }
    for _ in 0..120 {
        encode(b, &enc);
    }
    enc.request_idr();
    let _idr = encode(b, &enc);
    let dups = std::env::var("NOVA_BENCH_STILL_DUPS").ok().and_then(|v| v.parse().ok()).unwrap_or(STILL_DUPS).max(120);
    let sizes = (0..dups).map(|_| encode(b, &enc)).collect();
    enc.cleanup();
    sizes
}

/// Does a still picture stay still on the client? Duplicates 100..=116 after
/// the keyframe, scored from their reconstructions: how many luma samples
/// change from one duplicate to the next (shimmer a viewer can see on a still
/// screen), and the picture's PSNR against the source by then.
struct Shimmer {
    changed_per_dup: f64,
    max_step: u16,
    psnr: f64,
}

fn shimmer_pass(b: &mut Bench, preset: i32, aq: i32) -> Option<Shimmer> {
    let mut enc = b.encoder(preset, aq, true, true);
    let mut idx = 1u64;
    let plane = (W * H * 3 / 2) as usize;
    let (mut src, mut prev, mut cur) = (vec![0u16; plane], vec![0u16; plane], vec![0u16; plane]);
    let ny = (W * H) as usize;
    let (mut changed, mut steps, mut max_step) = (0usize, 0usize, 0u16);
    let mut have_prev = false;
    for i in 0..(60 + 120 + 1 + 116) {
        if i < 60 {
            b.show(i * PAN_DX);
        }
        if i == 180 {
            enc.request_idr();
        }
        let n = enc.encode_frame(&b.frame, &mut b.out, idx);
        idx += 1;
        assert!(n > 0, "encode_frame returned {n}");
        let dup = i as i64 - 180;
        if dup >= 100 {
            if encoder::bench_read_planes(&mut src, &mut cur) != 0 {
                enc.cleanup();
                return None;
            }
            if have_prev {
                for k in 0..ny {
                    let d = (cur[k] >> 6).abs_diff(prev[k] >> 6);
                    if d != 0 {
                        changed += 1;
                        max_step = max_step.max(d);
                    }
                }
                steps += 1;
            }
            std::mem::swap(&mut prev, &mut cur);
            have_prev = true;
        }
    }
    enc.cleanup();
    let mut q = Quality::default();
    q.add(&src, &prev);
    Some(Shimmer { changed_per_dup: changed as f64 / steps as f64, max_step, psnr: psnr(q.y_sse, q.y_n) })
}

fn converged_at(sizes: &[usize]) -> Option<usize> {
    let limit = (KBPS as usize * 1000 / 8) / FPS as usize / 32;
    let mut run = 0;
    for (i, &s) in sizes.iter().enumerate() {
        run = if s <= limit { run + 1 } else { 0 };
        if run == 3 {
            return Some(i + 1);
        }
    }
    None
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn aq_name(aq: i32) -> &'static str {
    match aq {
        0 => "off",
        AQ_SPATIAL => "spatial",
        AQ_TEMPORAL => "temporal",
        _ => "both",
    }
}

fn configs() -> Vec<(i32, i32)> {
    if let Ok(list) = std::env::var("NOVA_BENCH_CONFIGS") {
        return list
            .split(',')
            .filter_map(|c| {
                let (p, a) = c.trim().split_once(':')?;
                let aq = match a.trim() {
                    "off" => 0,
                    "spatial" => AQ_SPATIAL,
                    "temporal" => AQ_TEMPORAL,
                    "both" => AQ_SPATIAL | AQ_TEMPORAL,
                    _ => return None,
                };
                Some((p.trim().parse().ok()?, aq))
            })
            .collect();
    }
    vec![
        (1, 0), (2, 0), (3, 0), (4, 0),
        (1, AQ_SPATIAL), (2, AQ_SPATIAL), (3, AQ_SPATIAL), (4, AQ_SPATIAL),
        (1, AQ_TEMPORAL), (4, AQ_TEMPORAL), (1, AQ_SPATIAL | AQ_TEMPORAL), (4, AQ_SPATIAL | AQ_TEMPORAL),
    ]
}

#[test]
#[ignore = "needs the NVIDIA GPU; run with --release --ignored --nocapture"]
fn encode_bench() {
    let device = crate::capture::WgcCapturer::create_d3d11_device().expect("D3D11 device");
    let ctx = unsafe { device.GetImmediateContext() }.expect("immediate context");
    let t0 = Instant::now();
    let canvas = make_canvas(&device);
    let frame = texture(&device, W, H, None);
    let busy = make_busy(&device);
    println!("test card built in {:.1} s", t0.elapsed().as_secs_f64());
    let mut b = Bench { device, ctx, canvas, frame, busy, busy_on: false, out: vec![0u8; 8 << 20] };

    let budget_ms = 1000.0 / FPS as f64;
    let mut rows = Vec::new();
    let mut shimmer = Vec::new();
    for (preset, aq) in configs() {
        let label = format!("P{preset} AQ {}", aq_name(aq));
        println!("== {label}");
        b.busy_on = false;
        let t = timing_pass(&mut b, preset, aq);
        let q = quality_pass(&mut b, preset, aq);
        b.busy_on = true;
        let tb = timing_pass(&mut b, preset, aq);
        let qb = quality_pass(&mut b, preset, aq);
        b.busy_on = false;
        let still = still_pass(&mut b, preset, aq, true);
        let still_off = still_pass(&mut b, preset, aq, false);
        shimmer.push(shimmer_pass(&mut b, preset, aq));
        rows.push((label, [(t, q), (tb, qb)], still, still_off));
    }

    println!("\n4K120 HEVC Main10 HDR10, CBR {KBPS} Kbps, 4-frame VBV, panning {PAN_DX} px/frame");
    for (s, scenario) in ["PLAIN pan", "BUSY pan (texture band new every frame)"].iter().enumerate() {
        println!("\n### {scenario}");
        println!("TIME (ms per encode_frame, {} paced frames; budget {budget_ms:.2})", TIMING_FRAMES - TIMING_WARMUP);
        println!("{:<22} {:>6} {:>6} {:>6} {:>6} {:>6} {:>5}  {:>8} {:>6}",
                 "config", "mean", "p50", "p99", "p99.9", "max", ">bud", "KB/frame", "avgQP");
        for (label, runs, _, _) in &rows {
            let t = &runs[s].0;
            let mut v = t.ms.clone();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mean = v.iter().sum::<f64>() / v.len() as f64;
            let over = v.iter().filter(|&&x| x > budget_ms).count();
            let kb = t.bytes.iter().sum::<usize>() as f64 / t.bytes.len() as f64 / 1024.0;
            let qp = t.qp.iter().map(|&q| q as f64).sum::<f64>() / t.qp.len() as f64;
            println!("{label:<22} {mean:>6.2} {:>6.2} {:>6.2} {:>6.2} {:>6.2} {over:>5}  {kb:>8.1} {qp:>6.1}",
                     pct(&v, 0.5), pct(&v, 0.99), pct(&v, 0.999), v[v.len() - 1]);
        }
        println!("QUALITY (10-bit luma PSNR dB / SSIM per region; chroma PSNR; {} sampled frames)",
                 (QUALITY_FRAMES - QUALITY_FROM).div_ceil(QUALITY_EVERY));
        print!("{:<22}", "config");
        for (name, _, _) in REGIONS { print!(" {name:>14}"); }
        println!(" {:>8} {:>8}", "Y all", "UV");
        for (label, runs, _, _) in &rows {
            print!("{label:<22}");
            match &runs[s].1 {
                None => println!(" (no reconstructed frames)"),
                Some(q) => {
                    for r in &q.regions {
                        print!(" {:>7.2}/{:.4}", psnr(r.0, r.1), r.2 / r.3);
                    }
                    println!(" {:>8.2} {:>8.2}", psnr(q.y_sse, q.y_n), psnr(q.uv_sse, q.uv_n));
                }
            }
        }
    }

    let limit = (KBPS as usize * 1000 / 8) / FPS as usize / 32;
    println!("\nSTILL (keyframe on a still picture, then duplicates; converged = 3 in a row <= {limit} B)");
    let show = |label: &str, s: &[usize]| {
        let at = |i: usize| s[i - 1] / 1024;
        println!("{label:<28} converged at {:>9}   KB at dup 1/5/10/20/30/40/60/120: {}/{}/{}/{}/{}/{}/{}/{}",
                 converged_at(s).map_or("never".into(), |n| format!("dup {n}")),
                 at(1), at(5), at(10), at(20), at(30), at(40), at(60), at(120));
        // Past dup 120: the largest duplicate per 100, to show a sweep starting.
        if s.len() > 200 {
            let spans: Vec<String> = s[120..].chunks(100).enumerate()
                .map(|(k, c)| format!("{}-{}: {} B", 121 + k * 100, 120 + k * 100 + c.len(),
                                      c.iter().max().unwrap()))
                .collect();
            println!("{:<28}   largest dup by span: {}", "", spans.join(", "));
        }
    };
    for (label, _, on, off) in &rows {
        show(&format!("{label} (sweep on)"), on);
        show(&format!("{label} (sweep OFF)"), off);
    }

    println!("\nSTILL SHIMMER (duplicates 100-116 after the keyframe, decoded picture vs the one before)");
    for ((label, ..), s) in rows.iter().zip(&shimmer) {
        match s {
            None => println!("{label:<28} (no reconstructed frames)"),
            Some(s) => println!("{label:<28} {:>10.0} luma samples change per duplicate (of {}), largest step {} \
                                 code values, Y PSNR vs source {:.2} dB",
                                s.changed_per_dup, W * H, s.max_step, s.psnr),
        }
    }
}
