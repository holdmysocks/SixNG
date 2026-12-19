//! Spec maps of ped skin: the `speculartex` and `speculartex2` textures of
//! the body, hand and feet meshes (and of any other skin a wardrobe item
//! names), from the game's material assets.
//!
//! The skin meshes (`hand_*` = upper body, `feet_*` = lower body) use the
//! `ped_standard_skin` shader. Every main mesh of every fit binds a colour
//! map and two spec maps (`speculartex` = slot `c6f46e79`, `speculartex2` =
//! slot `739e3d0d`) that are in no texture store: placeholders. Only the
//! normal map is stored. The wardrobe item gives the real textures: each
//! texture state of an item has an `Asset` (struct `147fdab5`) with
//! `Albedo`, `Normal` and `Material`, a 64-bit material asset id.
//!
//! The material assets are packs.rpf PSO files (47 of them), each an asset
//! set (root struct `1edee47e`) with hash maps of material records (struct
//! `28689f25`: `guid` and a keyed texture list `53760af2`). Two keys hold
//! the spec maps:
//! * `179eb44a` -> `speculartex`
//! * `4cf41ef4` -> `speculartex2`
//!
//! Checked on the stored first-person hands: the record of
//! `hand_fb1_000_nude_cull_fp`'s material names the very two textures that
//! mesh binds. Other keys of the list (`7afafb01`, `aaccd95c`, `c8126724`,
//! `aeadd0ac`, `c849b74a`) hold colour, normal and wrinkle textures; they
//! are not used here.
//!
//! A skin is picked by its colour texture, so the table maps each wardrobe
//! `Albedo` to its `Material` (`by_albedo`), and each material id to its
//! two spec maps (`materials`). A colour texture that states name with more
//! than one material (shared defaults, such as a jewellery colour map used
//! by about 300 materials) does not say which material is meant, so it is
//! left out and counted in `conflicts`. Built once from the packs.rpf index (meta
//! resources and PSO files) and cached as `<work>/index/skin_spec.json`.
//!
//! The channels, from the skin pixel program (`PS_DeferredPedTexturedNC`):
//! * `speculartex` R: translucency mask, `saturate(R - c)` written to a
//!   G-buffer target of its own (non-zero on thin parts such as fingers).
//! * `speculartex` G: roughness. Overlay layers blend it toward their own
//!   value, the detail map adjusts it, and the G-buffer stores 1 - roughness.
//! * `speculartex` B: occlusion, `lerp(1, B, strength)`, stored in 6 bits.
//! * `speculartex2` R: detail strength mask.
//! * `speculartex2` G: skin region (`G * 16`, high nibble 0-15). A
//!   per-draw table maps the region to a layer of the detail-normal
//!   and detail-control atlases.
//!
//! The forward studio program (`PS_StudioPedTextured_Eight`), the game's
//! own complete skin shading outside the deferred path, reads only
//! `speculartex` G and `speculartex2` R: roughness `r = G` (plus the detail
//! term), GGX alpha `r^2`, no metal, and F0 `0.04 * (1 + fresnel)` from the
//! material's `fresnel` constant (`specularfresnel`), with f90 =
//! `saturate(49.5 * F0)`. The GLB maps that as glTF does: the `speculartex`
//! PNG is the metallic-roughness texture (G = roughness, metallic factor 0
//! so B is not read as metal) and `KHR_materials_specular` carries
//! `1 + fresnel` as its specular factor (glTF's dielectric F0 is 0.04). The
//! raw maps stay in the material extras (`skin_spec`).
//!
//! The detail-normal and detail-control atlases are engine-wide: no mesh
//! binds them, and the material slots fall back to two 2D arrays of 48
//! 256 x 256 tiles in `data/ttdb/graphics/ttdb_graphics.ttpf`
//! (`DETAIL_NORMAL_ATLAS`, `DETAIL_CONTROL_ATLAS`). Tiles 16-31 are the
//! skin pores and wrinkles, 0-15 fabric. A material's region table
//! (`a6b9e97a`, three words of 2-bit fields) turns the region in
//! `speculartex2` G into a tile. The export writes the material's 16
//! tiles in region order as two 4 x 4 sheets (`detail_json`) and records
//! the strengths and the tiling. The game's use (both skin programs):
//! with `c` = control R and `mask` = `speculartex2` R,
//! `colour *= saturate(1 + strength.x * mask * (2c - 1))`, tangent normal
//! `xy += strength.y * mask * detail.xy`, at UV0 x `uv_scale`. Two values
//! of the ped's instance record (`3b316b01`, `per_ped_detail_json`) scale these
//! terms; each ped's record is a copy of its owner object's data (owner +
//! 0x20), which the ped's update keeps: +0x74 scales both terms and fades
//! with the ped's distance from the camera, `1 - saturate((dist - 6) /
//! 3)` (6 to 9 m; 20 to 21 m when the owner's flag byte +0x22b has bit 0),
//! +0x30 scales the normal term's tiling blend and is 1 unless bit 1 or 2
//! of that byte is set (then `1 - c` with a per-ped byte `c`). Up close
//! both are 1, as the viewer takes them. A per-tile engine value scales a
//! roughness term (taken as 0).
//!
//! Occlusion (`speculartex` B) enters the G-buffer as
//! `lerp(1, B, strength)` with the material's constant `4d1ecedd`; the
//! lighting multiplies the diffuse ambient by it and the specular ambient
//! by its fourth root, the direct light not at all. The strength is 0 on
//! human body skin (hands and feet in every material read) and 1 on
//! teeth. Where it is above 0 the GLB gets an occlusion texture (B moved
//! to R, glTF's channel) with that strength.
//!
//! Translucency (`speculartex` R, minus constant `381999f3`) goes to a
//! G-buffer target of its own; the lighting turns it into a thickness
//! through a per-entity subsurface profile and adds a Burley-style
//! transmittance per light (`SssProfile`). The profiles are a PSO file of
//! data.rpf that only the table of contents reaches (`toc-extract`), root
//! struct `a0ec2837`: an array of `73bc6e91` records (`name`,
//! `scatterColor`, `scatterDistance`, thickness range, exponent, a kind
//! enum) and two floats. The loader (data-file type 355) copies them to
//! the engine's table from slot 1 (slot 0 is an empty default). Which slot
//! a ped's draw writes is set at run time and is not traced, so ped skin
//! takes the profile named `skin_default` (`SKIN_DEFAULT`).
//!
//! Both skin programs scale F0 by a window on the albedo's brightness,
//! `saturate((max(r, g, b) - lo) / (hi - lo))` on the linear albedo. The
//! bounds are in the per-frame buffer (`6e8725e4` + 0x6c0 / 0x6c4); the
//! engine fills them every frame from two constants, sRGB 5 and 20 out of
//! 255, so lo = 0.0015176 and hi = 0.0069954 linear. Only near-black
//! albedo loses its specular; on skin the factor is 1. glTF has no such
//! rule, so the GLB keeps the factor as is and records the window in
//! `extras.skin_spec.albedo_window`; the viewer applies it.

use crate::meta7a::{field_name, Meta};
use crate::resource::Resource;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

const CACHE_VERSION: u32 = 3;
/// Wardrobe item (meta resources).
const ITEM: u32 = 0xf795_e8ba;
/// Material record (PSO asset sets).
const MATERIAL: u32 = 0x2868_9f25;
/// Keyed texture list of a material record.
const TEXTURES: u32 = 0x5376_0af2;
/// Keys of the spec maps in a material record's texture list.
pub const KEY_SPEC: u32 = 0x179e_b44a;
pub const KEY_SPEC2: u32 = 0x4cf4_1ef4;
/// The shader slots the two maps go in.
pub const SLOT_SPEC: &str = "c6f46e79";
pub const SLOT_SPEC2: &str = "739e3d0d";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SkinSpec {
    version: u32,
    /// Material asset id -> [speculartex, speculartex2] (0 = none).
    pub materials: BTreeMap<u64, [u64; 2]>,
    /// Wardrobe colour texture -> the material asset id its state names.
    pub by_albedo: BTreeMap<u64, u64>,
    /// Colour textures whose states name more than one material with spec
    /// maps (left out of `by_albedo`).
    #[serde(default)]
    pub conflicts: usize,
}

/// The spec maps of a skin: material asset id and the two textures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub material: u64,
    pub spec: u64,
    pub spec2: u64,
}

impl SkinSpec {
    /// The spec maps for the skin with this colour texture.
    pub fn of_albedo(&self, albedo: u64) -> Option<Spec> {
        let material = *self.by_albedo.get(&albedo)?;
        let [spec, spec2] = *self.materials.get(&material)?;
        Some(Spec { material, spec, spec2 }).filter(|s| s.spec != 0 || s.spec2 != 0)
    }
}

fn hex(v: &Value) -> u64 {
    v.as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0)
}

/// The spec pair of one material record (its keyed texture list).
pub fn record_spec(rec: &Value) -> [u64; 2] {
    let mut out = [0u64; 2];
    for e in rec[field_name(TEXTURES).as_str()].as_array().into_iter().flatten() {
        match e["Key"].as_u64().map(|k| k as u32) {
            Some(KEY_SPEC) => out[0] = hex(&e["Item"]),
            Some(KEY_SPEC2) => out[1] = hex(&e["Item"]),
            _ => {}
        }
    }
    out
}

/// Every material record in a decoded PSO (`Pso::to_json`), with its spec pair.
pub fn walk_materials(v: &Value, out: &mut Vec<(u64, [u64; 2])>) {
    match v {
        Value::Object(o) => {
            if o.get("_struct").and_then(Value::as_str).is_some_and(|s| s.ends_with(&format!("{MATERIAL:08x}"))) {
                let g = hex(&v["guid"]);
                let s = record_spec(v);
                if g != 0 && s != [0, 0] {
                    out.push((g, s));
                }
            }
            o.values().for_each(|x| walk_materials(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| walk_materials(x, out)),
        _ => {}
    }
}

/// Every texture state `Asset` in a decoded wardrobe item: (albedo, material).
pub fn walk_assets(v: &Value, out: &mut Vec<(u64, u64)>) {
    match v {
        Value::Object(o) => {
            let (a, m) = (hex(&v[field_name(0xead7_33fc).as_str()]), hex(&v[field_name(crate::names::joaat_exact("Material")).as_str()]));
            if a != 0 && m != 0 {
                out.push((a, m));
            }
            o.values().for_each(|x| walk_assets(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| walk_assets(x, out)),
        _ => {}
    }
}

/// Template definition and inherited-material references collected from one
/// wardrobe item (`f795e8ba`). Most character head presets set `Albedo` and
/// `TemplateName` (e.g. female/male base head) while leaving `Material = 0`
/// to inherit the template's facial `speculartex`/`speculartex2` material.
#[derive(Default)]
struct TemplateData {
    /// `(kit_name, parent_template)`
    parents: Vec<(u32, u32)>,
    /// `(kit_name, param_hash, material_guid)` where `material_guid != 0`
    kit_mats: Vec<(u32, u32, u64)>,
    /// `(albedo, template_name, param_hash)` where `albedo != 0 && material == 0`
    pending: Vec<(u64, u32, u32)>,
}

fn walk_item_templates(it: &Value, out: &mut TemplateData) {
    let kit = it["KitName"].as_u64().unwrap_or(0) as u32;
    let template = it["TemplateName"].as_u64().unwrap_or(0) as u32;
    if kit != 0 && template != 0 && kit != template {
        out.parents.push((kit, template));
    }
    let k_params = field_name(0xebac_f18c);
    let k_param = field_name(0x3ead_dcd7);
    let k_asset = field_name(0xe7cb_9e1b);
    let k_albedo = field_name(0xead7_33fc);
    let k_mat = field_name(crate::names::joaat_exact("Material"));
    for prm in it[k_params.as_str()].as_array().into_iter().flatten() {
        let param = prm[k_param.as_str()].as_u64().unwrap_or(0) as u32;
        let asset = &prm[k_asset.as_str()];
        let albedo = hex(&asset[k_albedo.as_str()]);
        let material = hex(&asset[k_mat.as_str()]);
        if kit != 0 && material != 0 {
            out.kit_mats.push((kit, param, material));
        }
        if albedo != 0 && material == 0 && template != 0 {
            out.pending.push((albedo, template, param));
        }
    }
}

/// Walk up to 4 `TemplateName` hops to find an unambiguous material asset id
/// (with spec maps) inherited for `param`.
fn resolve_template_material(
    template: u32,
    param: u32,
    parents: &std::collections::HashMap<u32, u32>,
    kit_mats: &std::collections::HashMap<(u32, u32), std::collections::BTreeSet<u64>>,
) -> Option<u64> {
    let mut cur = template;
    for _ in 0..4 {
        if cur == 0 {
            break;
        }
        if let Some(ms) = kit_mats.get(&(cur, param)) {
            if ms.len() == 1 {
                return ms.first().copied();
            }
            if ms.len() > 1 {
                return None;
            }
        }
        cur = *parents.get(&cur)?;
    }
    None
}

/// Link each colour texture to the one material (with spec maps) its states
/// name. Colour textures named with more than one such material are left
/// out; their count is returned too.
fn link(assets: impl Iterator<Item = (u64, u64)>, materials: &BTreeMap<u64, [u64; 2]>) -> (BTreeMap<u64, u64>, usize) {
    let mut all: BTreeMap<u64, std::collections::BTreeSet<u64>> = BTreeMap::new();
    for (a, m) in assets.filter(|(_, m)| materials.contains_key(m)) {
        all.entry(a).or_default().insert(m);
    }
    let conflicts = all.values().filter(|m| m.len() > 1).count();
    let by_albedo = all.into_iter().filter_map(|(a, m)| (m.len() == 1).then(|| (a, *m.first().unwrap()))).collect();
    (by_albedo, conflicts)
}

fn build(packs: &Path, ix: &crate::scan::ArchiveIndex) -> SkinSpec {
    let found: Vec<(Vec<(u64, [u64; 2])>, Vec<(u64, u64)>, TemplateData)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a" || e.kind == crate::classify::Kind::Pso)
        .map(|e| {
            let (mut mats, mut assets, mut tmpl) = (Vec::new(), Vec::new(), TemplateData::default());
            if e.kind == crate::classify::Kind::Pso {
                let Some(p) = crate::scan::read_entry(packs, e).ok().and_then(|d| crate::pso::parse(&d)) else {
                    return (mats, assets, tmpl);
                };
                // only the asset sets: the others are large and hold none
                if p.structs.contains_key(&MATERIAL) {
                    walk_materials(&p.to_json(), &mut mats);
                }
            } else {
                let Ok(r) = Resource::load_meta(packs, e) else { return (mats, assets, tmpl) };
                let Some(m) = Meta::parse(&r) else { return (mats, assets, tmpl) };
                for o in m.objects(ITEM) {
                    if let Some(it) = m.object(ITEM, o, 4) {
                        walk_assets(&it, &mut assets);
                        walk_item_templates(&it, &mut tmpl);
                    }
                }
            }
            (mats, assets, tmpl)
        })
        .collect();
    let mut t = SkinSpec { version: CACHE_VERSION, ..Default::default() };
    for (mats, _, _) in &found {
        for &(g, s) in mats {
            t.materials.entry(g).or_insert(s);
        }
    }
    let mut parents: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    let mut kit_mats: std::collections::HashMap<(u32, u32), std::collections::BTreeSet<u64>> = std::collections::HashMap::new();
    for (_, _, tmpl) in &found {
        for &(k, p) in &tmpl.parents {
            parents.entry(k).or_insert(p);
        }
        for &(k, param, m) in &tmpl.kit_mats {
            if t.materials.contains_key(&m) {
                kit_mats.entry((k, param)).or_default().insert(m);
            }
        }
    }
    let mut direct_albedos: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut all_assets: Vec<(u64, u64)> = Vec::new();
    for (_, assets, _) in &found {
        for &(a, m) in assets {
            if t.materials.contains_key(&m) {
                direct_albedos.insert(a);
                all_assets.push((a, m));
            }
        }
    }
    // Only fill albedos that had no direct material override on their own preset,
    // so an item's explicit Material always wins over its TemplateName chain.
    for (_, _, tmpl) in &found {
        for &(a, template, param) in &tmpl.pending {
            if !direct_albedos.contains(&a) {
                if let Some(m) = resolve_template_material(template, param, &parents, &kit_mats) {
                    all_assets.push((a, m));
                }
            }
        }
    }
    let (by_albedo, conflicts) = link(all_assets.into_iter(), &t.materials);
    t.by_albedo = by_albedo;
    t.conflicts = conflicts;
    t
}

/// The skin spec table (built from the packs.rpf index on first use, then
/// cached in the work directory).
pub fn get(game_root: &Path) -> Result<&'static SkinSpec, String> {
    static T: crate::names::WorkCache<SkinSpec> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("skin_spec.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<SkinSpec>(&b) {
                if t.version == CACHE_VERSION && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
        let t = build(&game_root.join("packs.rpf"), &ix);
        if t.materials.is_empty() {
            return Err("no material assets with spec maps found in packs.rpf".into());
        }
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
}

/// The body skin shaders: `ped_standard_skin`, `ped_standard_lod_skin`.
pub const SKIN_SHADERS: [&str; 2] = ["210fbc6a", "8d69edab"];
/// The head skin shaders: `ped_standard_head`, `ped_standard_lod_head`.
pub const HEAD_SHADERS: [&str; 2] = ["379efcef", "3f0e68ce"];
/// The eye shaders: `ped_standard_eye`, `ped_standard_eye_emissive`,
/// `ped_standard_eye_retroreflect`.
pub const EYE_SHADERS: [&str; 3] = ["89a1cf72", "801d25b1", "1280e07f"];
/// The eye tear-meniscus shaders: `ped_standard_eye_cap_decal`, `ped_standard_eye_cap`.
pub const EYE_CAP_SHADERS: [&str; 2] = ["0b220a0d", "f74149b5"];

/// Whether `shader_hash` is a ped body or head skin shader (`ped_standard_skin*` / `ped_standard_head*`).
pub fn is_skin_shader(shader_hash: &str) -> bool {
    SKIN_SHADERS.contains(&shader_hash) || HEAD_SHADERS.contains(&shader_hash)
}

/// Whether `shader_hash` is a ped/animal eyeball shader (`ped_standard_eye*`).
pub fn is_eye_shader(shader_hash: &str) -> bool {
    EYE_SHADERS.contains(&shader_hash)
}

/// Whether `shader_hash` is a ped eye tear-meniscus shader (`ped_standard_eye_cap*`).
pub fn is_eye_cap_shader(shader_hash: &str) -> bool {
    EYE_CAP_SHADERS.contains(&shader_hash)
}

/// Whether `shader_hash` is either an eyeball or eye tear-meniscus shader.
pub fn is_eye_or_cap_shader(shader_hash: &str) -> bool {
    is_eye_shader(shader_hash) || is_eye_cap_shader(shader_hash)
}
/// Lower bound of the engine's albedo window on skin F0 (sRGB 5 / 255, linear).
pub const ALBEDO_LO: f32 = 0.0015176;
/// Upper bound of the window (sRGB 20 / 255, linear).
pub const ALBEDO_HI: f32 = 0.0069954;
/// The window's factor on F0 for a linear albedo.
pub fn albedo_window(rgb: [f32; 3]) -> f32 {
    let m = rgb[0].max(rgb[1]).max(rgb[2]);
    ((m - ALBEDO_LO) / (ALBEDO_HI - ALBEDO_LO)).clamp(0.0, 1.0)
}

/// Engine detail-normal atlas (BC5, 48 tiles), the default of the skin
/// shader's slot `0cd27763`.
pub const DETAIL_NORMAL_ATLAS: u64 = 0xe4bb_0ab7_0797_9121;
/// Engine detail-control atlas (BC7, data in R), slot `7c0055b9`.
pub const DETAIL_CONTROL_ATLAS: u64 = 0x3e83_0fd3_713f_2e21;
/// Material constant +0xc0 (int3): region -> tile, three 2-bit fields per region.
pub const DETAIL_TABLE_PARAM: &str = "a6b9e97a";
/// Material constant +0xa0 (`lyr0detailsettings`): x colour (and roughness) strength, y normal strength, zw UV tiling.
pub const DETAIL_SCALE_PARAM: &str = "6022028b";
/// Material constant +0xb4 (`lyr0detailindexoverride`): one tile for every region when >= 0.
pub const DETAIL_FORCE_PARAM: &str = "24ffd0a6";
/// Material constant +0x8: occlusion strength (`lerp(1, speculartex B, s)`).
pub const OCCLUSION_PARAM: &str = "4d1ecedd";
/// Material constant +0x60: subtracted from `speculartex` R for the translucency.
pub const TRANSLUCENCY_BIAS_PARAM: &str = "381999f3";
/// `ped_standard_head` `materialctexture` shader slot (`12f4ebeb`).
pub const SLOT_MAT_C: &str = "12f4ebeb";
/// Face-map record key (`7afafb01`) paired with the face normal (`materialctexture`).
pub const SLOT_FACE_MAP: &str = "7afafb01";

/// A subsurface (translucency) profile of the engine's profile file.
///
/// The engine's table: radii `d = max((byte / 255)^2 * scatter_distance,
/// 1e-5)` per channel of `scatter_color` (bytes in memory order, red
/// first), lo and hi x 0.001. The skin lighting program: thickness `s = lo
/// + (hi - lo) (1 - t)^p` for the G-buffer translucency `t`, per channel `e
/// = exp(-0.480898 s / d)` (d x 0.001, so both in metres), `T = (e^3 + 3e) /
/// 4`, and per light `0.17182 T (2 + 0.75 / (1.25 + L.V)^1.5)` times the
/// light's colour and shadow, added to the diffuse light (no N.L).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SssProfile {
    pub name: &'static str,
    /// joaat of the name, as the file stores it.
    pub name_hash: u32,
    pub scatter_color: u32,
    /// Millimetres.
    pub scatter_distance: f32,
    /// Thickness at full and at no translucency, millimetres.
    pub lo: f32,
    pub hi: f32,
    pub exponent: f32,
    /// Enum `d4057236` (1 = `Post`).
    pub kind: i32,
}

/// The profile file's `skin_default` (record 0, engine slot 1).
pub const SKIN_DEFAULT: SssProfile = SssProfile { name: "skin_default", name_hash: 0x51d0_f039, scatter_color: 0xff0d_21ff, scatter_distance: 1.5, lo: 0.5, hi: 40.0, exponent: 1.3, kind: 1 };

/// Share of the per-light term that does not depend on the angle
/// (`0.17182 x 2`), the factor of the glTF transmission.
pub const SSS_ISOTROPIC: f32 = 2.0 * 0.17182;

impl SssProfile {
    /// Scatter radii per channel (red, green, blue), millimetres.
    pub fn radii(&self) -> [f32; 3] {
        let b = self.scatter_color.to_le_bytes();
        std::array::from_fn(|c| ((b[c] as f32 / 255.0).powi(2) * self.scatter_distance).max(1e-5))
    }

    /// Thickness for a translucency `t` (0..1), millimetres.
    pub fn thickness(&self, t: f32) -> f32 {
        self.lo + (self.hi - self.lo) * (1.0 - t.clamp(0.0, 1.0)).powf(self.exponent)
    }

    /// Transmittance per channel for a translucency `t`.
    pub fn transmittance(&self, t: f32) -> [f32; 3] {
        let (s, d) = (self.thickness(t), self.radii());
        std::array::from_fn(|c| {
            let e = (-0.480898 * s / d[c]).exp();
            0.25 * (e * e * e + 3.0 * e)
        })
    }

    pub fn json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "name_hash": format!("{:08x}", self.name_hash),
            "scatter_color": format!("{:08x}", self.scatter_color),
            "scatter_distance_mm": self.scatter_distance,
            "radii_mm": self.radii(),
            "thickness_mm": [self.lo, self.hi],
            "exponent": self.exponent,
            "kind": self.kind,
        })
    }
}

fn srgb8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

/// A skin spec map's translucency (red) baked through a profile for
/// `KHR_materials_diffuse_transmission`, next to it: `<stem>_sss.png`.
/// RGB (sRGB) = the transmittance's colour (largest channel 1), alpha
/// (linear) = `SSS_ISOTROPIC` x its largest channel. None where no pixel
/// is translucent. `out` is the export root and `spec` the map's path
/// under it.
pub fn write_translucency_png(out: &Path, spec: &str, bias: f32, prof: &SssProfile) -> Option<String> {
    let rel = spec.strip_suffix(".png")?.to_string() + "_sss.png";
    let dst = out.join(&rel);
    if dst.exists() {
        return Some(rel);
    }
    let img = image::open(out.join(spec)).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let mut px = img.into_raw();
    // one entry per red value: the baked pixel
    let lut: Vec<[u8; 4]> = (0..256)
        .map(|r| {
            let t = (r as f32 / 255.0 - bias).clamp(0.0, 1.0);
            if t <= 0.0 {
                return [0, 0, 0, 0];
            }
            let tr = prof.transmittance(t);
            let m = tr[0].max(tr[1]).max(tr[2]);
            if m <= 0.0 {
                return [0, 0, 0, 0];
            }
            [srgb8(tr[0] / m), srgb8(tr[1] / m), srgb8(tr[2] / m), ((SSS_ISOTROPIC * m).clamp(0.0, 1.0) * 255.0 + 0.5) as u8]
        })
        .collect();
    let mut any = false;
    for p in px.chunks_exact_mut(4) {
        let v = lut[p[0] as usize];
        any |= v[3] > 0;
        p.copy_from_slice(&v);
    }
    if !any {
        return None;
    }
    crate::texture::save_png(&dst, &px, w, h).ok()?;
    Some(rel)
}

/// The per-ped scales on the skin detail, as `extras.skin_spec.detail.per_ped`.
pub fn per_ped_detail_json() -> Value {
    serde_json::json!({
        "record": "3b316b01",
        "strength": {"offset": "0x74", "rule": "1 - saturate((camera distance - near) / (far - near)), near 6 m, far 9 m (20 and 21 m when the owner's flag byte +0x22b has bit 0); scales both detail terms", "close_up": 1.0},
        "normal_blend": {"offset": "0x30", "rule": "1; 1 - c (c = owner byte +0x22a / 255) when bit 1 or 2 of the owner's flag byte +0x22b is set", "close_up": 1.0},
        "engine_default": "the record for entities with none of their own has both at 0 (detail off)"
    })
}

/// The tile of the detail atlases a skin region (0-15) uses.
pub fn detail_slice(table: [u32; 3], region: u32) -> u32 {
    let f = |w: u32| (w >> (2 * region)) & 3;
    f(table[0]) | f(table[1]) << 2 | f(table[2]) << 4
}

/// The tiles of all 16 regions; a forced tile (>= 0) for all.
pub fn detail_slices(table: [u32; 3], force: f32) -> [u32; 16] {
    std::array::from_fn(|r| if force >= 0.0 { force as u32 } else { detail_slice(table, r as u32) })
}

/// Write the two 4 x 4 sheets of these tiles (region r at column r % 4,
/// row r / 4) under `dir`, once per tile set: (normal, control).
pub fn write_detail_sheets(game_root: &Path, dir: &Path, slices: &[u32; 16]) -> anyhow::Result<[std::path::PathBuf; 2]> {
    let key: String = slices.iter().map(|s| format!("{s:02x}")).collect();
    let mut out = Vec::new();
    for (tag, h) in [("n", DETAIL_NORMAL_ATLAS), ("c", DETAIL_CONTROL_ATLAS)] {
        let p = dir.join(format!("skindetail_{tag}_{key}.png"));
        if !p.exists() {
            let (store, tx) = crate::ttpf::global(game_root).get(h).ok_or_else(|| anyhow::anyhow!("skin detail atlas {h:016x} is in no store"))?;
            let data = store.data(tx)?;
            let (w, hh) = (tx.width as usize, tx.height as usize);
            let mut sheet = vec![0u8; 16 * w * hh * 4];
            for (r, &sl) in slices.iter().enumerate() {
                let (rgba, tw, th) = crate::ttpf::decode_rgba_slice(tx, &data, 0, sl.min(tx.slices().saturating_sub(1)))?;
                anyhow::ensure!(tw as usize == w && th as usize == hh, "atlas tile size");
                let (cx, cy) = (r % 4, r / 4);
                for y in 0..hh {
                    let d = ((cy * hh + y) * 4 * w + cx * w) * 4;
                    sheet[d..d + w * 4].copy_from_slice(&rgba[y * w * 4..(y + 1) * w * 4]);
                }
            }
            std::fs::create_dir_all(dir)?;
            crate::texture::save_png(&p, &sheet, (4 * w) as u32, (4 * hh) as u32)?;
        }
        out.push(p);
    }
    Ok([out[0].clone(), out[1].clone()])
}

/// Values of a skin material's constants that the exports use.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkinConsts {
    pub fresnel: Option<f32>,
    pub occlusion: Option<f32>,
    pub translucency_bias: Option<f32>,
}

impl SkinConsts {
    pub fn of(consts: &[crate::drawable::ShaderConst]) -> SkinConsts {
        let one = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).and_then(|v| v.first().copied());
        SkinConsts {
            fresnel: one(FRESNEL_PARAM).or_else(|| one(SPECULAR_FRESNEL_PARAM)),
            occlusion: one(OCCLUSION_PARAM),
            translucency_bias: one(TRANSLUCENCY_BIAS_PARAM),
        }
    }
}

/// Parsed `ped_standard_skin*` / `ped_standard_head*` detail-atlas settings
/// (`a6b9e97a` region table, `6022028b` strengths & UV tiling, `24ffd0a6` forced slice).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailConfig {
    pub slices: [u32; 16],
    /// `[colour_strength, normal_strength]` from `6022028b.xy`.
    pub strength: [f32; 2],
    /// `[u_scale, v_scale]` from `6022028b.zw`.
    pub uv_scale: [f32; 2],
    pub forced_slice: f32,
}

impl DetailConfig {
    pub fn of(shader_hash: &str, consts: &[crate::drawable::ShaderConst]) -> Option<Self> {
        if !is_skin_shader(shader_hash) {
            return None;
        }
        let c = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).map(|v| v.to_vec());
        let t = c(DETAIL_TABLE_PARAM).filter(|v| v.len() >= 3)?;
        let table = [t[0].to_bits(), t[1].to_bits(), t[2].to_bits()];
        let scale = c(DETAIL_SCALE_PARAM).filter(|v| v.len() >= 4)?;
        let force = c(DETAIL_FORCE_PARAM).and_then(|v| v.first().copied()).unwrap_or(-1.0);
        Some(Self {
            slices: detail_slices(table, force),
            strength: [scale[0], scale[1]],
            uv_scale: [scale[2], scale[3]],
            forced_slice: force,
        })
    }

    /// Deterministic 32-bit FNV-1a key of this config (for baked PNG filenames).
    pub fn cache_key(&self) -> u32 {
        let mut h = 0x811c_9dc5u32;
        let mut mix = |bytes: &[u8]| {
            for &b in bytes {
                h ^= b as u32;
                h = h.wrapping_mul(0x0100_0193);
            }
        };
        mix(b"skindet1");
        for s in self.slices {
            mix(&s.to_le_bytes());
        }
        for f in self.strength.iter().chain(&self.uv_scale) {
            mix(&f.to_bits().to_le_bytes());
        }
        h
    }
}

/// One tile from `DETAIL_NORMAL_ATLAS` with a full wrapping 2-channel `RG` mip chain.
#[derive(Debug, Clone)]
pub struct DetailNormalTile {
    mips: Vec<(u32, u32, Vec<[u8; 2]>)>,
}

impl DetailNormalTile {
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Self {
        let mut base = Vec::with_capacity((w as usize) * (h as usize));
        for p in rgba.chunks_exact(4).take((w as usize) * (h as usize)) {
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
        Self { mips }
    }

    pub fn base_dim(&self) -> f32 {
        self.mips.first().map_or(256.0, |(w, h, _)| (*w).max(*h) as f32)
    }

    fn sample_level(&self, l: usize, u: f32, v: f32) -> [f32; 2] {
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
            ((c00[ch] * (1.0 - fx) + c10[ch] * fx) * (1.0 - fy)
                + (c01[ch] * (1.0 - fx) + c11[ch] * fx) * fy)
                / 255.0
        })
    }

    /// Trilinear wrapping sample at `(u, v)` and isotropic mip level `lod`.
    pub fn sample(&self, u: f32, v: f32, lod: f32) -> [f32; 2] {
        let max_l = (self.mips.len() - 1) as f32;
        let lod = lod.clamp(0.0, max_l);
        let l = lod.floor() as usize;
        let a = self.sample_level(l, u, v);
        if l + 1 >= self.mips.len() {
            return a;
        }
        let b = self.sample_level(l + 1, u, v);
        let t = lod - l as f32;
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    }
}

/// One tile from `DETAIL_CONTROL_ATLAS` with a full wrapping single-channel `R` mip chain.
#[derive(Debug, Clone)]
pub struct DetailControlTile {
    mips: Vec<(u32, u32, Vec<u8>)>,
}

impl DetailControlTile {
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Self {
        let mut base = Vec::with_capacity((w as usize) * (h as usize));
        for p in rgba.chunks_exact(4).take((w as usize) * (h as usize)) {
            base.push(p[0]);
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
                    let mut sum = 2u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(*pw - 1);
                        let sy = (y * 2 + dy).min(*ph - 1);
                        sum += prev[(sy * *pw + sx) as usize] as u32;
                    }
                    next.push((sum / 4) as u8);
                }
            }
            mips.push((nw, nh, next));
        }
        Self { mips }
    }

    pub fn base_dim(&self) -> f32 {
        self.mips.first().map_or(256.0, |(w, h, _)| (*w).max(*h) as f32)
    }

    fn sample_level(&self, l: usize, u: f32, v: f32) -> f32 {
        let (w, h, px) = &self.mips[l];
        let (wi, hi) = (*w as i64, *h as i64);
        let x = u.rem_euclid(1.0) * (*w as f32) - 0.5;
        let y = v.rem_euclid(1.0) * (*h as f32) - 0.5;
        let (x0, y0) = (x.floor() as i64, y.floor() as i64);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |dx: i64, dy: i64| px[((y0 + dy).rem_euclid(hi) * wi + (x0 + dx).rem_euclid(wi)) as usize] as f32;
        ((at(0, 0) * (1.0 - fx) + at(1, 0) * fx) * (1.0 - fy)
            + (at(0, 1) * (1.0 - fx) + at(1, 1) * fx) * fy)
            / 255.0
    }

    /// Trilinear wrapping sample at `(u, v)` and isotropic mip level `lod`.
    pub fn sample(&self, u: f32, v: f32, lod: f32) -> f32 {
        let max_l = (self.mips.len() - 1) as f32;
        let lod = lod.clamp(0.0, max_l);
        let l = lod.floor() as usize;
        let a = self.sample_level(l, u, v);
        if l + 1 >= self.mips.len() {
            return a;
        }
        let b = self.sample_level(l + 1, u, v);
        a + (b - a) * (lod - l as f32)
    }
}

fn load_detail_normal_tiles(game_root: &Path, slices: &[u32; 16]) -> anyhow::Result<[std::sync::Arc<DetailNormalTile>; 16]> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<DetailNormalTile>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut missing: Vec<u32> = {
        let g = cache.lock().unwrap();
        slices.iter().copied().filter(|s| !g.contains_key(s)).collect()
    };
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        let (store, tx) = crate::ttpf::global(game_root)
            .get(DETAIL_NORMAL_ATLAS)
            .ok_or_else(|| anyhow::anyhow!("skin detail atlas {DETAIL_NORMAL_ATLAS:016x} is in no store"))?;
        let data = store.data(tx)?;
        let max_sl = tx.slices().saturating_sub(1);
        let mut decoded = Vec::with_capacity(missing.len());
        for sl in missing {
            let (rgba, tw, th) = crate::ttpf::decode_rgba_slice(tx, &data, 0, sl.min(max_sl))?;
            decoded.push((sl, Arc::new(DetailNormalTile::from_rgba(tw, th, &rgba))));
        }
        let mut g = cache.lock().unwrap();
        for (sl, tile) in decoded {
            g.entry(sl).or_insert(tile);
        }
    }
    let g = cache.lock().unwrap();
    Ok(std::array::from_fn(|r| Arc::clone(&g[&slices[r]])))
}

fn load_detail_control_tiles(game_root: &Path, slices: &[u32; 16]) -> anyhow::Result<[std::sync::Arc<DetailControlTile>; 16]> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<DetailControlTile>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut missing: Vec<u32> = {
        let g = cache.lock().unwrap();
        slices.iter().copied().filter(|s| !g.contains_key(s)).collect()
    };
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        let (store, tx) = crate::ttpf::global(game_root)
            .get(DETAIL_CONTROL_ATLAS)
            .ok_or_else(|| anyhow::anyhow!("skin detail atlas {DETAIL_CONTROL_ATLAS:016x} is in no store"))?;
        let data = store.data(tx)?;
        let max_sl = tx.slices().saturating_sub(1);
        let mut decoded = Vec::with_capacity(missing.len());
        for sl in missing {
            let (rgba, tw, th) = crate::ttpf::decode_rgba_slice(tx, &data, 0, sl.min(max_sl))?;
            decoded.push((sl, Arc::new(DetailControlTile::from_rgba(tw, th, &rgba))));
        }
        let mut g = cache.lock().unwrap();
        for (sl, tile) in decoded {
            g.entry(sl).or_insert(tile);
        }
    }
    let g = cache.lock().unwrap();
    Ok(std::array::from_fn(|r| Arc::clone(&g[&slices[r]])))
}

/// Sample `speculartex2` in-place at UV `(u, v)`: returns `(mask_r, r0, r1)` where
/// `mask_r` is bilinear `R` (`0..1`) and `r0`/`r1` are the min/max high-nibble
/// region indices (`0..=15`) across the 2×2 bilinear neighborhood of `G`,
/// matching `shader.wgsl::skin_detail` (`textureGather(1, t_wear, ...)`).
#[inline]
fn sample_spec2_mask_and_regions(spec2: &[u8], w: u32, h: u32, u: f32, v: f32) -> (f32, usize, usize) {
    let x = (u * w as f32 - 0.5).clamp(0.0, (w.saturating_sub(1)) as f32);
    let y = (v * h as f32 - 0.5).clamp(0.0, (h.saturating_sub(1)) as f32);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let wi = w as usize;
    let o00 = (y0 as usize * wi + x0 as usize) * 4;
    let o10 = (y0 as usize * wi + x1 as usize) * 4;
    let o01 = (y1 as usize * wi + x0 as usize) * 4;
    let o11 = (y1 as usize * wi + x1 as usize) * 4;
    let r00 = spec2[o00] as f32;
    let r10 = spec2[o10] as f32;
    let r01 = spec2[o01] as f32;
    let r11 = spec2[o11] as f32;
    let mask = ((r00 * (1.0 - fx) + r10 * fx) * (1.0 - fy) + (r01 * (1.0 - fx) + r11 * fx) * fy) / 255.0;
    let g00 = spec2[o00 + 1];
    let g10 = spec2[o10 + 1];
    let g01 = spec2[o01 + 1];
    let g11 = spec2[o11 + 1];
    let gmin = g00.min(g10).min(g01.min(g11));
    let gmax = g00.max(g10).max(g01.max(g11));
    (mask, ((gmin >> 4) as usize).min(15), ((gmax >> 4) as usize).min(15))
}

#[inline]
fn srgb_to_lin_f32(x: f32) -> f32 {
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

/// Bake `DETAIL_NORMAL_ATLAS` micronormals into a UV0 tangent-space normal map
/// (`base_nrm`, DirectX green), matching `shader.wgsl::skin_detail` 1:1:
/// `tn.xy += strength.y * mask * (d_nrm.rg * 2 - 1); tn.z = sqrt(max(1 - tn.x^2 - tn.y^2, 0))`.
#[allow(clippy::too_many_arguments)]
pub fn bake_detail_normal_with(
    base_nrm: &[u8],
    nw: u32,
    nh: u32,
    spec2: &[u8],
    s2w: u32,
    s2h: u32,
    cfg: &DetailConfig,
    tiles: &[&DetailNormalTile; 16],
    target_res: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if nw == 0 || nh == 0 || s2w == 0 || s2h == 0
        || base_nrm.len() < (nw as usize) * (nh as usize) * 4
        || spec2.len() < (s2w as usize) * (s2h as usize) * 4
        || cfg.strength[1].abs() <= 1e-5
    {
        return None;
    }
    let (tw, th) = crate::export::bake_target_dims(nw, nh, target_res);
    let _guard = crate::export::high_res_bake_guard(tw, th);
    let mut out = if (tw, th) != (nw, nh) {
        crate::export::resize_normal_rgba(base_nrm, nw, nh, tw, th)
    } else {
        base_nrm[..(nw as usize) * (nh as usize) * 4].to_vec()
    };
    let tile_dim = tiles[0].base_dim();
    let lod = ((cfg.uv_scale[0].abs() / tw as f32).max(cfg.uv_scale[1].abs() / th as f32) * tile_dim)
        .max(1e-6)
        .log2()
        .clamp(0.0, 8.0);
    let strength_n = cfg.strength[1];
    let (su, sv) = (cfg.uv_scale[0], cfg.uv_scale[1]);
    let tw_usize = tw as usize;
    out.par_chunks_exact_mut(tw_usize * 4).enumerate().for_each(|(y, row)| {
        let v = (y as f32 + 0.5) / th as f32;
        let pv = v * sv;
        for x in 0..tw_usize {
            let u = (x as f32 + 0.5) / tw as f32;
            let (mask, r0, r1) = sample_spec2_mask_and_regions(spec2, s2w, s2h, u, v);
            let w = strength_n * mask;
            if w.abs() <= 1e-5 {
                continue;
            }
            let pu = u * su;
            let mut nn = tiles[r0].sample(pu, pv, lod);
            if r1 != r0 {
                let n1 = tiles[r1].sample(pu, pv, lod);
                nn = [0.5 * (nn[0] + n1[0]), 0.5 * (nn[1] + n1[1])];
            }
            let dx = (nn[0] * 2.0 - 1.0) * w;
            let dy = (nn[1] * 2.0 - 1.0) * w;
            let o = x * 4;
            let mut nx = row[o] as f32 / 255.0 * 2.0 - 1.0 + dx;
            let mut ny = row[o + 1] as f32 / 255.0 * 2.0 - 1.0 + dy;
            let xy2 = nx * nx + ny * ny;
            let nz = if xy2 >= 1.0 {
                let inv = 1.0 / xy2.sqrt();
                nx *= inv;
                ny *= inv;
                0.0
            } else {
                (1.0 - xy2).sqrt()
            };
            row[o] = ((nx * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            row[o + 1] = ((ny * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            row[o + 2] = ((nz * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    });
    Some((tw, th, out))
}

/// Bake `DETAIL_CONTROL_ATLAS` micro-cavity contrast into a UV0 sRGB diffuse
/// buffer (`base_rgb`), matching `shader.wgsl:2431` 1:1:
/// `albedo_lin *= clamp(1.0 + strength.x * mask * (2c - 1), 0.0, 1.0)`.
#[allow(clippy::too_many_arguments)]
pub fn bake_detail_control_with(
    base_rgb: &[u8],
    bw: u32,
    bh: u32,
    spec2: &[u8],
    s2w: u32,
    s2h: u32,
    cfg: &DetailConfig,
    tiles: &[&DetailControlTile; 16],
    target_res: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if bw == 0 || bh == 0 || s2w == 0 || s2h == 0
        || base_rgb.len() < (bw as usize) * (bh as usize) * 4
        || spec2.len() < (s2w as usize) * (s2h as usize) * 4
        || cfg.strength[0].abs() <= 1e-5
    {
        return None;
    }
    let (tw, th) = crate::export::bake_target_dims(bw, bh, target_res);
    let _guard = crate::export::high_res_bake_guard(tw, th);
    let mut out = if (tw, th) != (bw, bh) {
        crate::export::resize_rgba_bilinear(base_rgb, bw, bh, tw, th)
    } else {
        base_rgb[..(bw as usize) * (bh as usize) * 4].to_vec()
    };
    let tile_dim = tiles[0].base_dim();
    let lod = ((cfg.uv_scale[0].abs() / tw as f32).max(cfg.uv_scale[1].abs() / th as f32) * tile_dim)
        .max(1e-6)
        .log2()
        .clamp(0.0, 8.0);
    let strength_c = cfg.strength[0];
    let (su, sv) = (cfg.uv_scale[0], cfg.uv_scale[1]);
    let tw_usize = tw as usize;
    out.par_chunks_exact_mut(tw_usize * 4).enumerate().for_each(|(y, row)| {
        let v = (y as f32 + 0.5) / th as f32;
        let pv = v * sv;
        for x in 0..tw_usize {
            let u = (x as f32 + 0.5) / tw as f32;
            let (mask, r0, r1) = sample_spec2_mask_and_regions(spec2, s2w, s2h, u, v);
            let w = strength_c * mask;
            if w.abs() <= 1e-5 {
                continue;
            }
            let pu = u * su;
            let mut cc = tiles[r0].sample(pu, pv, lod);
            if r1 != r0 {
                cc = 0.5 * (cc + tiles[r1].sample(pu, pv, lod));
            }
            let factor = (1.0 + w * (cc * 2.0 - 1.0)).clamp(0.0, 1.0);
            if (factor - 1.0).abs() <= 1e-5 {
                continue;
            }
            let o = x * 4;
            for ch in 0..3 {
                let lin = srgb_to_lin_f32(row[o + ch] as f32 / 255.0) * factor;
                row[o + ch] = srgb8(lin);
            }
        }
    });
    Some((tw, th, out))
}

/// Bake `DETAIL_NORMAL_ATLAS` into `normal_rel` (path relative to `out`),
/// saving `<stem>_skindet_{key:08x}{res_tag}.png` beside it.
pub fn write_baked_detail_normal_png(
    game_root: &Path,
    out: &Path,
    normal_rel: &str,
    spec2_rel: &str,
    cfg: &DetailConfig,
    bake_res: u32,
    force: bool,
) -> Option<String> {
    if cfg.strength[1].abs() <= 1e-5 {
        return None;
    }
    let stem = normal_rel.strip_suffix(".png")?;
    let key = cfg.cache_key();
    let res_tag = crate::export::bake_res_suffix(bake_res);
    let rel = format!("{stem}_skindet_{key:08x}{res_tag}.png");
    let dst = out.join(&rel);
    if !dst.exists() || (force && crate::ttpf::first_write_this_run(&dst)) {
        let tiles_arc = load_detail_normal_tiles(game_root, &cfg.slices).ok()?;
        let tiles: [&DetailNormalTile; 16] = std::array::from_fn(|r| tiles_arc[r].as_ref());
        let nimg = image::open(out.join(normal_rel)).ok()?.to_rgba8();
        let s2img = image::open(out.join(spec2_rel)).ok()?.to_rgba8();
        let (nw, nh) = nimg.dimensions();
        let (s2w, s2h) = s2img.dimensions();
        let (tw, th, px) = bake_detail_normal_with(
            nimg.as_raw(),
            nw,
            nh,
            s2img.as_raw(),
            s2w,
            s2h,
            cfg,
            &tiles,
            bake_res,
        )?;
        crate::texture::save_png(&dst, &px, tw, th).ok()?;
    }
    Some(rel)
}

/// Bake `DETAIL_CONTROL_ATLAS` into `base_rel` (UV0 sRGB diffuse, path relative
/// to `out`), saving `<stem>_skindet_{key:08x}{res_tag}.png` beside it.
pub fn write_baked_detail_control_png(
    game_root: &Path,
    out: &Path,
    base_rel: &str,
    spec2_rel: &str,
    cfg: &DetailConfig,
    bake_res: u32,
    force: bool,
) -> Option<String> {
    if cfg.strength[0].abs() <= 1e-5 {
        return None;
    }
    let stem = base_rel.strip_suffix(".png")?;
    let key = cfg.cache_key();
    let res_tag = crate::export::bake_res_suffix(bake_res);
    let rel = format!("{stem}_skindet_{key:08x}{res_tag}.png");
    let dst = out.join(&rel);
    if !dst.exists() || (force && crate::ttpf::first_write_this_run(&dst)) {
        let tiles_arc = load_detail_control_tiles(game_root, &cfg.slices).ok()?;
        let tiles: [&DetailControlTile; 16] = std::array::from_fn(|r| tiles_arc[r].as_ref());
        let bimg = image::open(out.join(base_rel)).ok()?.to_rgba8();
        let s2img = image::open(out.join(spec2_rel)).ok()?.to_rgba8();
        let (bw, bh) = bimg.dimensions();
        let (s2w, s2h) = s2img.dimensions();
        let (tw, th, px) = bake_detail_control_with(
            bimg.as_raw(),
            bw,
            bh,
            s2img.as_raw(),
            s2w,
            s2h,
            cfg,
            &tiles,
            bake_res,
        )?;
        crate::texture::save_png(&dst, &px, tw, th).ok()?;
    }
    Some(rel)
}

#[inline]
fn sample_rgba_b_bilinear(rgba: &[u8], w: u32, h: u32, u: f32, v: f32) -> f32 {
    let fx = u.clamp(0.0, 1.0) * w as f32 - 0.5;
    let fy = v.clamp(0.0, 1.0) * h as f32 - 0.5;
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let wm1 = (w - 1) as i32;
    let hm1 = (h - 1) as i32;
    let cx0 = x0.clamp(0, wm1) as usize;
    let cy0 = y0.clamp(0, hm1) as usize;
    let cx1 = (x0 + 1).clamp(0, wm1) as usize;
    let cy1 = (y0 + 1).clamp(0, hm1) as usize;
    let wu = w as usize;
    let b00 = rgba[(cy0 * wu + cx0) * 4 + 2] as f32 / 255.0;
    let b10 = rgba[(cy0 * wu + cx1) * 4 + 2] as f32 / 255.0;
    let b01 = rgba[(cy1 * wu + cx0) * 4 + 2] as f32 / 255.0;
    let b11 = rgba[(cy1 * wu + cx1) * 4 + 2] as f32 / 255.0;
    let b0 = b00 + (b10 - b00) * tx;
    let b1 = b01 + (b11 - b01) * tx;
    b0 + (b1 - b0) * ty
}

#[inline]
fn photoshop_overlay_channel(base_lin: f32, blend_lin: f32) -> f32 {
    if base_lin < 0.5 {
        (2.0 * base_lin * blend_lin).clamp(0.0, 1.0)
    } else {
        (1.0 - 2.0 * (1.0 - base_lin) * (1.0 - blend_lin)).clamp(0.0, 1.0)
    }
}

/// Bake `ped_standard_head` `materialctexture` (`12f4ebeb` / `7afafb01`) B-channel
/// Photoshop Overlay micro-cavity contrast (`0.5` = exact identity) into a UV0
/// sRGB head diffuse buffer (`base_rgb`).
pub fn bake_head_matc_overlay_with(
    base_rgb: &[u8],
    bw: u32,
    bh: u32,
    matc: &[u8],
    mw: u32,
    mh: u32,
    target_res: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if bw == 0 || bh == 0 || mw == 0 || mh == 0
        || base_rgb.len() < (bw as usize) * (bh as usize) * 4
        || matc.len() < (mw as usize) * (mh as usize) * 4
    {
        return None;
    }
    let (tw, th) = crate::export::bake_target_dims(bw, bh, target_res);
    let _guard = crate::export::high_res_bake_guard(tw, th);
    let mut out = if (tw, th) != (bw, bh) {
        crate::export::resize_rgba_bilinear(base_rgb, bw, bh, tw, th)
    } else {
        base_rgb[..(bw as usize) * (bh as usize) * 4].to_vec()
    };
    let tw_usize = tw as usize;
    out.par_chunks_exact_mut(tw_usize * 4).enumerate().for_each(|(y, row)| {
        let v = (y as f32 + 0.5) / th as f32;
        for x in 0..tw_usize {
            let u = (x as f32 + 0.5) / tw as f32;
            let b = sample_rgba_b_bilinear(matc, mw, mh, u, v);
            if (b - 0.5).abs() <= 1e-4 {
                continue;
            }
            let o = x * 4;
            for ch in 0..3 {
                let c_lin = srgb_to_lin_f32(row[o + ch] as f32 / 255.0);
                row[o + ch] = srgb8(photoshop_overlay_channel(c_lin, b));
            }
        }
    });
    Some((tw, th, out))
}

/// Bake `ped_standard_head` `materialctexture` (`12f4ebeb` / `7afafb01`) B-channel
/// micro-cavity Overlay contrast into `base_rel` (path relative to `out`),
/// saving `<stem>_matc{res_tag}.png` beside it.
pub fn write_baked_head_matc_png(
    out: &Path,
    base_rel: &str,
    matc_rel: &str,
    bake_res: u32,
    force: bool,
) -> Option<String> {
    let stem = base_rel.strip_suffix(".png")?;
    let res_tag = crate::export::bake_res_suffix(bake_res);
    let rel = format!("{stem}_matc{res_tag}.png");
    let dst = out.join(&rel);
    if !dst.exists() || (force && crate::ttpf::first_write_this_run(&dst)) {
        let bimg = image::open(out.join(base_rel)).ok()?.to_rgba8();
        let mimg = image::open(out.join(matc_rel)).ok()?.to_rgba8();
        let (bw, bh) = bimg.dimensions();
        let (mw, mh) = mimg.dimensions();
        let (tw, th, px) = bake_head_matc_overlay_with(
            bimg.as_raw(),
            bw,
            bh,
            mimg.as_raw(),
            mw,
            mh,
            bake_res,
        )?;
        crate::texture::save_png(&dst, &px, tw, th).ok()?;
    }
    Some(rel)
}

/// `extras.skin_spec.detail` of a skin material: its tiles, strengths and
/// tiling, and the two sheets (written under `tdir`, paths through `rel`).
/// None for other shaders or without a region table.
pub fn detail_json(shader_hash: &str, consts: &[crate::drawable::ShaderConst], game_root: &Path, tdir: &Path, rel: &dyn Fn(&Path) -> String) -> Option<Value> {
    let cfg = DetailConfig::of(shader_hash, consts)?;
    let slices = cfg.slices;
    let mut j = serde_json::json!({
        "region_slices": slices,
        "strength": cfg.strength,
        "uv_scale": cfg.uv_scale,
        "forced_slice": cfg.forced_slice,
        "atlases": {"normal": format!("{DETAIL_NORMAL_ATLAS:016x}"), "control": format!("{DETAIL_CONTROL_ATLAS:016x}"), "store": "data/ttdb/graphics/ttdb_graphics.ttpf"},
        "layout": "4 x 4 sheets of 256 x 256 tiles, region r (speculartex2 G: the high nibble of the byte, u32(255 G + 0.5) >> 4) at column r % 4, row r / 4; the game reads them as a texture array, so keep filtering inside the tile (one mip level, the position held half a texel of it from the edge) or the tile edges pick up the neighbouring tile",
        "rule": "uv = UV0 * uv_scale; c = control sheet R, d = normal sheet RG * 2 - 1, mask = speculartex2 R; colour *= saturate(1 + strength.x * mask * (2c - 1)); tangent-space normal xy += strength.y * mask * d (before z is rebuilt). Where speculartex2 G straddles two regions the game samples both and averages.",
        "per_ped": per_ped_detail_json()
    });
    match write_detail_sheets(game_root, tdir, &slices) {
        Ok([n, c]) => {
            j["normal_sheet"] = rel(&n).into();
            j["control_sheet"] = rel(&c).into();
        }
        Err(e) => j["error"] = e.to_string().into(),
    }
    Some(j)
}

/// A skin spec map's blue (occlusion) as an occlusion PNG for glTF (which
/// reads red), next to it: `<stem>_occ.png`. `out` is the export root and
/// `spec` the spec map's path under it.
pub fn write_occlusion_png(out: &Path, spec: &str) -> Option<String> {
    let rel = spec.strip_suffix(".png")?.to_string() + "_occ.png";
    let dst = out.join(&rel);
    if !dst.exists() {
        let img = image::open(out.join(spec)).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let mut px = img.into_raw();
        for p in px.chunks_exact_mut(4) {
            let b = p[2];
            p[0] = b;
            p[1] = b;
            p[3] = 255;
        }
        crate::texture::save_png(&dst, &px, w, h).ok()?;
    }
    Some(rel)
}

/// The skin material's `fresnel` constant (`joaat("fresnel")`).
pub const FRESNEL_PARAM: &str = "b5fe3acb";
/// Alternate specular Fresnel constant (`joaat("specularfresnel")`).
pub const SPECULAR_FRESNEL_PARAM: &str = "27b9b2fa";

/// `KHR_materials_specular` factor for a skin `fresnel`: the game's F0 is
/// `0.04 * (1 + fresnel)` and glTF's is `0.04 * factor`. Clamped so F0 stays
/// within 0..1.
pub fn specular_factor(fresnel: f32) -> f32 {
    (1.0 + fresnel).clamp(0.0, 25.0)
}

/// PNG of a texture slot in a material's texture list.
fn slot_png<'a>(entries: &'a [Value], slot: &str) -> Option<&'a str> {
    entries.iter().find(|t| t["param_hash"] == slot).and_then(|t| t["png"].as_str())
}

/// The glTF fields of a skin material whose `speculartex` decoded:
/// metallic-roughness texture (G = roughness, metallic 0), roughness and
/// metallic factors, and `KHR_materials_specular`. Merged into `g`; the
/// raw maps go in `extras.skin_spec`. Not a skin shader, or no decoded
/// `speculartex`: nothing changes.
#[allow(clippy::too_many_arguments)]
pub fn apply_gltf(g: &mut Value, extras: &mut Value, shader_hash: &str, entries: &[Value], k: &SkinConsts, detail: Option<Value>, occlusion_png: Option<&str>, translucency_png: Option<&str>) {
    let fresnel = k.fresnel;
    if !is_skin_shader(shader_hash) {
        return;
    }
    let Some(spec) = slot_png(entries, SLOT_SPEC) else { return };
    let f = fresnel.unwrap_or(0.0);
    if !g["pbrMetallicRoughness"].is_object() {
        g["pbrMetallicRoughness"] = serde_json::json!({});
    }
    let pbr = &mut g["pbrMetallicRoughness"];
    pbr["metallicFactor"] = serde_json::json!(0.0);
    pbr["roughnessFactor"] = serde_json::json!(1.0);
    pbr["metallicRoughnessTexture"] = serde_json::json!({"uri": spec});
    if !g["extensions"].is_object() {
        g["extensions"] = serde_json::json!({});
    }
    // Avoid double-applying Fresnel when `KHR_materials_ior` is already set by
    // `material::apply_pbr_extensions` (glTF multiplies IOR F0 by `specularFactor`).
    if g["extensions"].get("KHR_materials_ior").is_none() {
        g["extensions"]["KHR_materials_specular"] = serde_json::json!({"specularFactor": specular_factor(f)});
    }
    let occ = k.occlusion.unwrap_or(0.0).clamp(0.0, 1.0);
    if let (true, Some(p)) = (occ > 0.0, occlusion_png) {
        g["occlusionTexture"] = serde_json::json!({"uri": p, "strength": occ});
    }
    if let Some(p) = translucency_png {
        g["extensions"]["KHR_materials_diffuse_transmission"] = serde_json::json!({
            "diffuseTransmissionFactor": 1.0,
            "diffuseTransmissionTexture": {"uri": p},
            "diffuseTransmissionColorFactor": [1.0, 1.0, 1.0],
            "diffuseTransmissionColorTexture": {"uri": p}
        });
    }
    extras["skin_spec"] = serde_json::json!({
        "speculartex": spec,
        "speculartex2": slot_png(entries, SLOT_SPEC2),
        "fresnel": fresnel,
        "f0": 0.04 * specular_factor(f),
        "albedo_window": {"lo": ALBEDO_LO, "hi": ALBEDO_HI, "srgb": [5, 20], "rule": "F0 *= saturate((max(r, g, b) of the linear albedo - lo) / (hi - lo))"},
        "occlusion": {"strength": k.occlusion, "png": if occ > 0.0 { occlusion_png } else { None }, "rule": "G-buffer occlusion = lerp(1, speculartex B, strength); the game's lighting: diffuse ambient x it, specular ambient x its fourth root, direct light not at all. Strength 0 = B unused (human body skin)"},
        "translucency": {
            "bias": k.translucency_bias,
            "profile": SKIN_DEFAULT.json(),
            "png": translucency_png,
            "rule": "t = saturate(speculartex R - bias) to a G-buffer target of its own; thickness s = lo + (hi - lo)(1 - t)^p (mm), per channel e = exp(-0.480898 s / d) with d the profile's radii (mm), T = (e^3 + 3e) / 4; per light the game adds 0.17182 x T x (2 + 0.75 / (1.25 + L.V)^1.5) x the light's colour and shadow to the diffuse light (no N.L). The profile a ped draws with is picked at run time (not traced): skin_default is taken",
            "gltf": "KHR_materials_diffuse_transmission from the png: RGB (sRGB) the colour of T (largest channel 1), alpha the factor 2 x 0.17182 x max(T) (the term without its angle part); absent where no pixel is translucent"
        },
        "detail": detail,
        "channels": {
            "speculartex": "R translucency mask, G roughness, B occlusion",
            "speculartex2": "R detail strength, G skin region (G * 16) for the engine detail atlases"
        },
        "gltf": "metallicRoughnessTexture = speculartex (G roughness; metallic 0, so B is not read), KHR_materials_specular.specularFactor = 1 + fresnel"
    });
}

/// `joaat("scleracolorvalue")`: base sclera tint RGB on `ped_standard_eye`.
pub const SCLERA_COLOR_PARAM: &str = "e2936aad";
/// Deep-red bloodshot sclera tint RGB (`0701602c`) blended by `speculartex2.B`.
pub const BLOODSHOT_COLOR_PARAM: &str = "0701602c";
/// Baseline sclera bloodshot intensity (`77df9bb4`, max'd with per-ped runtime weight).
pub const BLOODSHOT_MIN_PARAM: &str = "77df9bb4";
/// `joaat("eyewetness")`: scales `speculartex2.R` micro-detail roughness/normal strength.
pub const EYE_WETNESS_PARAM: &str = "e1691203";
/// Snell refraction ratio (`1 / 1.33`) used by `ped_standard_eye` cornea parallax.
pub const CORNEA_REFRACTION_ETA: f32 = 1.0 / 1.33;

/// Eye and tear-meniscus constants read from `ped_standard_eye*` / `ped_standard_eye_cap*`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EyeConsts {
    pub fresnel: Option<f32>,
    pub sclera_color: Option<[f32; 3]>,
    pub bloodshot_color: Option<[f32; 3]>,
    pub bloodshot_min: Option<f32>,
    pub eye_wetness: Option<f32>,
}

impl EyeConsts {
    pub fn of(consts: &[crate::drawable::ShaderConst]) -> EyeConsts {
        let one = |h: &str| consts.iter().find(|c| c.hash == h).and_then(|c| c.components()).and_then(|v| v.first().copied());
        let three = |h: &str| {
            consts
                .iter()
                .find(|c| c.hash == h)
                .and_then(|c| c.components())
                .filter(|v| v.len() >= 3)
                .map(|v| [v[0], v[1], v[2]])
        };
        EyeConsts {
            fresnel: one(FRESNEL_PARAM).or_else(|| one(SPECULAR_FRESNEL_PARAM)),
            sclera_color: three(SCLERA_COLOR_PARAM),
            bloodshot_color: three(BLOODSHOT_COLOR_PARAM),
            bloodshot_min: one(BLOODSHOT_MIN_PARAM),
            eye_wetness: one(EYE_WETNESS_PARAM),
        }
    }
}

/// For `ped_standard_eye_cap*`, `speculartex.R` is metalness and `speculartex.G`
/// is wetness roughness. Returns `Some("<stem>_mr.png")` packing `[255, G, R, 255]`
/// when any pixel has non-zero metalness (`R > 0`), else `None` (pure dielectric:
/// callers bind `speculartex` directly with `metallicFactor: 0.0`).
pub fn write_eye_cap_mr_png(out: &Path, spec: &str) -> Option<String> {
    let rel = spec.strip_suffix(".png")?.to_string() + "_eyecap_mr.png";
    let dst = out.join(&rel);
    let img = image::open(out.join(spec)).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    if !raw.chunks_exact(4).any(|p| p[0] > 0) {
        return None;
    }
    if !dst.exists() {
        let mut px = vec![0u8; raw.len()];
        for (dst_p, src_p) in px.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
            dst_p[0] = 255;
            dst_p[1] = src_p[1]; // roughness
            dst_p[2] = src_p[0]; // metalness
            dst_p[3] = 255;
        }
        crate::texture::save_png(&dst, &px, w, h).ok()?;
    }
    Some(rel)
}

/// Apply glTF PBR channels and verified shader metadata for `ped_standard_eye*`
/// and `ped_standard_eye_cap*` materials (`PS_DeferredPedTexturedNC` /
/// `PS_DeferredPedDecalTextured`).
pub fn apply_eye_gltf(
    g: &mut Value,
    extras: &mut Value,
    shader_hash: &str,
    entries: &[Value],
    k: &EyeConsts,
    eyecap_mr_png: Option<&str>,
) {
    if !is_eye_or_cap_shader(shader_hash) {
        return;
    }
    let Some(spec) = slot_png(entries, SLOT_SPEC) else { return };
    let f = k.fresnel.unwrap_or(0.0);
    let sf = specular_factor(f);
    if !g["pbrMetallicRoughness"].is_object() {
        g["pbrMetallicRoughness"] = serde_json::json!({});
    }
    let pbr = &mut g["pbrMetallicRoughness"];
    pbr["roughnessFactor"] = serde_json::json!(1.0);
    if is_eye_cap_shader(shader_hash) {
        if let Some(mr) = eyecap_mr_png {
            pbr["metallicFactor"] = serde_json::json!(1.0);
            pbr["metallicRoughnessTexture"] = serde_json::json!({"uri": mr});
        } else {
            pbr["metallicFactor"] = serde_json::json!(0.0);
            pbr["metallicRoughnessTexture"] = serde_json::json!({"uri": spec});
        }
    } else {
        // `ped_standard_eye*` samples only `speculartex.G` (roughness); R/B/A unread.
        pbr["metallicFactor"] = serde_json::json!(0.0);
        pbr["metallicRoughnessTexture"] = serde_json::json!({"uri": spec});
    }
    if !g["extensions"].is_object() {
        g["extensions"] = serde_json::json!({});
    }
    // Avoid double-applying Fresnel when `KHR_materials_ior` is already set by
    // `material::apply_pbr_extensions` (glTF multiplies IOR F0 by `specularFactor`).
    if g["extensions"].get("KHR_materials_ior").is_none() {
        g["extensions"]["KHR_materials_specular"] = serde_json::json!({"specularFactor": sf});
    }
    if is_eye_shader(shader_hash) {
        extras["eye_shader"] = serde_json::json!({
            "speculartex": spec,
            "speculartex2": slot_png(entries, SLOT_SPEC2),
            "fresnel": k.fresnel,
            "f0": 0.04 * sf,
            "cornea_refraction_eta": CORNEA_REFRACTION_ETA,
            "sclera_color": k.sclera_color,
            "bloodshot_color": k.bloodshot_color,
            "bloodshot_min": k.bloodshot_min,
            "eye_wetness": k.eye_wetness,
            "channels": {
                "diffusetex": "RGB eye albedo; A cornea dome height / iris mask (blend = saturate(2 * A), refraction active for A > 0.05)",
                "speculartex": "G roughness only (R/B/A unread)",
                "speculartex2": "R * eyewetness micro-detail mask, G * 16 detail region index, B sclera bloodshot vein mask"
            },
            "gltf": "metallicRoughnessTexture = speculartex (G roughness, metallic 0), KHR_materials_specular.specularFactor = 1 + fresnel (F0 = 0.02504 = cornea IOR 1.376 at fresnel -0.374)"
        });
    } else {
        extras["eye_cap_shader"] = serde_json::json!({
            "speculartex": spec,
            "speculartex2": slot_png(entries, SLOT_SPEC2),
            "metallic_roughness_png": eyecap_mr_png,
            "fresnel": k.fresnel,
            "f0": 0.04 * sf,
            "channels": {
                "diffusetex": "RGB tear-meniscus colour, A straight-alpha blend weight",
                "speculartex": "R metalness, G wetness roughness, B porosity/cavity",
                "speculartex2": "R micro-detail mask, G detail region index, B wetness mask"
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_hashes() {
        assert_eq!(KEY_SPEC, 396_276_810);
        assert_eq!(KEY_SPEC2, 1_291_067_124);
        // the wardrobe asset fields as the meta decoder names them (the
        // material id is the case-sensitive hash of `Material`)
        assert_eq!(field_name(crate::names::joaat_exact("Material")), "Material");
    }

    #[test]
    fn a_face_record_pairs_its_map_with_its_normal_map() {
        // as `Pso::to_json` gives a face record: the normal map (its guid) and the map
        let list = field_name(TEXTURES);
        let rec = json!({"guid": "2c820043ed0baac7", list.as_str(): [
            {"Key": KEY_FACE_MAP, "Item": "6efec26070052ff5"},
            {"Key": KEY_FACE_NORMAL, "Item": "2c820043ed0baac7"},
        ]});
        assert_eq!(record_face_map(&rec), Some((0x2c82_0043_ed0b_aac7, 0x6efe_c260_7005_2ff5)));
        // a skin record (the two spec maps) has none
        let skin = json!({list.as_str(): [{"Key": KEY_SPEC, "Item": "1"}, {"Key": KEY_SPEC2, "Item": "2"}]});
        assert_eq!(record_face_map(&skin), None);
        assert_eq!((KEY_FACE_NORMAL, KEY_FACE_MAP), (2_865_551_708, 2_063_268_609));
    }

    #[test]
    fn fresnel_hash() {
        assert_eq!(format!("{:08x}", crate::names::joaat_exact("fresnel")), FRESNEL_PARAM);
    }

    #[test]
    fn detail_tiles_of_the_human_table() {
        // Lucia's and Jason's region table: tile 16 + region
        let t = [0xE4E4_E4E4, 0xFFAA_5500, 0x5555_5555];
        let s = detail_slices(t, -1.0);
        assert_eq!(s, std::array::from_fn(|r| 16 + r as u32));
        assert_eq!(detail_slices(t, 3.0), [3; 16]);
    }

    #[test]
    fn albedo_window_bounds() {
        fn lin(c: f32) -> f32 {
            let c = c / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        }
        assert!((lin(5.0) - ALBEDO_LO).abs() < 1e-6);
        assert!((lin(20.0) - ALBEDO_HI).abs() < 1e-6);
        assert_eq!(albedo_window([0.0, 0.0, 0.001]), 0.0);
        assert_eq!(albedo_window([0.3, 0.2, 0.15]), 1.0);
        assert!((albedo_window([0.0, 0.004, 0.0]) - 0.4532).abs() < 1e-3);
    }

    #[test]
    fn skin_spec_becomes_gltf_channels() {
        let entries = vec![
            json!({"param_hash": SLOT_SPEC, "png": "textures/ttpf/a.png"}),
            json!({"param_hash": SLOT_SPEC2, "png": "textures/ttpf/b.png"}),
        ];
        let (mut g, mut x) = (json!({}), json!({}));
        let k = SkinConsts { fresnel: Some(-0.3), occlusion: Some(1.0), translucency_bias: Some(0.0) };
        apply_gltf(&mut g, &mut x, "210fbc6a", &entries, &k, None, Some("textures/ttpf/a_occ.png"), Some("textures/ttpf/a_sss.png"));
        assert_eq!(g["extensions"]["KHR_materials_diffuse_transmission"]["diffuseTransmissionTexture"]["uri"], "textures/ttpf/a_sss.png");
        assert_eq!(x["skin_spec"]["translucency"]["profile"]["name"], "skin_default");
        assert_eq!(g["occlusionTexture"]["uri"], "textures/ttpf/a_occ.png");
        assert_eq!(g["occlusionTexture"]["strength"], 1.0);
        assert_eq!(g["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"], "textures/ttpf/a.png");
        assert_eq!(g["pbrMetallicRoughness"]["metallicFactor"], 0.0);
        assert_eq!(g["pbrMetallicRoughness"]["roughnessFactor"], 1.0);
        let f = g["extensions"]["KHR_materials_specular"]["specularFactor"].as_f64().unwrap();
        assert!((f - 0.7).abs() < 1e-6);
        assert_eq!(x["skin_spec"]["speculartex2"], "textures/ttpf/b.png");
        // other shaders, and skin without a decoded speculartex, are left alone
        let (mut g2, mut x2) = (json!({}), json!({}));
        apply_gltf(&mut g2, &mut x2, "deadbeef", &entries, &SkinConsts { fresnel: None, ..Default::default() }, None, None, None);
        apply_gltf(&mut g2, &mut x2, "210fbc6a", &entries[1..], &SkinConsts { fresnel: None, ..Default::default() }, None, None, None);
        assert_eq!(g2, json!({}));
        assert_eq!(x2, json!({}));

        // ped_standard_head (`379efcef`) uses the same skin PBR pipeline
        let (mut gh, mut xh) = (json!({}), json!({}));
        apply_gltf(&mut gh, &mut xh, "379efcef", &entries, &k, None, None, Some("textures/ttpf/a_sss.png"));
        assert_eq!(gh["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"], "textures/ttpf/a.png");
        assert_eq!(gh["extensions"]["KHR_materials_diffuse_transmission"]["diffuseTransmissionTexture"]["uri"], "textures/ttpf/a_sss.png");
    }

    #[test]
    fn eye_and_head_shader_hashes_match_joaat() {
        for (&h, &name) in HEAD_SHADERS.iter().zip(&["ped_standard_head", "ped_standard_lod_head"]) {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), h, "{name}");
            assert!(is_skin_shader(h));
        }
        for (&h, &name) in EYE_SHADERS.iter().zip(&["ped_standard_eye", "ped_standard_eye_emissive", "ped_standard_eye_retroreflect"]) {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), h, "{name}");
            assert!(is_eye_shader(h));
            assert!(is_eye_or_cap_shader(h));
        }
        for (&h, &name) in EYE_CAP_SHADERS.iter().zip(&["ped_standard_eye_cap_decal", "ped_standard_eye_cap"]) {
            assert_eq!(format!("{:08x}", crate::meta7a::joaat(name)), h, "{name}");
            assert!(is_eye_cap_shader(h));
            assert!(is_eye_or_cap_shader(h));
        }
        assert_eq!(format!("{:08x}", crate::meta7a::joaat("scleracolorvalue")), SCLERA_COLOR_PARAM);
        assert_eq!(format!("{:08x}", crate::meta7a::joaat("eyewetness")), EYE_WETNESS_PARAM);
    }

    #[test]
    fn apply_eye_gltf_emits_cornea_roughness_and_fresnel() {
        let entries = vec![
            json!({"param_hash": SLOT_SPEC, "png": "textures/ttpf/eye_spec.png"}),
            json!({"param_hash": SLOT_SPEC2, "png": "textures/ttpf/eye_spec2.png"}),
        ];
        let k = EyeConsts {
            fresnel: Some(-0.374),
            sclera_color: Some([1.0, 0.858, 0.858]),
            bloodshot_color: Some([0.4117, 0.0, 0.0]),
            bloodshot_min: Some(0.0),
            eye_wetness: Some(0.0),
        };
        let (mut g, mut x) = (json!({}), json!({}));
        apply_eye_gltf(&mut g, &mut x, "89a1cf72", &entries, &k, None);
        assert_eq!(g["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"], "textures/ttpf/eye_spec.png");
        assert_eq!(g["pbrMetallicRoughness"]["metallicFactor"], 0.0);
        assert_eq!(g["pbrMetallicRoughness"]["roughnessFactor"], 1.0);
        let sf = g["extensions"]["KHR_materials_specular"]["specularFactor"].as_f64().unwrap();
        assert!((sf - 0.626).abs() < 1e-5, "sf={sf}");
        let f0 = x["eye_shader"]["f0"].as_f64().unwrap();
        assert!((f0 - 0.02504).abs() < 1e-4, "cornea IOR 1.376 F0={f0}");
        assert_eq!(x["eye_shader"]["sclera_color"], json!([1.0f32, 0.858f32, 0.858f32]));

        // Eye cap decal with packed metal/roughness PNG sets metallicFactor = 1.0
        let (mut gc, mut xc) = (json!({}), json!({}));
        apply_eye_gltf(&mut gc, &mut xc, "0b220a0d", &entries, &EyeConsts::default(), Some("textures/ttpf/eye_spec_eyecap_mr.png"));
        assert_eq!(gc["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"], "textures/ttpf/eye_spec_eyecap_mr.png");
        assert_eq!(gc["pbrMetallicRoughness"]["metallicFactor"], 1.0);
        assert!(xc["eye_cap_shader"].is_object());

        // When KHR_materials_ior is already populated (from specularfresnel), do not also
        // emit KHR_materials_specular or glTF would double-apply the F0 reduction.
        let mut g_ior = json!({"extensions": {"KHR_materials_ior": {"ior": 1.376}}});
        let mut x_ior = json!({});
        apply_eye_gltf(&mut g_ior, &mut x_ior, "89a1cf72", &entries, &k, None);
        assert!(g_ior["extensions"].get("KHR_materials_specular").is_none());
        assert_eq!(g_ior["extensions"]["KHR_materials_ior"]["ior"], 1.376);
    }

    #[test]
    fn per_ped_detail_is_one_up_close() {
        let j = per_ped_detail_json();
        assert_eq!(j["record"], "3b316b01");
        assert_eq!(j["strength"]["close_up"], 1.0);
        assert_eq!(j["normal_blend"]["close_up"], 1.0);
    }

    #[test]
    fn skin_default_profile() {
        let d = SKIN_DEFAULT.radii();
        assert!((d[0] - 1.5).abs() < 1e-6);
        assert!((d[1] - 1.5 * (33.0f32 / 255.0).powi(2)).abs() < 1e-6);
        assert!((d[2] - 1.5 * (13.0f32 / 255.0).powi(2)).abs() < 1e-6);
        assert!((SKIN_DEFAULT.thickness(1.0) - 0.5).abs() < 1e-6);
        assert!((SKIN_DEFAULT.thickness(0.0) - 40.0).abs() < 1e-4);
        // thin skin passes red, next to no green or blue; thick skin passes nothing
        let t = SKIN_DEFAULT.transmittance(1.0);
        let e = (-0.480898f32 * 0.5 / 1.5).exp();
        assert!((t[0] - 0.25 * (e * e * e + 3.0 * e)).abs() < 1e-6);
        assert!(t[1] < 1e-3 && t[2] < 1e-3);
        assert!(SKIN_DEFAULT.transmittance(0.0)[0] < 1e-5);
    }

    #[test]
    fn shared_colour_maps_are_left_out() {
        let mats = BTreeMap::from([(10, [1, 2]), (11, [3, 4]), (12, [5, 6])]);
        // 1 -> one material (twice), 2 -> two materials, 3 -> a material without spec maps
        let (by, n) = link([(1, 10), (1, 10), (2, 11), (2, 12), (3, 99)].into_iter(), &mats);
        assert_eq!(by, BTreeMap::from([(1, 10)]));
        assert_eq!(n, 1);
    }

    #[test]
    fn template_inheritance_resolves_missing_head_materials() {
        let k_params = field_name(0xebac_f18c);
        let k_param = field_name(0x3ead_dcd7);
        let k_asset = field_name(0xe7cb_9e1b);
        let k_albedo = field_name(0xead7_33fc);
        let k_mat = field_name(crate::names::joaat_exact("Material"));
        let param_base = 0x44e2_1c90u64;

        // Base template (kit 0x100) defines Material without an Albedo
        let base_item = json!({
            "KitName": 0x100u64,
            "TemplateName": 0u64,
            k_params.as_str(): [{
                k_param.as_str(): param_base,
                k_asset.as_str(): { k_albedo.as_str(): "0", k_mat.as_str(): "1111" }
            }]
        });
        // Intermediate template (kit 0x200 -> TemplateName 0x100)
        let mid_item = json!({
            "KitName": 0x200u64,
            "TemplateName": 0x100u64,
            k_params.as_str(): []
        });
        // Child face preset (TemplateName 0x200, Albedo set, Material = 0 -> inherits 0x1111)
        let child_item = json!({
            "KitName": 0x300u64,
            "TemplateName": 0x200u64,
            k_params.as_str(): [{
                k_param.as_str(): param_base,
                k_asset.as_str(): { k_albedo.as_str(): "aaaa", k_mat.as_str(): "0" }
            }]
        });
        let mut td = TemplateData::default();
        walk_item_templates(&base_item, &mut td);
        walk_item_templates(&mid_item, &mut td);
        walk_item_templates(&child_item, &mut td);

        let parents: std::collections::HashMap<u32, u32> = td.parents.into_iter().collect();
        let mut kit_mats: std::collections::HashMap<(u32, u32), std::collections::BTreeSet<u64>> = std::collections::HashMap::new();
        for (k, p, m) in td.kit_mats {
            kit_mats.entry((k, p)).or_default().insert(m);
        }
        assert_eq!(td.pending, vec![(0xaaaa, 0x200, param_base as u32)]);
        assert_eq!(resolve_template_material(0x200, param_base as u32, &parents, &kit_mats), Some(0x1111));
        // Conflicting template materials safely return None
        kit_mats.entry((0x100, param_base as u32)).or_default().insert(0x2222);
        assert_eq!(resolve_template_material(0x200, param_base as u32, &parents, &kit_mats), None);
    }

    #[test]
    fn material_records_give_their_spec_pair() {
        // a record as `Pso::to_json` writes it (the female upper-body skin's)
        let k = field_name(TEXTURES);
        let rec = json!({"_struct": "28689f25", "guid": "79a6a00eabdb393e", k.clone(): [
            {"Item": "603b8715c4624666", "Key": KEY_SPEC, "_struct": "00000103"},
            {"Item": "79e9d1c0a266e986", "Key": KEY_SPEC2, "_struct": "00000103"},
        ]});
        let colour = json!({"_struct": "28689f25", "guid": "1111111111111111", k: [{"Item": "2222222222222222", "Key": 2_063_268_609u32}]});
        let doc = json!({"root": null, "objects": {"e532cef000000101": [{"93c495af": [{"Item": rec, "Key": "79a6a00eabdb393e"}, {"Item": colour, "Key": "1111111111111111"}]}]}});
        let mut out = Vec::new();
        walk_materials(&doc, &mut out);
        assert_eq!(out, vec![(0x79a6_a00e_abdb_393e, [0x603b_8715_c462_4666, 0x79e9_d1c0_a266_e986])]);
    }

    #[test]
    fn wardrobe_assets_link_albedo_to_material() {
        let asset = |a: &str, m: &str| json!({"_struct": "147fdab5", field_name(0xead7_33fc): a, field_name(crate::names::joaat_exact("Material")): m, "Normal": "9d337dabca636906"});
        let item = json!({"states": [{"Asset": asset("cb95198f8a74cb70", "79a6a00eabdb393e")}, {"Asset": asset("f108653387cdfddd", "0000000000000000")}]});
        let mut out = Vec::new();
        walk_assets(&item, &mut out);
        assert_eq!(out, vec![(0xcb95_198f_8a74_cb70, 0x79a6_a00e_abdb_393e)]);
        let mut t = SkinSpec::default();
        t.materials.insert(0x79a6_a00e_abdb_393e, [1, 2]);
        t.by_albedo.insert(0xcb95_198f_8a74_cb70, 0x79a6_a00e_abdb_393e);
        assert_eq!(t.of_albedo(0xcb95_198f_8a74_cb70), Some(Spec { material: 0x79a6_a00e_abdb_393e, spec: 1, spec2: 2 }));
        assert_eq!(t.of_albedo(5), None);
    }

    #[test]
    fn detail_normal_and_control_bake_match_shader_and_average_region_boundaries() {
        // Region 0 normal tile tilts +X (+0.5 -> R=191, G=128); Region 1 tilts +Y (+0.5 -> R=128, G=191).
        let flat_tile = DetailNormalTile::from_rgba(4, 4, &[128, 128, 255, 255].repeat(16));
        let reg0_tile = DetailNormalTile::from_rgba(4, 4, &[191, 128, 255, 255].repeat(16));
        let reg1_tile = DetailNormalTile::from_rgba(4, 4, &[128, 191, 255, 255].repeat(16));
        let mut ntiles: [&DetailNormalTile; 16] = [&flat_tile; 16];
        ntiles[0] = &reg0_tile;
        ntiles[1] = &reg1_tile;

        // 4x2 speculartex2: left half (x=0,1) region 0 (G=0x05), right half (x=2,3) region 1 (G=0x15),
        // top row R=255 (mask=1), bottom row R=0 (mask=0).
        let mut spec2 = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let o = (y * 4 + x) * 4;
                spec2[o] = if y == 0 { 255 } else { 0 };
                spec2[o + 1] = if x < 2 { 0x05 } else { 0x15 };
                spec2[o + 3] = 255;
            }
        }
        let cfg = DetailConfig {
            slices: std::array::from_fn(|r| 16 + r as u32),
            strength: [0.8, 0.6],
            uv_scale: [1.0, 1.0],
            forced_slice: -1.0,
        };
        let base_nrm = [128u8, 128, 255, 255].repeat(4 * 2);
        // Upscale 4x2 -> 8x4 via 2x multiplier (`target_res=2`) to verify boundary averaging between x=3 (reg 0) and x=4 (reg 1).
        let (tw, th, baked_n) = bake_detail_normal_with(&base_nrm, 4, 2, &spec2, 4, 2, &cfg, &ntiles, 2).unwrap();
        assert_eq!((tw, th), (8, 4));
        // Pure region 0 at top-left (x=0, y=0): R tilted right (~128 + 0.6 * 0.5 * 127.5 ~= 166), G flat (~128)
        let p0 = &baked_n[0..4];
        assert!(p0[0] >= 160 && p0[0] <= 172, "reg0 R={}", p0[0]);
        assert!((p0[1] as i32 - 128).abs() <= 2, "reg0 G={}", p0[1]);
        assert!(p0[2] > 235 && p0[2] < 254, "rebuilt unit Z={}", p0[2]);
        // Pure region 1 at top-right (x=7, y=0): R flat (~128), G tilted (~166)
        let p1 = &baked_n[7 * 4..7 * 4 + 4];
        assert!((p1[0] as i32 - 128).abs() <= 2, "reg1 R={}", p1[0]);
        assert!(p1[1] >= 160 && p1[1] <= 172, "reg1 G={}", p1[1]);
        // Boundary pixel at (x=3, y=0) straddles reg 0 & reg 1: 0.5 average tilts BOTH X and Y equally (~147)
        let pb = &baked_n[3 * 4..3 * 4 + 4];
        assert!(pb[0] >= 142 && pb[0] <= 152 && pb[1] >= 142 && pb[1] <= 152, "boundary RG=({}, {})", pb[0], pb[1]);
        // Zero-mask bottom row (y=3): stays flat [128, 128, 255]
        let pm0 = &baked_n[(3 * 8) * 4..(3 * 8) * 4 + 4];
        assert_eq!(&pm0[0..3], &[128, 128, 255]);

        // Control pass: reg 0 dark pore (R=0 -> 2c-1 = -1 -> factor = 1 - 0.8 = 0.2), reg 1 neutral (R=255 -> clamped to 1.0).
        let c_neutral = DetailControlTile::from_rgba(4, 4, &[128, 128, 128, 255].repeat(16));
        let c_dark = DetailControlTile::from_rgba(4, 4, &[0, 0, 0, 255].repeat(16));
        let c_bright = DetailControlTile::from_rgba(4, 4, &[255, 255, 255, 255].repeat(16));
        let mut ctiles: [&DetailControlTile; 16] = [&c_neutral; 16];
        ctiles[0] = &c_dark;
        ctiles[1] = &c_bright;
        let base_rgb = [200u8, 160, 140, 255].repeat(4 * 2);
        let (cw, ch, baked_c) = bake_detail_control_with(&base_rgb, 4, 2, &spec2, 4, 2, &cfg, &ctiles, 2).unwrap();
        assert_eq!((cw, ch), (8, 4));
        // Reg 0 (x=0, y=0): darkened significantly in linear space (~200 -> ~99 sRGB)
        assert!(baked_c[0] < 120 && baked_c[0] > 80, "reg0 darkened R={}", baked_c[0]);
        // Reg 1 (x=7, y=0): clamped to <= 1.0, never brightens above base 200
        assert_eq!(baked_c[7 * 4], 200);
        // Zero-mask bottom row (y=3): completely unchanged
        assert_eq!(&baked_c[(3 * 8) * 4..(3 * 8) * 4 + 3], &[200, 160, 140]);
    }

    #[test]
    fn head_matc_overlay_preserves_identity_and_applies_contrast_at_4x() {
        // Exact Photoshop Overlay identity at b = 0.5 for both dark (<0.5) and bright (>=0.5) channels.
        for c in [0.0f32, 0.15, 0.499, 0.5, 0.75, 1.0] {
            assert!((photoshop_overlay_channel(c, 0.5) - c).abs() < 1e-6, "c={c}");
        }
        assert!(photoshop_overlay_channel(0.3, 0.25) < 0.3);
        assert!(photoshop_overlay_channel(0.3, 0.75) > 0.3);
        assert!(photoshop_overlay_channel(0.7, 0.25) < 0.7);
        assert!(photoshop_overlay_channel(0.7, 0.75) > 0.7);

        // 2x4 base upscaled 4x -> 8x16 with B=0 (dark cavity), B=128 (~0.5 identity), B=255 (bright ridge).
        let base_rgb = [180u8, 140, 120, 255].repeat(2 * 4);
        let mut matc = vec![0u8; 2 * 4 * 4];
        for y in 0..4 {
            for x in 0..2 {
                let b = match y {
                    0 => 0u8,
                    1 | 2 => 128u8,
                    _ => 255u8,
                };
                let o = (y * 2 + x) * 4;
                matc[o..o + 4].copy_from_slice(&[200, 100, b, 255]);
            }
        }
        let (tw, th, baked) = bake_head_matc_overlay_with(&base_rgb, 2, 4, &matc, 2, 4, 4).unwrap();
        assert_eq!((tw, th), (8, 16));
        // Top row (B=0): darkened substantially (2 * c * 0 = 0 for linear < 0.5).
        assert!(baked[0] < 40, "dark cavity R={}", baked[0]);
        // Middle row (y=6, B=128 ~ 0.502): near-exact identity (within +-1 sRGB code).
        let mid = &baked[(6 * 8 + 4) * 4..(6 * 8 + 4) * 4 + 3];
        assert!((mid[0] as i32 - 180).abs() <= 1 && (mid[1] as i32 - 140).abs() <= 1 && (mid[2] as i32 - 120).abs() <= 1, "mid={mid:?}");
        // Bottom row (y=15, B=255): brightened substantially above base [180, 140, 120].
        let bot = &baked[(15 * 8 + 4) * 4..(15 * 8 + 4) * 4 + 3];
        assert!(bot[0] > 220 && bot[1] > 180 && bot[2] > 160, "bot={bot:?}");
    }
}

/// Keys of a face's material record (1,644 records hold just these two):
/// the face's normal map (the record's own guid; 893 of them are normal
/// maps of the head-skin table's faces) and a map of the same size whose
/// channels are not decoded (`FACE_MAP_ROLE`).
pub const KEY_FACE_NORMAL: u32 = 0xaacc_d95c;
pub const KEY_FACE_MAP: u32 = 0x7afa_fb01;
/// What the export says of the face map (the material slot `7afafb01`,
/// decoded as `ped_standard_head` slot 0 `materialctexture`).
pub const FACE_MAP_ROLE: &str = "ped_standard_head materialctexture (record key 7afafb01, paired with face normal aaccd95c), linear: R/G SSS/cavity modulation mask, B Photoshop Overlay micro-cavity contrast on diffusetex (0.5 = identity)";
const FACE_MAPS_VERSION: u32 = 1;

/// The (face normal map, face map) pair of one material record, when
/// its keyed texture list has both.
pub fn record_face_map(rec: &Value) -> Option<(u64, u64)> {
    let (mut normal, mut map) = (0, 0);
    for e in rec[field_name(TEXTURES).as_str()].as_array().into_iter().flatten() {
        match e["Key"].as_u64().map(|k| k as u32) {
            Some(KEY_FACE_NORMAL) => normal = hex(&e["Item"]),
            Some(KEY_FACE_MAP) => map = hex(&e["Item"]),
            _ => {}
        }
    }
    (normal != 0 && map != 0).then_some((normal, map))
}

fn walk_face_maps(v: &Value, out: &mut Vec<(u64, u64)>) {
    match v {
        Value::Object(o) => {
            if o.get("_struct").and_then(Value::as_str).is_some_and(|s| s.ends_with(&format!("{MATERIAL:08x}"))) {
                out.extend(record_face_map(v));
            }
            o.values().for_each(|x| walk_face_maps(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| walk_face_maps(x, out)),
        _ => {}
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FaceMaps {
    version: u32,
    /// Face normal map -> the undecoded face map its record pairs it with.
    maps: BTreeMap<u64, u64>,
}

/// The undecoded face map of each face normal map (`KEY_FACE_MAP`),
/// from packs.rpf's material assets; built on first use and cached as
/// `<work>/index/face_maps.json` (apart from `skin_spec.json`, so that
/// builds without it keep their cache).
pub fn face_maps(game_root: &Path) -> Result<&'static BTreeMap<u64, u64>, String> {
    static T: crate::names::WorkCache<FaceMaps> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("face_maps.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<FaceMaps>(&b) {
                if t.version == FACE_MAPS_VERSION && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
        let packs = game_root.join("packs.rpf");
        let found: Vec<(u64, u64)> = ix
            .entries
            .par_iter()
            .filter(|e| e.kind == crate::classify::Kind::Pso)
            .flat_map(|e| {
                let mut out = Vec::new();
                if let Some(p) = crate::scan::read_entry(&packs, e).ok().and_then(|d| crate::pso::parse(&d)) {
                    if p.structs.contains_key(&MATERIAL) {
                        walk_face_maps(&p.to_json(), &mut out);
                    }
                }
                out
            })
            .collect();
        let mut t = FaceMaps { version: FACE_MAPS_VERSION, ..Default::default() };
        for (a, m) in found {
            t.maps.entry(a).or_insert(m);
        }
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
    .map(|t| &t.maps)
}
