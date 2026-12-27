//! Ped clothing surface, baked into the garment's base texture: the tiling
//! fabric texture of each sub-material under its colour gradient, optional
//! `tintablepatternmap`, tint-mask layers (trims, washes, prints), and the
//! three `speculartex` (`c6f46e79`) albedo stages (Colour Set B wear blend,
//! curvature S-curve + sRGB→linear pivoted Overlay, and pivoted Linear Light),
//! as `ped_standard_muv` composes them (`matlib` module notes). Shared by the
//! viewer and the export.
//!
//! The game samples the tiles per pixel; here they are resampled into the
//! garment's own texture, so the weave is as fine as that texture allows
//! (each texel takes the tile at the mip level of its footprint, which
//! gives the right mean colour where the weave is finer than a texel).
//!
//! Not applied: layer flags other than invert, dirt and sheen.

use crate::matlib::{self, Library};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Shader slot of `speculartex` (`joaat("speculartex")`), whose R/G/B channels
/// drive Colour Set B wear, curvature Overlay, and Linear Light on
/// `ped_standard_muv`, and whose A channel carries the garment cutout / alpha
/// mask on `ped_standard_muv_cutout*` and `ped_standard_muv_alpha*`.
pub const SPECULAR_PARAM: &str = "c6f46e79";
/// Shader slot of `speculartex2` (`joaat("speculartex2")`), whose green channel
/// modulates roughness via pivoted Overlay on `ped_standard_muv`.
pub const SPECULAR2_PARAM: &str = "739e3d0d";
/// `joaat("hardalphablend")`: optional cutout edge-sharpening constant (0..1)
/// on `ped_standard_muv_cutout*`.
pub const HARD_ALPHA_BLEND_PARAM: &str = "e9437406";

/// `ped_standard_muv_cutout*` shader name hashes: Stage 1 discards on
/// `speculartex.A < 0.5`, Stage 2 combines `min(speculartex.A, tilematerialmap.A)`
/// with optional `hardalphablend` sharpening and discards at `< 0.5`.
pub const PED_MUV_CUTOUT_SHADERS: &[&str] = &[
    "c78a3e26", // ped_standard_muv_cutout
    "6f3c7994", // ped_standard_muv_cutout_secmo
    "6bbcfeda", // ped_standard_lod_muv_cutout
    "1df84fef", // ped_standard_muv_blendshape_cutout
];

/// `ped_standard_muv_alpha*` shader name hashes: opacity is
/// `speculartex.A * tilematerialmap.A`.
pub const PED_MUV_ALPHA_SHADERS: &[&str] = &[
    "1c43a65b", // ped_standard_muv_alpha
    "10cdeb80", // ped_standard_muv_alpha_secmo
    "9880a0c9", // ped_standard_muv_alpha_blendshape
    "ff74d1ad", // ped_standard_lod_muv_alpha
];

/// `ped_standard_muv*` opaque shader name hashes (layered fabric / wearable
/// multi-UV shader variants).
pub const PED_MUV_OPAQUE_SHADERS: &[&str] = &[
    "d5ed50f4", // ped_standard_muv
    "39ddb9ca", // ped_standard_muv_secmo
    "73055d06", // ped_standard_muv_blendshape
    "ea8d09d0", // ped_standard_lod_muv
];

pub fn is_muv_cutout(shader_hash: &str) -> bool {
    PED_MUV_CUTOUT_SHADERS.contains(&shader_hash)
}

pub fn is_muv_alpha(shader_hash: &str) -> bool {
    PED_MUV_ALPHA_SHADERS.contains(&shader_hash)
}

pub fn is_muv_cutout_or_alpha(shader_hash: &str) -> bool {
    is_muv_cutout(shader_hash) || is_muv_alpha(shader_hash)
}

/// True when `shader_hash` is any `ped_standard_*muv*` shader (opaque, cutout,
/// or alpha).
pub fn is_muv_shader(shader_hash: &str) -> bool {
    PED_MUV_OPAQUE_SHADERS.contains(&shader_hash)
        || is_muv_cutout_or_alpha(shader_hash)
        || crate::names::shader(shader_hash).is_some_and(|n| n.contains("_muv"))
}

/// True when a `ped_standard_*muv*` mesh's `_COLOR0.g` stream carries the
/// game's encoded per-vertex sub-material IDs (`4 * id + 2` for `id in 0..=7`,
/// i.e. `(g & 3) == 2 && g <= 30` on at least 95% of vertices).
///
/// Compiled `ped_standard_*muv*` effects do not bind or read `materialid`;
/// they read the sub-material index from `_COLOR0.g >> 2` directly.
pub fn has_encoded_vertex_sub_ids(green_bytes: impl IntoIterator<Item = u8>) -> bool {
    let mut total = 0usize;
    let mut valid = 0usize;
    for g in green_bytes {
        total += 1;
        if (g & 3) == 2 && g <= 30 {
            valid += 1;
        }
    }
    total > 0 && valid * 20 >= total * 19
}

/// Apply `ped_standard_muv_cutout`'s `hardalphablend` sharpening around `0.5`:
/// `eps = max(1e-4, 1 - h)`, `lo = sat(0.5 - eps)`, `hi = sat(0.5 + eps)`,
/// `lerp(alpha, sat((alpha - lo) / (hi - lo)), h)`. No-op when `h <= 0`.
pub fn apply_hard_alpha_blend(alpha: f32, hard_alpha_blend: f32) -> f32 {
    let a = alpha.clamp(0.0, 1.0);
    let h = hard_alpha_blend.clamp(0.0, 1.0);
    if h <= 0.0 {
        return a;
    }
    let eps = (1.0 - h).max(1e-4);
    let lo = (0.5 - eps).clamp(0.0, 1.0);
    let hi = (0.5 + eps).clamp(0.0, 1.0);
    let sharp = ((a - lo) / (hi - lo)).clamp(0.0, 1.0);
    a + (sharp - a) * h
}

/// One channel of a tiling texture with its mip chain.
pub struct Tex {
    mips: Vec<(u32, u32, Vec<u8>)>,
}

impl Tex {
    fn new(w: u32, h: u32, px: Vec<u8>) -> Tex {
        let mut mips = vec![(w, h, px)];
        loop {
            let (pw, ph, p) = mips.last().unwrap();
            if *pw <= 1 && *ph <= 1 {
                break;
            }
            let (nw, nh) = ((*pw / 2).max(1), (*ph / 2).max(1));
            let mut n = Vec::with_capacity((nw * nh) as usize);
            for y in 0..nh {
                for x in 0..nw {
                    let at = |dx: u32, dy: u32| p[(((y * 2 + dy).min(ph - 1)) * pw + (x * 2 + dx).min(pw - 1)) as usize] as u32;
                    n.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
                }
            }
            mips.push((nw, nh, n));
        }
        Tex { mips }
    }

    fn level(&self, l: usize, u: f32, v: f32) -> f32 {
        let (w, h, p) = &self.mips[l];
        let (x, y) = (u * *w as f32 - 0.5, v * *h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |dx: i64, dy: i64| p[((y0 as i64 + dy).rem_euclid(*h as i64) * *w as i64 + (x0 as i64 + dx).rem_euclid(*w as i64)) as usize] as f32;
        ((at(0, 0) * (1.0 - fx) + at(1, 0) * fx) * (1.0 - fy) + (at(0, 1) * (1.0 - fx) + at(1, 1) * fx) * fy) / 255.0
    }

    /// Mean value 0..1 (the last mip).
    pub fn mean(&self) -> f32 {
        self.mips.last().and_then(|l| l.2.first()).map_or(0.5, |&v| v as f32 / 255.0)
    }

    /// The top level as grey RGBA8, for a GPU texture.
    pub fn rgba(&self) -> (u32, u32, Vec<u8>) {
        let (w, h, p) = &self.mips[0];
        (*w, *h, p.iter().flat_map(|&v| [v, v, v, 255]).collect())
    }

    /// Value 0..1 at (u, v), repeating; `foot` = how much of the texture
    /// (in u, v units) one output texel covers.
    fn sample(&self, u: f32, v: f32, foot: f32) -> f32 {
        let lod = (foot * self.mips[0].0 as f32).max(1.0).log2().min((self.mips.len() - 1) as f32);
        let l = lod.floor() as usize;
        let a = self.level(l, u, v);
        if l + 1 >= self.mips.len() {
            return a;
        }
        a + (self.level(l + 1, u, v) - a) * (lod - l as f32)
    }
}

/// Four-channel RGBA8 tiling texture with its mip chain (for `tintablepatternmap`).
struct RgbaTex {
    mips: Vec<(u32, u32, Vec<u8>)>,
    srgb: bool,
}

impl RgbaTex {
    fn new(w: u32, h: u32, px: Vec<u8>, srgb: bool) -> RgbaTex {
        let mut mips = vec![(w, h, px)];
        loop {
            let (pw, ph, p) = mips.last().unwrap();
            if *pw <= 1 && *ph <= 1 {
                break;
            }
            let (nw, nh) = ((*pw / 2).max(1), (*ph / 2).max(1));
            let mut n = Vec::with_capacity((nw * nh * 4) as usize);
            for y in 0..nh {
                for x in 0..nw {
                    let mut sum = [2u32; 4];
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let idx = ((((y * 2 + dy).min(ph - 1)) * pw + (x * 2 + dx).min(pw - 1)) * 4) as usize;
                        for ch in 0..4 {
                            sum[ch] += p[idx + ch] as u32;
                        }
                    }
                    for ch in 0..4 {
                        n.push((sum[ch] / 4) as u8);
                    }
                }
            }
            mips.push((nw, nh, n));
        }
        RgbaTex { mips, srgb }
    }

    fn level(&self, l: usize, u: f32, v: f32) -> [f32; 4] {
        let (w, h, p) = &self.mips[l];
        let (x, y) = (u * *w as f32 - 0.5, v * *h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |dx: i64, dy: i64| {
            let i = (((y0 as i64 + dy).rem_euclid(*h as i64) * *w as i64 + (x0 as i64 + dx).rem_euclid(*w as i64)) * 4) as usize;
            [p[i] as f32, p[i + 1] as f32, p[i + 2] as f32, p[i + 3] as f32]
        };
        let (c00, c10, c01, c11) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
        std::array::from_fn(|ch| {
            let v = ((c00[ch] * (1.0 - fx) + c10[ch] * fx) * (1.0 - fy) + (c01[ch] * (1.0 - fx) + c11[ch] * fx) * fy) / 255.0;
            if self.srgb && ch < 3 { srgb_to_linear(v) } else { v }
        })
    }

    fn sample(&self, u: f32, v: f32, foot: f32) -> [f32; 4] {
        let lod = (foot * self.mips[0].0 as f32).max(1.0).log2().min((self.mips.len() - 1) as f32);
        let l = lod.floor() as usize;
        let a = self.level(l, u, v);
        if l + 1 >= self.mips.len() {
            return a;
        }
        let b = self.level(l + 1, u, v);
        let f = lod - l as f32;
        std::array::from_fn(|ch| a[ch] + (b[ch] - a[ch]) * f)
    }
}

/// Two-channel `RG` tiling tangent-space normal map with a wrapping mip chain
/// (for `tilenormalmap`). Averaging 2×2 `RG` blocks naturally attenuates
/// sub-pixel micro-weave toward `(128, 128)` (`(0, 0)` flat) when minified
/// below Nyquist, while preserving sharp weave relief at high bake resolutions.
pub struct NormalTex {
    mips: Vec<(u32, u32, Vec<[u8; 2]>)>,
    /// Per-mip tangent-space normal variance `1 - |E[N]|^2` (`0` for flat or
    /// uniform-tilt tiles, larger for high-relief woven micro-normals). Used by
    /// `Fabric::surface_mr` to fold sub-texel normal variance lost to mip-averaging
    /// back into roughness (Toksvig / LEADR variance conservation).
    mip_var: Vec<f32>,
}

impl NormalTex {
    fn level_variance(px: &[[u8; 2]]) -> f32 {
        if px.is_empty() {
            return 0.0;
        }
        let (mut sx, mut sy, mut sz) = (0.0f64, 0.0f64, 0.0f64);
        for &[r, g] in px {
            let x = (r as f64 / 255.0) * 2.0 - 1.0;
            let y = (g as f64 / 255.0) * 2.0 - 1.0;
            let z = (1.0 - x * x - y * y).max(0.0).sqrt();
            sx += x;
            sy += y;
            sz += z;
        }
        let inv = 1.0 / px.len() as f64;
        let (mx, my, mz) = (sx * inv, sy * inv, sz * inv);
        (1.0 - (mx * mx + my * my + mz * mz)).clamp(0.0, 1.0) as f32
    }

    fn from_rgba(w: u32, h: u32, px: &[u8]) -> NormalTex {
        let mut base = Vec::with_capacity((w as usize) * (h as usize));
        for p in px.chunks_exact(4).take((w as usize) * (h as usize)) {
            base.push([p[0], p[1]]);
        }
        let mut mips = vec![(w, h, base)];
        loop {
            let (pw, ph, prev) = mips.last().unwrap();
            if *pw <= 1 && *ph <= 1 {
                break;
            }
            let (nw, nh) = ((*pw / 2).max(1), (*ph / 2).max(1));
            let mut next = Vec::with_capacity((nw as usize) * (nh as usize));
            for y in 0..nh {
                for x in 0..nw {
                    let mut sum = [2u32; 2];
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(*pw - 1);
                        let sy = (y * 2 + dy).min(*ph - 1);
                        let p = prev[(sy * *pw + sx) as usize];
                        sum[0] += p[0] as u32;
                        sum[1] += p[1] as u32;
                    }
                    next.push([(sum[0] / 4) as u8, (sum[1] / 4) as u8]);
                }
            }
            mips.push((nw, nh, next));
        }
        let mip_var = mips.iter().map(|(_, _, p)| Self::level_variance(p)).collect();
        NormalTex { mips, mip_var }
    }

    fn level(&self, l: usize, u: f32, v: f32) -> [f32; 2] {
        let (w, h, px) = &self.mips[l];
        let (wi, hi) = (*w as i64, *h as i64);
        let x = u.rem_euclid(1.0) * (*w as f32) - 0.5;
        let y = v.rem_euclid(1.0) * (*h as f32) - 0.5;
        let (x0, y0) = (x.floor() as i64, y.floor() as i64);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |dx: i64, dy: i64| {
            let p = px[((y0 + dy).rem_euclid(hi) * wi + (x0 + dx).rem_euclid(wi)) as usize];
            [p[0] as f32, p[1] as f32]
        };
        let (c00, c10, c01, c11) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
        [0, 1].map(|ch| {
            let v01 = ((c00[ch] * (1.0 - fx) + c10[ch] * fx) * (1.0 - fy)
                + (c01[ch] * (1.0 - fx) + c11[ch] * fx) * fy)
                / 255.0;
            v01 * 2.0 - 1.0
        })
    }

    /// Trilinear wrapping sample returning signed tangent XY in `[-1, 1]`.
    fn sample(&self, u: f32, v: f32, foot: f32) -> [f32; 2] {
        let base_dim = self.mips[0].0.max(self.mips[0].1) as f32;
        let lod = (foot * base_dim).max(1.0).log2().min((self.mips.len() - 1) as f32);
        let l = lod.floor() as usize;
        let a = self.level(l, u, v);
        if l + 1 >= self.mips.len() {
            return a;
        }
        let b = self.level(l + 1, u, v);
        let f = lod - l as f32;
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
    }

    /// Normal variance (`1 - |E[N]|^2`) lost when `tilenormalmap` is mip-filtered
    /// at footprint `foot` (`baked_normal = true`), or the full mip-0 variance
    /// when `tilenormalmap` is not baked into a normal map (`baked_normal = false`).
    fn lost_variance(&self, foot: f32, baked_normal: bool) -> f32 {
        let Some(&v0) = self.mip_var.first() else {
            return 0.0;
        };
        if v0 <= 1e-6 {
            return 0.0;
        }
        if !baked_normal {
            return v0;
        }
        let base_dim = self.mips[0].0.max(self.mips[0].1) as f32;
        let lod = (foot * base_dim).max(1.0).log2().min((self.mip_var.len() - 1) as f32);
        let l = lod.floor() as usize;
        let v_at = if l + 1 >= self.mip_var.len() {
            self.mip_var[l]
        } else {
            let f = lod - l as f32;
            self.mip_var[l] + (self.mip_var[l + 1] - self.mip_var[l]) * f
        };
        (v0 - v_at).max(0.0)
    }
}

struct PatternLayer {
    map: Arc<RgbaTex>,
    opacity: f32,
    scale: [f32; 2],
    rot: (f32, f32),
    shift: [f32; 2],
    /// Colour Set A `tintablepatterntint[0..2]` (linear stops + alpha 0..1).
    tints: [Option<([[f32; 3]; 3], f32)>; 3],
    /// Colour Set B `tintablepatterntint[3..5]` (linear stops + alpha 0..1).
    tints_b: [Option<([[f32; 3]; 3], f32)>; 3],
}

struct Layer {
    mask: Arc<Tex>,
    /// gradient stops of the tint (linear) and its weight (opacity x alpha)
    stops: [[f32; 3]; 3],
    weight: f32,
    /// Colour Set B (`tintmasktint[4 + L]`): stops (linear) and weight (opacity x alpha)
    stops_b: Option<([[f32; 3]; 3], f32)>,
    /// `tintmaskroughness[L]` and `tintmaskroughnessopacity[L]`
    rough: f32,
    rough_weight: f32,
    /// `tintmaskmetallic[L]` and `tintmaskmetallicopacity[L]`
    metal: f32,
    metal_weight: f32,
    invert: bool,
    scale: [f32; 2],
    rot: (f32, f32),
    shift: [f32; 2],
}

#[derive(Default)]
struct Sub {
    stops: Option<[[f32; 3]; 3]>,
    alpha: f32,
    /// Colour Set B (`tiletint[2]`): stops (linear) and alpha.
    stops_b: Option<[[f32; 3]; 3]>,
    alpha_b: f32,
    tile: Option<Arc<Tex>>,
    /// `tilematerialmap.R` (channel 0): tiling base roughness 0..1.
    tile_rough: Option<Arc<Tex>>,
    /// `tilematerialmap.B` (channel 2): tiling metallic map when bit `0x10000`
    /// of `tileflags | tilepresetflags` is set.
    tile_metal: Option<Arc<Tex>>,
    /// `tilenormalmap`: 2-channel `RG` wrapping tangent-space detail normal map.
    tile_normal: Option<Arc<NormalTex>>,
    /// The tile's material map alpha: how much of the glass shader's opacity
    /// the texel has (`ped_standard_muv_alpha` multiplies it by the
    /// speculartex alpha).
    cover: Option<Arc<Tex>>,
    scale: f32,
    rot: (f32, f32),
    pattern: Option<PatternLayer>,
    layers: Vec<Layer>,
    /// `curvatureblendamount` (`58645355`)
    curv_blend: f32,
    /// `curvaturemultiplier` (`fb7f02d8`)
    curv_mult: f32,
    /// `abrasionmapblendamount` (`2830b00c`): Linear Light blend weight for `speculartex.B`
    detail_blend: f32,
    /// `tileroughnessmultiplier` (`ba09f178`)
    rough_mult: f32,
    /// `tilemetallic` (`6c75b6b2`)
    metallic: f32,
    /// Bit `0x10000` of `tileflags | tilepresetflags`: use `tilematerialmap.B` for metallic.
    use_metal_map: bool,
    /// `roughnessmapblendamount` (`cf86f980`)
    rough_blend: f32,
    /// `specularfresnel` (`27b9b2fa`): dielectric F0 bias (`F0 = 0.04 * (1 + specular_fresnel)`).
    specular_fresnel: f32,
    /// `tilesheen` (`71c79bb7`): tile microfiber sheen intensity.
    tile_sheen: f32,
    /// `detailnormalblendamount` (`545a21f2`, default `1.0`): `tilenormalmap` RNM blend weight.
    detail_normal_blend: f32,
}

/// What a garment preset says about its eight sub-materials.
pub struct Fabric {
    subs: Vec<Sub>,
    /// `albedovariationblendamount` (`8dffd2cd`): Colour Set B weight × `speculartex.R`.
    albedo_var: f32,
    /// `srgb_to_linear(curvatureblendmidtone)` (`8d9c4984`): curvature Overlay pivot in linear space.
    curv_pivot_lin: f32,
    /// `abrasionmapblendmidtone` (`7d578005`): Linear Light pivot for `speculartex.B`.
    detail_pivot: f32,
    /// `roughnessmapblendmidtone` (`913f3671`): pivoted Overlay midpoint for `speculartex2.G`.
    rough_pivot: f32,
    /// Preset-level `ped_standard_muv` seam-stitch parameters (`stitchesblendamount` + `stitchtint[0..=2]`).
    pub stitches: matlib::StitchParams,
}

fn library_result(game: &Path) -> Result<&'static Library, String> {
    static LIB: Mutex<Option<&'static Library>> = Mutex::new(None);
    let mut guard = LIB.lock().unwrap();
    if let Some(lib) = *guard {
        return Ok(lib);
    }
    let work = crate::names::work_dir().ok_or_else(|| "work directory not set".to_string())?;
    let lib = Library::load(&crate::export::Workspace::new(game, work))?;
    let leaked: &'static Library = Box::leak(Box::new(lib));
    *guard = Some(leaked);
    Ok(leaked)
}

fn library(game: &Path) -> Option<&'static Library> {
    library_result(game).ok()
}

/// If loading the layered-material library (`data.rpf`) failed, the reason.
pub fn library_error(game: &Path) -> Option<String> {
    library_result(game).err()
}

/// One channel (0 = red, 1 = green) of a store texture.
fn texture(game: &Path, hash: &str, channel: usize) -> Option<Arc<Tex>> {
    static CACHE: OnceLock<Mutex<HashMap<(u64, usize), Option<Arc<Tex>>>>> = OnceLock::new();
    let h = u64::from_str_radix(hash, 16).ok().filter(|&h| h != 0)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().unwrap().get(&(h, channel)) {
        return t.clone();
    }
    let t = (|| {
        let (store, t) = crate::ttpf::global(game).get(h)?;
        let data = store.data(t).ok()?;
        let (rgba, w, hh) = crate::ttpf::decode_rgba(t, &data, 0).ok()?;
        Some(Arc::new(Tex::new(w, hh, rgba.chunks_exact(4).map(|p| p[channel]).collect())))
    })();
    cache.lock().unwrap().insert((h, channel), t.clone());
    t
}

/// Full RGBA8 store texture (with sRGB flag from its DXGI format).
fn texture_rgba(game: &Path, hash: &str) -> Option<Arc<RgbaTex>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Option<Arc<RgbaTex>>>>> = OnceLock::new();
    let h = u64::from_str_radix(hash, 16).ok().filter(|&h| h != 0)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().unwrap().get(&h) {
        return t.clone();
    }
    let t = (|| {
        let (store, t) = crate::ttpf::global(game).get(h)?;
        let data = store.data(t).ok()?;
        let (rgba, w, hh) = crate::ttpf::decode_rgba(t, &data, 0).ok()?;
        let srgb = matches!(t.dxgi_format, 29 | 72 | 75 | 78 | 91 | 99);
        Some(Arc::new(RgbaTex::new(w, hh, rgba, srgb)))
    })();
    cache.lock().unwrap().insert(h, t.clone());
    t
}

/// Two-channel `RG` store normal texture (`tilenormalmap`) with mip chain.
fn texture_normal(game: &Path, hash: &str) -> Option<Arc<NormalTex>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Option<Arc<NormalTex>>>>> = OnceLock::new();
    let h = u64::from_str_radix(hash, 16).ok().filter(|&h| h != 0)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().unwrap().get(&h) {
        return t.clone();
    }
    let t = (|| {
        let (store, t) = crate::ttpf::global(game).get(h)?;
        let data = store.data(t).ok()?;
        let (rgba, w, hh) = crate::ttpf::decode_rgba(t, &data, 0).ok()?;
        (w > 0 && hh > 0).then(|| Arc::new(NormalTex::from_rgba(w, hh, &rgba)))
    })();
    cache.lock().unwrap().insert(h, t.clone());
    t
}

/// The fabric of a garment preset; None when the library or the preset is
/// not there, or nothing in it has a colour.
pub fn fabric(game: &Path, preset: u32) -> Option<Arc<Fabric>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, Option<Arc<Fabric>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(f) = cache.lock().unwrap().get(&preset) {
        return f.clone();
    }
    // Do not cache `None` while the layered-material library (`data.rpf`) is
    // unavailable, so indexing `data.rpf` mid-session takes effect on reload.
    let lib = library(game)?;
    let f = (|| {
        lib.presets.get(&preset)?;
        let sc = |r: Option<f32>| r.map_or((0.0, 1.0), |r| r.sin_cos());
        let pwear = lib.preset_wear(preset);
        let stitches = lib.stitches(preset);
        let mut subs = Vec::new();
        for s in 0..8 {
            let Some(c) = lib.colour(preset, s, 0) else {
                subs.push(Sub::default());
                continue;
            };
            let cb = lib.colour(preset, s, 2).filter(|x| x[0] != 0 || x[1] != 0 || x[2] != 0 || x[3] != 0);
            let tile = lib.tile(preset, s);
            let scale = tile.as_ref().and_then(|t| t.scale).unwrap_or(1.0);
            let sw = lib.sub_wear(preset, s);
            let ss = lib.sub_surface(preset, s);
            let pattern = lib.pattern(preset, s).and_then(|pat| {
                let map = texture_rgba(game, &pat.map)?;
                let mk_tint = |c: Option<[u8; 4]>| c.filter(|x| x[3] > 0).map(|x| (matlib::stops([x[0], x[1], x[2]]), x[3] as f32 / 255.0));
                Some(PatternLayer {
                    map,
                    opacity: pat.opacity,
                    scale: [pat.scale[0].unwrap_or(scale), pat.scale[1].or(pat.scale[0]).unwrap_or(scale)],
                    rot: sc(pat.rotation),
                    shift: [pat.translation[0].unwrap_or(0.0), pat.translation[1].unwrap_or(0.0)],
                    tints: pat.tints.map(mk_tint),
                    tints_b: pat.tints2.map(mk_tint),
                })
            });
            let layers = lib
                .layers(preset, s)
                .into_iter()
                .filter_map(|l| {
                    let (stops, weight) = match l.tint {
                        Some(tint) if l.opacity > 0.0 => (matlib::stops([tint[0], tint[1], tint[2]]), l.opacity * tint[3] as f32 / 255.0),
                        _ => ([[0.0; 3]; 3], 0.0),
                    };
                    let rough_weight = l.roughness_opacity.clamp(0.0, 1.0);
                    let metal_weight = l.metallic_opacity.clamp(0.0, 1.0);
                    if weight <= 0.0 && rough_weight <= 0.0 && metal_weight <= 0.0 {
                        return None;
                    }
                    let stops_b = l.tint2.filter(|t| t[3] > 0 && l.opacity > 0.0).map(|t| (matlib::stops([t[0], t[1], t[2]]), l.opacity * t[3] as f32 / 255.0));
                    Some(Layer {
                        mask: texture(game, &l.mask_map, 0)?,
                        stops,
                        weight,
                        stops_b,
                        rough: l.roughness.clamp(0.0, 1.0),
                        rough_weight,
                        metal: l.metallic.clamp(0.0, 1.0),
                        metal_weight,
                        invert: l.invert,
                        scale: [l.scale[0].unwrap_or(scale), l.scale[1].or(l.scale[0]).unwrap_or(scale)],
                        rot: sc(l.rotation),
                        shift: [l.translation[0].unwrap_or(0.0), l.translation[1].unwrap_or(0.0)],
                    })
                })
                .collect();
            subs.push(Sub {
                stops: Some(matlib::stops([c[0], c[1], c[2]])),
                alpha: c[3] as f32 / 255.0,
                stops_b: cb.map(|x| matlib::stops([x[0], x[1], x[2]])),
                alpha_b: cb.map_or(0.0, |x| x[3] as f32 / 255.0),
                tile: tile.as_ref().and_then(|t| texture(game, &t.material_map, 1)),
                tile_rough: tile.as_ref().and_then(|t| texture(game, &t.material_map, 0)),
                tile_metal: if ss.use_metal_map { tile.as_ref().and_then(|t| texture(game, &t.material_map, 2)) } else { None },
                tile_normal: tile.as_ref().and_then(|t| texture_normal(game, &t.normal_map)),
                cover: tile.as_ref().and_then(|t| texture(game, &t.material_map, 3)),
                scale,
                rot: sc(tile.as_ref().and_then(|t| t.rotation)),
                pattern,
                layers,
                curv_blend: sw.curv_blend,
                curv_mult: sw.curv_mult,
                detail_blend: sw.detail_blend,
                rough_mult: ss.roughness_mult,
                metallic: ss.metallic,
                use_metal_map: ss.use_metal_map,
                rough_blend: ss.roughness_blend,
                specular_fresnel: ss.specular_fresnel,
                tile_sheen: ss.tile_sheen,
                detail_normal_blend: ss.detail_normal_blend,
            });
        }
        subs.iter().any(|s| s.stops.is_some()).then(|| {
            Arc::new(Fabric {
                subs,
                albedo_var: pwear.albedo_var,
                curv_pivot_lin: srgb_to_linear(pwear.curv_pivot),
                detail_pivot: pwear.detail_pivot,
                rough_pivot: pwear.roughness_pivot,
                stitches,
            })
        })
    })();
    cache.lock().unwrap().insert(preset, f.clone());
    f
}

/// The transmission record of sub-material `sub` of a garment preset (the
/// glass shader's per-sub-material values), when the library is at hand.
pub fn transmission(game: &Path, preset: u32, sub: usize) -> Option<matlib::Transmission> {
    library(game)?.transmission(preset, sub)
}

fn gradient(stops: &[[f32; 3]; 3], g: f32) -> [f32; 3] {
    let (a, b, t) = if g < 0.5 { (&stops[0], &stops[1], 2.0 * g) } else { (&stops[1], &stops[2], 2.0 * (g - 0.5)) };
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn srgb_to_linear(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

fn srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
}

fn overlay_scalar(base: f32, blend: f32) -> f32 {
    if base < 0.5 { 2.0 * base * blend } else { 1.0 - 2.0 * (1.0 - base) * (1.0 - blend) }
}

fn sample_rgba_bilinear(w: u32, h: u32, px: &[u8], u: f32, v: f32) -> [f32; 4] {
    let x = (u * w as f32 - 0.5).clamp(0.0, (w.saturating_sub(1)) as f32);
    let y = (v * h as f32 - 0.5).clamp(0.0, (h.saturating_sub(1)) as f32);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let at = |ix: u32, iy: u32| {
        let i = ((iy * w + ix) * 4) as usize;
        [px[i] as f32, px[i + 1] as f32, px[i + 2] as f32, px[i + 3] as f32]
    };
    let (c00, c10, c01, c11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|ch| ((c00[ch] * (1.0 - fx) + c10[ch] * fx) * (1.0 - fy) + (c01[ch] * (1.0 - fx) + c11[ch] * fx) * fy) / 255.0)
}

impl Fabric {
    /// The tile of sub-material `s` for the shader's close-up weave: its
    /// texture, UV scale and rotation (radians).
    pub fn detail(&self, s: usize) -> Option<(&Tex, f32, f32)> {
        let sub = self.subs.get(s)?;
        Some((sub.tile.as_deref()?, sub.scale, sub.rot.0.atan2(sub.rot.1)))
    }

    /// Dielectric specular factor (`KHR_materials_specular.specularFactor`) for
    /// sub-material `s`, matching `ped_standard_muv`'s `F0 = clamp(0.04 * (1 + specularfresnel), 0, 1)`.
    pub fn specular_factor(&self, s: usize) -> f32 {
        let f = self.sub_or_first(s).map_or(0.0, |sub| sub.specular_fresnel);
        (1.0 + f).clamp(0.0, 2.0)
    }

    /// Tile microfiber sheen intensity (`tilesheen`) of sub-material `s`.
    pub fn tile_sheen(&self, s: usize) -> f32 {
        self.sub_or_first(s).map_or(0.0, |sub| sub.tile_sheen)
    }

    /// True when any active sub-material carries a `tilenormalmap` with non-zero
    /// `detailnormalblendamount`.
    pub fn has_tile_normal(&self) -> bool {
        self.subs
            .iter()
            .any(|s| s.stops.is_some() && s.tile_normal.is_some() && s.detail_normal_blend > 1e-4)
    }

    fn sub_or_first(&self, s: usize) -> Option<&Sub> {
        self.subs.get(s).filter(|x| x.stops.is_some()).or_else(|| self.subs.iter().find(|x| x.stops.is_some()))
    }

    /// Evaluate Colour Set A (and optional Colour Set B) in linear RGB for
    /// sub-material `s` at tiling UV `uv`; `foot` = the tiling-UV distance one
    /// output texel covers. `flat` takes the tile at its mean value (the shader
    /// draws its weave).
    fn colour_sets(&self, sub: &Sub, uv: [f32; 2], foot: f32, flat: bool, want_b: bool) -> ([f32; 3], Option<[f32; 3]>) {
        let stops = sub.stops.as_ref().unwrap();
        let turn = |p: [f32; 2], (sn, cs): (f32, f32)| [p[0] * cs - p[1] * sn, p[0] * sn + p[1] * cs];
        let g = match &sub.tile {
            Some(t) => {
                let p = turn([uv[0] * sub.scale, uv[1] * sub.scale], sub.rot);
                if flat { t.mean() } else { t.sample(p[0], p[1], foot * sub.scale.abs()) }
            }
            None => 0.5,
        };
        let eval_set = |base_stops: &[[f32; 3]; 3], base_alpha: f32, is_b: bool| -> [f32; 3] {
            let mut c = gradient(base_stops, g).map(|x| x * base_alpha + (1.0 - base_alpha) * g);
            if let Some(pat) = &sub.pattern {
                let p = turn([uv[0] * pat.scale[0], uv[1] * pat.scale[1]], pat.rot);
                let rgba = pat.map.sample(p[0] + pat.shift[0], p[1] + pat.shift[1], foot * pat.scale[0].abs().max(pat.scale[1].abs()));
                let tints = if is_b && pat.tints_b[0].is_some() { &pat.tints_b } else { &pat.tints };
                let p_col = if let Some((st0, a0)) = tints[0] {
                    let g_pat = overlay_scalar(g, rgba[1]);
                    let k0 = gradient(&st0, g_pat);
                    let mut pc = [0, 1, 2].map(|i| rgba[i] * (1.0 - a0) + k0[i] * a0);
                    if let Some((st1, a1)) = tints[1] {
                        let t1 = (a1 * rgba[0]).clamp(0.0, 1.0);
                        let k1 = gradient(&st1, g_pat);
                        pc = [0, 1, 2].map(|i| pc[i] + (k1[i] - pc[i]) * t1);
                    }
                    if let Some((st2, a2)) = tints[2] {
                        let t2 = (a2 * rgba[2]).clamp(0.0, 1.0);
                        let k2 = gradient(&st2, g_pat);
                        pc = [0, 1, 2].map(|i| pc[i] + (k2[i] - pc[i]) * t2);
                    }
                    pc
                } else {
                    [0, 1, 2].map(|i| overlay_scalar(g, rgba[i]))
                };
                let w = (pat.opacity * rgba[3]).clamp(0.0, 1.0);
                c = [0, 1, 2].map(|i| c[i] + (p_col[i] - c[i]) * w);
            }
            for l in &sub.layers {
                let (l_stops, l_weight) = if is_b {
                    match l.stops_b {
                        Some((st, w)) => (st, w),
                        None => continue,
                    }
                } else {
                    if l.weight <= 0.0 {
                        continue;
                    }
                    (l.stops, l.weight)
                };
                let p = turn([uv[0] * l.scale[0], uv[1] * l.scale[1]], l.rot);
                let m = l.mask.sample(p[0] + l.shift[0], p[1] + l.shift[1], foot * l.scale[0].abs().max(l.scale[1].abs()));
                let t = (if l.invert { 1.0 - m } else { m }) * l_weight;
                let k = gradient(&l_stops, g);
                c = [0, 1, 2].map(|i| c[i] + (k[i] - c[i]) * t);
            }
            c
        };
        let ca = eval_set(stops, sub.alpha, false);
        let cb = if want_b { sub.stops_b.as_ref().map(|sb| eval_set(sb, sub.alpha_b, true)) } else { None };
        (ca, cb)
    }

    /// Apply the three `speculartex` (`c6f46e79`) albedo stages on linear RGB:
    /// 1. `spec.R` × `albedovariationblendamount` -> Colour Set B lerp
    /// 2. `spec.G` -> curvature gain S-curve + sRGB→linear + pivoted Overlay
    /// 3. `spec.B` -> pivoted Linear Light
    fn apply_specular(&self, sub: &Sub, mut c: [f32; 3], cb: Option<[f32; 3]>, spec_rgb: [f32; 3]) -> [f32; 3] {
        // 1. Colour Set B blend via speculartex.R
        if let Some(cb) = cb {
            let w = (self.albedo_var * spec_rgb[0]).clamp(0.0, 1.0);
            if w > 0.0 {
                c = [0, 1, 2].map(|i| c[i] + (cb[i] - c[i]) * w);
            }
        }
        // 2. Curvature S-curve + sRGB→linear + pivoted Overlay via speculartex.G
        if sub.curv_blend != 0.0 {
            let g = spec_rgb[1].clamp(0.0, 1.0);
            let g_s = if sub.curv_mult == 0.0 {
                0.5
            } else {
                let t = if g < 0.5 { g } else { 1.0 - g };
                let p = (2.0 * t).powf(sub.curv_mult);
                if g < 0.5 { 0.5 * p } else { 1.0 - 0.5 * p }
            };
            let g_lin = srgb_to_linear(g_s);
            let piv = self.curv_pivot_lin.clamp(1e-4, 1.0 - 1e-4);
            let w = sub.curv_blend;
            c = [0, 1, 2].map(|i| {
                let ci = c[i];
                let ov = if ci < piv { (g_lin * ci) / piv } else { 1.0 - ((1.0 - g_lin) * (1.0 - ci)) / (1.0 - piv) };
                ci + (ov - ci) * w
            });
        }
        // 3. Pivoted Linear Light via speculartex.B
        if sub.detail_blend != 0.0 {
            let delta = 2.0 * (spec_rgb[2] - self.detail_pivot);
            let w = sub.detail_blend;
            c = [0, 1, 2].map(|i| {
                let ll = (c[i] + delta).clamp(0.0, 1.0);
                c[i] + (ll - c[i]) * w
            });
        }
        c
    }

    /// Evaluate `[roughness, metallic]` (0..1) for sub-material `sub` at tiling
    /// UV `uv`, matching `ped_standard_muv`'s deferred pixel shader:
    /// 1. `tilematerialmap.R * tileroughnessmultiplier` (and scalar `tilemetallic`,
    ///    or `tilematerialmap.B` when bit `0x10000` of `tileflags | tilepresetflags` is set).
    /// 2. Pivoted Overlay with `speculartex2.G` around `roughnessmapblendmidtone`,
    ///    blended by `roughnessmapblendamount`.
    /// 3. Up to 4 tint-mask layers (`tintmaskroughness` / `tintmaskmetallic` ×
    ///    their respective opacities).
    /// 4. Toksvig / LEADR normal-to-roughness variance conservation for sub-texel
    ///    `tilenormalmap` micro-weave lost to mip-averaging (matching retail
    ///    `ped_standard_muv`'s pre-GBuffer normal-variance `spec_AA`):
    ///    `r_eff = (r^4 + 2 * var_lost)^(1/4)`.
    fn surface_mr(&self, sub: &Sub, uv: [f32; 2], foot: f32, gutter: bool, spec2_g: Option<f32>, baked_normal: bool) -> [f32; 2] {
        let turn = |p: [f32; 2], (sn, cs): (f32, f32)| [p[0] * cs - p[1] * sn, p[0] * sn + p[1] * cs];
        let tile_uv = turn([uv[0] * sub.scale, uv[1] * sub.scale], sub.rot);
        let tile_foot = foot * sub.scale.abs();
        let mut r = match &sub.tile_rough {
            Some(t) => if gutter { t.mean() } else { t.sample(tile_uv[0], tile_uv[1], tile_foot) },
            None => 0.5,
        };
        r = (r * sub.rough_mult).clamp(0.0, 1.0);
        let mut m = if sub.use_metal_map {
            match &sub.tile_metal {
                Some(t) => if gutter { t.mean() } else { t.sample(tile_uv[0], tile_uv[1], tile_foot) },
                None => sub.metallic,
            }
        } else {
            sub.metallic
        }
        .clamp(0.0, 1.0);
        if let Some(g) = spec2_g {
            if sub.rough_blend > 0.0 {
                let g = g.clamp(0.0, 1.0);
                let p = self.rough_pivot.clamp(1e-4, 1.0 - 1e-4);
                let ov = if r < p { (r * g) / p } else { 1.0 - ((1.0 - r) * (1.0 - g)) / (1.0 - p) };
                r = (r + (ov - r) * sub.rough_blend).clamp(0.0, 1.0);
            }
        }
        if !gutter {
            for l in &sub.layers {
                if l.rough_weight <= 0.0 && l.metal_weight <= 0.0 {
                    continue;
                }
                let p = turn([uv[0] * l.scale[0], uv[1] * l.scale[1]], l.rot);
                let mv = l.mask.sample(p[0] + l.shift[0], p[1] + l.shift[1], foot * l.scale[0].abs().max(l.scale[1].abs()));
                let mask = if l.invert { 1.0 - mv } else { mv };
                if l.rough_weight > 0.0 {
                    let w = (mask * l.rough_weight).clamp(0.0, 1.0);
                    r = (r + (l.rough - r) * w).clamp(0.0, 1.0);
                }
                if l.metal_weight > 0.0 {
                    let w = (mask * l.metal_weight).clamp(0.0, 1.0);
                    m = (m + (l.metal - m) * w).clamp(0.0, 1.0);
                }
            }
        }
        if let Some(ntex) = sub.tile_normal.as_deref() {
            let b = sub.detail_normal_blend.clamp(0.0, 2.0);
            if b > 1e-4 {
                let var_lost = (ntex.lost_variance(tile_foot, baked_normal && !gutter) * b * b).min(0.5);
                if var_lost > 1e-6 {
                    let r2 = r * r;
                    r = (r2 * r2 + 2.0 * var_lost).sqrt().sqrt().clamp(0.0, 1.0);
                }
            }
        }
        [r, m]
    }

    /// The tile's material map alpha of sub-material `s` at tiling UV `uv`
    /// (0..1); None when the sub-material has no tile.
    fn cover(&self, s: usize, uv: [f32; 2], foot: f32) -> Option<f32> {
        let sub = self.subs.get(s)?;
        let t = sub.cover.as_ref()?;
        let p = [uv[0] * sub.scale, uv[1] * sub.scale];
        let (sn, cs) = sub.rot;
        Some(t.sample(p[0] * cs - p[1] * sn, p[0] * sn + p[1] * cs, foot * sub.scale.abs()))
    }
}

/// One triangle of a garment for the bake: its corners in the texture (UV0)
/// and in the tiling space (UV1).
#[derive(Clone, Copy, Debug)]
pub struct Tri {
    pub uv0: [[f32; 2]; 3],
    pub uv1: [[f32; 2]; 3],
    /// The part number of its first vertex (the raw vertex colour's green
    /// byte / 4, 0-7).
    pub sub: u8,
    /// True when the three corners do not share the same vertex sub-material
    /// (`sub0 != sub1 || sub0 != sub2`). On decimated/LOD garments without a
    /// `materialid` texture, cross-island seam-bridge triangles span wide UV0
    /// jumps with mismatched corner sub-materials and must not overwrite the
    /// underlying UV0 islands they cross.
    pub mixed_sub: bool,
    /// Its material has no `materialid` texture of its own (a lens that
    /// shares its frame's texture): its texels take `sub` even where the
    /// texture's map has one.
    pub per_vertex: bool,
    /// Its material is alpha-blended (`ped_standard_muv_alpha*`): its texels
    /// take `speculartex.A * tilematerialmap.A` as their alpha.
    pub glass: bool,
    /// Its material is cutout (`ped_standard_muv_cutout*`): its texels take
    /// `min(speculartex.A, tilematerialmap.A)` (with optional `hard_alpha`
    /// sharpening around 0.5) as their alpha.
    pub cutout: bool,
    /// `hardalphablend` (`e9437406`, 0..1) when `cutout` is true.
    pub hard_alpha: f32,
}

/// Which `UV0` axis/axes and lower tile indices (`-1` for `[-1, 0) + [0, 1]`,
/// or `0` for `[0, 1) + [1, 2]`) a UDIM fabric bake unfolds across.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Udim2 {
    /// Horizontal 2-tile UDIM on `UV0.u` -> `2W × H` canvas.
    U(i32),
    /// Vertical 2-tile UDIM on `UV0.v` -> `W × 2H` canvas.
    V(i32),
    /// 2D 2×2 UDIM on both `UV0.u` and `UV0.v` -> `2W × 2H` canvas.
    UV(i32, i32),
}

impl Udim2 {
    /// Lower UDIM tile index (`-1` or `0`; U lower bound for `UV`).
    #[inline]
    pub fn base(self) -> i32 {
        match self {
            Udim2::U(b) | Udim2::V(b) | Udim2::UV(b, _) => b,
        }
    }

    /// True when unfolding vertically only (`W × 2H`).
    #[inline]
    pub fn is_v(self) -> bool {
        matches!(self, Udim2::V(_))
    }

    /// True when unfolding both axes (`2W × 2H`).
    #[inline]
    pub fn is_uv(self) -> bool {
        matches!(self, Udim2::UV(_, _))
    }

    /// Horizontal tile count (`2` for `U` / `UV`, `1` for `V`).
    #[inline]
    pub fn wide_k(self) -> u32 {
        match self {
            Udim2::U(_) | Udim2::UV(_, _) => 2,
            Udim2::V(_) => 1,
        }
    }

    /// Vertical tile count (`2` for `V` / `UV`, `1` for `U`).
    #[inline]
    pub fn tall_k(self) -> u32 {
        match self {
            Udim2::V(_) | Udim2::UV(_, _) => 2,
            Udim2::U(_) => 1,
        }
    }

    /// Single-tile dimensions `(tile_w, tile_h)` of an unfolded `(w, h)` canvas.
    #[inline]
    pub fn tile_dims(self, w: u32, h: u32) -> (u32, u32) {
        ((w / self.wide_k()).max(1), (h / self.tall_k()).max(1))
    }

    /// Remap a `UV0` coordinate into `[0, 1]` on the unfolded UDIM canvas.
    #[inline]
    pub fn unfold_uv(self, uv: [f32; 2]) -> [f32; 2] {
        match self {
            Udim2::U(b) => [unfold_udim2_u(uv[0], b), uv[1]],
            Udim2::V(b) => [uv[0], unfold_udim2_v(uv[1], b)],
            Udim2::UV(bu, bv) => [unfold_udim2_u(uv[0], bu), unfold_udim2_v(uv[1], bv)],
        }
    }

    /// Short cache-key tag distinguishing axis and lower tile index.
    pub fn cache_tag(self) -> String {
        match self {
            Udim2::U(b) => format!("u{b}"),
            Udim2::V(b) => format!("v{b}"),
            Udim2::UV(bu, bv) => format!("u{bu}v{bv}"),
        }
    }

    /// Viewer image-key suffix distinguishing unfolded UDIM layout.
    #[inline]
    pub fn key_tag(self) -> &'static str {
        match self {
            Udim2::U(_) => "#udim2",
            Udim2::V(_) => "#udim2v",
            Udim2::UV(_, _) => "#udim2uv",
        }
    }

    /// Export filename suffix distinguishing unfolded UDIM layout.
    #[inline]
    pub fn file_suffix(self) -> &'static str {
        match self {
            Udim2::U(_) => "_udim2",
            Udim2::V(_) => "_udim2v",
            Udim2::UV(_, _) => "_udim2uv",
        }
    }

    /// Tile an RGBA8 single-tile image to match this unfolded canvas.
    pub fn tile_rgba(self, px: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
        match self {
            Udim2::U(_) => (w * 2, h, tile_rgba_2x_wide(px, w, h)),
            Udim2::V(_) => (w, h * 2, tile_rgba_2x_tall(px, w, h)),
            Udim2::UV(_, _) => {
                let wide = tile_rgba_2x_wide(px, w, h);
                (w * 2, h * 2, tile_rgba_2x_tall(&wide, w * 2, h))
            }
        }
    }
}

/// Integer `(du, dv)` UDIM tile relocation applied to a colliding minority
/// sub-material (`sub`) inside source tile `(src_u, src_v)` so overlapping
/// same-tile shells (such as an inward-facing collar lining stacked on the
/// outer shell's `UV0`) bake into a non-colliding quadrant while keeping
/// wrapped `speculartex`/`speculartex2`/`bumptex` sampling identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubTileShift {
    pub src_u: i32,
    pub src_v: i32,
    pub sub: u8,
    pub du: i32,
    pub dv: i32,
}

/// Complete UDIM unfolding plan for a garment fabric bake: optional 1D/2D
/// canvas unfold plus optional integer tile relocations for same-tile
/// multi-sub-material `UV0` overlaps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UdimPlan {
    pub udim: Option<Udim2>,
    pub shifts: Vec<SubTileShift>,
}

impl UdimPlan {
    /// True when any UDIM unfolding or sub-material tile relocation is active.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.udim.is_some() || !self.shifts.is_empty()
    }

    /// Integer `[du, dv]` shift for a triangle with `uv0`, vertex sub-material
    /// `sub`, `per_vertex`, and `mixed_sub`.
    #[inline]
    pub fn shift_for(&self, uv0: [[f32; 2]; 3], sub: u8, per_vertex: bool, mixed_sub: bool) -> [i32; 2] {
        if self.shifts.is_empty() || !per_vertex || mixed_sub {
            return [0, 0];
        }
        let cu = (uv0[0][0] + uv0[1][0] + uv0[2][0]) / 3.0;
        let cv = (uv0[0][1] + uv0[1][1] + uv0[2][1]) / 3.0;
        if !cu.is_finite() || !cv.is_finite() {
            return [0, 0];
        }
        let tu = cu.floor() as i32;
        let tv = cv.floor() as i32;
        let s = sub & 7;
        for sh in &self.shifts {
            if sh.src_u == tu && sh.src_v == tv && sh.sub == s {
                return [sh.du, sh.dv];
            }
        }
        [0, 0]
    }

    /// Apply integer tile shifts to `tris` in place (call before `bake_with_normal_udim`).
    pub fn apply_to_tris(&self, tris: &mut [Tri]) {
        if self.shifts.is_empty() {
            return;
        }
        for t in tris.iter_mut() {
            let [du, dv] = self.shift_for(t.uv0, t.sub, t.per_vertex, t.mixed_sub);
            if du != 0 || dv != 0 {
                for q in &mut t.uv0 {
                    q[0] += du as f32;
                    q[1] += dv as f32;
                }
            }
        }
    }

    /// Apply integer tile shifts matching `tris` to `stitch_tris` in place
    /// (call before `Udim2::unfold_uv`).
    pub fn apply_to_stitch_tris(&self, tris: &[Tri], stitch_tris: &mut [StitchTri]) {
        if self.shifts.is_empty() {
            return;
        }
        for (t, st) in tris.iter().zip(stitch_tris.iter_mut()) {
            let [du, dv] = self.shift_for(t.uv0, t.sub, t.per_vertex, t.mixed_sub);
            if du != 0 || dv != 0 {
                for q in &mut st.uv0 {
                    q[0] += du as f32;
                    q[1] += dv as f32;
                }
            }
        }
    }

    /// Deterministic cache-key tag encoding both `udim` and any sub-material shifts.
    pub fn cache_tag(&self) -> String {
        let mut s = self.udim.map_or_else(String::new, |u| u.cache_tag());
        for sh in &self.shifts {
            s.push_str(&format!("_s{}_{}_{}_{}_{}", sh.src_u, sh.src_v, sh.sub, sh.du, sh.dv));
        }
        s
    }
}

/// A baked garment texture.
pub struct Baked {
    pub w: u32,
    pub h: u32,
    /// RGBA8, sRGB colour.
    pub px: Vec<u8>,
    /// Optional glTF 2.0 `metallicRoughnessTexture` (RGBA8 linear: R = 255,
    /// G = roughness, B = metallic, A = 255), baked when `bake_mr` is true.
    pub mr_px: Option<Vec<u8>>,
    /// Optional tangent-space normal map (RGBA8 DirectX green) with
    /// `tilenormalmap` RNM-composited onto garment `bumptex` at `(w, h)`.
    pub nrm_px: Option<Vec<u8>>,
    /// With `detail`: the sub-material whose weave is left to the shader.
    pub main: Option<usize>,
    /// When a 2-tile horizontal (`2W × H`) or vertical (`W × 2H`) UDIM split
    /// was unfolded, the unfolded axis and lower tile index (`-1` or `0`).
    pub udim2: Option<Udim2>,
}

/// Remap a 2-tile horizontal UDIM `UV0.u` coordinate (`[base, base + 2]`) into
/// `[0, 1]` on a `2W × H` horizontally-unfolded fabric canvas.
#[inline]
pub fn unfold_udim2_u(u: f32, base: i32) -> f32 {
    (u - base as f32) * 0.5
}

/// Remap a 2-tile vertical UDIM `UV0.v` coordinate (`[base, base + 2]`) into
/// `[0, 1]` on a `W × 2H` vertically-unfolded fabric canvas.
#[inline]
pub fn unfold_udim2_v(v: f32, base: i32) -> f32 {
    (v - base as f32) * 0.5
}

/// Repeat an RGBA8 image horizontally side-by-side to `(2 * w) × h` so both
/// halves of an unfolded 2-tile horizontal UDIM canvas sample identical wrapped `UV0` texels.
pub fn tile_rgba_2x_wide(px: &[u8], w: u32, h: u32) -> Vec<u8> {
    let row_bytes = (w as usize) * 4;
    let mut out = Vec::with_capacity(row_bytes * 2 * (h as usize));
    for y in 0..(h as usize) {
        let row = &px[y * row_bytes..(y + 1) * row_bytes];
        out.extend_from_slice(row);
        out.extend_from_slice(row);
    }
    out
}

/// Repeat an RGBA8 image vertically top-and-bottom to `w × (2 * h)` so both
/// halves of an unfolded 2-tile vertical UDIM canvas sample identical wrapped `UV0` texels.
pub fn tile_rgba_2x_tall(px: &[u8], w: u32, h: u32) -> Vec<u8> {
    let bytes = (w as usize) * (h as usize) * 4;
    let src = &px[..bytes.min(px.len())];
    let mut out = Vec::with_capacity(bytes * 2);
    out.extend_from_slice(src);
    out.extend_from_slice(src);
    out
}

/// Detect whether `tris` span an adjacent 2-tile UDIM pair on `axis`
/// (`0` = `UV0.u`, `1` = `UV0.v`: `[-1, 0) + [0, 1]` -> `Some(-1)` or
/// `[0, 1) + [1, 2]` -> `Some(0)`) whose two tiles collide on wrapped `UV0`
/// with conflicting `UV1` coordinates or sub-material IDs (e.g. inner/outer
/// garment shells authored in adjacent UDIM tiles).
fn detect_udim2_axis(tris: &[Tri], axis: usize) -> Option<i32> {
    const G: usize = 128;
    const MARGIN: f32 = 0.05;
    if tris.is_empty() {
        return None;
    }
    let multi_tri = tris.len() > 16;
    let mut c_neg1 = 0usize;
    let mut c_zero = 0usize;
    let mut c_pos1 = 0usize;
    let mut min_a = f32::INFINITY;
    let mut max_a = f32::NEG_INFINITY;
    for t in tris {
        let u_lo = t.uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let u_hi = t.uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max);
        let v_lo = t.uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        let v_hi = t.uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max);
        let du0 = u_hi - u_lo;
        let dv0 = v_hi - v_lo;
        if !du0.is_finite()
            || !dv0.is_finite()
            || (t.mixed_sub && (du0 > 0.25 || dv0 > 0.25))
            || (multi_tri && du0 > 0.30 && dv0 > 0.30)
        {
            continue;
        }
        let area = (t.uv0[1][0] - t.uv0[0][0]) * (t.uv0[2][1] - t.uv0[0][1])
            - (t.uv0[2][0] - t.uv0[0][0]) * (t.uv0[1][1] - t.uv0[0][1]);
        if !area.is_finite() || area.abs() < 1e-9 {
            continue;
        }
        let (a_lo, a_hi) = if axis == 0 { (u_lo, u_hi) } else { (v_lo, v_hi) };
        min_a = min_a.min(a_lo);
        max_a = max_a.max(a_hi);
        let ca = (t.uv0[0][axis] + t.uv0[1][axis] + t.uv0[2][axis]) / 3.0;
        match ca.floor() as i32 {
            -1 => c_neg1 += 1,
            0 => c_zero += 1,
            1 => c_pos1 += 1,
            _ => return None,
        }
    }
    let base = if c_neg1 > 0 && c_zero > 0 && c_pos1 == 0 && min_a >= -1.0 - MARGIN && max_a <= 1.0 + MARGIN {
        -1
    } else if c_zero > 0 && c_pos1 > 0 && c_neg1 == 0 && min_a >= 0.0 - MARGIN && max_a <= 2.0 + MARGIN {
        0
    } else {
        return None;
    };
    // Only unfold when the two UDIM tiles actually collide on wrapped UV0 with
    // differing UV1 coordinates or differing sub-material IDs (avoids doubling
    // canvas size for non-overlapping or identically-mapped halves).
    let mut tile0_uv1: Vec<Option<([f32; 2], u8)>> = vec![None; G * G];
    let mut tile1_uv1: Vec<Option<([f32; 2], u8)>> = vec![None; G * G];
    for t in tris {
        let du0 = t.uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max)
            - t.uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let dv0 = t.uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max)
            - t.uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        if (t.mixed_sub && (du0 > 0.25 || dv0 > 0.25)) || (multi_tri && du0 > 0.30 && dv0 > 0.30) {
            continue;
        }
        let ca = (t.uv0[0][axis] + t.uv0[1][axis] + t.uv0[2][axis]) / 3.0;
        let slot = if (ca.floor() as i32) == base { &mut tile0_uv1 } else { &mut tile1_uv1 };
        let p = t.uv0.map(|q| [q[0] * G as f32, q[1] * G as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if !area.is_finite() || area.abs() < 1e-6 {
            continue;
        }
        let x0 = p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64;
        let x1 = p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64;
        let y0 = p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64;
        let y1 = p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64;
        if (x1 - x0) > 4 * G as i64 || (y1 - y0) > 4 * G as i64 {
            continue;
        }
        let sub = t.sub & 7;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let q = [x as f32 + 0.5, y as f32 + 0.5];
                let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                if b1 < 0.0 || b2 < 0.0 || b1 + b2 > 1.0 {
                    continue;
                }
                let k = (y.rem_euclid(G as i64) * G as i64 + x.rem_euclid(G as i64)) as usize;
                let uv1 = [0, 1].map(|i| t.uv1[0][i] + (t.uv1[1][i] - t.uv1[0][i]) * b1 + (t.uv1[2][i] - t.uv1[0][i]) * b2);
                if slot[k].is_none() {
                    slot[k] = Some((uv1, sub));
                }
            }
        }
    }
    let conflicts = (0..G * G)
        .filter(|&k| match (tile0_uv1[k], tile1_uv1[k]) {
            (Some((a, sa)), Some((b, sb))) => {
                (a[0] - b[0]).abs() > 0.005 || (a[1] - b[1]).abs() > 0.005 || sa != sb
            }
            _ => false,
        })
        .count();
    (conflicts >= 8).then_some(base)
}

/// Detect whether `tris` span an adjacent 2-tile horizontal UDIM pair on `UV0.u`
/// (`[-1, 0) + [0, 1]` -> `Some(-1)` or `[0, 1) + [1, 2]` -> `Some(0)`) whose
/// two tiles collide on wrapped `UV0`.
pub fn detect_udim2_u_base(tris: &[Tri]) -> Option<i32> {
    detect_udim2_axis(tris, 0)
}

/// Detect whether `tris` span an adjacent 2-tile horizontal (`UV0.u`),
/// vertical (`UV0.v`), or 2D 2×2 (`UV0.u` + `UV0.v`) UDIM layout whose tiles
/// collide on wrapped `UV0` with differing `UV1` coordinates or sub-material IDs.
pub fn detect_udim2(tris: &[Tri]) -> Option<Udim2> {
    match (detect_udim2_axis(tris, 0), detect_udim2_axis(tris, 1)) {
        (Some(bu), Some(bv)) => Some(Udim2::UV(bu, bv)),
        (Some(bu), None) => Some(Udim2::U(bu)),
        (None, Some(bv)) => Some(Udim2::V(bv)),
        (None, None) => None,
    }
}

/// Detect the complete UDIM unfolding + same-tile multi-sub-material relocation
/// plan for `tris`.
///
/// In addition to cross-tile UDIM collisions ([`detect_udim2`]), `ped_standard_*muv*`
/// garments can author two shells with distinct per-vertex sub-material IDs
/// (`_COLOR0.g >> 2`) on the exact same wrapped `UV0` region inside the same
/// UDIM tile (for example, an inward-facing inner collar lining stacked onto
/// the outer collar's `UV0`). Because retail evaluates `_COLOR0.g >> 2` per pixel
/// while baked atlases store one colour per `UV0` texel, relocating the minority
/// colliding sub-material by an integer `(du, dv)` tile shift into a non-colliding
/// quadrant of the unfolded UDIM canvas preserves both shells cleanly without
/// changing `speculartex`/`speculartex2`/`bumptex` sampling.
pub fn detect_udim_plan(tris: &[Tri]) -> UdimPlan {
    const G: usize = 128;
    const MIN_COLLISION_CELLS: usize = 8;

    let mut udim = detect_udim2(tris);
    if tris.is_empty() || !tris.iter().any(|t| t.per_vertex && !t.mixed_sub) {
        return UdimPlan { udim, shifts: Vec::new() };
    }

    let multi_tri = tris.len() > 16;
    // Per tile `(tu, tv)` -> `G*G` bitmask of `1 << sub` (bits 0..8)
    let mut tile_masks: std::collections::BTreeMap<(i32, i32), Vec<u8>> = std::collections::BTreeMap::new();
    // Per `(tu, tv, sub)` -> cell count in `G*G`
    let mut sub_areas: HashMap<(i32, i32, u8), usize> = HashMap::new();
    // All occupied integer tiles (even non-per_vertex) so upgrades never collide
    let mut all_tiles: std::collections::BTreeSet<(i32, i32)> = std::collections::BTreeSet::new();

    for t in tris {
        let u_lo = t.uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let u_hi = t.uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max);
        let v_lo = t.uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        let v_hi = t.uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max);
        let du0 = u_hi - u_lo;
        let dv0 = v_hi - v_lo;
        if !du0.is_finite()
            || !dv0.is_finite()
            || (t.mixed_sub && (du0 > 0.25 || dv0 > 0.25))
            || (multi_tri && du0 > 0.30 && dv0 > 0.30)
        {
            continue;
        }
        let cu = (t.uv0[0][0] + t.uv0[1][0] + t.uv0[2][0]) / 3.0;
        let cv = (t.uv0[0][1] + t.uv0[1][1] + t.uv0[2][1]) / 3.0;
        if !cu.is_finite() || !cv.is_finite() {
            continue;
        }
        let tu = cu.floor() as i32;
        let tv = cv.floor() as i32;
        if !(-1..=1).contains(&tu) || !(-1..=1).contains(&tv) {
            return UdimPlan { udim, shifts: Vec::new() };
        }
        all_tiles.insert((tu, tv));
        if !t.per_vertex || t.mixed_sub {
            continue;
        }
        let p = t.uv0.map(|q| [q[0] * G as f32, q[1] * G as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if !area.is_finite() || area.abs() < 1e-6 {
            continue;
        }
        let x0 = p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64;
        let x1 = p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64;
        let y0 = p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64;
        let y1 = p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64;
        if (x1 - x0) > 4 * G as i64 || (y1 - y0) > 4 * G as i64 {
            continue;
        }
        let s = t.sub & 7;
        let bit = 1u8 << s;
        let grid = tile_masks.entry((tu, tv)).or_insert_with(|| vec![0u8; G * G]);
        let area_entry = sub_areas.entry((tu, tv, s)).or_insert(0);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let q = [x as f32 + 0.5, y as f32 + 0.5];
                let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                if b1 < 0.0 || b2 < 0.0 || b1 + b2 > 1.0 {
                    continue;
                }
                let k = (y.rem_euclid(G as i64) * G as i64 + x.rem_euclid(G as i64)) as usize;
                if (grid[k] & bit) == 0 {
                    grid[k] |= bit;
                    *area_entry += 1;
                }
            }
        }
    }

    // Identify minority colliding `(tu, tv, sub)` entries in each tile.
    let mut to_relocate: Vec<(i32, i32, u8)> = Vec::new();
    for (&(tu, tv), grid) in &tile_masks {
        let mut pair_counts = [[0usize; 8]; 8];
        for &m in grid {
            if m.count_ones() < 2 {
                continue;
            }
            for a in 0..8usize {
                if (m & (1u8 << a)) == 0 {
                    continue;
                }
                for b in (a + 1)..8usize {
                    if (m & (1u8 << b)) != 0 {
                        pair_counts[a][b] += 1;
                    }
                }
            }
        }
        // Sort colliding pairs by overlap descending and greedily pick the
        // minority sub-material in each unresolved pair.
        let mut pairs: Vec<(usize, u8, u8)> = Vec::new();
        for a in 0..8u8 {
            for b in (a + 1)..8u8 {
                let c = pair_counts[a as usize][b as usize];
                if c >= MIN_COLLISION_CELLS {
                    pairs.push((c, a, b));
                }
            }
        }
        pairs.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)).then_with(|| x.2.cmp(&y.2)));
        let mut moved_mask = 0u8;
        for (_, a, b) in pairs {
            if (moved_mask & ((1u8 << a) | (1u8 << b))) != 0 {
                continue;
            }
            let area_a = sub_areas.get(&(tu, tv, a)).copied().unwrap_or(0);
            let area_b = sub_areas.get(&(tu, tv, b)).copied().unwrap_or(0);
            // Relocate the smaller-area sub-material (tie-break: higher sub ID).
            let victim = if area_a < area_b { a } else { b };
            moved_mask |= 1u8 << victim;
            to_relocate.push((tu, tv, victim));
        }
    }

    if to_relocate.is_empty() {
        return UdimPlan { udim, shifts: Vec::new() };
    }

    // Ensure `udim` covers all existing occupied tiles and provides room for
    // relocated sub-materials without exceeding a 2×2 grid.
    let min_u = all_tiles.iter().map(|&(u, _)| u).min().unwrap_or(0);
    let max_u = all_tiles.iter().map(|&(u, _)| u).max().unwrap_or(0);
    let min_v = all_tiles.iter().map(|&(_, v)| v).min().unwrap_or(0);
    let max_v = all_tiles.iter().map(|&(_, v)| v).max().unwrap_or(0);
    if max_u - min_u > 1 || max_v - min_v > 1 {
        return UdimPlan { udim, shifts: Vec::new() };
    }
    let u_base = if max_u > 0 { 0 } else if min_u < 0 { -1 } else { 0 };
    let v_base = if max_v > 0 { 0 } else if min_v < 0 { -1 } else { -1 };
    let upgraded = match udim {
        Some(Udim2::UV(bu, bv)) => Udim2::UV(bu, bv),
        Some(Udim2::U(bu)) => Udim2::UV(bu, v_base),
        Some(Udim2::V(bv)) => Udim2::UV(u_base, bv),
        None => {
            if min_u == 0 && max_u == 0 && min_v == 0 && max_v == 0 {
                Udim2::U(0)
            } else if min_u == max_u {
                Udim2::U(u_base)
            } else if min_v == max_v {
                Udim2::V(v_base)
            } else {
                Udim2::UV(u_base, v_base)
            }
        }
    };
    let quadrants: Vec<(i32, i32)> = match upgraded {
        Udim2::U(bu) => vec![(bu, min_v), (bu + 1, min_v)],
        Udim2::V(bv) => vec![(min_u, bv), (min_u, bv + 1)],
        Udim2::UV(bu, bv) => vec![(bu, bv), (bu + 1, bv), (bu, bv + 1), (bu + 1, bv + 1)],
    };

    // Track per-quadrant occupancy after removing victims from their source tile.
    let mut quad_masks: HashMap<(i32, i32), Vec<u8>> = tile_masks.into_iter().collect();
    let mut victim_cells: Vec<(i32, i32, u8, Vec<usize>)> = Vec::new();
    for &(tu, tv, sub) in &to_relocate {
        let bit = 1u8 << sub;
        let mut cells = Vec::new();
        if let Some(grid) = quad_masks.get_mut(&(tu, tv)) {
            for (k, m) in grid.iter_mut().enumerate() {
                if (*m & bit) != 0 {
                    *m &= !bit;
                    cells.push(k);
                }
            }
        }
        victim_cells.push((tu, tv, sub, cells));
    }

    let mut shifts = Vec::new();
    for (tu, tv, sub, cells) in victim_cells {
        let bit = 1u8 << sub;
        // Prefer an empty quadrant, else any quadrant with `< MIN_COLLISION_CELLS`
        // overlap against other sub-materials already in that quadrant.
        let best_quad = quadrants
            .iter()
            .copied()
            .filter(|&(qu, qv)| (qu, qv) != (tu, tv))
            .map(|(qu, qv)| {
                let is_empty = !all_tiles.contains(&(qu, qv))
                    && quad_masks.get(&(qu, qv)).is_none_or(|g| g.iter().all(|&m| m == 0));
                let conflicts = quad_masks.get(&(qu, qv)).map_or(0usize, |g| {
                    cells.iter().filter(|&&k| (g[k] & !bit) != 0).count()
                });
                (qu, qv, is_empty, conflicts)
            })
            .filter(|&(_, _, _, conflicts)| conflicts < MIN_COLLISION_CELLS)
            .min_by_key(|&(qu, qv, is_empty, conflicts)| (conflicts, !is_empty, (qu - tu).abs() + (qv - tv).abs()));

        if let Some((qu, qv, _, _)) = best_quad {
            let dest = quad_masks.entry((qu, qv)).or_insert_with(|| vec![0u8; G * G]);
            for &k in &cells {
                dest[k] |= bit;
            }
            shifts.push(SubTileShift { src_u: tu, src_v: tv, sub, du: qu - tu, dv: qv - tv });
        } else {
            // Restore cells if no collision-free quadrant exists.
            let src = quad_masks.entry((tu, tv)).or_insert_with(|| vec![0u8; G * G]);
            for &k in &cells {
                src[k] |= bit;
            }
        }
    }

    if !shifts.is_empty() {
        udim = Some(upgraded);
    }
    UdimPlan { udim, shifts }
}

/// Direct repeating tile texture for a single-sub `ped_standard_muv_cutout*`
/// material whose `UV0` triangles stack/overlap with conflicting `UV1`
/// coordinates (e.g. multi-card frayed denim hems). Bound to `TEXCOORD_1`
/// pre-transformed by [`transform_tile_uv`] so stacked cards sample their own
/// exact repeating cutout alpha without overwriting each other in `UV0`.
pub struct CutoutTile {
    pub w: u32,
    pub h: u32,
    /// RGBA8 sRGB repeating tile with cutout alpha (`tilematerialmap.A` + optional `hard_alpha`).
    pub px: Vec<u8>,
    /// Optional 4×4 uniform glTF 2.0 `metallicRoughnessTexture` (linear `G = roughness, B = metallic`).
    pub mr_px: Option<(u32, u32, Vec<u8>)>,
    /// `tilescale` applied to `TEXCOORD_1` before rotation.
    pub scale: f32,
    /// `(sin(tilerotation), cos(tilerotation))` matching `Fabric::colour_sets` / `Fabric::cover`.
    pub rot: (f32, f32),
    /// Single sub-material index (`0..8`) baked into this tile.
    pub sub: usize,
}

/// Transform a garment `TEXCOORD_1` coordinate into repeating tile UV space
/// matching `ped_standard_muv`'s `rot(uv * scale)`.
pub fn transform_tile_uv(uv: [f32; 2], scale: f32, rot: (f32, f32)) -> [f32; 2] {
    let p = [uv[0] * scale, uv[1] * scale];
    [p[0] * rot.1 - p[1] * rot.0, p[0] * rot.0 + p[1] * rot.1]
}

/// Detect whether `tris` stack/overlap heavily in `UV0` with conflicting
/// wrapped `UV1 * scale` tile coordinates (at least 16 cells and `>= 10%` of
/// covered `256×256` UV0 cells), which would corrupt a `UV1 -> UV0` fabric bake.
pub fn has_conflicting_uv0_overlap(tris: &[Tri], scale: f32) -> bool {
    const G: usize = 256;
    if tris.is_empty() || !scale.is_finite() || scale.abs() <= 1e-4 {
        return false;
    }
    let mut seen: Vec<Option<[f32; 2]>> = vec![None; G * G];
    let mut conflict = vec![false; G * G];
    let mut covered = 0usize;
    let mut conflicts = 0usize;
    let multi_tri = tris.len() > 16;
    for t in tris {
        let du0 = t.uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max)
            - t.uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let dv0 = t.uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max)
            - t.uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        if (t.mixed_sub && (du0 > 0.25 || dv0 > 0.25)) || (multi_tri && du0 > 0.30 && dv0 > 0.30) {
            continue;
        }
        let p = t.uv0.map(|q| [q[0] * G as f32, q[1] * G as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 || !area.is_finite() {
            continue;
        }
        let x0 = p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64;
        let x1 = p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64;
        let y0 = p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64;
        let y1 = p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64;
        if (x1 - x0) > 4 * G as i64 || (y1 - y0) > 4 * G as i64 {
            continue;
        }
        for y in y0..=y1 {
            for x in x0..=x1 {
                let q = [x as f32 + 0.5, y as f32 + 0.5];
                let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                if b1 < 0.0 || b2 < 0.0 || b1 + b2 > 1.0 {
                    continue;
                }
                let k = (y.rem_euclid(G as i64) * G as i64 + x.rem_euclid(G as i64)) as usize;
                let uv1 = [0, 1].map(|i| t.uv1[0][i] + (t.uv1[1][i] - t.uv1[0][i]) * b1 + (t.uv1[2][i] - t.uv1[0][i]) * b2);
                let tu = uv1[0] * scale;
                let tv = uv1[1] * scale;
                match seen[k] {
                    None => {
                        seen[k] = Some([tu, tv]);
                        covered += 1;
                    }
                    Some([pu, pv]) if !conflict[k] => {
                        let du = (tu - pu).rem_euclid(1.0);
                        let du = du.min(1.0 - du);
                        let dv = (tv - pv).rem_euclid(1.0);
                        let dv = dv.min(1.0 - dv);
                        if du > 0.15 || dv > 0.15 {
                            conflict[k] = true;
                            conflicts += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    conflicts >= 16 && conflicts * 10 >= covered
}

impl Fabric {
    /// Bake a direct repeating tile (`CutoutTile`) for a single-sub
    /// `ped_standard_muv_cutout*` primitive whose cutout alpha comes from
    /// `tilematerialmap.A` (not `speculartex.A`) and whose `UV0` triangles
    /// collide heavily with conflicting `UV1` coordinates. Returns `None` when
    /// the standard `UV0` fabric bake should be used instead.
    #[allow(clippy::too_many_arguments)]
    pub fn bake_cutout_tile(
        &self,
        tris: &[Tri],
        spec: Option<(u32, u32, &[u8])>,
        spec2: Option<(u32, u32, &[u8])>,
        ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
        bake_mr: bool,
    ) -> Option<CutoutTile> {
        const G: usize = 256;
        if tris.is_empty() || !tris.iter().all(|t| t.cutout) {
            return None;
        }
        let s = (tris[0].sub & 7) as usize;
        if !tris.iter().all(|t| !t.mixed_sub && (t.sub & 7) as usize == s) {
            return None;
        }
        let sub = self.subs.get(s).filter(|sr| sr.stops.is_some())?;
        if !sub.scale.is_finite() || sub.scale.abs() <= 1e-4 {
            return None;
        }
        let cover = sub.cover.as_ref()?;
        if !cover.mips[0].2.iter().any(|&a| a < 128) {
            return None;
        }
        if !has_conflicting_uv0_overlap(tris, sub.scale) {
            return None;
        }
        // Rasterize covered UV0 cells at 256×256 to verify single-sub `ids`,
        // opaque `speculartex.A`, mean `speculartex` / `speculartex2.G`, and
        // mean `UV1` (for low-frequency wash/pattern layers on stacked fringe cards).
        let mut cov = vec![false; G * G];
        let mut cov_count = 0usize;
        let mut uv1_sum = [0.0f64; 2];
        let mut uv1_cnt = 0usize;
        let multi_tri = tris.len() > 16;
        for t in tris {
            let du0 = t.uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max)
                - t.uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
            let dv0 = t.uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max)
                - t.uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
            if multi_tri && du0 > 0.30 && dv0 > 0.30 {
                continue;
            }
            for q in t.uv1 {
                uv1_sum[0] += q[0] as f64;
                uv1_sum[1] += q[1] as f64;
                uv1_cnt += 1;
            }
            let p = t.uv0.map(|q| [q[0] * G as f32, q[1] * G as f32]);
            let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
            if area.abs() < 1e-6 || !area.is_finite() {
                continue;
            }
            let x0 = p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64;
            let x1 = p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64;
            let y0 = p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64;
            let y1 = p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64;
            if (x1 - x0) > 4 * G as i64 || (y1 - y0) > 4 * G as i64 {
                continue;
            }
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let q = [x as f32 + 0.5, y as f32 + 0.5];
                    let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                    let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                    if b1 < 0.0 || b2 < 0.0 || b1 + b2 > 1.0 {
                        continue;
                    }
                    let k = (y.rem_euclid(G as i64) * G as i64 + x.rem_euclid(G as i64)) as usize;
                    if !cov[k] {
                        cov[k] = true;
                        cov_count += 1;
                    }
                }
            }
        }
        if cov_count == 0 {
            return None;
        }
        let mean_uv1 = if uv1_cnt > 0 {
            [(uv1_sum[0] / uv1_cnt as f64) as f32, (uv1_sum[1] / uv1_cnt as f64) as f32]
        } else {
            [0.5, 0.5]
        };
        if !tris[0].per_vertex {
            if let Some(id_map) = ids(G as u32, G as u32) {
                if id_map.len() >= G * G {
                    let matching = (0..G * G).filter(|&k| cov[k] && id_map[k] as usize == s).count();
                    if matching * 20 < cov_count * 19 {
                        return None;
                    }
                }
            }
        }
        let spec = spec.filter(|&(w, h, p)| w > 0 && h > 0 && p.len() >= (w * h * 4) as usize);
        let mean_spec_rgb = if let Some((spw, sph, spx)) = spec {
            let mut sum = [0.0f64; 3];
            let mut cut_cells = 0usize;
            for k in 0..G * G {
                if !cov[k] {
                    continue;
                }
                let uf = ((k % G) as f32 + 0.5) / G as f32;
                let vf = ((k / G) as f32 + 0.5) / G as f32;
                let sp = sample_rgba_bilinear(spw, sph, spx, uf, vf);
                if sp[3] < 0.5 {
                    cut_cells += 1;
                }
                for ch in 0..3 {
                    sum[ch] += sp[ch] as f64;
                }
            }
            // If `speculartex.A` itself punches silhouette holes in UV0, keep the UV0 bake.
            if cut_cells * 100 > cov_count {
                return None;
            }
            let inv = 1.0 / cov_count as f64;
            Some([(sum[0] * inv) as f32, (sum[1] * inv) as f32, (sum[2] * inv) as f32])
        } else {
            None
        };
        let spec2 = spec2.filter(|&(w, h, p)| w > 0 && h > 0 && p.len() >= (w * h * 4) as usize);
        let mean_spec2_g = spec2.map(|(s2w, s2h, s2p)| {
            let mut sum = 0.0f64;
            for k in 0..G * G {
                if !cov[k] {
                    continue;
                }
                let uf = ((k % G) as f32 + 0.5) / G as f32;
                let vf = ((k / G) as f32 + 0.5) / G as f32;
                sum += sample_rgba_bilinear(s2w, s2h, s2p, uf, vf)[1] as f64;
            }
            (sum / cov_count as f64) as f32
        });
        let (cw, ch) = (cover.mips[0].0, cover.mips[0].1);
        let (tw, th) = sub
            .tile
            .as_ref()
            .map_or((cw, ch), |t| (cw.max(t.mips[0].0), ch.max(t.mips[0].1)));
        if tw == 0 || th == 0 {
            return None;
        }
        let stops = sub.stops.as_ref().unwrap();
        let hard_alpha = tris[0].hard_alpha;
        let want_b = mean_spec_rgb.is_some_and(|sp| self.albedo_var > 0.0 && sp[0] > 0.0);
        let turn = |p: [f32; 2], (sn, cs): (f32, f32)| [p[0] * cs - p[1] * sn, p[0] * sn + p[1] * cs];
        let matches_tile_xform = |scale: [f32; 2], rot: (f32, f32)| {
            (scale[0] - sub.scale).abs() < 1e-3
                && (scale[1] - sub.scale).abs() < 1e-3
                && (rot.0 - sub.rot.0).abs() < 1e-3
                && (rot.1 - sub.rot.1).abs() < 1e-3
        };
        let eval_set = |base_stops: &[[f32; 3]; 3], base_alpha: f32, is_b: bool, g: f32, u: f32, v: f32| -> [f32; 3] {
            let mut c = gradient(base_stops, g).map(|x| x * base_alpha + (1.0 - base_alpha) * g);
            if let Some(pat) = &sub.pattern {
                let rgba = if matches_tile_xform(pat.scale, pat.rot) {
                    pat.map.level(0, u + pat.shift[0], v + pat.shift[1])
                } else {
                    let p = turn([mean_uv1[0] * pat.scale[0], mean_uv1[1] * pat.scale[1]], pat.rot);
                    pat.map.sample(p[0] + pat.shift[0], p[1] + pat.shift[1], 0.0)
                };
                let tints = if is_b && pat.tints_b[0].is_some() { &pat.tints_b } else { &pat.tints };
                let p_col = if let Some((st0, a0)) = tints[0] {
                    let g_pat = overlay_scalar(g, rgba[1]);
                    let k0 = gradient(&st0, g_pat);
                    let mut pc = [0, 1, 2].map(|i| rgba[i] * (1.0 - a0) + k0[i] * a0);
                    if let Some((st1, a1)) = tints[1] {
                        let t1 = (a1 * rgba[0]).clamp(0.0, 1.0);
                        let k1 = gradient(&st1, g_pat);
                        pc = [0, 1, 2].map(|i| pc[i] + (k1[i] - pc[i]) * t1);
                    }
                    if let Some((st2, a2)) = tints[2] {
                        let t2 = (a2 * rgba[2]).clamp(0.0, 1.0);
                        let k2 = gradient(&st2, g_pat);
                        pc = [0, 1, 2].map(|i| pc[i] + (k2[i] - pc[i]) * t2);
                    }
                    pc
                } else {
                    [0, 1, 2].map(|i| overlay_scalar(g, rgba[i]))
                };
                let w = (pat.opacity * rgba[3]).clamp(0.0, 1.0);
                c = [0, 1, 2].map(|i| c[i] + (p_col[i] - c[i]) * w);
            }
            for l in &sub.layers {
                let (l_stops, l_weight) = if is_b {
                    match l.stops_b {
                        Some((st, w)) => (st, w),
                        None => continue,
                    }
                } else {
                    if l.weight <= 0.0 {
                        continue;
                    }
                    (l.stops, l.weight)
                };
                let m = if matches_tile_xform(l.scale, l.rot) {
                    l.mask.level(0, u + l.shift[0], v + l.shift[1])
                } else {
                    let p = turn([mean_uv1[0] * l.scale[0], mean_uv1[1] * l.scale[1]], l.rot);
                    l.mask.sample(p[0] + l.shift[0], p[1] + l.shift[1], 0.0)
                };
                let t = (if l.invert { 1.0 - m } else { m }) * l_weight;
                let k = gradient(&l_stops, g);
                c = [0, 1, 2].map(|i| c[i] + (k[i] - c[i]) * t);
            }
            c
        };
        let mut px = vec![0u8; (tw as usize) * (th as usize) * 4];
        for y in 0..th as usize {
            let v = (y as f32 + 0.5) / th as f32;
            for x in 0..tw as usize {
                let u = (x as f32 + 0.5) / tw as f32;
                let g = sub.tile.as_ref().map_or(0.5, |t| t.level(0, u, v));
                let ca = eval_set(stops, sub.alpha, false, g, u, v);
                let cb = want_b
                    .then(|| sub.stops_b.as_ref().map(|sb| eval_set(sb, sub.alpha_b, true, g, u, v)))
                    .flatten();
                let c = match mean_spec_rgb {
                    Some(sp) => self.apply_specular(sub, ca, cb, sp),
                    None => ca,
                };
                let a = apply_hard_alpha_blend(cover.level(0, u, v), hard_alpha);
                let o = (y * tw as usize + x) * 4;
                px[o] = (srgb(c[0]) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                px[o + 1] = (srgb(c[1]) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                px[o + 2] = (srgb(c[2]) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                px[o + 3] = (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
        let mr_px = bake_mr.then(|| {
            let [r, m] = self.surface_mr(sub, [0.0, 0.0], 0.0, true, mean_spec2_g, false);
            let rb = (r * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            let mb = (m * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            (4u32, 4u32, [255u8, rb, mb, 255u8].repeat(16))
        });
        Some(CutoutTile { w: tw, h: th, px, mr_px, scale: sub.scale, rot: sub.rot, sub: s })
    }
}

/// Bake the fabric into a garment texture.
///
/// When `spec` (`speculartex`, slot `c6f46e79`, RGBA8) is provided, its R/G/B
/// channels drive Colour Set B wear, curvature Overlay, and Linear Light in
/// linear space — matching `ped_standard_muv`. Otherwise `shade` (`speculartex2`,
/// slot `739e3d0d`, RGBA8) is used as a fallback multiplier (G / 125).
///
/// When `bake_mr` is true, also bakes a glTF 2.0 `metallicRoughnessTexture`
/// (`G` = roughness, `B` = metallic) from `tilematerialmap.R/B`, per-sub
/// `tileroughnessmultiplier` / `tilemetallic` / `tileflags`, `spec2.G`
/// (`speculartex2`, slot `739e3d0d`), and tint-mask roughness/metallic layers.
///
/// `ids` gives the sub-material per texel at a size (the garment's `materialid`
/// texture, red channel x 63); without it the sub-material is each triangle's
/// part number. None when no triangle maps into the texture.
///
/// With `detail` the weave of the garment's main sub-material (the one with
/// a tile that covers most texels) is left to the shader: its texels are
/// baked at the tile's mean value and marked with alpha 255, all others get
/// alpha 0, and the sub-material is returned. Without it every texel's
/// alpha is 255 (glass: the tile's material map alpha).
#[allow(clippy::too_many_arguments)]
pub fn bake(
    sw: u32,
    sh: u32,
    shade: &[u8],
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    tris: &[Tri],
    fab: &Fabric,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
    bake_mr: bool,
) -> Option<Baked> {
    bake_at_res(sw, sh, shade, spec, spec2, tris, fab, ids, detail, bake_mr, crate::export::bake_res())
}

/// Like [`bake`], targeting explicit `target_res` (`0` = `Auto`, keeping the
/// legacy `2048` floor; otherwise scaling via [`crate::export::bake_target_dims`]).
#[allow(clippy::too_many_arguments)]
pub fn bake_at_res(
    sw: u32,
    sh: u32,
    shade: &[u8],
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    tris: &[Tri],
    fab: &Fabric,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
    bake_mr: bool,
    target_res: u32,
) -> Option<Baked> {
    bake_with_normal(sw, sh, shade, spec, spec2, None, tris, fab, ids, detail, bake_mr, false, target_res)
}

/// Like [`bake_at_res`], optionally also compositing each sub-material's
/// mip-filtered `tilenormalmap` (rotated into UV0 tangent space and weighted by
/// `detailnormalblendamount`) onto `base_normal` (garment `bumptex`, upscaled
/// via `resize_normal_rgba` when smaller, or flat `[128, 128, 255, 255]` when
/// `None`) via Reoriented Normal Mapping (`peddeco::blend_normal_rnm`).
#[allow(clippy::too_many_arguments)]
pub fn bake_with_normal(
    sw: u32,
    sh: u32,
    shade: &[u8],
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    base_normal: Option<(u32, u32, &[u8])>,
    tris: &[Tri],
    fab: &Fabric,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
    bake_mr: bool,
    bake_normal: bool,
    target_res: u32,
) -> Option<Baked> {
    bake_with_normal_udim(sw, sh, shade, spec, spec2, base_normal, tris, fab, ids, detail, bake_mr, bake_normal, target_res, None)
}

/// Unwrap a multi-triangle mesh's `uv0` when decimation or UDIM layout places
/// vertices of the same seam triangle in different integer UDIM tiles (e.g.
/// `u = -0.45` and `u = +0.55`, `du = 1.00`, identical modulo `period_u`).
/// Triangles staying within a single tile (such as cross-atlas decimation
/// bridges inside `[0, 1]`) are left untouched so the bridge filter can skip
/// them cleanly.
fn wrap_tri_uv0(uv0: [[f32; 2]; 3], period_u: f32, period_v: f32) -> [[f32; 2]; 3] {
    if !(period_u > 0.0 && period_u.is_finite() && period_v > 0.0 && period_v.is_finite()) {
        return uv0;
    }
    let mut out = uv0;
    let u_min = out.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
    let u_max = out.iter().map(|q| q[0]).fold(f32::MIN, f32::max);
    if u_min.is_finite()
        && u_max.is_finite()
        && (u_max - u_min) > 0.5 * period_u
        && (u_min / period_u).floor() != (u_max / period_u).floor()
    {
        let u_base = out[0][0];
        for q in out.iter_mut().skip(1) {
            let du = q[0] - u_base;
            q[0] -= (du / period_u).round() * period_u;
        }
    }
    let v_min = out.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
    let v_max = out.iter().map(|q| q[1]).fold(f32::MIN, f32::max);
    if v_min.is_finite()
        && v_max.is_finite()
        && (v_max - v_min) > 0.5 * period_v
        && (v_min / period_v).floor() != (v_max / period_v).floor()
    {
        let v_base = out[0][1];
        for q in out.iter_mut().skip(1) {
            let dv = q[1] - v_base;
            q[1] -= (dv / period_v).round() * period_v;
        }
    }
    out
}

/// Like [`bake_with_normal`], optionally unfolding a 2-tile horizontal
/// (`Udim2::U`, `2W × H`) or vertical (`Udim2::V`, `W × 2H`) UDIM span so the
/// two UDIM tiles never overwrite each other's `UV1` coordinates or
/// sub-material IDs while `spec`/`spec2`/`ids`/`base_normal` repeat cleanly
/// across both halves.
#[allow(clippy::too_many_arguments)]
pub fn bake_with_normal_udim(
    sw: u32,
    sh: u32,
    shade: &[u8],
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    base_normal: Option<(u32, u32, &[u8])>,
    tris: &[Tri],
    fab: &Fabric,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
    bake_mr: bool,
    bake_normal: bool,
    target_res: u32,
    udim2: Option<Udim2>,
) -> Option<Baked> {
    const FLAG_OWN: u8 = 1 << 0;
    const FLAG_CLEAR: u8 = 1 << 1;
    const FLAG_CUT: u8 = 1 << 2;
    const FLAG_UV1_FLIP: u8 = 1 << 3;

    let spec = spec.filter(|&(w, h, p)| w > 0 && h > 0 && p.len() >= (w * h * 4) as usize);
    let spec2 = spec2.filter(|&(w, h, p)| w > 0 && h > 0 && p.len() >= (w * h * 4) as usize);
    let base_normal = base_normal.filter(|&(w, h, p)| w > 0 && h > 0 && p.len() >= (w * h * 4) as usize);
    let want_nrm = bake_normal && fab.has_tile_normal();
    let (wide_k, tall_k, u_off, v_off) = match udim2 {
        Some(Udim2::U(b)) => (2u32, 1u32, b as f32, 0.0f32),
        Some(Udim2::V(b)) => (1u32, 2u32, 0.0f32, b as f32),
        Some(Udim2::UV(bu, bv)) => (2u32, 2u32, bu as f32, bv as f32),
        None => (1u32, 1u32, 0.0f32, 0.0f32),
    };
    let (bw, bh) = match spec {
        Some((w, h, _)) => (w, h),
        None => {
            if sw == 0 || sh == 0 || shade.len() < (sw * sh * 4) as usize {
                return None;
            }
            (sw, sh)
        }
    };
    // the weave wants more texels than most shade maps have
    let (w, h) = if target_res == 0 {
        let up = (2048 / bw.max(bh)).max(1);
        let max_tile = (crate::export::MAX_BAKE_RES / wide_k.max(tall_k)).max(1);
        let tw = (bw * up).min(max_tile);
        let th = (bh * up).min(max_tile);
        (tw * wide_k, th * tall_k)
    } else if wide_k > 1 && tall_k > 1 {
        crate::export::bake_grid_target_dims(bw, bh, wide_k, tall_k, target_res)
    } else if wide_k > 1 {
        crate::export::bake_wide_target_dims(bw, bh, wide_k, target_res)
    } else if tall_k > 1 {
        crate::export::bake_tall_target_dims(bw, bh, tall_k, target_res)
    } else {
        crate::export::bake_target_dims(bw, bh, target_res)
    };
    let tile_w = (w / wide_k).max(1);
    let tile_h = (h / tall_k).max(1);
    let _high_res_guard = crate::export::high_res_bake_guard(w, h);
    let n = (w as usize) * (h as usize);
    let ids = ids(tile_w, tile_h);
    // per texel: tiling UV, its footprint, sub-material (255 = no triangle)
    let mut uv = vec![[0f32; 2]; n];
    let mut foot = vec![0f32; n];
    let mut sub = vec![255u8; n];
    // packed per-texel flags: bit 0 = own (`per_vertex`), bit 1 = clear (alpha),
    // bit 2 = cut (cutout), bit 3 = mirrored UV1->UV0 Jacobian (`det < 0`)
    let mut flags = vec![0u8; n];
    // compact 1 byte/px quantized UV1->UV0 tangent rotation angle (`0..255` -> `0..2pi`)
    let mut rot_byte = if want_nrm { vec![0u8; n] } else { Vec::new() };
    let any_hard = tris.iter().any(|t| t.cutout && t.hard_alpha > 0.0);
    let mut hard = if any_hard { vec![0f32; n] } else { Vec::new() };
    let multi_tri = tris.len() > 16;
    let period_u = wide_k as f32;
    let period_v = tall_k as f32;
    for t in tris {
        let uv0 = if multi_tri { wrap_tri_uv0(t.uv0, period_u, period_v) } else { t.uv0 };
        let du0 = uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max)
            - uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let dv0 = uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max)
            - uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        // Decimated LOD meshes can weld vertices across separate UV0 islands,
        // producing giant bridge triangles (either mixed-sub wide along one
        // axis, or same-sub spanning across unrelated islands even after
        // UDIM-tile unwrapping) that would otherwise overwrite unrelated
        // leather/cloth islands in UV0.
        if (t.mixed_sub && (du0 > 0.25 || dv0 > 0.25)) || (multi_tri && (du0 > 0.35 || dv0 > 0.35)) {
            continue;
        }
        let p = uv0.map(|q| [(q[0] - u_off) * tile_w as f32, (q[1] - v_off) * tile_h as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 || !area.is_finite() {
            continue;
        }
        let s = t.sub & 7;
        // how far the tiling UV moves per texel, along x and along y
        let d = |k: usize| {
            let (a, b) = (t.uv1[1][k] - t.uv1[0][k], t.uv1[2][k] - t.uv1[0][k]);
            [(a * (p[2][1] - p[0][1]) - b * (p[1][1] - p[0][1])) / area, (b * (p[1][0] - p[0][0]) - a * (p[2][0] - p[0][0])) / area]
        };
        let (du, dv) = (d(0), d(1));
        let f = (du[0] * du[0] + dv[0] * dv[0]).sqrt().max((du[1] * du[1] + dv[1] * dv[1]).sqrt());
        let uv1_det = du[0] * dv[1] - du[1] * dv[0];
        let uv1_flip = want_nrm && uv1_det < 0.0;
        let tri_rot_byte = if want_nrm {
            let phi = du[1].atan2(du[0]).rem_euclid(std::f32::consts::TAU);
            ((phi / std::f32::consts::TAU) * 256.0).round() as u32 as u8
        } else {
            0
        };
        let tflag = (u8::from(t.per_vertex) * FLAG_OWN)
            | (u8::from(t.glass) * FLAG_CLEAR)
            | (u8::from(t.cutout) * FLAG_CUT)
            | (u8::from(uv1_flip) * FLAG_UV1_FLIP);
        let (x0, x1) = (p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64, p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64);
        let (y0, y1) = (p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64, p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64);
        if (x1 - x0) > 4 * w as i64 || (y1 - y0) > 4 * h as i64 {
            continue;
        }
        for y in y0..=y1 {
            for x in x0..=x1 {
                let q = [x as f32 + 0.5, y as f32 + 0.5];
                let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                // half a texel of slack, so neighbouring triangles leave no holes
                let e = 0.5 / area.abs().sqrt().max(1.0);
                if b1 < -e || b2 < -e || b1 + b2 > 1.0 + e {
                    continue;
                }
                let k = (y.rem_euclid(h as i64) * w as i64 + x.rem_euclid(w as i64)) as usize;
                uv[k] = [0, 1].map(|i| t.uv1[0][i] + (t.uv1[1][i] - t.uv1[0][i]) * b1 + (t.uv1[2][i] - t.uv1[0][i]) * b2);
                foot[k] = f;
                sub[k] = s;
                flags[k] = tflag;
                if want_nrm {
                    rot_byte[k] = tri_rot_byte;
                }
                if any_hard {
                    hard[k] = t.hard_alpha;
                }
            }
        }
    }
    if sub.iter().all(|&s| s == 255) {
        return None;
    }
    // Grow UV islands into uncovered gutters via BFS frontier (scales modestly
    // with resolution up to 16 texels so 4K/8K mipmaps don't bleed seams),
    // clamped within each UDIM tile so adjacent UDIM halves never bleed across.
    let gutter_iters = (4 * (tile_w.max(tile_h) / 2048).max(1)).min(16);
    let (wi, hi, tile_wi, tile_hi) = (w as i64, h as i64, tile_w as i64, tile_h as i64);
    let step_x = |x: i64, dx: i64| -> i64 {
        let tile_base = (x / tile_wi) * tile_wi;
        tile_base + (x - tile_base + dx).rem_euclid(tile_wi)
    };
    let step_y = |y: i64, dy: i64| -> i64 {
        let tile_base = (y / tile_hi) * tile_hi;
        tile_base + (y - tile_base + dy).rem_euclid(tile_hi)
    };
    let mut frontier: Vec<usize> = Vec::new();
    for y in 0..hi {
        let row_off = y * wi;
        for x in 0..wi {
            let k = (row_off + x) as usize;
            if sub[k] == 255 {
                continue;
            }
            let touches_empty = [(1, 0), (-1, 0), (0, 1), (0, -1)].into_iter().any(|(dx, dy)| {
                let j = (step_y(y, dy) * wi + step_x(x, dx)) as usize;
                sub[j] == 255
            });
            if touches_empty {
                frontier.push(k);
            }
        }
    }
    for _ in 0..gutter_iters {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for k in frontier {
            let (x, y) = ((k as i64) % wi, (k as i64) / wi);
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let j = (step_y(y, dy) * wi + step_x(x, dx)) as usize;
                if sub[j] == 255 {
                    uv[j] = uv[k];
                    foot[j] = foot[k];
                    sub[j] = sub[k];
                    flags[j] = flags[k];
                    if want_nrm {
                        rot_byte[j] = rot_byte[k];
                    }
                    if any_hard {
                        hard[j] = hard[k];
                    }
                    next.push(j);
                }
            }
        }
        frontier = next;
    }
    let w_usize = w as usize;
    let tw_usize = tile_w as usize;
    let th_usize = tile_h as usize;
    let sub_at = |k: usize| match (&ids, sub[k]) {
        (Some(v), _) if (flags[k] & FLAG_OWN) == 0 => {
            let (y, x) = (k / w_usize, k % w_usize);
            v[(y % th_usize) * tw_usize + (x % tw_usize)] as usize
        }
        (Some(_), s) => s as usize,
        (None, 255) => 0,
        (None, s) => s as usize,
    };
    // the sub-material whose weave the shader draws
    let main = detail
        .then(|| {
            let mut count = [0usize; 8];
            (0..n).filter(|&k| sub[k] != 255).for_each(|k| count[sub_at(k).min(7)] += 1);
            (0..8).filter(|&s| count[s] > 0 && fab.detail(s).is_some()).max_by_key(|&s| (count[s], 8 - s))
        })
        .flatten();
    let mut px = vec![0u8; n * 4];
    use rayon::prelude::*;
    px.par_chunks_exact_mut(4 * w_usize).enumerate().for_each(|(y, row)| {
        let ty = y % th_usize;
        let vf = (ty as f32 + 0.5) / tile_h as f32;
        let sy_fb = ((ty as u64 * sh as u64) / tile_h as u64).min(sh.saturating_sub(1) as u64) as u32;
        for x in 0..w_usize {
            let k = y * w_usize + x;
            let tx = x % tw_usize;
            let s = sub_at(k);
            let flat = main == Some(s);
            let sub_rec = fab.sub_or_first(s);
            let spec_a = if let Some((spw, sph, spx)) = spec {
                let uf = (tx as f32 + 0.5) / tile_w as f32;
                let sp = sample_rgba_bilinear(spw, sph, spx, uf, vf);
                let want_b = fab.albedo_var > 0.0 && sp[0] > 0.0;
                let c = if let Some(sr) = sub_rec {
                    let (ca, cb) = if sub[k] == 255 {
                        (sr.stops.unwrap()[1], want_b.then(|| sr.stops_b.map(|b| b[1])).flatten())
                    } else {
                        fab.colour_sets(sr, uv[k], foot[k], flat, want_b)
                    };
                    fab.apply_specular(sr, ca, cb, [sp[0], sp[1], sp[2]])
                } else {
                    [0.5; 3]
                };
                for i in 0..3 {
                    row[x * 4 + i] = (srgb(c[i]) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
                sp[3]
            } else {
                // Fallback without `speculartex`: keep legacy shade G / 125 multiplier
                let c = if let Some(sr) = sub_rec {
                    if sub[k] == 255 { sr.stops.unwrap()[1] } else { fab.colour_sets(sr, uv[k], foot[k], flat, false).0 }
                } else {
                    [0.5; 3]
                };
                let sx_fb = ((tx as u64 * sw as u64) / tile_w as u64).min(sw.saturating_sub(1) as u64) as u32;
                let g = shade[(sy_fb * sw + sx_fb) as usize * 4 + 1] as f32 / 125.0;
                for i in 0..3 {
                    row[x * 4 + i] = (srgb(c[i]) * g * 255.0).min(255.0) as u8;
                }
                1.0
            };
            let fl = flags[k];
            row[x * 4 + 3] = if (fl & FLAG_CUT) != 0 {
                // `ped_standard_muv_cutout*`: min(speculartex.A, tilematerialmap.A),
                // optionally sharpened by `hardalphablend` around 0.5.
                let tile_a = if sub[k] == 255 { 1.0 } else { fab.cover(s, uv[k], foot[k]).unwrap_or(1.0) };
                let ha = if any_hard { hard[k] } else { 0.0 };
                let a = apply_hard_alpha_blend(spec_a.min(tile_a), ha);
                (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8
            } else if (fl & FLAG_CLEAR) != 0 {
                // `ped_standard_muv_alpha*`: speculartex.A * tilematerialmap.A
                let tile_a = if sub[k] == 255 { 1.0 } else { fab.cover(s, uv[k], foot[k]).unwrap_or(1.0) };
                let a = (spec_a * tile_a).clamp(0.0, 1.0);
                (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8
            } else if main.is_none() || (flat && sub[k] != 255) {
                255
            } else {
                0
            };
        }
    });
    let mr_px = bake_mr.then(|| {
        let mut mr = vec![0u8; n * 4];
        mr.par_chunks_exact_mut(4 * w_usize).enumerate().for_each(|(y, row)| {
            let ty = y % th_usize;
            let vf = (ty as f32 + 0.5) / tile_h as f32;
            for x in 0..w_usize {
                let k = y * w_usize + x;
                let tx = x % tw_usize;
                let s = sub_at(k);
                let [r, m] = if let Some(sr) = fab.sub_or_first(s) {
                    let s2g = spec2.map(|(s2w, s2h, s2p)| {
                        let uf = (tx as f32 + 0.5) / tile_w as f32;
                        sample_rgba_bilinear(s2w, s2h, s2p, uf, vf)[1]
                    });
                    fab.surface_mr(sr, uv[k], foot[k], sub[k] == 255, s2g, want_nrm)
                } else {
                    [1.0, 0.0]
                };
                row[x * 4] = 255;
                row[x * 4 + 1] = (r * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                row[x * 4 + 2] = (m * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                row[x * 4 + 3] = 255;
            }
        });
        mr
    });
    let nrm_px = want_nrm.then(|| {
        let mut nrm = match base_normal {
            Some((bnw, bnh, bnpx)) => {
                let single = if (bnw, bnh) != (tile_w, tile_h) {
                    crate::export::resize_normal_rgba(bnpx, bnw, bnh, tile_w, tile_h)
                } else {
                    bnpx[..((tile_w as usize) * (tile_h as usize) * 4)].to_vec()
                };
                match udim2 {
                    Some(u2) => u2.tile_rgba(&single, tile_w, tile_h).2,
                    None => single,
                }
            }
            None => {
                let mut flat = vec![0u8; n * 4];
                for chunk in flat.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&[128, 128, 255, 255]);
                }
                flat
            }
        };
        let rot_lut: [(f32, f32); 256] = std::array::from_fn(|i| {
            let a = (i as f32 / 256.0) * std::f32::consts::TAU;
            a.sin_cos()
        });
        nrm.par_chunks_exact_mut(4 * w as usize).enumerate().for_each(|(y, row)| {
            for x in 0..w as usize {
                let k = y * w as usize + x;
                if sub[k] == 255 {
                    continue;
                }
                let s = sub_at(k);
                let Some(sr) = fab.sub_or_first(s) else { continue };
                let Some(ntex) = sr.tile_normal.as_deref() else { continue };
                let blend = sr.detail_normal_blend;
                if blend <= 1e-4 {
                    continue;
                }
                let (sn, cs) = sr.rot;
                let u1 = uv[k][0] * sr.scale;
                let v1 = uv[k][1] * sr.scale;
                let tu = u1 * cs - v1 * sn;
                let tv = u1 * sn + v1 * cs;
                let [tn_x, tn_y] = ntex.sample(tu, tv, foot[k] * sr.scale.abs());
                if tn_x.abs() <= 1e-4 && tn_y.abs() <= 1e-4 {
                    continue;
                }
                // Transform tile tangent normal from tile space -> UV1 -> UV0 via J^T.
                let sgn = if sr.scale < 0.0 { -1.0 } else { 1.0 };
                let nx1 = (cs * tn_x + sn * tn_y) * sgn;
                let ny1 = (-sn * tn_x + cs * tn_y) * sgn;
                let (s_uv, c_uv) = rot_lut[rot_byte[k] as usize];
                let (mut nx0, mut ny0) = if (flags[k] & FLAG_UV1_FLIP) != 0 {
                    (c_uv * nx1 + s_uv * ny1, s_uv * nx1 - c_uv * ny1)
                } else {
                    (c_uv * nx1 - s_uv * ny1, s_uv * nx1 + c_uv * ny1)
                };
                let w_rnm = if blend > 1.0 {
                    nx0 *= blend;
                    ny0 *= blend;
                    1.0
                } else {
                    blend
                };
                let o = x * 4;
                let out = crate::peddeco::blend_normal_rnm([row[o], row[o + 1], row[o + 2]], nx0, ny0, 1.0, w_rnm, false);
                row[o] = out[0];
                row[o + 1] = out[1];
                row[o + 2] = out[2];
            }
        });
        nrm
    });
    Some(Baked { w, h, px, mr_px, nrm_px, main, udim2 })
}

/// Decoded shared `ped_standard_muv` seam-stitch atlas (`2048 × 128` RGBA8)
/// from `textures.rpf`'s global graphics dictionary:
/// - `diffuse` (`ped_stitches_d`): `R` = tint1 mask, `G` = thread greyscale,
///   `B` = tint2 mask, `A` = coverage.
/// - `ma` (`ped_stitches_ma`): `R` = metallic, `G` = roughness.
/// - `normal` (`ped_stitches_n`): `R, G` = tangent-space normal (`127, 127` flat).
pub struct StitchAtlas {
    pub w: u32,
    pub h: u32,
    pub diffuse: Vec<u8>,
    pub ma: Vec<u8>,
    pub normal: Vec<u8>,
}

impl StitchAtlas {
    /// Bilinear sample with `AddressU = WRAP` and `AddressV = WRAP` (matching
    /// `ped_standard_muv`'s retail D3D12 samplers `0x52`/`0x4b`, both `01 01 01`
    /// `WRAP`): garments place symmetrical seam strips in adjacent UDIM tiles
    /// (`u < 0` / `u > 1`), and `ped_stitches_d`'s right edge `x = w - 1` is
    /// opaque piping rather than empty padding.
    fn sample(px: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
        let (wf, hf) = (w as f32, h as f32);
        let (x, y) = (u * wf - 0.5, v * hf - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (wi, hi) = (w as i64, h as i64);
        let at = |dx: i64, dy: i64| -> [f32; 4] {
            let ix = (x0 as i64 + dx).rem_euclid(wi) as usize;
            let iy = (y0 as i64 + dy).rem_euclid(hi) as usize;
            let o = (iy * w as usize + ix) * 4;
            [px[o] as f32 / 255.0, px[o + 1] as f32 / 255.0, px[o + 2] as f32 / 255.0, px[o + 3] as f32 / 255.0]
        };
        let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
        let (wx0, wx1, wy0, wy1) = (1.0 - fx, fx, 1.0 - fy, fy);
        [0, 1, 2, 3].map(|k| (a[k] * wx0 + b[k] * wx1) * wy0 + (c[k] * wx0 + d[k] * wx1) * wy1)
    }
}

/// Load and cache the shared `ped_stitches_d`, `ped_stitches_ma`, and
/// `ped_stitches_n` atlas textures from `textures.rpf` (errors are not cached).
pub fn stitch_atlas(game_root: &Path) -> Result<&'static StitchAtlas, String> {
    static ATLAS: Mutex<Option<&'static StitchAtlas>> = Mutex::new(None);
    let mut guard = ATLAS.lock().unwrap();
    if let Some(a) = *guard {
        return Ok(a);
    }
    let arc = game_root.join("textures.rpf");
    let entries: Vec<crate::scan::Entry> = match crate::names::work_dir()
        .map(|w| crate::scan::index_path(&w.join("index"), "textures.rpf"))
        .and_then(|ixp| crate::scan::load_index(&ixp).ok())
    {
        Some(ix) => ix.entries.into_iter().filter(|e| e.rtype.as_deref() == Some("txd")).collect(),
        None if arc.is_file() => crate::scan::scan_entries_in_memory(&arc, "textures.rpf")
            .map_err(|e| format!("textures.rpf scan: {e}"))?
            .into_iter()
            .filter(|e| e.kind == crate::classify::Kind::RageObj)
            .collect(),
        None => return Err("textures.rpf not found or indexed".into()),
    };
    for e in &entries {
        let Ok(sys) = crate::resource::Resource::load_sys(&arc, e) else { continue };
        let infos = crate::texture::find_textures(&sys);
        if !infos.iter().any(|t| t.name.eq_ignore_ascii_case("ped_stitches_d")) {
            continue;
        }
        let Ok(r) = crate::resource::Resource::load(&arc, e) else { continue };
        let full = crate::texture::find_textures(&r);
        let find = |n: &str| full.iter().find(|t| t.name.eq_ignore_ascii_case(n));
        let (Some(td), Some(tma), Some(tn)) = (find("ped_stitches_d"), find("ped_stitches_ma"), find("ped_stitches_n")) else {
            continue;
        };
        if td.width == 0 || td.height == 0 || tma.width != td.width || tma.height != td.height || tn.width != td.width || tn.height != td.height {
            continue;
        }
        let (Ok(diffuse), Ok(ma), Ok(normal)) = (
            crate::texture::embedded_rgba(&r, td),
            crate::texture::embedded_rgba(&r, tma),
            crate::texture::embedded_rgba(&r, tn),
        ) else {
            continue;
        };
        let leaked: &'static StitchAtlas = Box::leak(Box::new(StitchAtlas { w: td.width, h: td.height, diffuse, ma, normal }));
        *guard = Some(leaked);
        return Ok(leaked);
    }
    Err("ped_stitches_d/ma/n not found in textures.rpf".into())
}

/// One garment triangle carrying both UV0 (garment texture) and UV2 (stitch atlas).
#[derive(Debug, Clone, Copy)]
pub struct StitchTri {
    pub uv0: [[f32; 2]; 3],
    pub uv2: [[f32; 2]; 3],
}

/// Left U boundary of the zipper & piping columns (columns 14–15 of the
/// 16-column `ped_stitches_d` atlas).
pub const ZIPPER_U_MIN: f32 = 0.875;

/// True when `u2` (modulo 1) lands inside one of the three open-zipper teeth
/// cutout strips in `ped_stitches_d` (`A == 0` between open teeth).
#[inline]
pub fn is_open_zipper_u(u2: f32) -> bool {
    if !u2.is_finite() {
        return false;
    }
    let u = u2.rem_euclid(1.0);
    (0.904..=0.918).contains(&u) || (0.935..=0.949).contains(&u) || (0.966..=0.976).contains(&u)
}

/// Summary returned by [`bake_stitches_ex`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StitchBakeResult {
    /// Number of UV0 texels painted with non-zero stitch/zipper coverage.
    pub painted: usize,
    /// Number of UV0 texels inside open-zipper cutout strips whose alpha fell
    /// below 0.5 (signals the caller to enable `MASK` cutout alpha).
    pub cutout_pixels: usize,
}

struct StitchAtlasMips {
    diffuse: Vec<(u32, u32, Vec<u8>)>,
    ma: Vec<(u32, u32, Vec<u8>)>,
    normal: Vec<(u32, u32, Vec<u8>)>,
}

impl StitchAtlasMips {
    /// Build a V-axis mip chain (`w` preserved, `h` halved down to `1`) matched
    /// to `ped_stitches_*`'s vertical strip atlas layout (`2048 x 128`): cleanly
    /// mip-filters high-repeat seams/zippers along `V2` without bleeding across
    /// narrow `U2` columns or blurring open-zipper cutout silhouettes.
    fn build_chain(w: u32, h: u32, src: &[u8], alpha_weighted: bool) -> Vec<(u32, u32, Vec<u8>)> {
        let mut levels = Vec::new();
        if w == 0 || h == 0 || src.len() < (w as usize) * (h as usize) * 4 {
            return levels;
        }
        levels.push((w, h, src[..(w as usize) * (h as usize) * 4].to_vec()));
        let mut ch = h;
        while ch > 1 {
            let nh = (ch / 2).max(1);
            let (_, _, prev) = levels.last().unwrap();
            let mut next = vec![0u8; (w as usize) * (nh as usize) * 4];
            for y in 0..nh {
                let y0 = (y * 2).min(ch - 1) as usize;
                let y1 = (y * 2 + 1).min(ch - 1) as usize;
                for x in 0..w as usize {
                    let o0 = (y0 * w as usize + x) * 4;
                    let o1 = (y1 * w as usize + x) * 4;
                    let dst = (y as usize * w as usize + x) * 4;
                    if alpha_weighted {
                        let a0 = prev[o0 + 3] as f32;
                        let a1 = prev[o1 + 3] as f32;
                        let sum_a = a0 + a1;
                        if sum_a > 1e-3 {
                            for c in 0..3 {
                                let v = (prev[o0 + c] as f32 * a0 + prev[o1 + c] as f32 * a1) / sum_a;
                                next[dst + c] = (v + 0.5).clamp(0.0, 255.0) as u8;
                            }
                        } else {
                            for c in 0..3 {
                                next[dst + c] = ((prev[o0 + c] as u32 + prev[o1 + c] as u32 + 1) / 2) as u8;
                            }
                        }
                        next[dst + 3] = (sum_a * 0.5 + 0.5).clamp(0.0, 255.0) as u8;
                    } else {
                        for c in 0..4 {
                            next[dst + c] = ((prev[o0 + c] as u32 + prev[o1 + c] as u32 + 1) / 2) as u8;
                        }
                    }
                }
            }
            levels.push((w, nh, next));
            ch = nh;
        }
        levels
    }

    fn from_atlas(atlas: &StitchAtlas) -> Self {
        Self {
            diffuse: Self::build_chain(atlas.w, atlas.h, &atlas.diffuse, true),
            ma: Self::build_chain(atlas.w, atlas.h, &atlas.ma, false),
            normal: Self::build_chain(atlas.w, atlas.h, &atlas.normal, false),
        }
    }

    fn sample_chain(chain: &[(u32, u32, Vec<u8>)], u: f32, v: f32, foot_px: f32) -> [f32; 4] {
        if chain.is_empty() {
            return [0.0; 4];
        }
        let max_l = chain.len() - 1;
        let lod = if foot_px > 1.0 && foot_px.is_finite() {
            foot_px.log2().clamp(0.0, max_l as f32)
        } else {
            0.0
        };
        let l0 = (lod.floor() as usize).min(max_l);
        let l1 = (l0 + 1).min(max_l);
        let t = lod - l0 as f32;
        let (w0, h0, ref p0) = chain[l0];
        let a = StitchAtlas::sample(p0, w0, h0, u, v);
        if l0 == l1 || t <= 1e-4 {
            return a;
        }
        let (w1, h1, ref p1) = chain[l1];
        let b = StitchAtlas::sample(p1, w1, h1, u, v);
        [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * t)
    }
}

/// Composite `ped_standard_muv` seam stitches (`ped_stitches_d` / `ped_stitches_ma` /
/// `ped_stitches_n` sampled on `TEXCOORD_2`) directly onto a garment's UV0
/// `diffuse_px` (sRGB RGBA8), optional `mr_px` (glTF metallicRoughness RGBA8:
/// `G` = roughness, `B` = metallic), and optional `normal_px` (tangent normal
/// RGBA8 at its own resolution `(nw, nh)`).
///
/// Matches `ped_standard_muv`'s exact pixel-shader stitch blend:
/// - `weight = clamp(params.blend * ped_stitches_d.A, 0, 1)`
/// - `S = mix(g, grad(tint0, g), tint0.a)`, then `mix(S, grad(tint1, g), tint1.a * R)`
///   and `mix(S, grad(tint2, g), tint2.a * B)` (each tint is a 3-stop gradient via [`matlib::stops`]).
/// - `albedo = mix(albedo, S, weight)` in linear space, `metallic = mix(metallic, ma.R, weight)`,
///   `roughness = mix(roughness, ma.G, weight)`, and `UV2 -> UV0` tangent-space normal blend.
///
/// Returns the number of UV0 texels painted with non-zero stitch coverage.
#[allow(clippy::too_many_arguments)]
pub fn bake_stitches(
    w: u32,
    h: u32,
    diffuse_px: &mut [u8],
    mr_px: Option<&mut [u8]>,
    normal_px: Option<(&mut [u8], u32, u32)>,
    tris: &[StitchTri],
    atlas: &StitchAtlas,
    params: &matlib::StitchParams,
) -> usize {
    bake_stitches_ex(w, h, diffuse_px, mr_px, normal_px, tris, atlas, params).painted
}

/// Like [`bake_stitches`], returning both painted texel count and the number of
/// open-zipper cutout pixels written with alpha `< 0.5`.
#[allow(clippy::too_many_arguments)]
pub fn bake_stitches_ex(
    w: u32,
    h: u32,
    diffuse_px: &mut [u8],
    mr_px: Option<&mut [u8]>,
    mut normal_px: Option<(&mut [u8], u32, u32)>,
    tris: &[StitchTri],
    atlas: &StitchAtlas,
    params: &matlib::StitchParams,
) -> StitchBakeResult {
    const PRIO_MASK: u8 = 0x03;
    const FLAG_FLIP: u8 = 0x80;

    let blend = params.blend.clamp(0.0, 1.0);
    if blend <= 0.0 || w == 0 || h == 0 || diffuse_px.len() < (w * h * 4) as usize || tris.is_empty() {
        return StitchBakeResult::default();
    }
    let _high_res_guard = crate::export::high_res_bake_guard(w, h);
    let mips = StitchAtlasMips::from_atlas(atlas);
    let tints: [Option<([[f32; 3]; 3], f32)>; 3] = params.tints.map(|c| {
        c.filter(|x| x[3] > 0).map(|x| (matlib::stops([x[0], x[1], x[2]]), x[3] as f32 / 255.0))
    });
    let n = (w * h) as usize;
    let mut uv2_map: Vec<[f32; 2]> = vec![[f32::NAN; 2]; n];
    let mut uv2_foot: Vec<f32> = vec![f32::INFINITY; n];
    let mut uv2_prio: Vec<u8> = vec![0u8; n];
    let mut uv2_rot: Vec<u8> = vec![0u8; n];
    let mut any_seam = false;
    let multi_tri = tris.len() > 16;
    let max_edge = |tri: [[f32; 2]; 3]| -> f32 {
        let d = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        d(tri[0], tri[1]).max(d(tri[1], tri[2])).max(d(tri[2], tri[0]))
    };
    let aw = atlas.w as f32;
    let ah = atlas.h as f32;
    for t in tris {
        let u2_span = t.uv2.iter().map(|q| q[0]).fold(f32::MIN, f32::max) - t.uv2.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let v2_span = t.uv2.iter().map(|q| q[1]).fold(f32::MIN, f32::max) - t.uv2.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        if !u2_span.is_finite() || !v2_span.is_finite() {
            continue;
        }
        // Zipper & piping strips live in columns 14-15 (`u2 mod 1 >= 0.875`) and
        // are very narrow in UV2 (`~0.009` wide), so exempt them from the
        // `e2 < 0.5 * e0` shrunk non-seam parking-box filter.
        let is_zipper = t.uv2.iter().all(|q| q[0].is_finite() && q[0].rem_euclid(1.0) >= ZIPPER_U_MIN);
        let min_span = if is_zipper { 1e-5 } else { 1e-4 };
        if u2_span.abs() < min_span && v2_span.abs() < min_span {
            continue;
        }
        let uv0 = if multi_tri { wrap_tri_uv0(t.uv0, 1.0, 1.0) } else { t.uv0 };
        let du0 = uv0.iter().map(|q| q[0]).fold(f32::MIN, f32::max) - uv0.iter().map(|q| q[0]).fold(f32::MAX, f32::min);
        let dv0 = uv0.iter().map(|q| q[1]).fold(f32::MIN, f32::max) - uv0.iter().map(|q| q[1]).fold(f32::MAX, f32::min);
        if multi_tri && (du0 > 0.35 || dv0 > 0.35) {
            continue;
        }
        let e0 = max_edge(uv0);
        let e2 = max_edge(t.uv2);
        if !e0.is_finite() || !e2.is_finite() || (!is_zipper && e2 < 0.5 * e0) {
            continue;
        }
        let p = uv0.map(|q| [q[0] * w as f32, q[1] * h as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 || !area.is_finite() {
            continue;
        }
        // Jacobian of UV2 wrt UV0 pixel coordinates -> mip footprint + tangent rotation.
        let d2 = |k: usize| {
            let (a, b) = (t.uv2[1][k] - t.uv2[0][k], t.uv2[2][k] - t.uv2[0][k]);
            [
                (a * (p[2][1] - p[0][1]) - b * (p[1][1] - p[0][1])) / area,
                (b * (p[1][0] - p[0][0]) - a * (p[2][0] - p[0][0])) / area,
            ]
        };
        let (du2, dv2) = (d2(0), d2(1));
        let foot_px = (dv2[0] * ah).hypot(dv2[1] * ah).max(0.0);
        // Scale U/V derivatives into isotropic atlas texel space before measuring
        // tangent orientation so the 16:1 aspect ratio of `ped_stitches_n`
        // (`2048 x 128`) does not skew the UV2 -> UV0 rotation angle.
        let du2_px = [du2[0] * aw, du2[1] * aw];
        let dv2_px = [dv2[0] * ah, dv2[1] * ah];
        let uv2_det = du2_px[0] * dv2_px[1] - du2_px[1] * dv2_px[0];
        let uv2_flip = uv2_det < 0.0;
        let phi = du2_px[1].atan2(du2_px[0]).rem_euclid(std::f32::consts::TAU);
        let tri_rot_byte = ((phi / std::f32::consts::TAU) * 256.0).round() as u32 as u8;
        let prio: u8 = if is_zipper { 2 } else { 1 };
        let prio_packed = prio | if uv2_flip { FLAG_FLIP } else { 0 };
        let (x0, x1) = (p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor() as i64, p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil() as i64);
        let (y0, y1) = (p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor() as i64, p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil() as i64);
        if (x1 - x0) > 4 * w as i64 || (y1 - y0) > 4 * h as i64 {
            continue;
        }
        let eps = 0.5 / area.abs().sqrt().max(1.0);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let q = [x as f32 + 0.5, y as f32 + 0.5];
                let b1 = ((q[0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (q[1] - p[0][1])) / area;
                let b2 = ((p[1][0] - p[0][0]) * (q[1] - p[0][1]) - (q[0] - p[0][0]) * (p[1][1] - p[0][1])) / area;
                if b1 < -eps || b2 < -eps || b1 + b2 > 1.0 + eps {
                    continue;
                }
                let k = (y.rem_euclid(h as i64) * w as i64 + x.rem_euclid(w as i64)) as usize;
                let cur_prio = uv2_prio[k] & PRIO_MASK;
                // Keep zipper strips over lower-priority seams, and among stacked
                // UV0 strips prefer the crisper (lower-footprint) triangle.
                if prio < cur_prio || (prio == cur_prio && foot_px > uv2_foot[k] * 1.05) {
                    continue;
                }
                uv2_map[k] = [0, 1].map(|i| t.uv2[0][i] + (t.uv2[1][i] - t.uv2[0][i]) * b1 + (t.uv2[2][i] - t.uv2[0][i]) * b2);
                uv2_foot[k] = foot_px;
                uv2_prio[k] = prio_packed;
                uv2_rot[k] = tri_rot_byte;
                any_seam = true;
            }
        }
    }
    if !any_seam {
        return StitchBakeResult::default();
    }

    use rayon::prelude::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let painted = AtomicUsize::new(0);
    let cutout_pixels = AtomicUsize::new(0);
    let wi = w as usize;
    let paint_row = |y: usize, drow: &mut [u8], mut mrow: Option<&mut [u8]>| {
        let mut row_painted = 0usize;
        let mut row_cutout = 0usize;
        let base_k = y * wi;
        for x in 0..wi {
            let k = base_k + x;
            let [u2, v2] = uv2_map[k];
            if !u2.is_finite() || !v2.is_finite() {
                continue;
            }
            let foot_px = uv2_foot[k];
            let d = StitchAtlasMips::sample_chain(&mips.diffuse, u2, v2, foot_px);
            let open_zip = is_open_zipper_u(u2);
            let o = x * 4;
            if open_zip {
                // Open-zipper teeth strip: atlas alpha defines the tooth cutout.
                let a_out = (d[3].clamp(0.0, 1.0) * 255.0).round() as u8;
                drow[o + 3] = a_out;
                if a_out < 128 {
                    row_cutout += 1;
                    // Neutralize gap RGB toward tape/tooth colour so bilinear
                    // filtering at tooth silhouettes does not fringe crimson.
                    if let Some((st0, a0)) = tints[0] {
                        let k0 = gradient(&st0, 0.25);
                        let sc = [0, 1, 2].map(|i| 0.05 * (1.0 - a0) + k0[i] * a0);
                        for i in 0..3 {
                            drow[o + i] = (srgb(sc[i]).clamp(0.0, 1.0) * 255.0).round() as u8;
                        }
                    }
                    continue;
                }
            }
            let weight = (blend * d[3]).clamp(0.0, 1.0);
            if weight <= 1e-4 {
                continue;
            }
            row_painted += 1;
            if !open_zip && drow[o + 3] < 255 {
                let w_byte = (weight * 255.0).round().clamp(0.0, 255.0) as u8;
                drow[o + 3] = drow[o + 3].max(w_byte);
            }
            // Retail `ped_standard_muv` PS gates the stitch albedo blend on
            // `stitchtint[0].a >= 1/255`; when `stitchtint[0]` is unset, base
            // diffuse is preserved while metallic/roughness and normal still blend.
            if let Some((st0, a0)) = tints[0] {
                let g = d[1].clamp(0.0, 1.0);
                let g_lin = srgb_to_linear(g);
                let k0 = gradient(&st0, g);
                let mut sc = [0, 1, 2].map(|i| g_lin * (1.0 - a0) + k0[i] * a0);
                if let Some((st1, a1)) = tints[1] {
                    let t1 = (a1 * d[0]).clamp(0.0, 1.0);
                    let k1 = gradient(&st1, g);
                    sc = [0, 1, 2].map(|i| sc[i] + (k1[i] - sc[i]) * t1);
                }
                if let Some((st2, a2)) = tints[2] {
                    let t2 = (a2 * d[2]).clamp(0.0, 1.0);
                    let k2 = gradient(&st2, g);
                    sc = [0, 1, 2].map(|i| sc[i] + (k2[i] - sc[i]) * t2);
                }
                for i in 0..3 {
                    let base = srgb_to_linear(drow[o + i] as f32 / 255.0);
                    drow[o + i] = (srgb(base + (sc[i] - base) * weight).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            if let Some(mp) = mrow.as_deref_mut() {
                let ma = StitchAtlasMips::sample_chain(&mips.ma, u2, v2, foot_px);
                let dst_r = mp[o + 1] as f32 / 255.0;
                let dst_m = mp[o + 2] as f32 / 255.0;
                // ped_stitches_ma: R = metallic -> glTF B; G = roughness -> glTF G.
                mp[o + 1] = ((dst_r + (ma[1] - dst_r) * weight).clamp(0.0, 1.0) * 255.0).round() as u8;
                mp[o + 2] = ((dst_m + (ma[0] - dst_m) * weight).clamp(0.0, 1.0) * 255.0).round() as u8;
                mp[o + 3] = 255;
            }
        }
        if row_painted > 0 {
            painted.fetch_add(row_painted, Ordering::Relaxed);
        }
        if row_cutout > 0 {
            cutout_pixels.fetch_add(row_cutout, Ordering::Relaxed);
        }
    };
    if let Some(mp) = mr_px.filter(|m| m.len() >= n * 4) {
        diffuse_px[..n * 4]
            .par_chunks_exact_mut(wi * 4)
            .zip(mp[..n * 4].par_chunks_exact_mut(wi * 4))
            .enumerate()
            .for_each(|(y, (drow, mrow))| paint_row(y, drow, Some(mrow)));
    } else {
        diffuse_px[..n * 4]
            .par_chunks_exact_mut(wi * 4)
            .enumerate()
            .for_each(|(y, drow)| paint_row(y, drow, None));
    }

    // Optional tangent-space normal composite at the normal map's own resolution `(nw, nh)`.
    if let Some((npx, nw, nh)) = normal_px.as_mut() {
        let (nwi, nhi) = (*nw as usize, *nh as usize);
        if nwi > 0 && nhi > 0 && npx.len() >= nwi * nhi * 4 {
            let rot_lut: [(f32, f32); 256] = std::array::from_fn(|i| {
                let a = (i as f32 / 256.0) * std::f32::consts::TAU;
                a.sin_cos()
            });
            npx[..nwi * nhi * 4].par_chunks_exact_mut(nwi * 4).enumerate().for_each(|(ny, row)| {
                let sy = (((ny as f32 + 0.5) / *nh as f32) * h as f32).floor().clamp(0.0, (h - 1) as f32) as usize;
                for nx in 0..nwi {
                    let sx = (((nx as f32 + 0.5) / *nw as f32) * w as f32).floor().clamp(0.0, (w - 1) as f32) as usize;
                    let k = sy * wi + sx;
                    let [u2, v2] = uv2_map[k];
                    if !u2.is_finite() || !v2.is_finite() {
                        continue;
                    }
                    let foot_px = uv2_foot[k];
                    let d = StitchAtlasMips::sample_chain(&mips.diffuse, u2, v2, foot_px);
                    let weight = (blend * d[3]).clamp(0.0, 1.0);
                    if weight <= 1e-4 {
                        continue;
                    }
                    let sn = StitchAtlasMips::sample_chain(&mips.normal, u2, v2, foot_px);
                    let nx2 = sn[0] * 2.0 - 1.0;
                    let ny2 = sn[1] * 2.0 - 1.0;
                    // Rotate stitch normal from UV2 tangent space into UV0 tangent space via J^T.
                    let (s_uv, c_uv) = rot_lut[uv2_rot[k] as usize];
                    let flipped = (uv2_prio[k] & FLAG_FLIP) != 0;
                    let (nx0, ny0) = if flipped {
                        (c_uv * nx2 + s_uv * ny2, s_uv * nx2 - c_uv * ny2)
                    } else {
                        (c_uv * nx2 - s_uv * ny2, s_uv * nx2 + c_uv * ny2)
                    };
                    let o = nx * 4;
                    let is_zipper = (uv2_prio[k] & PRIO_MASK) == 2;
                    let out = if is_zipper {
                        // Solid zipper/piping strips replace underlying base fabric detail
                        // normal by `weight` so sub0 leather wrinkles never bleed onto metal teeth.
                        let bx = row[o] as f32 * (2.0 / 255.0) - 1.0;
                        let by = row[o + 1] as f32 * (2.0 / 255.0) - 1.0;
                        let bz = (1.0 - (bx * bx + by * by).min(1.0)).sqrt();
                        let sz = (1.0 - (nx0 * nx0 + ny0 * ny0).min(1.0)).sqrt();
                        let mx = bx + (nx0 - bx) * weight;
                        let my = by + (ny0 - by) * weight;
                        let mz = (bz + (sz - bz) * weight).max(1e-4);
                        let inv = (mx * mx + my * my + mz * mz).sqrt().max(1e-5).recip();
                        [
                            ((mx * inv * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                            ((my * inv * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                            ((mz * inv * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ]
                    } else {
                        crate::peddeco::blend_normal_rnm([row[o], row[o + 1], row[o + 2]], nx0, ny0, 1.0, weight, false)
                    };
                    row[o] = out[0];
                    row[o + 1] = out[1];
                    row[o + 2] = out[2];
                    row[o + 3] = 255;
                }
            });
        }
    }
    StitchBakeResult {
        painted: painted.into_inner(),
        cutout_pixels: cutout_pixels.into_inner(),
    }
}

/// Export raw native-resolution fabric preset source textures (`tilematerialmap`,
/// `tilenormalmap`, `tintablepatternmap`, `tintmaskmap`, and optional seam
/// `StitchAtlas` maps) into `raw_textures/fabric/` using `load` to decode each
/// 64-bit texture hash.
pub fn export_preset_raw_textures_with<F>(
    sink: &crate::rawtex::RawTexSink,
    lib: &Library,
    preset: u32,
    part: &str,
    stitch_atlas: Option<&StitchAtlas>,
    mut load: F,
) where
    F: FnMut(u64) -> Option<(Vec<u8>, u32, u32)>,
{
    if !lib.presets.contains_key(&preset) {
        return;
    }
    let mut cache: HashMap<u64, Option<(Vec<u8>, u32, u32)>> = HashMap::new();
    let mut save_hash = |hex: &str, material: &str, slot: &str, note: Option<String>| {
        let Some(hash) = u64::from_str_radix(hex, 16).ok().filter(|&h| h != 0) else { return };
        let entry = cache.entry(hash).or_insert_with(|| load(hash));
        if let Some((px, w, h)) = entry.as_ref().filter(|(_, w, h)| *w > 0 && *h > 0) {
            let _ = sink.save_rgba(
                "fabric",
                &format!("{hash:016x}.png"),
                px,
                *w,
                *h,
                crate::rawtex::RawTexMeta {
                    part: Some(part.to_string()),
                    material: Some(material.to_string()),
                    slot: Some(slot.to_string()),
                    hash: Some(format!("{hash:016x}")),
                    note,
                },
            );
        }
    };
    for s in 0..8 {
        if lib.colour(preset, s, 0).is_none() {
            continue;
        }
        let mat = format!("preset_{preset:08x}_sub{s}");
        if let Some(tile) = lib.tile(preset, s) {
            let note = Some(format!("tile {}", tile.tile));
            save_hash(&tile.material_map, &mat, "tilematerialmap", note.clone());
            save_hash(&tile.normal_map, &mat, "tilenormalmap", note);
        }
        if let Some(pat) = lib.pattern(preset, s) {
            save_hash(&pat.map, &mat, "tintablepatternmap", Some("pattern layer".into()));
        }
        for l in lib.layers(preset, s) {
            let active = l.tint.is_some_and(|_| l.opacity > 0.0)
                || l.roughness_opacity > 0.0
                || l.metallic_opacity > 0.0;
            if active {
                save_hash(&l.mask_map, &mat, &format!("tintmaskmap_{}", l.layer), Some("tint mask layer".into()));
            }
        }
    }
    if let Some(atlas) = stitch_atlas.filter(|a| a.w > 0 && a.h > 0) {
        let mat = format!("preset_{preset:08x}");
        for (fname, slot, px) in [
            ("stitch_atlas_diffuse.png", "stitch_diffuse", &atlas.diffuse),
            ("stitch_atlas_ma.png", "stitch_ma", &atlas.ma),
            ("stitch_atlas_normal.png", "stitch_normal", &atlas.normal),
        ] {
            if px.len() >= (atlas.w as usize) * (atlas.h as usize) * 4 {
                let _ = sink.save_rgba(
                    "fabric",
                    fname,
                    px,
                    atlas.w,
                    atlas.h,
                    crate::rawtex::RawTexMeta {
                        part: Some(part.to_string()),
                        material: Some(mat.clone()),
                        slot: Some(slot.to_string()),
                        hash: None,
                        note: Some("ped_standard_muv seam stitch atlas".into()),
                    },
                );
            }
        }
    }
}

/// Export raw native-resolution fabric preset source PNGs (tile maps, pattern
/// maps, tint-mask layers, and optional stitch atlas) into `<raw_textures>/fabric/`.
pub fn export_preset_raw_textures(
    sink: &crate::rawtex::RawTexSink,
    game: &Path,
    preset: u32,
    part: &str,
    stitch_atlas: Option<&StitchAtlas>,
) {
    let Some(lib) = library(game) else { return };
    let set = crate::ttpf::global(game);
    export_preset_raw_textures_with(sink, lib, preset, part, stitch_atlas, |hash| {
        let (store, t) = set.get(hash)?;
        let (data, skipped) = store.data_ex(t).ok()?;
        let mip = if skipped == 0 { 0 } else { store.best_mip(t)? };
        crate::ttpf::decode_rgba(t, &data, mip).ok()
    });
}

fn stops_to_srgb(stops: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    stops.map(|rgb| rgb.map(srgb))
}

fn raw_fabric_file(hex: &str) -> Option<String> {
    let h = u64::from_str_radix(hex, 16).ok().filter(|&v| v != 0)?;
    Some(format!("fabric/{h:016x}.png"))
}

/// Build a self-contained JSON recipe of every decoded fabric sub-material
/// (`0..8`), pattern, tint-mask layer, and seam/zipper stitch configuration for
/// `preset` (consumed by `raw_textures/manifest.json` and Blender shader scripts).
pub fn preset_recipe_json_with(lib: &Library, preset: u32, has_stitches: bool) -> Option<serde_json::Value> {
    if !lib.presets.contains_key(&preset) {
        return None;
    }
    let pwear = lib.preset_wear(preset);
    let st_params = lib.stitches(preset);
    let mut subs = Vec::new();
    for s in 0..8usize {
        let Some(c_a) = lib.colour(preset, s, 0) else { continue };
        let stops_a = matlib::stops([c_a[0], c_a[1], c_a[2]]);
        let c_b = lib.colour(preset, s, 2).filter(|x| x[0] != 0 || x[1] != 0 || x[2] != 0 || x[3] != 0);
        let stops_b = c_b.map(|x| matlib::stops([x[0], x[1], x[2]]));
        let tile = lib.tile(preset, s);
        let scale = tile.as_ref().and_then(|t| t.scale).unwrap_or(1.0);
        let sw = lib.sub_wear(preset, s);
        let ss = lib.sub_surface(preset, s);
        let pat = lib.pattern(preset, s);
        let layers: Vec<serde_json::Value> = lib
            .layers(preset, s)
            .into_iter()
            .filter(|l| {
                l.tint.is_some_and(|_| l.opacity > 0.0)
                    || l.roughness_opacity > 0.0
                    || l.metallic_opacity > 0.0
            })
            .map(|l| {
                let l_stops_a = l.tint.map(|c| matlib::stops([c[0], c[1], c[2]]));
                let l_weight_a = l.tint.map_or(0.0, |c| (l.opacity * c[3] as f32 / 255.0).clamp(0.0, 1.0));
                let l_stops_b = l.tint2.map(|c| matlib::stops([c[0], c[1], c[2]]));
                let l_weight_b = l.tint2.map_or(0.0, |c| (l.opacity * c[3] as f32 / 255.0).clamp(0.0, 1.0));
                let l_scale = [l.scale[0].unwrap_or(scale), l.scale[1].or(l.scale[0]).unwrap_or(scale)];
                let l_shift = [l.translation[0].unwrap_or(0.0), l.translation[1].unwrap_or(0.0)];
                serde_json::json!({
                    "layer": l.layer,
                    "mask_map": raw_fabric_file(&l.mask_map),
                    "mask_hash": l.mask_map,
                    "scale": l_scale,
                    "rotation_deg": l.rotation.map(f32::to_degrees).unwrap_or(0.0),
                    "shift": l_shift,
                    "invert": l.invert,
                    "opacity": l.opacity,
                    "weight_a": l_weight_a,
                    "stops_a": l_stops_a,
                    "stops_a_srgb": l_stops_a.as_ref().map(stops_to_srgb),
                    "weight_b": l_weight_b,
                    "stops_b": l_stops_b,
                    "roughness_opacity": l.roughness_opacity,
                    "roughness_value": l.roughness,
                    "metallic_opacity": l.metallic_opacity,
                    "metallic_value": l.metallic,
                })
            })
            .collect();
        let pattern_json = pat.map(|p| {
            let to_tint = |arr: [Option<[u8; 4]>; 3]| -> Vec<serde_json::Value> {
                arr.into_iter()
                    .map(|opt| match opt {
                        Some(c) if c[3] > 0 => {
                            let st = matlib::stops([c[0], c[1], c[2]]);
                            serde_json::json!({
                                "rgba_u8": c,
                                "alpha": c[3] as f32 / 255.0,
                                "stops_linear": st,
                                "stops_srgb": stops_to_srgb(&st),
                            })
                        }
                        _ => serde_json::Value::Null,
                    })
                    .collect()
            };
            let p_scale = [p.scale[0].unwrap_or(scale), p.scale[1].or(p.scale[0]).unwrap_or(scale)];
            let p_shift = [p.translation[0].unwrap_or(0.0), p.translation[1].unwrap_or(0.0)];
            serde_json::json!({
                "map": raw_fabric_file(&p.map),
                "hash": p.map,
                "scale": p_scale,
                "rotation_deg": p.rotation.map(f32::to_degrees).unwrap_or(0.0),
                "shift": p_shift,
                "opacity": p.opacity,
                "tints_a": to_tint(p.tints),
                "tints_b": to_tint(p.tints2),
            })
        });
        let tile_json = tile.map(|t| {
            serde_json::json!({
                "tile_hash": t.tile,
                "material_map": raw_fabric_file(&t.material_map),
                "material_hash": t.material_map,
                "normal_map": raw_fabric_file(&t.normal_map),
                "normal_hash": t.normal_map,
                "scale": t.scale.unwrap_or(1.0),
                "rotation_deg": t.rotation.map(f32::to_degrees).unwrap_or(0.0),
                "detail_normal_blend": ss.detail_normal_blend,
            })
        });
        subs.push(serde_json::json!({
            "index": s,
            "rgba_a_u8": c_a,
            "alpha_a": c_a[3] as f32 / 255.0,
            "stops_a": stops_a,
            "stops_a_srgb": stops_to_srgb(&stops_a),
            "rgba_b_u8": c_b,
            "alpha_b": c_b.map_or(0.0, |x| x[3] as f32 / 255.0),
            "stops_b": stops_b,
            "stops_b_srgb": stops_b.as_ref().map(stops_to_srgb),
            "tile": tile_json,
            "surface": {
                "metallic": ss.metallic,
                "roughness_mult": ss.roughness_mult,
                "roughness_blend": ss.roughness_blend,
                "curvature_mult": sw.curv_mult,
                "curvature_blend": sw.curv_blend,
                "detail_blend": sw.detail_blend,
                "specular_fresnel": ss.specular_fresnel,
                "tile_sheen": ss.tile_sheen,
                "metal_from_tile_b": ss.use_metal_map,
            },
            "pattern": pattern_json,
            "tint_masks": layers,
        }));
    }
    let stitch_tints: Vec<serde_json::Value> = st_params
        .tints
        .into_iter()
        .map(|opt| match opt {
            Some(c) if c[3] > 0 => {
                let st = matlib::stops([c[0], c[1], c[2]]);
                serde_json::json!({
                    "rgba_u8": c,
                    "alpha": c[3] as f32 / 255.0,
                    "stops_linear": st,
                    "stops_srgb": stops_to_srgb(&st),
                })
            }
            _ => serde_json::Value::Null,
        })
        .collect();
    let stitches_json = serde_json::json!({
        "active": has_stitches && st_params.blend > 0.0,
        "blend": st_params.blend,
        "uv_channel": 2,
        "diffuse": if has_stitches { Some("fabric/stitch_atlas_diffuse.png") } else { None },
        "ma": if has_stitches { Some("fabric/stitch_atlas_ma.png") } else { None },
        "normal": if has_stitches { Some("fabric/stitch_atlas_normal.png") } else { None },
        "tints": stitch_tints,
    });
    Some(serde_json::json!({
        "preset": format!("{preset:08x}"),
        "uv_channels": { "base": 0, "tile": 1, "stitch": 2 },
        "albedo_variation_blend": pwear.albedo_var,
        "curvature_pivot_linear": srgb_to_linear(pwear.curv_pivot),
        "detail_pivot": pwear.detail_pivot,
        "roughness_pivot": pwear.roughness_pivot,
        "subs": subs,
        "stitches": stitches_json,
    }))
}

/// Build a JSON fabric/stitch recipe for `preset` using the cached game material library.
pub fn preset_recipe_json(game: &Path, preset: u32, has_stitches: bool) -> Option<serde_json::Value> {
    let lib = library(game)?;
    preset_recipe_json_with(lib, preset, has_stitches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(v: u8) -> Arc<Tex> {
        Arc::new(Tex::new(4, 4, vec![v; 16]))
    }

    fn tri(uv0: [[f32; 2]; 3], sub: u8) -> Tri {
        Tri { uv0, uv1: uv0, sub, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 }
    }

    #[test]
    fn mixed_sub_wide_seam_bridge_triangle_does_not_overwrite_uv_island() {
        let dark = [[0.02, 0.02, 0.02]; 3];
        let bright = [[0.9, 0.5, 0.1]; 3];
        let fab = Fabric {
            subs: vec![
                Sub { stops: Some(dark), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 0.8, rough_blend: 1.0, metallic: 0.0, ..Default::default() },
                Sub { stops: Some(bright), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 0.2, rough_blend: 1.0, metallic: 1.0, ..Default::default() },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let mut tris = full_quad(0).to_vec();
        // Cross-island decimation bridge (`mixed_sub = true`, `du0 = 0.80 > 0.25`)
        // carrying sub 1 across sub 0's UV island: must be ignored.
        tris.push(Tri {
            uv0: [[0.10, 0.10], [0.90, 0.10], [0.50, 0.90]],
            uv1: [[0.10, 0.10], [0.90, 0.10], [0.50, 0.90]],
            sub: 1,
            mixed_sub: true,
            per_vertex: false,
            glass: false,
            cutout: false,
            hard_alpha: 0.0,
        });
        let shade = vec![125u8; 4 * 4 * 4];
        let b = bake(4, 4, &shade, None, None, &tris, &fab, &|_, _| None, false, true).unwrap();
        let mid = ((b.h / 2) * b.w + (b.w / 2)) as usize * 4;
        assert!(b.px[mid] < 80, "expected sub 0 dark leather at center, got {:?}", &b.px[mid..mid + 4]);
        let mr = b.mr_px.as_ref().unwrap();
        assert_eq!(mr[mid + 2], 0, "expected sub 0 non-metallic at center, got metallic={}", mr[mid + 2]);

        // Multi-triangle mesh with a same-sub cross-atlas diagonal bridge
        // (`mixed_sub = false`, `du0 > 0.30 && dv0 > 0.30`, like decimated
        // eyelet-to-hook triangles on `bootstactical` LOD1): must also be ignored.
        let mut grid_tris = Vec::new();
        for gy in 0..4 {
            for gx in 0..4 {
                let (u0, v0) = (gx as f32 * 0.25, gy as f32 * 0.25);
                let (u1, v1) = (u0 + 0.25, v0 + 0.25);
                grid_tris.push(tri([[u0, v0], [u1, v0], [u0, v1]], 0));
                grid_tris.push(tri([[u1, v0], [u1, v1], [u0, v1]], 0));
            }
        }
        grid_tris.push(tri([[0.03, 0.99], [0.98, 0.07], [0.94, 0.13]], 1));
        let b2 = bake(4, 4, &shade, None, None, &grid_tris, &fab, &|_, _| None, false, true).unwrap();
        assert!(b2.px[mid] < 80, "expected sub 0 dark leather under same-sub diagonal bridge, got {:?}", &b2.px[mid..mid + 4]);
        let mr2 = b2.mr_px.as_ref().unwrap();
        assert_eq!(mr2[mid + 2], 0, "expected sub 0 non-metallic under same-sub diagonal bridge, got metallic={}", mr2[mid + 2]);
    }

    fn full_quad(sub: u8) -> [Tri; 2] {
        [tri([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], sub), tri([[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], sub)]
    }

    #[test]
    fn a_print_layer_is_baked_over_the_colour_times_the_shade() {
        let red = [[1.0, 0.0, 0.0]; 3];
        let blue = [[0.0, 0.0, 1.0]; 3];
        let print = Layer {
            mask: flat(255),
            stops: blue,
            weight: 1.0,
            stops_b: None,
            rough: 0.0,
            rough_weight: 0.0,
            metal: 0.0,
            metal_weight: 0.0,
            invert: false,
            scale: [1.0; 2],
            rot: (0.0, 1.0),
            shift: [0.0; 2],
        };
        let fab = Fabric {
            subs: vec![
                Sub { stops: Some(red), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), layers: vec![print], curv_mult: 1.0, rough_mult: 1.0, rough_blend: 1.0, ..Default::default() },
                Sub { stops: Some(red), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 1.0, rough_blend: 1.0, ..Default::default() },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: Default::default(),
        };
        // a 2 x 2 texture covered by two triangles; shade G 125 left, 250 right
        let shade: Vec<u8> = (0..4).flat_map(|k| [0, if k % 2 == 0 { 125 } else { 250 }, 0, 255]).collect();
        let tris = full_quad(0);
        let b = bake(2, 2, &shade, None, None, &tris, &fab, &|_, _| None, false, false).unwrap();
        assert_eq!((b.w, b.h), (2048, 2048));
        assert!(b.mr_px.is_none());
        let at = |x: usize, y: usize| &b.px[(y * b.w as usize + x) * 4..][..4];
        // the print (blue) over the red, the shade kept: x 1 on the left, x 2 (clamped) on the right
        let blue_at = |p: &[u8]| p[0] == 0 && p[1] == 0 && p[2] >= 254 && p[3] == 255;
        assert!(blue_at(at(10, 10)), "{:?}", at(10, 10));
        assert!(blue_at(at(2040, 10)), "{:?}", at(2040, 10));
        // sub-material 1 from the materialid map: red, no print; half the shade at G 62
        let shade_dim: Vec<u8> = (0..4).flat_map(|_| [0, 62, 0, 255]).collect();
        let b = bake(2, 2, &shade_dim, None, None, &tris, &fab, &|w, h| Some(vec![1; (w * h) as usize]), false, false).unwrap();
        let p = &b.px[..4];
        assert!(p[0] > 120 && p[0] < 135 && p[1] == 0 && p[2] == 0, "{p:?}");
        // nothing maps into the texture: no bake
        assert!(bake(2, 2, &shade, None, None, &[], &fab, &|_, _| None, false, false).is_none());
    }

    #[test]
    fn speculartex_rgb_applies_colour_set_b_curvature_and_linear_light() {
        let dark = [[0.04, 0.04, 0.04]; 3];
        let warm = [[0.5, 0.2, 0.05]; 3];
        let fab = Fabric {
            subs: vec![Sub {
                stops: Some(dark),
                alpha: 1.0,
                stops_b: Some(warm),
                alpha_b: 1.0,
                scale: 1.0,
                rot: (0.0, 1.0),
                curv_blend: 1.0,
                curv_mult: 4.0,
                detail_blend: 0.5,
                rough_mult: 1.0,
                rough_blend: 1.0,
                ..Default::default()
            }],
            albedo_var: 1.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: Default::default(),
        };
        let tris = full_quad(0);
        // Neutral speculartex (R=0, G=128, B=128) leaves linear colour near `dark`
        let spec_neutral: Vec<u8> = (0..16).flat_map(|_| [0, 128, 128, 255]).collect();
        let bn = bake(4, 4, &spec_neutral, Some((4, 4, &spec_neutral)), None, &tris, &fab, &|_, _| None, false, false).unwrap();
        let pn = &bn.px[..4];
        // Bright wear + positive curvature + positive detail brightens and shifts warm
        let spec_worn: Vec<u8> = (0..16).flat_map(|_| [255, 220, 200, 255]).collect();
        let bw = bake(4, 4, &spec_worn, Some((4, 4, &spec_worn)), None, &tris, &fab, &|_, _| None, false, false).unwrap();
        let pw = &bw.px[..4];
        assert!(pw[0] > pn[0] + 100 && pw[0] > pw[2] + 40, "neutral={pn:?} worn={pw:?}");
        // Negative curvature darkens significantly
        let spec_dark: Vec<u8> = (0..16).flat_map(|_| [0, 40, 128, 255]).collect();
        let bd = bake(4, 4, &spec_dark, Some((4, 4, &spec_dark)), None, &tris, &fab, &|_, _| None, false, false).unwrap();
        let pd = &bd.px[..4];
        assert!(pd[0] < pn[0] / 2, "neutral={pn:?} dark={pd:?}");
    }

    #[test]
    fn untinted_pattern_overlays_onto_white_base() {
        let white = [[1.0, 1.0, 1.0]; 3];
        // Pink pattern (sRGB 255, 64, 160, 255)
        let pat_px: Vec<u8> = (0..16).flat_map(|_| [255, 64, 160, 255]).collect();
        let pat = PatternLayer {
            map: Arc::new(RgbaTex::new(4, 4, pat_px, true)),
            opacity: 1.0,
            scale: [1.0; 2],
            rot: (0.0, 1.0),
            shift: [0.0; 2],
            tints: [None; 3],
            tints_b: [None; 3],
        };
        let fab = Fabric {
            subs: vec![Sub { stops: Some(white), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), pattern: Some(pat), curv_mult: 1.0, rough_mult: 1.0, rough_blend: 1.0, ..Default::default() }],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: Default::default(),
        };
        let spec_neutral: Vec<u8> = (0..16).flat_map(|_| [0, 128, 128, 255]).collect();
        let b = bake(4, 4, &spec_neutral, Some((4, 4, &spec_neutral)), None, &full_quad(0), &fab, &|_, _| None, false, false).unwrap();
        let p = &b.px[..4];
        // Overlay with g=0.5 is identity -> pink preserved (not white!)
        assert!(p[0] >= 250 && p[1] < 80 && p[2] > 140 && p[2] < 180, "{p:?}");
    }

    #[test]
    fn metallic_roughness_bakes_tile_spec2_and_tint_layers() {
        let white = [[1.0, 1.0, 1.0]; 3];
        // Sub 0: scalar leather/zipper with tile_rough=0.6 * mult=0.5 => base r=0.30, scalar metallic=0.90
        // Sub 1: metal-map mode with tile_rough=0.8, tile_metal=0.4
        // Sub 2: surface-only tint-mask layer overriding roughness=0.2 (weight 0.5) and metallic=1.0 (weight 1.0)
        let surface_layer = Layer {
            mask: flat(255),
            stops: [[0.0; 3]; 3],
            weight: 0.0,
            stops_b: None,
            rough: 0.2,
            rough_weight: 0.5,
            metal: 1.0,
            metal_weight: 1.0,
            invert: false,
            scale: [1.0; 2],
            rot: (0.0, 1.0),
            shift: [0.0; 2],
        };
        let fab = Fabric {
            subs: vec![
                Sub {
                    stops: Some(white),
                    alpha: 1.0,
                    tile_rough: Some(flat(153)), // 153/255 = 0.6
                    scale: 1.0,
                    rot: (0.0, 1.0),
                    curv_mult: 1.0,
                    rough_mult: 0.5,
                    metallic: 0.9,
                    use_metal_map: false,
                    rough_blend: 1.0,
                    ..Default::default()
                },
                Sub {
                    stops: Some(white),
                    alpha: 1.0,
                    tile_rough: Some(flat(204)), // 0.8
                    tile_metal: Some(flat(102)), // 0.4
                    scale: 1.0,
                    rot: (0.0, 1.0),
                    curv_mult: 1.0,
                    rough_mult: 1.0,
                    metallic: 0.0,
                    use_metal_map: true,
                    rough_blend: 1.0,
                    ..Default::default()
                },
                Sub {
                    stops: Some(white),
                    alpha: 1.0,
                    tile_rough: Some(flat(204)), // 0.8
                    scale: 1.0,
                    rot: (0.0, 1.0),
                    layers: vec![surface_layer],
                    curv_mult: 1.0,
                    rough_mult: 1.0,
                    metallic: 0.0,
                    use_metal_map: false,
                    rough_blend: 0.0,
                    ..Default::default()
                },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: Default::default(),
        };
        let spec: Vec<u8> = (0..16).flat_map(|_| [0, 128, 128, 255]).collect();
        // Neutral speculartex2.G (~0.5) is identity at pivot 0.5: sub 0 stays r=0.30 (~77), m=0.90 (~230)
        let spec2_mid: Vec<u8> = (0..16).flat_map(|_| [255, 128, 0, 128]).collect();
        let b0 = bake(4, 4, &spec, Some((4, 4, &spec)), Some((4, 4, &spec2_mid)), &full_quad(0), &fab, &|_, _| None, false, true).unwrap();
        let mr0 = &b0.mr_px.as_ref().unwrap()[..4];
        assert_eq!(mr0[0], 255);
        assert_eq!(mr0[3], 255);
        assert!((mr0[1] as i32 - 77).abs() <= 2, "sub0 neutral mr={mr0:?}");
        assert!((mr0[2] as i32 - 230).abs() <= 1, "sub0 metallic mr={mr0:?}");

        // Glossy speculartex2.G (64/255 ~= 0.251): pivoted overlay at r=0.30, p=0.5 => (0.30 * 0.251) / 0.5 ~= 0.151 (~38)
        let spec2_gloss: Vec<u8> = (0..16).flat_map(|_| [255, 64, 0, 128]).collect();
        let b0g = bake(4, 4, &spec, Some((4, 4, &spec)), Some((4, 4, &spec2_gloss)), &full_quad(0), &fab, &|_, _| None, false, true).unwrap();
        let mr0g = &b0g.mr_px.as_ref().unwrap()[..4];
        assert!((mr0g[1] as i32 - 38).abs() <= 2, "sub0 glossy mr={mr0g:?}");

        // Sub 1 metal-map mode: G ~= 204 (0.8), B ~= 102 (0.4 from tile_metal, ignoring scalar 0.0)
        let b1 = bake(4, 4, &spec, Some((4, 4, &spec)), Some((4, 4, &spec2_mid)), &full_quad(1), &fab, &|_, _| None, false, true).unwrap();
        let mr1 = &b1.mr_px.as_ref().unwrap()[..4];
        assert!((mr1[1] as i32 - 204).abs() <= 2, "sub1 rough mr={mr1:?}");
        assert!((mr1[2] as i32 - 102).abs() <= 2, "sub1 metal-map mr={mr1:?}");

        // Sub 2 tint-mask surface override: r = lerp(0.8, 0.2, 0.5) = 0.5 (~128), m = lerp(0.0, 1.0, 1.0) = 1.0 (255)
        let b2 = bake(4, 4, &spec, Some((4, 4, &spec)), None, &full_quad(2), &fab, &|_, _| None, false, true).unwrap();
        let mr2 = &b2.mr_px.as_ref().unwrap()[..4];
        assert!((mr2[1] as i32 - 128).abs() <= 2, "sub2 layer rough mr={mr2:?}");
        assert_eq!(mr2[2], 255, "sub2 layer metal mr={mr2:?}");
    }

    #[test]
    fn muv_cutout_and_alpha_shader_hashes_match_joaat() {
        let cutout_names = [
            "ped_standard_muv_cutout",
            "ped_standard_muv_cutout_secmo",
            "ped_standard_lod_muv_cutout",
            "ped_standard_muv_blendshape_cutout",
        ];
        assert_eq!(cutout_names.len(), PED_MUV_CUTOUT_SHADERS.len());
        for (&h, &name) in PED_MUV_CUTOUT_SHADERS.iter().zip(&cutout_names) {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), h, "{name}");
            assert!(is_muv_cutout(h));
            assert!(!is_muv_alpha(h));
        }
        let alpha_names = [
            "ped_standard_muv_alpha",
            "ped_standard_muv_alpha_secmo",
            "ped_standard_muv_alpha_blendshape",
            "ped_standard_lod_muv_alpha",
        ];
        assert_eq!(alpha_names.len(), PED_MUV_ALPHA_SHADERS.len());
        for (&h, &name) in PED_MUV_ALPHA_SHADERS.iter().zip(&alpha_names) {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), h, "{name}");
            assert!(is_muv_alpha(h));
            assert!(!is_muv_cutout(h));
        }
        assert_eq!(format!("{:08x}", crate::meta7a::joaat("hardalphablend")), HARD_ALPHA_BLEND_PARAM);
    }

    #[test]
    fn cutout_takes_min_of_spec_alpha_and_tile_cover_while_alpha_multiplies() {
        let white = [[1.0, 1.0, 1.0]; 3];
        let fab = Fabric {
            subs: vec![
                // Sub 0: tilematerialmap.A = 204 (~0.8)
                Sub { stops: Some(white), alpha: 1.0, cover: Some(flat(204)), scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 1.0, rough_blend: 1.0, ..Default::default() },
                // Sub 1: tilematerialmap.A = 51 (~0.2)
                Sub { stops: Some(white), alpha: 1.0, cover: Some(flat(51)), scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 1.0, rough_blend: 1.0, ..Default::default() },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: Default::default(),
        };
        // speculartex.A = 102 (~0.4) on left half, 255 (1.0) on right half (4x4 texture)
        let mut spec = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let i = (y * 4 + x) * 4;
                spec[i..i + 4].copy_from_slice(&[0, 128, 128, if x < 2 { 102 } else { 255 }]);
            }
        }
        // Cutout on sub 0 (tile_a = 0.8): left = min(0.4, 0.8) = 0.4 (~102), right = min(1.0, 0.8) = 0.8 (~204)
        let mut tris_cut0 = full_quad(0);
        tris_cut0.iter_mut().for_each(|t| t.cutout = true);
        let bc0 = bake(4, 4, &spec, Some((4, 4, &spec)), None, &tris_cut0, &fab, &|_, _| None, false, false).unwrap();
        let alpha_at = |b: &Baked, x: usize, y: usize| b.px[(y * b.w as usize + x) * 4 + 3];
        assert!((alpha_at(&bc0, 100, 100) as i32 - 102).abs() <= 2, "cut0 left a={}", alpha_at(&bc0, 100, 100));
        assert!((alpha_at(&bc0, 1900, 100) as i32 - 204).abs() <= 2, "cut0 right a={}", alpha_at(&bc0, 1900, 100));

        // Cutout on sub 1 (tile_a = 0.2): both sides clamped to 0.2 (~51) by tilematerialmap.A
        let mut tris_cut1 = full_quad(1);
        tris_cut1.iter_mut().for_each(|t| t.cutout = true);
        let bc1 = bake(4, 4, &spec, Some((4, 4, &spec)), None, &tris_cut1, &fab, &|_, _| None, false, false).unwrap();
        assert!((alpha_at(&bc1, 100, 100) as i32 - 51).abs() <= 2, "cut1 left a={}", alpha_at(&bc1, 100, 100));
        assert!((alpha_at(&bc1, 1900, 100) as i32 - 51).abs() <= 2, "cut1 right a={}", alpha_at(&bc1, 1900, 100));

        // Alpha (`ped_standard_muv_alpha*`) on sub 0 (tile_a = 0.8):
        // left = 0.4 * 0.8 = 0.32 (~82), right = 1.0 * 0.8 = 0.8 (~204)
        let mut tris_alpha0 = full_quad(0);
        tris_alpha0.iter_mut().for_each(|t| t.glass = true);
        let ba0 = bake(4, 4, &spec, Some((4, 4, &spec)), None, &tris_alpha0, &fab, &|_, _| None, false, false).unwrap();
        assert!((alpha_at(&ba0, 100, 100) as i32 - 82).abs() <= 2, "alpha0 left a={}", alpha_at(&ba0, 100, 100));
        assert!((alpha_at(&ba0, 1900, 100) as i32 - 204).abs() <= 2, "alpha0 right a={}", alpha_at(&ba0, 1900, 100));

        // hardalphablend sharpens around 0.5 without moving the 0.5 threshold
        assert!((apply_hard_alpha_blend(0.4, 0.0) - 0.4).abs() < 1e-6);
        assert!(apply_hard_alpha_blend(0.4, 0.9) < 0.1);
        assert!(apply_hard_alpha_blend(0.6, 0.9) > 0.9);
        assert!((apply_hard_alpha_blend(0.5, 0.9) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn bake_stitches_composites_three_tints_mr_and_normal_on_seams_only() {
        // 4x4 synthetic stitch atlas:
        // left half (u < 0.5): stitch with tint0 only (R=0, G=128, B=0, A=255), cloth thread (M=0, R=200), tilted +X normal
        // right half (u >= 0.5): metallic stud with tint2 mask (R=0, G=128, B=255, A=255), metal (M=255, R=40), tilted +Y normal
        let mut diff_a = vec![0u8; 4 * 4 * 4];
        let mut ma_a = vec![0u8; 4 * 4 * 4];
        let mut nrm_a = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let o = (y * 4 + x) * 4;
                if x < 2 {
                    diff_a[o..o + 4].copy_from_slice(&[0, 128, 0, 255]);
                    ma_a[o..o + 4].copy_from_slice(&[0, 200, 0, 255]);
                    nrm_a[o..o + 4].copy_from_slice(&[220, 128, 255, 255]);
                } else {
                    diff_a[o..o + 4].copy_from_slice(&[0, 128, 255, 255]);
                    ma_a[o..o + 4].copy_from_slice(&[255, 40, 0, 255]);
                    nrm_a[o..o + 4].copy_from_slice(&[128, 220, 255, 255]);
                }
            }
        }
        let atlas = StitchAtlas { w: 4, h: 4, diffuse: diff_a, ma: ma_a, normal: nrm_a };
        let params = matlib::StitchParams {
            blend: 1.0,
            tints: [
                Some([255, 200, 80, 255]), // gold denim stitch
                None,
                Some([200, 200, 210, 255]), // silver stud
            ],
        };
        // Top half of UV0 (y < 4): active seam quad spanning atlas u=[0..1];
        // Bottom half of UV0 (y >= 4): collapsed UV2 (resting non-seam triangles) -> must stay untouched!
        let tris = vec![
            StitchTri { uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 0.5]], uv2: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]] },
            StitchTri { uv0: [[1.0, 0.0], [1.0, 0.5], [0.0, 0.5]], uv2: [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] },
            StitchTri { uv0: [[0.0, 0.5], [1.0, 0.5], [0.0, 1.0]], uv2: [[0.1, 0.1], [0.1, 0.1], [0.1, 0.1]] },
            StitchTri { uv0: [[1.0, 0.5], [1.0, 1.0], [0.0, 1.0]], uv2: [[0.1, 0.1], [0.1, 0.1], [0.1, 0.1]] },
        ];
        let mut diff = vec![20, 40, 120, 255].repeat(8 * 8); // denim blue base
        let mut mr = vec![255, 240, 0, 255].repeat(8 * 8);
        let mut nrm = vec![128, 128, 255, 255].repeat(8 * 8);
        let painted = bake_stitches(8, 8, &mut diff, Some(&mut mr), Some((&mut nrm, 8, 8)), &tris, &atlas, &params);
        assert_eq!(painted, 32, "only top-half seam texels painted");
        // Left seam texel (x=1, y=1): gold thread (R > G > B), rough cloth (G~200, B~0), +X normal
        let l = (1 * 8 + 1) * 4;
        assert!(diff[l] > 200 && diff[l + 1] > 150 && diff[l + 2] < 120, "gold thread={:?}", &diff[l..l + 4]);
        assert!((mr[l + 1] as i32 - 200).abs() <= 5 && mr[l + 2] <= 5, "thread mr={:?}", &mr[l..l + 4]);
        assert!(nrm[l] > 180, "thread nrm={:?}", &nrm[l..l + 4]);
        // Right seam texel (x=6, y=1): silver stud (high R/G/B), metallic (B~255, G~40), +Y normal
        let r = (1 * 8 + 6) * 4;
        assert!(diff[r] > 160 && diff[r + 2] > 160, "stud diff={:?}", &diff[r..r + 4]);
        assert!(mr[r + 1] <= 50 && mr[r + 2] >= 240, "stud mr={:?}", &mr[r..r + 4]);
        assert!(nrm[r + 1] > 180, "stud nrm={:?}", &nrm[r..r + 4]);
        // Non-seam bottom texel (x=2, y=6): completely untouched denim blue + flat normal
        let b = (6 * 8 + 2) * 4;
        assert_eq!(&diff[b..b + 4], &[20, 40, 120, 255]);
        assert_eq!(&mr[b..b + 4], &[255, 240, 0, 255]);
        assert_eq!(&nrm[b..b + 4], &[128, 128, 255, 255]);

        // Shrunk non-seam parking island (`e2 / e0 = 0.07 < 0.5`) must be skipped
        // even when its UV2 overlaps an opaque atlas column.
        let shrunk = vec![
            StitchTri { uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], uv2: [[0.27, 0.52], [0.34, 0.52], [0.27, 0.59]] },
        ];
        let mut diff_s = vec![20, 40, 120, 255].repeat(8 * 8);
        assert_eq!(bake_stitches(8, 8, &mut diff_s, None, None, &shrunk, &atlas, &params), 0);

        // Adjacent-UDIM seam strips (`U2 > 1` and `U2 < 0`, e.g. denim shorts
        // fly/pockets) wrap cleanly (`AddressU = WRAP`) onto the matching atlas
        // column instead of clamping onto an opaque right-edge piping column
        // (`x = w - 1`) or dropping to `x = 0`.
        let mut wrap_diff = vec![0u8; 8 * 4 * 4];
        let mut wrap_ma = vec![0u8; 8 * 4 * 4];
        let mut wrap_nrm = vec![128, 128, 255, 255].repeat(8 * 4);
        for y in 0..4 {
            // Columns x=3,4 (`u in [0.375, 0.625)`): gold stitch strip;
            // Columns x=1,2 (`u in [0.125, 0.375)`): empty interior gap;
            // Column x=7 (`u = 1.0` right border): solid opaque piping (alpha=255) like retail `ped_stitches_d`.
            for x in [3usize, 4] {
                let o = (y * 8 + x) * 4;
                wrap_diff[o..o + 4].copy_from_slice(&[0, 128, 0, 255]);
                wrap_ma[o..o + 4].copy_from_slice(&[0, 200, 0, 255]);
                wrap_nrm[o..o + 4].copy_from_slice(&[220, 128, 255, 255]);
            }
            let o7 = (y * 8 + 7) * 4;
            wrap_diff[o7..o7 + 4].copy_from_slice(&[0, 255, 0, 255]);
        }
        let wrap_atlas = StitchAtlas { w: 8, h: 4, diffuse: wrap_diff, ma: wrap_ma, normal: wrap_nrm };
        // `u in [1.18, 1.30]` wraps to `[0.18, 0.30]` (empty columns x=1..2): must NOT clamp to opaque x=7!
        let pos_empty = vec![
            StitchTri { uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], uv2: [[1.18, 0.0], [1.30, 0.0], [1.18, 1.0]] },
            StitchTri { uv0: [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], uv2: [[1.30, 0.0], [1.30, 1.0], [1.18, 1.0]] },
        ];
        let mut diff_pe = vec![20, 40, 120, 255].repeat(8 * 8);
        assert_eq!(bake_stitches(8, 8, &mut diff_pe, None, None, &pos_empty, &wrap_atlas, &params), 0);
        // `u in [1.45, 1.55]` and `u in [-0.55, -0.45]` both wrap to `[0.45, 0.55]` (stitch columns x=3..4): both paint gold stitches.
        let pos_stitch = vec![
            StitchTri { uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], uv2: [[1.45, 0.0], [1.55, 0.0], [1.45, 1.0]] },
            StitchTri { uv0: [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], uv2: [[1.55, 0.0], [1.55, 1.0], [1.45, 1.0]] },
        ];
        let mut diff_ps = vec![20, 40, 120, 255].repeat(8 * 8);
        assert_eq!(bake_stitches(8, 8, &mut diff_ps, None, None, &pos_stitch, &wrap_atlas, &params), 64);
        let neg_stitch = vec![
            StitchTri { uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], uv2: [[-0.55, 0.0], [-0.45, 0.0], [-0.55, 1.0]] },
            StitchTri { uv0: [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], uv2: [[-0.45, 0.0], [-0.45, 1.0], [-0.55, 1.0]] },
        ];
        let mut diff_ns = vec![20, 40, 120, 255].repeat(8 * 8);
        assert_eq!(bake_stitches(8, 8, &mut diff_ns, None, None, &neg_stitch, &wrap_atlas, &params), 64);
        assert_eq!(diff_ps, diff_ns, "symmetrical +1 / -1 UDIM stitch strips must wrap identically");
    }

    #[test]
    fn is_muv_shader_recognises_opaque_cutout_and_alpha_variants() {
        let opaque_names = [
            "ped_standard_muv",
            "ped_standard_muv_secmo",
            "ped_standard_muv_blendshape",
            "ped_standard_lod_muv",
        ];
        let cutout_names = [
            "ped_standard_muv_cutout",
            "ped_standard_muv_cutout_secmo",
            "ped_standard_lod_muv_cutout",
            "ped_standard_muv_blendshape_cutout",
        ];
        let alpha_names = [
            "ped_standard_muv_alpha",
            "ped_standard_muv_alpha_secmo",
            "ped_standard_muv_alpha_blendshape",
            "ped_standard_lod_muv_alpha",
        ];
        assert_eq!(PED_MUV_OPAQUE_SHADERS.len(), opaque_names.len());
        assert_eq!(PED_MUV_CUTOUT_SHADERS.len(), cutout_names.len());
        assert_eq!(PED_MUV_ALPHA_SHADERS.len(), alpha_names.len());
        for (&h, name) in PED_MUV_OPAQUE_SHADERS.iter().zip(opaque_names) {
            assert_eq!(h, format!("{:08x}", crate::meta7a::joaat(name)), "opaque MUV hash mismatch for {name}");
            assert!(is_muv_shader(h), "opaque MUV hash {h} ({name}) must match");
        }
        for (&h, name) in PED_MUV_CUTOUT_SHADERS.iter().zip(cutout_names) {
            assert_eq!(h, format!("{:08x}", crate::meta7a::joaat(name)), "cutout MUV hash mismatch for {name}");
            assert!(is_muv_shader(h), "cutout MUV hash {h} ({name}) must match");
        }
        for (&h, name) in PED_MUV_ALPHA_SHADERS.iter().zip(alpha_names) {
            assert_eq!(h, format!("{:08x}", crate::meta7a::joaat(name)), "alpha MUV hash mismatch for {name}");
            assert!(is_muv_shader(h), "alpha MUV hash {h} ({name}) must match");
        }
        assert!(!is_muv_shader("dd5f5fb4"), "stale non-joaat secmo hash must not be listed");
        assert!(!is_muv_shader("00000000"));
        assert!(!is_muv_shader("d00219c7")); // ped_skin
    }

    #[test]
    fn export_preset_raw_textures_saves_tiles_patterns_masks_and_stitches() {
        let dir = std::env::temp_dir().join(format!("sixng_fabric_raw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sink = crate::rawtex::RawTexSink::new(&dir);
        let j = crate::meta7a::joaat;
        let mut lib = Library::default();
        let mut tile = matlib::Record::default();
        tile.textures.push((j("tilematerialmap"), 0, 0, 0x1111));
        tile.textures.push((j("tilenormalmap"), 0, 0, 0x2222));
        lib.tiles.insert(0x77, tile);
        let mut base = matlib::Record::default();
        base.tiles[0] = 0x77;
        lib.base.insert(0x55, base);
        let mut preset = matlib::Record::default();
        preset.bases[0] = 0x55;
        preset.colours.push((j("tiletint"), 0, 0, 0xffff_8040));
        preset.textures.push((j("tintablepatternmap"), 0, 0, 0x3333));
        preset.floats.push((j("tintablepatternopacity"), 0, 0, 0.75));
        preset.textures.push((j("tintmaskmap"), 0, 0, 0x4444));
        preset.colours.push((j("tintmasktint"), 0, 0, 0xffff_2020));
        preset.floats.push((j("tintmaskopacity"), 0, 0, 0.5));
        lib.presets.insert(0x9999, preset);
        let atlas = StitchAtlas {
            w: 2,
            h: 2,
            diffuse: vec![200, 180, 160, 255].repeat(4),
            ma: vec![10, 200, 0, 255].repeat(4),
            normal: vec![128, 128, 255, 255].repeat(4),
        };
        export_preset_raw_textures_with(&sink, &lib, 0x9999, "jacket_test", Some(&atlas), |_| {
            Some((vec![255, 255, 255, 255].repeat(4), 2, 2))
        });
        // 4 preset textures + 3 stitch atlas maps = 7 files
        assert_eq!(sink.file_count(), 7);
        assert!(dir.join("fabric").join("0000000000001111.png").is_file());
        assert!(dir.join("fabric").join("0000000000002222.png").is_file());
        assert!(dir.join("fabric").join("0000000000003333.png").is_file());
        assert!(dir.join("fabric").join("0000000000004444.png").is_file());
        assert!(dir.join("fabric").join("stitch_atlas_diffuse.png").is_file());
        assert!(dir.join("fabric").join("stitch_atlas_ma.png").is_file());
        assert!(dir.join("fabric").join("stitch_atlas_normal.png").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bake_at_res_respects_auto_and_explicit_target_resolutions() {
        let fab = Fabric {
            subs: vec![Sub {
                stops: Some([[0.1, 0.2, 0.3], [0.4, 0.5, 0.6], [0.7, 0.8, 0.9]]),
                alpha: 1.0,
                scale: 1.0,
                rot: (0.0, 1.0),
                rough_mult: 1.0,
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: 0.5,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let tri = Tri {
            uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uv1: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            sub: 0,
            mixed_sub: false,
            per_vertex: false,
            glass: false,
            cutout: false,
            hard_alpha: 0.0,
        };
        let shade_16 = vec![125u8; 16 * 16 * 4];
        // Auto (0) keeps the legacy 2048 floor.
        let b_auto = bake_at_res(16, 16, &shade_16, None, None, &[tri], &fab, &|_, _| None, false, false, 0).unwrap();
        assert_eq!((b_auto.w, b_auto.h), (2048, 2048));
        // Explicit 1024 (1K) targets 1024x1024 on smaller inputs.
        let b_1k = bake_at_res(16, 16, &shade_16, None, None, &[tri], &fab, &|_, _| None, false, true, 1024).unwrap();
        assert_eq!((b_1k.w, b_1k.h), (1024, 1024));
        assert_eq!(b_1k.mr_px.as_ref().map(Vec::len), Some(1024 * 1024 * 4));
        // Explicit 512 on a 256x512 non-square input preserves 1:2 aspect ratio (256x512, never downscales).
        let shade_rect = vec![125u8; 16 * 32 * 4];
        let b_rect = bake_at_res(16, 32, &shade_rect, None, None, &[tri], &fab, &|_, _| None, false, false, 1024).unwrap();
        assert_eq!((b_rect.w, b_rect.h), (512, 1024));
        // Process-wide RAII guard flows into `bake(...)`.
        let _g = crate::export::enter_bake_res(1024);
        let b_guard = bake(16, 16, &shade_16, None, None, &[tri], &fab, &|_, _| None, false, false).unwrap();
        assert_eq!((b_guard.w, b_guard.h), (1024, 1024));
    }

    #[test]
    fn bake_with_normal_udim_supports_multipliers_and_detail_normal_bypass() {
        let tn_px = [180u8, 128, 255, 255].repeat(4 * 4);
        let fab = Fabric {
            subs: vec![Sub {
                stops: Some([[0.1, 0.2, 0.3], [0.4, 0.5, 0.6], [0.7, 0.8, 0.9]]),
                alpha: 1.0,
                scale: 2.0,
                rot: (0.0, 1.0),
                rough_mult: 1.0,
                tile_normal: Some(Arc::new(NormalTex::from_rgba(4, 4, &tn_px))),
                detail_normal_blend: 1.0,
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: 0.5,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        assert!(fab.has_tile_normal());
        let tri = Tri {
            uv0: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uv1: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            sub: 0,
            mixed_sub: false,
            per_vertex: false,
            glass: false,
            cutout: false,
            hard_alpha: 0.0,
        };
        let shade_rect = vec![125u8; 16 * 32 * 4];
        let base_nrm = [128u8, 128, 255, 255].repeat(16 * 32);
        // 4x multiplier on 16x32 -> 64x128 with tile normal baked.
        let b_4x = bake_with_normal_udim(16, 32, &shade_rect, None, None, Some((16, 32, &base_nrm)), &[tri], &fab, &|_, _| None, false, false, true, 4, None).unwrap();
        assert_eq!((b_4x.w, b_4x.h), (64, 128));
        assert_eq!(b_4x.nrm_px.as_ref().map(Vec::len), Some(64 * 128 * 4));
        // 4x multiplier on 2-tile UDIM2 16x32 -> 128x128, and `bake_normal=false` (`bake_detail=false`) skips tile normal output.
        let b_udim_nodet = bake_with_normal_udim(16, 32, &shade_rect, None, None, Some((16, 32, &base_nrm)), &[tri], &fab, &|_, _| None, false, false, false, 4, Some(Udim2::U(0))).unwrap();
        assert_eq!((b_udim_nodet.w, b_udim_nodet.h), (128, 128));
        assert!(b_udim_nodet.nrm_px.is_none());
        // The normal map fills the canvas whichever way it is unfolded, both ways at once included.
        for u in [Udim2::U(0), Udim2::V(0), Udim2::UV(0, 0)] {
            let b = bake_with_normal_udim(16, 32, &shade_rect, None, None, Some((16, 32, &base_nrm)), &[tri], &fab, &|_, _| None, false, false, true, 4, Some(u)).unwrap();
            assert_eq!(b.nrm_px.as_ref().map(Vec::len), Some((b.w * b.h * 4) as usize), "{u:?}");
        }
    }

    #[test]
    fn cutout_tile_handles_overlapping_uv0_fringe_cards_and_skips_non_overlapping_or_spec_cutouts() {
        // 8x8 tile: top half opaque (255), bottom half transparent (0)
        let mut cover_px = vec![0u8; 64];
        for y in 0..4 {
            for x in 0..8 {
                cover_px[y * 8 + x] = 255;
            }
        }
        let tile_px = vec![128u8; 64];
        let rough_px = vec![180u8; 64];
        let fab = Fabric {
            subs: vec![Sub {
                stops: Some([[0.05, 0.05, 0.05], [0.5, 0.5, 0.5], [0.9, 0.9, 0.9]]),
                alpha: 1.0,
                tile: Some(Arc::new(Tex::new(8, 8, tile_px))),
                tile_rough: Some(Arc::new(Tex::new(8, 8, rough_px))),
                cover: Some(Arc::new(Tex::new(8, 8, cover_px))),
                scale: 100.0,
                rot: (0.0, 1.0),
                rough_mult: 1.0,
                metallic: 0.0,
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: 0.5,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        // Two stacked fringe cards sharing the exact same UV0 quad with shifted UV1.
        let card = |u1_off: f32| -> [Tri; 2] {
            let mk = |uv0: [[f32; 2]; 3], uv1: [[f32; 2]; 3]| Tri {
                uv0,
                uv1,
                sub: 0,
                mixed_sub: false,
                per_vertex: false,
                glass: false,
                cutout: true,
                hard_alpha: 0.0,
            };
            [
                mk([[0.1, 0.8], [0.9, 0.8], [0.9, 0.98]], [[u1_off, 0.0], [u1_off + 0.1, 0.0], [u1_off + 0.1, 0.01]]),
                mk([[0.1, 0.8], [0.9, 0.98], [0.1, 0.98]], [[u1_off, 0.0], [u1_off + 0.1, 0.01], [u1_off, 0.01]]),
            ]
        };
        let single_card = card(0.0);
        // Single non-overlapping card stays on the standard UV0 bake path.
        assert!(!has_conflicting_uv0_overlap(&single_card, 100.0));
        assert!(fab.bake_cutout_tile(&single_card, None, None, &|_, _| None, true).is_none());

        // Two overlapping cards with conflicting wrapped UV1*100 trigger direct tile bake.
        let mut stacked = Vec::new();
        stacked.extend_from_slice(&card(0.0));
        stacked.extend_from_slice(&card(0.0045)); // +0.45 tile shift!
        assert!(has_conflicting_uv0_overlap(&stacked, 100.0));
        let opaque_spec = vec![42u8, 128, 120, 255].repeat(16 * 16);
        let tile = fab
            .bake_cutout_tile(&stacked, Some((16, 16, &opaque_spec)), None, &|_, _| None, true)
            .expect("overlapping cutout cards should produce a repeating CutoutTile");
        assert_eq!((tile.w, tile.h), (8, 8));
        assert_eq!(tile.scale, 100.0);
        assert_eq!(tile.rot, (0.0, 1.0));
        assert_eq!(tile.sub, 0);
        // Top half opaque, bottom half transparent
        assert_eq!(tile.px[3], 255);
        assert_eq!(tile.px[(6 * 8 + 4) * 4 + 3], 0);
        assert!(tile.mr_px.is_some());

        // If speculartex.A itself cuts silhouette holes in UV0, do NOT switch to UV1.
        let mut holey_spec = opaque_spec.clone();
        for p in holey_spec.chunks_exact_mut(4) {
            p[3] = 0;
        }
        assert!(fab.bake_cutout_tile(&stacked, Some((16, 16, &holey_spec)), None, &|_, _| None, true).is_none());

        // transform_tile_uv matches (uv * scale) rotated by (sin, cos).
        let rot90 = (1.0f32, 0.0f32);
        let t = transform_tile_uv([0.5, 0.25], 10.0, rot90);
        assert!((t[0] - -2.5).abs() < 1e-5 && (t[1] - 5.0).abs() < 1e-5);
    }

    #[test]
    fn bake_with_normal_rotates_tilenormalmap_and_attenuates_high_frequency_weave() {
        // 4x4 tilenormalmap tilted purely +X (R=192 -> +0.506, G=128 -> ~0).
        let nrm_tile = Arc::new(NormalTex::from_rgba(4, 4, &[192, 128, 255, 255].repeat(16)));
        // Checkerboard high-frequency +X/-X weave tile that averages to flat (128, 128) at coarse mips.
        let mut checker_px = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                let r = if (x + y) % 2 == 0 { 224 } else { 32 };
                checker_px.extend_from_slice(&[r, 128, 255, 255]);
            }
        }
        let checker_tile = Arc::new(NormalTex::from_rgba(4, 4, &checker_px));

        let mk_fab = |nt: Arc<NormalTex>, scale: f32, rot: (f32, f32), blend: f32| Fabric {
            subs: vec![Sub {
                stops: Some([[0.2; 3], [0.5; 3], [0.8; 3]]),
                alpha: 1.0,
                tile_normal: Some(nt),
                scale,
                rot,
                detail_normal_blend: blend,
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: 0.214,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let shade = [128u8, 128, 128, 255].repeat(8 * 8);
        let flat_nrm = [128u8, 128, 255, 255].repeat(8 * 8);

        // Case 1: identity UV1 == UV0, 90-deg CCW tile rotation (sin=1, cos=0).
        // +u_tile points along -y in UV0, so +X tile normal rotates to -Y (G < 128, R ~= 128).
        let tris_id = vec![
            Tri { uv0: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], uv1: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
            Tri { uv0: [[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]], uv1: [[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
        ];
        let fab_rot = mk_fab(Arc::clone(&nrm_tile), 1.0, (1.0, 0.0), 1.0);
        let b1 = bake_with_normal(8, 8, &shade, None, None, Some((8, 8, &flat_nrm)), &tris_id, &fab_rot, &|_, _| None, false, false, true, 1).unwrap();
        let n1 = b1.nrm_px.as_ref().expect("should bake tile normal");
        let mid = (4 * 8 + 4) * 4;
        assert!((n1[mid] as i32 - 128).abs() <= 4, "90-deg rotated R should stay ~128, got {}", n1[mid]);
        assert!(n1[mid + 1] < 90, "90-deg rotated +X tile normal should tilt -Y (G < 90), got {}", n1[mid + 1]);

        // Case 2: mirrored UV1 (u1 = 1 - u0, v1 = v0), rot=0 -> +X tile normal flips to -X (R < 90).
        let tris_mir = vec![
            Tri { uv0: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]], uv1: [[1.0, 0.0], [0.0, 0.0], [0.0, 1.0]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
            Tri { uv0: [[0.0, 0.0], [1.0, 1.0], [0.0, 1.0]], uv1: [[1.0, 0.0], [0.0, 1.0], [1.0, 1.0]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
        ];
        let fab_id = mk_fab(Arc::clone(&nrm_tile), 1.0, (0.0, 1.0), 1.0);
        let b2 = bake_with_normal(8, 8, &shade, None, None, Some((8, 8, &flat_nrm)), &tris_mir, &fab_id, &|_, _| None, false, false, true, 1).unwrap();
        let n2 = b2.nrm_px.as_ref().unwrap();
        assert!(n2[mid] < 90, "mirrored UV1 +X tile normal should flip to -X (R < 90), got {}", n2[mid]);
        assert!((n2[mid + 1] as i32 - 128).abs() <= 4, "mirrored UV1 G should stay ~128, got {}", n2[mid + 1]);

        // Case 3: high-frequency checkerboard weave at scale=16 on 8x8 canvas (foot*scale*4 = 8 -> coarse mip)
        // smoothly attenuates to flat ~128 instead of aliasing into +/-96 sparkles.
        let fab_hf = mk_fab(checker_tile, 16.0, (0.0, 1.0), 1.0);
        let b3 = bake_with_normal(8, 8, &shade, None, None, Some((8, 8, &flat_nrm)), &tris_id, &fab_hf, &|_, _| None, false, false, true, 1).unwrap();
        let n3 = b3.nrm_px.as_ref().unwrap();
        let max_dev = n3.chunks_exact(4).map(|p| (p[0] as i32 - 128).abs()).max().unwrap();
        assert!(max_dev <= 4, "high-frequency weave should mip-attenuate near 128, max_dev={max_dev}");
    }

    #[test]
    fn udim2_unfolds_negative_and_positive_u_tiles_without_uv1_collision() {
        // Two-stripe horizontal tile: u in [0, 0.5) is bright (255), u in [0.5, 1.0) is dark (0).
        let mut tile_px = vec![0u8; 8 * 8];
        for y in 0..8 {
            for x in 0..8 {
                tile_px[y * 8 + x] = if x < 4 { 255 } else { 0 };
            }
        }
        let tile = Arc::new(Tex::new(8, 8, tile_px));
        let fab = Fabric {
            subs: vec![Sub {
                stops: Some([[0.05; 3], [0.5; 3], [0.95; 3]]),
                alpha: 1.0,
                tile: Some(tile),
                scale: 1.0,
                rot: (0.0, 1.0),
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: 0.214,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let mk_quad = |u0_a: f32, u0_b: f32, u1_a: f32, u1_b: f32| {
            [
                Tri { uv0: [[u0_a, 0.1], [u0_b, 0.1], [u0_b, 0.9]], uv1: [[u1_a, 0.1], [u1_b, 0.1], [u1_b, 0.9]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
                Tri { uv0: [[u0_a, 0.1], [u0_b, 0.9], [u0_a, 0.9]], uv1: [[u1_a, 0.1], [u1_b, 0.9], [u1_a, 0.9]], sub: 0, mixed_sub: false, per_vertex: false, glass: false, cutout: false, hard_alpha: 0.0 },
            ]
        };
        // Negative-U UDIM [-1, 0) (bright UV1 [0.05, 0.45]) + [0, 1] (dark UV1 [0.55, 0.95]).
        let mut neg_tris = Vec::new();
        neg_tris.extend_from_slice(&mk_quad(-0.9, -0.1, 0.05, 0.45));
        neg_tris.extend_from_slice(&mk_quad(0.1, 0.9, 0.55, 0.95));
        assert_eq!(detect_udim2_u_base(&neg_tris), Some(-1));

        // Positive-U UDIM [0, 1) (bright UV1) + [1, 2] (dark UV1).
        let mut pos_tris = Vec::new();
        pos_tris.extend_from_slice(&mk_quad(0.1, 0.9, 0.05, 0.45));
        pos_tris.extend_from_slice(&mk_quad(1.1, 1.9, 0.55, 0.95));
        assert_eq!(detect_udim2_u_base(&pos_tris), Some(0));

        // Single-tile [0, 1] and non-conflicting mirrored UV1 do NOT unfold.
        assert_eq!(detect_udim2_u_base(&mk_quad(0.1, 0.9, 0.05, 0.45)), None);
        let mut same_uv1 = Vec::new();
        same_uv1.extend_from_slice(&mk_quad(-0.9, -0.1, 0.05, 0.45));
        same_uv1.extend_from_slice(&mk_quad(0.1, 0.9, 0.05, 0.45));
        assert_eq!(detect_udim2_u_base(&same_uv1), None);

        // Unfolded bake produces 2W x H canvas with bright left half and dark right half (zero overwrite).
        let shade = [125u8, 125, 125, 255].repeat(8 * 8);
        for (tris, expected_base) in [(&neg_tris, -1i32), (&pos_tris, 0i32)] {
            let base = detect_udim2_u_base(tris).unwrap();
            assert_eq!(base, expected_base);
            assert_eq!(detect_udim2(tris), Some(Udim2::U(expected_base)));
            let b = bake_with_normal_udim(8, 8, &shade, None, None, None, tris, &fab, &|_, _| None, false, true, false, 16, Some(Udim2::U(base))).unwrap();
            assert_eq!((b.w, b.h), (16, 8));
            assert_eq!(b.udim2, Some(Udim2::U(expected_base)));
            let left_r = b.px[(4 * 16 + 4) * 4];
            let right_r = b.px[(4 * 16 + 12) * 4];
            assert!(left_r > 200, "left UDIM tile should stay bright (>200), got {left_r}");
            assert!(right_r < 90, "right UDIM tile should stay dark (<90), got {right_r}");
        }

        // unfold_udim2_u maps [-1, 1] and [0, 2] into [0, 1].
        assert!((unfold_udim2_u(-0.5, -1) - 0.25).abs() < 1e-6);
        assert!((unfold_udim2_u(0.5, -1) - 0.75).abs() < 1e-6);
        assert!((unfold_udim2_u(0.5, 0) - 0.25).abs() < 1e-6);
        assert!((unfold_udim2_u(1.5, 0) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn udim2_vertical_unfolds_colliding_v_tiles_and_respects_per_vertex_sub_ids() {
        // Sub 0 = saturated red, Sub 1 = saturated blue (distinct per-vertex sub-materials),
        // while a synthetic misaligned `materialid` map claims everything is Sub 1.
        let fab = Fabric {
            subs: vec![
                Sub {
                    stops: Some([[0.0, 0.0, 0.0], [0.8, 0.02, 0.02], [1.0, 0.2, 0.2]]),
                    alpha: 1.0,
                    scale: 1.0,
                    rot: (0.0, 1.0),
                    ..Default::default()
                },
                Sub {
                    stops: Some([[0.0, 0.0, 0.0], [0.02, 0.02, 0.8], [0.2, 0.2, 1.0]]),
                    alpha: 1.0,
                    scale: 1.0,
                    rot: (0.0, 1.0),
                    ..Default::default()
                },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: 0.214,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let mk_v_quad = |v0_a: f32, v0_b: f32, u1_a: f32, u1_b: f32, sub: u8, per_vertex: bool| {
            [
                Tri { uv0: [[0.1, v0_a], [0.9, v0_a], [0.9, v0_b]], uv1: [[u1_a, 0.1], [u1_b, 0.1], [u1_b, 0.9]], sub, mixed_sub: false, per_vertex, glass: false, cutout: false, hard_alpha: 0.0 },
                Tri { uv0: [[0.1, v0_a], [0.9, v0_b], [0.1, v0_b]], uv1: [[u1_a, 0.1], [u1_b, 0.9], [u1_a, 0.9]], sub, mixed_sub: false, per_vertex, glass: false, cutout: false, hard_alpha: 0.0 },
            ]
        };
        // Inner lining in V [-1, 0) (sub 1 = blue) overlapping exterior shell in V [0, 1] (sub 0 = red).
        let mut v_tris = Vec::new();
        v_tris.extend_from_slice(&mk_v_quad(-0.9, -0.1, 0.2, 0.3, 1, true));
        v_tris.extend_from_slice(&mk_v_quad(0.1, 0.9, 0.4, 0.5, 0, true));
        assert_eq!(detect_udim2_u_base(&v_tris), None);
        assert_eq!(detect_udim2(&v_tris), Some(Udim2::V(-1)));

        // Identical UV1 but differing sub-material IDs across V tiles still triggers Udim2::V(-1).
        let mut sub_only_v = Vec::new();
        sub_only_v.extend_from_slice(&mk_v_quad(-0.9, -0.1, 0.4, 0.5, 1, true));
        sub_only_v.extend_from_slice(&mk_v_quad(0.1, 0.9, 0.4, 0.5, 0, true));
        assert_eq!(detect_udim2(&sub_only_v), Some(Udim2::V(-1)));

        // Unfolded bake produces W x 2H canvas: top half (V in [-1, 0)) is blue (sub 1),
        // bottom half (V in [0, 1]) is red (sub 0) — ignoring the misaligned materialid map (all sub 1).
        let shade = [125u8, 125, 125, 255].repeat(8 * 8);
        let stale_ids = |w: u32, h: u32| Some(vec![1u8; (w * h) as usize]);
        let udim2 = detect_udim2(&v_tris).unwrap();
        let b = bake_with_normal_udim(8, 8, &shade, None, None, None, &v_tris, &fab, &stale_ids, false, true, false, 16, Some(udim2)).unwrap();
        assert_eq!((b.w, b.h), (8, 16));
        assert_eq!(b.udim2, Some(Udim2::V(-1)));
        let top_px = &b.px[(4 * 8 + 4) * 4..(4 * 8 + 4) * 4 + 4];
        let bot_px = &b.px[(12 * 8 + 4) * 4..(12 * 8 + 4) * 4 + 4];
        assert!(top_px[2] > 180 && top_px[0] < 80, "top V[-1,0) tile must stay blue (sub 1), got {top_px:?}");
        assert!(bot_px[0] > 180 && bot_px[2] < 80, "bottom V[0,1] tile must stay red (sub 0) despite stale materialid, got {bot_px:?}");

        // unfold_udim2_v maps [-1, 1] and [0, 2] into [0, 1].
        assert!((unfold_udim2_v(-0.5, -1) - 0.25).abs() < 1e-6);
        assert!((unfold_udim2_v(0.5, -1) - 0.75).abs() < 1e-6);
        assert!((unfold_udim2_v(0.5, 0) - 0.25).abs() < 1e-6);
        assert!((unfold_udim2_v(1.5, 0) - 0.75).abs() < 1e-6);

        // has_encoded_vertex_sub_ids accepts 4*id+2 (2, 6, ..., 30) and rejects unencoded 0 / 255 / arbitrary bytes.
        assert!(has_encoded_vertex_sub_ids([2, 6, 10, 14, 18, 22, 26, 30]));
        assert!(!has_encoded_vertex_sub_ids([0, 0, 0, 0]));
        assert!(!has_encoded_vertex_sub_ids([255, 255, 255, 255]));
        assert!(!has_encoded_vertex_sub_ids([34, 38, 42, 46]));
        assert!(!has_encoded_vertex_sub_ids([]));
    }

    #[test]
    fn toksvig_normal_variance_raises_minified_twill_and_preserves_flat_metal() {
        // High-relief woven twill tile (alternating +/-0.45 X/Y slopes -> mip-0 variance > 0.15)
        // vs flat polished metal tile (128, 128 everywhere -> mip-0 variance == 0).
        let mut twill_px = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8 {
            for x in 0..8 {
                let rx = if (x + y) % 2 == 0 { 186u8 } else { 70u8 };
                let ry = if x % 2 == 0 { 170u8 } else { 86u8 };
                twill_px.extend_from_slice(&[rx, ry, 255, 255]);
            }
        }
        let twill_nrm = Arc::new(NormalTex::from_rgba(8, 8, &twill_px));
        let flat_metal_nrm = Arc::new(NormalTex::from_rgba(8, 8, &[128, 128, 255, 255].repeat(64)));
        assert!(twill_nrm.mip_var[0] > 0.15, "twill mip0 variance={}", twill_nrm.mip_var[0]);
        assert!(flat_metal_nrm.mip_var[0] < 1e-5, "flat metal mip0 variance={}", flat_metal_nrm.mip_var[0]);

        let fab = Fabric {
            subs: vec![
                // Sub 0: cotton twill (raw r = 0.85 * 0.65 = 0.5525, spec2.G = 0.58 @ p=0.682 -> 0.470 pre-Toksvig)
                Sub {
                    stops: Some([[0.1; 3], [0.5; 3], [0.8; 3]]),
                    alpha: 1.0,
                    tile_rough: Some(flat(217)), // ~0.851
                    tile_normal: Some(Arc::clone(&twill_nrm)),
                    scale: 100.0,
                    rot: (0.0, 1.0),
                    curv_mult: 1.0,
                    rough_mult: 0.648,
                    metallic: 0.0,
                    rough_blend: 1.0,
                    detail_normal_blend: 0.713,
                    ..Default::default()
                },
                // Sub 1: smooth metal zipper (raw r = 1.0 * 0.20 = 0.20, metallic = 0.90)
                Sub {
                    stops: Some([[0.1; 3], [0.5; 3], [0.8; 3]]),
                    alpha: 1.0,
                    tile_rough: Some(flat(255)),
                    tile_normal: Some(flat_metal_nrm),
                    scale: 120.0,
                    rot: (0.0, 1.0),
                    curv_mult: 1.0,
                    rough_mult: 0.20,
                    metallic: 0.90,
                    rough_blend: 1.0,
                    detail_normal_blend: 0.216,
                    ..Default::default()
                },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.682,
            stitches: matlib::StitchParams::default(),
        };
        let shade = [128u8, 128, 128, 255].repeat(8 * 8);
        let spec2 = [255u8, 148, 82, 128].repeat(8 * 8); // G = 148/255 ~= 0.580
        let flat_nrm = [128u8, 128, 255, 255].repeat(8 * 8);

        // Sub 0 minified weave: both with bake_normal=true (coarse mip) and bake_normal=false,
        // Toksvig lifts twill roughness well above the glossy 0.47 (~120) floor into matte cotton (>= 0.68 / 173).
        let b_twill = bake_with_normal(8, 8, &shade, None, Some((8, 8, &spec2)), Some((8, 8, &flat_nrm)), &full_quad(0), &fab, &|_, _| None, false, true, true, 1).unwrap();
        let r_twill = b_twill.mr_px.as_ref().unwrap()[(4 * 8 + 4) * 4 + 1] as f32 / 255.0;
        assert!(r_twill >= 0.68 && r_twill <= 0.92, "minified twill should fold Toksvig variance into matte roughness, got {r_twill:.3}");

        // Sub 1 flat metal zipper: zero lost variance -> roughness stays shiny (~0.17) and metallic stays ~0.90.
        let b_zip = bake_with_normal(8, 8, &shade, None, Some((8, 8, &spec2)), Some((8, 8, &flat_nrm)), &full_quad(1), &fab, &|_, _| None, false, true, true, 1).unwrap();
        let zip_mr = &b_zip.mr_px.as_ref().unwrap()[(4 * 8 + 4) * 4..(4 * 8 + 4) * 4 + 4];
        let r_zip = zip_mr[1] as f32 / 255.0;
        let m_zip = zip_mr[2] as f32 / 255.0;
        assert!((r_zip - 0.170).abs() <= 0.02, "flat metal zipper roughness must stay shiny (~0.17), got {r_zip:.3}");
        assert!((m_zip - 0.90).abs() <= 0.02, "metal zipper metallic must stay ~0.90, got {m_zip:.3}");

        // Resolved 1:1 normal (scale=1 on 8x8 canvas with 8x8 tile -> lod=0): zero double-counting!
        let mut fab_1to1 = Fabric {
            subs: vec![Sub {
                stops: Some([[0.1; 3], [0.5; 3], [0.8; 3]]),
                alpha: 1.0,
                tile_rough: Some(flat(217)),
                tile_normal: Some(twill_nrm),
                scale: 1.0,
                rot: (0.0, 1.0),
                curv_mult: 1.0,
                rough_mult: 0.648,
                rough_blend: 1.0,
                detail_normal_blend: 0.713,
                ..Default::default()
            }],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.682,
            stitches: matlib::StitchParams::default(),
        };
        let b_res = bake_with_normal(8, 8, &shade, None, Some((8, 8, &spec2)), Some((8, 8, &flat_nrm)), &full_quad(0), &fab_1to1, &|_, _| None, false, true, true, 1).unwrap();
        let r_res = b_res.mr_px.as_ref().unwrap()[(4 * 8 + 4) * 4 + 1] as f32 / 255.0;
        assert!((r_res - 0.470).abs() <= 0.02, "fully resolved 1:1 normal should not double-count Toksvig variance, got {r_res:.3}");
        fab_1to1.subs[0].detail_normal_blend = 0.0;
        let b_zero = bake_with_normal(8, 8, &shade, None, Some((8, 8, &spec2)), None, &full_quad(0), &fab_1to1, &|_, _| None, false, true, false, 1).unwrap();
        let r_zero = b_zero.mr_px.as_ref().unwrap()[(4 * 8 + 4) * 4 + 1] as f32 / 255.0;
        assert!((r_zero - 0.470).abs() <= 0.02, "zero detail_normal_blend should not add Toksvig roughness, got {r_zero:.3}");
    }

    #[test]
    fn udim_tile_shifted_seam_triangle_wraps_without_horizontal_smear() {
        let dark = [[0.03, 0.03, 0.03]; 3];
        let bright = [[0.9, 0.2, 0.9]; 3];
        let fab = Fabric {
            subs: vec![
                Sub { stops: Some(dark), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 0.8, rough_blend: 1.0, metallic: 0.0, ..Default::default() },
                Sub { stops: Some(bright), alpha: 1.0, scale: 1.0, rot: (0.0, 1.0), curv_mult: 1.0, rough_mult: 0.2, rough_blend: 1.0, metallic: 1.0, ..Default::default() },
            ],
            albedo_var: 0.0,
            curv_pivot_lin: srgb_to_linear(0.5),
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let mut tris = Vec::new();
        for gy in 0..4 {
            for gx in 0..4 {
                let (u0, v0) = (gx as f32 * 0.25, gy as f32 * 0.25);
                let (u1, v1) = (u0 + 0.25, v0 + 0.25);
                tris.push(tri([[u0, v0], [u1, v0], [u0, v1]], 0));
                tris.push(tri([[u1, v0], [u1, v1], [u0, v1]], 0));
            }
        }
        // Multi-LOD UDIM-tile-shifted seam triangle: u = -0.45 (tile -1) and u = +0.55..+0.57 (tile 0).
        // Raw du = 1.02, wrapped du = 0.02; must NOT smear a horizontal bar across u = 0.15!
        tris.push(tri([[0.55, 0.50], [-0.45, 0.50], [0.57, 0.55]], 1));
        // Vertical cross-island decimation bridge (`dv = 0.43 > 0.35`): must be skipped too.
        tris.push(tri([[0.12, 0.05], [0.18, 0.48], [0.15, 0.45]], 1));

        let shade = vec![125u8; 32 * 32 * 4];
        let b = bake_at_res(32, 32, &shade, None, None, &tris, &fab, &|_, _| None, false, false, 32).unwrap();
        let px_left = ((16 * 32) + 5) * 4;
        assert!(b.px[px_left] < 80, "UDIM-shifted seam triangle must not smear horizontally across u=0.15: {:?}", &b.px[px_left..px_left + 4]);
        let px_mid = ((8 * 32) + 5) * 4;
        assert!(b.px[px_mid] < 80, "vertical cross-island decimation bridge must be skipped: {:?}", &b.px[px_mid..px_mid + 4]);
    }

    #[test]
    fn bake_stitches_preserves_zipper_columns_rotates_normals_and_writes_open_zipper_cutout() {
        let (aw, ah) = (256u32, 16u32);
        let mut diff = vec![0u8; (aw * ah * 4) as usize];
        let mut ma = vec![0u8; (aw * ah * 4) as usize];
        let mut nrm = vec![0u8; (aw * ah * 4) as usize];
        for y in 0..ah as usize {
            for x in 0..aw as usize {
                let o = (y * aw as usize + x) * 4;
                let u = (x as f32 + 0.5) / aw as f32;
                let v = (y as f32 + 0.5) / ah as f32;
                if u >= ZIPPER_U_MIN {
                    let is_gap = is_open_zipper_u(u) && v >= 0.5;
                    diff[o..o + 4].copy_from_slice(&[0, 180, 255, if is_gap { 0 } else { 255 }]);
                    ma[o..o + 4].copy_from_slice(&[230, 50, 0, 255]);
                    nrm[o..o + 4].copy_from_slice(&[255, 128, 128, 255]);
                } else {
                    diff[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
                    ma[o..o + 4].copy_from_slice(&[0, 240, 0, 255]);
                    nrm[o..o + 4].copy_from_slice(&[128, 128, 255, 255]);
                }
            }
        }
        let atlas = StitchAtlas { w: aw, h: ah, diffuse: diff, ma, normal: nrm };
        let params = matlib::StitchParams {
            blend: 1.0,
            tints: [
                Some([40, 40, 40, 255]),
                Some([30, 30, 30, 255]),
                Some([125, 100, 254, 255]),
            ],
        };
        // Narrow zipper strip mapped 90 deg rotated (+U0 -> +V2, +V0 -> -U2) with `e2 < 0.5 * e0`.
        let tris = vec![
            StitchTri {
                uv0: [[0.25, 0.25], [0.75, 0.25], [0.25, 0.50]],
                uv2: [[0.916, 0.10], [0.916, 0.30], [0.905, 0.10]],
            },
            StitchTri {
                uv0: [[0.75, 0.25], [0.75, 0.50], [0.25, 0.50]],
                uv2: [[0.916, 0.30], [0.905, 0.30], [0.905, 0.10]],
            },
            // Second half covering v2 = 0.60..0.90 (open-zipper cutout gap)
            StitchTri {
                uv0: [[0.25, 0.55], [0.75, 0.55], [0.25, 0.80]],
                uv2: [[0.916, 0.60], [0.916, 0.80], [0.905, 0.60]],
            },
            StitchTri {
                uv0: [[0.75, 0.55], [0.75, 0.80], [0.25, 0.80]],
                uv2: [[0.916, 0.80], [0.905, 0.80], [0.905, 0.60]],
            },
        ];
        let (w, h) = (32u32, 32u32);
        let mut dst_diff = [150u8, 15, 60, 255].repeat((w * h) as usize);
        let mut dst_mr = [255u8, 180, 0, 255].repeat((w * h) as usize);
        let mut dst_nrm = [60u8, 128, 230, 255].repeat((w * h) as usize);

        let res = bake_stitches_ex(w, h, &mut dst_diff, Some(&mut dst_mr), Some((&mut dst_nrm, w, h)), &tris, &atlas, &params);
        assert!(res.painted > 0, "zipper strip with e2 < 0.5*e0 must not be dropped");
        assert!(res.cutout_pixels > 0, "open-zipper gaps must report cutout pixels");

        let tooth = ((12 * w + 16) * 4) as usize;
        assert_eq!(dst_diff[tooth + 3], 255, "tooth pixel must remain opaque");
        assert!(dst_diff[tooth + 2] > dst_diff[tooth], "tooth pixel must be purple-tinted, got {:?}", &dst_diff[tooth..tooth + 4]);
        assert!(dst_mr[tooth + 2] > 180, "tooth pixel must pick up metallic, got {}", dst_mr[tooth + 2]);

        let gap = ((22 * w + 16) * 4) as usize;
        assert!(dst_diff[gap + 3] < 64, "open-zipper gap must write transparent alpha, got {}", dst_diff[gap + 3]);

        // Rotated normal check: (+1, 0) in UV2 rotated 90 deg (-U2 along +V0) -> (0, -1) in UV0.
        assert!((dst_nrm[tooth] as i32 - 128).abs() <= 20, "rotated zipper normal R should replace base leather X=60, got {:?}", &dst_nrm[tooth..tooth + 4]);
        assert!(dst_nrm[tooth + 1] < 80, "90-deg rotated +X UV2 normal must map into -Y UV0, got {:?}", &dst_nrm[tooth..tooth + 4]);
    }

    #[test]
    fn preset_recipe_json_emits_decoded_subs_and_stitches() {
        let j = crate::meta7a::joaat;
        let mut lib = Library::default();
        let mut tile = matlib::Record::default();
        tile.textures.push((j("tilematerialmap"), 0, 0, 0x1111));
        tile.textures.push((j("tilenormalmap"), 0, 0, 0x2222));
        lib.tiles.insert(0x77, tile);
        let mut base = matlib::Record::default();
        base.tiles[0] = 0x77;
        lib.base.insert(0x55, base);
        let mut preset = matlib::Record::default();
        preset.bases[0] = 0x55;
        preset.colours.push((j("tiletint"), 0, 0, 0xffff_8040));
        preset.floats.push((j("stitchesblendamount"), 0, 255, 0.9));
        preset.colours.push((j("stitchtint"), 0, 255, 0xff20_2020));
        preset.colours.push((j("stitchtint"), 2, 255, 0xffc8_b478));
        lib.presets.insert(0x9999, preset);

        let rec = preset_recipe_json_with(&lib, 0x9999, true).expect("recipe");
        assert_eq!(rec["preset"], "00009999");
        assert_eq!(rec["subs"].as_array().unwrap().len(), 1);
        assert_eq!(rec["subs"][0]["tile"]["material_map"], "fabric/0000000000001111.png");
        assert_eq!(rec["stitches"]["active"], true);
        assert_eq!(rec["stitches"]["uv_channel"], 2);
        assert_eq!(rec["stitches"]["diffuse"], "fabric/stitch_atlas_diffuse.png");
    }

    #[test]
    fn udim2_uv_and_same_tile_sub_relocation_prevent_cross_and_same_tile_overwrites() {
        let mk_quad = |u0: f32, v0: f32, u1: f32, v1: f32, uv1_o: [f32; 2], sub: u8| -> [Tri; 2] {
            let a = [u0, v0];
            let b = [u1, v0];
            let c = [u1, v1];
            let d = [u0, v1];
            let t = |uv0: [[f32; 2]; 3]| Tri {
                uv0,
                uv1: [uv1_o, [uv1_o[0] + 0.1, uv1_o[1]], [uv1_o[0] + 0.1, uv1_o[1] + 0.1]],
                sub,
                mixed_sub: false,
                per_vertex: true,
                glass: false,
                cutout: false,
                hard_alpha: 0.0,
            };
            [t([a, b, c]), t([a, c, d])]
        };

        // 3 occupied UDIM tiles: (0, 0) sub 0, (1, 0) sub 0, (0, -1) sub 6 (collides with (0, 0)),
        // PLUS a smaller sub 4 inner-lining strip stacked directly onto sub 0 inside tile (1, 0).
        let mut tris = Vec::new();
        tris.extend(mk_quad(0.10, 0.10, 0.60, 0.60, [0.1, 0.1], 0)); // tile (0, 0) sub 0
        tris.extend(mk_quad(1.10, 0.10, 1.60, 0.60, [0.5, 0.1], 0)); // tile (1, 0) sub 0 (majority)
        tris.extend(mk_quad(0.10, -0.90, 0.60, -0.40, [0.8, 0.8], 6)); // tile (0, -1) sub 6 (wraps onto (0, 0))
        tris.extend(mk_quad(1.15, 0.15, 1.45, 0.35, [0.9, 0.9], 4)); // tile (1, 0) sub 4 (minority overlap!)

        // Both U ([0,1]+[1,2]) and V ([-1,0)+[0,1]) collide -> 2D Udim2::UV(0, -1).
        assert_eq!(detect_udim2(&tris), Some(Udim2::UV(0, -1)));

        // UdimPlan keeps Udim2::UV(0, -1) and relocates minority (1, 0, sub 4) into empty quadrant (1, -1).
        let plan = detect_udim_plan(&tris);
        assert_eq!(plan.udim, Some(Udim2::UV(0, -1)));
        assert_eq!(
            plan.shifts,
            vec![SubTileShift { src_u: 1, src_v: 0, sub: 4, du: 0, dv: -1 }]
        );

        plan.apply_to_tris(&mut tris);

        // Bake with distinct solid colours for sub 0 (red), sub 4 (green), sub 6 (blue).
        let mk_sub = |rgb: [f32; 3]| Sub {
            stops: Some([rgb, rgb, rgb]),
            alpha: 1.0,
            scale: 1.0,
            rot: (0.0, 1.0),
            rough_mult: 1.0,
            ..Default::default()
        };
        let mut subs: Vec<Sub> = (0..8).map(|_| Sub::default()).collect();
        subs[0] = mk_sub([0.8, 0.05, 0.05]);
        subs[4] = mk_sub([0.05, 0.8, 0.05]);
        subs[6] = mk_sub([0.05, 0.05, 0.8]);
        let fab = Fabric {
            subs,
            albedo_var: 0.0,
            curv_pivot_lin: 0.214,
            detail_pivot: 0.5,
            rough_pivot: 0.5,
            stitches: matlib::StitchParams::default(),
        };
        let shade = vec![128u8; 32 * 32 * 4];
        let baked = bake_with_normal_udim(
            32,
            32,
            &shade,
            None,
            None,
            None,
            &tris,
            &fab,
            &|_, _| None,
            false,
            false,
            false,
            64,
            plan.udim,
        )
        .expect("2D UDIM bake");
        assert_eq!((baked.w, baked.h), (64, 64));
        assert_eq!(baked.udim2, Some(Udim2::UV(0, -1)));

        let sample_px = |u_raw: f32, v_raw: f32| -> [u8; 4] {
            let [uu, vv] = plan.udim.unwrap().unfold_uv([u_raw, v_raw]);
            let x = ((uu * baked.w as f32).floor() as u32).min(baked.w - 1);
            let y = ((vv * baked.h as f32).floor() as u32).min(baked.h - 1);
            let i = ((y * baked.w + x) * 4) as usize;
            [baked.px[i], baked.px[i + 1], baked.px[i + 2], baked.px[i + 3]]
        };

        // Quadrant (0, 0) stays red (sub 0, never overwritten by (0, -1) sub 6)
        let p00 = sample_px(0.30, 0.30);
        assert!(p00[0] > 180 && p00[2] < 90, "tile (0,0) should stay red sub 0, got {p00:?}");
        // Quadrant (0, -1) stays blue (sub 6)
        let p0n1 = sample_px(0.30, -0.70);
        assert!(p0n1[2] > 180 && p0n1[0] < 90, "tile (0,-1) should be blue sub 6, got {p0n1:?}");
        // Quadrant (1, 0) at (1.30, 0.25) stays red (sub 0, never overwritten by sub 4!)
        let p10 = sample_px(1.30, 0.25);
        assert!(p10[0] > 180 && p10[1] < 90, "tile (1,0) outer collar must stay red sub 0, got {p10:?}");
        // Relocated quadrant (1, -1) at (1.30, -0.75) gets green (sub 4 inner lining!)
        let p1n1 = sample_px(1.30, -0.75);
        assert!(p1n1[1] > 180 && p1n1[0] < 90, "relocated tile (1,-1) must be green sub 4, got {p1n1:?}");
    }
}
