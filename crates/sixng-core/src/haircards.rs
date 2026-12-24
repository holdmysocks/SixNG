//! Clump-merged textured alpha hair-card sheet generation for low-poly game
//! engines (e.g. RAGE 8 / RDR2 `u16` vertex limits and `< 10K-15K` triangle
//! hair budgets).
//!
//! Converts a settled/styled groom's strand set into wide, scalp-shingled
//! curved polygon cards with:
//! - Deterministic clump + spatial grouping across all `Groom::clump_type`
//!   modes (`0` hashed clumps, `1` single-guide Mode 16, `2` centroid clumps),
//!   scattered strands (`_CLUMP == 0`), and guide-only grooms.
//! - Direction-coherent farthest-point merging (`dot(dir_a, dir_b) > 0.5`) so
//!   cards never merge across hair parts or opposite sides of the head while
//!   staying strictly under the triangle budget and `u16` vertex ceiling.
//! - Outward-fanned curved edge normals (`±22 deg`), explicit `TANGENT`
//!   attributes (flipping `w = -1` on U-mirrored cards), member-averaged
//!   linear `COLOR_0` and A4/A5 skeleton `JOINTS_0`/`WEIGHTS_0`, and direct
//!   per-card `post_skin_rage` deformation.
//! - A deterministic, pure-Rust `1024x1024` 4-column procedural hair-card
//!   atlas (`hair_cards_albedo.png` RGBA8 sRGB with transparent-pixel RGB
//!   dilation + `hair_cards_normal.png` RGB8 tangent-space normal map),
//!   embedded directly into `.hair.glb`.

use super::{guide_skin_mat_rage, quantize_top4_skin, resample, RibbonOptions};
use crate::gltf::{StrandPrim, TriPrim};
use crate::groom::{Coat, Groom};
use glam::{Mat3, Mat4, Vec3, Vec4};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::OnceLock;

/// Embedded / sidecar filename for the procedural 4-column RGBA albedo + alpha atlas.
pub const CARD_ATLAS_ALBEDO_URI: &str = "hair_cards_albedo.png";
/// Embedded / sidecar filename for the procedural 4-column tangent-space normal atlas.
pub const CARD_ATLAS_NORMAL_URI: &str = "hair_cards_normal.png";
/// Default square resolution (pixels) of the generated 4-column hair-card atlas.
pub const CARD_ATLAS_SIZE: u32 = 1024;
/// Number of vertical hair-card strip variations packed across U in `[0, 1]`.
pub const CARD_ATLAS_COLS: usize = 4;
/// Default glTF `alphaCutoff` for `alphaMode: "MASK"` hair-card materials.
pub const CARD_ALPHA_CUTOFF: f32 = 0.35;
/// Default maximum cards per main scalp/fur piece (`~9,000` tris at 6 pts/card).
pub const DEFAULT_CARDS_PER_PIECE: usize = 900;
/// Default maximum cards for compact facial pieces (`brows`, `lashes`, `beard`).
pub const DEFAULT_FACIAL_CARDS: usize = 320;
/// Default control points per card strip when `--hair-points` is `0`.
pub const DEFAULT_CARD_POINTS: usize = 6;
/// Maximum strands grown for clump-spread analysis before merging into cards.
pub const CARD_ANALYSIS_MAX_STRANDS: usize = 24_000;
/// Hard per-piece vertex ceiling kept safely below `u16::MAX` (`65,535`).
pub const MAX_CARD_VERTS_U16_SAFE: usize = 60_000;

static DEFAULT_ATLAS: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();

/// Cached default `1024x1024` procedural hair-card atlas PNG pair
/// `(albedo_rgba_png, normal_rgb_png)`.
pub fn default_hair_card_atlas() -> &'static (Vec<u8>, Vec<u8>) {
    DEFAULT_ATLAS.get_or_init(|| generate_hair_card_atlas(CARD_ATLAS_SIZE))
}

#[inline]
fn hash32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

#[inline]
fn rand01(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_add(0x9e37_79b9);
    (hash32(*seed) >> 8) as f32 * (1.0 / 16_777_216.0)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let denom = edge1 - edge0;
    if denom.abs() < 1e-8 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Generate a deterministic 4-column procedural hair-card atlas at `size x size`
/// pixels (clamped to `64..=2048` and rounded to a multiple of 4).
///
/// Returns `(albedo_rgba_png, normal_rgb_png)`:
/// - `albedo_rgba_png`: neutral high-value strand-modulated grayscale RGB
///   (designed to multiply cleanly with per-vertex linear `COLOR_0`) +
///   anti-aliased multi-strand alpha with RGB edge dilation into transparent
///   pixels (zero dark mipmap halos).
/// - `normal_rgb_png`: tangent-space cylindrical sub-strand normal map for
///   anisotropic specular highlights along each hair card.
pub fn generate_hair_card_atlas(size: u32) -> (Vec<u8>, Vec<u8>) {
    let sz = ((size.clamp(64, 2048) + 3) & !3) as usize;
    let col_w = sz / CARD_ATLAS_COLS;
    let total_px = sz * sz;

    // Premultiplied accumulators per pixel.
    let mut acc_luma = vec![0.0f32; total_px];
    let mut acc_alpha = vec![0.0f32; total_px];
    let mut acc_nx = vec![0.0f32; total_px];
    let mut acc_ny = vec![0.0f32; total_px];
    let mut acc_nz = vec![0.0f32; total_px];

    struct ColSpec {
        strands: usize,
        x_lo: f32,
        x_hi: f32,
        w_min: f32,
        w_max: f32,
        wave_amp: f32,
        wave_freq_lo: f32,
        wave_freq_hi: f32,
        y_start_max: f32,
        y_end_min: f32,
        backing_alpha: f32,
        spindle: bool,
    }

    let specs = [
        // Col 0: Dense base/underlayer lock (high coverage, feathered tips)
        ColSpec {
            strands: 100,
            x_lo: 0.08,
            x_hi: 0.92,
            w_min: 0.014,
            w_max: 0.028,
            wave_amp: 0.018,
            wave_freq_lo: 3.5,
            wave_freq_hi: 7.5,
            y_start_max: 0.04,
            y_end_min: 0.78,
            backing_alpha: 0.55,
            spindle: false,
        },
        // Col 1: Medium sculpted lock (distinct strands, split feathered tips)
        ColSpec {
            strands: 74,
            x_lo: 0.08,
            x_hi: 0.92,
            w_min: 0.011,
            w_max: 0.023,
            wave_amp: 0.026,
            wave_freq_lo: 4.5,
            wave_freq_hi: 9.5,
            y_start_max: 0.08,
            y_end_min: 0.68,
            backing_alpha: 0.20,
            spindle: false,
        },
        // Col 2: Light/wispy breakup card (airy gaps for silhouette & outer layer)
        ColSpec {
            strands: 48,
            x_lo: 0.09,
            x_hi: 0.91,
            w_min: 0.008,
            w_max: 0.018,
            wave_amp: 0.032,
            wave_freq_lo: 5.0,
            wave_freq_hi: 11.0,
            y_start_max: 0.14,
            y_end_min: 0.56,
            backing_alpha: 0.0,
            spindle: false,
        },
        // Col 3: Spindle / tapered single lock (brows, lashes, beards, dreads)
        ColSpec {
            strands: 62,
            x_lo: 0.12,
            x_hi: 0.88,
            w_min: 0.010,
            w_max: 0.021,
            wave_amp: 0.016,
            wave_freq_lo: 4.0,
            wave_freq_hi: 8.5,
            y_start_max: 0.09,
            y_end_min: 0.72,
            backing_alpha: 0.25,
            spindle: true,
        },
    ];

    let gutter_px = (sz / 512).max(2);
    let aa_u = 1.15 / col_w as f32;

    for (ci, sp) in specs.iter().enumerate() {
        let col_x0 = ci * col_w;

        // Soft internal core backing for dense/spindle columns so base locks
        // have smooth opacity without harsh gaps near the scalp.
        if sp.backing_alpha > 0.0 {
            for py in 0..sz {
                let y = (py as f32 + 0.5) / sz as f32;
                let y_fade = smoothstep(0.01, 0.08, y) * smoothstep(0.82, 0.42, y);
                if y_fade <= 1e-4 {
                    continue;
                }
                let env_hw = if sp.spindle {
                    0.34 * (std::f32::consts::PI * y).sin().max(0.0).powf(0.55)
                } else {
                    0.36 * (1.0 - 0.30 * y * y)
                };
                if env_hw <= 0.02 {
                    continue;
                }
                let root_ao = 0.80 + 0.20 * smoothstep(0.0, 0.18, y);
                let luma = 0.80 * root_ao;
                let row = py * sz;
                for lx in gutter_px..col_w.saturating_sub(gutter_px) {
                    let u = (lx as f32 + 0.5) / col_w as f32;
                    let d = ((u - 0.5).abs() / env_hw).clamp(0.0, 2.0);
                    let x_fade = smoothstep(1.0, 0.35, d);
                    let a = sp.backing_alpha * y_fade * x_fade;
                    if a <= 1e-4 {
                        continue;
                    }
                    let idx = row + col_x0 + lx;
                    let nx = ((u - 0.5) / env_hw).clamp(-1.0, 1.0) * 0.45;
                    let nz = (1.0 - nx * nx).max(0.25).sqrt();
                    acc_luma[idx] = luma * a;
                    acc_alpha[idx] = a;
                    acc_nx[idx] = nx * a;
                    acc_ny[idx] = 0.0;
                    acc_nz[idx] = nz * a;
                }
            }
        }

        let mut seed = 0x51a7_3c01u32 ^ ((ci as u32 + 1).wrapping_mul(0x9e37_79b9));
        for si in 0..sp.strands {
            // Stratified base X across column plus small jitter so coverage is even.
            let strat = (si as f32 + 0.15 + 0.70 * rand01(&mut seed)) / sp.strands as f32;
            let x0 = sp.x_lo + (sp.x_hi - sp.x_lo) * strat;
            let hw_base = sp.w_min + (sp.w_max - sp.w_min) * rand01(&mut seed);
            let amp = sp.wave_amp * (0.35 + 0.65 * rand01(&mut seed)) * if rand01(&mut seed) < 0.5 { -1.0 } else { 1.0 };
            let freq = sp.wave_freq_lo + (sp.wave_freq_hi - sp.wave_freq_lo) * rand01(&mut seed);
            let phase = rand01(&mut seed) * std::f32::consts::TAU;
            let y_start = rand01(&mut seed) * sp.y_start_max;
            let y_end = sp.y_end_min + (0.985 - sp.y_end_min) * rand01(&mut seed);
            let taper_pull = if sp.spindle {
                0.78
            } else {
                0.10 + 0.25 * rand01(&mut seed)
            };
            // Neutral bright strand luminance (0.76..1.00) with subtle per-strand depth.
            let strand_luma = 0.76 + 0.24 * rand01(&mut seed);
            let strand_opa = 0.84 + 0.16 * rand01(&mut seed);

            let py0 = ((y_start * sz as f32).floor() as usize).min(sz);
            let py1 = ((y_end * sz as f32).ceil() as usize).min(sz.saturating_sub(gutter_px));
            let y_span = (y_end - y_start).max(0.05);

            for py in py0..py1 {
                let y = (py as f32 + 0.5) / sz as f32;
                let fy = ((y - y_start) / y_span).clamp(0.0, 1.0);
                // Smooth root fade and fine tapered tip.
                let root_fade = smoothstep(0.0, 0.05, y) * smoothstep(0.0, 0.04, fy);
                let tip_fade = smoothstep(1.0, 0.84, fy);
                let long_fade = root_fade * tip_fade;
                if long_fade <= 1e-4 {
                    continue;
                }

                let pull = if sp.spindle {
                    let env = (std::f32::consts::PI * y).sin().max(0.0).powf(0.55);
                    1.0 - env.max(0.06)
                } else {
                    taper_pull * fy * fy
                };
                let cx = 0.5 + (x0 - 0.5) * (1.0 - pull) + amp * (freq * y + phase).sin() * (0.25 + 0.75 * fy);
                let dcx_dy = amp * freq * (freq * y + phase).cos() * (0.25 + 0.75 * fy);
                let hw = (hw_base * (1.0 - 0.58 * fy * fy)).max(0.65 / col_w as f32);

                let u_lo = (cx - hw - aa_u).max(0.0);
                let u_hi = (cx + hw + aa_u).min(1.0);
                let lx0 = ((u_lo * col_w as f32).floor() as usize).max(gutter_px);
                let lx1 = ((u_hi * col_w as f32).ceil() as usize).min(col_w.saturating_sub(gutter_px));
                if lx0 >= lx1 {
                    continue;
                }

                let root_ao = 0.82 + 0.18 * smoothstep(0.0, 0.16, y);
                let row = py * sz;
                for lx in lx0..lx1 {
                    let u = (lx as f32 + 0.5) / col_w as f32;
                    let us = (u - cx) / hw;
                    let abs_u = us.abs();
                    let cov = smoothstep(1.0 + aa_u / hw, (1.0 - aa_u / hw).max(0.0), abs_u);
                    // Horizontal edge fade near column boundaries to prevent card-edge seams.
                    let edge_x = smoothstep(0.02, 0.08, u) * smoothstep(0.98, 0.92, u);
                    let src_a = (cov * long_fade * edge_x * strand_opa).clamp(0.0, 1.0);
                    if src_a <= 1e-4 {
                        continue;
                    }

                    let uc = us.clamp(-1.0, 1.0);
                    let z_cyl = (1.0 - uc * uc).max(0.05).sqrt();
                    let luma = (strand_luma * (0.88 + 0.12 * z_cyl) * root_ao).clamp(0.0, 1.0);

                    let nx = uc * 0.78;
                    let ny = (-dcx_dy * 0.30).clamp(-0.35, 0.35);
                    let nz = (1.0 - nx * nx - ny * ny).max(0.16).sqrt();
                    let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                    let (nx, ny, nz) = (nx / nlen, ny / nlen, nz / nlen);

                    // Standard Porter-Duff "over" compositing so foreground strands win cleanly.
                    let idx = row + col_x0 + lx;
                    let inv = 1.0 - src_a;
                    acc_luma[idx] = luma * src_a + acc_luma[idx] * inv;
                    acc_nx[idx] = nx * src_a + acc_nx[idx] * inv;
                    acc_ny[idx] = ny * src_a + acc_ny[idx] * inv;
                    acc_nz[idx] = nz * src_a + acc_nz[idx] * inv;
                    acc_alpha[idx] = src_a + acc_alpha[idx] * inv;
                }
            }
        }
    }

    // Unpremultiply into RGBA8 albedo + RGB8 normal buffers, tracking valid pixels for dilation.
    let mut albedo = vec![0u8; total_px * 4];
    let mut normal = vec![0u8; total_px * 3];
    let mut filled = vec![false; total_px];
    for i in 0..total_px {
        let a = acc_alpha[i].clamp(0.0, 1.0);
        let a_u8 = (a * 255.0).round() as u8;
        albedo[i * 4 + 3] = a_u8;
        if a > 1e-3 {
            let l = (acc_luma[i] / a).clamp(0.0, 1.0);
            let l_u8 = (l * 255.0).round() as u8;
            albedo[i * 4] = l_u8;
            albedo[i * 4 + 1] = l_u8;
            albedo[i * 4 + 2] = l_u8;

            let v = Vec3::new(acc_nx[i], acc_ny[i], acc_nz[i]);
            let vn = if v.length_squared() > 1e-8 { v.normalize() } else { Vec3::Z };
            normal[i * 3] = ((vn.x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            normal[i * 3 + 1] = ((vn.y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            normal[i * 3 + 2] = ((vn.z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            filled[i] = true;
        }
    }

    // Dilate RGB + normal into transparent pixels (alpha remains 0) so bilinear
    // mipmaps never pick up black fringes around alpha cutouts.
    let mut next_albedo = albedo.clone();
    let mut next_normal = normal.clone();
    let mut next_filled = filled.clone();
    for _ in 0..8 {
        let mut any = false;
        for py in 0..sz {
            let row = py * sz;
            for px in 0..sz {
                let idx = row + px;
                if filled[idx] {
                    continue;
                }
                let mut sum_l = 0u32;
                let mut sum_n = [0u32; 3];
                let mut cnt = 0u32;
                for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
                    let nx = px as isize + dx;
                    let ny = py as isize + dy;
                    if nx < 0 || ny < 0 || nx >= sz as isize || ny >= sz as isize {
                        continue;
                    }
                    // Never bleed across atlas column boundaries.
                    if (nx as usize) / col_w != px / col_w {
                        continue;
                    }
                    let ni = ny as usize * sz + nx as usize;
                    if filled[ni] {
                        sum_l += albedo[ni * 4] as u32;
                        sum_n[0] += normal[ni * 3] as u32;
                        sum_n[1] += normal[ni * 3 + 1] as u32;
                        sum_n[2] += normal[ni * 3 + 2] as u32;
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    let l = (sum_l / cnt) as u8;
                    next_albedo[idx * 4] = l;
                    next_albedo[idx * 4 + 1] = l;
                    next_albedo[idx * 4 + 2] = l;
                    next_normal[idx * 3] = (sum_n[0] / cnt) as u8;
                    next_normal[idx * 3 + 1] = (sum_n[1] / cnt) as u8;
                    next_normal[idx * 3 + 2] = (sum_n[2] / cnt) as u8;
                    next_filled[idx] = true;
                    any = true;
                }
            }
        }
        albedo.copy_from_slice(&next_albedo);
        normal.copy_from_slice(&next_normal);
        filled.copy_from_slice(&next_filled);
        if !any {
            break;
        }
    }
    // Fill any remaining far-transparent pixels with neutral bright albedo and flat normal.
    for i in 0..total_px {
        if !filled[i] {
            albedo[i * 4] = 224;
            albedo[i * 4 + 1] = 224;
            albedo[i * 4 + 2] = 224;
            normal[i * 3] = 128;
            normal[i * 3 + 1] = 128;
            normal[i * 3 + 2] = 255;
        }
    }

    let albedo_img = image::RgbaImage::from_raw(sz as u32, sz as u32, albedo).expect("valid albedo buffer");
    let mut albedo_buf = Cursor::new(Vec::new());
    albedo_img
        .write_to(&mut albedo_buf, image::ImageFormat::Png)
        .expect("encode albedo PNG");

    let normal_img = image::RgbImage::from_raw(sz as u32, sz as u32, normal).expect("valid normal buffer");
    let mut normal_buf = Cursor::new(Vec::new());
    normal_img
        .write_to(&mut normal_buf, image::ImageFormat::Png)
        .expect("encode normal PNG");

    (albedo_buf.into_inner(), normal_buf.into_inner())
}

fn is_compact_facial_slot(name: &str, slot: &str) -> bool {
    let sl = slot.to_ascii_lowercase();
    if matches!(sl.as_str(), "brows" | "lashes" | "beard") {
        return true;
    }
    let nl = name.to_ascii_lowercase();
    nl.starts_with("brows")
        || nl.starts_with("lashes")
        || nl.starts_with("beard")
        || nl.contains("eyebrow")
        || nl.contains("eyelash")
}

/// Resample a strand's linear RGB colour array (`src_k` samples) to `dst_k` samples.
fn sample_strand_colour(src: &[[f32; 4]], dst_k: usize, j: usize) -> Vec3 {
    if src.is_empty() {
        return Vec3::ONE;
    }
    if src.len() == 1 || dst_k <= 1 {
        let c = src[0];
        return Vec3::new(c[0], c[1], c[2]);
    }
    let x = (j as f32 / (dst_k - 1) as f32) * (src.len() - 1) as f32;
    let i0 = (x.floor() as usize).min(src.len() - 1);
    let i1 = (i0 + 1).min(src.len() - 1);
    let f = (x - i0 as f32).clamp(0.0, 1.0);
    let (a, b) = (src[i0], src[i1]);
    Vec3::new(
        a[0] + (b[0] - a[0]) * f,
        a[1] + (b[1] - a[1]) * f,
        a[2] + (b[2] - a[2]) * f,
    )
}

struct ClusterFeature {
    root: Vec3,
    tip: Vec3,
    dir: Vec3,
}

fn cluster_feature(members: &[usize], pts: &[Vec3], kk: usize) -> ClusterFeature {
    let inv = 1.0 / members.len().max(1) as f32;
    let mut root = Vec3::ZERO;
    let mut tip = Vec3::ZERO;
    for &s in members {
        root += pts[s * kk];
        tip += pts[s * kk + kk - 1];
    }
    root *= inv;
    tip *= inv;
    let d = tip - root;
    let dir = if d.length_squared() > 1e-10 { d.normalize() } else { Vec3::Z };
    ClusterFeature { root, tip, dir }
}

/// Build a clump-merged textured alpha hair-card `TriPrim` from a piece's
/// strand primitive (`sp`) and optional `coat`, returning `(prim, card_count)`.
///
/// Handles all 3 `Groom::clump_type` modes (`0`, `1`/Mode 16, `2`), scattered
/// strands (`_CLUMP == 0`), and guide-only grooms (`coat.is_none()`), enforcing
/// both `max_cards_override` / `ro.max_triangles` and the `u16`-safe vertex
/// ceiling (`MAX_CARD_VERTS_U16_SAFE`).
#[allow(clippy::too_many_arguments)]
pub fn build_card_prim(
    g: &Groom,
    sp: &StrandPrim,
    coat: Option<&Coat>,
    ro: &RibbonOptions<'_>,
    slot: &str,
    requested_points: usize,
    max_cards_override: usize,
    post_skin_rage: Option<&HashMap<u32, Mat4>>,
) -> (TriPrim, usize) {
    let src_k = sp.k;
    let n = if src_k < 2 { 0 } else { sp.positions.len() / src_k };
    let has_skel = !ro.skeleton.is_empty();
    if n == 0 {
        return (
            TriPrim {
                name: sp.name.clone(),
                positions: Vec::new(),
                normals: Some(Vec::new()),
                tangents: Some(Vec::new()),
                uvs: vec![Vec::new()],
                colors: None,
                colors1: None,
                regions: None,
                tint: Some(Vec::new()),
                indices: Vec::new(),
                material: Some(0),
                joints: has_skel.then(Vec::new),
                weights: has_skel.then(Vec::new),
                joints1: None,
                weights1: None,
                morphs: Vec::new(),
            },
            0,
        );
    }

    let kk = if requested_points >= 2 {
        requested_points.clamp(2, 16)
    } else {
        DEFAULT_CARD_POINTS
    };
    let has_col = sp.colour.len() == sp.positions.len();
    let clumps_attr: Option<&[f32]> = sp.attrs.iter().find(|(k, _)| k == "_CLUMP").map(|(_, v)| v.as_slice());

    // Resample every strand once into `kk` Vec3 points for fast clustering & spread fitting.
    let mut pts: Vec<Vec3> = Vec::with_capacity(n * kk);
    let mut csum = Vec3::ZERO;
    let mut rmin = Vec3::splat(f32::INFINITY);
    let mut rmax = Vec3::splat(f32::NEG_INFINITY);
    for s in 0..n {
        let src = &sp.positions[s * src_k..s * src_k + src_k];
        if kk == src_k {
            for &p in src {
                pts.push(Vec3::from_array(p));
            }
        } else {
            for p in resample(src, kk) {
                pts.push(Vec3::from_array(p));
            }
        }
        let r = pts[s * kk];
        csum += r;
        rmin = rmin.min(r);
        rmax = rmax.max(r);
    }
    let centroid = csum / n as f32;
    let bbox_ext = (rmax - rmin).max(Vec3::splat(0.01));
    // Approximate scalp surface area (m^2) for graceful floor spacing on sparse/guide-only grooms.
    let scalp_area = (2.0 * (bbox_ext.x * bbox_ext.y + bbox_ext.y * bbox_ext.z + bbox_ext.z * bbox_ext.x) * 0.45)
        .max(0.002);

    // Per-strand scalp outward normal.
    let strand_normals: Vec<Vec3> = (0..n)
        .map(|s| {
            if let Some(c) = coat {
                if let Some(&nr) = c.normals.get(s) {
                    let v = Vec3::from_array(nr);
                    if v.length_squared() > 1e-8 {
                        return v.normalize();
                    }
                }
            }
            let d = pts[s * kk] - centroid;
            if d.length_squared() > 1e-8 { d.normalize() } else { Vec3::Z }
        })
        .collect();

    // 1. Build base clusters: group clumped strands by `_CLUMP > 0`, and group
    //    scattered (`_CLUMP == 0`) / guide-only strands by dominant guide or root.
    let mut by_key: HashMap<(u8, u32), Vec<usize>> = HashMap::new();
    let mut key_order: Vec<(u8, u32)> = Vec::new();
    for s in 0..n {
        let cid = clumps_attr
            .and_then(|cl| cl.get(s * src_k).copied())
            .map(|v| v.round().max(0.0) as u32)
            .unwrap_or(0);
        let key = if cid > 0 {
            (0u8, cid)
        } else if let Some(c) = coat {
            if let Some(&(tri, w)) = c.guides.get(s) {
                let dom = if w[1] > w[0] && w[1] >= w[2] {
                    tri[1]
                } else if w[2] > w[0] && w[2] > w[1] {
                    tri[2]
                } else {
                    tri[0]
                };
                (1u8, dom)
            } else {
                (2u8, s as u32)
            }
        } else {
            (2u8, s as u32)
        };
        if !by_key.contains_key(&key) {
            key_order.push(key);
        }
        by_key.entry(key).or_default().push(s);
    }
    key_order.sort_unstable();
    let mut clusters: Vec<Vec<usize>> = key_order
        .into_iter()
        .filter_map(|k| by_key.remove(&k))
        .filter(|v| !v.is_empty())
        .collect();

    // 2. Determine target card budget (strictly u16-safe & within tri budget).
    let facial = is_compact_facial_slot(&sp.name, slot);
    let u16_max_cards = (MAX_CARD_VERTS_U16_SAFE / (2 * kk)).max(16);
    let tri_cap = if ro.max_triangles > 0 {
        (ro.max_triangles / (2 * (kk - 1))).max(16)
    } else {
        usize::MAX
    };
    let user_cap = if max_cards_override > 0 {
        max_cards_override.max(1)
    } else if facial {
        DEFAULT_FACIAL_CARDS
    } else {
        DEFAULT_CARDS_PER_PIECE
    };
    let target_cards = user_cap.min(tri_cap).min(u16_max_cards).max(1);

    // 3. Budget-aware farthest-point merging with tip-direction coherence (`dot > 0.5`).
    if clusters.len() > target_cards {
        let feats: Vec<ClusterFeature> = clusters
            .iter()
            .map(|m| cluster_feature(m, &pts, kk))
            .collect();
        let m_count = clusters.len();
        let dist2 = |a: &ClusterFeature, b: &ClusterFeature| -> f32 {
            (a.root - b.root).length_squared() + 0.25 * (a.tip - b.tip).length_squared()
        };

        // Deterministic initial seed: largest cluster (tie-break lowest index).
        let first_seed = (0..m_count)
            .max_by(|&a, &b| clusters[a].len().cmp(&clusters[b].len()).then_with(|| b.cmp(&a)))
            .unwrap_or(0);
        let mut seeds: Vec<usize> = Vec::with_capacity(target_cards);
        let mut is_seed = vec![false; m_count];
        let mut min_d2 = vec![f32::INFINITY; m_count];
        seeds.push(first_seed);
        is_seed[first_seed] = true;
        min_d2[first_seed] = -1.0;

        for i in 0..m_count {
            if !is_seed[i] {
                min_d2[i] = dist2(&feats[i], &feats[first_seed]);
            }
        }
        while seeds.len() < target_cards {
            let mut best_i = None;
            let mut best_d = -1.0f32;
            for (i, &d) in min_d2.iter().enumerate() {
                if !is_seed[i] && d > best_d {
                    best_d = d;
                    best_i = Some(i);
                }
            }
            let Some(next) = best_i else { break };
            seeds.push(next);
            is_seed[next] = true;
            min_d2[next] = -1.0;
            let nf = &feats[next];
            for i in 0..m_count {
                if !is_seed[i] {
                    let d = dist2(&feats[i], nf);
                    if d < min_d2[i] {
                        min_d2[i] = d;
                    }
                }
            }
        }

        let mut merged: Vec<Vec<usize>> = seeds.iter().map(|&si| std::mem::take(&mut clusters[si])).collect();
        for (i, members) in clusters.into_iter().enumerate() {
            if is_seed[i] || members.is_empty() {
                continue;
            }
            let fi = &feats[i];
            let mut best_coh: Option<(usize, f32)> = None;
            let mut best_pos: Option<(usize, f32)> = None;
            let mut best_any: Option<(usize, f32)> = None;
            for (slot_idx, &si) in seeds.iter().enumerate() {
                let fs = &feats[si];
                let d = dist2(fi, fs);
                let dot = fi.dir.dot(fs.dir);
                if dot > 0.5 && best_coh.is_none_or(|b| d < b.1) {
                    best_coh = Some((slot_idx, d));
                }
                if dot > 0.0 && best_pos.is_none_or(|b| d < b.1) {
                    best_pos = Some((slot_idx, d));
                }
                if best_any.is_none_or(|b| d < b.1) {
                    best_any = Some((slot_idx, d));
                }
            }
            let chosen = best_coh.or(best_pos).or(best_any).map(|x| x.0).unwrap_or(0);
            merged[chosen].extend(members);
        }
        clusters = merged;
    } else if clusters.len() < target_cards {
        // Split any oversized outlier clusters (> 2.5 cm lateral RMS spread) into
        // layered strips along their principal transverse axis (up to 2 passes).
        for _ in 0..2 {
            let prev_len = clusters.len();
            let mut next_clusters = Vec::with_capacity(prev_len);
            let mut budget_left = target_cards.saturating_sub(prev_len);
            for members in clusters {
                if budget_left == 0 || members.len() < 12 {
                    next_clusters.push(members);
                    continue;
                }
                let mid_j = kk / 2;
                let inv = 1.0 / members.len() as f32;
                let mut mean_mid = Vec3::ZERO;
                let mut mean_root = Vec3::ZERO;
                let mut mean_tip = Vec3::ZERO;
                for &s in &members {
                    mean_root += pts[s * kk];
                    mean_mid += pts[s * kk + mid_j];
                    mean_tip += pts[s * kk + kk - 1];
                }
                mean_root *= inv;
                mean_mid *= inv;
                mean_tip *= inv;
                let dir = (mean_tip - mean_root).normalize_or(Vec3::Z);
                // Find the furthest lateral offset from spine to approximate principal split axis.
                let mut best_v = Vec3::ZERO;
                let mut best_l2 = 0.0f32;
                let mut sum_r2 = 0.0f32;
                for &s in &members {
                    let off = pts[s * kk + mid_j] - mean_mid;
                    let lat = off - dir * off.dot(dir);
                    let l2 = lat.length_squared();
                    sum_r2 += l2;
                    if l2 > best_l2 {
                        best_l2 = l2;
                        best_v = lat;
                    }
                }
                let rms = (sum_r2 * inv).sqrt();
                if rms > 0.025 && best_l2 > 1e-8 {
                    let axis = best_v.normalize();
                    let mut left = Vec::with_capacity(members.len() / 2);
                    let mut right = Vec::with_capacity(members.len() / 2);
                    for &s in &members {
                        if (pts[s * kk + mid_j] - mean_mid).dot(axis) >= 0.0 {
                            right.push(s);
                        } else {
                            left.push(s);
                        }
                    }
                    if left.len() >= 3 && right.len() >= 3 {
                        next_clusters.push(left);
                        next_clusters.push(right);
                        budget_left -= 1;
                    } else {
                        next_clusters.push(members);
                    }
                } else {
                    next_clusters.push(members);
                }
            }
            let grew = next_clusters.len() > prev_len;
            clusters = next_clusters;
            if !grew {
                break;
            }
        }
    }

    clusters.retain(|c| !c.is_empty());
    let num_cards = clusters.len();
    if num_cards == 0 {
        return (
            TriPrim {
                name: sp.name.clone(),
                positions: Vec::new(),
                normals: Some(Vec::new()),
                tangents: Some(Vec::new()),
                uvs: vec![Vec::new()],
                colors: None,
                colors1: None,
                regions: None,
                tint: Some(Vec::new()),
                indices: Vec::new(),
                material: Some(0),
                joints: has_skel.then(Vec::new),
                weights: has_skel.then(Vec::new),
                joints1: None,
                weights1: None,
                morphs: Vec::new(),
            },
            0,
        );
    }

    // Median cluster size for atlas column density classification.
    let mut counts: Vec<usize> = clusters.iter().map(Vec::len).collect();
    counts.sort_unstable();
    let median_members = counts[counts.len() / 2].max(1) as f32;
    let spacing_floor_hw = ((scalp_area / num_cards as f32).sqrt() * 0.55).clamp(0.0025, 0.014);

    // Skeleton lookup (identical to `build_ribbon_prim`).
    let mut skel_by_hash: HashMap<u32, u16> = HashMap::with_capacity(ro.skeleton.len() * 2);
    let mut skel_positions: Vec<(u16, Vec3, bool)> = Vec::with_capacity(ro.skeleton.len());
    for (i, j) in ro.skeleton.iter().enumerate() {
        let ji = i as u16;
        skel_by_hash.entry(crate::meta7a::joaat(&j.name)).or_insert(ji);
        if let Some((base, _)) = j.name.split_once('.') {
            skel_by_hash.entry(crate::meta7a::joaat(base)).or_insert(ji);
        }
        let pos = Vec3::new(j.bind[12], j.bind[13], j.bind[14]);
        skel_positions.push((ji, pos, j.name.starts_with("SKEL_")));
    }
    let fallback_joint: Option<u16> = ro
        .fallback_bones
        .iter()
        .find_map(|b| skel_by_hash.get(&crate::meta7a::joaat(b)).copied())
        .or_else(|| (g.bones.len() == 1).then(|| skel_by_hash.get(&g.bones[0]).copied()).flatten());
    let nearest_joint = |root: Vec3| -> u16 {
        let mut best_core: Option<(u16, f32)> = None;
        let mut best_any: Option<(u16, f32)> = None;
        for &(ji, pos, is_core) in &skel_positions {
            let d2 = (root - pos).length_squared();
            if is_core && best_core.is_none_or(|b| d2 < b.1) {
                best_core = Some((ji, d2));
            }
            if best_any.is_none_or(|b| d2 < b.1) {
                best_any = Some((ji, d2));
            }
        }
        best_core.or(best_any).map(|x| x.0).unwrap_or(0)
    };

    let cluster_skin = |members: &[usize], root: Vec3| -> ([u16; 4], [u8; 4]) {
        if !has_skel {
            return ([0; 4], [255, 0, 0, 0]);
        }
        let mut accum: HashMap<u16, f32> = HashMap::new();
        let mut push_guide = |gi: usize, gw: f32| {
            if gw <= 0.0 {
                return;
            }
            if let (Some(bi), Some(bw)) = (g.skin_bones.get(gi), g.skin_weights.get(gi)) {
                for slot in 0..8 {
                    let w = bw[slot] as f32;
                    if w <= 0.0 {
                        continue;
                    }
                    if let Some(&bh) = g.bones.get(bi[slot] as usize) {
                        if let Some(&ji) = skel_by_hash.get(&bh) {
                            *accum.entry(ji).or_insert(0.0) += w * gw;
                        }
                    }
                }
            }
        };
        for &s in members {
            if let Some(c) = coat {
                if let Some(&(tri, w)) = c.guides.get(s) {
                    for m in 0..3 {
                        push_guide(tri[m] as usize, w[m]);
                    }
                }
            } else {
                push_guide(s, 1.0);
            }
        }
        if !accum.is_empty() {
            let mut raw: Vec<(u16, f32)> = accum.into_iter().collect();
            return quantize_top4_skin(&mut raw);
        }
        let ji = fallback_joint.unwrap_or_else(|| nearest_joint(root));
        ([ji, 0, 0, 0], [255, 0, 0, 0])
    };

    let cluster_post_skin_mat = |members: &[usize], sk: &HashMap<u32, Mat4>| -> Option<Mat4> {
        if sk.is_empty() {
            return None;
        }
        let mut cols = [Vec4::ZERO; 4];
        let mut count = 0.0f32;
        let mut any = false;
        for &s in members {
            let m = if let Some(c) = coat {
                let Some(&(tri, w)) = c.guides.get(s) else { continue };
                let mut scols = [Vec4::ZERO; 4];
                for idx in 0..3 {
                    let gi = tri[idx] as usize;
                    let gm = match guide_skin_mat_rage(g, gi, sk) {
                        Some(x) => {
                            any = true;
                            x
                        }
                        None => Mat4::IDENTITY,
                    };
                    scols[0] += gm.x_axis * w[idx];
                    scols[1] += gm.y_axis * w[idx];
                    scols[2] += gm.z_axis * w[idx];
                    scols[3] += gm.w_axis * w[idx];
                }
                Mat4::from_cols(scols[0], scols[1], scols[2], scols[3])
            } else {
                match guide_skin_mat_rage(g, s, sk) {
                    Some(x) => {
                        any = true;
                        x
                    }
                    None => Mat4::IDENTITY,
                }
            };
            cols[0] += m.x_axis;
            cols[1] += m.y_axis;
            cols[2] += m.z_axis;
            cols[3] += m.w_axis;
            count += 1.0;
        }
        if !any || count <= 0.0 {
            return None;
        }
        let inv = 1.0 / count;
        let mat = Mat4::from_cols(cols[0] * inv, cols[1] * inv, cols[2] * inv, cols[3] * inv);
        mat.is_finite().then_some(mat)
    };

    let explicit_hw = ro.half_width_m.filter(|&w| w > 0.0);
    let vcount = num_cards * kk * 2;
    let icount = num_cards * (kk - 1) * 6;
    let mut positions = Vec::with_capacity(vcount);
    let mut normals = Vec::with_capacity(vcount);
    let mut tangents = Vec::with_capacity(vcount);
    let mut uvs = Vec::with_capacity(vcount);
    let mut tint = Vec::with_capacity(vcount);
    let mut joints = if has_skel { Vec::with_capacity(vcount) } else { Vec::new() };
    let mut weights = if has_skel { Vec::with_capacity(vcount) } else { Vec::new() };
    let mut indices = Vec::with_capacity(icount);

    let u_pad = 2.0 / CARD_ATLAS_SIZE as f32;
    let mut spine = vec![Vec3::ZERO; kk];
    let mut dirs = vec![Vec3::Z; kk];
    let mut sides = vec![Vec3::X; kk];
    let mut nrms = vec![Vec3::Y; kk];
    let mut hw_row = vec![0.005f32; kk];
    let mut lat_dists = Vec::new();

    for (ci, members) in clusters.iter().enumerate() {
        let inv_m = 1.0 / members.len() as f32;
        for j in 0..kk {
            let mut sum = Vec3::ZERO;
            for &s in members {
                sum += pts[s * kk + j];
            }
            spine[j] = sum * inv_m;
        }

        let mut strand_len = 0.0f32;
        for j in 1..kk {
            strand_len += (spine[j] - spine[j - 1]).length();
        }
        let mut scalp_n = Vec3::ZERO;
        for &s in members {
            scalp_n += strand_normals[s];
        }
        let scalp_n = if scalp_n.length_squared() > 1e-8 {
            scalp_n.normalize()
        } else {
            (spine[0] - centroid).normalize_or(Vec3::Z)
        };

        // Compute spine tangents.
        for j in 0..kk {
            let d = if j == 0 {
                spine[1] - spine[0]
            } else if j + 1 == kk {
                spine[kk - 1] - spine[kk - 2]
            } else {
                spine[j + 1] - spine[j - 1]
            };
            dirs[j] = if d.length_squared() > 1e-12 {
                d.normalize()
            } else if j > 0 {
                dirs[j - 1]
            } else {
                Vec3::NEG_Z
            };
        }

        // Scalp-shingled root width axis (`dir x scalp_n`), gently blended toward
        // the cluster's transverse PCA spread axis when the lock is visibly flat.
        let mut base_side = dirs[0].cross(scalp_n);
        if base_side.length_squared() <= 1e-10 {
            base_side = dirs[0].cross(spine[0] - centroid);
        }
        if base_side.length_squared() <= 1e-10 {
            let alt = if dirs[0].x.abs() < 0.85 { Vec3::X } else { Vec3::Y };
            base_side = dirs[0].cross(alt);
        }
        base_side = base_side.normalize();

        if members.len() >= 4 {
            let mid_j = kk / 2;
            let mid_dir = dirs[mid_j];
            let s_mid = (base_side - mid_dir * base_side.dot(mid_dir)).normalize_or(base_side);
            let b_mid = s_mid.cross(mid_dir).normalize_or(scalp_n);
            let (mut c00, mut c01, mut c11) = (0.0f32, 0.0f32, 0.0f32);
            for &s in members {
                let off = pts[s * kk + mid_j] - spine[mid_j];
                let x = off.dot(s_mid);
                let y = off.dot(b_mid);
                c00 += x * x;
                c01 += x * y;
                c11 += y * y;
            }
            let trace = c00 + c11;
            let diff = c00 - c11;
            let disc = (diff * diff + 4.0 * c01 * c01).sqrt();
            let lam1 = 0.5 * (trace + disc);
            let lam2 = (0.5 * (trace - disc)).max(1e-12);
            if lam1 / lam2 > 2.0 && lam1 > 1e-7 {
                let theta = 0.5 * (2.0 * c01).atan2(diff);
                let pca_mid = (s_mid * theta.cos() + b_mid * theta.sin()).normalize_or(s_mid);
                let pca_root = (pca_mid - dirs[0] * pca_mid.dot(dirs[0])).normalize_or(base_side);
                let aligned = if pca_root.dot(base_side) < 0.0 { -pca_root } else { pca_root };
                let blended = base_side * 0.65 + aligned * 0.35;
                if blended.length_squared() > 1e-8 {
                    base_side = (blended - dirs[0] * blended.dot(dirs[0])).normalize_or(base_side);
                }
            }
        }

        // Parallel-transport `side` along the card spine and verify outward normal.
        let mut prev_side = base_side;
        for j in 0..kk {
            let d = dirs[j];
            let mut sd = prev_side - d * prev_side.dot(d);
            if sd.length_squared() <= 1e-10 {
                let alt = if d.x.abs() < 0.85 { Vec3::X } else { Vec3::Y };
                sd = d.cross(alt);
            }
            sd = sd.normalize();
            prev_side = sd;
            sides[j] = sd;
            nrms[j] = sd.cross(d).normalize_or(scalp_n);
        }
        if nrms[0].dot(scalp_n) < 0.0 {
            for j in 0..kk {
                sides[j] = -sides[j];
                nrms[j] = -nrms[j];
            }
        }

        // Fit per-row card half-width from actual 85th-percentile member spread
        // (with scalp-spacing floor for sparse / single-strand clusters).
        let max_hw = if facial {
            (strand_len * 0.30).clamp(0.0025, 0.011)
        } else {
            (strand_len * 0.28).clamp(0.0045, 0.024)
        };
        let min_hw = if facial {
            (strand_len * 0.06).clamp(0.0008, 0.0035)
        } else {
            (strand_len * 0.05).clamp(0.0018, 0.0065)
        };
        let floor_hw = spacing_floor_hw.clamp(min_hw, max_hw);

        for j in 0..kk {
            let t = j as f32 / (kk - 1) as f32;
            hw_row[j] = if let Some(w) = explicit_hw {
                w * (1.0 - 0.30 * t * t)
            } else {
                let spread = if members.len() >= 2 {
                    lat_dists.clear();
                    for &s in members {
                        let off = pts[s * kk + j] - spine[j];
                        lat_dists.push(off.dot(sides[j]).abs());
                    }
                    lat_dists.sort_by(f32::total_cmp);
                    let p85 = lat_dists[((lat_dists.len() - 1) * 85) / 100];
                    p85 * 1.25
                } else {
                    0.0
                };
                // Blend spread width with spacing floor so sparse clumps still overlap cleanly.
                let raw = spread.max(floor_hw);
                (raw * (1.0 - 0.20 * t * t)).clamp(min_hw, max_hw)
            };
        }
        // Mild 3-tap longitudinal smoothing so widths never pinch abruptly.
        if kk >= 3 {
            let orig = hw_row.clone();
            for j in 1..kk - 1 {
                hw_row[j] = 0.25 * orig[j - 1] + 0.5 * orig[j] + 0.25 * orig[j + 1];
            }
        }

        // Select 4-column atlas strip & deterministic U flip.
        let h = hash32(ci as u32 ^ g.seed.wrapping_mul(0x9e37_79b9));
        let col_idx = if facial || (g.clump_type == 1 && members.len() as f32 <= median_members * 1.1) {
            3usize
        } else if members.len() as f32 >= median_members * 1.35 {
            if h & 7 == 0 { 1 } else { 0 }
        } else if members.len() as f32 <= median_members * 0.65 {
            if h & 7 == 0 { 1 } else { 2 }
        } else {
            match h & 7 {
                0 => 0,
                1 => 2,
                _ => 1,
            }
        };
        let u_min = col_idx as f32 / CARD_ATLAS_COLS as f32 + u_pad;
        let u_max = (col_idx + 1) as f32 / CARD_ATLAS_COLS as f32 - u_pad;
        let flip_u = (h >> 8) & 1 != 0;
        let (u0, u1) = if flip_u { (u_max, u_min) } else { (u_min, u_max) };
        let tan_w = if flip_u { -1.0f32 } else { 1.0f32 };

        let (j4, w4) = cluster_skin(members, spine[0]);
        let post_mat = post_skin_rage.and_then(|sk| cluster_post_skin_mat(members, sk));
        let post_nmat = post_mat.map(|m| {
            let m3 = Mat3::from_mat4(m);
            if m3.determinant().abs() > 1e-12 {
                m3.inverse().transpose()
            } else {
                m3
            }
        });
        let post_m3 = post_mat.map(Mat3::from_mat4);

        let base_v = positions.len() as u32;
        for j in 0..kk {
            let t = j as f32 / (kk - 1) as f32;
            let p = spine[j];
            let sd = sides[j];
            let nr = nrms[j];
            let hw = hw_row[j];

            // Outward-fanned edge normals (±22 deg) give curved 3D volume shading at 0 extra tris.
            let mut n_l = (nr - sd * 0.40).normalize_or(nr);
            let mut n_r = (nr + sd * 0.40).normalize_or(nr);
            let mut p_l = p - sd * hw;
            let mut p_r = p + sd * hw;
            let mut t_vec = if flip_u { -sd } else { sd };

            if let (Some(m), Some(nm), Some(m3)) = (post_mat, post_nmat, post_m3) {
                let ql = m.transform_point3(p_l);
                if ql.is_finite() {
                    p_l = ql;
                }
                let qr = m.transform_point3(p_r);
                if qr.is_finite() {
                    p_r = qr;
                }
                let nl = nm * n_l;
                if nl.length_squared() > 1e-12 && nl.is_finite() {
                    n_l = nl.normalize();
                }
                let nr2 = nm * n_r;
                if nr2.length_squared() > 1e-12 && nr2.is_finite() {
                    n_r = nr2.normalize();
                }
                let tv = m3 * t_vec;
                if tv.length_squared() > 1e-12 && tv.is_finite() {
                    t_vec = tv.normalize();
                }
            }

            let rgba = if has_col {
                let mut csum_row = Vec3::ZERO;
                for &s in members {
                    let slice = &sp.colour[s * src_k..s * src_k + src_k];
                    csum_row += sample_strand_colour(slice, kk, j);
                }
                let avg = csum_row * inv_m;
                [
                    (avg.x.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (avg.y.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (avg.z.clamp(0.0, 1.0) * 255.0).round() as u8,
                    255u8,
                ]
            } else {
                [255, 255, 255, 255]
            };

            positions.push(p_l.to_array());
            positions.push(p_r.to_array());
            normals.push(n_l.to_array());
            normals.push(n_r.to_array());
            tangents.push([t_vec.x, t_vec.y, t_vec.z, tan_w]);
            tangents.push([t_vec.x, t_vec.y, t_vec.z, tan_w]);
            uvs.push([u0, t]);
            uvs.push([u1, t]);
            tint.push(rgba);
            tint.push(rgba);
            if has_skel {
                joints.push(j4);
                joints.push(j4);
                weights.push(w4);
                weights.push(w4);
            }
        }

        for j in 0..(kk - 1) as u32 {
            let a = base_v + j * 2;
            let b = a + 1;
            let c = a + 2;
            let d = a + 3;
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }

    (
        TriPrim {
            name: sp.name.clone(),
            positions,
            normals: Some(normals),
            tangents: Some(tangents),
            uvs: vec![uvs],
            colors: None,
            colors1: None,
            regions: None,
            tint: Some(tint),
            indices,
            material: Some(0),
            joints: has_skel.then_some(joints),
            weights: has_skel.then_some(weights),
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        },
        num_cards,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{glb_parts, piece_with_ribbons, ribbons_glb_with_style, HairMeshStyle, Options};
    use serde_json::json;

    fn synthetic_groom(clump_type: u8, guides: usize, k: usize, scattered_per_tri: u8, clumped_per_tri: u8, clumps_per_tri: u8) -> Groom {
        let bh_head = crate::meta7a::joaat("SKEL_Head");
        let mut points = Vec::with_capacity(guides * k);
        let mut root_uv = Vec::with_capacity(guides);
        for gi in 0..guides {
            let ang = std::f32::consts::TAU * gi as f32 / guides.max(1) as f32;
            let ring = 0.06 + 0.02 * ((gi % 3) as f32);
            let rx = ring * ang.cos();
            let ry = ring * ang.sin();
            let rz = 1.65;
            for j in 0..k {
                let t = j as f32 / (k.max(2) - 1) as f32;
                points.push([rx + 0.015 * t * ang.cos(), ry + 0.015 * t * ang.sin(), rz - 0.14 * t]);
            }
            root_uv.push([(gi as f32 / guides.max(1) as f32), 0.5]);
        }
        let mut roots = Vec::new();
        let mut tri_counts = Vec::new();
        if guides >= 3 {
            for gi in 0..guides {
                let a = gi as u32;
                let b = ((gi + 1) % guides) as u32;
                let c = ((gi + 2) % guides) as u32;
                roots.push([a, b, c]);
                tri_counts.push([scattered_per_tri, clumped_per_tri, clumps_per_tri, 0]);
            }
        }
        Groom {
            strands: guides,
            points_per_strand: k,
            points,
            w: vec![0.1; guides * k],
            roots,
            lengths: vec![0.14; guides],
            root_uv,
            bones: vec![bh_head],
            skin_bones: vec![[0; 8]; guides],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; guides],
            root_box: [[-0.08, -0.08, 1.65], [0.08, 0.08, 1.65]],
            group_box: None,
            tri_counts,
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 42,
            length_var: [0.1, 0.85],
            curl: Default::default(),
            head: vec![0u8; 0xC0],
            corners: vec![[128, 10, 0, 0]; guides],
            clump_scale: [1.0, 1.0],
            styles: Vec::new(),
            clump_type,
            guide_tri: (0..guides as u32).map(|i| i % guides.max(1) as u32).collect(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            sim: None,
        }
    }

    #[test]
    fn procedural_atlas_pngs_are_valid_4_column_with_rgb_dilation_and_unit_normals() {
        let (albedo_png, normal_png) = generate_hair_card_atlas(256);
        let alb = image::load_from_memory(&albedo_png).expect("valid albedo PNG").to_rgba8();
        let nrm = image::load_from_memory(&normal_png).expect("valid normal PNG").to_rgb8();
        assert_eq!(alb.dimensions(), (256, 256));
        assert_eq!(nrm.dimensions(), (256, 256));

        // Each of the 4 columns must have both opaque strand pixels (>200) and transparent gaps (0).
        let col_w = 64u32;
        for c in 0..4u32 {
            let mut opaque = 0usize;
            let mut transparent = 0usize;
            for y in 0..256u32 {
                for x in (c * col_w)..((c + 1) * col_w) {
                    let p = alb.get_pixel(x, y);
                    if p[3] >= 200 {
                        opaque += 1;
                    } else if p[3] == 0 {
                        transparent += 1;
                        // RGB dilation guarantee: transparent pixels must NOT be black (0,0,0)!
                        assert!(
                            p[0] >= 120 && p[1] >= 120 && p[2] >= 120,
                            "black mip-bleed pixel at ({x},{y}): {p:?}"
                        );
                    }
                    let np = nrm.get_pixel(x, y);
                    assert!(np[2] >= 128, "normal Z must face +Z at ({x},{y}): {np:?}");
                }
            }
            assert!(opaque > 500, "column {c} too empty: opaque={opaque}");
            assert!(transparent > 500, "column {c} missing alpha cutout: transparent={transparent}");
        }
    }

    #[test]
    fn cards_mode_handles_all_clump_types_scattered_and_guide_only_within_u16_budget() {
        let bh_head = crate::meta7a::joaat("SKEL_Head");
        let skel = vec![crate::gltf::Joint {
            name: "SKEL_Head".into(),
            parent: None,
            bind: Mat4::IDENTITY.to_cols_array(),
            pose: None,
        }];
        let fb = vec!["SKEL_Head".to_string()];
        let mut post_skin = HashMap::new();
        post_skin.insert(bh_head, Mat4::from_translation(Vec3::new(0.0, 0.0, 0.30)));

        // Cover: clump_type 0 (hashed clumps + scattered), 1 (Mode 16), 2 (centroid), scattered-only, and guide-only.
        let cases = [
            ("mode0_mixed", synthetic_groom(0, 30, 8, 8, 18, 2), 20usize),
            ("mode16_locks", synthetic_groom(1, 24, 8, 0, 20, 1), 16usize),
            ("mode2_centroid", synthetic_groom(2, 24, 8, 4, 16, 1), 15usize),
            ("scattered_only", synthetic_groom(0, 24, 8, 20, 0, 0), 12usize),
            ("guide_only", {
                let mut g = synthetic_groom(0, 20, 6, 0, 0, 0);
                g.roots.clear();
                g.tri_counts.clear();
                g
            }, 10usize),
        ];

        for (label, g, cap) in cases {
            let opts = Options {
                density: 1.0,
                max_strands: cap,
                points: 6,
                guides: false,
                settle: false,
            };
            let ro = RibbonOptions {
                half_width_m: None,
                style: HairMeshStyle::Cards,
                max_triangles: 0,
                skeleton: &skel,
                fallback_bones: &fb,
                skeleton_has_pose: false,
            };
            let (_, rp_opt, sum) = piece_with_ribbons(
                &g,
                label,
                &opts,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&post_skin),
                Some(&ro),
                json!({"slot": "hair"}),
            );
            let rp = rp_opt.unwrap_or_else(|| panic!("{label}: missing card prim"));
            let cards = sum["cards"].as_u64().unwrap() as usize;
            assert!(cards >= 1 && cards <= cap, "{label}: cards={cards} cap={cap}");
            assert_eq!(rp.positions.len(), cards * 6 * 2, "{label}: vert count");
            assert_eq!(rp.indices.len(), cards * 5 * 6, "{label}: index count");
            assert!(rp.positions.len() < 65_535, "{label}: u16 safe");
            assert_eq!(sum["mesh_style"], "cards");
            assert_eq!(rp.tangents.as_ref().unwrap().len(), rp.positions.len());

            // Verify finite, unit-length normals/tangents, valid skin weights summing to 255,
            // and direct per-card `post_skin_rage` (+0.30 Z shift applied to all card roots!).
            let nrms = rp.normals.as_ref().unwrap();
            let tans = rp.tangents.as_ref().unwrap();
            let ws = rp.weights.as_ref().unwrap();
            for (vi, p) in rp.positions.iter().enumerate() {
                assert!(p.iter().all(|x| x.is_finite()));
                let nl = Vec3::from_array(nrms[vi]).length();
                assert!((nl - 1.0).abs() < 1e-3, "{label}: non-unit normal {nl}");
                let tl = Vec3::new(tans[vi][0], tans[vi][1], tans[vi][2]).length();
                assert!((tl - 1.0).abs() < 1e-3, "{label}: non-unit tangent {tl}");
                assert!(tans[vi][3].abs() == 1.0);
                let wsum: u32 = ws[vi].iter().map(|&x| x as u32).sum();
                assert_eq!(wsum, 255);
            }
            for c in 0..cards {
                // Root Z was 1.65 + 0.30 post_skin = ~1.95
                let root_z = 0.5 * (rp.positions[c * 12][2] + rp.positions[c * 12 + 1][2]);
                assert!(root_z > 1.85, "{label}: post_skin_rage not applied to card {c}: z={root_z}");
            }

            // Pack to GLB and verify embedded PNG textures, MASK alphaMode, and CLAMP_TO_EDGE sampler.
            let glb = ribbons_glb_with_style(label, vec![rp], &skel, HairMeshStyle::Cards, json!({}));
            let (doc, bin) = glb_parts(&glb).expect("valid cards GLB");
            let mat = &doc["materials"][0];
            assert_eq!(mat["alphaMode"], "MASK");
            assert_eq!(mat["doubleSided"], true);
            assert!(mat["pbrMetallicRoughness"]["baseColorTexture"]["index"].is_u64());
            assert!(mat["normalTexture"]["index"].is_u64());
            let imgs = doc["images"].as_array().unwrap();
            assert_eq!(imgs.len(), 2);
            for img in imgs {
                assert_eq!(img["mimeType"], "image/png");
                assert!(img["uri"].is_null());
                let bv = &doc["bufferViews"][img["bufferView"].as_u64().unwrap() as usize];
                let off = bv["byteOffset"].as_u64().unwrap() as usize;
                let len = bv["byteLength"].as_u64().unwrap() as usize;
                assert!(bin[off..off + len].starts_with(b"\x89PNG\r\n\x1a\n"));
            }
        }
    }
}
