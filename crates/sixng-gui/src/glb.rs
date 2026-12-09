#![allow(dead_code)]
//! CPU side of the model viewer: read an exported `model*.glb` (the layout
//! `sixng_core::gltf::mesh_glb` writes) plus the material extras, and decode
//! the referenced PNGs with a mip chain. Runs on a worker thread.
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable, Default)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub nrm: [f32; 3],
    pub tan: [f32; 4],
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub col: [u8; 4],
    pub joints: [u16; 4],
    pub weights: [u8; 4],
    /// Tint palette colour (GLB COLOR_0, linear); white = no tint.
    pub tint: [u8; 4],
    /// Vehicle sticker zone: `[0]` the zone (fourth byte of the model's
    /// second colour stream, GLB `_COLOR1`; on vehicle glass the first byte
    /// of the first, `_COLOR0`; 0 where the model has none),
    /// `[1]` which model of an assembled vehicle the vertex came from
    /// (0 = the vehicle itself, 1.. = fitted parts), `[2]` 1 when the model
    /// has the stream (a mesh without it carries no stickers), `[3]` on
    /// people the vertex's region for the hide masks of clothes (first byte
    /// of GLB `_REGION`; 0 = none).
    pub zone: [u8; 4],
    /// The third and fourth UV sets (GLB `TEXCOORD_2`, `TEXCOORD_3`) as
    /// half floats: u2, v2, u3, v3. The game's livery layouts may place
    /// a sticker in any of the four sets.
    pub uv23: [u16; 4],
}

/// How many of a strand piece's strands the game draws at a distance (its
/// strand count rule, read from the game's code by the shader archive
/// work). With d the distance in metres, T = tan(vertical field of view /
/// 2), H the view's height in pixels, t the mean strand width and
/// fd = min(1, 1 / (2 d DistanceScale)):
///
/// presets with ThicknessCurveVersion 2 (people's hair):
///   p = min(1, t H / (max(d T, MinDistance) x TargetThickness))
///   share = m + (p - m) x UseThicknessCurve, m = min(fd, p);
///   nothing is drawn when 2 d T > DistanceCutoff
///
/// presets with version 1 (fur), R the piece's extent:
///   q = t / max((d - R) T, 0.1), a = min(1, 2/3 H q), b = min(1, 2 H q)
///   share = f + (b - f) x max(UseThicknessCurve, 0.1), f = min(fd, a)
///
/// The first round(count x share) strands in stored order are drawn, at
/// their own width. Two global factors of the rule that start at 0 are
/// taken as 0; that H is the render height is not confirmed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrandLod {
    /// Strands in the mesh (in stored order, the same number of indices each).
    pub strands: u32,
    /// Strands the piece stores.
    pub stored: u32,
    /// ThicknessCurveVersion of the piece's preset (1 or 2).
    pub version: u8,
    /// Mean strand width in metres (of the parameter set's first ramp).
    pub t: f32,
    pub target: f32,
    pub dist_scale: f32,
    pub min_dist: f32,
    pub use_curve: f32,
    pub cutoff: f32,
    /// Version 1: the piece's extent in metres (the largest half-size of its box).
    pub radius: f32,
    /// ShadowLodScale: the sun shadow pass draws this share of the main pass's share.
    pub shadow_scale: f32,
    /// GILodScale and GIDistanceCutoff: the share of the drawn strands the game's ray-traced passes keep.
    pub gi_scale: f32,
    pub gi_cutoff: f32,
}

/// Lines of the reference view the game's strand count rule works in (H = 1440 in its LOD function, a global
/// that is not the render target's height).
pub const STRAND_RULE_LINES: f32 = 1440.0;

impl StrandLod {
    /// Share of the stored strands drawn at distance `d` in a view `h` pixels high with tan(fov / 2) = `tan`.
    pub fn share(&self, d: f32, h: f32, tan: f32) -> f32 {
        let d = d.max(1e-3);
        let fd = (1.0 / (2.0 * d * self.dist_scale.max(1e-6))).min(1.0);
        if self.version == 1 {
            let q = self.t / ((d - self.radius) * tan).max(0.1);
            let (a, b) = ((h * 2.0 / 3.0 * q).min(1.0), (2.0 * h * q).min(1.0));
            let f = fd.min(a);
            return f + (b - f) * self.use_curve.max(0.1);
        }
        if 2.0 * d * tan > self.cutoff {
            return 0.0;
        }
        let p = (self.t * h / ((d * tan).max(self.min_dist).max(1e-6) * self.target.max(1e-6))).min(1.0);
        let m = fd.min(p);
        m + (p - m) * self.use_curve
    }

    /// Share drawn into the sun shadow map: ShadowLodScale of the main share, which version 1 then caps and
    /// lifts by the same two terms as the main share.
    pub fn shadow_share(&self, d: f32, h: f32, tan: f32) -> f32 {
        let s = self.share(d, h, tan) * self.shadow_scale;
        if self.version != 1 {
            return s;
        }
        let q = self.t / ((d.max(1e-3) - self.radius) * tan).max(0.1);
        let (a, b) = ((h * 2.0 / 3.0 * q).min(1.0), (2.0 * h * q).min(1.0));
        let s = s.min(a);
        s + (b - s) * self.use_curve.max(0.1)
    }

    /// The game's ray-traced passes (its ray-traced sun shadows among them): of the `m` strands the main pass
    /// draws, the first n = m x min(1, GILodScale) rounded down to a power of two are kept, each as a ribbon
    /// m / n times its own width, so the summed width stays. None past the GI cutoff distance. Returns n.
    pub fn traced_strands(&self, m: f32, d: f32, tan: f32) -> f32 {
        let x = m * self.gi_scale.clamp(0.0, 1.0);
        if x < 1.0 || 2.0 * d * tan > self.gi_cutoff {
            return 0.0;
        }
        2f32.powf(x.log2().floor())
    }

    /// Indices to draw of the mesh's `n_idx` for a share of the stored strands.
    pub fn indices(&self, n_idx: u32, share: f32) -> u32 {
        if self.strands == 0 {
            return n_idx;
        }
        let want = (self.stored as f32 * share).round() as u32;
        (n_idx / self.strands) * want.min(self.strands)
    }
}

#[cfg(test)]
mod strand_lod_tests {
    use super::StrandLod;

    #[test]
    fn the_strand_count_falls_with_distance() {
        // long head hair: mean width 0.23 mm, TargetThickness 1.5, DistanceScale 1, MinDistance 0.1, UseThicknessCurve 0.5
        let l = StrandLod { strands: 800, stored: 1000, version: 2, t: 2.3e-4, target: 1.5, dist_scale: 1.0, min_dist: 0.1, use_curve: 0.5, cutoff: 100.0, radius: 0.0, shadow_scale: 0.15, gi_scale: 0.1, gi_cutoff: 100.0 };
        // a 1440-pixel view with tan(fov / 2) = 0.5
        for (d, want) in [(0.5, 0.883), (1.0, 0.442), (2.0, 0.221), (5.0, 0.088)] {
            assert!((l.share(d, 1440.0, 0.5) - want).abs() < 2e-3, "{d}: {}", l.share(d, 1440.0, 0.5));
        }
        // very close: every strand; a narrower view: more strands; beyond the cutoff: none (the renderer passes
        // the rule's fixed reference lines, STRAND_RULE_LINES, whatever its window)
        assert_eq!(l.share(0.1, 1440.0, 0.5), 1.0);
        assert!(l.share(2.0, 1440.0, 0.25) > l.share(2.0, 1440.0, 0.5) && l.share(2.0, 2160.0, 0.5) > l.share(2.0, 1440.0, 0.5));
        assert_eq!(l.share(120.0, 1440.0, 0.5), 0.0);
        // the mesh holds the first 800 of 1000 strands, 6 indices each
        assert_eq!(l.indices(4800, 1.0), 4800);
        assert_eq!(l.indices(4800, 0.442), 6 * 442);
        // ray-traced passes: of 442 drawn strands 44.2 would be kept, rounded down to 32; none past the cutoff
        assert_eq!(l.traced_strands(442.0, 1.0, 0.5), 32.0);
        assert_eq!(l.traced_strands(442.0, 120.0, 0.5), 0.0);
        assert_eq!(l.traced_strands(5.0, 1.0, 0.5), 0.0);
    }

    #[test]
    fn fur_follows_the_first_version_of_the_rule() {
        // fur 0.21 mm wide, DistanceScale 1, UseThicknessCurve 0, extent 0.3 m
        let l = StrandLod { strands: 1000, stored: 1000, version: 1, t: 2.1e-4, target: 1.5, dist_scale: 1.0, min_dist: 0.1, use_curve: 0.0, cutoff: 100.0, radius: 0.3, shadow_scale: 0.25, gi_scale: 0.0, gi_cutoff: 100.0 };
        // at 2.3 m: q = t / (2 x 0.5) = 2.1e-4, a = min(1, 960 q) = 0.2016, b = min(1, 2880 q) = 0.6048, fd = 0.217
        let f = l.share(2.3, 1440.0, 0.5);
        assert!((f - (0.2016 + (0.6048 - 0.2016) * 0.1)).abs() < 1e-3, "{f}");
        // near: the distance term alone holds it at 1
        assert_eq!(l.share(0.4, 1440.0, 0.5), 1.0);
        // the shadow share at 2.3 m: 0.25 x 0.2419 = 0.0605, lifted a tenth of the way to b
        assert!((l.shadow_share(2.3, 1440.0, 0.5) - (0.0605 + (0.6048 - 0.0605) * 0.1)).abs() < 1e-3);
    }
}

pub struct Mesh {
    pub name: String,
    pub verts: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
    pub skinned: bool,
    pub has_tangents: bool,
    pub uv_sets: usize,
    pub centre: [f32; 3],
    /// A strand hair piece that follows the game's strand count rule.
    pub strand_lod: Option<StrandLod>,
    /// Per vertex, the second byte of the `_REGION` stream: the part's own
    /// self-cull region for `0x275822c4` (`joaat("self")`), used on body skin
    /// (waist overlap strip / first-person torso) and multi-variant garments
    /// and accessories (piercings, rings, shoes, shorts). Empty when all zero.
    pub region2: Vec<u8>,
    /// Morph targets (glTF `targets`, names from the mesh's
    /// `extras.targetNames`): one position offset per vertex, glTF space.
    /// On heads these are the face's expression shape keys.
    pub morphs: Vec<(String, Vec<[f32; 3]>)>,
}

/// Close-up fabric weave of a clothing material (see `Material::detail`).
#[derive(Clone, Copy)]
pub struct Detail {
    /// Image of the tile's grey value (linear, tiling, with mips).
    pub image: usize,
    /// Scale and rotation (radians) of the second UV set.
    pub scale: f32,
    pub rot: f32,
    /// The tile's mean grey value: what the baked colour was made with.
    pub mean: f32,
}

/// One texture slot of a material, as written in the material extras.
#[derive(Clone)]
pub struct Slot {
    pub role: String,
    pub param_hash: String,
    pub hash: String,
    pub png: Option<String>,
    /// ok | lowmip | flat | missing | other
    pub status: String,
    pub mip: u32,
    pub size: [u32; 2],
    pub format: String,
}

#[derive(Clone, Copy, Debug)]
pub struct SkinDetail {
    pub spec2: Option<usize>,
    pub normal: Option<usize>,
    pub control: Option<usize>,
    pub uv_scale: [f32; 2],
    pub strength: [f32; 2],
    /// `lerp(1, speculartex B, occlusion)` is the skin's ambient occlusion.
    pub occlusion: f32,
    /// Translucency bias (`saturate(speculartex R - bias)`), when the export
    /// found translucent pixels (`extras.skin_spec.translucency.png`); the
    /// viewer shades it through the skin_default profile.
    pub translucency: Option<f32>,
}

/// Multi-layer world material payload mapped into the existing 8 `@group(1)`
/// texture bindings and `MatU::glass` (with `glass[3][3] = 0.0` so ped-glass
/// stays disabled).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MultiLayer {
    /// Two-layer world material (`standard_2lyr*` / `prop_2lyr_batch`, `M.tile.w = 3.0`).
    /// Extra slots 3..8: `[lyr1_diff, lyr1_nrm, lyr1_mata, control, dirt]`.
    Two {
        extra: [Option<usize>; 5],
        params: [[f32; 4]; 4],
    },
    /// Four-layer ground material (`standard_uber_4lyr*`, `M.tile.w = 4.0`).
    /// Slot 2 = `lookup`, slots 3..8 = `[lyr1_diff, lyr2_diff, lyr3_diff, tint, tint_nrm]`.
    Four {
        lookup: Option<usize>,
        extra: [Option<usize>; 5],
        params: [[f32; 4]; 4],
    },
}

impl MultiLayer {
    pub fn params(self) -> [[f32; 4]; 4] {
        match self {
            MultiLayer::Two { params, .. } | MultiLayer::Four { params, .. } => params,
        }
    }
}

#[derive(Clone)]
pub struct Material {
    pub name: String,
    pub class: String,
    pub alpha_mode: String,
    pub base_factor: [f32; 4],
    pub base: Option<usize>,
    /// The UV set the base colour texture is laid out in (its `texCoord`:
    /// 0, or 3 for an upper body with its decorations baked in).
    pub base_uv: u32,
    pub normal: Option<usize>,
    pub packed: Option<usize>,
    pub emissive: Option<usize>,
    /// Metallic and roughness factors of a stand-in surface (tyre rubber,
    /// lamp-reflector chrome); None = the viewer's defaults.
    pub mr: Option<[f32; 2]>,
    /// The base texture is a tint mask (animal coats): its green channel
    /// (shading) is shown as grey.
    pub tint_mask: bool,
    /// Ped clothing whose base texture is the grey shade map (`ped_tint` in
    /// the extras): the viewer colours it with the outfit's tint. Also set,
    /// with no base texture, on ped clothing whose textures are not in the
    /// install: it is coloured per vertex.
    pub ped_shade: bool,
    /// Clothing: the tiling fabric texture of the garment's main
    /// sub-material, drawn by the shader as close-up weave over the baked
    /// colour (`fabric::bake` keeps that sub-material's weave out of the
    /// bake and marks its texels in the base texture's alpha).
    pub detail: Option<Detail>,
    /// Vehicle parts: the layer detail texture, whose green channel is the
    /// column of the material palette at each pixel.
    pub ramp_u: Option<usize>,
    /// Vehicle parts: the palette row of each part id as an image (128
    /// columns, row = part id), set by the viewer for the look shown.
    pub ramp: Option<usize>,
    /// Vehicle parts: the game's tiling wear mask (material parameter
    /// `b9f4bdac`, three grunge channels), where the second layer shows.
    pub wear_mask: Option<usize>,
    /// Vehicle parts: the primer's mask (material parameter `640111c6`,
    /// three splat masks), where the second wear layer shows.
    pub primer_mask: Option<usize>,
    /// Vehicle parts: the game's dust and scratch mask (`dusttexture`,
    /// material parameter `fb03ae36`), which adds roughness and takes off
    /// clear coat where the part's age record turns it on.
    pub dust_mask: Option<usize>,
    /// Vehicle parts coloured per vertex (COLOR_0; alpha 254 = the primary
    /// body paint, other values = metalness in four steps x 50 + roughness in 50 steps).
    pub parts: bool,
    /// The packed slot holds a vehicle layer's material map
    /// (`lyr0materialatex`): only its blue channel is used, as occlusion.
    pub occlusion_only: bool,
    /// The packed slot holds a verified world RG metallic/roughness map
    /// (`speculartex` `c6f46e79` or non-vehicle `lyr0materialatex` `2bb2ede8`):
    /// R = metallic, G = roughness, AO = 1.0 (`M.flags.w & 0x4`).
    pub verified_rg_pbr: bool,
    /// Two-layer or four-layer world material blending payload (`M.tile.w = 3.0 / 4.0`).
    pub multilayer: Option<MultiLayer>,
    /// Ped skin (`ped_standard_skin`, `ped_standard_lod_skin`): the packed
    /// slot holds the `speculartex` spec map, whose green is roughness, and
    /// this is the specular factor (`1 + fresnel`; F0 = 0.04 x it).
    pub skin_spec: Option<f32>,
    /// Ped skin's engine detail (`extras.skin_spec.detail`): `speculartex2`,
    /// the material's 4 x 4 sheets of detail-normal and detail-control
    /// tiles, the tiling and strengths, and the occlusion strength.
    pub skin_detail: Option<SkinDetail>,
    /// How much brighter (or dimmer) than the viewer's emissive level an
    /// emissive material lights, from the GLB's emissive strength
    /// (`emissive_scale`); 1 when the export does not say.
    pub emissive_scale: f32,
    /// The material lights: its class is `emissive`, or the GLB gives it
    /// an emissive texture (emissive shaders of other classes).
    pub lit: bool,
    /// The colour of the light (the GLB emissiveFactor divided by its
    /// brightest channel); white when the export does not say.
    pub emissive_tint: [f32; 3],
    pub slots: Vec<Slot>,
    /// worst slot status: ok / lowmip / flat
    pub gap: String,
    pub shader_hash: String,
    /// Decal layer order when the material is in the decal bucket.
    pub decal: Option<u8>,
    /// Ped glass (`ped_standard_muv_alpha` lenses): the material library's
    /// transmission record of the glass sub-material, drawn by the viewer's
    /// tinted-glass blend. Set by the model view, not read from the GLB.
    /// Transmission record (`matlib::Transmission`), used by ped glass
    /// (`ped_standard_muv_alpha`) and retail vehicle glass / polycarbonate
    /// lamp lenses (`standard_vehicle_glass*`, `standard_vehicle_alpha*`).
    pub glass: Option<sixng_core::matlib::Transmission>,
}

/// Per-material glTF 2.0 PBR extension values (`KHR_materials_sheen`,
/// `KHR_materials_iridescence`, `KHR_materials_anisotropy`) parsed from loaded
/// GLBs for live Model Viewer retail shading (e.g. iridescent bird plumage,
/// `ped_standard_animal` `animalsheencolor` + `anisotex` feathers) without
/// altering [`Material`]'s struct layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MaterialPbrExt {
    pub sheen_color: Option<[f32; 3]>,
    pub sheen_roughness: Option<f32>,
    pub iridescence_ior: Option<f32>,
    pub iridescence_thickness_um: Option<f32>,
    pub anisotropy: Option<f32>,
    /// `KHR_materials_specular.specularFactor` (dielectric F0 = `0.04 * specular_factor`).
    pub specular_factor: Option<f32>,
}

impl MaterialPbrExt {
    fn is_empty(&self) -> bool {
        self.sheen_color.is_none()
            && self.sheen_roughness.is_none()
            && self.iridescence_ior.is_none()
            && self.iridescence_thickness_um.is_none()
            && self.anisotropy.is_none()
            && self.specular_factor.is_none()
    }
}

fn pbr_ext_store() -> &'static Mutex<HashMap<u64, MaterialPbrExt>> {
    static STORE: OnceLock<Mutex<HashMap<u64, MaterialPbrExt>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pbr_ext_key(name: &str, shader_hash: &str, slots: &[Slot]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h = (*h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        *h = (*h ^ 0xff).wrapping_mul(0x100_0000_01b3);
    };
    mix(&mut h, name.as_bytes());
    mix(&mut h, shader_hash.as_bytes());
    for s in slots.iter().take(4) {
        mix(&mut h, s.param_hash.as_bytes());
        mix(&mut h, s.hash.as_bytes());
    }
    h
}

pub fn parse_material_pbr_ext(m: &Value) -> Option<MaterialPbrExt> {
    let ext = m.get("extensions")?.as_object()?;
    let mut out = MaterialPbrExt::default();
    if let Some(sh) = ext.get("KHR_materials_sheen").and_then(Value::as_object) {
        if let Some(a) = sh.get("sheenColorFactor").and_then(Value::as_array).filter(|a| a.len() >= 3) {
            let c = [
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
                a[2].as_f64().unwrap_or(0.0) as f32,
            ];
            if c.iter().all(|v| v.is_finite()) {
                out.sheen_color = Some(c);
            }
        }
        if let Some(r) = sh.get("sheenRoughnessFactor").and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite()) {
            out.sheen_roughness = Some(r.clamp(0.05, 1.0));
        }
    }
    if let Some(ir) = ext.get("KHR_materials_iridescence").and_then(Value::as_object) {
        if let Some(ior) = ir.get("iridescenceIor").and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite()) {
            out.iridescence_ior = Some(ior.clamp(1.05, 3.0));
        }
        if let Some(nm) = ir.get("iridescenceThicknessMaximum").and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0) {
            // glTF stores thickness in nanometres; shader `eval_iridescence` takes micrometres.
            let um = if nm > 10.0 { nm / 1000.0 } else { nm };
            out.iridescence_thickness_um = Some(um.clamp(0.05, 3.0));
        }
    }
    if let Some(an) = ext.get("KHR_materials_anisotropy").and_then(Value::as_object) {
        if let Some(s) = an.get("anisotropyStrength").and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite()) {
            out.anisotropy = Some(s.clamp(0.0, 0.95));
        }
    }
    if let Some(sp) = ext.get("KHR_materials_specular").and_then(Value::as_object) {
        if let Some(sf) = sp.get("specularFactor").and_then(Value::as_f64).map(|v| v as f32).filter(|v| v.is_finite() && *v >= 0.0) {
            out.specular_factor = Some(sf.clamp(0.0, 2.0));
        }
    }
    (!out.is_empty()).then_some(out)
}

pub fn register_material_pbr_ext(mt: &Material, ext: MaterialPbrExt) {
    if ext.is_empty() {
        return;
    }
    let key = pbr_ext_key(&mt.name, &mt.shader_hash, &mt.slots);
    let mut map = pbr_ext_store().lock().unwrap();
    if map.len() >= 8192 {
        map.clear();
    }
    map.insert(key, ext);
}

pub fn material_pbr_ext(mt: &Material) -> Option<MaterialPbrExt> {
    let key = pbr_ext_key(&mt.name, &mt.shader_hash, &mt.slots);
    pbr_ext_store().lock().unwrap().get(&key).copied()
}

/// Retail vehicle window shader hashes (`standard_vehicle_glass*` + `standard_vehicle_2lyr_alpha`).
pub fn is_vehicle_window_shader(hash: &str) -> bool {
    matches!(hash, "fa9cc069" | "4917c9a9" | "886e660c" | "4dc0ac6a")
}

/// Retail vehicle lamp lens shader hashes (`standard_vehicle_alpha*` + `standard_vehicle_iridescence_alpha`).
pub fn is_vehicle_lens_shader(hash: &str) -> bool {
    matches!(hash, "389206d1" | "31212453" | "c53bc240" | "0e371966")
}

/// Retail vehicle license plate shader hash (`standard_vehicle_2lyr_licenseplate`).
pub fn is_vehicle_plate_shader(hash: &str) -> bool {
    hash == "0b11a70e"
}

/// Retail weapon optic / scope / reticle / tactical flashlight glass shader hashes:
/// `weapon_muv_alpha` (`348b6795`), `standard_alpha_looking_glass` (`706a491e`),
/// and `standard_looking_glass_tube` (`9a1c2a40`).
pub fn is_weapon_optic_shader(hash: &str) -> bool {
    matches!(hash, "348b6795" | "706a491e" | "9a1c2a40")
}

/// Retail building fake-interior room-box cubemap parallax shaders
/// (`standard_interior`, `standard_2lyr_interior`, `standard_2lyr_pxm_interior`,
/// `standard_2lyr_curved_interior`).
pub fn is_interior_parallax_shader(hash: &str) -> bool {
    matches!(hash, "b77d4c90" | "281e9287" | "4dbcaecb" | "6d8b28b2")
}

/// Retail animated emissive shader mode (`standard_emissive_animated*`):
/// `1` = scrolling/pulsing animated emissive (`standard_emissive_animated*`),
/// `2` = RG UV-distortion map (`standard_emissive_animated_distortion`, `6f5ab90c`),
/// `3` = 3-layer animated blend (`standard_emissive_animated_3lyr`, `e5b043d3` + `5737dcca`),
/// `0` = not an animated emissive shader.
pub fn animated_emissive_mode(hash: &str) -> u32 {
    match hash {
        "416806db" | "0caa248e" | "59c1d684" => 1,
        "87939bcc" => 2,
        "9a410d39" => 3,
        _ => 0,
    }
}

/// Retail single-layer / emissive / fabric / decal parallax-occlusion-mapping
/// shaders (`standard_pxm*`, `standard_emissive_layer_pxm*`, `standard_fabric_pxm*`,
/// `standard_pxm_decal*`) whose `speculartex2` (`739e3d0d`) blue channel stores
/// the linear heightmap (`standard_pxm:PS_DeferredTextured`). Excludes multi-layer
/// and fake-interior shaders which have dedicated pipelines.
pub fn is_pxm_shader(hash: &str) -> bool {
    if hash.is_empty() || is_interior_parallax_shader(hash) {
        return false;
    }
    let name = sixng_core::names::shader(hash).unwrap_or_default();
    let is_pxm = name.contains("_pxm")
        || matches!(
            hash,
            "c6524e8b" | "3a09c775" | "b11b3809" | "8883d020" | "70746df0" | "ea9cce3a"
        );
    is_pxm
        && !name.contains("2lyr")
        && !name.contains("3lyr")
        && !name.contains("4lyr")
        && !name.contains("interior")
}

/// Stitch 6 square cubemap faces (`+X, -X, +Y, -Y, +Z, -Z`) side-by-side into a
/// `(6 * s) x s` horizontal RGBA8 strip (each face reduced to `<= max_face`).
/// Because retail cubemap face sizes are powers of two, standard 2x2 mip
/// downsampling stays strictly inside each face slot down to `6 x 1`.
fn stitch_cubemap_strip_rgba(
    faces: &[(u32, u32, Vec<u8>)],
    max_face: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if faces.len() != 6 {
        return None;
    }
    let cap = max_face.clamp(16, 256);
    let mut reduced = Vec::with_capacity(6);
    let mut side = 0u32;
    for (w, h, px) in faces {
        if *w == 0 || *h == 0 || px.len() != (*w as usize) * (*h as usize) * 4 {
            return None;
        }
        let r = reduce_to((*w, *h, px.clone()), cap);
        if r.0 != r.1 {
            return None;
        }
        if side == 0 {
            side = r.0;
        } else if r.0 != side {
            return None;
        }
        reduced.push(r);
    }
    if side == 0 {
        return None;
    }
    let strip_w = side * 6;
    let mut out = vec![0u8; (strip_w as usize) * (side as usize) * 4];
    for (f, (_, _, px)) in reduced.iter().enumerate() {
        let x_off = f * (side as usize);
        let row_bytes = (side as usize) * 4;
        for y in 0..side as usize {
            let src_start = y * row_bytes;
            let dst_start = (y * (strip_w as usize) + x_off) * 4;
            out[dst_start..dst_start + row_bytes]
                .copy_from_slice(&px[src_start..src_start + row_bytes]);
        }
    }
    Some((strip_w, side, out))
}

/// Build the dual-source Beer-Lambert `Transmission` record for a retail weapon
/// optic lens (`weapon_muv_alpha`, `standard_looking_glass_tube`) or etched
/// scope reticle glass (`standard_alpha_looking_glass`).
pub fn optic_glass_transmission(hash: &str) -> sixng_core::matlib::Transmission {
    if hash == "706a491e" {
        // `standard_alpha_looking_glass` (`w_at_optic_scopeinner_01_hi` 2K etched
        // reticle crosshair): transparent optic pane (`a0 ~ 0`) with razor-sharp
        // jet-black etched lines (`a0 = 1.0`, `opaque_from = 0.60`).
        sixng_core::matlib::Transmission {
            absorption: [22.0, 18.0, 20.0],
            absorption_albedo: 0.0,
            scattering: [0.0; 3],
            scattering_albedo: 0.0,
            thickness: 0.004,
            thickness_mask: 0.0,
            path_cap: 0.008,
            anisotropy: 0.5,
            back_front: -0.1,
            alpha_divisor: 0.25,
            opaque_from: 0.60,
            profile: 0,
        }
    } else {
        // `weapon_muv_alpha` (`348b6795`, red-dot/holo/scope/flashlight lenses) &
        // `standard_looking_glass_tube` (`9a1c2a40`): clear optical glass with
        // subtle blue-green anti-reflective coating tint (~91–96% transmission).
        sixng_core::matlib::Transmission {
            absorption: [32.0, 20.0, 14.0],
            absorption_albedo: 0.0,
            scattering: [0.0; 3],
            scattering_albedo: 0.0,
            thickness: 0.003,
            thickness_mask: 0.0,
            path_cap: 0.007,
            anisotropy: 0.8,
            back_front: -0.1,
            alpha_divisor: 0.30,
            opaque_from: 0.85,
            profile: 0,
        }
    }
}

/// Build the dual-source Beer-Lambert `Transmission` record for a retail
/// vehicle window or polycarbonate lamp lens.
///
/// Matches the analytical Beer-Lambert shader equation (`T = exp(-sigma * d)`
/// with grazing-angle optical path lengthening `1 / |N·V|` capped at `path_cap`,
/// ceramic frit opacity threshold `opaque_from`, and optional retail `ef71c095`
/// window tint override).
pub fn vehicle_glass_transmission(is_window: bool, tint_rgba: Option<[u8; 4]>) -> sixng_core::matlib::Transmission {
    if is_window {
        // Safety glass (`0f2e7960 = 0.005 m`, `5775351a = 0.01 m`, `4c844830 = 1.0`).
        // Clear pane alpha in `diffusetex` is ~0.50; black ceramic frit border is 1.0.
        let d_base = 0.005_f32;
        let absorption = match tint_rgba {
            Some(rgba) if rgba[0] < 128 && rgba[1] < 128 && rgba[2] < 128 => {
                // Dark smoke / limo / pure black (`ef71c095`): convert target opacity
                // to Beer-Lambert extinction sigma = -ln(1 - a) / d_base.
                let a = (rgba[3] as f32 / 255.0).clamp(0.0, 0.99);
                let t = (1.0 - a).max(0.02);
                let sig = -t.ln() / d_base;
                [sig * 1.04, sig * 0.96, sig * 1.02]
            }
            _ => {
                // Stock automotive green-grey safety glass (~78–83% head-on transmittance).
                [48.0, 36.0, 44.0]
            }
        };
        sixng_core::matlib::Transmission {
            absorption,
            absorption_albedo: 0.0,
            scattering: [0.0; 3],
            scattering_albedo: 0.0,
            thickness: d_base,
            thickness_mask: 0.0,
            path_cap: 0.01,
            anisotropy: 1.0,
            back_front: -0.1,
            alpha_divisor: 0.45,
            opaque_from: 0.72,
            profile: 0,
        }
    } else {
        // Polycarbonate headlight / taillight / indicator lens (`0f2e7960 = 0.0025 m`,
        // `fdb5d5a7 = 1.584` IOR). Colour-weighted Beer-Lambert absorption transmits
        // clear headlight lenses cleanly (~91%) and tints red/amber lenses physically.
        sixng_core::matlib::Transmission {
            absorption: [160.0, 160.0, 160.0],
            absorption_albedo: 0.95,
            scattering: [0.0; 3],
            scattering_albedo: 0.0,
            thickness: 0.0025,
            thickness_mask: 0.0,
            path_cap: 0.008,
            anisotropy: 0.5,
            back_front: -0.1,
            alpha_divisor: 0.30,
            opaque_from: 0.88,
            profile: 0,
        }
    }
}

/// Convert a `matlib::Transmission` record to the 4×vec4 uniform layout used by `shader.wgsl`.
pub fn transmission_uniform(g: sixng_core::matlib::Transmission) -> [[f32; 4]; 4] {
    [
        [g.absorption[0], g.absorption[1], g.absorption[2], g.absorption_albedo],
        [g.scattering[0], g.scattering[1], g.scattering[2], g.scattering_albedo],
        [g.thickness, g.path_cap, g.anisotropy, g.back_front],
        [g.alpha_divisor, g.opaque_from, g.thickness_mask, 1.0],
    ]
}

pub struct Joint {
    pub name: String,
    pub parent: Option<usize>,
    /// local transform (column-major)
    pub local: [f32; 16],
    pub ibm: [f32; 16],
}

/// Optional second set of skin influences (`JOINTS_1` / `WEIGHTS_1`) for one
/// mesh, stored parallel to `Model::meshes` so `Mesh` / `Vertex` stay unchanged.
/// Both vectors are empty when the mesh uses at most 4 influences per vertex.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtraSkin {
    pub joints1: Vec<[u16; 4]>,
    pub weights1: Vec<[u8; 4]>,
}

impl ExtraSkin {
    pub fn is_empty(&self) -> bool {
        self.joints1.is_empty() || self.weights1.is_empty()
    }

    pub fn for_vert(&self, vi: usize) -> Option<([u16; 4], [u8; 4])> {
        let j = *self.joints1.get(vi)?;
        let w = *self.weights1.get(vi)?;
        Some((j, w))
    }
}

pub struct Image {
    pub key: String,
    /// mip chain RGBA8, level 0 first
    pub mips: Vec<(u32, u32, Vec<u8>)>,
    pub srgb: bool,
    /// Block-compressed copy of the chain (the 3D map); when set, `mips`
    /// keeps only the level sizes.
    pub bc: Option<crate::bc::Bc>,
}

impl Image {
    /// Pixel bytes held (block-compressed if compressed).
    pub fn bytes(&self) -> usize {
        match &self.bc {
            Some(b) => b.levels.iter().map(|l| l.len()).sum(),
            None => self.mips.iter().map(|m| m.2.len()).sum(),
        }
    }

    /// Replace the RGBA chain by BC1 / BC3 blocks when the size allows.
    pub fn compress(&mut self) {
        if self.bc.is_some() || self.mips.is_empty() {
            return;
        }
        if let Some(b) = crate::bc::compress(&self.mips) {
            self.bc = Some(b);
            for m in &mut self.mips {
                m.2 = Vec::new();
            }
        }
    }
}

pub struct Model {
    pub path: PathBuf,
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub joints: Vec<Joint>,
    pub images: Vec<Image>,
    pub bbox: [[f32; 3]; 2],
    pub triangles: usize,
    pub vertices: usize,
    pub extras: Value,
}

fn rd_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

struct Doc<'a> {
    j: Value,
    bin: &'a [u8],
}

impl<'a> Doc<'a> {
    /// Raw elements of an accessor as f32 (normalised for u8/u16).
    /// A VEC3 float accessor that may be sparse (how morph targets are
    /// written): zeros, the sparse values put at their indices.
    fn vec3_maybe_sparse(&self, acc: usize) -> Result<Vec<[f32; 3]>> {
        let a = &self.j["accessors"][acc];
        let n = a["count"].as_u64().ok_or_else(|| anyhow!("accessor count"))? as usize;
        let mut out = if a.get("bufferView").is_some() {
            let (f, _) = self.floats(acc)?;
            f.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
        } else {
            vec![[0f32; 3]; n]
        };
        let sp = &a["sparse"];
        if let Some(k) = sp["count"].as_u64() {
            let view = |v: &Value| -> usize {
                let bv = &self.j["bufferViews"][v["bufferView"].as_u64().unwrap_or(0) as usize];
                bv["byteOffset"].as_u64().unwrap_or(0) as usize + v["byteOffset"].as_u64().unwrap_or(0) as usize
            };
            let (io, vo) = (view(&sp["indices"]), view(&sp["values"]));
            let ict = sp["indices"]["componentType"].as_u64().unwrap_or(5125);
            for j in 0..k as usize {
                let i = match ict {
                    5125 => u32::from_le_bytes(self.bin.get(io + 4 * j..io + 4 * j + 4).ok_or_else(|| anyhow!("sparse index"))?.try_into()?) as usize,
                    5123 => u16::from_le_bytes(self.bin.get(io + 2 * j..io + 2 * j + 2).ok_or_else(|| anyhow!("sparse index"))?.try_into()?) as usize,
                    _ => *self.bin.get(io + j).ok_or_else(|| anyhow!("sparse index"))? as usize,
                };
                if i < n && vo + 12 * j + 12 <= self.bin.len() {
                    out[i] = [rd_f32(self.bin, vo + 12 * j), rd_f32(self.bin, vo + 12 * j + 4), rd_f32(self.bin, vo + 12 * j + 8)];
                }
            }
        }
        Ok(out)
    }

    fn floats(&self, acc: usize) -> Result<(Vec<f32>, usize)> {
        let a = &self.j["accessors"][acc];
        let n = a["count"]
            .as_u64()
            .ok_or_else(|| anyhow!("accessor count"))? as usize;
        let comps = match a["type"].as_str().unwrap_or("") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            t => return Err(anyhow!("accessor type {t}")),
        };
        let ct = a["componentType"].as_u64().unwrap_or(0);
        let norm = a["normalized"].as_bool().unwrap_or(false);
        let bv = &self.j["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize
            + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        let csz = match ct {
            5126 | 5125 => 4,
            5123 | 5122 => 2,
            5121 | 5120 => 1,
            _ => return Err(anyhow!("component type {ct}")),
        };
        let stride = bv["byteStride"]
            .as_u64()
            .map(|s| s as usize)
            .unwrap_or(comps * csz);
        let mut out = Vec::with_capacity(n * comps);
        for i in 0..n {
            for c in 0..comps {
                let o = off + i * stride + c * csz;
                let v = match ct {
                    5126 => rd_f32(self.bin, o),
                    5125 => u32::from_le_bytes(self.bin[o..o + 4].try_into()?) as f32,
                    5123 => {
                        let x = u16::from_le_bytes(self.bin[o..o + 2].try_into()?) as f32;
                        if norm {
                            x / 65535.0
                        } else {
                            x
                        }
                    }
                    5121 => {
                        let x = self.bin[o] as f32;
                        if norm {
                            x / 255.0
                        } else {
                            x
                        }
                    }
                    _ => 0.0,
                };
                out.push(v);
            }
        }
        Ok((out, comps))
    }
    fn u32s(&self, acc: usize) -> Result<Vec<u32>> {
        let a = &self.j["accessors"][acc];
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let ct = a["componentType"].as_u64().unwrap_or(0);
        let bv = &self.j["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize
            + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        Ok((0..n)
            .map(|i| match ct {
                5125 => {
                    u32::from_le_bytes(self.bin[off + 4 * i..off + 4 * i + 4].try_into().unwrap())
                }
                5123 => {
                    u16::from_le_bytes(self.bin[off + 2 * i..off + 2 * i + 2].try_into().unwrap())
                        as u32
                }
                _ => self.bin[off + i] as u32,
            })
            .collect())
    }
    /// JOINTS_0 as u16 x 4 (componentType 5121 or 5123).
    fn joints4(&self, acc: usize) -> Result<Vec<[u16; 4]>> {
        let a = &self.j["accessors"][acc];
        if a["componentType"].as_u64() != Some(5123) {
            return Ok(self
                .u8x4(acc)?
                .into_iter()
                .map(|c| c.map(|x| x as u16))
                .collect());
        }
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let bv = &self.j["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize
            + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        let r = |o: usize| u16::from_le_bytes([self.bin[o], self.bin[o + 1]]);
        Ok((0..n)
            .map(|i| {
                let o = off + 8 * i;
                [r(o), r(o + 2), r(o + 4), r(o + 6)]
            })
            .collect())
    }
    fn u8x4(&self, acc: usize) -> Result<Vec<[u8; 4]>> {
        let a = &self.j["accessors"][acc];
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let bv = &self.j["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize
            + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        Ok((0..n)
            .map(|i| self.bin[off + 4 * i..off + 4 * i + 4].try_into().unwrap())
            .collect())
    }
    /// WEIGHTS_0 / WEIGHTS_1 as u8 x 4 (componentType 5121, 5123, or 5126).
    fn weights4(&self, acc: usize) -> Result<Vec<[u8; 4]>> {
        let a = &self.j["accessors"][acc];
        match a["componentType"].as_u64() {
            Some(5121) => self.u8x4(acc),
            Some(5123) => Ok(self
                .joints4(acc)?
                .into_iter()
                .map(|c| c.map(|x| ((x as u32 * 255 + 32767) / 65535) as u8))
                .collect()),
            Some(5126) => {
                let (f, _) = self.floats(acc)?;
                Ok(f.chunks_exact(4)
                    .map(|c| [0, 1, 2, 3].map(|k| (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
                    .collect())
            }
            _ => self.u8x4(acc),
        }
    }
}

/// Split a GLB file into (json, bin).
pub fn split_glb(b: &[u8]) -> Result<(Value, &[u8])> {
    if b.len() < 20 || &b[0..4] != b"glTF" {
        return Err(anyhow!("not a GLB"));
    }
    let jl = u32::from_le_bytes(b[12..16].try_into()?) as usize;
    let j: Value = serde_json::from_slice(&b[20..20 + jl])?;
    let bo = 20 + jl;
    let bin = if b.len() >= bo + 8 {
        let bl = u32::from_le_bytes(b[bo..bo + 4].try_into()?) as usize;
        &b[bo + 8..(bo + 8 + bl).min(b.len())]
    } else {
        &b[0..0]
    };
    Ok((j, bin))
}

/// Slot role for the viewer, from the material extras' texture entry.
fn slot_role(t: &Value) -> String {
    let ph = t["param_hash"].as_str().unwrap_or("");
    match ph {
        "c8e8c282" => "base_colour".into(),
        "1e77bf4c" | "84c69350" | "58b6e707" => "normal".into(),
        "c6f46e79" => "packed_rma".into(),
        "0df47048" => "detail_colour".into(),
        "739e3d0d" => "detail_normal_or_mask".into(),
        "4d56d7fe" | "2bb2ede8" => "normal_atlas".into(),
        "de84c011" | "4c759bf1" | "27dbd2be" | "7e1f7f44" | "1a016c7e" => "layer_normal".into(),
        "c075f9b6" => "layer_blend_mask".into(),
        _ => {
            if t["looks_like_normal_map"].as_bool().unwrap_or(false) {
                "normal".into()
            } else {
                match t["role_guess"].as_str().unwrap_or("") {
                    "colour (sRGB)" => "colour".into(),
                    "base_color" => "base_colour".into(),
                    "normal" => "normal".into(),
                    "data (linear)" => "data".into(),
                    _ => "other".into(),
                }
            }
        }
    }
}

fn slot_status(t: &Value) -> (String, u32) {
    let st = t["status"].as_str().unwrap_or("");
    let mip = t["mip_used"].as_u64().unwrap_or(0) as u32;
    if st.starts_with("ok") {
        (
            if mip > 0 {
                "lowmip".into()
            } else {
                "ok".into()
            },
            mip,
        )
    } else if st.contains("BCPack") {
        ("flat".into(), 0)
    } else if st.contains("not in any") {
        // a reference to a texture the engine itself binds while the game
        // runs (the export names its stand-in), not one lost from the install
        if t["texture_fallback"]["source"].as_str().is_some_and(|s| s.starts_with("engine default")) {
            ("engine default (run time)".into(), 0)
        } else {
            ("missing".into(), 0)
        }
    } else {
        ("other".into(), 0)
    }
}

/// Half-size box filter of an RGBA8 image (odd edges clamp).
fn half(pw: u32, ph: u32, p: &[u8]) -> (u32, u32, Vec<u8>) {
    let (nw, nh) = ((pw / 2).max(1) as usize, (ph / 2).max(1) as usize);
    let (pw, ph) = (pw as usize, ph as usize);
    let mut o = vec![0u8; nw * nh * 4];
    for y in 0..nh {
        let (y0, y1) = ((y * 2).min(ph - 1), (y * 2 + 1).min(ph - 1));
        let r0 = &p[y0 * pw * 4..(y0 + 1) * pw * 4];
        let r1 = &p[y1 * pw * 4..(y1 + 1) * pw * 4];
        let orow = &mut o[y * nw * 4..(y + 1) * nw * 4];
        for x in 0..nw {
            let (x0, x1) = ((x * 2).min(pw - 1) * 4, (x * 2 + 1).min(pw - 1) * 4);
            for c in 0..4 {
                orow[x * 4 + c] = ((r0[x0 + c] as u32
                    + r0[x1 + c] as u32
                    + r1[x0 + c] as u32
                    + r1[x1 + c] as u32
                    + 2)
                    >> 2) as u8;
            }
        }
    }
    (nw as u32, nh as u32, o)
}

/// Box-filter mip chain of an RGBA8 image.
/// Tangent frame of the first UV set, which is the one normal maps are
/// sampled with: tangent along +u, and `w` so that `cross(n, t) * w` runs
/// along +v (down the image; the game's normal maps are DirectX style,
/// green = +v). The frame stored in the model is not used for this: it
/// follows the SECOND UV set (rhino_hi: stored tangent and sign agree with
/// UV1 on 100 % of the surface and with UV0 on 49 %; ped jeans: 99.9 %
/// with UV1, 93.5 % with UV0), so on models whose two layouts differ it
/// lit normal maps from arbitrary sides. A vertex no triangle with UV area
/// touches keeps the stored frame.
fn uv0_tangents(v: &mut [Vertex], indices: &[u32]) {
    let mut acc = vec![[0f32; 6]; v.len()];
    for t in indices.chunks_exact(3) {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        if a >= v.len() || b >= v.len() || c >= v.len() {
            continue;
        }
        let e = |p: usize, q: usize| [v[q].pos[0] - v[p].pos[0], v[q].pos[1] - v[p].pos[1], v[q].pos[2] - v[p].pos[2]];
        let d = |p: usize, q: usize| [v[q].uv0[0] - v[p].uv0[0], v[q].uv0[1] - v[p].uv0[1]];
        let (e1, e2, d1, d2) = (e(a, b), e(a, c), d(a, b), d(a, c));
        let det = d1[0] * d2[1] - d2[0] * d1[1];
        if det.abs() < 1e-12 || !det.is_finite() {
            continue;
        }
        // dP/du and dP/dv, scaled by the triangle's area (det cancels to its sign)
        let s = det.signum();
        for i in [a, b, c] {
            for k in 0..3 {
                acc[i][k] += s * (e1[k] * d2[1] - e2[k] * d1[1]);
                acc[i][3 + k] += s * (e2[k] * d1[0] - e1[k] * d2[0]);
            }
        }
    }
    for (x, s) in v.iter_mut().zip(acc) {
        let n = x.nrm;
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (t, b) = ([s[0], s[1], s[2]], [s[3], s[4], s[5]]);
        let k = dot(n, t);
        let t = [t[0] - n[0] * k, t[1] - n[1] * k, t[2] - n[2] * k];
        let l = dot(t, t).sqrt();
        if l < 1e-12 || !l.is_finite() {
            continue;
        }
        let t = [t[0] / l, t[1] / l, t[2] / l];
        let cr = [n[1] * t[2] - n[2] * t[1], n[2] * t[0] - n[0] * t[2], n[0] * t[1] - n[1] * t[0]];
        x.tan = [t[0], t[1], t[2], if dot(cr, b) < 0.0 { -1.0 } else { 1.0 }];
    }
}

pub fn mip_chain(w: u32, h: u32, px: Vec<u8>) -> Vec<(u32, u32, Vec<u8>)> {
    let mut v = vec![(w, h, px)];
    loop {
        let (pw, ph, p) = v.last().unwrap();
        if *pw == 1 && *ph == 1 {
            break;
        }
        let n = half(*pw, *ph, p);
        v.push(n);
    }
    v
}

/// Size of the reduced texture copies kept for distant models.
pub const SMALL_TEX: u32 = 256;
/// Bytes in `<cache>/lowtex` (set by the 3D map at start, then counted up)
/// and the cap above which no further copies are written.
pub static LOWTEX_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const LOWTEX_CAP: u64 = 4 << 30;
/// Texture loader counters: reduced-copy hits, full decodes, full-decode µs, full-decode megapixels.
/// [4]: µs in the whole image step (reads, reductions, mip chains, cache writes).
pub static TEX_T: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Smaller reduced copies (<= TINY_TEX px) for the first, distant loads of
/// the 3D map, in `<cache>/lowtex128`, with their own byte count and cap.
pub const TINY_TEX: u32 = 128;
pub static LOWTEX128_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const LOWTEX128_CAP: u64 = 2 << 30;

/// Block-compressed 64 px copies (with their mips) for the 3D map's first
/// loads, in `<cache>/bc64`: a few KB each, read straight into GPU format
/// (no PNG decode, no compression on load). Own byte count and cap.
pub const BC_TEX: u32 = 64;
pub static BC64_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const BC64_CAP: u64 = 1 << 30;

/// Native GPU BCn textures streamed directly from `.ttpf` stores (bypassing PNG decode).
pub static TEX_TTPF_BC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Extract the 64-bit `.ttpf` texture hash from a path like `.../ttpf/<16-hex>.png`.
fn ttpf_hash_from_path(p: &Path) -> Option<u64> {
    if p.parent()?.file_name()?.to_str()? != "ttpf" {
        return None;
    }
    let stem = p.file_stem()?.to_str()?;
    if stem.len() != 16 {
        return None;
    }
    u64::from_str_radix(stem, 16).ok()
}

/// Stream native GPU block-compressed mips directly from `.ttpf` stores when
/// `opts.bc` is enabled, skipping PNG decode, RGBA8 mipgen and CPU BC re-compression.
///
/// Accepts BC1/BC3/BC7 for any slot and BC5 for linear normal maps (where both
/// WGSL and Metal 4 reconstruct tangent Z from XY). BC4 falls back to PNG so
/// single-channel masks keep grayscale `(r, r, r, 1)` semantics.
fn try_load_ttpf_bc(
    p: &Path,
    srgb: bool,
    allow_bc5: bool,
    opts: &LoadOpts,
    ttpf: Option<&sixng_core::ttpf::TtpfSet>,
) -> Option<(Vec<(u32, u32, Vec<u8>)>, crate::bc::Bc)> {
    use crate::bc::BcFormat;
    if !opts.bc {
        return None;
    }
    let set = ttpf?;
    let hash = ttpf_hash_from_path(p)?;
    let (store, tx) = set.get(hash)?;
    let (core_fmt, mips) = sixng_core::ttpf::decode_bc_mips(store, tx, opts.max_tex)?;
    let fmt = BcFormat::from_core(core_fmt)?;
    let ok = match fmt {
        BcFormat::Bc1 | BcFormat::Bc3 | BcFormat::Bc7 => true,
        BcFormat::Bc5 => allow_bc5 && !srgb,
        BcFormat::Bc4 => false,
    };
    if !ok {
        return None;
    }
    let mut dims = Vec::with_capacity(mips.len());
    let mut levels = Vec::with_capacity(mips.len());
    for (w, h, blocks) in mips {
        dims.push((w, h, Vec::new()));
        levels.push(blocks);
    }
    Some((dims, crate::bc::Bc { fmt, levels }))
}

/// Read a `bc64` copy: "SXB1", format tag u8 (0=BC1, 1=BC3, 2=BC4, 3=BC5, 4=BC7),
/// level count u8, then per level width u32, height u32, byte length u32 and the blocks.
fn read_bc(sp: &Path) -> Option<(Vec<(u32, u32, Vec<u8>)>, crate::bc::Bc)> {
    let b = std::fs::read(sp).ok()?;
    if b.len() < 6 || &b[..4] != b"SXB1" {
        return None;
    }
    let fmt = crate::bc::BcFormat::from_tag(b[4])?;
    let n = b[5] as usize;
    let (mut o, mut dims, mut levels) = (6usize, Vec::with_capacity(n), Vec::with_capacity(n));
    let u =
        |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    for _ in 0..n {
        let (w, h, len) = (u(o)?, u(o + 4)?, u(o + 8)? as usize);
        o += 12;
        levels.push(b.get(o..o + len)?.to_vec());
        o += len;
        dims.push((w, h, Vec::new()));
    }
    (n > 0).then_some((dims, crate::bc::Bc { fmt, levels }))
}

fn write_bc(sp: &Path, mips: &[(u32, u32, Vec<u8>)], bc: &crate::bc::Bc) {
    let mut out = b"SXB1".to_vec();
    out.push(bc.fmt.tag());
    out.push(bc.levels.len() as u8);
    for (m, l) in mips.iter().zip(&bc.levels) {
        for v in [m.0, m.1, l.len() as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(l);
    }
    let _ = std::fs::create_dir_all(sp.parent().unwrap());
    if sixng_core::atomic::write(sp, &out).is_ok() {
        BC64_BYTES.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Where the reduced copy of a texture lives (`<cache>/<dir>/<hash>.png`).
fn small_path_in(out_root: &Path, dir: &str, p: &Path) -> PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.to_string_lossy().as_bytes() {
        h = (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    out_root.join(dir).join(format!("{h:016x}.png"))
}

/// Halve an RGBA8 image until its longer side is at most `size`.
fn reduce_to(mut img: (u32, u32, Vec<u8>), size: u32) -> (u32, u32, Vec<u8>) {
    while img.0.max(img.1) > size.max(1) {
        img = half(img.0, img.1, &img.2);
    }
    img
}

/// Write a reduced copy (best effort, temp file + rename) and count its bytes.
fn write_small(sp: &Path, img: &(u32, u32, Vec<u8>), counter: &std::sync::atomic::AtomicU64) {
    let _ = std::fs::create_dir_all(sp.parent().unwrap());
    let mut png = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(&mut png);
    if image::ImageEncoder::write_image(enc, &img.2, img.0, img.1, image::ExtendedColorType::Rgba8).is_ok()
        && sixng_core::atomic::write(sp, &png).is_ok()
    {
        counter.fetch_add(png.len() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

fn load_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::open(path).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}

/// Load an exported GLB with its textures. `out_root` is the export root
/// (texture `png` paths in the extras are relative to it).
/// Loader options for the 3D map: cap texture size and skip images that are
/// already on the GPU (by key; they come back with empty `mips`).
#[derive(Default, Clone)]
pub struct LoadOpts {
    pub max_tex: u32,
    pub skip_keys: Option<std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>>,
    pub no_textures: bool,
    /// Read and write reduced copies (<= SMALL_TEX px) under `<cache>/lowtex`
    /// when `max_tex` is at most that size: far faster than decoding the
    /// full-size PNG every time.
    pub small_cache: bool,
    /// Drop (discard) materials whose every decoded texture is a tiny (<= 8 px)
    /// placeholder; used by the 3D map (see `placeholder_only`).
    pub hide_placeholders: bool,
    /// Base colour (and emissive) only: no normal or packed-data maps. The
    /// 3D map's first, distant loads use this; sharper reloads get all maps.
    pub base_only: bool,
    /// Block-compress textures here and, at `BC_TEX` px, read and write the
    /// `bc64` copies.
    pub bc: bool,
}

/// Materials and images loaded from a GLB without reading its binary geometry chunk,
/// used for in-place texture upgrades on resident GPU models.
#[allow(dead_code)]
pub struct ModelTextures {
    pub images: Vec<Image>,
    pub materials: Vec<Material>,
}

/// Read only the JSON chunk of a GLB file without reading the binary geometry chunk.
fn read_glb_json(path: &Path) -> Result<Value> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hdr = [0u8; 20];
    f.read_exact(&mut hdr)
        .with_context(|| format!("read GLB header {}", path.display()))?;
    if &hdr[0..4] != b"glTF" {
        return Err(anyhow!("not a GLB"));
    }
    let jl = u32::from_le_bytes(hdr[12..16].try_into()?) as usize;
    let mut jbuf = vec![0u8; jl];
    f.read_exact(&mut jbuf)
        .with_context(|| format!("read GLB json {}", path.display()))?;
    Ok(serde_json::from_slice(&jbuf)?)
}

fn is_four_layer_shader(hash: &str, name: &str) -> bool {
    matches!(
        hash,
        "88a32075"
            | "388f8fb6"
            | "f8e1f225"
            | "61fad45c"
            | "40497278"
            | "61e09df7"
            | "0ad54cb9"
            | "d5bdc029"
            | "6f968246"
            | "1ae17fd6"
            | "5a71e7e1"
            | "4a579bbf"
            | "b21f1ba5"
            | "27e5c49d"
            | "10098c2c"
            | "360e396b"
            | "76fcff28"
            | "7543cefc"
    ) || name.starts_with("standard_uber_4lyr")
}

fn is_two_layer_world_shader(hash: &str, name: &str, parts: bool) -> bool {
    if parts || name.contains("vehicle") {
        return false;
    }
    matches!(
        hash,
        "b217b263" | "1251cae5" | "cd8ceb5e" | "77d8ab27" | "4f0b809b" | "89c8fe07"
    ) || name.starts_with("standard_2lyr")
        || name.starts_with("prop_2lyr")
}

fn json_f32(v: &Value) -> Option<f32> {
    v.as_f64()
        .map(|x| x as f32)
        .filter(|x| x.is_finite())
}

fn json_f32x4(v: &Value) -> Option<[f32; 4]> {
    let a = v.as_array()?;
    if a.len() < 4 {
        return None;
    }
    Some([json_f32(&a[0])?, json_f32(&a[1])?, json_f32(&a[2])?, json_f32(&a[3])?])
}

fn find_param<'a>(map: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for &k in keys {
        if let Some(v) = map.get(k) {
            return Some(v);
        }
    }
    for (k, v) in map {
        if keys.iter().any(|&want| k.contains(want)) {
            return Some(v);
        }
    }
    None
}

/// Pack 4-layer ground uniforms (`M.tile.w = 4.0`, `M.glass[3].w = 0.0`):
/// - `[0]`: UV0 `[sx, sy, ox, oy]` (`4344d2cc`, default `[128, 128, 0, 0]`)
/// - `[1]`: UV1 `[sx, sy, ox, oy]` (`9ecaaa1e`, default `[1, 1, 0, 0]`)
/// - `[2]`: per-layer UV set `[u0, u1, u2, u3]` (`0` = UV0, `1` = UV1, from `724bed95`)
/// - `[3]`: `[lookup_uv (0/1/2), tint_uv (0/1/2), present_mask_f32, 0.0]`
fn parse_four_layer_params(
    ex: &Value,
    sibling_params: Option<&serde_json::Map<String, Value>>,
    present_mask: u32,
) -> [[f32; 4]; 4] {
    let ml_mat = ex["multilayer"]["params"]["material"].as_object();
    let ml_per = ex["multilayer"]["params"]["per_layer"].as_array();
    let get_mat = |keys: &[&str]| {
        ml_mat
            .and_then(|m| find_param(m, keys))
            .or_else(|| sibling_params.and_then(|m| find_param(m, keys)))
    };
    let uv0 = get_mat(&["4344d2cc", "uv0scalebias"])
        .and_then(json_f32x4)
        .unwrap_or([128.0, 128.0, 0.0, 0.0]);
    let uv1 = get_mat(&["9ecaaa1e", "uv1scalebias"])
        .and_then(json_f32x4)
        .unwrap_or([1.0, 1.0, 0.0, 0.0]);
    let mut uv_set = [0.0f32; 4];
    if let Some(per) = ml_per.filter(|a| a.len() >= 4) {
        for (k, slot) in uv_set.iter_mut().enumerate() {
            if let Some(v) = per[k]
                .as_object()
                .and_then(|m| find_param(m, &["724bed95", "uvset"]))
                .and_then(json_f32)
            {
                *slot = if (v - 1.0).abs() < 0.5 { 0.0 } else { 1.0 };
            }
        }
    } else if let Some(v) = sibling_params
        .and_then(|m| find_param(m, &["724bed95", "uvset"]))
        .and_then(json_f32x4)
    {
        for k in 0..4 {
            uv_set[k] = if (v[k] - 1.0).abs() < 0.5 { 0.0 } else { 1.0 };
        }
    }
    let uv_idx = |keys: &[&str]| -> f32 {
        get_mat(keys)
            .and_then(json_f32)
            .map(|v| (v - 1.0).clamp(0.0, 2.0))
            .unwrap_or(0.0)
    };
    let lookup_uv = uv_idx(&["f354f896", "lookupuvset"]);
    let tint_uv = uv_idx(&["39e5683c", "tinttextureuvset"]);
    [uv0, uv1, uv_set, [lookup_uv, tint_uv, present_mask as f32, 0.0]]
}

/// Pack 2-layer world uniforms (`M.tile.w = 3.0`, `M.glass[3].w = 0.0`):
/// - `[0]`: `[blendsoftness (def 1), blendintensity (def 1), blendoffset (def 0), layer2_alpha (0/1)]`
/// - `[1]`: `mask_weights` (`[r, g, b, a]` from `59eb15c5`, zeros when no control mask)
/// - `[2]`: `[mask_invert (0/1), mask_uv (0=UV0, 1=UV1), dirt_uv (def 2), present_mask_f32]`
/// - `[3]`: `[lyr0_uv (0=UV0, 1=UV1, 2=UV2, def 0), lyr1_uv (0=UV0, 1=UV1, 2=UV2, def 1), 0, 0]`
fn parse_two_layer_params(
    ex: &Value,
    sibling_params: Option<&serde_json::Map<String, Value>>,
    has_control: bool,
    present_mask: u32,
) -> [[f32; 4]; 4] {
    let bp = ex["multilayer"]["blend"]["params"].as_object();
    let get = |keys: &[&str]| {
        bp.and_then(|m| find_param(m, keys))
            .or_else(|| sibling_params.and_then(|m| find_param(m, keys)))
    };
    let softness = get(&["blendsoftness", "cbc6c5b3"])
        .and_then(json_f32)
        .unwrap_or(1.0);
    let intensity = get(&["blendintensity", "ba3b95db"])
        .and_then(json_f32)
        .unwrap_or(1.0);
    let offset = get(&["blendoffset", "29265d05"])
        .and_then(json_f32)
        .unwrap_or(0.0);
    let layer2_alpha = if get(&["layer2_alpha", "d6de9e14"])
        .and_then(json_f32)
        .is_some_and(|x| x != 0.0)
    {
        1.0
    } else {
        0.0
    };
    let mask_weights = if has_control {
        get(&["mask_weights", "controlfilter", "59eb15c5"])
            .and_then(json_f32x4)
            .unwrap_or([1.0, 0.0, 0.0, 0.0])
    } else {
        [0.0; 4]
    };
    let mask_invert = if get(&["mask_invert", "f208e5ee"])
        .and_then(json_f32)
        .is_some_and(|x| x != 0.0)
    {
        1.0
    } else {
        0.0
    };
    let mask_uv = match get(&["mask_uv_pair", "controluvset", "f50070cc"]).and_then(json_f32) {
        Some(v) if (v - 1.0).abs() < 0.5 => 0.0,
        _ => 1.0,
    };
    let layer_uv = |keys: &[&str], default: f32| match get(keys).and_then(json_f32) {
        Some(v) if (v - 1.0).abs() < 0.5 => 0.0,
        Some(v) if (v - 2.0).abs() < 0.5 => 1.0,
        Some(v) if (v - 3.0).abs() < 0.5 => 2.0,
        _ => default,
    };
    let lyr0_uv = layer_uv(&["lyr0uvset", "3f4b6d62"], 0.0);
    let lyr1_uv = layer_uv(&["lyr1uvset", "7346b832"], 1.0);
    [
        [softness, intensity, offset, layer2_alpha],
        mask_weights,
        [mask_invert, mask_uv, 2.0, present_mask as f32],
        [lyr0_uv, lyr1_uv, 0.0, 0.0],
    ]
}

fn load_materials_and_images(
    j: &Value,
    dir: &Path,
    out_root: &Path,
    opts: &LoadOpts,
    ttpf: Option<&sixng_core::ttpf::TtpfSet>,
) -> (Vec<Image>, Vec<Material>) {
    let mut images: Vec<Image> = Vec::new();
    let mut img_by_key: HashMap<String, usize> = HashMap::new();
    let mut cube_by_key: HashMap<String, usize> = HashMap::new();
    let mut add_cubemap_strip =
        |entry: &Value, srgb: bool, images: &mut Vec<Image>| -> Option<usize> {
            if opts.no_textures || opts.base_only {
                return None;
            }
            let max_face = if opts.max_tex > 0 { opts.max_tex.min(256) } else { 256 };
            let slice_paths: Vec<PathBuf> = entry["slices"]
                .as_array()
                .filter(|a| a.len() == 6)
                .and_then(|a| {
                    a.iter()
                        .map(|v| v.as_str().map(|s| out_root.join(s)))
                        .collect::<Option<Vec<_>>>()
                })
                .unwrap_or_default();
            let key = if slice_paths.len() == 6 {
                format!("cube6|{}|{}|{}", slice_paths[0].display(), srgb, max_face)
            } else if let Some(p) = entry["png"].as_str() {
                format!("cube1|{}|{}|{}", out_root.join(p).display(), srgb, max_face)
            } else {
                return None;
            };
            if let Some(&i) = cube_by_key.get(&key) {
                return Some(i);
            }
            let faces: Vec<(u32, u32, Vec<u8>)> = if slice_paths.len() == 6 {
                slice_paths.iter().map(|p| load_png(p)).collect::<Option<Vec<_>>>()?
            } else {
                let p = out_root.join(entry["png"].as_str()?);
                let f0 = load_png(&p)?;
                vec![f0.clone(), f0.clone(), f0.clone(), f0.clone(), f0.clone(), f0]
            };
            let (w, h, px) = stitch_cubemap_strip_rgba(&faces, max_face)?;
            let mips = mip_chain(w, h, px);
            images.push(Image {
                key: key.clone(),
                mips,
                srgb,
                bc: None,
            });
            let idx = images.len() - 1;
            cube_by_key.insert(key, idx);
            Some(idx)
        };
    let mut add_img =
        |p: PathBuf, srgb: bool, allow_bc5: bool, images: &mut Vec<Image>| -> Option<usize> {
            // the size cap is part of the key: a sharper copy is a separate texture
            let key = format!("{}|{}|{}", p.display(), srgb, opts.max_tex);
            if let Some(&i) = img_by_key.get(&key) {
                return Some(i);
            }
            if opts.no_textures {
                return None;
            }
            if opts
                .skip_keys
                .as_ref()
                .is_some_and(|s| s.lock().unwrap().contains(&key))
            {
                images.push(Image {
                    key: key.clone(),
                    mips: Vec::new(),
                    srgb,
                    bc: None,
                });
                img_by_key.insert(key, images.len() - 1);
                return Some(images.len() - 1);
            }
            use std::sync::atomic::Ordering::Relaxed;
            let t_img = std::time::Instant::now();
            let spbc = (opts.bc && opts.small_cache && opts.max_tex == BC_TEX)
                .then(|| small_path_in(out_root, "bc64", &p).with_extension("bc"));
            if let Some((mips, bc)) = spbc.as_ref().and_then(|sp| read_bc(sp)) {
                TEX_T[0].fetch_add(1, Relaxed);
                TEX_T[4].fetch_add(t_img.elapsed().as_micros() as u64, Relaxed);
                images.push(Image {
                    key: key.clone(),
                    mips,
                    srgb,
                    bc: Some(bc),
                });
                img_by_key.insert(key, images.len() - 1);
                return Some(images.len() - 1);
            }
            // Fast path: stream native BC1/BC3/BC5/BC7 mip chains directly from `.ttpf`
            // without decoding PNG to RGBA8 or re-compressing on CPU.
            if let Some((mips, bc)) = try_load_ttpf_bc(&p, srgb, allow_bc5, opts, ttpf) {
                if let Some(sp) = spbc.as_ref() {
                    if BC64_BYTES.load(Relaxed) < BC64_CAP {
                        write_bc(sp, &mips, &bc);
                    }
                }
                TEX_TTPF_BC.fetch_add(1, Relaxed);
                TEX_T[0].fetch_add(1, Relaxed);
                TEX_T[4].fetch_add(t_img.elapsed().as_micros() as u64, Relaxed);
                images.push(Image {
                    key: key.clone(),
                    mips,
                    srgb,
                    bc: Some(bc),
                });
                img_by_key.insert(key, images.len() - 1);
                return Some(images.len() - 1);
            }
            // reduced copies: <= 128 px (lowtex128) for small requests, <= 256 px
            // (lowtex) otherwise; a 256 px copy also feeds the 128 px one
            let small = opts.small_cache && opts.max_tex > 0 && opts.max_tex <= SMALL_TEX;
            let tiny = small && opts.max_tex <= TINY_TEX;
            let sp128 = tiny.then(|| small_path_in(out_root, "lowtex128", &p));
            let sp256 = small.then(|| small_path_in(out_root, "lowtex", &p));
            let mut img = None;
            let mut tier = 0u32; // size cap of the copy read (0 = original file)
            if let Some(v) = sp128.as_ref().and_then(|sp| load_png(sp)) {
                img = Some(v);
                tier = TINY_TEX;
            } else if let Some(v) = sp256.as_ref().and_then(|sp| load_png(sp)) {
                img = Some(v);
                tier = SMALL_TEX;
            }
            let mut cur = match img {
                Some(v) => {
                    TEX_T[0].fetch_add(1, Relaxed);
                    v
                }
                None => {
                    let t = std::time::Instant::now();
                    let v = load_png(&p)?;
                    TEX_T[1].fetch_add(1, Relaxed);
                    TEX_T[2].fetch_add(t.elapsed().as_micros() as u64, Relaxed);
                    TEX_T[3].fetch_add((v.0 as u64 * v.1 as u64) >> 10, Relaxed);
                    v
                }
            };
            let orig = cur.0.max(cur.1);
            if tier == 0 && small && orig > SMALL_TEX {
                cur = reduce_to(cur, SMALL_TEX);
                if LOWTEX_BYTES.load(Relaxed) < LOWTEX_CAP {
                    write_small(sp256.as_ref().unwrap(), &cur, &LOWTEX_BYTES);
                }
            }
            if tier != TINY_TEX && tiny && cur.0.max(cur.1) > TINY_TEX {
                cur = reduce_to(cur, TINY_TEX);
                if LOWTEX128_BYTES.load(Relaxed) < LOWTEX128_CAP {
                    write_small(sp128.as_ref().unwrap(), &cur, &LOWTEX128_BYTES);
                }
            }
            // drop the levels above the size cap before building the chain
            if opts.max_tex > 0 {
                cur = reduce_to(cur, opts.max_tex);
            }
            let mips = mip_chain(cur.0, cur.1, cur.2);
            let mut im = Image {
                key: key.clone(),
                mips,
                srgb,
                bc: None,
            };
            if opts.bc {
                im.compress();
                if let (Some(sp), Some(bc)) = (spbc.as_ref(), im.bc.as_ref()) {
                    if BC64_BYTES.load(Relaxed) < BC64_CAP {
                        write_bc(sp, &im.mips, bc);
                    }
                }
            }
            TEX_T[4].fetch_add(t_img.elapsed().as_micros() as u64, Relaxed);
            images.push(im);
            img_by_key.insert(key, images.len() - 1);
            Some(images.len() - 1)
        };
    // Load a glTF 2.0 `metallicRoughnessTexture` (`G = roughness`, `B = metallic`)
    // and repack its RGBA8 mips into the viewer's `verified_rg_pbr` layout
    // (`R = metallic`, `G = roughness`, `B = 255`).
    let mut gltf_mr_by_key: HashMap<String, usize> = HashMap::new();
    let mut add_gltf_mr_img = |p: PathBuf, images: &mut Vec<Image>| -> Option<usize> {
        let key = format!("{}#gltf_mr|{}", p.display(), opts.max_tex);
        if let Some(&i) = gltf_mr_by_key.get(&key) {
            return Some(i);
        }
        if opts.no_textures {
            return None;
        }
        if opts
            .skip_keys
            .as_ref()
            .is_some_and(|s| s.lock().unwrap().contains(&key))
        {
            images.push(Image {
                key: key.clone(),
                mips: Vec::new(),
                srgb: false,
                bc: None,
            });
            gltf_mr_by_key.insert(key, images.len() - 1);
            return Some(images.len() - 1);
        }
        let mut cur = load_png(&p)?;
        crate::fabric::gltf_mr_to_verified_rg(&mut cur.2);
        if opts.max_tex > 0 {
            cur = reduce_to(cur, opts.max_tex);
        }
        let mips = mip_chain(cur.0, cur.1, cur.2);
        let mut im = Image {
            key: key.clone(),
            mips,
            srgb: false,
            bc: None,
        };
        if opts.bc {
            im.compress();
        }
        images.push(im);
        gltf_mr_by_key.insert(key, images.len() - 1);
        Some(images.len() - 1)
    };
    let uri_of = |tex: &Value| -> Option<PathBuf> {
        let t = tex["index"].as_u64()? as usize;
        let src = j["textures"][t]["source"].as_u64()? as usize;
        let uri = j["images"][src]["uri"].as_str()?;
        Some(dir.join(uri))
    };
    // materials
    let mut materials = Vec::new();
    // Lazily read sibling `model.json` at most once if an older cached GLB has
    // 2-layer / 4-layer materials without an embedded `extras.multilayer` block.
    let mut sibling_json: Option<Option<Value>> = None;
    for (mat_idx, m) in j["materials"].as_array().cloned().unwrap_or_default().into_iter().enumerate() {
        let ex = &m["extras"];
        let class = ex["classification"]["class"]
            .as_str()
            .unwrap_or("opaque")
            .to_string();
        let alpha_mode = m["alphaMode"].as_str().unwrap_or("OPAQUE").to_string();
        let base_factor: [f32; 4] =
            serde_json::from_value(m["pbrMetallicRoughness"]["baseColorFactor"].clone())
                .unwrap_or([1.0; 4]);
        // Tiny (<= 8 px) textures are engine defaults/placeholders (e.g. a 4x4
        // all-zero "packed data" map). Read as data they mean AO 0 (black walls)
        // or a flat-black normal, so the packed and normal slots ignore them.
        let tex_list = ex["textures"].as_array().cloned().unwrap_or_default();
        let tiny_png = |t: &Value| -> Option<String> {
            let (w, h) = (t["width"].as_u64()?, t["height"].as_u64()?);
            (w <= 8 && h <= 8)
                .then(|| {
                    t["png"]
                        .as_str()
                        .map(|s| s.rsplit('/').next().unwrap_or(s).to_string())
                })
                .flatten()
        };
        let is_tiny_entry = |t: &Value| {
            t["width"].as_u64().is_some_and(|w| w <= 8)
                && t["height"].as_u64().is_some_and(|h| h <= 8)
        };
        let tiny: std::collections::HashSet<String> =
            tex_list.iter().filter_map(|t| tiny_png(t)).collect();
        let is_tiny = |p: &Path| {
            p.file_name()
                .map_or(false, |f| tiny.contains(&f.to_string_lossy().to_string()))
        };
        let with_png: Vec<&Value> = tex_list.iter().filter(|t| t["png"].is_string()).collect();
        let placeholder_only =
            !with_png.is_empty() && with_png.iter().all(|t| tiny_png(t).is_some());
        let mut base = uri_of(&m["pbrMetallicRoughness"]["baseColorTexture"])
            .and_then(|p| add_img(p, true, false, &mut images));
        let base_uv = m["pbrMetallicRoughness"]["baseColorTexture"]["texCoord"].as_u64().unwrap_or(0) as u32;
        let mut normal = uri_of(&m["normalTexture"])
            .filter(|p| !opts.base_only && !is_tiny(p))
            .and_then(|p| add_img(p, false, true, &mut images));
        let mut slots = Vec::new();
        let mut packed = None;
        let mut occlusion_only = false;
        let mut verified_rg_pbr = false;
        let parts = ex["classification"]["stand_in"] == "parts";
        let shader_hash_str = ex["shader_name_hash"].as_str().unwrap_or("");
        let shader_name_str = ex["shader_name"].as_str().unwrap_or("");
        let is_ped = ex["ped_tint"].is_object() || shader_name_str.starts_with("ped_");
        let is_weapon = shader_hash_str == "e68a4a98";
        let is_four_layer = is_four_layer_shader(shader_hash_str, shader_name_str);
        let is_two_layer = is_two_layer_world_shader(shader_hash_str, shader_name_str, parts);
        // Helper to resolve a texture slot's path from `png`, or synthesize
        // `textures/ttpf/<hash64>.png` for pre-BCPack exports so `.ttpf` BCn
        // streaming can still decode it directly.
        let entry_path = |t: &Value| -> Option<PathBuf> {
            if is_tiny_entry(t) {
                return None;
            }
            if let Some(p) = t["png"].as_str() {
                return Some(out_root.join(p));
            }
            if opts.bc && ttpf.is_some() {
                if let Some(h) = t["hash64"].as_str().filter(|s| s.len() == 16 && u64::from_str_radix(s, 16).is_ok()) {
                    return Some(out_root.join("textures").join("ttpf").join(format!("{h}.png")));
                }
            }
            None
        };
        // The export names the emissive map when the shader has its own.
        // Emissive shaders sit in any class (a bulb's emissive layer is
        // cutout, a neon tube opaque): those light by the GLB's emissive
        // texture too.
        let lit = lights(&class, &m);
        let mut emissive = if lit {
            uri_of(&m["emissiveTexture"]).and_then(|p| add_img(p, true, false, &mut images))
        } else {
            None
        };
        let pbr = &m["pbrMetallicRoughness"];
        let mr = ex["classification"]["stand_in"].as_str().and_then(|_| {
            Some([pbr["metallicFactor"].as_f64()? as f32, pbr["roughnessFactor"].as_f64()? as f32])
        });
        // Ped skin (`ped_standard_skin*`, `ped_standard_head*`) and eyes
        // (`ped_standard_eye*`, `ped_standard_eye_cap*`): `speculartex.G` is
        // roughness with dielectric `F0 = 0.04 * (1 + fresnel)`. Only skin/head
        // shaders bind skin detail sheets, occlusion, and SSS (`skin_detail`).
        let skin = sixng_core::skinspec::is_skin_shader(shader_hash_str);
        let eye = sixng_core::skinspec::is_eye_or_cap_shader(shader_hash_str);
        let mut skin_spec = None;
        if (skin || eye) && !opts.base_only {
            if let Some(t) = tex_list.iter().find(|t| t["param_hash"] == "c6f46e79" && t["png"].is_string() && tiny_png(t).is_none()) {
                packed = add_img(out_root.join(t["png"].as_str().unwrap()), false, false, &mut images);
                if packed.is_some() {
                    skin_spec = Some(
                        m["extensions"]["KHR_materials_specular"]["specularFactor"]
                            .as_f64()
                            .or_else(|| ex["skin_spec"]["fresnel"].as_f64().map(|f| 1.0 + f))
                            .or_else(|| ex["eye_shader"]["fresnel"].as_f64().map(|f| 1.0 + f))
                            .or_else(|| ex["eye_cap_shader"]["fresnel"].as_f64().map(|f| 1.0 + f))
                            .unwrap_or(1.0) as f32,
                    );
                }
            }
        }
        let skin_detail = (skin && skin_spec.is_some()).then(|| {
            let d = &ex["skin_spec"]["detail"];
            let f2 = |v: &serde_json::Value, z: f32| [v[0].as_f64().map_or(z, |x| x as f32), v[1].as_f64().map_or(z, |x| x as f32)];
            let baked_all = d["baked"].as_bool().unwrap_or(false);
            let baked_normal = baked_all || d["baked_normal"].as_bool().unwrap_or(false);
            let baked_control = baked_all || d["baked_control"].as_bool().unwrap_or(false);
            let both_baked = baked_normal && baked_control;
            let spec2 = (!both_baked)
                .then(|| {
                    tex_list
                        .iter()
                        .find(|t| t["param_hash"] == "739e3d0d" && t["png"].is_string() && tiny_png(t).is_none())
                        .and_then(|t| t["png"].as_str())
                        .and_then(|p| add_img(out_root.join(p), false, false, &mut images))
                })
                .flatten();
            let normal = (!both_baked)
                .then(|| d["normal_sheet"].as_str().and_then(|p| add_img(out_root.join(p), false, true, &mut images)))
                .flatten();
            let control = (!both_baked)
                .then(|| d["control_sheet"].as_str().and_then(|p| add_img(out_root.join(p), false, false, &mut images)))
                .flatten();
            let mut strength = f2(&d["strength"], 0.0);
            if baked_control {
                strength[0] = 0.0;
            }
            if baked_normal {
                strength[1] = 0.0;
            }
            SkinDetail {
                spec2,
                normal,
                control,
                uv_scale: f2(&d["uv_scale"], 1.0),
                strength,
                occlusion: ex["skin_spec"]["occlusion"]["strength"].as_f64().unwrap_or(0.0) as f32,
                translucency: ex["skin_spec"]["translucency"]["png"].is_string().then(|| ex["skin_spec"]["translucency"]["bias"].as_f64().unwrap_or(0.0) as f32),
            }
        });
        let native_rg_slot = sixng_core::material::rg_pbr_spec_slot(shader_hash_str);
        // Keep the zero-decode `.ttpf` BC5 streaming fast-path for verified
        // world/prop materials when `opts.bc` + `.ttpf` are active; otherwise
        // prefer the glTF `pbrMetallicRoughness.metallicRoughnessTexture`
        // (`*_muv_mr.png`, `fabric_*_mr.png`, `weapon_*_mr.png`, repacked
        // `*_mr.png`) before falling back to raw `c6f46e79` `speculartex`.
        let prefer_ttpf_bc_rg = opts.bc
            && ttpf.is_some()
            && native_rg_slot.is_some_and(|slot| {
                tex_list.iter().any(|t| t["param_hash"].as_str() == Some(slot) && !is_tiny_entry(t))
            });
        if !skin && !eye && !parts && !is_four_layer && !prefer_ttpf_bc_rg && packed.is_none() && !opts.base_only {
            if let Some(p) = uri_of(&m["pbrMetallicRoughness"]["metallicRoughnessTexture"])
                .filter(|p| !is_tiny(p))
            {
                packed = add_gltf_mr_img(p, &mut images);
                if packed.is_some() {
                    verified_rg_pbr = true;
                }
            }
        }
        for t in ex["textures"].as_array().cloned().unwrap_or_default() {
            let role = slot_role(&t);
            let (status, mip) = slot_status(&t);
            let png = t["png"].as_str().map(|s| s.to_string());
            let ph = t["param_hash"].as_str().unwrap_or("");
            if role == "packed_rma" && !skin && !eye && packed.is_none() && !opts.base_only && !is_tiny_entry(&t) {
                let verified_world = ph == "c6f46e79"
                    && !parts
                    && !is_four_layer
                    && (native_rg_slot == Some("c6f46e79")
                        || (shader_hash_str.is_empty() && !is_ped && !is_weapon));
                if let Some(p) = entry_path(&t) {
                    // Verified RG metallic/roughness ignores B, so native BC5 is safe.
                    packed = add_img(p, false, verified_world, &mut images);
                    if packed.is_some() && verified_world {
                        verified_rg_pbr = true;
                    }
                }
            }
            // `lyr0materialatex` (`2bb2ede8`):
            // - On vehicle `parts`: B is occlusion (`occlusion_only`, `0x2000`).
            // - On non-vehicle world 2-layer meshes: R = metallic, G = roughness
            //   (B unread, often 0 on BC5) -> verified RG PBR (`0x4`).
            if ph == "2bb2ede8" && packed.is_none() && !opts.base_only && !is_tiny_entry(&t) && !is_four_layer {
                if parts {
                    if status == "ok" && !crate::METAL4_BUILD {
                        if let Some(p) = &png {
                            packed = add_img(out_root.join(p), false, false, &mut images);
                            occlusion_only = packed.is_some();
                        }
                    }
                } else if let Some(p) = entry_path(&t) {
                    packed = add_img(p, false, true, &mut images);
                    if packed.is_some() {
                        verified_rg_pbr = true;
                    }
                }
            }
            // The colour map lights only shaders without an emissive map of
            // their own (`emissive_source`; older exports do not say).
            if class == "emissive"
                && emissive.is_none()
                && !matches!(ex["emissive_source"].as_str(), Some("none" | "emissive_map"))
                && (role == "colour" || role == "base_colour")
            {
                if let Some(p) = &png {
                    emissive = add_img(out_root.join(p), true, false, &mut images);
                }
            }
            slots.push(Slot {
                role,
                param_hash: ph.into(),
                hash: t["hash64"].as_str().unwrap_or("").into(),
                png,
                status,
                mip,
                size: [
                    t["width"].as_u64().unwrap_or(0) as u32,
                    t["height"].as_u64().unwrap_or(0) as u32,
                ],
                format: t["format"].as_str().unwrap_or("").into(),
            });
        }
        // Multi-layer world material slots (`M.tile.w = 3.0` for 2-layer, `4.0` for 4-layer).
        let mut multilayer = None;
        if !opts.base_only && !skin && !parts && emissive.is_none() && (is_four_layer || is_two_layer) {
            let need_sibling = (is_four_layer && ex["multilayer"]["params"].is_null())
                || (is_two_layer
                    && (ex["multilayer"]["blend"]["params"].is_null()
                        || (ex["multilayer"]["blend"]["params"]["lyr0uvset"].is_null()
                            && ex["multilayer"]["blend"]["params"]["3f4b6d62"].is_null())));
            let sib_params = if need_sibling {
                let sj = sibling_json.get_or_insert_with(|| {
                    std::fs::read(dir.join("model.json"))
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok())
                });
                sj.as_ref()
                    .and_then(|v| v["materials"].get(mat_idx))
                    .and_then(|mm| mm["parameters"].as_object())
            } else {
                None
            };
            let mut load_slot = |param_idx: Option<u64>,
                             param_hash: &str,
                             srgb: bool,
                             allow_bc5: bool,
                             images: &mut Vec<Image>|
             -> Option<usize> {
                let entry = tex_list
                    .iter()
                    .find(|t| t["param_hash"].as_str() == Some(param_hash))
                    .or_else(|| {
                        param_idx.and_then(|idx| {
                            tex_list.iter().find(|t| t["param"].as_u64() == Some(idx))
                        })
                    })?;
                let p = entry_path(entry)?;
                add_img(p, srgb, allow_bc5, images)
            };
            if is_four_layer {
                if base.is_none() {
                    base = load_slot(Some(14), "3d10f3b7", true, false, &mut images);
                }
                if normal.is_none() {
                    normal = load_slot(Some(15), "4c759bf1", false, true, &mut images);
                }
                let lookup = load_slot(Some(2), "c075f9b6", false, false, &mut images);
                let l1 = load_slot(Some(12), "ce7b968e", true, false, &mut images);
                let l2 = load_slot(Some(9), "d883aa9e", true, false, &mut images);
                let l3 = load_slot(Some(13), "3fb7964f", true, false, &mut images);
                let tint = load_slot(Some(16), "32b9df09", true, false, &mut images);
                let tint_nrm = load_slot(Some(8), "7e1f7f44", false, true, &mut images);
                let present = (lookup.is_some() as u32)
                    | ((l1.is_some() as u32) << 1)
                    | ((l2.is_some() as u32) << 2)
                    | ((l3.is_some() as u32) << 3)
                    | ((tint.is_some() as u32) << 4)
                    | ((tint_nrm.is_some() as u32) << 5);
                if present != 0 {
                    // 4-layer uses slot 2 for lookup rather than single-layer packed PBR.
                    packed = None;
                    verified_rg_pbr = false;
                    multilayer = Some(MultiLayer::Four {
                        lookup,
                        extra: [l1, l2, l3, tint, tint_nrm],
                        params: parse_four_layer_params(ex, sib_params, present),
                    });
                }
            } else if is_two_layer {
                // Always prefer lyr0diffusetex (`346394ea`) and lyr0normaltex (`84c69350`)
                // for layer 0: older cached GLBs and shaders where lyr1diffusetex (`7d4f12e2`)
                // precedes lyr0diffusetex in the texture list bind lyr1 as glTF baseColorTexture.
                if let Some(l0) = load_slot(None, "346394ea", true, false, &mut images) {
                    base = Some(l0);
                }
                if let Some(l0_nrm) = load_slot(None, "84c69350", false, true, &mut images) {
                    normal = Some(l0_nrm);
                }
                let l1_diff = load_slot(None, "7d4f12e2", true, false, &mut images);
                let l1_nrm = load_slot(None, "58b6e707", false, true, &mut images);
                let l1_mata = load_slot(None, "4d56d7fe", false, true, &mut images);
                let control = load_slot(None, "38ebcdb3", false, false, &mut images);
                let dirt = load_slot(None, "7485dafb", true, false, &mut images);
                let present = (l1_diff.is_some() as u32)
                    | ((l1_nrm.is_some() as u32) << 1)
                    | ((l1_mata.is_some() as u32) << 2)
                    | ((control.is_some() as u32) << 3)
                    | ((dirt.is_some() as u32) << 4);
                if present != 0 {
                    multilayer = Some(MultiLayer::Two {
                        extra: [l1_diff, l1_nrm, l1_mata, control, dirt],
                        params: parse_two_layer_params(ex, sib_params, control.is_some(), present),
                    });
                }
            }
        }
        let gap = if slots.iter().any(|s| s.status == "flat") {
            "flat"
        } else if slots.iter().any(|s| s.status == "lowmip") {
            "lowmip"
        } else {
            "ok"
        };
        let decal = if ex["classification"]["render_bucket"].as_str() == Some("decal") {
            // exports before 2026-11-20 lack the decal block: same rule by class
            Some(
                ex["classification"]["decal"]["order"]
                    .as_u64()
                    .unwrap_or(if class == "terrain_multilayer" { 0 } else { 1 })
                    .min(7) as u8,
            )
        } else {
            None
        };
        let (alpha_mode, base_factor) =
            if opts.hide_placeholders && placeholder_only && class == "opaque" {
                // cutout with alpha 0: discarded by the shader
                (
                    "MASK".to_string(),
                    [base_factor[0], base_factor[1], base_factor[2], 0.0],
                )
            } else {
                (alpha_mode, base_factor)
            };
        let veh_win = is_vehicle_window_shader(shader_hash_str) && alpha_mode == "BLEND";
        let veh_lens = is_vehicle_lens_shader(shader_hash_str) && alpha_mode == "BLEND";
        let optic_lens = is_weapon_optic_shader(shader_hash_str) && alpha_mode == "BLEND";
        // Cached pre-fix exports classified `weapon_muv_alpha` (`348b6795`) as opaque matte white
        // `"alpha"`; upgrade untextured weapon optic lenses to tinted optical glass on load.
        let (class, base_factor) = if shader_hash_str == "348b6795" && base.is_none() {
            ("glass".to_string(), [0.08, 0.09, 0.1, 0.35])
        } else {
            (class, base_factor)
        };
        let veh_glass = if veh_win || veh_lens {
            Some(vehicle_glass_transmission(veh_win, None))
        } else if optic_lens {
            Some(optic_glass_transmission(shader_hash_str))
        } else {
            None
        };
        let emissive_scale = emissive_scale(&m);
        let can_aux = !parts && !veh_win && !skin && multilayer.is_none() && !opts.base_only;
        let is_interior = can_aux
            && (is_interior_parallax_shader(shader_hash_str) || ex["interior_parallax"].is_object());
        let anim_em_mode = if can_aux && !is_interior {
            animated_emissive_mode(shader_hash_str)
        } else {
            0
        };
        let is_pxm = can_aux
            && !is_interior
            && anim_em_mode == 0
            && (is_pxm_shader(shader_hash_str) || ex["parallax"].is_object());
        let wear_mask = if parts && !opts.base_only {
            tex_list.iter().find(|t| t["param_hash"] == "b9f4bdac" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32))
                .and_then(|t| t["png"].as_str())
                .and_then(|p| add_img(out_root.join(p), false, false, &mut images))
        } else if veh_win && !opts.base_only {
            // `standard_vehicle_glass` layer 2 (`1ab4ab97`, rear-window copper defroster grid)
            tex_list.iter().find(|t| t["param_hash"] == "1ab4ab97" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 16))
                .and_then(|t| t["png"].as_str())
                .and_then(|p| add_img(out_root.join(p), true, false, &mut images))
        } else if is_interior {
            // `standard_*interior*`: 6-face room cubemap (`17d3b5c2`) stitched into a 6x1 strip
            tex_list.iter().find(|t| t["param_hash"] == "17d3b5c2" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")))
                .and_then(|t| add_cubemap_strip(t, true, &mut images))
        } else if anim_em_mode == 2 {
            // `standard_emissive_animated_distortion`: linear RG UV-distortion map (`6f5ab90c`)
            tex_list.iter().find(|t| t["param_hash"] == "6f5ab90c" && !is_tiny_entry(t))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, false, false, &mut images))
        } else if anim_em_mode == 3 {
            // `standard_emissive_animated_3lyr`: second animated emissive layer (`e5b043d3`)
            tex_list.iter().find(|t| t["param_hash"] == "e5b043d3" && !is_tiny_entry(t))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, true, false, &mut images))
        } else if is_pxm {
            // `standard_*pxm*`: linear heightmap in `speculartex2.b` (`739e3d0d`)
            tex_list.iter().find(|t| t["param_hash"] == "739e3d0d" && !is_tiny_entry(t))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, false, false, &mut images))
        } else {
            None
        };
        let primer_mask = if parts && !opts.base_only {
            tex_list.iter().find(|t| t["param_hash"] == "640111c6" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32))
                .and_then(|t| t["png"].as_str())
                .and_then(|p| add_img(out_root.join(p), false, false, &mut images))
        } else if veh_win && !opts.base_only {
            // `standard_vehicle_glass` (`fa9cc069`): windshield wiper-arc dirt/mud/splatter map (`f151c063`)
            tex_list.iter().find(|t| t["param_hash"] == "f151c063" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, false, false, &mut images))
        } else if is_interior {
            // `standard_*interior*`: 2D 2x2 mid-plane curtain/blind atlas (`6994ef3f`)
            tex_list.iter().find(|t| t["param_hash"] == "6994ef3f" && !is_tiny_entry(t))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, true, false, &mut images))
        } else if anim_em_mode == 3 {
            // `standard_emissive_animated_3lyr`: third animated emissive layer (`5737dcca`)
            tex_list.iter().find(|t| t["param_hash"] == "5737dcca" && !is_tiny_entry(t))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, true, false, &mut images))
        } else {
            None
        };
        let dust_mask = if parts && !opts.base_only {
            tex_list.iter().find(|t| t["param_hash"] == "fb03ae36" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32))
                .and_then(|t| t["png"].as_str())
                .and_then(|p| add_img(out_root.join(p), false, false, &mut images))
        } else if veh_win && !opts.base_only {
            // `standard_vehicle_glass` (`fa9cc069`): glass micro-scratch & dust haze (`815bad47`),
            // falling back to tiling road grime/splatter (`84d22f74`) on vehicles without `815bad47`
            tex_list.iter().find(|t| t["param_hash"] == "815bad47" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32))
                .or_else(|| tex_list.iter().find(|t| t["param_hash"] == "84d22f74" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32)))
                .and_then(|t| entry_path(t))
                .and_then(|p| add_img(p, false, false, &mut images))
        } else if is_interior {
            // `standard_*interior*`: 6-face lit-room mask cubemap (`633aef4d`) stitched into a 6x1 strip
            tex_list.iter().find(|t| t["param_hash"] == "633aef4d" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")))
                .and_then(|t| add_cubemap_strip(t, true, &mut images))
        } else {
            None
        };
        materials.push(Material {
            name: m["name"].as_str().unwrap_or("").into(),
            class,
            alpha_mode,
            base_factor,
            base,
            base_uv,
            normal,
            packed,
            emissive,
            mr,
            tint_mask: ex["classification"]["tint_mask"] == true,
            // the clothing shaders bind `speculartex2` (739e3d0d), which marks
            // ped clothing, whether or not the texture is in the install
            ped_shade: ex["ped_tint"].is_object() || (base.is_none() && ex["shader_name"].as_str().is_some_and(|s| s.starts_with("ped_")) && tex_list.iter().any(|t| t["param_hash"] == "739e3d0d")),
            detail: None,
            ramp_u: (parts && !opts.base_only)
                .then(|| tex_list.iter().find(|t| t["param_hash"] == "346394ea" && t["status"].as_str().is_some_and(|s| s.starts_with("ok")) && t["width"].as_u64().is_some_and(|w| w >= 32)))
                .flatten()
                .and_then(|t| t["png"].as_str())
                .and_then(|p| add_img(out_root.join(p), false, false, &mut images)),
            ramp: None,
            wear_mask,
            primer_mask,
            dust_mask,
            parts,
            occlusion_only,
            verified_rg_pbr,
            multilayer,
            skin_spec,
            skin_detail,
            emissive_scale,
            lit,
            emissive_tint: emissive_tint(&m),
            slots,
            gap: gap.into(),
            shader_hash: shader_hash_str.into(),
            decal,
            glass: veh_glass,
        });
        if let Some(pbr_ext) = parse_material_pbr_ext(&m) {
            if let Some(mat) = materials.last() {
                register_material_pbr_ext(mat, pbr_ext);
            }
        }
    }
    (images, materials)
}

pub fn load(path: &Path, out_root: &Path) -> Result<Model> {
    load_with(path, out_root, &LoadOpts::default())
}

/// Like `load`, but also returns each mesh's optional `JOINTS_1` / `WEIGHTS_1`
/// influences parallel to `Model::meshes` for exact 8-bone CPU body-shape posing.
pub fn load_with_skin2(path: &Path, out_root: &Path) -> Result<(Model, Vec<ExtraSkin>)> {
    load_inner(path, out_root, &LoadOpts::default(), sixng_core::ttpf::try_global(), true)
}

pub fn load_with(path: &Path, out_root: &Path, opts: &LoadOpts) -> Result<Model> {
    load_with_ttpf(path, out_root, opts, sixng_core::ttpf::try_global())
}

/// Load only the materials and images of an exported GLB (reading only the JSON
/// chunk from disk, skipping binary vertex/index geometry) for in-place texture
/// upgrades on an already-uploaded `GpuModel`.
#[allow(dead_code)]
pub fn load_textures(
    path: &Path,
    out_root: &Path,
    opts: &LoadOpts,
    ttpf: Option<&sixng_core::ttpf::TtpfSet>,
) -> Result<ModelTextures> {
    let j = read_glb_json(path)?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let (images, materials) = load_materials_and_images(&j, dir, out_root, opts, ttpf);
    Ok(ModelTextures { images, materials })
}

pub fn load_with_ttpf(
    path: &Path,
    out_root: &Path,
    opts: &LoadOpts,
    ttpf: Option<&sixng_core::ttpf::TtpfSet>,
) -> Result<Model> {
    load_inner(path, out_root, opts, ttpf, false).map(|(m, _)| m)
}

fn load_inner(
    path: &Path,
    out_root: &Path,
    opts: &LoadOpts,
    ttpf: Option<&sixng_core::ttpf::TtpfSet>,
    capture_skin2: bool,
) -> Result<(Model, Vec<ExtraSkin>)> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let (j, bin) = split_glb(&bytes)?;
    let d = Doc { j, bin };
    let dir = path.parent().unwrap_or(Path::new("."));
    let (images, materials) = load_materials_and_images(&d.j, dir, out_root, opts, ttpf);
    // skeleton
    let mut joints = Vec::new();
    if let Some(skin) = d.j["skins"].get(0) {
        let jn: Vec<usize> = skin["joints"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_u64().map(|v| v as usize))
                    .collect()
            })
            .unwrap_or_default();
        let ibm = skin["inverseBindMatrices"]
            .as_u64()
            .and_then(|a| d.floats(a as usize).ok())
            .map(|x| x.0)
            .unwrap_or_default();
        let mut parent_of: HashMap<usize, usize> = HashMap::new();
        for (i, n) in d.j["nodes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            for c in n["children"].as_array().cloned().unwrap_or_default() {
                if let Some(c) = c.as_u64() {
                    parent_of.insert(c as usize, i);
                }
            }
        }
        let pos_of: HashMap<usize, usize> = jn.iter().enumerate().map(|(k, &n)| (n, k)).collect();
        for (k, &n) in jn.iter().enumerate() {
            let nd = &d.j["nodes"][n];
            // a matrix, or translation / rotation / scale (a GLB with an
            // animation writes its joints that way)
            let local: [f32; 16] = serde_json::from_value(nd["matrix"].clone()).unwrap_or_else(|_| {
                let v3 = |k: &str, d: [f32; 3]| serde_json::from_value::<[f32; 3]>(nd[k].clone()).unwrap_or(d);
                let q: [f32; 4] = serde_json::from_value(nd["rotation"].clone()).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                glam::Mat4::from_scale_rotation_translation(
                    glam::Vec3::from(v3("scale", [1.0; 3])),
                    glam::Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize(),
                    glam::Vec3::from(v3("translation", [0.0; 3])),
                )
                .to_cols_array()
            });
            let mut ib = [0f32; 16];
            if ibm.len() >= (k + 1) * 16 {
                ib.copy_from_slice(&ibm[k * 16..k * 16 + 16]);
            } else {
                ib = [
                    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
                ];
            }
            joints.push(Joint {
                name: nd["name"].as_str().unwrap_or("").into(),
                parent: parent_of.get(&n).and_then(|p| pos_of.get(p).copied()),
                local,
                ibm: ib,
            });
        }
    }
    // meshes
    // materials whose sticker zone is in `_COLOR0` byte 0 (vehicle glass)
    let zone_in_col0: Vec<bool> = d.j["materials"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .map(|m| {
                    let ex = &m["extras"];
                    ex["shader_name"]
                        .as_str()
                        .or(ex["classification"]["shader"].as_str())
                        .is_some_and(sixng_core::vehlivery::zone_in_colour0)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut meshes = Vec::new();
    let mut extra_skins = Vec::new();
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    let mut tris = 0;
    let mut nverts = 0;
    for (mi, mesh) in d.j["meshes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let skinned = d.j["nodes"]
            .as_array()
            .map(|ns| {
                ns.iter()
                    .any(|n| n["mesh"].as_u64() == Some(mi as u64) && n.get("skin").is_some())
            })
            .unwrap_or(false);
        for p in mesh["primitives"].as_array().cloned().unwrap_or_default() {
            if p["mode"].as_u64().unwrap_or(4) != 4 {
                continue;
            }
            let at = &p["attributes"];
            let Some(pa) = at["POSITION"].as_u64() else {
                continue;
            };
            let (pos, _) = d.floats(pa as usize)?;
            let n = pos.len() / 3;
            let mut v = vec![Vertex::default(); n];
            for i in 0..n {
                v[i].pos = [pos[3 * i], pos[3 * i + 1], pos[3 * i + 2]];
                v[i].col = [255; 4];
                v[i].tint = [255; 4];
                v[i].weights = if skinned { [255, 0, 0, 0] } else { [0, 0, 0, 0] };
                for k in 0..3 {
                    lo[k] = lo[k].min(v[i].pos[k]);
                    hi[k] = hi[k].max(v[i].pos[k]);
                }
            }
            if let Some(a) = at["NORMAL"].as_u64() {
                let (x, _) = d.floats(a as usize)?;
                for i in 0..n.min(x.len() / 3) {
                    v[i].nrm = [x[3 * i], x[3 * i + 1], x[3 * i + 2]];
                }
            }
            let has_tangents = at["TANGENT"].as_u64().is_some();
            if let Some(a) = at["TANGENT"].as_u64() {
                let (x, _) = d.floats(a as usize)?;
                for i in 0..n.min(x.len() / 4) {
                    v[i].tan = [x[4 * i], x[4 * i + 1], x[4 * i + 2], x[4 * i + 3]];
                }
            }
            let mut uv_sets = 0;
            for (k, key) in ["TEXCOORD_0", "TEXCOORD_1"].iter().enumerate() {
                if let Some(a) = at[*key].as_u64() {
                    uv_sets += 1;
                    let (x, _) = d.floats(a as usize)?;
                    for i in 0..n.min(x.len() / 2) {
                        if k == 0 {
                            v[i].uv0 = [x[2 * i], x[2 * i + 1]];
                        } else {
                            v[i].uv1 = [x[2 * i], x[2 * i + 1]];
                        }
                    }
                }
            }
            for (k, key) in ["TEXCOORD_2", "TEXCOORD_3"].iter().enumerate() {
                if let Some(a) = at[*key].as_u64() {
                    let (x, _) = d.floats(a as usize)?;
                    for i in 0..n.min(x.len() / 2) {
                        v[i].uv23[2 * k] = crate::atmo::f16_bits(x[2 * i]);
                        v[i].uv23[2 * k + 1] = crate::atmo::f16_bits(x[2 * i + 1]);
                    }
                }
            }
            if at
                .as_object()
                .map(|o| o.keys().any(|k| k == "TEXCOORD_2"))
                .unwrap_or(false)
            {
                uv_sets += at
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter(|k| {
                        k.starts_with("TEXCOORD_") && *k != "TEXCOORD_0" && *k != "TEXCOORD_1"
                    })
                    .count();
            }
            let mut region2 = Vec::new();
            if let Some(a) = at["_COLOR0"].as_u64() {
                let c = d.u8x4(a as usize)?;
                for i in 0..n.min(c.len()) {
                    v[i].col = c[i];
                }
            }
            // vehicle glass and alpha shaders keep their sticker zone in
            // `_COLOR0` byte 0 rather than `_COLOR1` byte 3
            let col0 = p["material"]
                .as_u64()
                .and_then(|m| zone_in_col0.get(m as usize).copied())
                .unwrap_or(false)
                && at["_COLOR0"].as_u64().is_some();
            if col0 {
                for i in 0..n {
                    v[i].zone = [v[i].col[0], 0, 1, 0];
                }
            }
            let veh_win_prim = p["material"]
                .as_u64()
                .and_then(|m| materials.get(m as usize))
                .is_some_and(|m| is_vehicle_window_shader(&m.shader_hash) && m.alpha_mode == "BLEND")
                && at["COLOR_0"].as_u64().is_none();
            if veh_win_prim {
                for i in 0..n {
                    v[i].tint[3] = 0;
                }
            }
            if let Some(a) = at["_COLOR1"].as_u64() {
                let c = d.u8x4(a as usize)?;
                for i in 0..n.min(c.len()) {
                    if !col0 {
                        v[i].zone = [c[i][3], 0, 1, 0];
                    }
                    // Vehicle windows (`standard_vehicle_glass`, `fa9cc069`): `_COLOR1.b`
                    // selects layer 2 (`1ab4ab97`, rear-window defroster) over layer 0
                    // (`c8e8c282`, ceramic frit); carry in `tint.a` so skinned meshes work too.
                    if veh_win_prim {
                        v[i].tint[3] = c[i][2];
                    }
                    // Unskinned meshes never read skin weights; carry full `_COLOR1.rgba`
                    // (2-layer & 4-layer blend weights) without growing Vertex.
                    if !skinned {
                        v[i].weights = c[i];
                    }
                }
            }
            if let Some(a) = at["_REGION"].as_u64() {
                let c = d.u8x4(a as usize)?;
                for i in 0..n.min(c.len()) {
                    v[i].zone[3] = c[i][0];
                }
                if c.iter().any(|r| r[1] != 0) {
                    region2 = c.iter().take(n).map(|r| r[1]).collect();
                    region2.resize(n, 0);
                }
            }
            if let Some(a) = at["COLOR_0"].as_u64() {
                let c = d.u8x4(a as usize)?;
                for i in 0..n.min(c.len()) {
                    v[i].tint = c[i];
                }
            }
            if let (true, Some(a), Some(w)) =
                (skinned, at["JOINTS_0"].as_u64(), at["WEIGHTS_0"].as_u64())
            {
                let js = d.joints4(a as usize)?;
                let ws = d.weights4(w as usize)?;
                for i in 0..n.min(js.len()).min(ws.len()) {
                    v[i].joints = js[i];
                    v[i].weights = ws[i];
                }
            }
            let extra_skin = if capture_skin2 && skinned && !joints.is_empty() {
                if let (Some(a), Some(w)) = (at["JOINTS_1"].as_u64(), at["WEIGHTS_1"].as_u64()) {
                    let mut js = d.joints4(a as usize)?;
                    let mut ws = d.weights4(w as usize)?;
                    if js.len() >= n && ws.len() >= n && ws.iter().take(n).any(|x| *x != [0; 4]) {
                        js.truncate(n);
                        ws.truncate(n);
                        ExtraSkin { joints1: js, weights1: ws }
                    } else {
                        ExtraSkin::default()
                    }
                } else {
                    ExtraSkin::default()
                }
            } else {
                ExtraSkin::default()
            };
            let indices = match p["indices"].as_u64() {
                Some(a) => d.u32s(a as usize)?,
                None => (0..n as u32).collect(),
            };
            let indices: Vec<u32> = indices.into_iter().filter(|&i| (i as usize) < n).collect();
            if at["NORMAL"].as_u64().is_none() {
                // Some meshes (e.g. SLOD ground tiles) ship without normals:
                // derive area-weighted smooth normals from the faces.
                let mut acc = vec![[0f32; 3]; n];
                for t in indices.chunks_exact(3) {
                    let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
                    let (pa, pb, pc) = (v[a].pos, v[b].pos, v[c].pos);
                    let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                    let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                    let fnrm = [
                        e1[1] * e2[2] - e1[2] * e2[1],
                        e1[2] * e2[0] - e1[0] * e2[2],
                        e1[0] * e2[1] - e1[1] * e2[0],
                    ];
                    for i in [a, b, c] {
                        for k in 0..3 {
                            acc[i][k] += fnrm[k];
                        }
                    }
                }
                for (x, s) in v.iter_mut().zip(acc) {
                    let l = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
                    x.nrm = if l > 0.0 {
                        [s[0] / l, s[1] / l, s[2] / l]
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                }
            }
            // Also for meshes with no tangent stream: ped heads have none, yet the game's head
            // programs build a tangent frame and apply the face's normal map with it. Without
            // one the face was lit by its smooth vertex normals alone.
            if uv_sets >= 1 {
                uv0_tangents(&mut v, &indices);
            }
            tris += indices.len() / 3;
            nverts += n;
            let mut c = [0f32; 3];
            for x in &v {
                for k in 0..3 {
                    c[k] += x.pos[k] / n.max(1) as f32;
                }
            }
            let names: Vec<String> = mesh["extras"]["targetNames"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
            let mut morphs = Vec::new();
            for (k, t) in p["targets"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                let Some(a) = t["POSITION"].as_u64() else { continue };
                let d3 = d.vec3_maybe_sparse(a as usize)?;
                if d3.len() != n {
                    continue;
                }
                let name = names.get(k).cloned().unwrap_or_else(|| format!("target {k}"));
                morphs.push((name, d3));
            }
            meshes.push(Mesh { strand_lod: None, region2, morphs,
                name: mesh["name"].as_str().unwrap_or("").into(),
                verts: v,
                indices,
                material: p["material"].as_u64().map(|m| m as usize),
                skinned: skinned && !joints.is_empty(),
                has_tangents,
                uv_sets,
                centre: c,
            });
            extra_skins.push(extra_skin);
        }
    }
    // Sticker zones are a matter of the body, glass and vehicle-alpha
    // surfaces (`389206d1` reads `_COLOR0` byte 0 above, with 63 = no sticker
    // on lamp lenses). General decal meshes carry `_COLOR1` for other uses and
    // take no stickers.
    for me in meshes.iter_mut() {
        if me.material.and_then(|k| materials.get(k)).is_some_and(|m| m.decal.is_some()) {
            me.verts.iter_mut().for_each(|v| v.zone = [0; 4]);
        }
    }
    if meshes.is_empty() {
        lo = [-1.0; 3];
        hi = [1.0; 3];
    }
    Ok((
        Model {
            path: path.to_path_buf(),
            meshes,
            materials,
            joints,
            images,
            bbox: [lo, hi],
            triangles: tris,
            vertices: nverts,
            extras: d.j["scenes"][0]["extras"].clone(),
        },
        extra_skins,
    ))
}

/// Append another model's meshes, materials and images (for animals and
/// characters assembled from parts). The appended meshes are drawn in their
/// bind pose (not skinned to this model's joints).
/// Texture coordinate sets 0, 2 and 3 and the triangle indices of every
/// mesh primitive of a GLB, in file order (a set the primitive does not
/// have is empty). The viewer's vertices keep sets 0 and 1 only.
pub fn uv_sets(path: &Path) -> Result<Vec<([Vec<[f32; 2]>; 3], Vec<u32>)>> {
    let b = std::fs::read(path)?;
    let (j, bin) = split_glb(&b)?;
    let d = Doc { j, bin };
    let mut out = Vec::new();
    for m in d.j["meshes"].as_array().into_iter().flatten() {
        for p in m["primitives"].as_array().into_iter().flatten() {
            let set = |k: &str| -> Vec<[f32; 2]> { p["attributes"][k].as_u64().and_then(|a| d.floats(a as usize).ok()).filter(|x| x.1 == 2).map(|x| x.0.chunks_exact(2).map(|c| [c[0], c[1]]).collect()).unwrap_or_default() };
            let idx = p["indices"].as_u64().and_then(|a| d.u32s(a as usize).ok()).unwrap_or_default();
            out.push(([set("TEXCOORD_0"), set("TEXCOORD_2"), set("TEXCOORD_3")], idx));
        }
    }
    Ok(out)
}

pub fn merge(into: &mut Model, other: Model) {
    let empty = into.meshes.is_empty();
    let img0 = into.images.len();
    let mat0 = into.materials.len();
    into.images.extend(other.images);
    for mut m in other.materials {
        for x in [&mut m.base, &mut m.normal, &mut m.packed, &mut m.emissive] {
            if let Some(i) = x {
                *i += img0;
            }
        }
        if let Some(d) = &mut m.detail {
            d.image += img0;
        }
        for x in [&mut m.ramp_u, &mut m.ramp, &mut m.wear_mask, &mut m.primer_mask, &mut m.dust_mask] {
            if let Some(i) = x {
                *i += img0;
            }
        }
        // ped skin's engine detail: speculartex2 and the two tile sheets
        if let Some(d) = &mut m.skin_detail {
            for x in [&mut d.spec2, &mut d.normal, &mut d.control] {
                if let Some(i) = x {
                    *i += img0;
                }
            }
        }
        if let Some(ml) = &mut m.multilayer {
            match ml {
                MultiLayer::Two { extra, .. } => {
                    for x in extra.iter_mut().flatten() {
                        *x += img0;
                    }
                }
                MultiLayer::Four { lookup, extra, .. } => {
                    if let Some(i) = lookup {
                        *i += img0;
                    }
                    for x in extra.iter_mut().flatten() {
                        *x += img0;
                    }
                }
            }
        }
        into.materials.push(m);
    }
    for mut me in other.meshes {
        me.material = me.material.map(|i| i + mat0);
        me.skinned = false;
        into.meshes.push(me);
    }
    if empty {
        into.bbox = other.bbox;
    } else {
        for k in 0..3 {
            into.bbox[0][k] = into.bbox[0][k].min(other.bbox[0][k]);
            into.bbox[1][k] = into.bbox[1][k].max(other.bbox[1][k]);
        }
    }
    into.triangles += other.triangles;
    into.vertices += other.vertices;
}

/// One animated joint property of a GLB animation: path 0 = translation,
/// 1 = rotation (x, y, z, w), 2 = scale; linear keys.
pub struct AnimChannel {
    pub joint: usize,
    pub path: u8,
    pub times: Vec<f32>,
    pub values: Vec<[f32; 4]>,
}

/// Animated morph-target weights (`target.path = "weights"`): `weights` is
/// flat row-major (`times.len() * target_names.len()`).
pub struct MorphAnim {
    pub times: Vec<f32>,
    pub target_names: Vec<String>,
    pub weights: Vec<f32>,
}

impl MorphAnim {
    /// Linearly interpolate morph weights at time `t` (clamped to key range),
    /// returning `(target_name, weight)` pairs for non-zero weights (or all).
    pub fn sample(&self, t: f32, out: &mut Vec<(String, f32)>) {
        out.clear();
        let m = self.target_names.len();
        let n = self.times.len();
        if m == 0 || n == 0 || self.weights.len() < n * m {
            return;
        }
        let i = self.times.partition_point(|&x| x <= t);
        if i == 0 {
            let row = &self.weights[..m];
            for (name, &w) in self.target_names.iter().zip(row) {
                if w.abs() > 1e-4 {
                    out.push((name.clone(), w));
                }
            }
        } else if i >= n {
            let row = &self.weights[(n - 1) * m..n * m];
            for (name, &w) in self.target_names.iter().zip(row) {
                if w.abs() > 1e-4 {
                    out.push((name.clone(), w));
                }
            }
        } else {
            let f = ((t - self.times[i - 1]) / (self.times[i] - self.times[i - 1]).max(1e-9)).clamp(0.0, 1.0);
            let a = &self.weights[(i - 1) * m..i * m];
            let b = &self.weights[i * m..(i + 1) * m];
            for ((name, &va), &vb) in self.target_names.iter().zip(a).zip(b) {
                let w = va + (vb - va) * f;
                if w.abs() > 1e-4 {
                    out.push((name.clone(), w));
                }
            }
        }
    }
}

pub struct Anim {
    pub name: String,
    pub duration: f32,
    pub channels: Vec<AnimChannel>,
    pub morphs: Vec<MorphAnim>,
}

impl AnimChannel {
    /// Value at time `t` (clamped to the keys; rotations take the shorter arc).
    pub fn sample(&self, t: f32) -> [f32; 4] {
        let n = self.times.len().min(self.values.len());
        if n == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let i = self.times[..n].partition_point(|&x| x <= t);
        if i == 0 {
            return self.values[0];
        }
        if i >= n {
            return self.values[n - 1];
        }
        let (a, b) = (self.values[i - 1], self.values[i]);
        let f = ((t - self.times[i - 1]) / (self.times[i] - self.times[i - 1]).max(1e-9)).clamp(0.0, 1.0);
        if self.path == 1 {
            let s = if a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3] < 0.0 { -1.0 } else { 1.0 };
            let q = [0, 1, 2, 3].map(|k| a[k] + (s * b[k] - a[k]) * f);
            let l = q.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
            q.map(|x| x / l)
        } else {
            [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * f)
        }
    }
}

/// The animations of a GLB whose channels drive joints of its first skin
/// (the roof clip of a convertible). Joint indices are skin joint indices,
/// as in `Model::joints`.
pub fn load_anims(path: &Path) -> Result<Vec<Anim>> {
    let data = std::fs::read(path)?;
    if data.len() < 20 || &data[0..4] != b"glTF" {
        return Err(anyhow!("not a GLB"));
    }
    let jl = u32::from_le_bytes(data[12..16].try_into()?) as usize;
    let j: Value = serde_json::from_slice(&data[20..20 + jl])?;
    let bin = data.get(20 + jl + 8..).unwrap_or(&[]);
    let d = Doc { j, bin };
    let skin: Vec<u64> = d.j["skins"][0]["joints"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    let mut out = Vec::new();
    for an in d.j["animations"].as_array().cloned().unwrap_or_default() {
        let mut channels = Vec::new();
        let mut morphs = Vec::new();
        for ch in an["channels"].as_array().cloned().unwrap_or_default() {
            let path_str = ch["target"]["path"].as_str();
            let s = &an["samplers"][ch["sampler"].as_u64().unwrap_or(0) as usize];
            let (Some(i), Some(o)) = (s["input"].as_u64(), s["output"].as_u64()) else { continue };
            if path_str == Some("weights") {
                let Some(node) = ch["target"]["node"].as_u64().map(|x| x as usize) else { continue };
                let Some(mesh_idx) = d.j["nodes"][node]["mesh"].as_u64().map(|x| x as usize) else { continue };
                let names: Vec<String> = d.j["meshes"][mesh_idx]["extras"]["targetNames"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                if names.is_empty() {
                    continue;
                }
                let (times, _) = d.floats(i as usize)?;
                let (weights, _) = d.floats(o as usize)?;
                if weights.len() == times.len() * names.len() {
                    morphs.push(MorphAnim { times, target_names: names, weights });
                }
                continue;
            }
            let Some(joint) = ch["target"]["node"].as_u64().and_then(|n| skin.iter().position(|&x| x == n)) else { continue };
            let path = match path_str {
                Some("translation") => 0,
                Some("rotation") => 1,
                Some("scale") => 2,
                _ => continue,
            };
            let (times, _) = d.floats(i as usize)?;
            let (vals, comps) = d.floats(o as usize)?;
            let values = vals.chunks_exact(comps.max(1)).map(|c| [c[0], c.get(1).copied().unwrap_or(0.0), c.get(2).copied().unwrap_or(0.0), c.get(3).copied().unwrap_or(0.0)]).collect();
            channels.push(AnimChannel { joint, path, times, values });
        }
        let duration = channels
            .iter()
            .filter_map(|c| c.times.last().copied())
            .chain(morphs.iter().filter_map(|m| m.times.last().copied()))
            .fold(0.0f32, f32::max);
        out.push(Anim { name: an["name"].as_str().unwrap_or("").to_string(), duration, channels, morphs });
    }
    Ok(out)
}

/// The glTF emissive strength of a material: `emissiveFactor` (its
/// brightest channel) x `KHR_materials_emissive_strength`. 1 when the
/// material does not say.
pub fn gltf_emissive_strength(m: &Value) -> f32 {
    let f = m["emissiveFactor"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).fold(0.0f64, f64::max)).unwrap_or(1.0);
    let x = m["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"].as_f64().unwrap_or(1.0);
    (f * x) as f32
}

/// The colour of a material's light: its `emissiveFactor` divided by the
/// brightest channel (the brightness is in `emissive_scale`); white when
/// there is no factor or it is black.
pub fn emissive_tint(m: &Value) -> [f32; 3] {
    let f: Vec<f32> = m["emissiveFactor"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect()).unwrap_or_default();
    match f.as_slice() {
        [r, g, b, ..] if r.max(*g).max(*b) > 1e-4 => {
            let k = r.max(*g).max(*b);
            [r / k, g / k, b / k]
        }
        _ => [1.0; 3],
    }
}

/// Whether a material lights: class `emissive`, or any class with an
/// emissive texture in the GLB (the export sets one only on materials whose
/// shader lights).
pub fn lights(class: &str, m: &Value) -> bool {
    class == "emissive" || m["emissiveTexture"]["index"].is_u64()
}

/// The viewer's scale for an emissive material, from its glTF strength
/// (1.0 = 100 nits, from the game's `emissivemultiplier`). The game's
/// range (a glass railing at 0.05, a bulb at 6, an LED sign at 32) is far
/// wider than the viewer's fixed exposure shows: a linear scale makes the
/// dim ones black and the bright ones a flat white. The square root, kept
/// between 0.25 and 3, keeps them in order while dim lights stay visible
/// and bright signs keep their colours.
pub fn emissive_scale(m: &Value) -> f32 {
    gltf_emissive_strength(m).max(0.0).sqrt().clamp(0.25, 3.0)
}

#[cfg(test)]
mod bench {
    use super::*;
    /// Per-texture cost of a first (64 px) load: 128 px PNG copy vs `bc64`.
    /// `SIXNG_WORK=<work> cargo test --release bench_first_tex -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_first_tex() {
        let Some(work) = std::env::var_os("SIXNG_WORK") else {
            return;
        };
        let root = Path::new(&work).join(crate::GUI_CACHE);
        let take = |d: &str| -> Vec<PathBuf> {
            std::fs::read_dir(root.join(d))
                .map(|r| r.filter_map(|e| Some(e.ok()?.path())).take(2000).collect())
                .unwrap_or_default()
        };
        let t = std::time::Instant::now();
        let pngs = take("lowtex128");
        let mut n = 0;
        for p in &pngs {
            if let Some(v) = load_png(p) {
                let v = reduce_to(v, BC_TEX);
                let mut im = Image {
                    key: String::new(),
                    mips: mip_chain(v.0, v.1, v.2),
                    srgb: true,
                    bc: None,
                };
                im.compress();
                n += 1;
            }
        }
        let a = t.elapsed().as_secs_f64() * 1000.0 / n.max(1) as f64;
        let t = std::time::Instant::now();
        let bcs = take("bc64");
        let m = bcs.iter().filter(|p| read_bc(p).is_some()).count();
        let b = t.elapsed().as_secs_f64() * 1000.0 / m.max(1) as f64;
        println!("png128 -> 64 px BC: {a:.3} ms per texture ({n}); bc64 read: {b:.3} ms per texture ({m})");
    }
}

#[cfg(test)]
mod tangent_tests {
    use super::*;

    fn quad(uv: [[f32; 2]; 4]) -> Vec<Vertex> {
        // a wall facing +z: x right, y up
        let pos = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
        (0..4).map(|i| Vertex { pos: pos[i], nrm: [0.0, 0.0, 1.0], tan: [0.0, 1.0, 0.0, 1.0], uv0: uv[i], uv1: [0.0; 2], col: [255; 4], joints: [0; 4], weights: [0; 4], tint: [255; 4], zone: [0; 4], uv23: [0; 4] }).collect()
    }

    /// cross(n, t) * w, the bitangent the shaders build.
    fn bitangent(v: &Vertex) -> [f32; 3] {
        let (n, t) = (v.nrm, v.tan);
        [(n[1] * t[2] - n[2] * t[1]) * t[3], (n[2] * t[0] - n[0] * t[2]) * t[3], (n[0] * t[1] - n[1] * t[0]) * t[3]]
    }

    #[test]
    fn frame_follows_uv0_also_when_mirrored() {
        let idx = [0, 1, 2, 0, 2, 3];
        // image upright on the wall: u right, v down
        let mut v = quad([[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        uv0_tangents(&mut v, &idx);
        assert!(v[0].tan[0] > 0.99, "tangent along +u = +x");
        assert!(bitangent(&v[0])[1] < -0.99, "bitangent along +v = down");
        // the same image mirrored left to right: u runs to -x, v still down
        let mut m = quad([[1.0, 1.0], [0.0, 1.0], [0.0, 0.0], [1.0, 0.0]]);
        uv0_tangents(&mut m, &idx);
        assert!(m[0].tan[0] < -0.99);
        assert!(bitangent(&m[0])[1] < -0.99);
        assert!(v[0].tan[3] != m[0].tan[3], "mirroring flips the sign");
    }
}

#[cfg(test)]
mod emissive_tests {
    use super::*;

    #[test]
    fn emissive_scale_follows_the_gltf_strength() {
        let m = |f: f64, x: Option<f64>| {
            let mut m = serde_json::json!({"emissiveFactor": [f, f, f]});
            if let Some(x) = x {
                m["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"] = serde_json::json!(x);
            }
            m
        };
        // no strength said: as before
        assert_eq!(emissive_scale(&serde_json::json!({})), 1.0);
        assert_eq!(emissive_scale(&m(1.0, None)), 1.0);
        // glass railings (0.05): kept visible
        assert_eq!(emissive_scale(&m(0.05, None)), 0.25);
        // a bulb (6.28) is brighter than the default, an LED sign (32) brighter still, up to 3
        let bulb = emissive_scale(&m(1.0, Some(6.28)));
        assert!((bulb - 6.28f32.sqrt()).abs() < 1e-5);
        assert_eq!(emissive_scale(&m(1.0, Some(32.3))), 3.0);
        assert!((gltf_emissive_strength(&m(1.0, Some(32.3))) - 32.3).abs() < 1e-4);
    }

    #[test]
    fn emissive_tint_is_the_factor_colour() {
        assert_eq!(emissive_tint(&serde_json::json!({})), [1.0; 3]);
        assert_eq!(emissive_tint(&serde_json::json!({"emissiveFactor": [0.0, 0.0, 0.0]})), [1.0; 3]);
        // a dim blue railing glow and a light blue neon tube
        let t = emissive_tint(&serde_json::json!({"emissiveFactor": [0.008, 0.0105, 0.05]}));
        assert!(t.iter().zip([0.16, 0.21, 1.0]).all(|(a, b)| (a - b).abs() < 1e-5), "{t:?}");
        assert_eq!(emissive_tint(&serde_json::json!({"emissiveFactor": [0.42, 0.85, 1.0]})), [0.42, 0.85, 1.0]);
    }

    #[test]
    fn emissive_shaders_of_any_class_light() {
        let with_map = serde_json::json!({"emissiveFactor": [1.0, 1.0, 1.0], "emissiveTexture": {"index": 2}});
        let plain = serde_json::json!({"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}});
        // a bulb's emissive layer is cutout, a neon tube opaque: lit by their map
        assert!(lights("cutout", &with_map));
        assert!(lights("opaque", &with_map));
        // the emissive class lights by its colour map without one
        assert!(lights("emissive", &plain));
        assert!(!lights("cutout", &plain));
        assert!(!lights("alpha", &serde_json::json!({"emissiveTexture": "base"})));
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn img() -> Image {
        Image { key: String::new(), mips: vec![(1, 1, vec![0; 4])], srgb: false, bc: None }
    }

    fn model(images: usize, mat: Material) -> Model {
        Model {
            path: Default::default(),
            meshes: vec![],
            materials: vec![mat],
            joints: vec![],
            images: (0..images).map(|_| img()).collect(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: Value::Null,
        }
    }

    fn mat() -> Material {
        Material {
            name: String::new(),
            class: "opaque".into(),
            alpha_mode: "OPAQUE".into(),
            base_factor: [1.0; 4],
            base: Some(0),
            normal: None,
            packed: Some(1),
            emissive: None,
            mr: None,
            tint_mask: false,
            ped_shade: false,
            detail: None,
            ramp_u: None,
            wear_mask: Some(2),
            primer_mask: Some(3),
            dust_mask: Some(4),
            base_uv: 0,
            ramp: None,
            parts: false,
            occlusion_only: false,
            verified_rg_pbr: false,
            multilayer: Some(MultiLayer::Four {
                lookup: Some(1),
                extra: [Some(2), Some(3), Some(4), Some(5), Some(6)],
                params: [[0.0; 4]; 4],
            }),
            skin_spec: Some(1.0),
            skin_detail: Some(SkinDetail { spec2: Some(5), normal: Some(6), control: Some(7), uv_scale: [36.0; 2], strength: [0.5; 2], occlusion: 0.0, translucency: None }),
            emissive_scale: 1.0,
            lit: false,
            emissive_tint: [1.0; 3],
            slots: vec![],
            gap: "ok".into(),
            shader_hash: String::new(),
            decal: None,
            glass: None,
        }
    }

    /// A merged part keeps its own images: the skin detail maps and the
    /// vehicle masks move with the other indices.
    #[test]
    fn merge_shifts_every_image_index() {
        let mut a = model(3, mat());
        merge(&mut a, model(8, mat()));
        let m = &a.materials[1];
        assert_eq!((m.base, m.packed), (Some(3), Some(4)));
        assert_eq!((m.wear_mask, m.primer_mask, m.dust_mask), (Some(5), Some(6), Some(7)));
        let d = m.skin_detail.unwrap();
        assert_eq!((d.spec2, d.normal, d.control), (Some(8), Some(9), Some(10)));
        assert_eq!(
            m.multilayer,
            Some(MultiLayer::Four {
                lookup: Some(4),
                extra: [Some(5), Some(6), Some(7), Some(8), Some(9)],
                params: [[0.0; 4]; 4],
            })
        );
        assert_eq!(a.images.len(), 11);
    }

    #[test]
    fn vehicle_glass_transmission_models_windows_tints_and_lenses() {
        let stock = vehicle_glass_transmission(true, Some([255, 255, 255, 46]));
        let limo = vehicle_glass_transmission(true, Some([0, 0, 0, 199]));
        let black = vehicle_glass_transmission(true, Some([0, 0, 0, 255]));
        // Darker retail tints must strictly increase Beer-Lambert absorption.
        assert!(stock.absorption[0] < limo.absorption[0]);
        assert!(limo.absorption[0] < black.absorption[0]);
        // Stock head-on transmittance (~0.75-0.85) vs limo (~0.22) vs pure black (~0.02).
        let t_stock = (-stock.absorption[1] * stock.thickness).exp();
        let t_limo = (-limo.absorption[1] * limo.thickness).exp();
        let t_black = (-black.absorption[1] * black.thickness).exp();
        assert!((0.70..0.90).contains(&t_stock), "t_stock={t_stock}");
        assert!((0.15..0.30).contains(&t_limo), "t_limo={t_limo}");
        assert!(t_black < 0.05, "t_black={t_black}");
        // Polycarbonate lens transmits clear light strongly and uses albedo-weighted absorption.
        let lens = vehicle_glass_transmission(false, None);
        assert!(lens.absorption_albedo > 0.9);
        assert!(lens.thickness < stock.thickness);
        assert!(is_vehicle_window_shader("fa9cc069"));
        assert!(is_vehicle_lens_shader("389206d1"));
        assert!(is_vehicle_plate_shader("0b11a70e"));
        // Weapon optics: etched sniper reticle (706a491e) & AR optical lenses (348b6795, 9a1c2a40)
        assert!(is_weapon_optic_shader("348b6795"));
        assert!(is_weapon_optic_shader("706a491e"));
        assert!(is_weapon_optic_shader("9a1c2a40"));
        let ret = optic_glass_transmission("706a491e");
        let ar = optic_glass_transmission("348b6795");
        assert!(ret.opaque_from < ar.opaque_from);
        let t_ar = (-ar.absorption[1] * ar.thickness).exp();
        assert!(t_ar > 0.90, "optic AR lens should stay highly transparent: {t_ar}");
    }
}

#[cfg(test)]
mod slot_status_tests {
    use super::*;

    #[test]
    fn an_engine_default_slot_is_not_missing() {
        let engine = serde_json::json!({"status": "not in any ttpf store", "texture_fallback": {"source": "engine default texture (white; vehicle paint slot)"}});
        assert_eq!(slot_status(&engine).0, "engine default (run time)");
        let lost = serde_json::json!({"status": "not in any ttpf store", "texture_fallback": {"source": "typical value of this slot (median over decoded textures in it)"}});
        assert_eq!(slot_status(&lost).0, "missing");
        assert_eq!(slot_status(&serde_json::json!({"status": "not in any ttpf store"})).0, "missing");
    }

    #[test]
    fn morph_anim_samples_and_loads_from_glb() {
        let ma = MorphAnim {
            times: vec![0.0, 1.0],
            target_names: vec!["face_000".into(), "face_001".into()],
            weights: vec![0.0, 0.2, 0.8, 0.6],
        };
        let mut out = Vec::new();
        ma.sample(0.5, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0, "face_000");
        assert!((out[0].1 - 0.4).abs() < 1e-5);
        assert_eq!(out[1].0, "face_001");
        assert!((out[1].1 - 0.4).abs() < 1e-5);

        let prim = sixng_core::gltf::TriPrim {
            name: "head".into(),
            positions: vec![[0.0; 3]; 3],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: None,
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![
                ("face_000".into(), vec![[0.0, 0.0, 0.1]; 3]),
                ("face_001".into(), vec![[0.0, 0.1, 0.0]; 3]),
            ],
        };
        let groups = vec![sixng_core::gltf::NodeGroup { name: "g".into(), prims: vec![prim] }];
        let anims = vec![sixng_core::gltf::Animation {
            name: "talk".into(),
            channels: vec![],
            morph_channels: vec![sixng_core::gltf::MorphChannel {
                group: 0,
                prim: 0,
                times: vec![0.0, 1.0],
                weights: vec![0.0, 0.0, 0.5, 0.9],
            }],
        }];
        let bytes = sixng_core::gltf::mesh_glb_with("m", &groups, &[], &[], serde_json::json!({}), &sixng_core::gltf::GlbOptions { animations: &anims, ..Default::default() });
        let tmp = std::env::temp_dir().join("sixng_morph_anim_roundtrip.glb");
        std::fs::write(&tmp, &bytes).unwrap();
        let loaded = load_anims(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].morphs.len(), 1);
        assert_eq!(loaded[0].morphs[0].target_names, vec!["face_000", "face_001"]);
        loaded[0].morphs[0].sample(1.0, &mut out);
        assert!((out[0].1 - 0.5).abs() < 1e-5);
        assert!((out[1].1 - 0.9).abs() < 1e-5);
    }

    #[test]
    fn sxb1_bc_round_trip_all_formats() {
        use crate::bc::{Bc, BcFormat};
        let dir = std::env::temp_dir().join("sixng_sxb1_bc_roundtrip");
        let _ = std::fs::create_dir_all(&dir);
        for fmt in [BcFormat::Bc1, BcFormat::Bc3, BcFormat::Bc4, BcFormat::Bc5, BcFormat::Bc7] {
            let p = dir.join(format!("test_{}.bc", fmt.tag()));
            let bb = fmt.block_bytes();
            let dims = vec![(8, 8, Vec::new()), (4, 4, Vec::new())];
            let bc = Bc {
                fmt,
                levels: vec![vec![0xAB; 4 * bb], vec![0xCD; bb]],
            };
            write_bc(&p, &dims, &bc);
            let (rd_dims, rd_bc) = read_bc(&p).expect("read_bc must succeed");
            let _ = std::fs::remove_file(&p);
            assert_eq!(rd_bc.fmt, fmt);
            assert_eq!(rd_bc.levels, bc.levels);
            assert_eq!(rd_dims.len(), 2);
            assert_eq!((rd_dims[0].0, rd_dims[0].1), (8, 8));
            assert_eq!((rd_dims[1].0, rd_dims[1].1), (4, 4));
        }
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn ttpf_hash_from_path_parses_16_hex() {
        assert_eq!(
            ttpf_hash_from_path(Path::new("cache/textures/ttpf/0123456789abcdef.png")),
            Some(0x0123_4567_89ab_cdef)
        );
        assert_eq!(
            ttpf_hash_from_path(Path::new("cache/textures/other/0123456789abcdef.png")),
            None
        );
        assert_eq!(
            ttpf_hash_from_path(Path::new("cache/textures/ttpf/short.png")),
            None
        );
    }

    #[test]
    fn load_textures_reads_json_without_bin() {
        let prim = sixng_core::gltf::TriPrim {
            name: "p".into(),
            positions: vec![[0.0; 3]; 3],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(0),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let groups = vec![sixng_core::gltf::NodeGroup { name: "g".into(), prims: vec![prim] }];
        let mats = vec![sixng_core::gltf::Material {
            name: "wall".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({}),
            extras: serde_json::json!({}),
        }];
        let bytes = sixng_core::gltf::mesh_glb_with("m", &groups, &mats, &[], serde_json::json!({}), &Default::default());
        let tmp = std::env::temp_dir().join("sixng_load_textures_test.glb");
        std::fs::write(&tmp, &bytes).unwrap();
        let mt = load_textures(&tmp, Path::new("."), &LoadOpts::default(), None).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(mt.materials.len(), 1);
        assert_eq!(mt.materials[0].name, "wall");
    }

    #[test]
    fn wave2_slot_roles_multilayer_params_and_color1_weights() {
        assert_eq!(slot_role(&serde_json::json!({"param_hash": "c6f46e79"})), "packed_rma");
        assert_eq!(slot_role(&serde_json::json!({"param_hash": "739e3d0d"})), "detail_normal_or_mask");

        let ex4 = serde_json::json!({
            "multilayer": {
                "params": {
                    "material": {
                        "4344d2cc": [64.0, 64.0, 0.25, 0.5],
                        "9ecaaa1e": [2.0, 4.0, 0.0, 0.0],
                        "lookupuvset (f354f896)": 3.0,
                        "tinttextureuvset (39e5683c)": 2.0
                    },
                    "per_layer": [
                        {"724bed95": 1.0},
                        {"724bed95": 2.0},
                        {"724bed95": 1.0},
                        {"724bed95": 2.0}
                    ]
                }
            }
        });
        let p4 = parse_four_layer_params(&ex4, None, 0x3F);
        assert_eq!(p4[0], [64.0, 64.0, 0.25, 0.5]);
        assert_eq!(p4[1], [2.0, 4.0, 0.0, 0.0]);
        assert_eq!(p4[2], [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(p4[3], [2.0, 1.0, 63.0, 0.0]);

        let ex2 = serde_json::json!({
            "multilayer": {
                "blend": {
                    "params": {
                        "blendsoftness": 0.5,
                        "blendintensity": 1.5,
                        "blendoffset": -0.1,
                        "layer2_alpha": 1.0,
                        "mask_weights": [0.0, 0.0, 1.0, 0.0],
                        "mask_invert": 1.0,
                        "mask_uv_pair": 1.0
                    }
                }
            }
        });
        let p2 = parse_two_layer_params(&ex2, None, true, 0x1F);
        assert_eq!(p2[0], [0.5, 1.5, -0.1, 1.0]);
        assert_eq!(p2[1], [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(p2[2], [1.0, 0.0, 2.0, 31.0]);
        assert_eq!(p2[3], [0.0, 1.0, 0.0, 0.0]);

        // Road-marking decals (`standard_2lyr_retroreflection_decal_blend`) swap layer UV sets:
        // `lyr0uvset = 2.0` (UV1), `lyr1uvset = 1.0` (UV0).
        let sib2 = serde_json::json!({
            "lyr0uvset": 2.0,
            "lyr1uvset": 1.0
        });
        let p2_swap = parse_two_layer_params(&ex2, sib2.as_object(), true, 0x1F);
        assert_eq!(p2_swap[3], [1.0, 0.0, 0.0, 0.0]);

        // Unskinned mesh carries `_COLOR1.rgba` in `Vertex::weights`.
        let prim = sixng_core::gltf::TriPrim {
            name: "terrain".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: Some(vec![[10, 20, 30, 255], [40, 50, 60, 128], [70, 80, 90, 0]]),
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: None,
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let groups = vec![sixng_core::gltf::NodeGroup { name: "g".into(), prims: vec![prim] }];
        let bytes = sixng_core::gltf::mesh_glb_with("m", &groups, &[], &[], serde_json::json!({}), &Default::default());
        let tmp = std::env::temp_dir().join("sixng_color1_weights_test.glb");
        std::fs::write(&tmp, &bytes).unwrap();
        let m = load(&tmp, Path::new(".")).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(m.meshes[0].verts[0].weights, [10, 20, 30, 255]);
        assert_eq!(m.meshes[0].verts[1].weights, [40, 50, 60, 128]);
        assert_eq!(m.meshes[0].verts[2].weights, [70, 80, 90, 0]);
        assert_eq!(m.meshes[0].verts[0].zone[0], 255);
    }

    #[test]
    fn wave3_shader_predicates_and_cubemap_strip_stitch() {
        assert!(is_interior_parallax_shader("b77d4c90"));
        assert!(is_interior_parallax_shader("281e9287"));
        assert!(is_interior_parallax_shader("4dbcaecb"));
        assert!(is_interior_parallax_shader("6d8b28b2"));
        assert!(!is_interior_parallax_shader("c6524e8b"));

        assert_eq!(animated_emissive_mode("416806db"), 1);
        assert_eq!(animated_emissive_mode("87939bcc"), 2);
        assert_eq!(animated_emissive_mode("9a410d39"), 3);
        assert_eq!(animated_emissive_mode("b77d4c90"), 0);

        assert!(is_pxm_shader("c6524e8b"));
        assert!(is_pxm_shader("8883d020"));
        assert!(!is_pxm_shader("4dbcaecb"));

        // Stitch 6 distinct 16x16 faces into a 96x16 horizontal strip and verify each face slot.
        let faces: Vec<(u32, u32, Vec<u8>)> = (0u8..6)
            .map(|f| {
                let mut px = vec![0u8; 16 * 16 * 4];
                for chunk in px.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&[f * 40, 100, 200, 255]);
                }
                (16, 16, px)
            })
            .collect();
        let (w, h, strip) = stitch_cubemap_strip_rgba(&faces, 256).unwrap();
        assert_eq!((w, h), (96, 16));
        for f in 0..6usize {
            let off = (f * 16 + 8) * 4;
            assert_eq!(&strip[off..off + 4], &[(f as u8) * 40, 100, 200, 255]);
        }
        assert!(stitch_cubemap_strip_rgba(&faces[..5], 256).is_none());
    }

    #[test]
    fn load_with_skin2_reads_second_four_influences() {
        let id = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        let joints: Vec<sixng_core::gltf::Joint> = (0..6)
            .map(|i| sixng_core::gltf::Joint {
                name: format!("bone_{i}"),
                parent: (i > 0).then_some(0),
                bind: id,
                pose: None,
            })
            .collect();
        let prim8 = sixng_core::gltf::TriPrim {
            name: "eight_bone".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: None,
            joints: Some(vec![[0, 1, 2, 3]; 3]),
            weights: Some(vec![[60, 50, 40, 35]; 3]),
            joints1: Some(vec![[4, 5, 0, 0]; 3]),
            weights1: Some(vec![[40, 30, 0, 0]; 3]),
            morphs: vec![],
        };
        let prim4 = sixng_core::gltf::TriPrim {
            name: "four_bone".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: None,
            joints: Some(vec![[0, 1, 0, 0]; 3]),
            weights: Some(vec![[200, 55, 0, 0]; 3]),
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let groups = vec![sixng_core::gltf::NodeGroup {
            name: "g".into(),
            prims: vec![prim8, prim4],
        }];
        let bytes = sixng_core::gltf::mesh_glb_with(
            "m8",
            &groups,
            &[],
            &joints,
            serde_json::json!({}),
            &Default::default(),
        );
        let tmp = std::env::temp_dir().join("sixng_skin2_roundtrip_test.glb");
        std::fs::write(&tmp, &bytes).unwrap();
        let (m, skin2) = load_with_skin2(&tmp, Path::new(".")).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(m.meshes.len(), 2);
        assert_eq!(skin2.len(), 2);
        assert!(!skin2[0].is_empty());
        assert_eq!(skin2[0].for_vert(0), Some(([4, 5, 0, 0], [40, 30, 0, 0])));
        assert_eq!(m.meshes[0].verts[0].joints, [0, 1, 2, 3]);
        assert_eq!(m.meshes[0].verts[0].weights, [60, 50, 40, 35]);
        assert!(skin2[1].is_empty());
    }

    #[test]
    fn gltf_metallic_roughness_and_rg_pbr_spec_slot_bind_verified_pbr() {
        let dir = std::env::temp_dir().join(format!("sixng_glb_mr_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 16x16 glTF MR PNG: R=255, G=26 (rough=0.10 glossy), B=204 (metal=0.80), A=255
        let mr_path = dir.join("mask_muv_mr.png");
        let mr_px = vec![255u8, 26, 204, 255].repeat(16 * 16);
        image::save_buffer(&mr_path, &mr_px, 16, 16, image::ColorType::Rgba8).unwrap();

        // 16x16 raw ped_standard `c6f46e79` PNG: R=180 (metal), G=90 (rough), B=0 (BC5), A=255
        let spec_path = dir.join("costume_spec.png");
        let spec_px = vec![180u8, 90, 0, 255].repeat(16 * 16);
        image::save_buffer(&spec_path, &spec_px, 16, 16, image::ColorType::Rgba8).unwrap();

        let make_prim = |name: &str, mat: usize| sixng_core::gltf::TriPrim {
            name: name.into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(mat),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let mats = vec![
            // Material 0: `ped_standard_muv` (`d5ed50f4`) with authored glTF `metallicRoughnessTexture`
            // plus raw MUV `c6f46e79` curvature map -> MUST load glTF MR and set `verified_rg_pbr = true`.
            sixng_core::gltf::Material {
                name: "mask_muv".into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: serde_json::json!({
                    "pbrMetallicRoughness": {
                        "metallicRoughnessTexture": {"uri": "mask_muv_mr.png"},
                        "metallicFactor": 1.0,
                        "roughnessFactor": 1.0
                    }
                }),
                extras: serde_json::json!({
                    "shader_name": "ped_standard_muv",
                    "shader_name_hash": "d5ed50f4",
                    "textures": [
                        {"param_hash": "c6f46e79", "png": "costume_spec.png", "width": 16, "height": 16, "status": "ok"}
                    ]
                }),
            },
            // Material 1: non-MUV `ped_standard` (`7574b09b`) with only raw `c6f46e79` ->
            // `rg_pbr_spec_slot` verifies `R=metal, G=rough`, so `verified_rg_pbr = true`.
            sixng_core::gltf::Material {
                name: "ped_std".into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: serde_json::json!({}),
                extras: serde_json::json!({
                    "shader_name": "ped_standard",
                    "shader_name_hash": "7574b09b",
                    "textures": [
                        {"param_hash": "c6f46e79", "png": "costume_spec.png", "width": 16, "height": 16, "status": "ok"}
                    ]
                }),
            },
            // Material 2: `ped_standard_muv` (`d5ed50f4`) with ONLY raw `c6f46e79` (no MR) ->
            // raw MUV `c6f46e79` is wear/curvature, so `verified_rg_pbr` MUST stay `false`.
            sixng_core::gltf::Material {
                name: "raw_muv".into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: serde_json::json!({}),
                extras: serde_json::json!({
                    "shader_name": "ped_standard_muv",
                    "shader_name_hash": "d5ed50f4",
                    "textures": [
                        {"param_hash": "c6f46e79", "png": "costume_spec.png", "width": 16, "height": 16, "status": "ok"}
                    ]
                }),
            },
        ];
        let groups = vec![sixng_core::gltf::NodeGroup {
            name: "g".into(),
            prims: vec![make_prim("p0", 0), make_prim("p1", 1), make_prim("p2", 2)],
        }];
        let bytes = sixng_core::gltf::mesh_glb_with("mr_test", &groups, &mats, &[], serde_json::json!({}), &Default::default());
        let glb_path = dir.join("model.glb");
        std::fs::write(&glb_path, &bytes).unwrap();
        let m = load(&glb_path, &dir).unwrap();

        // Mat 0: loaded from glTF MR and repacked `[R=metal=204, G=rough=26, B=255, A=255]`
        assert!(m.materials[0].verified_rg_pbr);
        let p0 = m.materials[0].packed.expect("mat 0 must bind glTF MR");
        assert_eq!(&m.images[p0].mips[0].2[0..4], &[204, 26, 255, 255]);

        // Mat 1: non-MUV `ped_standard` raw `c6f46e79` marked verified RG PBR
        assert!(m.materials[1].verified_rg_pbr);
        let p1 = m.materials[1].packed.expect("mat 1 must bind speculartex");
        assert_eq!(&m.images[p1].mips[0].2[0..4], &[180, 90, 0, 255]);

        // Mat 2: unbaked `ped_standard_muv` raw `c6f46e79` stays unverified
        assert!(!m.materials[2].verified_rg_pbr);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_suppresses_live_skin_detail_when_baked_while_keeping_occ_and_sss() {
        let dir = std::env::temp_dir().join(format!("sixng_glb_skindet_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let px = [128u8, 128, 255, 255].repeat(16 * 16);
        for name in ["spec.png", "spec2.png", "n_sheet.png", "c_sheet.png", "sss.png"] {
            sixng_core::texture::save_png(&dir.join(name), &px, 16, 16).unwrap();
        }
        let mk_skin_mat = |name: &str, detail_extra: serde_json::Value| {
            let mut detail = serde_json::json!({
                "normal_sheet": "n_sheet.png",
                "control_sheet": "c_sheet.png",
                "uv_scale": [24.0, 24.0],
                "strength": [0.6, 0.8]
            });
            if let Some(obj) = detail_extra.as_object() {
                for (k, v) in obj {
                    detail[k] = v.clone();
                }
            }
            sixng_core::gltf::Material {
                name: name.into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: serde_json::json!({}),
                extras: serde_json::json!({
                    "shader_name": "ped_standard_head",
                    "shader_name_hash": "379efcef",
                    "textures": [
                        {"param_hash": "c6f46e79", "png": "spec.png", "width": 16, "height": 16, "status": "ok"},
                        {"param_hash": "739e3d0d", "png": "spec2.png", "width": 16, "height": 16, "status": "ok"}
                    ],
                    "skin_spec": {
                        "fresnel": -0.3,
                        "occlusion": {"strength": 0.5},
                        "translucency": {"png": "sss.png", "bias": 0.1},
                        "detail": detail
                    }
                }),
            }
        };
        let make_prim = |name: &str, mat: usize| sixng_core::gltf::TriPrim {
            name: name.into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
            tangents: None,
            uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(mat),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let mats = vec![
            mk_skin_mat("unbaked", serde_json::json!({})),
            mk_skin_mat("both_baked", serde_json::json!({"baked_normal": true, "baked_control": true, "baked": true})),
            mk_skin_mat("normal_only", serde_json::json!({"baked_normal": true, "baked_control": false})),
        ];
        let groups = vec![sixng_core::gltf::NodeGroup {
            name: "g".into(),
            prims: vec![make_prim("p0", 0), make_prim("p1", 1), make_prim("p2", 2)],
        }];
        let bytes = sixng_core::gltf::mesh_glb_with("skindet_test", &groups, &mats, &[], serde_json::json!({}), &Default::default());
        let glb_path = dir.join("model.glb");
        std::fs::write(&glb_path, &bytes).unwrap();
        let m = load(&glb_path, &dir).unwrap();

        // Mat 0 (unbaked): binds live sheets + full strengths
        let d0 = m.materials[0].skin_detail.expect("unbaked skin_detail");
        assert!(d0.spec2.is_some() && d0.normal.is_some() && d0.control.is_some());
        assert_eq!(d0.strength, [0.6, 0.8]);
        assert_eq!(d0.occlusion, 0.5);
        assert_eq!(d0.translucency, Some(0.1));

        // Mat 1 (both baked): drops sheets (clearing GPU skin_det_on bit 0x40) while keeping occ & SSS
        let d1 = m.materials[1].skin_detail.expect("baked skin_detail preserves occ/sss");
        assert!(d1.spec2.is_none() && d1.normal.is_none() && d1.control.is_none());
        assert_eq!(d1.strength, [0.0, 0.0]);
        assert_eq!(d1.occlusion, 0.5);
        assert_eq!(d1.translucency, Some(0.1));

        // Mat 2 (normal-only baked): zeroes normal strength while keeping live control strength
        let d2 = m.materials[2].skin_detail.expect("normal-only skin_detail");
        assert!(d2.normal.is_some() && d2.control.is_some());
        assert_eq!(d2.strength, [0.6, 0.0]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
