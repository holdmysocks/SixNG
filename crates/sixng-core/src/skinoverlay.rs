//! Ped skin overlays (`data.rpf` appearance library PSO, `skinLayers`):
//! anatomical pigmentation (areolae, genital tinting), freckles, moles, scars,
//! blemishes, and bodypaint layered live on `ped_standard_skin` /
//! `ped_standard_head` in `TEXCOORD_2` UV space.
//!
//! Wardrobe items and variations name overlay presets (`8a641355`) via
//! property tag [`TAG`] (`0x3719_2355`). Each preset targets a body zone
//! (`229ac1bf`: `0` = head, `1` = upper body + nipples, `2` = lower body +
//! genitals) and holds enabled layer entries (`9b5a0392`) referencing an
//! overlay layer (`aa690696`: mask texture + mode `e05dc473`) and a tiled
//! overlay material (`18a74dd2`: tile texture, tangent normal `ee3ef19c`,
//! UV scale/offset/rotation, chromophore deltas, 3-stop gradient inks).
//!
//! Colour & shading match `PS_DeferredPedTexturedNC` (`ped_standard_skin` /
//! `ped_standard_head`):
//! - `Mask` is sampled on `TEXCOORD_2` (clamped); `tile` and tangent `normal`
//!   are sampled on wrapped `rot(uv2) * scale + offset`.
//! - **Modes 4 & 5** (chromophore shifts, including areola pigmentation):
//!   multiply linear skin diffuse by the ratio from the retail `32 × 16 × 16`
//!   `R16G16B16A16_FLOAT` 3D LUT `skinalbedolut` (`textures.rpf`), whose axes
//!   are `U = saturate(2 * melanin)`, `V = saturate(melanin_blend)`
//!   (pheomelanin → eumelanin), `W = saturate(hemoglobin)`.
//! - **Mode 6** (RGBA or 3-stop gradient tint + normal, including genital
//!   pigmentation, moles, freckles, scars): multiplies or blends the decoded
//!   colour (`tile.rgb^2` or 3-channel `0xAAVVSSHH` HSV stops when `02e58abf`
//!   is set) with `mix(1, albedo, tintAmount)`.
//! - **Modes 2 & 3** (single-RGBA tint) and **Mode 8** (opaque bodypaint):
//!   composite with their respective tint/opaque blend rules.
//!
//! Built once from `data.rpf` and cached as `<work>/index/skin_overlays.json`.

use crate::meta7a::field_name;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Wardrobe property tag key (`PropertyTags` / `12f85293`) whose u32 values
/// name skin-overlay presets (`8a641355`) or preset groups (`f2cbcb23`).
pub const TAG: u32 = 0x3719_2355;
/// Wardrobe numeric property key (`9a289423`) whose integer percentages
/// (`0..=100`) scale the opacity of the item's skin-overlay presets.
pub const OPACITY_KEY: u32 = 0xae94_7435;

/// Struct hash (low 32 bits) of a skin-overlay preset (`047633d98a641355`).
pub const PRESET: u32 = 0x8a64_1355;
/// Struct hash of a preset group (`05efff29f2cbcb23`).
pub const PRESET_GROUP: u32 = 0xf2cb_cb23;
/// Struct hash of a skin-overlay layer (`5371d339aa690696`).
pub const LAYER: u32 = 0xaa69_0696;
/// Struct hash of a skin-overlay tiled material (`322dfbfa18a74dd2`).
pub const TILE_MAT: u32 = 0x18a7_4dd2;
/// Struct hash of the appearance library base skin chromophore profile (`f0616cf224526cbf`).
pub const SKIN_BASE: u32 = 0x2452_6cbf;
/// Struct hash of the skin tone record (`8a7e7db827a7a4ef`).
pub const SKIN_TONE: u32 = 0x27a7_a4ef;

const VERSION: u32 = 3;
/// Bake algorithm version mixed into [`fingerprint`] so changes to compositing
/// math refresh baked `*_skinov_<fp>.png` caches without rebuilding
/// `<work>/index/skin_overlays.json` when the JSON schema is unchanged.
const BAKE_VERSION: u32 = 8;

fn one_f32() -> f32 {
    1.0
}

/// Default skin chromophore triple `[melanin, melanin_blend, hemoglobin]`
/// (light-medium baseline when an outfit carries no `SKIN_TONE_TAG`).
pub const DEFAULT_CHROMOPHORE: [f32; 3] = [0.134, 0.5, 0.102];

/// One flattened skin-overlay layer ready for offline CPU baking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayLayer {
    /// Overlay pipeline mode (`e05dc473`: 0..9).
    pub mode: u8,
    /// Layer slot index (`d467ec33`).
    pub slot: u8,
    /// Outer preset-layer opacity (`9b5a0392.opacity`).
    pub opacity: f32,
    /// Inner material opacity (`18a74dd2.1b4c7b84`).
    pub layer_opacity: f32,
    /// Mask texture hash (0 when disabled; sampled on `TEXCOORD_2`, clamped).
    pub mask: u64,
    /// Tile texture hash (0 when disabled; sampled on transformed `TEXCOORD_2`, wrapped).
    pub tile: u64,
    /// Tangent-space normal texture hash (`ee3ef19c`, 0 when disabled).
    pub normal: u64,
    /// Tile UV scale, offset, and rotation in degrees (`upassengerNormals`).
    pub scale: [f32; 2],
    pub offset: [f32; 2],
    pub rotation_deg: f32,
    /// Mask multiplier (`aa690696.saturation`, default `1.0`).
    #[serde(default = "one_f32")]
    pub mask_scale: f32,
    /// Tile multiplier (`18a74dd2.saturation`, default `1.0`; desat on Mode 0).
    #[serde(default = "one_f32")]
    pub tile_scale: f32,
    /// Legacy alias kept for JSON compatibility (`pow_exp` = `9a39b1a3`).
    #[serde(default = "one_f32")]
    pub pow_exp: f32,
    /// Erosion/threshold bias & exponent (`aa690696.8ee22d6b` / `9a39b1a3`).
    pub w_bias: f32,
    pub w_scale: f32,
    /// Chromophore shifts `[Δmelanin (c4aa266e), Δmelanin_blend (a26a90a6), Δhemoglobin (ec8428de)]`.
    pub delta_chromo: [f32; 3],
    /// Tangent normal strength (`18a74dd2.9c9664f5`).
    pub normal_strength: f32,
    /// Mode 6 `flags & 2` (`18a74dd2.02e58abf`): 3-channel 3-stop HSV gradient tint.
    pub use_gradient: bool,
    /// Mode 2/3/8 RGBA8 tint word (`18a74dd2.tint`, `0xAABBGGRR` or `0xAARRGGBB`).
    pub tint: u32,
    /// Multiply-vs-replace skin albedo factor (`18a74dd2.tintAmount`).
    pub tint_amount: f32,
    /// Mode 6 3-stop HSV ink words (`0xAAVVSSHH`: `[368c8ac3, b69e0ae8, ec69767e]`).
    pub inks: [u32; 3],
    /// Mode 6 3-stop gradient dark/bright range (`darkRange`, `brightRange`).
    pub dark_range: f32,
    pub bright_range: f32,
    /// Optional threshold cut (`aa690696.useThreshold`).
    #[serde(default)]
    pub use_threshold: bool,
    /// Mask-only normal weighting flag (`18a74dd2.cef61f40` -> shader `flags & 1`).
    /// When `false` (default), tiled normal layers weight perturbations by the
    /// full tile-shaped layer weight `wt`; when `true`, they weight by `opacity * m`.
    #[serde(default)]
    pub normal_mask_only: bool,
}

/// One skin-overlay preset (`8a641355`): target body zone and enabled layers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayPreset {
    /// Body zone (`229ac1bf`: 0 = head, 1 = upper body + nipples, 2 = lower body + genitals).
    pub zone: u8,
    pub layers: Vec<OverlayLayer>,
}

/// Cached appearance-library skin-overlay catalogue (`<work>/index/skin_overlays.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Table {
    version: u32,
    /// Preset name hash (8-char lowercase hex) -> preset.
    pub presets: BTreeMap<String, OverlayPreset>,
    /// Preset group name hash (8-char lowercase hex) -> `[(preset_hex, opacity)]`.
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<(String, f32)>>,
    /// Skin tone name hash (8-char lowercase hex) -> `[melanin, melanin_blend, hemoglobin]`.
    #[serde(default)]
    pub skin_tones: BTreeMap<String, [f32; 3]>,
}

fn tex_ref_hash(m: &Value) -> u64 {
    const ENABLE: u32 = 0x9105_3a31;
    let enabled = m
        .get(field_name(ENABLE))
        .or_else(|| m.get("91053a31"))
        .or_else(|| m.get("enable"))
        .and_then(Value::as_bool)
        == Some(true);
    if !enabled {
        return 0;
    }
    m["name"].as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0)
}

fn f32_field(v: &Value, key: &str, hash: u32, default: f32) -> f32 {
    v.get(key)
        .or_else(|| v.get(field_name(hash)))
        .or_else(|| v.get(&format!("{hash:08x}")))
        .and_then(Value::as_f64)
        .map_or(default, |x| x as f32)
}

fn u32_field(v: &Value, key: &str, hash: u32, default: u32) -> u32 {
    v.get(key)
        .or_else(|| v.get(field_name(hash)))
        .or_else(|| v.get(&format!("{hash:08x}")))
        .and_then(Value::as_u64)
        .map_or(default, |x| x as u32)
}

fn bool_field(v: &Value, key: &str, hash: u32, default: bool) -> bool {
    v.get(key)
        .or_else(|| v.get(field_name(hash)))
        .or_else(|| v.get(&format!("{hash:08x}")))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn uv_xform(v: &Value) -> ([f32; 2], [f32; 2], f32) {
    let u = v.get("upassengerNormals").or_else(|| v.get(field_name(0x7051_a291))).unwrap_or(&Value::Null);
    let pair = |k: &str, hash: u32, def: f32| -> [f32; 2] {
        let a = u
            .get(k)
            .or_else(|| u.get(field_name(hash)))
            .or_else(|| u.get(&format!("{hash:08x}")))
            .and_then(Value::as_array);
        let x = a.and_then(|a| a.first()).and_then(Value::as_f64).map_or(def, |v| v as f32);
        let y = a.and_then(|a| a.get(1)).and_then(Value::as_f64).map_or(def, |v| v as f32);
        [x, y]
    };
    let rot = u.get("rotation").and_then(Value::as_f64).map_or(0.0, |v| v as f32);
    (pair("scale", 0x993e_0367, 1.0), pair("offset", 0xa13c_79ef, 0.0), rot)
}

fn compose_uv_xform(
    a: ([f32; 2], [f32; 2], f32),
    b: ([f32; 2], [f32; 2], f32),
) -> ([f32; 2], [f32; 2], f32) {
    ([a.0[0] * b.0[0], a.0[1] * b.0[1]], [a.1[0] + b.1[0], a.1[1] + b.1[1]], a.2 + b.2)
}

fn read_inks(v: &Value) -> ([u32; 3], f32, f32) {
    let i0 = u32_field(v, "368c8ac3", 0x368c_8ac3, 0);
    let i1 = u32_field(v, "b69e0ae8", 0xb69e_0ae8, 0);
    let i2 = u32_field(v, "ec69767e", 0xec69_767e, 0);
    let dr = f32_field(v, "darkRange", 0x0f87_2c41, 0.10);
    let br = f32_field(v, "brightRange", 0x5c36_3271, 0.55);
    ([i0, i1, i2], dr, br)
}

impl Table {
    /// Populate skin-overlay presets, groups, and skin-tone chromophores from a
    /// decoded appearance-library PSO (`Pso::to_json`).
    pub fn add(&mut self, pso_json: &Value) {
        let of = |s: u32| {
            let end = format!("{s:08x}");
            pso_json["objects"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(move |(k, _)| k.ends_with(&end))
                .flat_map(|(_, v)| v.as_array().into_iter().flatten())
        };

        // 1. Base skin chromophores (24526cbf) and per-tone offsets (27a7a4ef).
        let mut bases: HashMap<u32, [f32; 3]> = HashMap::new();
        for b in of(SKIN_BASE) {
            let Some(name) = b["name"].as_u64() else { continue };
            let c = &b["d3b0dc1f"];
            let mel = f32_field(c, "56e18aa8", 0x56e1_8aa8, 0.134);
            let blend = f32_field(c, "ca2645cc", 0xca26_45cc, 0.5);
            let hem = f32_field(c, "d0f032b0", 0xd0f0_32b0, 0.102);
            bases.insert(name as u32, [mel, blend, hem]);
        }
        for t in of(SKIN_TONE) {
            let Some(name) = t["name"].as_u64() else { continue };
            let base_id = u32_field(t, "ec99182d", 0xec99_182d, 0);
            let base = bases.get(&base_id).copied().unwrap_or(DEFAULT_CHROMOPHORE);
            let o = t
                .get("offsets")
                .or_else(|| t.get(field_name(0xd293_61d0)))
                .or_else(|| t.get("d29361d0"))
                .unwrap_or(&Value::Null);
            let mel = (base[0] + f32_field(o, "56e18aa8", 0x56e1_8aa8, 0.0)).clamp(0.0, 1.0);
            let blend = (base[1] + f32_field(o, "ca2645cc", 0xca26_45cc, 0.0)).clamp(0.0, 1.0);
            let hem = (base[2] + f32_field(o, "d0f032b0", 0xd0f0_32b0, 0.0)).clamp(0.0, 1.0);
            self.skin_tones.insert(format!("{:08x}", name as u32), [mel, blend, hem]);
        }

        // 2. Layers (aa690696) and tile materials (18a74dd2).
        let layers_map: HashMap<u32, &Value> = of(LAYER).filter_map(|o| Some((o["name"].as_u64()? as u32, o))).collect();
        let mats_map: HashMap<u32, &Value> = of(TILE_MAT).filter_map(|o| Some((o["name"].as_u64()? as u32, o))).collect();

        // 3. Presets (8a641355).
        for pr in of(PRESET) {
            let Some(name) = pr["name"].as_u64() else { continue };
            let zone = u32_field(pr, "229ac1bf", 0x229a_c1bf, 0) as u8;
            let mut out_layers = Vec::new();
            let arr = pr
                .get("LAYERS")
                .or_else(|| pr.get(field_name(0x0bcb_f2cf)))
                .or_else(|| pr.get("0bcbf2cf"))
                .and_then(Value::as_array);
            for lref in arr.into_iter().flatten() {
                if !bool_field(lref, "enable", 0x9105_3a31, true) {
                    continue;
                }
                let Some(lid) = lref["name"].as_u64().map(|x| x as u32) else { continue };
                let Some(la) = layers_map.get(&lid) else { continue };
                let mat_id = u32_field(la, "d0d034f7", 0xd0d0_34f7, 0);
                let Some(mat) = mats_map.get(&mat_id) else { continue };

                let mode = u32_field(la, "e05dc473", 0xe05d_c473, u32_field(mat, "e05dc473", 0xe05d_c473, 0)) as u8;
                let slot = u32_field(lref, "d467ec33", 0xd467_ec33, 0) as u8;
                let opacity = f32_field(lref, "opacity", 0xc88b_9e6d, 1.0);
                let layer_opacity = f32_field(mat, "1b4c7b84", 0x1b4c_7b84, 1.0);

                // Mask: per-preset override (a5690cb7) wins when enabled, else layer Mask.
                let ov_mask = lref.get("a5690cb7").map(tex_ref_hash).unwrap_or(0);
                let la_mask = la
                    .get("Mask")
                    .or_else(|| la.get(field_name(0xfaf8_f32f)))
                    .or_else(|| la.get("faf8f32f"))
                    .map(tex_ref_hash)
                    .unwrap_or(0);
                let mask = if ov_mask != 0 { ov_mask } else { la_mask };

                let tile = mat.get("tile").map(tex_ref_hash).unwrap_or(0);
                let normal = mat.get("ee3ef19c").map(tex_ref_hash).unwrap_or(0);

                // Tile UV transform: compose all three levels (`18a74dd2` material
                // -> `aa690696` layer -> `9b5a0392` per-preset override) so layer
                // scale/offset/rotation are preserved even when the material has
                // its own non-identity transform.
                let (scale, offset, rotation_deg) =
                    compose_uv_xform(compose_uv_xform(uv_xform(mat), uv_xform(la)), uv_xform(lref));

                let mask_scale = f32_field(la, "saturation", 0x19ce_1201, 1.0);
                let tile_scale = f32_field(mat, "saturation", 0x19ce_1201, 1.0);
                let w_bias = f32_field(la, "8ee22d6b", 0x8ee2_2d6b, 0.0);
                let w_scale = f32_field(la, "9a39b1a3", 0x9a39_b1a3, 1.0);
                let pow_exp = w_scale;
                let delta_chromo = [
                    f32_field(mat, "c4aa266e", 0xc4aa_266e, 0.0),
                    f32_field(mat, "a26a90a6", 0xa26a_90a6, 0.0),
                    f32_field(mat, "ec8428de", 0xec84_28de, 0.0),
                ];
                let normal_strength = f32_field(mat, "9c9664f5", 0x9c96_64f5, 0.0);
                let use_gradient = bool_field(mat, "02e58abf", 0x02e5_8abf, false);
                let override_tint = bool_field(lref, "f60ed35e", 0xf60e_d35e, false);
                let tint = if override_tint {
                    u32_field(lref, "4ea8ce5c", 0x4ea8_ce5c, u32_field(mat, "tint", 0xeb47_44c3, 0))
                } else {
                    u32_field(mat, "tint", 0xeb47_44c3, 0)
                };
                let tint_amount = f32_field(mat, "tintAmount", 0x5c36_d2fa, 0.5);
                let use_threshold = bool_field(la, "useThreshold", 0x76b1_a19d, false);
                let normal_mask_only = bool_field(mat, "cef61f40", 0xcef6_1f40, false);

                let override_inks = bool_field(lref, "f468dd2b", 0xf468_dd2b, false);
                let (inks, dark_range, bright_range) = if override_inks {
                    read_inks(lref.get("e6d0ea38").unwrap_or(&Value::Null))
                } else {
                    read_inks(mat.get("f052b3d4").unwrap_or(&Value::Null))
                };

                out_layers.push(OverlayLayer {
                    mode,
                    slot,
                    opacity,
                    layer_opacity,
                    mask,
                    tile,
                    normal,
                    scale,
                    offset,
                    rotation_deg,
                    mask_scale,
                    tile_scale,
                    pow_exp,
                    w_bias,
                    w_scale,
                    delta_chromo,
                    normal_strength,
                    use_gradient,
                    tint,
                    tint_amount,
                    inks,
                    dark_range,
                    bright_range,
                    use_threshold,
                    normal_mask_only,
                });
            }
            if !out_layers.is_empty() {
                self.presets.insert(format!("{:08x}", name as u32), OverlayPreset { zone, layers: out_layers });
            }
        }

        // 4. Preset groups (f2cbcb23).
        for g in of(PRESET_GROUP) {
            let Some(name) = g["name"].as_u64() else { continue };
            let mut entries = Vec::new();
            for it in g.get("af0c4d1c").and_then(Value::as_array).into_iter().flatten() {
                let Some(p) = it.get("preset").and_then(Value::as_u64) else { continue };
                let op = it.get("opacity").and_then(Value::as_f64).map_or(1.0, |x| x as f32);
                entries.push((format!("{:08x}", p as u32), op));
            }
            if !entries.is_empty() {
                self.groups.insert(format!("{:08x}", name as u32), entries);
            }
        }
    }

    /// Resolve a preset or preset-group hash (hex or u32) into `(zone, layers)` pairs.
    pub fn resolve(&self, hash: u32) -> Vec<(u8, OverlayLayer)> {
        let key = format!("{hash:08x}");
        if let Some(p) = self.presets.get(&key) {
            return p.layers.iter().cloned().map(|l| (p.zone, l)).collect();
        }
        if let Some(g) = self.groups.get(&key) {
            let mut out = Vec::new();
            for (pk, op) in g {
                if let Some(p) = self.presets.get(pk) {
                    for mut l in p.layers.iter().cloned() {
                        l.opacity *= *op;
                        out.push((p.zone, l));
                    }
                }
            }
            return out;
        }
        Vec::new()
    }

    /// Body zone (`0` = head, `1` = body upper/nipples, `2` = body lower/genitals)
    /// of a preset or preset-group hash, if known.
    pub fn zones_of(&self, hash: u32) -> Vec<u8> {
        let mut zs: Vec<u8> = self.resolve(hash).into_iter().map(|(z, _)| z).collect();
        zs.sort_unstable();
        zs.dedup();
        zs
    }

    /// Chromophore triple `[melanin, melanin_blend, hemoglobin]` for a skin tone hash.
    pub fn chromophore(&self, skin_tone: Option<u32>) -> [f32; 3] {
        skin_tone
            .and_then(|h| self.skin_tones.get(&format!("{h:08x}")).copied())
            .or_else(|| self.skin_tones.get(&format!("{:08x}", crate::peddeco::DEFAULT_SKIN_TONE)).copied())
            .unwrap_or(DEFAULT_CHROMOPHORE)
    }

    /// Load `<work>/index/skin_overlays.json` or build it from `data.rpf` once.
    pub fn load_or_build(ws: &crate::export::Workspace) -> Result<Table, String> {
        let p = path(ws);
        if let Some(t) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Table>(&b).ok()).filter(|t| t.version == VERSION) {
            return Ok(t);
        }
        let a = ws.resolve("data").map_err(|e| format!("{e:#}"))?;
        let aix = ws.load_index(&a).map_err(|e| format!("data.rpf index: {e:#}; index data.rpf first"))?;
        let mut t = Table { version: VERSION, ..Default::default() };
        for e in aix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso) {
            let Ok(b) = crate::scan::read_entry(&a.path, e) else { continue };
            if let Some(pso) = crate::pso::parse(&b).filter(|p| p.structs.contains_key(&PRESET)) {
                t.add(&pso.to_json());
            }
        }
        if t.presets.is_empty() {
            return Err("no skin overlay presets found in data.rpf".into());
        }
        if let Ok(b) = serde_json::to_vec(&t) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = crate::atomic::write(p, b);
        }
        Ok(t)
    }
}

pub fn path(ws: &crate::export::Workspace) -> PathBuf {
    ws.work.join("index").join("skin_overlays.json")
}

/// Process-wide cached skin-overlay table for a game root (errors are not cached).
pub fn get(game_root: &Path) -> Option<&'static Table> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, &'static Table>>> = OnceLock::new();
    let map = CACHE.get_or_init(Default::default);
    if let Some(&t) = map.lock().unwrap().get(game_root) {
        return Some(t);
    }
    let work = crate::names::work_dir()?;
    let ws = crate::export::Workspace { game: game_root.to_path_buf(), work };
    let t = Table::load_or_build(&ws).ok()?;
    let leaked: &'static Table = Box::leak(Box::new(t));
    map.lock().unwrap().insert(game_root.to_path_buf(), leaked);
    Some(leaked)
}

/// Decoded retail `32 × 16 × 16` 3D Skin Chromophore LUT (`skinalbedolut` from
/// `textures.rpf`): `U` = `saturate(2 * melanin)`, `V` = `saturate(melanin_blend)`,
/// `W` = `saturate(hemoglobin)`, storing linear RGB reflectance.
#[derive(Debug, Clone)]
pub struct SkinAlbedoLut {
    pub w: usize,
    pub h: usize,
    pub d: usize,
    /// `[z][y][x]` linear RGB triples (`w * h * d` entries).
    pub data: Vec<[f32; 3]>,
}

impl SkinAlbedoLut {
    /// Trilinear lookup at normalized `(u, v, w)` in `[0, 1]^3`, matching GPU
    /// `LinearClamp` (half-texel centered).
    pub fn sample(&self, u: f32, v: f32, w_coord: f32) -> [f32; 3] {
        if self.w == 0 || self.h == 0 || self.d == 0 || self.data.len() < self.w * self.h * self.d {
            return [0.5, 0.35, 0.25];
        }
        let coord = |t: f32, n: usize| -> (usize, usize, f32) {
            let c = (t.clamp(0.0, 1.0) * n as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            let i0 = c.floor() as usize;
            let i1 = (i0 + 1).min(n - 1);
            (i0, i1, c - i0 as f32)
        };
        let (x0, x1, fx) = coord(u, self.w);
        let (y0, y1, fy) = coord(v, self.h);
        let (z0, z1, fz) = coord(w_coord, self.d);
        let at = |x: usize, y: usize, z: usize| self.data[(z * self.h + y) * self.w + x];
        let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * t);
        let c00 = lerp3(at(x0, y0, z0), at(x1, y0, z0), fx);
        let c10 = lerp3(at(x0, y1, z0), at(x1, y1, z0), fx);
        let c01 = lerp3(at(x0, y0, z1), at(x1, y0, z1), fx);
        let c11 = lerp3(at(x0, y1, z1), at(x1, y1, z1), fx);
        lerp3(lerp3(c00, c10, fy), lerp3(c01, c11, fy), fz)
    }

    /// Relative linear RGB multiplier for shifting chromophores from `base`
    /// (`[mel, blend, hem]`) to `shifted` (`[mel, blend, hem]`).
    pub fn ratio(&self, base: [f32; 3], shifted: [f32; 3]) -> [f32; 3] {
        let b = self.sample(2.0 * base[0], base[1], base[2]);
        let s = self.sample(2.0 * shifted[0], shifted[1], shifted[2]);
        [0, 1, 2].map(|c| if b[c] > 1e-5 { (s[c] / b[c]).clamp(0.0, 4.0) } else { 1.0 })
    }
}

/// Load and cache the retail 3D Skin Chromophore LUT (`skinalbedolut`) from
/// `textures.rpf` (with in-memory scan fallback when `textures.rpf` is not
/// indexed; errors are not cached).
pub fn skin_albedo_lut(game_root: &Path) -> Result<&'static SkinAlbedoLut, String> {
    static LUT: Mutex<Option<&'static SkinAlbedoLut>> = Mutex::new(None);
    let mut guard = LUT.lock().unwrap();
    if let Some(l) = *guard {
        return Ok(l);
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
        if !infos.iter().any(|t| t.name.eq_ignore_ascii_case("skinalbedolut")) {
            continue;
        }
        let Ok(r) = crate::resource::Resource::load(&arc, e) else { continue };
        let full = crate::texture::find_textures(&r);
        let Some(td) = full.iter().find(|t| t.name.eq_ignore_ascii_case("skinalbedolut")) else { continue };
        let Ok(Some((fmt, mips))) = crate::texture::slices_linear(&r, td) else { continue };
        let Some(slices) = mips.first() else { continue };
        let (w, h, d) = (td.width as usize, td.height as usize, slices.len());
        if w == 0 || h == 0 || d == 0 {
            continue;
        }
        let mut data = Vec::with_capacity(w * h * d);
        for sl in slices {
            let Some((floats, ch)) = crate::texture::to_floats(fmt, sl, td.width, td.height) else {
                return Err("skinalbedolut float decode failed".into());
            };
            let ch = ch as usize;
            if ch < 3 || floats.len() < w * h * ch {
                return Err("skinalbedolut channel layout unexpected".into());
            }
            for i in 0..(w * h) {
                data.push([floats[i * ch], floats[i * ch + 1], floats[i * ch + 2]]);
            }
        }
        let leaked: &'static SkinAlbedoLut = Box::leak(Box::new(SkinAlbedoLut { w, h, d, data }));
        *guard = Some(leaked);
        return Ok(leaked);
    }
    Err("skinalbedolut not found in textures.rpf".into())
}

/// Decoded RGBA8 image buffer for [`bake_rgba_with`].
#[derive(Debug, Clone)]
pub struct Tex {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Tex {
    /// Bilinear sample with clamp (`wrap = false`) or repeat (`wrap = true`).
    pub fn sample(&self, u: f32, v: f32, wrap: bool) -> [f32; 4] {
        if self.w == 0 || self.h == 0 || self.px.len() < self.w * self.h * 4 {
            return [0.0; 4];
        }
        let (wf, hf) = (self.w as f32, self.h as f32);
        let x = if wrap { u.rem_euclid(1.0) * wf - 0.5 } else { u.clamp(0.0, 1.0) * wf - 0.5 };
        let y = if wrap { v.rem_euclid(1.0) * hf - 0.5 } else { v.clamp(0.0, 1.0) * hf - 0.5 };
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let idx = |t: f32, n: usize| -> usize {
            if wrap { (t as isize).rem_euclid(n as isize) as usize } else { (t as isize).clamp(0, n as isize - 1) as usize }
        };
        let p = |ix: f32, iy: f32, c: usize| self.px[(idx(iy, self.h) * self.w + idx(ix, self.w)) * 4 + c] as f32 / 255.0;
        std::array::from_fn(|c| {
            (p(x0, y0, c) * (1.0 - fx) + p(x0 + 1.0, y0, c) * fx) * (1.0 - fy)
                + (p(x0, y0 + 1.0, c) * (1.0 - fx) + p(x0 + 1.0, y0 + 1.0, c) * fx) * fy
        })
    }
}

/// RGBA8 mipmap chain for trilinear minification filtering during CPU overlay
/// baking (matching GPU hardware trilinear sampling and `fabric::RgbaTex`).
struct MipTex {
    mips: Vec<Tex>,
}

impl MipTex {
    fn from_tex(base: Tex) -> Self {
        let mut mips = vec![base];
        loop {
            let prev = mips.last().unwrap();
            if prev.w <= 1 && prev.h <= 1 {
                break;
            }
            let nw = (prev.w / 2).max(1);
            let nh = (prev.h / 2).max(1);
            let mut px = Vec::with_capacity(nw * nh * 4);
            for y in 0..nh {
                for x in 0..nw {
                    let mut sum = [2u32; 4];
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(prev.w - 1);
                        let sy = (y * 2 + dy).min(prev.h - 1);
                        let o = (sy * prev.w + sx) * 4;
                        for ch in 0..4 {
                            sum[ch] += prev.px[o + ch] as u32;
                        }
                    }
                    for s in sum {
                        px.push((s / 4) as u8);
                    }
                }
            }
            mips.push(Tex { w: nw, h: nh, px });
        }
        Self { mips }
    }

    /// Trilinear sample at `(u, v)` given UV footprint `foot` (UV distance one
    /// output texel covers in this texture's UV space).
    fn sample(&self, u: f32, v: f32, wrap: bool, foot: f32) -> [f32; 4] {
        if self.mips.is_empty() {
            return [0.0; 4];
        }
        let base_dim = self.mips[0].w.max(self.mips[0].h) as f32;
        let lod = if foot.is_finite() && foot > 0.0 {
            (foot * base_dim).max(1.0).log2().min((self.mips.len() - 1) as f32)
        } else {
            0.0
        };
        let l = lod.floor() as usize;
        let a = self.mips[l].sample(u, v, wrap);
        if l + 1 >= self.mips.len() {
            return a;
        }
        let b = self.mips[l + 1].sample(u, v, wrap);
        let t = lod - l as f32;
        [0, 1, 2, 3].map(|c| a[c] + (b[c] - a[c]) * t)
    }
}

fn srgb_to_lin(x: f32) -> f32 {
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

fn lin_to_srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
}

fn hue_ramp(h: f32) -> [f32; 3] {
    [0.0, 2.0 / 3.0, 1.0 / 3.0].map(|o| ((h + o).fract() * 6.0 - 3.0).abs().clamp(1.0, 2.0) - 1.0)
}

/// 3-stop linear colour ramp for a `0xAAVVSSHH` HSV ink word using the
/// overlay's `dark_range` / `bright_range` (generalizing `peddeco::ink_stops`).
fn ink_stops_range(w: u32, dark_range: f32, bright_range: f32) -> Option<[[f32; 4]; 3]> {
    if w >> 24 == 0 {
        return None;
    }
    let [h, s, v, a] = w.to_le_bytes().map(|b| b as f32 / 255.0);
    let ramp = hue_ramp(h);
    let dr = if dark_range > 0.0 { dark_range } else { 0.10 };
    let br = if bright_range > 0.0 { bright_range } else { 0.55 };
    let stop = |val: f32, sat: f32, alpha: f32| -> [f32; 4] {
        let c = ramp.map(|r| srgb_to_lin((val * (1.0 + (r - 1.0) * sat)).clamp(0.0, 1.0)));
        [c[0], c[1], c[2], alpha]
    };
    Some([stop(dr * v, s, 1.0), stop(v, s, a), stop((1.0 - br) + br * v, br * s, 1.0)])
}

fn sample_gradient(stops: &[[f32; 4]; 3], g: f32) -> [f32; 3] {
    let (a, b, t) = if g < 0.5 { (&stops[0], &stops[1], (g * 2.0).clamp(0.0, 1.0)) } else { (&stops[1], &stops[2], ((g - 0.5) * 2.0).clamp(0.0, 1.0)) };
    [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * t)
}

fn tile_uv(uv2: [f32; 2], scale: [f32; 2], offset: [f32; 2], rotation_deg: f32) -> [f32; 2] {
    let rad = rotation_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let ru = c * uv2[0] - s * uv2[1];
    let rv = s * uv2[0] + c * uv2[1];
    [ru * scale[0] + offset[0], rv * scale[1] + offset[1]]
}

/// Shape a sampled tile intensity `t` against `m` for Modes 5 & 6, matching
/// `PS_DeferredPedTexturedNC` (`L1489-1505`, `L2826-2838`) without dividing by
/// zero when `Mask == 1.0` or no mask is bound:
/// - `use_threshold` with negative `w_bias`: pre-opacity threshold cut
///   `sat(t * w_scale + w_bias)` (e.g. sparse freckles from Perlin noise).
/// - Active erosion (`w_bias != 0` or `w_scale != 1`):
///   `denom = sat(1 - (pow(m, w_scale) + w_bias))`, `sat(t / denom)` when
///   `denom > 1e-4` else `t`.
/// - Areola-style `layer_opacity` (`1b4c7b84 < 1.0` on Mode 5):
///   `sat(t / layer_opacity)` so the radial nipple tile reaches full strength
///   at the center while fading smoothly at the edge.
/// - Default (`w_bias == 0`, `w_scale == 1`): `denom = 1.0`, returning `t`
///   unchanged so `2/255` BC1 tile border noise stays invisible at `m == 1.0`.
fn shape_tile_weight(l: &OverlayLayer, m: f32, t: f32, use_layer_opacity_denom: bool) -> f32 {
    if l.use_threshold && l.w_bias < 0.0 {
        return (t * l.w_scale + l.w_bias).clamp(0.0, 1.0);
    }
    if l.w_bias.abs() > 1e-4 || (l.w_scale - 1.0).abs() > 1e-4 {
        let denom = (1.0 - (m.powf(l.w_scale.max(0.01)) + l.w_bias)).clamp(0.0, 1.0);
        return if denom > 1e-4 { (t / denom).clamp(0.0, 1.0) } else { t };
    }
    if use_layer_opacity_denom && l.layer_opacity > 1e-4 && l.layer_opacity < 0.999 {
        return (t / l.layer_opacity).clamp(0.0, 1.0);
    }
    t
}

/// Deterministic 64-bit FNV-1a fingerprint of a list of overlay layers and the
/// base chromophore triple, used to name baked diffuse/normal PNGs cleanly.
pub fn fingerprint(layers: &[OverlayLayer], base_chromo: [f32; 3]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(&BAKE_VERSION.to_le_bytes());
    for c in base_chromo {
        mix(&c.to_bits().to_le_bytes());
    }
    for l in layers {
        mix(&[l.mode, l.slot, l.use_gradient as u8, l.use_threshold as u8, l.normal_mask_only as u8]);
        mix(&l.mask.to_le_bytes());
        mix(&l.tile.to_le_bytes());
        mix(&l.normal.to_le_bytes());
        mix(&l.opacity.to_bits().to_le_bytes());
        mix(&l.layer_opacity.to_bits().to_le_bytes());
        mix(&l.mask_scale.to_bits().to_le_bytes());
        mix(&l.tile_scale.to_bits().to_le_bytes());
        mix(&l.w_bias.to_bits().to_le_bytes());
        mix(&l.w_scale.to_bits().to_le_bytes());
        mix(&l.rotation_deg.to_bits().to_le_bytes());
        mix(&l.normal_strength.to_bits().to_le_bytes());
        mix(&l.tint.to_le_bytes());
        mix(&l.tint_amount.to_bits().to_le_bytes());
        for f in l.delta_chromo.iter().chain(&l.scale).chain(&l.offset) {
            mix(&f.to_bits().to_le_bytes());
        }
        for ink in l.inks {
            mix(&ink.to_le_bytes());
        }
    }
    h
}

/// Optional target normal buffer `(px_rgba8, width, height)` for compositing
/// skin-overlay tangent normals (`ee3ef19c`).
pub struct NormalTarget<'a> {
    pub px: &'a mut [u8],
    pub w: usize,
    pub h: usize,
}

/// Rasterize `uv_dst` triangles into a `(w, h)` target grid to build a
/// `(uv2, foot)` map + BFS gutter dilation (16px at `<=2K`, scaling up to 32px
/// at `4K`/`8K`). Prioritizes distinct-UV triangles over un-split waistline-cull
/// strips (`uv_dst ≈ uv2`) so normal arm/torso triangles always win.
fn rasterize_uv2_map(
    w: usize,
    h: usize,
    uv_dst: &[[f32; 2]],
    uv2: &[[f32; 2]],
    indices: &[u32],
) -> Option<(Vec<Option<[f32; 2]>>, Vec<f32>)> {
    if w == 0 || h == 0 || uv_dst.is_empty() || uv2.len() != uv_dst.len() {
        return None;
    }
    let mut uv2_map: Vec<Option<[f32; 2]>> = vec![None; w * h];
    let mut foot_map: Vec<f32> = vec![0.0; w * h];
    let mut occupied = vec![false; w * h];
    let mut from_unsplit = vec![false; w * h];
    let has_distinct_uv = indices.chunks_exact(3).any(|tri| {
        let v = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        v.iter().all(|&i| i < uv_dst.len())
            && v.iter().any(|&i| (uv2[i][0] - uv_dst[i][0]).abs() > 0.05 || (uv2[i][1] - uv_dst[i][1]).abs() > 0.05)
    });
    let is_unsplit = |v: [usize; 3]| -> bool {
        has_distinct_uv
            && v.iter().all(|&i| (uv2[i][0] - uv_dst[i][0]).abs() < 0.025 && (uv2[i][1] - uv_dst[i][1]).abs() < 0.025)
    };
    for want_unsplit in [true, false] {
        for tri in indices.chunks_exact(3) {
            let v = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if v.iter().any(|&i| i >= uv_dst.len()) || is_unsplit(v) != want_unsplit {
                continue;
            }
            let a = v.map(|i| [uv_dst[i][0] * w as f32, uv_dst[i][1] * h as f32]);
            let b = v.map(|i| uv2[i]);
            let area = (a[1][0] - a[0][0]) * (a[2][1] - a[0][1]) - (a[2][0] - a[0][0]) * (a[1][1] - a[0][1]);
            if area.abs() < 1e-6 || !area.is_finite() {
                continue;
            }
            let d = |k: usize| {
                let (e1, e2) = (b[1][k] - b[0][k], b[2][k] - b[0][k]);
                [
                    (e1 * (a[2][1] - a[0][1]) - e2 * (a[1][1] - a[0][1])) / area,
                    (e2 * (a[1][0] - a[0][0]) - e1 * (a[2][0] - a[0][0])) / area,
                ]
            };
            let (du, dv) = (d(0), d(1));
            let tri_foot = (du[0] * du[0] + dv[0] * dv[0]).sqrt().max((du[1] * du[1] + dv[1] * dv[1]).sqrt());
            let tri_foot = if tri_foot.is_finite() { tri_foot } else { 0.0 };
            let lo = |c: usize| a.iter().map(|p| p[c]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
            let hi = |c: usize, n: usize| (a.iter().map(|p| p[c]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(n.saturating_sub(1));
            for py in lo(1)..=hi(1, h) {
                for pxx in lo(0)..=hi(0, w) {
                    let p = [pxx as f32 + 0.5, py as f32 + 0.5];
                    let e = |i: usize, j: usize| ((a[j][0] - a[i][0]) * (p[1] - a[i][1]) - (a[j][1] - a[i][1]) * (p[0] - a[i][0])) / area;
                    let bw = [e(1, 2), e(2, 0), e(0, 1)];
                    if bw.iter().any(|&x| x < -0.02) {
                        continue;
                    }
                    let o = py * w + pxx;
                    occupied[o] = true;
                    if uv2_map[o].is_none() || (!want_unsplit && from_unsplit[o]) || bw.iter().all(|&x| x >= 0.0) {
                        uv2_map[o] = Some([
                            bw[0] * b[0][0] + bw[1] * b[1][0] + bw[2] * b[2][0],
                            bw[0] * b[0][1] + bw[1] * b[1][1] + bw[2] * b[2][1],
                        ]);
                        foot_map[o] = tri_foot;
                        from_unsplit[o] = want_unsplit;
                    }
                }
            }
        }
    }

    let mut filled = occupied;
    let mut any_covered = false;
    let mut frontier: Vec<usize> = Vec::new();
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let o = row + x;
            if !filled[o] {
                continue;
            }
            any_covered = true;
            let touches_empty = (x > 0 && !filled[o - 1])
                || (x + 1 < w && !filled[o + 1])
                || (y > 0 && !filled[o - w])
                || (y + 1 < h && !filled[o + w]);
            if touches_empty {
                frontier.push(o);
            }
        }
    }
    if !any_covered {
        return None;
    }
    let gutter_iters = (16 * (w.max(h) / 2048).max(1)).min(32);
    for _ in 0..gutter_iters {
        let mut next = Vec::new();
        for o in frontier {
            let Some(val) = uv2_map[o] else { continue };
            let fval = foot_map[o];
            let (x, y) = (o % w, o / w);
            for (nx, ny) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
                if nx < w && ny < h {
                    let j = ny * w + nx;
                    if !filled[j] {
                        filled[j] = true;
                        uv2_map[j] = Some(val);
                        foot_map[j] = fval;
                        next.push(j);
                    }
                }
            }
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    Some((uv2_map, foot_map))
}

/// Bake skin-overlay layers into a part's diffuse RGBA8 buffer (`uv0` space,
/// which may be `UV1` on tattooed upper bodies) and optionally its tangent-space
/// normal RGBA8 buffer (in `uv_norm` space — `UV0` — when `uv_norm` is `Some`,
/// else sharing `uv0` space) using `TEXCOORD_2` (`uv2`) and caller-provided
/// textures + optional 3D `SkinAlbedoLut`. Returns the number of layers that
/// painted at least one texel.
#[allow(clippy::too_many_arguments)]
pub fn bake_rgba_ex_with(
    px: &mut [u8],
    mut normal_out: Option<NormalTarget<'_>>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv_norm: Option<&[[f32; 2]]>,
    uv2: &[[f32; 2]],
    indices: &[u32],
    layers: &[OverlayLayer],
    base_chromo: [f32; 3],
    lut: Option<&SkinAlbedoLut>,
    mut load: impl FnMut(u64) -> Option<Tex>,
) -> usize {
    if layers.is_empty() || w == 0 || h == 0 || px.len() < w * h * 4 || uv0.is_empty() || uv2.len() != uv0.len() {
        return 0;
    }
    let _high_res_guard = crate::export::high_res_bake_guard(w as u32, h as u32);
    let Some((uv2_map, foot_map)) = rasterize_uv2_map(w, h, uv0, uv2, indices) else {
        return 0;
    };

    // Load each unique texture once and build its mip chain for trilinear sampling.
    let mut tex_cache: HashMap<u64, Option<MipTex>> = HashMap::new();
    let mut preload = |hash: u64| {
        if hash != 0 && !tex_cache.contains_key(&hash) {
            let t = load(hash).map(MipTex::from_tex);
            tex_cache.insert(hash, t);
        }
    };
    for l in layers {
        preload(l.mask);
        preload(l.tile);
        preload(l.normal);
    }

    // Linear working albedo buffer for covered pixels.
    let mut albedo_lin: Vec<[f32; 3]> = vec![[0.0; 3]; w * h];
    for i in 0..w * h {
        if uv2_map[i].is_some() {
            albedo_lin[i] = [0, 1, 2].map(|c| {
                let v = px[i * 4 + c] as f32 / 255.0;
                if srgb { srgb_to_lin(v) } else { v }
            });
        }
    }

    let mut painted_layers = 0usize;
    let mut dirty_diffuse = vec![false; w * h];

    // 1. Pre-LUT chromophore modes (Modes 4 & 5: blush/tan, areolae, skin mottling).
    // Matches RDNA2 `PS_DeferredPedTexturedNC` (`L1317-1367`, `L1438-1517`, `L2006-2018`):
    // - Mode 4 runs first, shifting `base_m4` (`v72, v70, v77`) directly and multiplying `v69 *= (1 - w4)`.
    // - Mode 5 starts from `cur = base_m4`, updates `cur = mix(cur, base_m4 + delta, w)`
    //   and multiplies `v69 *= (1 - w)`.
    // - Post-LUT (`L2006-2018`) blends `final = mix(lut(cur), lut(base_m4), saturate(v69))`,
    //   so low-opacity Mode 5 layers (e.g. subtle skin mottling at 0.12) attenuate smoothly
    //   while full-strength centers (`w = 1.0`, `v69 = 0.0`, e.g. areolae/moles) keep full shift.
    let mode4_layers: Vec<(usize, &OverlayLayer)> = layers.iter().enumerate().filter(|(_, l)| l.mode == 4 && l.opacity > 0.0).collect();
    let mode5_layers: Vec<(usize, &OverlayLayer)> = layers.iter().enumerate().filter(|(_, l)| l.mode == 5 && l.opacity > 0.0).collect();
    if !mode4_layers.is_empty() || !mode5_layers.is_empty() {
        if let Some(lut) = lut {
            let base_rgb = lut.sample(2.0 * base_chromo[0], base_chromo[1], base_chromo[2]);
            let mut layer_hit = vec![false; layers.len()];
            for i in 0..w * h {
                let Some(u2) = uv2_map[i] else { continue };
                let foot = foot_map[i];
                let mut base_m4 = base_chromo;
                let mut v69 = 1.0f32;
                let mut any_m4 = false;
                for &(li, l) in &mode4_layers {
                    let m_raw = if l.mask != 0 {
                        match tex_cache.get(&l.mask).and_then(|o| o.as_ref()) {
                            Some(t) => t.sample(u2[0], u2[1], false, foot)[0].clamp(0.0, 1.0),
                            None => continue,
                        }
                    } else {
                        1.0
                    };
                    let m = (m_raw * l.mask_scale).clamp(0.0, 1.0);
                    if m <= 1e-4 {
                        continue;
                    }
                    let weight = (l.opacity * l.layer_opacity * m).clamp(0.0, 1.0);
                    if weight <= 1e-4 {
                        continue;
                    }
                    for c in 0..3 {
                        base_m4[c] += l.delta_chromo[c] * weight;
                    }
                    v69 *= 1.0 - weight;
                    layer_hit[li] = true;
                    any_m4 = true;
                }
                let mut cur = base_m4;
                let mut any_m5 = false;
                for &(li, l) in &mode5_layers {
                    let m_raw = if l.mask != 0 {
                        match tex_cache.get(&l.mask).and_then(|o| o.as_ref()) {
                            Some(t) => t.sample(u2[0], u2[1], false, foot)[0].clamp(0.0, 1.0),
                            None => continue,
                        }
                    } else {
                        1.0
                    };
                    let m = (m_raw * l.mask_scale).clamp(0.0, 1.0);
                    if m <= 1e-4 {
                        continue;
                    }
                    let t_raw = if l.tile != 0 {
                        match tex_cache.get(&l.tile).and_then(|o| o.as_ref()) {
                            Some(t) => {
                                let tuv = tile_uv(u2, l.scale, l.offset, l.rotation_deg);
                                let tfoot = foot * l.scale[0].abs().max(l.scale[1].abs());
                                t.sample(tuv[0], tuv[1], true, tfoot)[0].clamp(0.0, 1.0)
                            }
                            None => 1.0,
                        }
                    } else {
                        1.0
                    };
                    let t_val = (t_raw * l.tile_scale).clamp(0.0, 1.0);
                    let t_shaped = shape_tile_weight(l, m, t_val, true);
                    let weight = (l.opacity * m * t_shaped).clamp(0.0, 1.0);
                    if weight <= 1e-4 {
                        continue;
                    }
                    for c in 0..3 {
                        cur[c] += weight * ((base_m4[c] + l.delta_chromo[c]) - cur[c]);
                    }
                    v69 *= 1.0 - weight;
                    layer_hit[li] = true;
                    any_m5 = true;
                }
                if any_m4 || any_m5 {
                    let unshifted_rgb = if any_m4 {
                        lut.sample(
                            (2.0 * base_m4[0]).clamp(0.0, 1.0),
                            base_m4[1].clamp(0.0, 1.0),
                            base_m4[2].clamp(0.0, 1.0),
                        )
                    } else {
                        base_rgb
                    };
                    let final_rgb = if any_m5 {
                        let shifted_rgb = lut.sample(
                            (2.0 * cur[0]).clamp(0.0, 1.0),
                            cur[1].clamp(0.0, 1.0),
                            cur[2].clamp(0.0, 1.0),
                        );
                        let k = v69.clamp(0.0, 1.0);
                        [0, 1, 2].map(|c| shifted_rgb[c] + k * (unshifted_rgb[c] - shifted_rgb[c]))
                    } else {
                        unshifted_rgb
                    };
                    for c in 0..3 {
                        let ratio = if base_rgb[c] > 1e-5 { (final_rgb[c] / base_rgb[c]).clamp(0.0, 4.0) } else { 1.0 };
                        albedo_lin[i][c] *= ratio;
                    }
                    dirty_diffuse[i] = true;
                }
            }
            painted_layers += layer_hit.iter().filter(|&&b| b).count();
        }
    }

    // 2. Post-LUT pigment / gradient / opaque modes (Modes 2, 3, 6, 8).
    for l in layers.iter().filter(|l| matches!(l.mode, 2 | 3 | 6 | 8) && l.opacity > 0.0) {
        let mask_tex = (l.mask != 0).then(|| tex_cache.get(&l.mask).and_then(|o| o.as_ref())).flatten();
        if l.mask != 0 && mask_tex.is_none() {
            continue;
        }
        let tile_tex = (l.tile != 0).then(|| tex_cache.get(&l.tile).and_then(|o| o.as_ref())).flatten();
        if l.tile != 0 && tile_tex.is_none() && matches!(l.mode, 6 | 8) {
            continue;
        }
        let stops = l.use_gradient.then(|| l.inks.map(|w| ink_stops_range(w, l.dark_range, l.bright_range)));
        let [tr, tg, tb, ta] = l.tint.to_le_bytes().map(|b| b as f32 / 255.0);
        let tint_lin = [srgb_to_lin(tr), srgb_to_lin(tg), srgb_to_lin(tb)];
        let mut hit = false;

        let tile_scale_uv = l.scale[0].abs().max(l.scale[1].abs());
        for i in 0..w * h {
            let Some(u2) = uv2_map[i] else { continue };
            let foot = foot_map[i];
            let m_raw = mask_tex.map_or(1.0, |t| t.sample(u2[0], u2[1], false, foot)[0].clamp(0.0, 1.0));
            let m = (m_raw * l.mask_scale).clamp(0.0, 1.0);
            if m <= 1e-4 {
                continue;
            }
            let tuv = tile_uv(u2, l.scale, l.offset, l.rotation_deg);
            let ts = tile_tex
                .map(|t| t.sample(tuv[0], tuv[1], true, foot * tile_scale_uv))
                .unwrap_or([1.0, 1.0, 1.0, 1.0]);

            match l.mode {
                2 | 3 => {
                    // Modes 2 & 3 (`PS_DeferredPedTexturedNC` L1712-2001) have no
                    // `pow`/`denom` division: `w = opacity * sat(Mask * mask_scale) * sat(Tile.r * tile_scale) * tint.a`.
                    let t_val = (ts[0] * l.tile_scale).clamp(0.0, 1.0);
                    let wt = (l.opacity * l.layer_opacity * m * t_val * ta).clamp(0.0, 1.0);
                    if wt <= 1e-4 {
                        continue;
                    }
                    for c in 0..3 {
                        let mult = 1.0 + (albedo_lin[i][c] - 1.0) * l.tint_amount.clamp(0.0, 1.0);
                        let ov = tint_lin[c] * mult;
                        albedo_lin[i][c] += (ov - albedo_lin[i][c]) * wt;
                    }
                    dirty_diffuse[i] = true;
                    hit = true;
                }
                6 => {
                    let t_val = (ts[3] * l.tile_scale).clamp(0.0, 1.0);
                    let t_shaped = shape_tile_weight(l, m, t_val, false);
                    let wt = (l.opacity * m * t_shaped).clamp(0.0, 1.0);
                    if wt <= 1e-4 {
                        continue;
                    }
                    let col = if let Some(ref st) = stops {
                        let any_sec = st[1].is_some() || st[2].is_some();
                        let mut c = match &st[0] {
                            Some(s) => sample_gradient(s, ts[1]).map(|x| x * s[1][3]),
                            None if any_sec => [0.0; 3],
                            None => [ts[0] * ts[0], ts[1] * ts[1], ts[2] * ts[2]],
                        };
                        for (ink, ch) in [(&st[1], ts[0]), (&st[2], ts[2])] {
                            if let Some(s) = ink {
                                let iw = (s[1][3] * ch).clamp(0.0, 1.0);
                                let g = sample_gradient(s, ts[1]);
                                for k in 0..3 {
                                    c[k] = g[k] * iw + c[k] * (1.0 - iw);
                                }
                            }
                        }
                        c
                    } else {
                        [ts[0] * ts[0], ts[1] * ts[1], ts[2] * ts[2]]
                    };
                    let ta_amt = l.tint_amount.clamp(0.0, 1.0);
                    for c in 0..3 {
                        let mult = 1.0 + (albedo_lin[i][c] - 1.0) * ta_amt;
                        let ov = col[c] * mult;
                        albedo_lin[i][c] += (ov - albedo_lin[i][c]) * wt;
                    }
                    dirty_diffuse[i] = true;
                    hit = true;
                }
                8 => {
                    let t_val = (ts[0] * l.tile_scale).clamp(0.0, 1.0);
                    let wt = (l.opacity * m * t_val).clamp(0.0, 1.0);
                    if wt <= 1e-4 {
                        continue;
                    }
                    let col = if ta > 0.0 && (tr > 0.0 || tg > 0.0 || tb > 0.0) {
                        tint_lin
                    } else {
                        [ts[0] * ts[0], ts[1] * ts[1], ts[2] * ts[2]]
                    };
                    for c in 0..3 {
                        albedo_lin[i][c] += (col[c] - albedo_lin[i][c]) * wt;
                    }
                    dirty_diffuse[i] = true;
                    hit = true;
                }
                _ => {}
            }
        }
        if hit {
            painted_layers += 1;
        }
    }

    // Write back modified diffuse texels (preserving alpha).
    for i in 0..w * h {
        if dirty_diffuse[i] {
            for c in 0..3 {
                let v = if srgb { lin_to_srgb(albedo_lin[i][c]) } else { albedo_lin[i][c].clamp(0.0, 1.0) };
                px[i * 4 + c] = (v * 255.0 + 0.5) as u8;
            }
        }
    }

    // 3. Optional tiled tangent normal compositing (Modes 1, 2, 5, 6, 8).
    // When `uv_norm` is provided (e.g. `base_uv == 1` on tattooed upper body
    // where diffuse is in UV1 while `normalTexture` remains in UV0), rasterize
    // an independent `UV0 -> UV2` map at `(nt.w, nt.h)` so overlay normals land
    // at exact UV0 coordinates.
    if let Some(nt) = normal_out.as_mut() {
        if nt.w > 0 && nt.h > 0 && nt.px.len() >= nt.w * nt.h * 4 {
            let norm_layers: Vec<&OverlayLayer> = layers
                .iter()
                .filter(|l| matches!(l.mode, 1 | 2 | 5 | 6 | 8) && l.normal != 0 && l.normal_strength.abs() > 1e-4 && l.opacity > 0.0)
                .collect();
            if !norm_layers.is_empty() {
                let own_map = uv_norm.and_then(|uvn| rasterize_uv2_map(nt.w, nt.h, uvn, uv2, indices));
                let (map_w, map_h, n_uv2_map, n_foot_map, nrm_foot_scale) = if let Some((ref um, ref fm)) = own_map {
                    (nt.w, nt.h, um.as_slice(), fm.as_slice(), 1.0f32)
                } else {
                    (w, h, uv2_map.as_slice(), foot_map.as_slice(), (w as f32 / nt.w as f32).max(h as f32 / nt.h as f32))
                };
                let mut any_norm_hit = false;
                for ny in 0..nt.h {
                    let sy = (ny * map_h / nt.h).min(map_h - 1);
                    for nx in 0..nt.w {
                        let sx = (nx * map_w / nt.w).min(map_w - 1);
                        let si = sy * map_w + sx;
                        let Some(u2) = n_uv2_map[si] else { continue };
                        let foot = n_foot_map[si] * nrm_foot_scale;
                        let mut dx = 0.0f32;
                        let mut dy = 0.0f32;
                        for l in &norm_layers {
                            let Some(ntex) = tex_cache.get(&l.normal).and_then(|o| o.as_ref()) else { continue };
                            let m_raw = if l.mask != 0 {
                                match tex_cache.get(&l.mask).and_then(|o| o.as_ref()) {
                                    Some(t) => t.sample(u2[0], u2[1], false, foot)[0].clamp(0.0, 1.0),
                                    None => continue,
                                }
                            } else {
                                1.0
                            };
                            let m = (m_raw * l.mask_scale).clamp(0.0, 1.0);
                            if m <= 1e-4 {
                                continue;
                            }
                            let tuv = tile_uv(u2, l.scale, l.offset, l.rotation_deg);
                            let tfoot = foot * l.scale[0].abs().max(l.scale[1].abs());
                            let w_nrm = if l.normal_mask_only || l.mode == 1 || l.tile == 0 {
                                (l.opacity * m).clamp(0.0, 1.0)
                            } else {
                                let ts = match tex_cache.get(&l.tile).and_then(|o| o.as_ref()) {
                                    Some(t) => t.sample(tuv[0], tuv[1], true, tfoot),
                                    None => continue,
                                };
                                let t_shaped = match l.mode {
                                    5 => {
                                        let t_val = (ts[0] * l.tile_scale).clamp(0.0, 1.0);
                                        shape_tile_weight(l, m, t_val, true)
                                    }
                                    6 => {
                                        let t_val = (ts[3] * l.tile_scale).clamp(0.0, 1.0);
                                        shape_tile_weight(l, m, t_val, false)
                                    }
                                    2 | 8 => (ts[0] * l.tile_scale).clamp(0.0, 1.0),
                                    _ => 1.0,
                                };
                                (l.opacity * m * t_shaped).clamp(0.0, 1.0)
                            };
                            if w_nrm <= 1e-4 {
                                continue;
                            }
                            let ns = ntex.sample(tuv[0], tuv[1], true, tfoot);
                            let mut lx = (ns[0] * 2.0 - 1.0) * l.normal_strength * w_nrm;
                            let mut ly = (ns[1] * 2.0 - 1.0) * l.normal_strength * w_nrm;
                            if l.scale[0] < 0.0 {
                                lx = -lx;
                            }
                            if l.scale[1] < 0.0 {
                                ly = -ly;
                            }
                            // `tile_uv` rotates UVs by `+rot`, so pulling the texture-space
                            // normal back into mesh tangent space uses the inverse `-rot`.
                            let (sr, cr) = l.rotation_deg.to_radians().sin_cos();
                            dx += cr * lx + sr * ly;
                            dy += -sr * lx + cr * ly;
                        }
                        if dx.abs() > 1e-5 || dy.abs() > 1e-5 {
                            let o = (ny * nt.w + nx) * 4;
                            let bx = nt.px[o] as f32 / 255.0 * 2.0 - 1.0;
                            let by = nt.px[o + 1] as f32 / 255.0 * 2.0 - 1.0;
                            let bz = (nt.px[o + 2] as f32 / 255.0 * 2.0 - 1.0).max(0.0);
                            let (nxv, nyv, nzv) = (bx + dx, by + dy, bz);
                            let len = (nxv * nxv + nyv * nyv + nzv * nzv).sqrt().max(1e-5);
                            nt.px[o] = ((nxv / len * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            nt.px[o + 1] = ((nyv / len * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            nt.px[o + 2] = ((nzv / len * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            any_norm_hit = true;
                        }
                    }
                }
                if any_norm_hit && painted_layers == 0 {
                    painted_layers = 1;
                }
            }
        }
    }

    painted_layers
}

/// Bake skin-overlay layers into a part's UV0 diffuse RGBA8 buffer (and
/// optionally its UV0 tangent-space normal RGBA8 buffer) using `TEXCOORD_2`
/// (`uv2`) and caller-provided textures + optional 3D `SkinAlbedoLut`.
/// Returns the number of layers that painted at least one texel.
#[allow(clippy::too_many_arguments)]
pub fn bake_rgba_with(
    px: &mut [u8],
    normal_out: Option<NormalTarget<'_>>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv2: &[[f32; 2]],
    indices: &[u32],
    layers: &[OverlayLayer],
    base_chromo: [f32; 3],
    lut: Option<&SkinAlbedoLut>,
    load: impl FnMut(u64) -> Option<Tex>,
) -> usize {
    bake_rgba_ex_with(px, normal_out, w, h, srgb, uv0, None, uv2, indices, layers, base_chromo, lut, load)
}

/// Bake skin-overlay layers into a diffuse RGBA8 buffer (`uv0`, which may be
/// `UV1` when `base_uv == 1`) and optional tangent-space normal buffer (in
/// `uv_norm` = `UV0` when `Some`, else `uv0`) using the retail `.ttpf` stores
/// and `skinalbedolut` under `game`.
#[allow(clippy::too_many_arguments)]
pub fn bake_rgba_ex(
    px: &mut [u8],
    normal_out: Option<NormalTarget<'_>>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv_norm: Option<&[[f32; 2]]>,
    uv2: &[[f32; 2]],
    indices: &[u32],
    layers: &[OverlayLayer],
    base_chromo: [f32; 3],
    game: &Path,
) -> usize {
    let lut = skin_albedo_lut(game).ok();
    bake_rgba_ex_with(px, normal_out, w, h, srgb, uv0, uv_norm, uv2, indices, layers, base_chromo, lut, |hash| {
        let (store, t) = crate::ttpf::global(game).get(hash)?;
        let (data, tw, th) = crate::ttpf::decode_rgba(t, &store.data(t).ok()?, 0).ok()?;
        (tw > 0 && th > 0).then_some(Tex { w: tw as usize, h: th as usize, px: data })
    })
}

/// Bake skin-overlay layers into a UV0 diffuse RGBA8 buffer (and optional
/// normal buffer) using the retail `.ttpf` stores and `skinalbedolut` under
/// `game`.
#[allow(clippy::too_many_arguments)]
pub fn bake_rgba(
    px: &mut [u8],
    normal_out: Option<NormalTarget<'_>>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv2: &[[f32; 2]],
    indices: &[u32],
    layers: &[OverlayLayer],
    base_chromo: [f32; 3],
    game: &Path,
) -> usize {
    bake_rgba_ex(px, normal_out, w, h, srgb, uv0, None, uv2, indices, layers, base_chromo, game)
}

/// Resolve all enabled [`OverlayLayer`]s for a list of `(preset_hex, opacity)`
/// entries filtered to `zone` (if `Some(z)`).
pub fn layers_for_presets(table: &Table, presets: &[(String, f32)], zone: Option<u8>) -> Vec<OverlayLayer> {
    let mut out = Vec::new();
    for (s, op) in presets {
        if *op <= 0.0 {
            continue;
        }
        let Ok(h) = u32::from_str_radix(s, 16) else { continue };
        for (z, mut l) in table.resolve(h) {
            if zone.is_none_or(|want| want == z) {
                l.opacity *= *op;
                out.push(l);
            }
        }
    }
    out
}

/// Export every non-zero `mask`, `tile`, and `normal` source map of `layers`
/// into `raw_textures/skin_overlays/` using `load` to decode each 64-bit hash.
pub fn export_overlay_raw_textures_with<F>(
    sink: &crate::rawtex::RawTexSink,
    part: &str,
    zone: u8,
    layers: &[OverlayLayer],
    mut load: F,
) where
    F: FnMut(u64) -> Option<(Vec<u8>, u32, u32)>,
{
    let mut cache: HashMap<u64, Option<(Vec<u8>, u32, u32)>> = HashMap::new();
    let note = format!("skin overlay zone {zone}");
    for l in layers {
        let material = format!("mode{}_slot{}", l.mode, l.slot);
        for (slot, hash) in [("mask", l.mask), ("tile", l.tile), ("normal", l.normal)] {
            if hash == 0 {
                continue;
            }
            let entry = cache.entry(hash).or_insert_with(|| load(hash));
            if let Some((px, w, h)) = entry.as_ref().filter(|(_, w, h)| *w > 0 && *h > 0) {
                let _ = sink.save_rgba(
                    "skin_overlays",
                    &format!("{hash:016x}.png"),
                    px,
                    *w,
                    *h,
                    crate::rawtex::RawTexMeta {
                        part: Some(part.to_string()),
                        material: Some(material.clone()),
                        slot: Some(slot.to_string()),
                        hash: Some(format!("{hash:016x}")),
                        note: Some(note.clone()),
                    },
                );
            }
        }
    }
}

/// Export raw native-resolution `mask`, `tile`, and `normal` source PNGs for
/// `layers` into `<raw_textures>/skin_overlays/`.
pub fn export_overlay_raw_textures(
    sink: &crate::rawtex::RawTexSink,
    part: &str,
    zone: u8,
    layers: &[OverlayLayer],
    game: &Path,
) {
    let set = crate::ttpf::global(game);
    export_overlay_raw_textures_with(sink, part, zone, layers, |hash| {
        let (store, t) = set.get(hash)?;
        let (data, skipped) = store.data_ex(t).ok()?;
        let mip = if skipped == 0 { 0 } else { store.best_mip(t)? };
        crate::ttpf::decode_rgba(t, &data, mip).ok()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_lut() -> SkinAlbedoLut {
        // Simple monotonic 2x2x2 LUT: higher melanin/hem darkens and reddens.
        let mut data = Vec::new();
        for z in 0..2 {
            let hem = z as f32;
            for y in 0..2 {
                let blend = y as f32;
                for x in 0..2 {
                    let mel = x as f32;
                    let r = (0.85 - 0.55 * mel - 0.15 * hem - 0.05 * blend).max(0.05);
                    let g = (0.60 - 0.42 * mel - 0.35 * hem - 0.05 * blend).max(0.02);
                    let b = (0.45 - 0.32 * mel - 0.30 * hem - 0.03 * blend).max(0.02);
                    data.push([r, g, b]);
                }
            }
        }
        SkinAlbedoLut { w: 2, h: 2, d: 2, data }
    }

    #[test]
    fn table_parses_appearance_library_skin_overlays_and_tones() {
        let pso = serde_json::json!({
            "objects": {
                "f0616cf224526cbf": [{
                    "name": 0xb060_9a70u32,
                    "d3b0dc1f": { "56e18aa8": 0.202, "ca2645cc": 0.264, "d0f032b0": 0.100 }
                }],
                "8a7e7db827a7a4ef": [{
                    "name": 0xb061_ee76u32,
                    "ec99182d": 0xb060_9a70u32,
                    "offsets": { "56e18aa8": -0.065, "ca2645cc": 0.300, "d0f032b0": -0.001 }
                }],
                "322dfbfa18a74dd2": [{
                    "name": 0x3d23_15c0u32,
                    "e05dc473": 5,
                    "1b4c7b84": 0.189,
                    "c4aa266e": 0.025,
                    "a26a90a6": -2.0,
                    "ec8428de": 0.300,
                    "saturation": 0.413,
                    "9c9664f5": 2.0,
                    "02e58abf": false,
                    "tint": 0xff00_0000u32,
                    "tintAmount": 0.5,
                    "tile": { "enable": true, "name": "f8598ee2a048fe8b" },
                    "ee3ef19c": { "enable": true, "name": "79f5c6664324ac1a" },
                    "f052b3d4": { "368c8ac3": 0xff00_0000u32, "b69e0ae8": 0xff00_0000u32, "ec69767e": 0xff00_0000u32, "brightRange": 0.55, "darkRange": 0.10 },
                    "upassengerNormals": { "scale": [11.7, 11.7, 11.7, 11.7], "offset": [-0.325, 0.46, -0.325, -0.325], "rotation": 0.0 }
                }],
                "5371d339aa690696": [{
                    "name": 0x6c3a_005au32,
                    "229ac1bf": 1,
                    "e05dc473": 5,
                    "d0d034f7": 0x3d23_15c0u32,
                    "8ee22d6b": 0.0,
                    "9a39b1a3": 1.0,
                    "Mask": { "enable": true, "name": "0471499411ced0b8" },
                    "upassengerNormals": { "scale": [1.0, 1.0, 1.0, 1.0], "offset": [0.0, 0.0, 0.0, 0.0], "rotation": 0.0 }
                }],
                "047633d98a641355": [{
                    "name": 0x961f_56bdu32,
                    "229ac1bf": 1,
                    "LAYERS": [{
                        "enable": true,
                        "name": 0x6c3a_005au32,
                        "d467ec33": 15,
                        "opacity": 1.0,
                        "f468dd2b": false,
                        "a5690cb7": { "enable": false, "name": "0000000000000000" },
                        "upassengerNormals": { "scale": [1.0, 1.0, 1.0, 1.0], "offset": [0.0, 0.0, 0.0, 0.0], "rotation": 0.0 }
                    }]
                }]
            }
        });
        let mut t = Table { version: VERSION, ..Default::default() };
        t.add(&pso);
        let c = t.chromophore(Some(0xb061_ee76));
        assert!((c[0] - 0.137).abs() < 1e-4 && (c[1] - 0.564).abs() < 1e-4 && (c[2] - 0.099).abs() < 1e-4);
        let res = t.resolve(0x961f_56bd);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].0, 1);
        assert_eq!(res[0].1.mode, 5);
        assert_eq!(res[0].1.mask, 0x0471_4994_11ce_d0b8);
        assert_eq!(res[0].1.tile, 0xf859_8ee2_a048_fe8b);
        assert_eq!(res[0].1.normal, 0x79f5_c666_4324_ac1a);
        assert!((res[0].1.delta_chromo[2] - 0.300).abs() < 1e-5);
    }

    #[test]
    fn bake_mode5_chromophore_darkens_and_reddens_masked_region() {
        let lut = synthetic_lut();
        let (w, h) = (8, 8);
        let mut px = vec![0u8; w * h * 4];
        for c in px.chunks_exact_mut(4) {
            c.copy_from_slice(&[180, 140, 115, 255]);
        }
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let uv2 = uv0;
        let idx = [0, 1, 2, 0, 2, 3];
        // Mask white only on right half (x >= 4).
        let mut mask_px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 4..w {
                mask_px[(y * w + x) * 4] = 255;
            }
        }
        let tile_px = vec![200u8; w * h * 4];
        let layer = OverlayLayer {
            mode: 5,
            slot: 15,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.15, -1.0, 0.5],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let n = bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv2, &idx, &[layer], [0.15, 0.5, 0.1], Some(&lut), |hash| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: tile_px.clone() }),
            _ => None,
        });
        assert_eq!(n, 1);
        // Unmasked left half untouched.
        assert_eq!(&px[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3], &[180, 140, 115]);
        // Masked right half darkened (especially green/blue due to hemoglobin).
        let p = &px[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3];
        assert!(p[1] < 110 && p[2] < 95 && p[0] > p[1], "expected darker/warmer chromophore shift, got {p:?}");
    }

    #[test]
    fn bake_mode6_gradient_tints_masked_region() {
        let (w, h) = (8, 8);
        let mut px = vec![0u8; w * h * 4];
        for c in px.chunks_exact_mut(4) {
            c.copy_from_slice(&[180, 150, 130, 255]);
        }
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = vec![255u8; w * h * 4];
        let mut tile_px = vec![0u8; w * h * 4];
        for c in tile_px.chunks_exact_mut(4) {
            c.copy_from_slice(&[255, 128, 0, 255]); // R=1 (ink1), G=0.5, B=0, A=1
        }
        let layer = OverlayLayer {
            mode: 6,
            slot: 19,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.0,
            use_gradient: true,
            tint: 0,
            tint_amount: 1.0,
            inks: [0xffff_0000, 0xff92_8400, 0],
            dark_range: 0.1,
            bright_range: 0.5,
            use_threshold: false,
            normal_mask_only: false,
        };
        let n = bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, |hash| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: tile_px.clone() }),
            _ => None,
        });
        assert_eq!(n, 1);
        let p = &px[(4 * w + 4) * 4..(4 * w + 4) * 4 + 3];
        assert!(p[1] < 110 && p[0] > p[1], "expected reddish-brown Mode 6 multiply tint, got {p:?}");
    }

    #[test]
    fn bake_mode2_no_mask_preserves_subtle_tile_values_without_binarizing() {
        let (w, h) = (8, 8);
        let mut px = vec![0u8; w * h * 4];
        for c in px.chunks_exact_mut(4) {
            c.copy_from_slice(&[200, 160, 130, 255]);
        }
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        // Subtle 4/255 vein value on left half, stronger 180/255 vein core on right half.
        let mut tile_px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 4 { 4u8 } else { 180u8 };
                tile_px[(y * w + x) * 4..((y * w + x) * 4 + 4)].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let layer = OverlayLayer {
            mode: 2,
            slot: 4,
            opacity: 0.25,
            layer_opacity: 1.0,
            mask: 0, // no mask -> m = 1.0 everywhere
            tile: 1,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0xff8a_6900, // teal/blue vein tint
            tint_amount: 1.0,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let n = bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, |hash| match hash {
            1 => Some(Tex { w, h, px: tile_px.clone() }),
            _ => None,
        });
        assert_eq!(n, 1);
        // Subtle left pixel (tile=4/255) must stay almost unchanged (within 2 RGB units), NOT binarized!
        let left = &px[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3];
        assert!(left[0] >= 198 && left[1] >= 158, "subtle tile value must not binarize when mask==0, got {left:?}");
        // Stronger right vein core should darken noticeably more than the left side.
        let right = &px[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3];
        assert!(right[0] + 10 < left[0], "expected vein core darker than subtle edge, left={left:?} right={right:?}");
    }

    #[test]
    fn bake_mode5_white_mask_ignores_bc1_border_noise_and_thresholds_freckles() {
        let lut = synthetic_lut();
        let (w, h) = (8, 8);
        let mut px = vec![0u8; w * h * 4];
        for c in px.chunks_exact_mut(4) {
            c.copy_from_slice(&[190, 150, 125, 255]);
        }
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = vec![255u8; w * h * 4]; // solid white face mask (m = 1.0)
        // Left half has 2/255 BC1 border noise; right half has 230/255 mole/freckle peak.
        let mut tile_px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 4 { 2u8 } else { 230u8 };
                tile_px[(y * w + x) * 4..((y * w + x) * 4 + 4)].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let mole = OverlayLayer {
            mode: 5,
            slot: 15,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 2.5,
            tile_scale: 1.8,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.20, 0.0, 0.0],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.0,
            bright_range: 0.0,
            use_threshold: false,
            normal_mask_only: false,
        };
        let n = bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv0, &idx, &[mole], [0.15, 0.5, 0.1], Some(&lut), |hash| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: tile_px.clone() }),
            _ => None,
        });
        assert_eq!(n, 1);
        // 2/255 BC1 noise must stay nearly invisible (not blown up to 1.0 crosshair lines).
        let border = &px[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3];
        assert!(border[0] >= 186 && border[1] >= 146, "BC1 border noise must not blow up at m=1, got {border:?}");
        // Actual mole peak must darken clearly.
        let peak = &px[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3];
        assert!(peak[0] < 160, "expected mole peak darkened, got {peak:?}");

        // Thresholded freckles (use_threshold=true, w_bias=-0.6): mid noise 100/255=0.39 is cut to 0, peak 230/255=0.90 survives.
        let mut px2 = vec![0u8; w * h * 4];
        for c in px2.chunks_exact_mut(4) {
            c.copy_from_slice(&[190, 150, 125, 255]);
        }
        let mut freckle_tile = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 4 { 100u8 } else { 230u8 };
                freckle_tile[(y * w + x) * 4..((y * w + x) * 4 + 4)].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let freckles = OverlayLayer {
            mode: 5,
            slot: 15,
            opacity: 0.5,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: -0.6,
            w_scale: 1.0,
            delta_chromo: [0.20, 0.0, 0.5],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.0,
            bright_range: 0.0,
            use_threshold: true,
            normal_mask_only: false,
        };
        let n2 = bake_rgba_with(&mut px2, None, w, h, true, &uv0, &uv0, &idx, &[freckles], [0.15, 0.5, 0.1], Some(&lut), |hash| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: freckle_tile.clone() }),
            _ => None,
        });
        assert_eq!(n2, 1);
        assert_eq!(&px2[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3], &[190, 150, 125], "sub-threshold noise must stay untouched");
        assert!(px2[(4 * w + 6) * 4 + 1] < 150, "above-threshold freckle peak must tint, got {:?}", &px2[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3]);
    }

    #[test]
    fn export_overlay_raw_textures_saves_mask_tile_normal() {
        let dir = std::env::temp_dir().join(format!("sixng_skinov_raw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sink = crate::rawtex::RawTexSink::new(&dir);
        let layer = OverlayLayer {
            mode: 2,
            slot: 1,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 0xaaa1,
            tile: 0xaaa2,
            normal: 0xaaa3,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.8,
            use_gradient: false,
            tint: 0,
            tint_amount: 1.0,
            inks: [0; 3],
            dark_range: 0.0,
            bright_range: 0.0,
            use_threshold: false,
            normal_mask_only: false,
        };
        export_overlay_raw_textures_with(&sink, "hand_test", 1, &[layer], |_| {
            Some((vec![128, 128, 255, 255].repeat(4), 2, 2))
        });
        assert_eq!(sink.file_count(), 3);
        assert_eq!(sink.entry_count(), 3);
        assert!(dir.join("skin_overlays").join("000000000000aaa1.png").is_file());
        assert!(dir.join("skin_overlays").join("000000000000aaa2.png").is_file());
        assert!(dir.join("skin_overlays").join("000000000000aaa3.png").is_file());
        let manifest = sink.write_manifest().unwrap().unwrap();
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(text.contains("\"skin overlay zone 1\""));
        assert!(text.contains("\"mode2_slot1\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bake_mode5_post_lut_v69_blend_attenuates_low_opacity_mottling_and_keeps_full_peaks() {
        let lut = synthetic_lut();
        let (w, h) = (4, 4);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = vec![255u8; w * h * 4];
        // Subtle noise tile scaled by 15.0 (peaks clip to 1.0, matching `cs_mandy` Mode 5 depigmentation).
        let tile_px = vec![30u8; w * h * 4];
        let mk_layer = |opacity: f32, delta_chromo: [f32; 3]| OverlayLayer {
            mode: 5,
            slot: 15,
            opacity,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 15.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo,
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.0,
            bright_range: 0.0,
            use_threshold: false,
            normal_mask_only: false,
        };
        let load = |hash: u64| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: tile_px.clone() }),
            _ => None,
        };

        // Low opacity (0.12) depigmentation: post-LUT `v69 = 1 - 0.12 = 0.88` mix keeps shift subtle (<= 4 sRGB counts),
        // preventing bright white vitiligo blotches.
        let mut px_low = vec![178, 138, 123, 255].repeat(w * h);
        let m5_low = mk_layer(0.12, [-0.5, 0.0, -0.5]);
        assert_eq!(bake_rgba_with(&mut px_low, None, w, h, true, &uv0, &uv0, &idx, &[m5_low], DEFAULT_CHROMOPHORE, Some(&lut), load), 1);
        let p_low = &px_low[0..3];
        assert!(p_low[0] >= 178 && p_low[0] <= 183, "low-opacity Mode 5 R shift should be subtle, got {p_low:?}");
        assert!(p_low[2] >= 123 && p_low[2] <= 129, "low-opacity Mode 5 B shift should be subtle, got {p_low:?}");

        // Full opacity (1.0) peak (`v69 = 0.0`): keeps full chromophore shift (e.g. areola center / moles).
        let mut px_full = vec![178, 138, 123, 255].repeat(w * h);
        let m5_full = mk_layer(1.0, [0.35, 0.0, 0.25]);
        assert_eq!(bake_rgba_with(&mut px_full, None, w, h, true, &uv0, &uv0, &idx, &[m5_full], DEFAULT_CHROMOPHORE, Some(&lut), load), 1);
        let p_full = &px_full[0..3];
        assert!(p_full[0] < 130 && p_full[1] < 100, "full-opacity Mode 5 peak must keep full darkening, got {p_full:?}");
    }

    #[test]
    fn bake_mode6_trilinear_mip_prevents_nyquist_grain_on_high_scale_tile() {
        // High-frequency 32x32 alternating checkerboard tile (`R=0` vs `R=255`, `G=128`, `A=255`)
        // tiled 8.5x into a 16x16 destination (~17x minification): without trilinear mipmapping,
        // mip-0 sampling aliases into harsh alternating light/dark pixels; with mipmapping it
        // converges smoothly to the tile mean.
        let (w, h) = (16, 16);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mut tile_px = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32 {
            for x in 0..32 {
                let r = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
                tile_px.extend_from_slice(&[r, 128, 0, 255]);
            }
        }
        let mask_px = vec![255u8; 4 * 4 * 4];
        let layer = OverlayLayer {
            mode: 6,
            slot: 19,
            opacity: 0.3,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 0,
            scale: [8.5, 8.5],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.0,
            use_gradient: true,
            tint: 0xff00_0000,
            tint_amount: 1.0,
            inks: [0xffff_0000, 0xff28_f90c, 0xff4b_a112],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let load = |hash: u64| match hash {
            1 => Some(Tex { w: 4, h: 4, px: mask_px.clone() }),
            2 => Some(Tex { w: 32, h: 32, px: tile_px.clone() }),
            _ => None,
        };
        let mut px = vec![180, 150, 140, 255].repeat(w * h);
        assert_eq!(bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, load), 1);
        let rs: Vec<u8> = px.chunks_exact(4).map(|p| p[0]).collect();
        let spread = rs.iter().copied().max().unwrap() - rs.iter().copied().min().unwrap();
        assert!(spread <= 4, "expected smooth mip-filtered result, got R spread={spread} ({rs:?})");
    }

    #[test]
    fn bake_gutter_dilation_fills_wide_inter_island_seam_margin() {
        // 32x32 canvas with a single covered strip at y in [0, 8) (v in [0, 0.25))
        // leaving an uncovered seam margin at y in [8, 24). With 16px BFS gutter
        // dilation, rows up to y = 23 must receive the overlay tint instead of
        // stopping at 4px (y = 11).
        let (w, h) = (32, 32);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 0.25], [0.0, 0.25]];
        let idx = [0, 1, 2, 0, 2, 3];
        let layer = OverlayLayer {
            mode: 8,
            slot: 10,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 0,
            tile: 0,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0xff20_4060,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let mut px = vec![200, 170, 150, 255].repeat(w * h);
        assert_eq!(bake_rgba_with(&mut px, None, w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, |_| None), 1);
        // 8 pixels outside the island (y = 15, x = 16) must be dilated and tinted (was untouched at 4px).
        let o_mid = (15 * w + 16) * 4;
        assert!(px[o_mid] < 120, "expected gutter at y=15 to be tinted, got {:?}", &px[o_mid..o_mid + 4]);
        // Far outside the 16px dilation reach (y = 30, x = 16) stays untouched.
        let o_far = (30 * w + 16) * 4;
        assert_eq!(px[o_far], 200);
    }

    #[test]
    fn bake_prioritizes_distinct_uv2_forearm_over_later_unsplit_waist_tri() {
        // Forearm tri occupies UV1 [0.5..0.8, 0.0..0.25] mapping to UV2 bottom half (v2 in [0.75..1.0], mask=255).
        // Un-split waist tri appears LATER in the exact same UV1 region with UV2 == UV1 (v2 in [0.0..0.25], mask=0).
        // Forearm must win so waist does not punch a pale ghost across the forearm.
        let (w, h) = (32, 32);
        let uv_base = [
            [0.5, 0.0], [0.8, 0.0], [0.8, 0.25], // forearm
            [0.5, 0.0], [0.8, 0.0], [0.8, 0.25], // un-split waist overlapping same UV1
        ];
        let uv2 = [
            [0.5, 0.75], [0.8, 0.75], [0.8, 1.0], // forearm UV2 -> bottom half (mask = 255)
            [0.5, 0.0], [0.8, 0.0], [0.8, 0.25],  // un-split waist UV2 == UV1 -> top half (mask = 0)
        ];
        let idx = [0, 1, 2, 3, 4, 5];
        let mut mask_px = vec![0u8; 8 * 8 * 4];
        for y in 4..8 {
            for x in 0..8 {
                let o = (y * 8 + x) * 4;
                mask_px[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let layer = OverlayLayer {
            mode: 8,
            slot: 10,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 0,
            normal: 0,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 0.0,
            use_gradient: false,
            tint: 0xff20_4060,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let mut px = vec![200, 170, 150, 255].repeat(w * h);
        let load = |hash: u64| (hash == 1).then(|| Tex { w: 8, h: 8, px: mask_px.clone() });
        assert_eq!(bake_rgba_with(&mut px, None, w, h, true, &uv_base, &uv2, &idx, &[layer], DEFAULT_CHROMOPHORE, None, load), 1);
        // Inside the overlapping forearm/waist triangle (x = 22, y = 2): must use forearm's UV2 (mask = 255, tinted).
        let o = (2 * w + 22) * 4;
        assert!(px[o] < 120, "forearm UV2 must win over later un-split waist tri, got {:?}", &px[o..o + 4]);
    }

    #[test]
    fn bake_rgba_ex_bakes_uv0_normals_when_diffuse_uses_uv1() {
        // Diffuse uses UV1 (right half [0.5..1.0, 0..1]), while normal map uses UV0 (left half [0..0.5, 0..1]).
        // Both map to full UV2 [0..1, 0..1] where mask=255 and normal tilts +X (R=192, G=128).
        let (w, h) = (16, 16);
        let uv1 = [[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]];
        let uv0 = [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]];
        let uv2 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = [255u8; 4 * 4 * 4].to_vec();
        let nrm_tile = [192u8, 128, 255, 255].repeat(4 * 4);
        let layer = OverlayLayer {
            mode: 6,
            slot: 10,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 0,
            normal: 2,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 1.0,
            use_gradient: false,
            tint: 0xff20_4060,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let mut diff = [200u8, 170, 150, 255].repeat(w * h);
        let mut nrm = [128u8, 128, 255, 255].repeat(w * h);
        let load = |hash: u64| match hash {
            1 => Some(Tex { w: 4, h: 4, px: mask_px.clone() }),
            2 => Some(Tex { w: 4, h: 4, px: nrm_tile.clone() }),
            _ => None,
        };
        let painted = bake_rgba_ex_with(
            &mut diff,
            Some(NormalTarget { px: &mut nrm, w, h }),
            w,
            h,
            true,
            &uv1,
            Some(&uv0),
            &uv2,
            &idx,
            &[layer],
            DEFAULT_CHROMOPHORE,
            None,
            load,
        );
        assert!(painted >= 1);
        // Normal map received +X tilt on the UV0 left half (x=4, y=8).
        let n_left = (8 * w + 4) * 4;
        assert!(nrm[n_left] >= 170, "UV0 left half should receive overlay +X normal, got {:?}", &nrm[n_left..n_left + 4]);
    }

    #[test]
    fn bake_normal_uses_tile_weight_preventing_bc1_border_seams_and_neutral_bias() {
        // Reproduces a sparse rotated Mode 5 mole overlay whose BC1 normal map has
        // quantized neutral (126, 126) in the interior, a 1-px (123, 125) border
        // along all 4 tile edges, and a raised bump only at the center spot where
        // the paired tile mask is non-zero.
        let (w, h) = (32, 32);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = vec![255u8; 8 * 8 * 4];
        let (tw, th) = (16, 16);
        let mut tile_px = vec![0u8; tw * th * 4];
        let mut nrm_px = vec![0u8; tw * th * 4];
        for y in 0..th {
            for x in 0..tw {
                let o = (y * tw + x) * 4;
                let border = x == 0 || y == 0 || x == tw - 1 || y == th - 1;
                let in_spot = (x >= 6 && x <= 9) && (y >= 6 && y <= 9);
                let tv = if in_spot { 255u8 } else { 0u8 };
                tile_px[o..o + 4].copy_from_slice(&[tv, tv, tv, 255]);
                let (nr, ng) = if in_spot {
                    (192u8, 128u8)
                } else if border {
                    (123u8, 125u8)
                } else {
                    (126u8, 126u8)
                };
                nrm_px[o..o + 4].copy_from_slice(&[nr, ng, 255, 255]);
            }
        }
        let mk_layer = |normal_mask_only: bool| OverlayLayer {
            mode: 5,
            slot: 15,
            opacity: 0.7,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 3,
            scale: [2.0, 2.0],
            offset: [0.0, 0.0],
            rotation_deg: 45.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 4.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 0.5,
            inks: [0; 3],
            dark_range: 0.0,
            bright_range: 0.0,
            use_threshold: false,
            normal_mask_only,
        };
        let load = |hash: u64| match hash {
            1 => Some(Tex { w: 8, h: 8, px: mask_px.clone() }),
            2 => Some(Tex { w: tw, h: th, px: tile_px.clone() }),
            3 => Some(Tex { w: tw, h: th, px: nrm_px.clone() }),
            _ => None,
        };

        // Default (`normal_mask_only = false`): blank tile regions (including 1-px
        // BC1 borders) stay untouched at neutral (128, 128, 255), while real spots
        // still receive strong normal perturbation.
        let mut diff = [180u8, 150, 130, 255].repeat(w * h);
        let mut nrm = [128u8, 128, 255, 255].repeat(w * h);
        bake_rgba_with(&mut diff, Some(NormalTarget { px: &mut nrm, w, h }), w, h, true, &uv0, &uv0, &idx, &[mk_layer(false)], DEFAULT_CHROMOPHORE, None, load);
        let mut untouched = 0usize;
        let mut bumped = 0usize;
        for p in nrm.chunks_exact(4) {
            if p[0] == 128 && p[1] == 128 && p[2] == 255 {
                untouched += 1;
            } else if p[0].abs_diff(128) >= 20 || p[1].abs_diff(128) >= 20 {
                bumped += 1;
            }
        }
        assert!(untouched > (w * h) / 2, "blank areas & tile borders must stay untouched, untouched={untouched}/{}", w * h);
        assert!(bumped > 0, "actual tile spot must still perturb normals");

        // Explicit `normal_mask_only = true` applies the normal map across the whole mask.
        let mut diff_mo = [180u8, 150, 130, 255].repeat(w * h);
        let mut nrm_mo = [128u8, 128, 255, 255].repeat(w * h);
        bake_rgba_with(&mut diff_mo, Some(NormalTarget { px: &mut nrm_mo, w, h }), w, h, true, &uv0, &uv0, &idx, &[mk_layer(true)], DEFAULT_CHROMOPHORE, None, load);
        let touched_mo = nrm_mo.chunks_exact(4).filter(|p| p[0] != 128 || p[1] != 128).count();
        assert_eq!(touched_mo, w * h, "mask-only flag should apply across all masked pixels");
    }

    #[test]
    fn bake_normal_mode6_weights_by_tile_alpha() {
        let (w, h) = (8, 8);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let mask_px = vec![255u8; w * h * 4];
        // Mode 6 uses tile.A: left half A=0 (must stay neutral), right half A=255 (must tilt +X).
        let mut tile_px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let a = if x < 4 { 0u8 } else { 255u8 };
                tile_px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, a]);
            }
        }
        let nrm_px = [192u8, 128, 255, 255].repeat(w * h);
        let layer = OverlayLayer {
            mode: 6,
            slot: 19,
            opacity: 1.0,
            layer_opacity: 1.0,
            mask: 1,
            tile: 2,
            normal: 3,
            scale: [1.0, 1.0],
            offset: [0.0, 0.0],
            rotation_deg: 0.0,
            mask_scale: 1.0,
            tile_scale: 1.0,
            pow_exp: 1.0,
            w_bias: 0.0,
            w_scale: 1.0,
            delta_chromo: [0.0; 3],
            normal_strength: 1.0,
            use_gradient: false,
            tint: 0,
            tint_amount: 1.0,
            inks: [0; 3],
            dark_range: 0.1,
            bright_range: 0.55,
            use_threshold: false,
            normal_mask_only: false,
        };
        let mut diff = [180u8, 150, 130, 255].repeat(w * h);
        let mut nrm = [128u8, 128, 255, 255].repeat(w * h);
        let load = |hash: u64| match hash {
            1 => Some(Tex { w, h, px: mask_px.clone() }),
            2 => Some(Tex { w, h, px: tile_px.clone() }),
            3 => Some(Tex { w, h, px: nrm_px.clone() }),
            _ => None,
        };
        bake_rgba_with(&mut diff, Some(NormalTarget { px: &mut nrm, w, h }), w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, load);
        assert_eq!(&nrm[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3], &[128, 128, 255], "Mode 6 tile.A==0 must not perturb normal");
        assert!(nrm[(4 * w + 6) * 4] >= 170, "Mode 6 tile.A==255 must tilt +X, got {:?}", &nrm[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3]);
    }

    #[test]
    fn bake_normal_uses_inverse_tangent_rotation_for_rotated_tiles() {
        // A pure +X texture-space normal (lx > 0, ly = 0) sampled with `tile_uv` rotated by +rot
        // pulls back into mesh tangent space via R(-rot): dx = cos(rot)*lx, dy = -sin(rot)*lx.
        // At +90 deg: (dx, dy) = (0, -lx) -> R ≈ 128, G < 100.
        // At +45 deg: (dx, dy) = (+0.707*lx, -0.707*lx) -> R > 150, G < 105.
        let (w, h) = (8, 8);
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        let nrm_px = [200u8, 128, 255, 255].repeat(4 * 4);
        let run = |rot: f32| -> [u8; 3] {
            let layer = OverlayLayer {
                mode: 5,
                slot: 15,
                opacity: 1.0,
                layer_opacity: 1.0,
                mask: 0,
                tile: 0,
                normal: 1,
                scale: [1.0, 1.0],
                offset: [0.0, 0.0],
                rotation_deg: rot,
                mask_scale: 1.0,
                tile_scale: 1.0,
                pow_exp: 1.0,
                w_bias: 0.0,
                w_scale: 1.0,
                delta_chromo: [0.0; 3],
                normal_strength: 1.0,
                use_gradient: false,
                tint: 0,
                tint_amount: 0.5,
                inks: [0; 3],
                dark_range: 0.0,
                bright_range: 0.0,
                use_threshold: false,
                normal_mask_only: false,
            };
            let mut diff = [180u8, 150, 130, 255].repeat(w * h);
            let mut nrm = [128u8, 128, 255, 255].repeat(w * h);
            bake_rgba_with(&mut diff, Some(NormalTarget { px: &mut nrm, w, h }), w, h, true, &uv0, &uv0, &idx, &[layer], DEFAULT_CHROMOPHORE, None, |hash| {
                (hash == 1).then(|| Tex { w: 4, h: 4, px: nrm_px.clone() })
            });
            let o = (4 * w + 4) * 4;
            [nrm[o], nrm[o + 1], nrm[o + 2]]
        };

        let n90 = run(90.0);
        assert!(n90[0].abs_diff(128) <= 2 && n90[1] < 100, "+90 deg tile rotation must map +X normal to -Y, got {n90:?}");
        let n45 = run(45.0);
        assert!(n45[0] > 150 && n45[1] < 105, "+45 deg tile rotation must map +X normal to (+X, -Y), got {n45:?}");
    }

    #[test]
    fn table_add_composes_mat_layer_and_preset_uv_transforms() {
        let pso = serde_json::json!({
            "objects": {
                "322dfbfa18a74dd2": [
                    {
                        "name": 0x1111_0001u32,
                        "e05dc473": 5,
                        "1b4c7b84": 1.0,
                        "c4aa266e": 0.10,
                        "a26a90a6": -0.50,
                        "ec8428de": 0.25,
                        "saturation": 1.5,
                        "9c9664f5": 0.0,
                        "02e58abf": false,
                        "tint": 0xff00_0000u32,
                        "tintAmount": 0.5,
                        "tile": { "enable": true, "name": "aaaabbbb00000001" },
                        "upassengerNormals": {
                            "scale": [2.5, 2.5, 2.5, 2.5],
                            "offset": [0.2, -0.1, 0.2, 0.2],
                            "rotation": 10.0
                        }
                    },
                    {
                        "name": 0x1111_0002u32,
                        "e05dc473": 5,
                        "1b4c7b84": 1.0,
                        "saturation": 1.0,
                        "tile": { "enable": true, "name": "aaaabbbb00000001" },
                        "upassengerNormals": {
                            "scale": [1.0, 1.0, 1.0, 1.0],
                            "offset": [0.0, 0.0, 0.0, 0.0],
                            "rotation": 0.0
                        }
                    }
                ],
                "5371d339aa690696": [
                    {
                        "name": 0x2222_0001u32,
                        "229ac1bf": 1,
                        "e05dc473": 5,
                        "d0d034f7": 0x1111_0001u32,
                        "Mask": { "enable": true, "name": "aaaabbbb00000002" },
                        "upassengerNormals": {
                            "scale": [3.4, 2.0, 3.4, 3.4],
                            "offset": [-0.3, 0.5, -0.3, -0.3],
                            "rotation": 45.0
                        }
                    },
                    {
                        "name": 0x2222_0002u32,
                        "229ac1bf": 1,
                        "e05dc473": 5,
                        "d0d034f7": 0x1111_0002u32,
                        "Mask": { "enable": true, "name": "aaaabbbb00000002" },
                        "upassengerNormals": {
                            "scale": [2.0, 2.0, 2.0, 2.0],
                            "offset": [0.25, -0.25, 0.25, 0.25],
                            "rotation": 90.0
                        }
                    }
                ],
                "047633d98a641355": [{
                    "name": 0x3333_0001u32,
                    "229ac1bf": 1,
                    "LAYERS": [
                        {
                            // Case A: mat + layer non-identity, preset override identity.
                            "enable": true,
                            "name": 0x2222_0001u32,
                            "d467ec33": 15,
                            "opacity": 0.8,
                            "upassengerNormals": {
                                "scale": [1.0, 1.0, 1.0, 1.0],
                                "offset": [0.0, 0.0, 0.0, 0.0],
                                "rotation": 0.0
                            }
                        },
                        {
                            // Case B: all three levels (mat + layer + preset override) non-identity.
                            "enable": true,
                            "name": 0x2222_0001u32,
                            "d467ec33": 16,
                            "opacity": 0.9,
                            "upassengerNormals": {
                                "scale": [0.5, 1.5, 0.5, 0.5],
                                "offset": [0.4, -0.2, 0.4, 0.4],
                                "rotation": 30.0
                            }
                        },
                        {
                            // Case C: mat identity, layer non-identity, preset override identity.
                            "enable": true,
                            "name": 0x2222_0002u32,
                            "d467ec33": 17,
                            "opacity": 1.0,
                            "upassengerNormals": {
                                "scale": [1.0, 1.0, 1.0, 1.0],
                                "offset": [0.0, 0.0, 0.0, 0.0],
                                "rotation": 0.0
                            }
                        }
                    ]
                }]
            }
        });
        let mut t = Table { version: VERSION, ..Default::default() };
        t.add(&pso);
        let res = t.resolve(0x3333_0001);
        assert_eq!(res.len(), 3);

        // Case A: mat (2.5, 2.5) * layer (3.4, 2.0) = (8.5, 5.0), offset (-0.1, 0.4), rot 55.0
        let la = &res[0].1;
        assert!((la.scale[0] - 8.5).abs() < 1e-4 && (la.scale[1] - 5.0).abs() < 1e-4, "case A scale: {:?}", la.scale);
        assert!((la.offset[0] - (-0.1)).abs() < 1e-4 && (la.offset[1] - 0.4).abs() < 1e-4, "case A offset: {:?}", la.offset);
        assert!((la.rotation_deg - 55.0).abs() < 1e-4, "case A rot: {}", la.rotation_deg);

        // Case B: (8.5, 5.0) * (0.5, 1.5) = (4.25, 7.5), offset (0.3, 0.2), rot 85.0
        let lb = &res[1].1;
        assert!((lb.scale[0] - 4.25).abs() < 1e-4 && (lb.scale[1] - 7.5).abs() < 1e-4, "case B scale: {:?}", lb.scale);
        assert!((lb.offset[0] - 0.3).abs() < 1e-4 && (lb.offset[1] - 0.2).abs() < 1e-4, "case B offset: {:?}", lb.offset);
        assert!((lb.rotation_deg - 85.0).abs() < 1e-4, "case B rot: {}", lb.rotation_deg);

        // Case C: identity mat * layer (2.0, 2.0), offset (0.25, -0.25), rot 90.0
        let lc = &res[2].1;
        assert!((lc.scale[0] - 2.0).abs() < 1e-4 && (lc.scale[1] - 2.0).abs() < 1e-4, "case C scale: {:?}", lc.scale);
        assert!((lc.offset[0] - 0.25).abs() < 1e-4 && (lc.offset[1] - (-0.25)).abs() < 1e-4, "case C offset: {:?}", lc.offset);
        assert!((lc.rotation_deg - 90.0).abs() < 1e-4, "case C rot: {}", lc.rotation_deg);

        // Raw-hash PSO JSON (when optional `work/names` dictionary is not loaded) must parse identically.
        let pso_raw = serde_json::json!({
            "objects": {
                "322dfbfa18a74dd2": [{
                    "name": 0x4444_0001u32,
                    "e05dc473": 5,
                    "1b4c7b84": 1.0,
                    "19ce1201": 1.5,
                    "eb4744c3": 0xff11_2233u32,
                    "tile": { "91053a31": true, "name": "aaaabbbb00000001" },
                    "upassengerNormals": {
                        "scale": [2.5, 2.5, 2.5, 2.5],
                        "a13c79ef": [0.2, -0.1, 0.2, 0.2],
                        "rotation": 10.0
                    }
                }],
                "5371d339aa690696": [{
                    "name": 0x4444_0002u32,
                    "229ac1bf": 1,
                    "e05dc473": 5,
                    "d0d034f7": 0x4444_0001u32,
                    "19ce1201": 2.25,
                    "faf8f32f": { "91053a31": true, "name": "aaaabbbb00000002" },
                    "upassengerNormals": {
                        "scale": [3.4, 2.0, 3.4, 3.4],
                        "a13c79ef": [-0.3, 0.5, -0.3, -0.3],
                        "rotation": 45.0
                    }
                }],
                "047633d98a641355": [{
                    "name": 0x4444_0003u32,
                    "229ac1bf": 1,
                    "0bcbf2cf": [{
                        "91053a31": true,
                        "name": 0x4444_0002u32,
                        "d467ec33": 15,
                        "opacity": 0.8,
                        "upassengerNormals": {
                            "scale": [1.0, 1.0, 1.0, 1.0],
                            "a13c79ef": [0.0, 0.0, 0.0, 0.0],
                            "rotation": 0.0
                        }
                    }]
                }]
            }
        });
        let mut tr = Table { version: VERSION, ..Default::default() };
        tr.add(&pso_raw);
        let rr = tr.resolve(0x4444_0003);
        assert_eq!(rr.len(), 1);
        let lr = &rr[0].1;
        assert_eq!(lr.mask, 0xaaaa_bbbb_0000_0002);
        assert_eq!(lr.tint, 0xff11_2233);
        assert!((lr.mask_scale - 2.25).abs() < 1e-4 && (lr.tile_scale - 1.5).abs() < 1e-4);
        assert!((lr.scale[0] - 8.5).abs() < 1e-4 && (lr.scale[1] - 5.0).abs() < 1e-4);
        assert!((lr.offset[0] - (-0.1)).abs() < 1e-4 && (lr.offset[1] - 0.4).abs() < 1e-4);
        assert!((lr.rotation_deg - 55.0).abs() < 1e-4);
    }
}
