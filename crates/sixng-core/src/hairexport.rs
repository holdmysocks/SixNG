//! Strand hair in model exports: the full strand set the game grows from a
//! groom's guides (`Groom::coat`, by the game's generation arithmetic in
//! `hairgen`), written as line strips with the per-strand values Blender's
//! hair curves use: root UV, width along the strand, clump and colour
//! variant. `scripts/blender_hair_curves.py` turns such a GLB into hair
//! curves objects.
//!
//! Every point of a piece carries:
//! - `TEXCOORD_0`: the strand's root UV (the barycentric blend of its
//!   three guides' root UVs; the same for every point of the strand),
//! - `_WIDTH`: the strand's width (metres) at that point: with the game's
//!   strand tables, the width and thickness curve of the strand variant's
//!   parameter ramp (`slot_params`), as the viewer draws it; else the
//!   groom's stored width and taper,
//! - `_CLUMP`: the strand's clump (1-based; 0 = a scattered strand),
//! - `_VARIANT`: the strand's colour variant 0-3 (which of the four colour
//!   ramps of its colour set the game's strand shader takes),
//! - `COLOR_0` (when the piece's colours are known, `HairColour`): the
//!   strand's colour at that point, linear RGB.
//!
//! Before the strands are grown, the guides are settled as the viewer
//! settles them (`Groom::settle_in`: gravity, rest lengths, the pull back
//! to the stored shape), out of the body's colliders
//! (`character_colliders`: the body bound's round pieces and boxes and
//! those of the garments, as the viewer builds them) and, for scalp hair
//! under a hat, inside its crown; the strands are then grown with the
//! style pass damped near the colliders (`Groom::coat_with`).
//!
//! Each mesh's extras give `points_per_strand`, `strands`, the piece's slot,
//! placeholder, bone and groom offset, and in a character export
//! `head_mesh` and `head_uv_set`: the head mesh and which of its UV sets
//! (`TEXCOORD_n`) the root UVs are coordinates in (`root_uv_set`).
use crate::gltf::StrandPrim;
use crate::groom::{Coat, Colliders, Cuboid, Groom, MatMap, Shell, Surface, Taper};
use serde_json::{json, Value};

#[path = "haircards.rs"]
pub mod haircards;

/// How much of the hair to write.
#[derive(Debug, Clone)]
pub struct Options {
    /// Share of the strands the groom stores, 0..1.
    pub density: f32,
    /// At most this many strands per piece (0 = no cap).
    pub max_strands: usize,
    /// Points per strand, resampled along its length (0 = as stored).
    pub points: usize,
    /// Also write each piece's guide strands, as `<piece>_guides`.
    pub guides: bool,
    /// Settle the guides before growing the strands (`Groom::settle_in`),
    /// as the viewer does; false keeps the stored guides.
    pub settle: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { density: 1.0, max_strands: 0, points: 0, guides: true, settle: true }
    }
}

/// The share of `g`'s stored strands that `o` asks for.
pub fn share(g: &Groom, o: &Options) -> f32 {
    let mut s = o.density.clamp(0.0, 1.0);
    let stored = g.grown_strands();
    if o.max_strands > 0 && stored > 0 {
        s = s.min(o.max_strands as f32 / stored as f32);
    }
    s
}

/// `pts` (one strand) resampled to `k` points evenly spaced along its
/// length. The points past a strand's cut repeat its last one, so they
/// are dropped first.
pub fn resample(pts: &[[f32; 3]], k: usize) -> Vec<[f32; 3]> {
    if k < 2 || pts.len() < 2 {
        return pts.to_vec();
    }
    let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    let mut acc = vec![0.0f32];
    for w in pts.windows(2) {
        acc.push(acc.last().unwrap() + d(w[0], w[1]));
    }
    let total = *acc.last().unwrap();
    if total <= 0.0 {
        return vec![pts[0]; k];
    }
    let mut out = Vec::with_capacity(k);
    let mut seg = 0;
    for i in 0..k {
        let t = total * i as f32 / (k - 1) as f32;
        while seg + 2 < acc.len() && acc[seg + 1] < t {
            seg += 1;
        }
        let span = (acc[seg + 1] - acc[seg]).max(1e-12);
        let f = ((t - acc[seg]) / span).clamp(0.0, 1.0);
        let (a, b) = (pts[seg], pts[seg + 1]);
        out.push([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]);
    }
    out
}

/// The colours of a piece's strands, as the viewer draws them: per colour
/// variant, the colour along the strand.
pub enum HairColour {
    /// The game's colour set (`hairtone::StrandData`): four colour ramps,
    /// the atlas colour (sRGB-encoded) along the strand.
    Set(Box<[crate::hairtone::ColourRamp; 4]>),
    /// Without the strand tables: the item's colour preset per variant, its
    /// two colours from root to tip (`hairtone::ramp`, taken as linear).
    Presets(Box<[crate::hairtone::Preset; 4]>),
}

impl HairColour {
    /// Linear RGB of variant `variant` at `t` along the strand (0 root, 1 tip).
    pub fn at(&self, variant: u8, t: f32) -> [f32; 3] {
        let v = (variant & 3) as usize;
        match self {
            HairColour::Set(r) => r[v].at(t).map(|x| {
                let x = x.clamp(0.0, 1.0);
                if x < 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
            }),
            HairColour::Presets(p) => crate::hairtone::ramp(p[v].a, p[v].b, t),
        }
    }

    /// True when every stop of all four ramps is pure white (`>= 0.99`, such as
    /// `Albedo_White_000`, `Fur_Albedo_White_00`, or `Pure_White`), indicating
    /// the game multiplies the strand colour by the underlying skin or garment
    /// albedo (`mix(C, C * T, groom.tint_weight)`).
    pub fn is_albedo_tinted(&self) -> bool {
        match self {
            HairColour::Set(r) => is_albedo_tinted_colour_set(r),
            HairColour::Presets(_) => false,
        }
    }
}

/// True when every colour stop of a 4-ramp strand colour set is pure white
/// (`>= 0.99`), meaning the underlying skin or garment albedo drives the fur
/// colour via `mix(C, C * T, groom.tint_weight)`.
pub fn is_albedo_tinted_colour_set(ramps: &[crate::hairtone::ColourRamp; 4]) -> bool {
    ramps.iter().all(|r| r.stops.iter().all(|c| c.iter().all(|&x| x >= 0.99)))
}

/// Wardrobe item category of each strand slot, as the outfit's strand
/// colour items name it (`pedlook::Outfit::strand_colours`).
pub const SLOT_CATEGORY: [(&str, &str); 5] = [("hair", "864b03ae"), ("brows", "7c50ad43"), ("lashes", "83a664e7"), ("beard", "44d2709f"), ("body hair", "a228cc57")];

/// The colours of a strand slot of an outfit, as the viewer picks them:
/// the colour set the outfit's colour item gives the slot's category, else
/// the one the slot's item names (its hair preset), looked up in the game's
/// strand tables; without a set there, the item's own colour presets
/// (unless their flag marks them as not a hair colour). Returns the
/// colours and the set's name hash.
pub fn slot_colour(outfit: &crate::pedlook::Outfit, slot: &str, tables: Option<&crate::hairtone::StrandData>, presets: Option<&crate::hairtone::Table>) -> Option<(HairColour, u32)> {
    let hex = |h: &str| u32::from_str_radix(h, 16).ok();
    let part = outfit.parts.iter().find(|p| p.strands && p.slot == slot);
    let preset = part.and_then(|p| p.hair_preset.as_deref()).and_then(hex);
    let item_set = part.and_then(|p| p.hair_colour_set.as_deref()).and_then(hex);
    let cat = SLOT_CATEGORY.iter().find(|c| c.0 == slot).map(|c| c.1);
    let outfit_set = cat.and_then(|c| outfit.strand_colours.iter().find(|x| x.0 == c)).and_then(|x| hex(&x.1));
    let outfit_family = cat.and_then(|c| outfit.strand_colour_families.iter().find(|x| x.0 == c)).and_then(|x| hex(&x.1));
    let override_set = outfit_set.or(item_set);
    let set = override_set.or(preset)?;
    if let Some(cs) = tables.and_then(|t| t.colour_set(set)) {
        return Some((HairColour::Set(Box::new(cs.clone())), set));
    }
    let pr = presets?;
    if let Some(s) = override_set {
        if let Some(v) = pr.variants(s).filter(|v| !v[0].flag) {
            return Some((HairColour::Presets(Box::new(v)), s));
        }
        if let Some(fh) = outfit_family.and_then(crate::hairtone::family_fallback_preset) {
            if let Some(v) = pr.variants(fh).filter(|v| !v[0].flag) {
                return Some((HairColour::Presets(Box::new(v)), fh));
            }
        }
    }
    let p = preset?;
    let v = pr.variants(p)?;
    (!v[0].flag).then(|| (HairColour::Presets(Box::new(v)), p))
}

/// Like [`slot_colour`], also falling back to the strand asset's own colour set
/// in `asset_sets` when neither the outfit's `strand_colours` nor the wardrobe
/// item names one (e.g. `lashes` or `beard` stubble assets whose colour comes
/// directly from `hair_asset_sets`).
pub fn slot_colour_with_assets(
    outfit: &crate::pedlook::Outfit,
    slot: &str,
    asset_sets: &crate::hairsets::AssetSets,
    tables: Option<&crate::hairtone::StrandData>,
    presets: Option<&crate::hairtone::Table>,
) -> Option<(HairColour, u32)> {
    if let Some(c) = slot_colour(outfit, slot, tables, presets) {
        return Some(c);
    }
    let part = outfit.parts.iter().find(|p| p.strands && p.slot == slot)?;
    let guid = part.guid.as_deref().and_then(|g| u64::from_str_radix(g, 16).ok())?;
    let set = asset_sets.of(guid).map(|s| s.colour).filter(|&c| c != 0)?;
    if let Some(cs) = tables.and_then(|t| t.colour_set(set)) {
        return Some((HairColour::Set(Box::new(cs.clone())), set));
    }
    let v = presets?.variants(set)?;
    (!v[0].flag).then(|| (HairColour::Presets(Box::new(v)), set))
}

/// Resolve a strand slot's wardrobe `MaterialMapPreset` (`0x2cd31b46`) through
/// `hair_tables.json["material_map_presets"]`, returning `(texture_name, ttpf_hash)`.
pub fn slot_mat_map(outfit: &crate::pedlook::Outfit, slot: &str, tables: Option<&serde_json::Value>) -> Option<(String, u64)> {
    let preset = outfit
        .parts
        .iter()
        .find(|p| p.strands && p.slot == slot)
        .and_then(|p| p.material_map_preset.as_deref())
        .and_then(|h| u32::from_str_radix(h, 16).ok())?;
    let (tex, hash) = crate::hairtables::resolve_material_map_texture(tables?, preset)?;
    Some((tex.to_string(), hash))
}

/// Parameter set per hair slot for a piece whose hair asset names none
/// (each asset names its own, `hairsets`): the sets one character's assets
/// name.
pub const DEFAULT_PARAMSETS: [(&str, &str); 3] = [("hair", "Long_HighGloss_000"), ("brows", "Eyebrows_MidGloss_000"), ("lashes", "Eyelashes_HighGloss_002")];

/// The strand parameter set of a slot, as the viewer picks it: the one the
/// hair asset `guid` names (`hairsets`), else the slot's default
/// (`DEFAULT_PARAMSETS`). Returns the set's name hash.
pub fn slot_param_set(sets: &crate::hairsets::AssetSets, guid: Option<&str>, slot: &str) -> Option<u32> {
    let asset = guid.and_then(|g| u64::from_str_radix(g, 16).ok()).and_then(|g| sets.of(g)).map(|s| s.param).filter(|&p| p != 0);
    asset.or_else(|| DEFAULT_PARAMSETS.iter().find(|d| d.0 == slot).map(|d| crate::meta7a::joaat(&d.1.to_ascii_lowercase())))
}

/// Animal fur strand colour & parameter sets resolved from `hairsets` by the
/// fur placeholder's 64-bit asset ID (`meta7a::asset_id(placeholder)`).
pub fn animal_fur_sets<'a>(
    sets: &crate::hairsets::AssetSets,
    placeholder: &str,
    tables: Option<&'a crate::hairtone::StrandData>,
) -> (Option<(HairColour, u32)>, Option<u32>, Option<&'a [crate::hairtone::ParamRamp; 4]>) {
    let guid = crate::meta7a::asset_id(placeholder);
    let Some(s) = sets.of(guid) else {
        return (None, None, None);
    };
    let colour = (s.colour != 0)
        .then(|| tables.and_then(|t| t.colour_set(s.colour)).map(|cs| (HairColour::Set(Box::new(cs.clone())), s.colour)))
        .flatten();
    let pset = (s.param != 0).then_some(s.param);
    let params = pset.and_then(|n| tables?.param_set(n));
    (colour, pset, params)
}

/// Clothing-with-fur strand colour & parameter sets resolved from `hairsets`
/// (by wardrobe asset GUID or drawable `asset_id(placeholder)`). Returns
/// `(colour, param_set_hash, param_ramps, needs_surface_tint)` where
/// `needs_surface_tint` is true when the colour set is absent or pure white
/// (`Albedo_White_000` / `Fur_Albedo_White_00`), so the strands should be
/// tinted by the underlying garment mesh's baked/tinted albedo.
pub fn garment_fur_sets<'a>(
    sets: &crate::hairsets::AssetSets,
    guid: Option<&str>,
    placeholder: &str,
    tables: Option<&'a crate::hairtone::StrandData>,
) -> (Option<(HairColour, u32)>, Option<u32>, Option<&'a [crate::hairtone::ParamRamp; 4]>, bool) {
    let s = guid
        .and_then(|g| u64::from_str_radix(g, 16).ok())
        .and_then(|g| sets.of(g))
        .or_else(|| sets.of(crate::meta7a::asset_id(placeholder)));
    let Some(s) = s else {
        return (None, None, None, true);
    };
    let colour = (s.colour != 0)
        .then(|| tables.and_then(|t| t.colour_set(s.colour)).map(|cs| (HairColour::Set(Box::new(cs.clone())), s.colour)))
        .flatten();
    let pset = (s.param != 0).then_some(s.param);
    let params = pset.and_then(|n| tables?.param_set(n));
    let needs_surface_tint = colour.as_ref().is_none_or(|(c, _)| c.is_albedo_tinted());
    (colour, pset, params, needs_surface_tint)
}

/// Direct-UV surface albedo texture attached to [`SkinTint`] for one material
/// group of a garment (supports multi-material garments without falling back to
/// cross-material nearest-vertex sampling).
struct SurfaceUvTex {
    w: u32,
    h: u32,
    rgba: std::sync::Arc<Vec<u8>>,
    factor: [f32; 3],
    tint_mask: bool,
    verts: Vec<([f32; 3], [f32; 2])>,
}

/// Resolved display metadata for one exported hair/fur piece, written
/// consistently into `.hair.glb` extras (both curves and polygon meshes),
/// `export.log` / outfit manifests, and Alembic `.hair.abc` metadata.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct HairPieceMeta {
    /// Localized Barbershop hairstyle display name (when resolved from `shops`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hairstyle_name: Option<String>,
    /// Resolved hair colour preset display name (Barbershop dye, colour set, or CLI swatch/hex).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_name: Option<String>,
    /// `ped_tint_hair` palette row index when selected from the palette.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_palette_index: Option<u8>,
    /// Hair preset hash (`08x`) when a hair preset is active or overridden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hair_preset_hash: Option<String>,
    /// Strand colour-set hash (`08x`) when a colour set is active or overridden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_set_hash: Option<String>,
    /// Representative root colour in linear RGB (`[0..1]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_linear: Option<[f32; 3]>,
    /// Representative tip colour in linear RGB (`[0..1]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_linear: Option<[f32; 3]>,
    /// Representative swatch in sRGB (`[0..255]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swatch_srgb: Option<[u8; 3]>,
}

fn linear_channel_to_srgb_u8(x: f32) -> u8 {
    let x = x.clamp(0.0, 1.0);
    let s = if x < 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Resolve hairstyle display name, colour preset name/index, preset & colour-set
/// hashes, and representative root/tip linear RGB for one exported hair piece.
#[allow(clippy::too_many_arguments)]
pub fn resolve_piece_meta(
    placeholder: &str,
    item_id: Option<&str>,
    hair_preset_hex: Option<&str>,
    colour: Option<(&HairColour, u32)>,
    colour_override: Option<&crate::hairtone::HairColourOverride>,
    shops: Option<&crate::shops::ShopCatalog>,
    tables: Option<&crate::hairtone::StrandData>,
) -> HairPieceMeta {
    use crate::hairtone::HairColourOverride;

    let hairstyle_name = shops.and_then(|sc| {
        item_id
            .and_then(|id| sc.display_name_for_item(id))
            .or_else(|| sc.display_name_for_drawable(placeholder))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    });

    let mut colour_palette_index = None;
    let mut hair_preset_hash = hair_preset_hex
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let mut colour_set_u32 = colour.map(|(_, set)| set).filter(|&h| h != 0);
    let mut swatch_srgb = None;

    let mut colour_name = match colour_override {
        Some(HairColourOverride::ColourSet { hash, name }) => {
            if *hash != 0 {
                colour_set_u32 = Some(*hash);
            }
            Some(name.clone())
        }
        Some(HairColourOverride::Preset { hash, name }) => {
            if *hash != 0 {
                hair_preset_hash = Some(format!("{hash:08x}"));
            }
            Some(name.clone())
        }
        Some(HairColourOverride::Rgb { srgb, name, palette_index }) => {
            colour_palette_index = *palette_index;
            swatch_srgb = Some(*srgb);
            colour_set_u32 = None;
            Some(name.clone())
        }
        None => None,
    };

    if colour_name.is_none() {
        if let Some(h) = colour_set_u32 {
            colour_name = shops
                .and_then(|sc| sc.hair_dye_label_for_colour_set(h))
                .map(str::to_string)
                .or_else(|| {
                    tables
                        .and_then(|t| t.colour_set_name(h))
                        .map(crate::hairtone::human_colour_set_name)
                });
        }
    }
    if colour_name.is_none() {
        if let Some(hp_hex) = hair_preset_hash.as_deref() {
            if let Ok(hp_u32) = u32::from_str_radix(hp_hex.trim_start_matches("0x"), 16) {
                colour_name = shops
                    .and_then(|sc| sc.hair_dye_label_for_colour_set(hp_u32))
                    .map(str::to_string)
                    .or_else(|| {
                        tables
                            .and_then(|t| t.colour_set_name(hp_u32))
                            .map(crate::hairtone::human_colour_set_name)
                    });
            }
        }
    }

    let (root_linear, tip_linear) = if let Some((c, _)) = colour {
        let root = c.at(0, 0.0).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        let tip = c.at(0, 1.0).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        if swatch_srgb.is_none() {
            let mid = c.at(0, 0.35);
            swatch_srgb = Some(mid.map(linear_channel_to_srgb_u8));
        }
        (Some(root), Some(tip))
    } else {
        (None, None)
    };

    HairPieceMeta {
        hairstyle_name,
        colour_name,
        colour_palette_index,
        hair_preset_hash,
        colour_set_hash: colour_set_u32.map(|h| format!("{h:08x}")),
        root_linear,
        tip_linear,
        swatch_srgb,
    }
}

/// Write populated [`HairPieceMeta`] fields into a glTF `extras` or manifest JSON object.
pub fn apply_piece_meta_to_json(target: &mut Value, meta: &HairPieceMeta) {
    let Some(obj) = target.as_object_mut() else {
        return;
    };
    if let Some(n) = &meta.hairstyle_name {
        obj.insert("hairstyle_name".into(), json!(n));
    }
    if let Some(n) = &meta.colour_name {
        obj.insert("colour_name".into(), json!(n));
    }
    if let Some(idx) = meta.colour_palette_index {
        obj.insert("colour_palette_index".into(), json!(idx));
    }
    if let Some(h) = &meta.hair_preset_hash {
        obj.insert("hair_preset".into(), json!(h));
    }
    if let Some(h) = &meta.colour_set_hash {
        obj.entry("colour_set").or_insert_with(|| json!(h));
    }
    if let Some(rgb) = meta.root_linear {
        obj.insert("colour_root_linear".into(), json!(rgb));
    }
    if let Some(rgb) = meta.tip_linear {
        obj.insert("colour_tip_linear".into(), json!(rgb));
    }
    if let Some(srgb) = meta.swatch_srgb {
        obj.insert("colour_swatch_srgb".into(), json!(srgb));
    }
}

/// Format a concise, human-readable `export.log` summarizing exported hair
/// pieces (hairstyle display name, colour preset name/index, preset &
/// colour-set hashes, and linear RGB).
pub fn format_hair_export_log(target_name: &str, hair_report: &Value) -> String {
    let mut lines = Vec::new();
    lines.push(format!("SixNG Hair Export Log: {target_name}"));
    if let Some(fmt) = hair_report["format"].as_str() {
        lines.push(format!("format={fmt}"));
    }
    if let Some(f) = hair_report["file"].as_str() {
        if let Some(fname) = std::path::Path::new(f).file_name().and_then(|s| s.to_str()) {
            lines.push(format!("hair_glb={fname}"));
        }
    }
    if let Some(f) = hair_report["abc_file"].as_str() {
        if let Some(fname) = std::path::Path::new(f).file_name().and_then(|s| s.to_str()) {
            lines.push(format!("hair_abc={fname}"));
        }
    }
    if let Some(pieces) = hair_report["pieces"].as_array() {
        for p in pieces {
            let name = p["name"].as_str().unwrap_or("piece");
            let slot = p["slot"].as_str().unwrap_or("");
            let mut parts = vec![format!("piece={name}"), format!("slot={slot}")];
            if let Some(hs) = p["hairstyle_name"].as_str() {
                parts.push(format!("hairstyle=\"{hs}\""));
            }
            if let Some(ph) = p["placeholder"].as_str() {
                parts.push(format!("placeholder={ph}"));
            }
            if let Some(cn) = p["colour_name"].as_str() {
                parts.push(format!("colour=\"{cn}\""));
            }
            if let Some(pi) = p["colour_palette_index"].as_u64() {
                parts.push(format!("palette_index={pi}"));
            }
            if let Some(hp) = p["hair_preset"].as_str() {
                parts.push(format!("hair_preset={hp}"));
            }
            if let Some(cs) = p["colour_set"].as_str() {
                parts.push(format!("colour_set={cs}"));
            }
            if let Some(arr) = p["colour_root_linear"].as_array().filter(|a| a.len() == 3) {
                parts.push(format!(
                    "root_linear=[{:.4},{:.4},{:.4}]",
                    arr[0].as_f64().unwrap_or(0.0),
                    arr[1].as_f64().unwrap_or(0.0),
                    arr[2].as_f64().unwrap_or(0.0),
                ));
            }
            if let Some(arr) = p["colour_tip_linear"].as_array().filter(|a| a.len() == 3) {
                parts.push(format!(
                    "tip_linear=[{:.4},{:.4},{:.4}]",
                    arr[0].as_f64().unwrap_or(0.0),
                    arr[1].as_f64().unwrap_or(0.0),
                    arr[2].as_f64().unwrap_or(0.0),
                ));
            }
            if let Some(arr) = p["colour_swatch_srgb"].as_array().filter(|a| a.len() == 3) {
                parts.push(format!(
                    "swatch=#{:02x}{:02x}{:02x}",
                    arr[0].as_u64().unwrap_or(0),
                    arr[1].as_u64().unwrap_or(0),
                    arr[2].as_u64().unwrap_or(0),
                ));
            }
            lines.push(parts.join(" "));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Write `export.log` beside exported hair files in `dir`.
pub fn write_hair_export_log(
    dir: &std::path::Path,
    target_name: &str,
    hair_report: &Value,
) -> std::io::Result<std::path::PathBuf> {
    let path = dir.join("export.log");
    let text = format_hair_export_log(target_name, hair_report);
    crate::atomic::write(&path, text.into_bytes())?;
    Ok(path)
}

/// Spatial index of an exported animal/character model's skin or garment linear
/// RGB colours (RAGE Z-up metres), for per-strand `mix(C, C * T, groom.tint_weight)`
/// fur tinting matching Model Viewer.
pub struct SkinTint {
    cell: f32,
    grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3])>>,
    all: Vec<([f32; 3], [f32; 3])>,
    uv_surfaces: Vec<SurfaceUvTex>,
}

impl SkinTint {
    /// Build a spatial colour index from raw `(pos_rage_zup, linear_rgb)` samples.
    pub fn new(samples: Vec<([f32; 3], [f32; 3])>) -> Option<Self> {
        Self::with_uv_surfaces(samples, Vec::new())
    }

    fn with_uv_surfaces(samples: Vec<([f32; 3], [f32; 3])>, uv_surfaces: Vec<SurfaceUvTex>) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let cell = 0.05f32;
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3])>> = Default::default();
        for &(p, c) in &samples {
            let key = ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32, (p[2] / cell).floor() as i32);
            grid.entry(key).or_default().push((p, c));
        }
        Some(Self { cell, grid, all: samples, uv_surfaces })
    }

    /// Sample skin vertex linear RGB colours from an exported model GLB
    /// (decoding embedded PNG base-color textures + `baseColorFactor`,
    /// skipping eye/teeth/fur meshes; positions converted to RAGE Z-up).
    pub fn from_glb(model: &[u8]) -> Option<Self> {
        Self::from_glb_in(model, None, None)
    }

    /// Like [`SkinTint::from_glb`], also resolving external PNG texture URIs
    /// relative to `base_dir` and optionally restricting sampling to a single
    /// drawable name (`only_drawable`, case-insensitive, for clothing-with-fur
    /// pieces so adjacent garments never bleed colours across seams).
    pub fn from_glb_in(model: &[u8], base_dir: Option<&std::path::Path>, only_drawable: Option<&str>) -> Option<Self> {
        let (doc, bin) = glb_parts(model)?;
        let lin = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let target_lo = only_drawable.map(|d| d.to_ascii_lowercase());
        let target_stem = target_lo.as_deref().map(|d| d.trim_end_matches("_full"));
        let mut img_cache: std::collections::HashMap<usize, Option<(u32, u32, std::sync::Arc<Vec<u8>>)>> = Default::default();
        let skip = ["eyes", "eyecaps", "teeth", "teeth accessory", "hair", "brows", "lashes", "beard", "body hair"];
        let mut raw_prims = Vec::new();
        let mut total_verts = 0usize;
        for node in doc["nodes"].as_array()? {
            let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
            let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
            if let Some(t) = target_lo.as_deref() {
                if d != t && target_stem.is_none_or(|s| d.trim_end_matches("_full") != s) {
                    continue;
                }
            } else if d.contains("_fur_") || d.contains("_eyes") || d.contains("_teeth") || skip.contains(&crate::pedlook::slot_of(&d).as_str()) {
                continue;
            }
            for pr in doc["meshes"][mi as usize]["primitives"].as_array().into_iter().flatten() {
                let Some(pos) = glb_floats(&doc, bin, &pr["attributes"]["POSITION"]) else { continue };
                let n = pos.len() / 3;
                if n == 0 {
                    continue;
                }
                total_verts += n;
                let uv = glb_floats(&doc, bin, &pr["attributes"]["TEXCOORD_0"]);
                let mat_idx = pr["material"].as_u64().map(|x| x as usize);
                raw_prims.push((pos, uv, mat_idx));
            }
        }
        let step = (total_verts / 20_000).max(1);
        let mut samples = Vec::with_capacity(total_verts / step + 1);
        type UvSurfKey = (usize, [u32; 3], bool);
        let mut uv_groups: std::collections::HashMap<UvSurfKey, Vec<([f32; 3], [f32; 2])>> = Default::default();
        let mut uv_group_order: Vec<UvSurfKey> = Vec::new();
        for (pos, uv, mat_idx) in raw_prims {
            let mat = mat_idx.and_then(|i| doc["materials"].get(i));
            let pbr = mat.and_then(|m| m.get("pbrMetallicRoughness"));
            let factor = pbr
                .and_then(|p| p["baseColorFactor"].as_array())
                .filter(|a| a.len() >= 3)
                .map(|a| [a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32])
                .unwrap_or([1.0; 3]);
            let tint_mask = mat.and_then(|m| m["extras"]["tint_mask"].as_bool()).unwrap_or(false);
            let tex_idx = pbr.and_then(|p| p["baseColorTexture"]["index"].as_u64()).map(|x| x as usize);
            let decoded = tex_idx.and_then(|ti| {
                img_cache
                    .entry(ti)
                    .or_insert_with(|| {
                        let src_idx = doc["textures"].get(ti)?["source"].as_u64()? as usize;
                        let img_obj = doc["images"].get(src_idx)?;
                        if let Some(bv_idx) = img_obj["bufferView"].as_u64().map(|x| x as usize) {
                            let bv = doc["bufferViews"].get(bv_idx)?;
                            let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
                            let len = bv["byteLength"].as_u64()? as usize;
                            let raw = bin.get(off..off + len)?;
                            let dec = image::load_from_memory(raw).ok()?.to_rgba8();
                            let (w, h) = dec.dimensions();
                            return Some((w, h, std::sync::Arc::new(dec.into_raw())));
                        }
                        let uri = img_obj["uri"].as_str()?;
                        let dir = base_dir?;
                        let dec = image::open(dir.join(uri)).ok()?.to_rgba8();
                        let (w, h) = dec.dimensions();
                        Some((w, h, std::sync::Arc::new(dec.into_raw())))
                    })
                    .as_ref()
                    .map(|(w, h, px)| (*w, *h, px.as_slice()))
            });
            let surf_key = if target_lo.is_some() {
                tex_idx.filter(|_| decoded.is_some()).map(|ti| {
                    let key = (ti, factor.map(f32::to_bits), tint_mask);
                    if !uv_groups.contains_key(&key) {
                        uv_group_order.push(key);
                        uv_groups.insert(key, Vec::new());
                    }
                    key
                })
            } else {
                None
            };
            let n = pos.len() / 3;
            for vi in (0..n).step_by(step) {
                let mut c = factor;
                // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
                let p = [pos[vi * 3], -pos[vi * 3 + 2], pos[vi * 3 + 1]];
                if let (Some((w, h, px)), Some(uvs)) = (decoded, uv.as_deref()) {
                    if vi * 2 + 1 < uvs.len() && w > 0 && h > 0 {
                        let u = uvs[vi * 2];
                        let v = uvs[vi * 2 + 1];
                        if let Some(key) = surf_key {
                            if let Some(verts) = uv_groups.get_mut(&key) {
                                verts.push((p, [u, v]));
                            }
                        }
                        let x = ((u.rem_euclid(1.0)) * w as f32) as usize % w as usize;
                        let y = ((v.rem_euclid(1.0)) * h as f32) as usize % h as usize;
                        let o = (y * w as usize + x) * 4;
                        if o + 2 < px.len() {
                            let rgb = if tint_mask { [px[o + 1]; 3] } else { [px[o], px[o + 1], px[o + 2]] };
                            for ch in 0..3 {
                                c[ch] *= lin(rgb[ch]);
                            }
                        }
                    }
                }
                samples.push((p, c.map(|v| v.clamp(0.0, 1.0))));
            }
        }
        let mut uv_surfaces = Vec::new();
        for key in uv_group_order {
            let (ti, fb, tint_mask) = key;
            let Some(verts) = uv_groups.remove(&key).filter(|v| !v.is_empty()) else { continue };
            let Some((w, h, rgba)) = img_cache.get(&ti).and_then(|o| o.as_ref()) else { continue };
            uv_surfaces.push(SurfaceUvTex {
                w: *w,
                h: *h,
                rgba: rgba.clone(),
                factor: fb.map(f32::from_bits),
                tint_mask,
                verts,
            });
        }
        Self::with_uv_surfaces(samples, uv_surfaces)
    }

    /// Find the best-matching garment UV material surface whose `TEXCOORD_0`
    /// aligns with `g.root_uv` modulo 1.0 (median wrapped UV error `< 0.05`,
    /// tie-breaking by closest median 3D root distance). Supports UDIM `[0, 2]`
    /// garments and multi-material garments without nearest-vertex bleed.
    pub fn matching_uv_surface(&self, g: &Groom) -> Option<usize> {
        let k = g.points_per_strand;
        if k == 0 || g.root_uv.len() != g.strands || g.strands == 0 || self.uv_surfaces.is_empty() {
            return None;
        }
        let step = (g.strands / 64).max(1);
        let mut best_surf: Option<(usize, f32, f32)> = None;
        for (si, ut) in self.uv_surfaces.iter().enumerate() {
            if ut.verts.is_empty() {
                continue;
            }
            let mut errs = Vec::with_capacity(64);
            let mut d2s = Vec::with_capacity(64);
            for s in (0..g.strands).step_by(step) {
                let Some(&r) = g.points.get(s * k) else { break };
                let best = ut
                    .verts
                    .iter()
                    .map(|&(p, uv)| {
                        let d2 = (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                        (d2, uv)
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((d2, muv)) = best {
                    let guv = g.root_uv[s];
                    let du = (muv[0] - guv[0]) - (muv[0] - guv[0]).round();
                    let dv = (muv[1] - guv[1]) - (muv[1] - guv[1]).round();
                    errs.push((du * du + dv * dv).sqrt());
                    d2s.push(d2);
                }
            }
            if errs.is_empty() {
                continue;
            }
            errs.sort_by(f32::total_cmp);
            d2s.sort_by(f32::total_cmp);
            let med_err = errs[errs.len() / 2];
            let med_d2 = d2s[d2s.len() / 2];
            if med_err < 0.05
                && best_surf.is_none_or(|(_, be, bd)| med_err < be - 1e-4 || ((med_err - be).abs() <= 1e-4 && med_d2 < bd))
            {
                best_surf = Some((si, med_err, med_d2));
            }
        }
        best_surf.map(|(si, _, _)| si)
    }

    /// True when `self` holds a garment base-color UV surface matching the
    /// groom's guide `root_uv` coordinates modulo 1.0 (median error `< 0.05`).
    pub fn uv_matches_groom(&self, g: &Groom) -> bool {
        self.matching_uv_surface(g).is_some()
    }

    /// Sample garment UV surface `surface` directly at `(u, v)` (linear RGB).
    pub fn sample_uv_surface(&self, surface: usize, uv: [f32; 2]) -> Option<[f32; 3]> {
        let ut = self.uv_surfaces.get(surface)?;
        if ut.w == 0 || ut.h == 0 {
            return None;
        }
        let lin = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let x = ((uv[0].rem_euclid(1.0)) * ut.w as f32) as usize % ut.w as usize;
        let y = ((uv[1].rem_euclid(1.0)) * ut.h as f32) as usize % ut.h as usize;
        let o = (y * ut.w as usize + x) * 4;
        if o + 2 >= ut.rgba.len() {
            return None;
        }
        let rgb = if ut.tint_mask { [ut.rgba[o + 1]; 3] } else { [ut.rgba[o], ut.rgba[o + 1], ut.rgba[o + 2]] };
        Some([0, 1, 2].map(|ch| (ut.factor[ch] * lin(rgb[ch])).clamp(0.0, 1.0)))
    }

    /// Sample the first garment base-color texture directly at `(u, v)` (linear RGB).
    pub fn sample_uv(&self, uv: [f32; 2]) -> Option<[f32; 3]> {
        self.sample_uv_surface(0, uv)
    }

    /// Nearest linear RGB skin colour to RAGE Z-up position `p`.
    pub fn nearest(&self, p: [f32; 3]) -> [f32; 3] {
        let kx = (p[0] / self.cell).floor() as i32;
        let ky = (p[1] / self.cell).floor() as i32;
        let kz = (p[2] / self.cell).floor() as i32;
        let mut best_d = f32::MAX;
        let mut best_c = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = self.grid.get(&(kx + dx, ky + dy, kz + dz)) {
                        for &(q, c) in bucket {
                            let d = (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2);
                            if d < best_d {
                                best_d = d;
                                best_c = Some(c);
                            }
                        }
                    }
                }
            }
        }
        if let Some(c) = best_c {
            return c;
        }
        self.all
            .iter()
            .min_by(|a, b| {
                let da = (a.0[0] - p[0]).powi(2) + (a.0[1] - p[1]).powi(2) + (a.0[2] - p[2]).powi(2);
                let db = (b.0[0] - p[0]).powi(2) + (b.0[1] - p[1]).powi(2) + (b.0[2] - p[2]).powi(2);
                da.total_cmp(&db)
            })
            .map_or([1.0; 3], |x| x.1)
    }
}

/// Width (metres) of a strand of variant `variant` at `t` along it (0 root,
/// 1 tip) by its parameter ramp: the ramp's width times its thickness
/// curve (at least 5 %), as the viewer draws it.
pub fn ramp_width(params: &[crate::hairtone::ParamRamp; 4], variant: u8, t: f32) -> f32 {
    let r = &params[(variant & 3) as usize];
    r.width * r.at(t)[3].max(0.05)
}

/// Strands of one piece as a `StrandPrim`: `points` are n strands of `k`
/// points; `uv`, `clump` and `variant` one value per strand. With `params`
/// the width along each strand is its variant's (`ramp_width`), else the
/// groom's (`Groom::width_at`). With `skin` (animal fur), blends each strand's
/// colour with the nearest skin sample `T` under its root by `g.tint_weight`
/// (`mix(C, C * T, tint_weight)`, or `T` when `colour` is `None`).
#[allow(clippy::too_many_arguments)]
fn prim(g: &Groom, name: String, k: usize, points: &[[f32; 3]], uv: &[[f32; 2]], clump: &[u32], variant: &[u8], colour: Option<&HairColour>, skin: Option<&SkinTint>, params: Option<&[crate::hairtone::ParamRamp; 4]>, o: &Options, extras: Value) -> StrandPrim {
    let n = if k == 0 { 0 } else { points.len() / k };
    let kk = if o.points >= 2 { o.points } else { k };
    let has_colour = colour.is_some() || skin.is_some();
    let tw = g.tint_weight.clamp(0.0, 1.0);
    let skin_uv_surf = skin.and_then(|sk| (!uv.is_empty()).then(|| sk.matching_uv_surface(g)).flatten());
    let mut pos = Vec::with_capacity(n * kk);
    let (mut width, mut uvs, mut cl, mut var) = (Vec::with_capacity(n * kk), Vec::with_capacity(n * kk), Vec::with_capacity(n * kk), Vec::with_capacity(n * kk));
    let mut col = Vec::with_capacity(if has_colour { n * kk } else { 0 });
    for s in 0..n {
        let src = &points[s * k..s * k + k];
        if kk == k {
            pos.extend_from_slice(src);
        } else {
            pos.extend(resample(src, kk));
        }
        let skin_rgb = skin.map(|sk| {
            if let Some(si) = skin_uv_surf {
                uv.get(s).and_then(|&u| sk.sample_uv_surface(si, u)).unwrap_or_else(|| sk.nearest(src[0]))
            } else {
                sk.nearest(src[0])
            }
        });
        for j in 0..kk {
            let t = j as f32 / (kk.max(2) - 1) as f32;
            width.push(match params {
                Some(p) => ramp_width(p, variant.get(s).copied().unwrap_or(0), t),
                None => g.width_at(j, kk),
            });
            uvs.push(uv.get(s).copied().unwrap_or([0.0, 0.0]));
            cl.push(clump.get(s).copied().unwrap_or(0) as f32);
            var.push(variant.get(s).copied().unwrap_or(0) as f32);
            if has_colour {
                let v = match (colour, skin_rgb) {
                    (Some(c), Some(st)) => {
                        let base = c.at(variant.get(s).copied().unwrap_or(0), t);
                        [0, 1, 2].map(|ch| base[ch] * (1.0 - tw + tw * st[ch]))
                    }
                    (Some(c), None) => c.at(variant.get(s).copied().unwrap_or(0), t),
                    (None, Some(st)) => st,
                    (None, None) => [1.0; 3],
                };
                col.push([v[0], v[1], v[2], 1.0]);
            }
        }
    }
    let mut extras = extras;
    extras["points_per_strand"] = json!(kk);
    extras["strands"] = json!(n);
    StrandPrim { name, k: kk, positions: pos, uv: uvs, colour: col, attrs: vec![("_WIDTH".into(), width), ("_CLUMP".into(), cl), ("_VARIANT".into(), var)], transform: None, extras }
}

/// `extras` with `head_mesh`, `head_uv_set` and `head_uv_error` when the
/// groom's root UVs match one of the head's UV sets (`root_uv_set`).
/// Returns the set.
pub fn tag_uv_set(g: &Groom, head: Option<&HeadUvs>, extras: &mut Value) -> Option<usize> {
    let h = head?;
    let (set, err) = root_uv_set(g, h)?;
    if !h.name.is_empty() {
        extras["head_mesh"] = json!(h.name);
    }
    extras["head_uv_set"] = json!(set);
    extras["head_uv_error"] = json!(err);
    Some(set)
}

/// Root UV of every coat strand, blended from its three guide roots when they
/// lie within the same UV island (including across UDIM integer tile shifts)
/// and snapped to the dominant-weight guide across UV island seams so strands
/// near island boundaries never sample empty/unrelated gaps between islands.
pub fn coat_uvs(g: &Groom, c: &Coat) -> Vec<[f32; 2]> {
    const SEAM_THRESHOLD: f32 = 0.15;
    let dist = |p: [f32; 2], q: [f32; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
    c.guides
        .iter()
        .map(|(t, w)| {
            let at = |i: u32| g.root_uv.get(i as usize).copied().unwrap_or([0.0, 0.0]);
            let uvs = [at(t[0]), at(t[1]), at(t[2])];
            let mut max_raw = 0.0f32;
            for i in 0..3 {
                if w[i] <= 1e-4 {
                    continue;
                }
                for j in (i + 1)..3 {
                    if w[j] <= 1e-4 {
                        continue;
                    }
                    max_raw = max_raw.max(dist(uvs[i], uvs[j]));
                }
            }
            if max_raw <= SEAM_THRESHOLD {
                return [
                    uvs[0][0] * w[0] + uvs[1][0] * w[1] + uvs[2][0] * w[2],
                    uvs[0][1] * w[0] + uvs[1][1] * w[1] + uvs[2][1] * w[2],
                ];
            }
            let mut dom = 0usize;
            if w[1] > w[dom] {
                dom = 1;
            }
            if w[2] > w[dom] {
                dom = 2;
            }
            let anchor = uvs[dom];
            let aligned = [0, 1, 2].map(|i| {
                [
                    uvs[i][0] - (uvs[i][0] - anchor[0]).round(),
                    uvs[i][1] - (uvs[i][1] - anchor[1]).round(),
                ]
            });
            let mut max_wrapped = 0.0f32;
            for i in 0..3 {
                if w[i] <= 1e-4 {
                    continue;
                }
                for j in (i + 1)..3 {
                    if w[j] <= 1e-4 {
                        continue;
                    }
                    max_wrapped = max_wrapped.max(dist(aligned[i], aligned[j]));
                }
            }
            if max_wrapped <= SEAM_THRESHOLD {
                [
                    aligned[0][0] * w[0] + aligned[1][0] * w[1] + aligned[2][0] * w[2],
                    aligned[0][1] * w[0] + aligned[1][1] * w[1] + aligned[2][1] * w[2],
                ]
            } else {
                anchor
            }
        })
        .collect()
}

/// The strands of one groom for `strands_glb`: the grown coat (or the
/// guides when the groom stores nothing to grow), then the guides when
/// `o.guides`. `extras` goes on every mesh; `colour` colours the grown
/// strands (COLOR_0). With `hat` the strands are pressed under it as the
/// viewer does (`Shell::press_strands`, 3 mm under its lining, checked
/// against the hat's triangles): the guides before the strands are grown,
/// the grown strands again after (noise, curl and clumps move them off the
/// guides). Returns the pieces and a summary
/// (strands written, stored, guides, points pressed).
pub fn piece(g: &Groom, name: &str, o: &Options, colour: Option<&HairColour>, hat: Option<&Shell>, extras: Value) -> (Vec<StrandPrim>, Value) {
    piece_with(g, name, o, colour, None, None, hat, extras)
}

/// `piece`, with the grown strands' widths from the parameter ramps of
/// their variants (`ramp_width`) when `params` is given, and the guides
/// settled out of `colliders` and the strands' style pass damped near them
/// (`Groom::settle_in`, `Groom::coat_with`; with `o.settle`).
#[allow(clippy::too_many_arguments)]
pub fn piece_with(g: &Groom, name: &str, o: &Options, colour: Option<&HairColour>, params: Option<&[crate::hairtone::ParamRamp; 4]>, colliders: Option<&Colliders>, hat: Option<&Shell>, extras: Value) -> (Vec<StrandPrim>, Value) {
    piece_with_skin(g, name, o, colour, None, params, colliders, hat, extras)
}

/// Like [`piece_with`], also tinting each strand by the nearest animal skin
/// sample `skin` weighted by `g.tint_weight` (`mix(C, C * T, tint_weight)`).
#[allow(clippy::too_many_arguments)]
pub fn piece_with_skin(
    g: &Groom,
    name: &str,
    o: &Options,
    colour: Option<&HairColour>,
    skin: Option<&SkinTint>,
    params: Option<&[crate::hairtone::ParamRamp; 4]>,
    colliders: Option<&Colliders>,
    hat: Option<&Shell>,
    extras: Value,
) -> (Vec<StrandPrim>, Value) {
    piece_with_skin_and_mat_map(g, name, o, colour, skin, params, colliders, hat, None, extras)
}

/// Like [`piece_with_skin`], also sampling `mat_map` (`sys+0x88` or wardrobe
/// `0x2cd31b46` `MaterialMapPreset`) at each strand's blended `root_uv` to
/// select its 2-bit colour/parameter variant.
#[allow(clippy::too_many_arguments)]
pub fn piece_with_skin_and_mat_map(
    g: &Groom,
    name: &str,
    o: &Options,
    colour: Option<&HairColour>,
    skin: Option<&SkinTint>,
    params: Option<&[crate::hairtone::ParamRamp; 4]>,
    colliders: Option<&Colliders>,
    hat: Option<&Shell>,
    mat_map: Option<&MatMap>,
    extras: Value,
) -> (Vec<StrandPrim>, Value) {
    piece_with_skin_mat_map_and_deform(g, name, o, colour, skin, params, colliders, hat, mat_map, None, extras)
}

/// Default per-piece triangle budget when exporting polygon hair/fur meshes
/// without an explicit `--hair-max` cap (prevents multi-GB GLBs / OOM on dense
/// grooms while keeping auto-widened strands visually full).
pub const DEFAULT_MAX_MESH_TRIS: usize = 1_500_000;

/// Polygon cross-section topology for `--hair-ribbons` / `--hair-mesh` `.hair.glb`
/// exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HairMeshStyle {
    /// Single flat double-sided triangle strip per strand (2 verts/pt, 2 tris/seg).
    #[default]
    Ribbons,
    /// Clump-merged low-poly curved alpha hair-card sheets (`< 10K-15K` tris,
    /// `u16`-safe vertex count) mapped onto an embedded procedural 4-column
    /// RGBA strand alpha/diffuse + tangent-space normal atlas.
    Cards,
    /// Two orthogonal double-sided cards per strand in an X cross-section
    /// (4 verts/pt, 4 tris/seg — stays visible at grazing camera angles).
    Crossed,
    /// Closed tapered 3D N-sided polygon tube converging to an apex tip
    /// (`(k - 1) * sides + 1` verts/strand, `(2 * (k - 2) + 1) * sides` tris/strand,
    /// smooth radial outward normals, single-sided outward winding).
    /// Side count is clamped to `3..=8` (default `3` = triangular prism).
    Tubes(u8),
}

impl HairMeshStyle {
    /// Parse a CLI `--hair-mesh` value: `ribbons`, `cards`, `crossed`, `tubes`, or `tubes3`..`tubes8`.
    pub fn parse(s: &str) -> Result<Self, String> {
        let t = s.trim().to_ascii_lowercase();
        match t.as_str() {
            "ribbons" | "ribbon" | "flat" => Ok(Self::Ribbons),
            "cards" | "card" | "alpha-cards" | "alphacards" => Ok(Self::Cards),
            "crossed" | "cross" | "x" => Ok(Self::Crossed),
            "tubes" | "tube" | "cylinders" | "cylinder" | "3d" => Ok(Self::Tubes(3)),
            _ => {
                if let Some(rest) = t.strip_prefix("tubes").or_else(|| t.strip_prefix("tube")) {
                    let rest = rest.trim_start_matches(['-', '_']);
                    if let Ok(n) = rest.parse::<u8>() {
                        if (3..=8).contains(&n) {
                            return Ok(Self::Tubes(n));
                        }
                    }
                }
                Err(format!(
                    "unknown --hair-mesh `{s}` (expected `ribbons`, `cards`, `crossed`, `tubes`, or `tubes3`..`tubes8`)"
                ))
            }
        }
    }

    /// Canonical CLI name (`ribbons`, `cards`, `crossed`, `tubes`, `tubes4`..`tubes8`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ribbons => "ribbons",
            Self::Cards => "cards",
            Self::Crossed => "crossed",
            Self::Tubes(n) => match n.clamp(3, 8) {
                3 => "tubes",
                4 => "tubes4",
                5 => "tubes5",
                6 => "tubes6",
                7 => "tubes7",
                _ => "tubes8",
            },
        }
    }

    /// Cross-section side count (`1` for ribbons/cards, `2` for crossed cards, `3..=8` for tubes).
    pub fn sides(self) -> u8 {
        match self {
            Self::Ribbons | Self::Cards => 1,
            Self::Crossed => 2,
            Self::Tubes(n) => n.clamp(3, 8),
        }
    }

    /// Whether the glTF material should be double-sided (`true` for ribbons/cards/crossed, `false` for closed tubes).
    pub fn double_sided(self) -> bool {
        !matches!(self, Self::Tubes(_))
    }

    /// Exact number of emitted vertices per strand (or per card in `Cards` mode) with `kk` control points.
    pub fn verts_per_strand(self, kk: usize) -> usize {
        if kk < 2 {
            return 0;
        }
        match self {
            Self::Ribbons | Self::Cards => kk * 2,
            Self::Crossed => kk * 4,
            Self::Tubes(n) => (kk - 1) * (n.clamp(3, 8) as usize) + 1,
        }
    }

    /// Exact number of emitted triangles per strand (or per card in `Cards` mode) with `kk` control points.
    pub fn tris_per_strand(self, kk: usize) -> usize {
        if kk < 2 {
            return 0;
        }
        match self {
            Self::Ribbons | Self::Cards => (kk - 1) * 2,
            Self::Crossed => (kk - 1) * 4,
            Self::Tubes(n) => (2 * (kk - 2) + 1) * (n.clamp(3, 8) as usize),
        }
    }
}

/// Options for exporting a groom as a game-ready skinned polygon mesh
/// (ribbons, crossed cards, or 3D tubes) instead of `LINE_STRIP` curves
/// (`--hair-ribbons` / `--hair-mesh`).
pub struct RibbonOptions<'a> {
    /// Explicit ribbon half-width / tube radius in metres (`None` or `<= 0.0` =
    /// automatic density-aware width scaled from the groom's strand width).
    pub half_width_m: Option<f32>,
    /// Polygon cross-section topology (`Ribbons`, `Crossed`, or `Tubes(3..=8)`).
    pub style: HairMeshStyle,
    /// Optional per-piece triangle budget override (`0` = use
    /// [`DEFAULT_MAX_MESH_TRIS`] when `Options::max_strands == 0`, or honour
    /// `Options::max_strands` directly under the hard `u32` vertex-index ceiling).
    pub max_triangles: usize,
    /// Target skeleton (`glb_skeleton`) for A4/A5 `JOINTS_0`/`WEIGHTS_0`
    /// skinning (empty = unskinned triangle mesh).
    pub skeleton: &'a [crate::gltf::Joint],
    /// Preferred attachment bone names when A4/A5 weights are absent or their
    /// bones were stripped by `--rig simple` / `--rig helpers`.
    pub fallback_bones: &'a [String],
    /// True when `skeleton` itself carries unbaked `Joint.pose` transforms
    /// (`Native` rig): keeps ribbon vertices in neutral bind pose so glTF
    /// skinning applies body-shape once without double-transforming.
    pub skeleton_has_pose: bool,
}

/// Like [`piece_with_skin_and_mat_map`], optionally applying `post_skin_rage`
/// (RAGE Z-up bind-to-posed bone skin matrices keyed by `meta7a::joaat`) to
/// the output strand positions after `colliders` / `skin` sampling in bind
/// pose (used by CLI `Native` rig exports where the GLB stores neutral mesh
/// vertices and body-shape transforms on the skeleton).
#[allow(clippy::too_many_arguments)]
pub fn piece_with_skin_mat_map_and_deform(
    g: &Groom,
    name: &str,
    o: &Options,
    colour: Option<&HairColour>,
    skin: Option<&SkinTint>,
    params: Option<&[crate::hairtone::ParamRamp; 4]>,
    colliders: Option<&Colliders>,
    hat: Option<&Shell>,
    mat_map: Option<&MatMap>,
    post_skin_rage: Option<&std::collections::HashMap<u32, glam::Mat4>>,
    extras: Value,
) -> (Vec<StrandPrim>, Value) {
    let (prims, _, sum) = piece_with_ribbons(
        g,
        name,
        o,
        colour,
        skin,
        params,
        colliders,
        hat,
        mat_map,
        post_skin_rage,
        None,
        extras,
    );
    (prims, sum)
}

/// True when the groom represents facial hair (`brows`, `lashes`, `beard`),
/// which must never be displaced by unconstrained body/garment `Surface::clear`
/// (e.g. near glasses or facial piercings).
fn is_facial_groom(name: &str, extras: &Value) -> bool {
    let slot = extras["slot"].as_str().unwrap_or("");
    if matches!(slot.to_ascii_lowercase().as_str(), "brows" | "lashes" | "beard") {
        return true;
    }
    let nl = name.to_ascii_lowercase();
    nl.starts_with("brows")
        || nl.starts_with("lashes")
        || nl.starts_with("beard")
        || nl.contains("eyebrow")
        || nl.contains("eyelash")
}

/// Return the post-settle `Surface` clearance target, or `None` when:
/// - the groom is facial hair (`brows`, `lashes`, `beard`), OR
/// - `colliders` carries capsule/box body bounds (`dist < f32::MAX`), where
///   `Groom::settle_in` already resolves body/garment collisions via XPBD
///   while preserving strand rest lengths (matching GUI preview 1:1 and
///   avoiding inward-normal pulls from thin chokers/accessories/straps).
fn surface_for_clear<'a>(name: &str, extras: &Value, colliders: Option<&'a Colliders>) -> Option<&'a Surface> {
    if is_facial_groom(name, extras) {
        return None;
    }
    let c = colliders?;
    if c.dist([0.0, 0.0, 0.0]) < f32::MAX {
        return None;
    }
    c.surface.as_ref()
}

/// Like [`piece_with_skin_mat_map_and_deform`], also building a game-ready
/// skinned triangle ribbon (`TriPrim`) when `ribbon` is `Some(...)`.
#[allow(clippy::too_many_arguments)]
pub fn piece_with_ribbons(
    g: &Groom,
    name: &str,
    o: &Options,
    colour: Option<&HairColour>,
    skin: Option<&SkinTint>,
    params: Option<&[crate::hairtone::ParamRamp; 4]>,
    colliders: Option<&Colliders>,
    hat: Option<&Shell>,
    mat_map: Option<&MatMap>,
    post_skin_rage: Option<&std::collections::HashMap<u32, glam::Mat4>>,
    ribbon: Option<&RibbonOptions<'_>>,
    extras: Value,
) -> (Vec<StrandPrim>, Option<crate::gltf::TriPrim>, Value) {
    let k = g.points_per_strand;
    let mut out = Vec::new();
    let mut pressed = 0;
    let mut lifted = 0;
    let mut settled = false;
    let clear_surface = o.settle.then(|| surface_for_clear(name, &extras, colliders)).flatten();
    let under;
    let g = if o.settle || hat.is_some() {
        let mut c = g.clone();
        // the guides as the viewer settles them: scalp hair under a hat inside its crown
        if o.settle {
            settled = c.settle_in(colliders, hat.and_then(|h| h.crown.as_ref()));
        }
        if let Some(h) = hat {
            pressed += h.press_strands(&mut c.points, k, 0.003);
        }
        if let Some(s) = clear_surface {
            lifted += s.clear(&mut c.points, k);
        }
        under = c;
        &under
    } else {
        g
    };
    let mut sh = share(g, o);
    let mut budget_capped = false;
    if let Some(ro) = ribbon {
        if ro.style == HairMeshStyle::Cards {
            // In `Cards` mode, `o.max_strands` caps the output card count (NOT
            // the intermediate coat grown to measure true clump 3D spread).
            // Grow an analysis coat at `o.density` capped at `CARD_ANALYSIS_MAX_STRANDS`.
            let stored = g.grown_strands();
            sh = o.density.clamp(0.0, 1.0);
            if stored > haircards::CARD_ANALYSIS_MAX_STRANDS {
                sh = sh.min(haircards::CARD_ANALYSIS_MAX_STRANDS as f32 / stored as f32);
            }
        } else {
            let target_k = if o.points >= 2 { o.points } else { g.grown_points() };
            let tps = ro.style.tris_per_strand(target_k).max(1);
            let vps = ro.style.verts_per_strand(target_k).max(1);
            let stored = g.grown_strands();
            if stored > 0 {
                let max_by_u32 = ((u32::MAX as usize / 2) / vps).max(1);
                let tri_budget = if ro.max_triangles > 0 {
                    Some(ro.max_triangles)
                } else if o.max_strands == 0 {
                    Some(DEFAULT_MAX_MESH_TRIS)
                } else {
                    None
                };
                let max_allowed = match tri_budget {
                    Some(tb) => ((tb / tps).max(1)).min(max_by_u32),
                    None => max_by_u32,
                };
                let cap_share = (max_allowed as f32 / stored as f32).clamp(0.0, 1.0);
                if cap_share < sh {
                    sh = cap_share;
                    budget_capped = true;
                }
            }
        }
    }
    let mut coat = g.coat_with_mat_map(sh, colliders, mat_map);
    if let Some(h) = hat {
        pressed += h.press_strands(&mut coat.points, coat.k, 0.003);
    }
    if let Some(s) = clear_surface {
        lifted += s.clear(&mut coat.points, coat.k);
    }
    let grown = !coat.guides.is_empty();
    let mut ex = extras.clone();
    ex["grown"] = json!(grown);
    let slot_str = extras["slot"].as_str().unwrap_or("");
    let mut ribbon_prim = None;
    let mut card_count: Option<usize> = None;
    if grown {
        ex["share"] = json!(sh);
        let mut sp = prim(g, name.to_string(), coat.k, &coat.points, &coat_uvs(g, &coat), &coat.clumps, &coat.variants, colour, skin, params, o, ex);
        if let Some(ro) = ribbon {
            let active_post = post_skin_rage.filter(|_| !ro.skeleton_has_pose || ro.skeleton.is_empty());
            if ro.style == HairMeshStyle::Cards {
                let (rp, cc) = haircards::build_card_prim(
                    g,
                    &sp,
                    Some(&coat),
                    ro,
                    slot_str,
                    o.points,
                    o.max_strands,
                    active_post,
                );
                card_count = Some(cc);
                ribbon_prim = Some(rp);
            } else {
                let mut rp = build_ribbon_prim(g, &sp, Some(&coat), sh, ro);
                if let Some(sk) = active_post {
                    deform_ribbon_prim_by_skin(&mut rp, g, Some(&coat), sp.k, ro.style, sk);
                }
                ribbon_prim = Some(rp);
            }
        }
        if let Some(sk) = post_skin_rage {
            deform_coat_prim_by_skin(&mut sp, g, &coat, sk);
        }
        out.push(sp);
    } else {
        // nothing stored to grow from: the guides are the hair
        let mut sp = prim(g, name.to_string(), k, &g.points, &g.root_uv, &[], &[], colour, skin, params, o, ex);
        if let Some(ro) = ribbon {
            let active_post = post_skin_rage.filter(|_| !ro.skeleton_has_pose || ro.skeleton.is_empty());
            if ro.style == HairMeshStyle::Cards {
                let (rp, cc) = haircards::build_card_prim(
                    g,
                    &sp,
                    None,
                    ro,
                    slot_str,
                    o.points,
                    o.max_strands,
                    active_post,
                );
                card_count = Some(cc);
                ribbon_prim = Some(rp);
            } else {
                let mut rp = build_ribbon_prim(g, &sp, None, 1.0, ro);
                if let Some(sk) = active_post {
                    deform_ribbon_prim_by_skin(&mut rp, g, None, sp.k, ro.style, sk);
                }
                ribbon_prim = Some(rp);
            }
        }
        if let Some(sk) = post_skin_rage {
            deform_guide_prim_by_skin(&mut sp, g, sk);
        }
        out.push(sp);
    }
    if o.guides && grown {
        let mut ex = extras;
        ex["guides"] = json!(true);
        let mut sp = prim(g, format!("{name}_guides"), k, &g.points, &g.root_uv, &[], &[], None, None, params, o, ex);
        if let Some(sk) = post_skin_rage {
            deform_guide_prim_by_skin(&mut sp, g, sk);
        }
        out.push(sp);
    }
    let mut summary = json!({"name": name, "written": if grown { coat.guides.len() } else { g.strands }, "stored": g.grown_strands(), "guides": g.strands,
        "points_per_strand": if o.points >= 2 { o.points } else if grown { coat.k } else { k }, "grown": grown, "settled": settled, "colliders": colliders.is_some(), "hat_pressed": hat.map(|_| pressed), "lifted_out_of_body": lifted});
    if let Some(rp) = &ribbon_prim {
        summary["ribbon_vertices"] = json!(rp.positions.len());
        summary["ribbon_triangles"] = json!(rp.indices.len() / 3);
        if let Some(cc) = card_count {
            summary["cards"] = json!(cc);
        }
        if let Some(ro) = ribbon {
            summary["mesh_style"] = json!(ro.style.as_str());
            summary["mesh_sides"] = json!(ro.style.sides());
            if budget_capped {
                summary["budget_capped"] = json!(true);
                summary["effective_share"] = json!(sh);
            }
        }
    }
    (out, ribbon_prim, summary)
}

/// Extract the full skeleton (`Vec<gltf::Joint>`, RAGE Z-up) from a model GLB's
/// first skin so companion ribbon meshes can share the exact same joint indices,
/// bind matrices, and rest poses.
pub fn glb_skeleton(b: &[u8]) -> Vec<crate::gltf::Joint> {
    use glam::{Mat4, Quat, Vec3};
    let Some((doc, bin)) = glb_parts(b) else { return Vec::new() };
    let Some(nodes) = doc["nodes"].as_array() else { return Vec::new() };
    let skin = &doc["skins"][0];
    let Some(joints) = skin["joints"].as_array() else { return Vec::new() };
    let ibm = glb_floats(&doc, bin, &skin["inverseBindMatrices"]).unwrap_or_default();

    let n = nodes.len();
    let mut parent = vec![None::<usize>; n];
    for (pi, node) in nodes.iter().enumerate() {
        for c in node["children"].as_array().into_iter().flatten() {
            if let Some(ci) = c.as_u64().map(|x| x as usize).filter(|&ci| ci < n) {
                parent[ci] = Some(pi);
            }
        }
    }
    let locals: Vec<Mat4> = nodes
        .iter()
        .map(|node| {
            if let Some(arr) = node["matrix"].as_array().filter(|a| a.len() == 16) {
                let mut m = [0.0f32; 16];
                for (dst, v) in m.iter_mut().zip(arr) {
                    *dst = v.as_f64().unwrap_or(0.0) as f32;
                }
                return Mat4::from_cols_array(&m);
            }
            let t = node["translation"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32))
                .unwrap_or(Vec3::ZERO);
            let r = node["rotation"]
                .as_array()
                .filter(|a| a.len() == 4)
                .map(|a| Quat::from_xyzw(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32, a[3].as_f64().unwrap_or(1.0) as f32).normalize())
                .unwrap_or(Quat::IDENTITY);
            let s = node["scale"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32))
                .unwrap_or(Vec3::ONE);
            Mat4::from_scale_rotation_translation(s, r, t)
        })
        .collect();

    let mut worlds: Vec<Option<Mat4>> = vec![None; n];
    let mut visiting = vec![false; n];
    fn world_of(i: usize, parent: &[Option<usize>], locals: &[Mat4], worlds: &mut [Option<Mat4>], visiting: &mut [bool]) -> Mat4 {
        if let Some(w) = worlds[i] {
            return w;
        }
        if visiting[i] {
            return locals[i];
        }
        visiting[i] = true;
        let w = match parent[i] {
            Some(p) => world_of(p, parent, locals, worlds, visiting) * locals[i],
            None => locals[i],
        };
        visiting[i] = false;
        worlds[i] = Some(w);
        w
    }

    let mut node_to_joint: std::collections::HashMap<usize, usize> = std::collections::HashMap::with_capacity(joints.len());
    for (ji, j) in joints.iter().enumerate() {
        if let Some(ni) = j.as_u64().map(|x| x as usize).filter(|&ni| ni < n) {
            node_to_joint.insert(ni, ji);
        }
    }

    let c = crate::hairsim::rage_to_yup_mat();
    let ct = c.transpose();
    let mut out = Vec::with_capacity(joints.len());
    for (ji, j) in joints.iter().enumerate() {
        let Some(ni) = j.as_u64().map(|x| x as usize).filter(|&ni| ni < n) else { continue };
        let name = nodes[ni]["name"].as_str().unwrap_or("joint").to_string();
        let j_parent = parent[ni].and_then(|pi| node_to_joint.get(&pi).copied());
        let ibm_m = ibm
            .get(ji * 16..ji * 16 + 16)
            .and_then(|s| <[f32; 16]>::try_from(s).ok())
            .map(|a| Mat4::from_cols_array(&a))
            .unwrap_or(Mat4::IDENTITY);
        let bind_yup = if ibm_m.determinant().abs() > 1e-12 {
            ibm_m.inverse()
        } else {
            world_of(ni, &parent, &locals, &mut worlds, &mut visiting)
        };
        let pose_yup = world_of(ni, &parent, &locals, &mut worlds, &mut visiting);
        let bind_rage = ct * bind_yup * c;
        let pose_rage = ct * pose_yup * c;
        let pose = (!pose_rage.abs_diff_eq(bind_rage, 1e-4) && pose_rage.is_finite()).then_some(pose_rage.to_cols_array());
        out.push(crate::gltf::Joint {
            name,
            parent: j_parent,
            bind: if bind_rage.is_finite() { bind_rage.to_cols_array() } else { Mat4::IDENTITY.to_cols_array() },
            pose,
        });
    }
    out
}

/// Apply one RAGE Z-up 4x4 transform to a ribbon `TriPrim`'s positions and normals
/// (e.g. baking `BM_Head` head scale into head hair ribbons for `--rig simple` /
/// `--rig helpers`).
pub fn transform_ribbon_prim_rage(p: &mut crate::gltf::TriPrim, mat_rage: &[f32; 16]) {
    let m = glam::Mat4::from_cols_array(mat_rage);
    if !m.is_finite() || m.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5) {
        return;
    }
    for v in &mut p.positions {
        let q = m.transform_point3(glam::Vec3::from_array(*v));
        if q.is_finite() {
            *v = q.to_array();
        }
    }
    if let Some(norms) = &mut p.normals {
        let m3 = glam::Mat3::from_mat4(m);
        let nmat = if m3.determinant().abs() > 1e-12 {
            m3.inverse().transpose()
        } else {
            m3
        };
        for n in norms {
            let v = nmat * glam::Vec3::from_array(*n);
            let len = v.length();
            if len > 1e-6 && v.is_finite() {
                *n = (v / len).to_array();
            }
        }
    }
    if let Some(tans) = &mut p.tangents {
        let m3 = glam::Mat3::from_mat4(m);
        for t in tans {
            let v = m3 * glam::Vec3::new(t[0], t[1], t[2]);
            let len = v.length();
            if len > 1e-6 && v.is_finite() {
                let u = v / len;
                t[0] = u.x;
                t[1] = u.y;
                t[2] = u.z;
            }
        }
    }
}

/// Apply one glTF Y-up 4x4 transform (e.g. `piece_skin_transform`) to a
/// RAGE Z-up ribbon `TriPrim`.
pub fn transform_ribbon_prim_yup(p: &mut crate::gltf::TriPrim, mat_yup: &[f32; 16]) {
    let c = crate::hairsim::rage_to_yup_mat();
    let m_rage = c.transpose() * glam::Mat4::from_cols_array(mat_yup) * c;
    transform_ribbon_prim_rage(p, &m_rage.to_cols_array());
}

/// Write a game-ready skinned polygon hair/fur GLB using `gltf::mesh_glb`
/// (zero changes to `glb::Material`). Defaults to [`HairMeshStyle::Ribbons`].
pub fn ribbons_glb(
    name: &str,
    prims: Vec<crate::gltf::TriPrim>,
    skeleton: &[crate::gltf::Joint],
    extras: Value,
) -> Vec<u8> {
    ribbons_glb_with_style(name, prims, skeleton, HairMeshStyle::Ribbons, extras)
}

/// Write a game-ready skinned polygon hair/fur GLB for a specific
/// [`HairMeshStyle`] (`Ribbons`, `Cards`, `Crossed`, or `Tubes(sides)`),
/// configuring `doubleSided`, `extras.hair_mesh_style` / `extras.hair_mesh_sides`,
/// and (for `HairMeshStyle::Cards`) embedding the procedural 4-column RGBA
/// albedo/alpha + tangent-space normal atlas PNGs directly inside the GLB.
pub fn ribbons_glb_with_style(
    name: &str,
    prims: Vec<crate::gltf::TriPrim>,
    skeleton: &[crate::gltf::Joint],
    style: HairMeshStyle,
    extras: Value,
) -> Vec<u8> {
    ribbons_glb_with_options(name, prims, skeleton, style, false, extras).0
}

/// Like [`ribbons_glb_with_style`], additionally baking per-column root-to-tip
/// hair/beard/brow/lash vertex colours directly into the embedded
/// `*_cards_albedo.png` atlases when `bake_card_color` is `true` and
/// `style == HairMeshStyle::Cards` (and clearing or residual-normalizing
/// `COLOR_0` so glTF / Blender never double-multiplies colour).
///
/// Returns `(glb_bytes, baked_atlases)` so callers can write matching coloured
/// sidecar PNGs into `textures/` and companion `.hair.obj` / `.hair.mtl`.
pub fn ribbons_glb_with_options(
    name: &str,
    mut prims: Vec<crate::gltf::TriPrim>,
    skeleton: &[crate::gltf::Joint],
    style: HairMeshStyle,
    bake_card_color: bool,
    mut extras: Value,
) -> (Vec<u8>, Option<haircards::BakedCardAtlases>) {
    if let Some(obj) = extras.as_object_mut() {
        obj.insert("hair_mesh_style".into(), json!(style.as_str()));
        obj.insert("hair_mesh_sides".into(), json!(style.sides()));
    }
    if style == HairMeshStyle::Cards {
        let used_atlases = haircards::used_atlases_for_prims(&prims);
        let baked = bake_card_color.then(|| haircards::bake_card_atlases(&mut prims));
        let mut slot_to_mat = [0usize; 3];
        let mut mats = Vec::with_capacity(used_atlases.len());
        let mut blobs: Vec<(&'static str, &[u8])> = Vec::with_capacity(used_atlases.len() * 2);
        let mut atlas_meta = Vec::with_capacity(used_atlases.len());

        for (mi, &kind) in used_atlases.iter().enumerate() {
            slot_to_mat[kind.material_slot()] = mi;
            let (albedo_png, normal_png): (&[u8], &[u8]) = baked
                .as_ref()
                .and_then(|b| b.get(kind))
                .unwrap_or_else(|| {
                    let (a, n) = kind.default_pngs();
                    (a.as_slice(), n.as_slice())
                });
            blobs.push((kind.albedo_uri(), albedo_png));
            blobs.push((kind.normal_uri(), normal_png));
            atlas_meta.push(json!({
                "material": kind.material_name(),
                "albedo": kind.albedo_uri(),
                "normal": kind.normal_uri(),
                "columns": kind.columns(),
                "resolution": kind.resolution(),
                "alpha_mode": "MASK",
                "alpha_cutoff": kind.alpha_cutoff(),
                "color_baked": bake_card_color,
                "embedded": true,
            }));
            mats.push(crate::gltf::Material {
                name: kind.material_name().into(),
                base_color_uri: Some(kind.albedo_uri().into()),
                normal_uri: Some(kind.normal_uri().into()),
                gltf: json!({
                    "doubleSided": true,
                    "alphaMode": "MASK",
                    "alphaCutoff": kind.alpha_cutoff(),
                    "pbrMetallicRoughness": {
                        "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                        "metallicFactor": 0.0,
                        "roughnessFactor": kind.roughness()
                    }
                }),
                extras: json!({
                    "clamp": true,
                    "note": if bake_card_color {
                        "clump-merged skinned alpha hair-card mesh; embedded procedural RGBA albedo (hair colour baked) + tangent-space normal atlas"
                    } else {
                        "clump-merged skinned alpha hair-card mesh; embedded procedural RGBA albedo + tangent-space normal atlas multiplied by linear COLOR_0"
                    },
                    "hair_mesh_style": style.as_str(),
                    "hair_mesh_sides": style.sides(),
                    "hair_card_color_baked": bake_card_color,
                }),
            });
        }
        if let Some(obj) = extras.as_object_mut() {
            if let Some(first) = atlas_meta.first() {
                obj.insert("hair_card_atlas".into(), first.clone());
            }
            obj.insert("hair_card_atlases".into(), json!(atlas_meta));
            obj.insert("hair_card_color_baked".into(), json!(bake_card_color));
        }
        let groups: Vec<crate::gltf::NodeGroup> = prims
            .into_iter()
            .filter(|p| !p.positions.is_empty() && !p.indices.is_empty())
            .map(|mut p| {
                let kind = haircards::CardAtlasKind::from_material_slot(p.material.unwrap_or(0));
                p.material = Some(slot_to_mat[kind.material_slot()]);
                let gname = p.name.clone();
                crate::gltf::NodeGroup { name: gname, prims: vec![p] }
            })
            .collect();
        let raw = crate::gltf::mesh_glb(name, &groups, &mats, skeleton, extras);
        return (crate::gltf::embed_glb_images(&raw, &blobs), baked);
    }

    let mat = crate::gltf::Material {
        name: format!("hair_{}", style.as_str()),
        base_color_uri: None,
        normal_uri: None,
        gltf: json!({
            "doubleSided": style.double_sided(),
            "pbrMetallicRoughness": {
                "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                "metallicFactor": 0.0,
                "roughnessFactor": 0.55
            }
        }),
        extras: json!({
            "note": "game-ready skinned hair/fur polygon mesh; linear COLOR_0 vertex colours",
            "hair_mesh_style": style.as_str(),
            "hair_mesh_sides": style.sides(),
        }),
    };
    let groups: Vec<crate::gltf::NodeGroup> = prims
        .into_iter()
        .filter(|p| !p.positions.is_empty() && !p.indices.is_empty())
        .map(|mut p| {
            p.material = Some(0);
            let gname = p.name.clone();
            crate::gltf::NodeGroup { name: gname, prims: vec![p] }
        })
        .collect();
    (crate::gltf::mesh_glb(name, &groups, &[mat], skeleton, extras), None)
}

/// Write a Wavefront `.obj` + `.mtl` companion (`<stem>.hair.obj` + `<stem>.hair.mtl`)
/// for alpha hair-card primitives referencing `textures/<atlas>_albedo.png` (`map_Kd`,
/// `map_d`) and `textures/<atlas>_normal.png` (`map_Bump`), so tools that do not read
/// vertex colours (e.g. Daz Studio / `.obj` pipelines) import textured, alpha-masked,
/// colour-baked hair cards out of the box.
pub fn write_hair_cards_obj_mtl(
    obj_path: &std::path::Path,
    name: &str,
    prims: &[crate::gltf::TriPrim],
) -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let used_atlases = haircards::used_atlases_for_prims(prims);
    let mut slot_to_mat = [0usize; 3];
    let mut mats = Vec::with_capacity(used_atlases.len());
    for (mi, &kind) in used_atlases.iter().enumerate() {
        slot_to_mat[kind.material_slot()] = mi;
        mats.push(crate::gltf::Material {
            name: kind.material_name().into(),
            base_color_uri: Some(format!("textures/{}", kind.albedo_uri())),
            normal_uri: Some(format!("textures/{}", kind.normal_uri())),
            gltf: json!({
                "doubleSided": true,
                "alphaMode": "MASK",
                "alphaCutoff": kind.alpha_cutoff(),
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                    "metallicFactor": 0.0,
                    "roughnessFactor": kind.roughness()
                }
            }),
            extras: json!({}),
        });
    }
    let groups: Vec<crate::gltf::NodeGroup> = prims
        .iter()
        .filter(|p| !p.positions.is_empty() && !p.indices.is_empty())
        .map(|p| {
            let mut pc = p.clone();
            let kind = haircards::CardAtlasKind::from_material_slot(pc.material.unwrap_or(0));
            pc.material = Some(slot_to_mat[kind.material_slot()]);
            let gname = pc.name.clone();
            crate::gltf::NodeGroup { name: gname, prims: vec![pc] }
        })
        .collect();
    crate::obj::write_obj_mtl(obj_path, name, &groups, &mats)
}

fn quantize_top4_skin(raw: &mut [(u16, f32)]) -> ([u16; 4], [u8; 4]) {
    raw.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut merged: Vec<(u16, f32)> = Vec::with_capacity(4);
    for &(j, w) in raw.iter() {
        if w <= 0.0 {
            continue;
        }
        if let Some(slot) = merged.iter_mut().find(|x| x.0 == j) {
            slot.1 += w;
        } else if merged.len() < 4 {
            merged.push((j, w));
        }
    }
    let total: f32 = merged.iter().map(|x| x.1).sum();
    if total <= 0.0 {
        return ([0, 0, 0, 0], [255, 0, 0, 0]);
    }
    let mut js = [0u16; 4];
    let mut ws = [0u8; 4];
    let mut sum = 0u32;
    let k = merged.len();
    for i in 0..k {
        js[i] = merged[i].0;
        let q = ((merged[i].1 / total) * 255.0).floor() as u32;
        ws[i] = q.min(255) as u8;
        sum += ws[i] as u32;
    }
    let mut rem = 255u32.saturating_sub(sum);
    let mut idx = 0;
    while rem > 0 && k > 0 {
        let s = idx % k;
        if ws[s] < 255 {
            ws[s] += 1;
            rem -= 1;
        }
        idx += 1;
    }
    (js, ws)
}

fn build_ribbon_prim(
    g: &Groom,
    sp: &StrandPrim,
    coat: Option<&Coat>,
    effective_share: f32,
    ro: &RibbonOptions<'_>,
) -> crate::gltf::TriPrim {
    use glam::Vec3;
    let kk = sp.k;
    let n = if kk < 2 { 0 } else { sp.positions.len() / kk };
    if n == 0 {
        return crate::gltf::TriPrim {
            name: sp.name.clone(),
            positions: Vec::new(),
            normals: Some(Vec::new()),
            tangents: None,
            uvs: vec![Vec::new()],
            colors: None,
            colors1: None,
            regions: None,
            tint: Some(Vec::new()),
            indices: Vec::new(),
            material: Some(0),
            joints: (!ro.skeleton.is_empty()).then(Vec::new),
            weights: (!ro.skeleton.is_empty()).then(Vec::new),
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        };
    }

    let widths: Option<&[f32]> = sp.attrs.iter().find(|(k, _)| k == "_WIDTH").map(|(_, v)| v.as_slice());
    let has_col = sp.colour.len() == sp.positions.len();

    // Root centroid for consistent outward card orientation.
    let mut csum = Vec3::ZERO;
    for s in 0..n {
        csum += Vec3::from_array(sp.positions[s * kk]);
    }
    let centroid = csum / n as f32;

    // Density-aware width multiplier when automatic width is requested:
    // sparser strands widen smoothly (up to 4.5x, capped at 4.5 mm half-width)
    // so low-poly game-ready strands keep full visual coverage.
    let explicit_hw = ro.half_width_m.filter(|&w| w > 0.0);
    let density_boost = (1.0 / effective_share.max(0.02).sqrt()).clamp(1.0, 4.5);

    // Build skeleton hash lookup + fallback joint list.
    let has_skel = !ro.skeleton.is_empty();
    let mut skel_by_hash: std::collections::HashMap<u32, u16> = std::collections::HashMap::with_capacity(ro.skeleton.len() * 2);
    let mut skel_positions: Vec<(u16, Vec3, bool)> = Vec::with_capacity(ro.skeleton.len());
    for (i, j) in ro.skeleton.iter().enumerate() {
        let ji = i as u16;
        skel_by_hash.entry(crate::meta7a::joaat(&j.name)).or_insert(ji);
        if let Some((base, _)) = j.name.split_once('.') {
            skel_by_hash.entry(crate::meta7a::joaat(base)).or_insert(ji);
        }
        let pos = Vec3::new(j.bind[12], j.bind[13], j.bind[14]);
        let is_core = j.name.starts_with("SKEL_");
        skel_positions.push((ji, pos, is_core));
    }
    let fallback_joint: Option<u16> = ro
        .fallback_bones
        .iter()
        .find_map(|b| skel_by_hash.get(&crate::meta7a::joaat(b)).copied())
        .or_else(|| {
            (g.bones.len() == 1)
                .then(|| skel_by_hash.get(&g.bones[0]).copied())
                .flatten()
        });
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

    let strand_skin = |s: usize, root: Vec3| -> ([u16; 4], [u8; 4]) {
        if !has_skel {
            return ([0; 4], [255, 0, 0, 0]);
        }
        let mut raw: Vec<(u16, f32)> = Vec::with_capacity(12);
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
                            raw.push((ji, w * gw));
                        }
                    }
                }
            }
        };
        if let Some(c) = coat {
            if let Some(&(tri, w)) = c.guides.get(s) {
                for m in 0..3 {
                    push_guide(tri[m] as usize, w[m]);
                }
            }
        } else {
            push_guide(s, 1.0);
        }
        if !raw.is_empty() {
            return quantize_top4_skin(&mut raw);
        }
        let ji = fallback_joint.unwrap_or_else(|| nearest_joint(root));
        ([ji, 0, 0, 0], [255, 0, 0, 0])
    };

    let style = ro.style;
    let vps = style.verts_per_strand(kk);
    let tps = style.tris_per_strand(kk);
    let vcount = n * vps;
    let icount = n * tps * 3;
    let mut positions = Vec::with_capacity(vcount);
    let mut normals = Vec::with_capacity(vcount);
    let mut uvs = Vec::with_capacity(vcount);
    let mut tint = Vec::with_capacity(vcount);
    let mut joints = if has_skel { Vec::with_capacity(vcount) } else { Vec::new() };
    let mut weights = if has_skel { Vec::with_capacity(vcount) } else { Vec::new() };
    let mut indices = Vec::with_capacity(icount);

    // Precompute unit circle offsets for 3D tube cross-sections.
    let tube_sides = match style {
        HairMeshStyle::Tubes(s) => s.clamp(3, 8) as usize,
        _ => 0,
    };
    let mut ring_cs = [(0.0f32, 0.0f32); 8];
    for (i, cs) in ring_cs.iter_mut().take(tube_sides).enumerate() {
        let ang = std::f32::consts::TAU * (i as f32) / (tube_sides as f32);
        *cs = (ang.cos(), ang.sin());
    }

    for s in 0..n {
        let base_pt = s * kk;
        let root = Vec3::from_array(sp.positions[base_pt]);
        let (j4, w4) = strand_skin(s, root);
        let base_v = positions.len() as u32;
        let mut prev_side = Vec3::ZERO;
        let mut strand_len = 0.0f32;
        for j in 1..kk {
            strand_len += (Vec3::from_array(sp.positions[base_pt + j])
                - Vec3::from_array(sp.positions[base_pt + j - 1]))
            .length();
        }
        let len_floor = (strand_len * 0.06).max(0.00018);
        let len_cap = (strand_len * 0.10).max(0.00035).min(0.0045);

        for j in 0..kk {
            let pi = base_pt + j;
            let p = Vec3::from_array(sp.positions[pi]);
            let t = j as f32 / (kk - 1) as f32;
            let dir_raw = if j == 0 {
                Vec3::from_array(sp.positions[base_pt + 1]) - p
            } else if j + 1 == kk {
                p - Vec3::from_array(sp.positions[pi - 1])
            } else {
                Vec3::from_array(sp.positions[pi + 1]) - Vec3::from_array(sp.positions[pi - 1])
            };
            let dir = if dir_raw.length_squared() > 1e-12 {
                dir_raw.normalize()
            } else {
                Vec3::Z
            };
            let mut side = if prev_side.length_squared() > 1e-6 {
                prev_side - dir * prev_side.dot(dir)
            } else {
                let radial = root - centroid;
                let s0 = dir.cross(radial);
                if s0.length_squared() > 1e-10 {
                    s0
                } else {
                    let alt = if dir.x.abs() < 0.85 { Vec3::X } else { Vec3::Y };
                    dir.cross(alt)
                }
            };
            if side.length_squared() <= 1e-12 {
                let alt = if dir.x.abs() < 0.85 { Vec3::X } else { Vec3::Y };
                side = dir.cross(alt);
            }
            side = side.normalize();
            prev_side = side;

            let nrm_raw = side.cross(dir);
            let nrm = if nrm_raw.length_squared() > 1e-12 {
                nrm_raw.normalize()
            } else {
                Vec3::Z
            };
            // Right-handed basis `(side, b2, dir)` where `side × b2 = dir`.
            let b2 = -nrm;

            let taper = 1.0 - 0.72 * t;
            let hw = match explicit_hw {
                Some(w) => w * taper,
                None => {
                    let pt_w = widths.and_then(|ws| ws.get(pi).copied()).unwrap_or(g.width);
                    let base_hw = (pt_w * 0.5).max(0.00055).min(len_floor);
                    (base_hw * density_boost * taper).min(len_cap)
                }
            };

            let rgba = if has_col {
                let c = sp.colour[pi];
                [
                    (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    255u8,
                ]
            } else {
                [255, 255, 255, 255]
            };

            match style {
                HairMeshStyle::Ribbons | HairMeshStyle::Cards => {
                    positions.push((p - side * hw).to_array());
                    positions.push((p + side * hw).to_array());
                    normals.push(nrm.to_array());
                    normals.push(nrm.to_array());
                    uvs.push([0.0, t]);
                    uvs.push([1.0, t]);
                    tint.push(rgba);
                    tint.push(rgba);
                    if has_skel {
                        joints.push(j4);
                        joints.push(j4);
                        weights.push(w4);
                        weights.push(w4);
                    }
                }
                HairMeshStyle::Crossed => {
                    // Card A (along `side`, normal `nrm`) + orthogonal Card B (along `b2`, normal `side`).
                    positions.push((p - side * hw).to_array());
                    positions.push((p + side * hw).to_array());
                    positions.push((p - b2 * hw).to_array());
                    positions.push((p + b2 * hw).to_array());
                    normals.push(nrm.to_array());
                    normals.push(nrm.to_array());
                    normals.push(side.to_array());
                    normals.push(side.to_array());
                    uvs.push([0.0, t]);
                    uvs.push([1.0, t]);
                    uvs.push([0.0, t]);
                    uvs.push([1.0, t]);
                    for _ in 0..4 {
                        tint.push(rgba);
                    }
                    if has_skel {
                        for _ in 0..4 {
                            joints.push(j4);
                            weights.push(w4);
                        }
                    }
                }
                HairMeshStyle::Tubes(_) => {
                    if j + 1 == kk {
                        // Converged apex tip closes the 3D strand tube cleanly.
                        positions.push(p.to_array());
                        normals.push(dir.to_array());
                        uvs.push([0.5, 1.0]);
                        tint.push(rgba);
                        if has_skel {
                            joints.push(j4);
                            weights.push(w4);
                        }
                    } else {
                        for (i, &(ca, sa)) in ring_cs.iter().take(tube_sides).enumerate() {
                            let rad = side * ca + b2 * sa;
                            positions.push((p + rad * hw).to_array());
                            normals.push(rad.to_array());
                            uvs.push([i as f32 / tube_sides as f32, t]);
                            tint.push(rgba);
                            if has_skel {
                                joints.push(j4);
                                weights.push(w4);
                            }
                        }
                    }
                }
            }
        }

        match style {
            HairMeshStyle::Ribbons | HairMeshStyle::Cards => {
                for j in 0..(kk - 1) as u32 {
                    let a = base_v + j * 2;
                    let b = a + 1;
                    let c = a + 2;
                    let d = a + 3;
                    indices.extend_from_slice(&[a, b, c, b, d, c]);
                }
            }
            HairMeshStyle::Crossed => {
                for j in 0..(kk - 1) as u32 {
                    let a0 = base_v + j * 4;
                    let b0 = a0 + 1;
                    let c0 = a0 + 4;
                    let d0 = a0 + 5;
                    indices.extend_from_slice(&[a0, b0, c0, b0, d0, c0]);
                    let a1 = a0 + 2;
                    let b1 = a0 + 3;
                    let c1 = a0 + 6;
                    let d1 = a0 + 7;
                    indices.extend_from_slice(&[a1, b1, c1, b1, d1, c1]);
                }
            }
            HairMeshStyle::Tubes(_) => {
                let ts = tube_sides as u32;
                for j in 0..(kk - 2) as u32 {
                    let r0 = base_v + j * ts;
                    let r1 = r0 + ts;
                    for i in 0..ts {
                        let inext = (i + 1) % ts;
                        let a = r0 + i;
                        let b = r0 + inext;
                        let c = r1 + i;
                        let d = r1 + inext;
                        indices.extend_from_slice(&[a, b, c, b, d, c]);
                    }
                }
                // Apex fan from last ring (`kk - 2`) to converged tip vertex.
                let rlast = base_v + ((kk - 2) as u32) * ts;
                let tip = rlast + ts;
                for i in 0..ts {
                    let inext = (i + 1) % ts;
                    indices.extend_from_slice(&[rlast + i, rlast + inext, tip]);
                }
            }
        }
    }

    crate::gltf::TriPrim {
        name: sp.name.clone(),
        positions,
        normals: Some(normals),
        tangents: None,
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
    }
}

fn deform_ribbon_prim_by_skin(
    rp: &mut crate::gltf::TriPrim,
    g: &Groom,
    coat: Option<&Coat>,
    kk: usize,
    style: HairMeshStyle,
    skin_by_hash_rage: &std::collections::HashMap<u32, glam::Mat4>,
) {
    if kk < 2 || skin_by_hash_rage.is_empty() {
        return;
    }
    let vps = style.verts_per_strand(kk);
    if vps == 0 {
        return;
    }
    let n = rp.positions.len() / vps;
    for s in 0..n {
        let m = if let Some(c) = coat {
            let Some(&(tri, w)) = c.guides.get(s) else { continue };
            let mut cols = [glam::Vec4::ZERO; 4];
            let mut any = false;
            for idx in 0..3 {
                let gi = tri[idx] as usize;
                let gm = match guide_skin_mat_rage(g, gi, skin_by_hash_rage) {
                    Some(x) => {
                        any = true;
                        x
                    }
                    None => glam::Mat4::IDENTITY,
                };
                cols[0] += gm.x_axis * w[idx];
                cols[1] += gm.y_axis * w[idx];
                cols[2] += gm.z_axis * w[idx];
                cols[3] += gm.w_axis * w[idx];
            }
            if !any {
                continue;
            }
            glam::Mat4::from_cols(cols[0], cols[1], cols[2], cols[3])
        } else {
            let Some(gm) = guide_skin_mat_rage(g, s, skin_by_hash_rage) else { continue };
            gm
        };
        if !m.is_finite() {
            continue;
        }
        let m3 = glam::Mat3::from_mat4(m);
        let nmat = if m3.determinant().abs() > 1e-12 {
            m3.inverse().transpose()
        } else {
            m3
        };
        let start = s * vps;
        for vi in start..start + vps {
            let q = m.transform_point3(glam::Vec3::from_array(rp.positions[vi]));
            if q.is_finite() {
                rp.positions[vi] = q.to_array();
            }
            if let Some(norms) = &mut rp.normals {
                let nv = nmat * glam::Vec3::from_array(norms[vi]);
                let len = nv.length();
                if len > 1e-6 && nv.is_finite() {
                    norms[vi] = (nv / len).to_array();
                }
            }
        }
    }
}

/// The fur groom pieces of an animal root (e.g. `crm_bear_blackamerican_m_00`,
/// `crm_deer_whitetailed_m_00`, `crb_eagle_bald_m_00`): resolves the animal's
/// default `body` and `head` fur variants via [`crate::furlink::for_animal`],
/// filtered by `slots` (`"body"` / `"fur body"`, `"head"` / `"fur head"`, or
/// all when empty). Returns `(slot_label, placeholder_name, groom_offsets, confidence)`.
pub fn animal_grooms(
    work: &std::path::Path,
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    root: &str,
    skin_entries: &[&crate::scan::Entry],
    slots: &[String],
) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let skin: Vec<(String, Vec<[f32; 3]>)> = skin_entries
        .iter()
        .filter_map(|e| Some((e.name.as_deref()?.to_string(), crate::pedlook::mesh_points(a, e)?)))
        .collect();
    let link = crate::furlink::for_animal(work, a, all, root, &skin).map_err(|e| format!("{e:#}"))?;
    let mut out = Vec::new();
    for slot in ["body", "head"] {
        let label = format!("fur {slot}");
        let want = slots.is_empty()
            || slots.iter().any(|s| {
                let sl = s.to_ascii_lowercase();
                sl == slot || sl == label || sl == "fur" || sl == "hair"
            });
        if !want {
            continue;
        }
        if let Some(v) = link.default_variant(slot).filter(|v| !v.grooms.is_empty()) {
            out.push((label, v.name.clone(), v.grooms.clone(), if v.exact { 1.0 } else { 0.85 }));
        }
    }
    Ok(out)
}

/// The groom pieces of a character's outfit: per strand part (`p.strands`) AND
/// any non-placeholder clothing-with-fur part (`!p.strands`, e.g. animal
/// costumes, novelty masks/gloves/shoes/tails, fuzzy sliders) of outfit
/// `outfit` of `look` whose slot is in `slots` (all when empty), its slot,
/// the placeholder the grooms are placed under, and the densest groom of
/// every piece. Resolved as the viewer does: by the item's asset GUID (for
/// the head's fit), else by the placeholder/drawable name.
pub fn character_grooms(work: &std::path::Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], look: &crate::pedlook::Look, outfit: usize, slots: &[String]) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let t = crate::hairlink::get(work, a, all)?;
    let o = look.outfits.get(outfit).ok_or_else(|| format!("{} has {} outfits", look.model, look.outfits.len()))?;
    let want_garment_fur = slots.is_empty()
        || slots
            .iter()
            .any(|s| s.eq_ignore_ascii_case("hair") || s.eq_ignore_ascii_case("fur") || s.eq_ignore_ascii_case("garment"));
    let mut v = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in &o.parts {
        let slot_ok = if p.strands {
            slots.is_empty() || slots.iter().any(|s| s.eq_ignore_ascii_case(&p.slot))
        } else {
            want_garment_fur || slots.iter().any(|s| s.eq_ignore_ascii_case(&p.slot))
        };
        if !slot_ok {
            continue;
        }
        let guid = p.guid.as_deref().unwrap_or("");
        let l = u64::from_str_radix(guid, 16)
            .ok()
            .and_then(|g| t.resolve(g, look.fit.as_deref()))
            .or_else(|| t.by_placeholder(&p.drawable));
        let Some(l) = l else { continue };
        // Non-placeholder garments (`!p.strands`) only attach grooms when the
        // link is confident (avoids spurious inferred matches on plain clothes).
        if !p.strands && (l.confidence < 0.5 || l.grooms.is_empty()) {
            continue;
        }
        let grooms = t.uncontested(l);
        if grooms.is_empty() || !seen.insert(l.placeholder.clone()) {
            continue;
        }
        v.push((p.slot.clone(), l.placeholder.clone(), grooms, l.confidence));
    }
    Ok(v)
}

/// The grooms placed under placeholders matching `re` (other hair styles
/// and beards of a character), the most probable placement of each.
pub fn placeholder_grooms(work: &std::path::Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], re: &regex::Regex) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let t = crate::hairlink::get(work, a, all)?;
    let mut seen = std::collections::BTreeMap::new();
    for l in t.links.values().flatten().filter(|l| !l.grooms.is_empty() && re.is_match(&l.placeholder)) {
        let e = seen.entry(l.placeholder.clone()).or_insert(l);
        if l.confidence > e.confidence {
            *e = l;
        }
    }
    Ok(seen.into_values().map(|l| (crate::pedlook::slot_of(&l.placeholder), l.placeholder.clone(), t.uncontested(l), l.confidence)).collect())
}

/// Resolve any selected `--parts` drawable names that are strand placeholders
/// in `hairlink` (filtered by `slots` when non-empty).
pub fn parts_grooms(
    work: &std::path::Path,
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    part_names: &[String],
    slots: &[String],
) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    if part_names.is_empty() {
        return Ok(Vec::new());
    }
    let t = crate::hairlink::get(work, a, all)?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in part_names {
        let name = raw.to_ascii_lowercase();
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(l) = t.by_placeholder(&name).filter(|l| !l.grooms.is_empty()) else {
            continue;
        };
        let slot = crate::pedlook::slot_of(&l.placeholder);
        if !slots.is_empty() && !slots.iter().any(|s| s.eq_ignore_ascii_case(&slot)) {
            continue;
        }
        out.push((slot, l.placeholder.clone(), t.uncontested(l), l.confidence));
    }
    Ok(out)
}

fn is_rig_class_tok(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() == 3
        && matches!(b[0], b'f' | b'm')
        && b[1].is_ascii_alphabetic()
        && b[2].is_ascii_digit()
}

/// Extract the 3-character head rig class (e.g. `"fr1"`, `"mr1"`, `"fb1"`,
/// `"mb1"`, `"fo1"`, `"mo1"`, `"mi1"`, `"mk1"`, `"fc1"`, `"mc1"`) from a head
/// drawable name like `cs_char_head_fr1_cau_000_m_full` or
/// `head_mr1_afr_017_m_full`.
pub fn head_rig_class(head_name: &str) -> Option<String> {
    let lo = head_name.to_ascii_lowercase();
    let rest = if let Some((_, r)) = lo.split_once("_head_") {
        r
    } else if let Some(r) = lo.strip_prefix("head_") {
        r
    } else {
        return None;
    };
    let rest = rest.strip_prefix("base_").unwrap_or(rest);
    let tok = rest.split('_').next()?;
    is_rig_class_tok(tok).then(|| tok.to_string())
}

/// When `placeholder` is a shared generic rig groom (e.g.
/// `browsflat_fr1_000_short_m_full`, `lashescat_fr1_001_full`, generic
/// `beard*_mr1_*` / `hair*_fr1_*`) authored on a canonical base head rather
/// than sculpted specifically for `head_name` / `character_prefix`, returns
/// the **groom's** authored 3-character rig class (e.g. `"fr1"`, `"mr1"`).
///
/// Cross-class combinations are supported because all human rig classes
/// (`fr1`, `mr1`, `fb1`, `mb1`, `fo1`, `mo1`, `fc1`, `mc1`, `mi1`, `mk1`)
/// share the same canonical head mesh topology: e.g. an `fb1`/`fo1` character
/// wearing `lashesnatural_fr1_000_full` conforms from `head_fr1_base_000_*`
/// onto their sculpted `fb1`/`fo1` head.
pub fn shared_groom_rig_class(placeholder: &str, head_name: &str, character_prefix: &str) -> Option<String> {
    let head_lo = head_name.to_ascii_lowercase();
    head_rig_class(&head_lo)?;
    let ph_lo = placeholder.to_ascii_lowercase();
    // Character-specific or head-owner-specific grooms are already sculpted to their head.
    if let Some((owner, _)) = head_lo.split_once("_head_") {
        if !owner.is_empty() && ph_lo.starts_with(&format!("{owner}_")) {
            return None;
        }
    }
    let cp_lo = character_prefix.to_ascii_lowercase();
    if !cp_lo.is_empty() && ph_lo.starts_with(&format!("{cp_lo}_")) {
        return None;
    }
    if ["cs_", "ig_", "u_", "player_", "mp_", "s_", "a_"]
        .iter()
        .any(|p| ph_lo.starts_with(p))
    {
        return None;
    }
    if !matches!(
        crate::pedlook::slot_of(&ph_lo).as_str(),
        "hair" | "brows" | "lashes" | "beard"
    ) {
        return None;
    }
    let gcls = ph_lo.split('_').skip(1).find(|t| is_rig_class_tok(t))?;
    // Skip only when the target head IS the canonical base head of this groom's class.
    if head_lo.starts_with(&format!("head_{gcls}_base_000_"))
        || head_lo.starts_with(&format!("a_head_base_{gcls}_"))
    {
        return None;
    }
    Some(gcls.to_string())
}

/// True when `placeholder` is a shared generic rig groom authored on a
/// canonical base head rather than sculpted specifically for `head_name` /
/// `character_prefix`.
pub fn is_shared_rig_groom(placeholder: &str, head_name: &str, character_prefix: &str) -> bool {
    shared_groom_rig_class(placeholder, head_name, character_prefix).is_some()
}

#[derive(Clone, Copy)]
struct MatchedHeadTri {
    base: [glam::Vec3; 3],
    target: [glam::Vec3; 3],
    base_n: glam::Vec3,
    target_n: glam::Vec3,
    rot: glam::Mat3,
}

/// Base-head -> sculpted-head triangle surface deformer for shared generic
/// `fr1`/`mr1`/... facial & scalp grooms (`brows*`, `lashes*`, `beard*`, shared
/// `hair*`). Transports every guide strand from its closest triangle + tangent
/// frame on the rig's canonical base head (`head_<class>_base_000_*_full` /
/// `a_head_base_<class>_cau_000_m*`) onto the exact corresponding triangle on
/// the character's sculpted head (matched via `(UV0, UV2)` vertex
/// correspondence in RAGE Z-up metres).
pub struct HeadConform {
    cell: f32,
    tris: Vec<MatchedHeadTri>,
    grid: std::collections::HashMap<(i32, i32, i32), Vec<usize>>,
}

impl HeadConform {
    /// Build a deformer directly from decoded RAGE Z-up meshes
    /// `(positions, indices, uv0, uv2)` of the base head and target head.
    pub fn from_meshes(
        base_pos: &[[f32; 3]],
        base_idx: &[u32],
        base_uv0: &[[f32; 2]],
        base_uv2: Option<&[[f32; 2]]>,
        target_pos: &[[f32; 3]],
        target_uv0: &[[f32; 2]],
        target_uv2: Option<&[[f32; 2]]>,
    ) -> Option<Self> {
        if base_pos.is_empty() || base_idx.len() < 3 || base_uv0.len() != base_pos.len() || target_uv0.len() != target_pos.len() {
            return None;
        }
        let use_uv2 = base_uv2.is_some_and(|u| u.len() == base_pos.len())
            && target_uv2.is_some_and(|u| u.len() == target_pos.len());
        let uv_key = |u0: [f32; 2], u2: [f32; 2], scale: f32| -> (i32, i32, i32, i32) {
            (
                (u0[0] * scale).round() as i32,
                (u0[1] * scale).round() as i32,
                if use_uv2 { (u2[0] * scale).round() as i32 } else { 0 },
                if use_uv2 { (u2[1] * scale).round() as i32 } else { 0 },
            )
        };
        let mut tmap_fine: std::collections::HashMap<(i32, i32, i32, i32), Vec<usize>> = Default::default();
        let mut tmap_coarse: std::collections::HashMap<(i32, i32, i32, i32), Vec<usize>> = Default::default();
        for ti in 0..target_pos.len() {
            let u0 = target_uv0[ti];
            let u2 = target_uv2.map_or([0.0, 0.0], |u| u[ti]);
            tmap_fine.entry(uv_key(u0, u2, 1e4)).or_default().push(ti);
            tmap_coarse.entry(uv_key(u0, u2, 1e3)).or_default().push(ti);
        }
        let dist2 = |a: [f32; 3], b: [f32; 3]| {
            (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
        };
        let mut b_to_t: Vec<Option<usize>> = Vec::with_capacity(base_pos.len());
        let mut matched = 0usize;
        for bi in 0..base_pos.len() {
            let u0 = base_uv0[bi];
            let u2 = base_uv2.map_or([0.0, 0.0], |u| u[bi]);
            let cands = tmap_fine
                .get(&uv_key(u0, u2, 1e4))
                .or_else(|| tmap_coarse.get(&uv_key(u0, u2, 1e3)));
            let best = cands.and_then(|cs| {
                cs.iter()
                    .copied()
                    .min_by(|&a, &b| dist2(base_pos[bi], target_pos[a]).total_cmp(&dist2(base_pos[bi], target_pos[b])))
                    .filter(|&ti| dist2(base_pos[bi], target_pos[ti]) < 0.05 * 0.05)
            });
            if best.is_some() {
                matched += 1;
            }
            b_to_t.push(best);
        }
        if matched * 20 < base_pos.len() * 19 {
            // Require >= 95% vertex correspondence so incompatible meshes are never warped.
            return None;
        }

        let tri_frame = |a: glam::Vec3, b: glam::Vec3, c: glam::Vec3| -> Option<glam::Mat3> {
            let e1 = b - a;
            let e2 = c - a;
            let n_raw = e1.cross(e2);
            if e1.length_squared() < 1e-12 || n_raw.length_squared() < 1e-14 {
                return None;
            }
            let t = e1.normalize();
            let n = n_raw.normalize();
            let bi = n.cross(t);
            Some(glam::Mat3::from_cols(t, bi, n))
        };

        let cell = 0.02f32;
        let mut tris = Vec::with_capacity(base_idx.len() / 3);
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<usize>> = Default::default();
        for tri in base_idx.chunks_exact(3) {
            let (b0, b1, b2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(Some(t0)), Some(Some(t1)), Some(Some(t2))) =
                (b_to_t.get(b0).copied(), b_to_t.get(b1).copied(), b_to_t.get(b2).copied())
            else {
                continue;
            };
            let base = [
                glam::Vec3::from_array(base_pos[b0]),
                glam::Vec3::from_array(base_pos[b1]),
                glam::Vec3::from_array(base_pos[b2]),
            ];
            let target = [
                glam::Vec3::from_array(target_pos[t0]),
                glam::Vec3::from_array(target_pos[t1]),
                glam::Vec3::from_array(target_pos[t2]),
            ];
            let fb = tri_frame(base[0], base[1], base[2]);
            let ft = tri_frame(target[0], target[1], target[2]);
            let base_n = fb.map_or(glam::Vec3::ZERO, |f| f.z_axis);
            let target_n = ft.map_or(base_n, |f| f.z_axis);
            let rot = match (fb, ft) {
                (Some(fb), Some(ft)) => {
                    let r = ft * fb.transpose();
                    if r.determinant() > 0.5 { r } else { glam::Mat3::IDENTITY }
                }
                _ => glam::Mat3::IDENTITY,
            };
            let idx = tris.len();
            tris.push(MatchedHeadTri { base, target, base_n, target_n, rot });
            let lo = base[0].min(base[1]).min(base[2]);
            let hi = base[0].max(base[1]).max(base[2]);
            let (x0, x1) = ((lo.x / cell).floor() as i32, (hi.x / cell).floor() as i32);
            let (y0, y1) = ((lo.y / cell).floor() as i32, (hi.y / cell).floor() as i32);
            let (z0, z1) = ((lo.z / cell).floor() as i32, (hi.z / cell).floor() as i32);
            for cx in x0..=x1 {
                for cy in y0..=y1 {
                    for cz in z0..=z1 {
                        grid.entry((cx, cy, cz)).or_default().push(idx);
                    }
                }
            }
        }
        (!tris.is_empty()).then_some(Self { cell, tris, grid })
    }

    /// Build a deformer directly from `packs.rpf` by locating the canonical
    /// base head for `target_head_name`'s rig class (`head_<class>_base_000_*_full`
    /// or `a_head_base_<class>_cau_000_m*`) and matching it to `target_entry`.
    pub fn from_archive(
        a: &crate::game::ArchiveInfo,
        entries: &[crate::scan::Entry],
        target_entry: &crate::scan::Entry,
        target_head_name: &str,
    ) -> Option<Self> {
        let head_lo = target_head_name.to_ascii_lowercase();
        if head_lo.contains("_base_000_") || head_lo.contains("_head_base_") {
            return None;
        }
        let class = head_rig_class(&head_lo)?;
        Self::from_archive_for_class(a, entries, target_entry, &class)
    }

    /// Load the canonical base head for `base_class` (e.g. `"fr1"`, `"mr1"`)
    /// and `target_entry` from `packs.rpf`, then build a [`HeadConform`]
    /// deformer between them. Supports cross-class conforming (e.g. `"fr1"`
    /// lashes/brows onto an `"fb1"` or `"fo1"` sculpted head).
    pub fn from_archive_for_class(
        a: &crate::game::ArchiveInfo,
        entries: &[crate::scan::Entry],
        target_entry: &crate::scan::Entry,
        base_class: &str,
    ) -> Option<Self> {
        let class = base_class.to_ascii_lowercase();
        let pfx1 = format!("head_{class}_base_000_");
        let pfx2 = format!("a_head_base_{class}_cau_000_");
        let pick_lod0 = |pred: &dyn Fn(&str) -> bool| -> Option<&crate::scan::Entry> {
            entries
                .iter()
                .filter(|e| e.rtype.as_deref() == Some("dr"))
                .filter(|e| {
                    e.name.as_deref().is_some_and(|n| {
                        let nl = n.to_ascii_lowercase();
                        !nl.contains("eye") && !nl.contains("tattoo") && pred(&nl)
                    })
                })
                .max_by_key(|e| e.usize)
        };
        let base_entry = pick_lod0(&|nl| nl.starts_with(&pfx1) && nl.ends_with("_full"))
            .or_else(|| pick_lod0(&|nl| nl.starts_with(&pfx1)))
            .or_else(|| pick_lod0(&|nl| nl.starts_with(&pfx2)))?;
        if base_entry.off == target_entry.off {
            return None;
        }
        let decode_primary = |e: &crate::scan::Entry| -> Option<(Vec<[f32; 3]>, Vec<u32>, Vec<[f32; 2]>, Option<Vec<[f32; 2]>>)> {
            let r = crate::resource::Resource::load(&a.path, e).ok()?;
            let bufs = crate::drawable::find_buffers(&r);
            let geoms = crate::drawable::find_geometries(&r, &bufs);
            let slice = |i: usize| {
                let b = &bufs[i];
                let end = (b.gfx_off + b.bytes).min(r.gfx.len() as u64) as usize;
                &r.gfx[(b.gfx_off as usize).min(end)..end]
            };
            geoms
                .iter()
                .filter_map(|g| {
                    let h = bufs[g.vertex_buffer].mesh_blob.as_ref()?;
                    let m = crate::drawable::decode_mesh(slice(g.vertex_buffer), h, slice(g.index_buffer));
                    let uv0 = m.uvs.first()?.1.clone();
                    if uv0.len() != m.positions.len() || m.indices.len() < 3 {
                        return None;
                    }
                    let uv2 = m.uvs.get(2).map(|u| u.1.clone()).filter(|u| u.len() == m.positions.len());
                    Some((m.positions, m.indices, uv0, uv2))
                })
                .max_by_key(|m| m.0.len())
        };
        let (bp, bi, bu0, bu2) = decode_primary(base_entry)?;
        let (tp, _, tu0, tu2) = decode_primary(target_entry)?;
        Self::from_meshes(&bp, &bi, &bu0, bu2.as_deref(), &tp, &tu0, tu2.as_deref())
    }

    fn nearest_tri(&self, p: glam::Vec3, strand_dir: Option<glam::Vec3>) -> Option<(usize, [f32; 3], glam::Vec3, f32)> {
        let cx = (p.x / self.cell).floor() as i32;
        let cy = (p.y / self.cell).floor() as i32;
        let cz = (p.z / self.cell).floor() as i32;
        let mut best_any: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
        let mut best_fwd: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
        let consider = |ti: usize,
                        best_any: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>,
                        best_fwd: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>| {
            let t = &self.tris[ti];
            let (bary, q, d2) = closest_point_on_tri(p, t.base[0], t.base[1], t.base[2]);
            if best_any.is_none_or(|b| d2 < b.3) {
                *best_any = Some((ti, bary, q, d2));
            }
            if let Some(dir) = strand_dir {
                if t.base_n.length_squared() > 0.5 && t.base_n.dot(dir) >= -0.25 && best_fwd.is_none_or(|b| d2 < b.3) {
                    *best_fwd = Some((ti, bary, q, d2));
                }
            }
        };
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(list) = self.grid.get(&(cx + dx, cy + dy, cz + dz)) {
                        for &ti in list {
                            consider(ti, &mut best_any, &mut best_fwd);
                        }
                    }
                }
            }
        }
        if best_any.is_none() {
            for ti in 0..self.tris.len() {
                consider(ti, &mut best_any, &mut best_fwd);
            }
        }
        // On thin eyelid rims, prefer an outward-facing triangle (consistent with
        // the strand's growth direction) when it lies within 5 mm of the root and
        // within 2 mm of the unconstrained nearest hit, preventing snapping onto
        // back-facing interior eyelid-socket triangles.
        match (best_fwd, best_any) {
            (Some(f), Some(a)) if f.3 <= 0.005 * 0.005 && f.3.sqrt() <= a.3.sqrt() + 0.002 => Some(f),
            (_, a) => a,
        }
    }

    /// Deform all guide strands of `g` from the canonical base head onto the
    /// sculpted target head. Returns `true` if applied, or `false` if the
    /// groom's guide roots are too far from the base head (> 15 mm median).
    pub fn conform_groom(&self, g: &mut Groom) -> bool {
        let k = g.points_per_strand;
        if k == 0 || g.strands == 0 || g.points.len() < g.strands * k {
            return false;
        }
        let mut hits: Vec<(usize, [f32; 3], glam::Vec3, f32)> = Vec::with_capacity(g.strands);
        let mut dists_sq: Vec<f32> = Vec::with_capacity(g.strands);
        for s in 0..g.strands {
            let r = glam::Vec3::from_array(g.points[s * k]);
            let dir = (k > 1)
                .then(|| glam::Vec3::from_array(g.points[s * k + 1]) - r)
                .filter(|v| v.length_squared() > 1e-10)
                .map(|v| v.normalize());
            let Some(h) = self.nearest_tri(r, dir) else {
                return false;
            };
            dists_sq.push(h.3);
            hits.push(h);
        }
        dists_sq.sort_by(|a, b| a.total_cmp(b));
        let med_d2 = dists_sq[dists_sq.len() / 2];
        if med_d2 > 0.015 * 0.015 {
            return false;
        }

        let mut rmin = [f32::INFINITY; 3];
        let mut rmax = [f32::NEG_INFINITY; 3];
        let mut shift_sum = glam::Vec3::ZERO;
        for (s, &(ti, bary, p_base, _)) in hits.iter().enumerate() {
            let tri = &self.tris[ti];
            let p_target = tri.target[0] * bary[0] + tri.target[1] * bary[1] + tri.target[2] * bary[2];
            let rot = tri.rot;
            let base_i = s * k;
            let r_old = glam::Vec3::from_array(g.points[base_i]);
            let mut r_off = rot * (r_old - p_base);
            // Shared facial grooms (e.g. beard stubble authored on a slightly
            // smaller head than `head_<class>_base_000`) can sit 1-4 mm inside
            // the canonical base head. Preserving a negative normal offset would
            // bury short stubble tips under the target head's skin, so lift
            // negative normal offsets (within 12 mm, consistent with strand
            // growth direction) back onto the target surface while keeping
            // outward clearances untouched.
            let mut lift = glam::Vec3::ZERO;
            if tri.target_n.length_squared() > 0.5 && r_off.length_squared() < 0.012 * 0.012 {
                let n_comp = r_off.dot(tri.target_n);
                if n_comp < 0.0 {
                    let dir_ok = if k > 1 {
                        let d = rot * (glam::Vec3::from_array(g.points[base_i + 1]) - r_old);
                        d.length_squared() <= 1e-10 || tri.target_n.dot(d.normalize()) >= -0.25
                    } else {
                        true
                    };
                    if dir_ok {
                        lift = tri.target_n * (-n_comp);
                        r_off += lift;
                    }
                }
            }
            let r_new = p_target + r_off;
            shift_sum += r_new - r_old;
            for j in 0..k {
                let q = glam::Vec3::from_array(g.points[base_i + j]);
                g.points[base_i + j] = (p_target + rot * (q - p_base) + lift).to_array();
            }
            let rn = g.points[base_i];
            for axis in 0..3 {
                rmin[axis] = rmin[axis].min(rn[axis]);
                rmax[axis] = rmax[axis].max(rn[axis]);
            }
        }
        if rmin[0].is_finite() {
            g.root_box = [rmin, rmax];
            if let Some(gb) = g.group_box.as_mut() {
                let avg = (shift_sum / g.strands as f32).to_array();
                for corner in gb.iter_mut() {
                    for axis in 0..3 {
                        corner[axis] += avg[axis];
                    }
                }
            }
        }
        true
    }
}

/// Closest point on triangle `(a, b, c)` to `p` (Ericson §5.1.5), returning
/// `(barycentric [u, v, w], closest_point, squared_distance)`.
fn closest_point_on_tri(p: glam::Vec3, a: glam::Vec3, b: glam::Vec3, c: glam::Vec3) -> ([f32; 3], glam::Vec3, f32) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return ([1.0, 0.0, 0.0], a, (p - a).length_squared());
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return ([0.0, 1.0, 0.0], b, (p - b).length_squared());
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        let q = a + ab * v;
        return ([1.0 - v, v, 0.0], q, (p - q).length_squared());
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return ([0.0, 0.0, 1.0], c, (p - c).length_squared());
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        let q = a + ac * w;
        return ([1.0 - w, 0.0, w], q, (p - q).length_squared());
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let q = b + (c - b) * w;
        return ([0.0, 1.0 - w, w], q, (p - q).length_squared());
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let u = 1.0 - v - w;
    let q = a + ab * v + ac * w;
    ([u, v, w], q, (p - q).length_squared())
}

#[derive(Clone, Copy)]
struct MatchedSurfaceTri {
    base: [glam::Vec3; 3],
    target: [glam::Vec3; 3],
    base_n: glam::Vec3,
    rot: glam::Mat3,
    scale: f32,
}

/// Neutral -> shaped mesh triangle surface deformer for clothing-with-fur
/// grooms. Transports each guide strand from its closest neutral garment
/// triangle (barycentric position + tangent-frame rotation + local triangle
/// scale) onto the shaped garment triangle, ensuring sub-millimetre alignment
/// even when the garment is deformed by `GM_*` garment-surface bones absent
/// from the groom's own bone palette (e.g. novelty belt/tail accessories).
pub struct SurfaceDeform {
    cell: f32,
    tris: Vec<MatchedSurfaceTri>,
    grid: std::collections::HashMap<(i32, i32, i32), Vec<usize>>,
}

impl SurfaceDeform {
    /// Build directly from one or more sub-meshes with 1:1 neutral -> shaped
    /// vertex correspondence `(base_pos_rage, target_pos_rage, indices)`.
    /// Returns `None` if no valid triangles exist or max displacement `< 0.1 mm`.
    pub fn from_matched_meshes(meshes: &[(&[[f32; 3]], &[[f32; 3]], &[u32])]) -> Option<Self> {
        let mut max_d2 = 0.0f32;
        let mut total_tris = 0usize;
        for &(bp, tp, idx) in meshes {
            if bp.len() != tp.len() || idx.len() < 3 {
                continue;
            }
            total_tris += idx.len() / 3;
            for (a, b) in bp.iter().zip(tp.iter()) {
                let d2 = (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
                if d2.is_finite() && d2 > max_d2 {
                    max_d2 = d2;
                }
            }
        }
        if total_tris == 0 || max_d2 < 1e-8 {
            return None;
        }
        let tri_frame = |a: glam::Vec3, b: glam::Vec3, c: glam::Vec3| -> Option<(glam::Mat3, f32)> {
            let e1 = b - a;
            let e2 = c - a;
            let n_raw = e1.cross(e2);
            let n_len = n_raw.length();
            if e1.length_squared() < 1e-12 || n_len < 1e-8 {
                return None;
            }
            let t = e1.normalize();
            let n = n_raw / n_len;
            let bi = n.cross(t);
            Some((glam::Mat3::from_cols(t, bi, n), n_len))
        };
        let cell = 0.025f32;
        let mut tris = Vec::with_capacity(total_tris);
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<usize>> = Default::default();
        for &(bp, tp, idx) in meshes {
            if bp.len() != tp.len() || idx.len() < 3 {
                continue;
            }
            for tri in idx.chunks_exact(3) {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                if i0 >= bp.len() || i1 >= bp.len() || i2 >= bp.len() {
                    continue;
                }
                let base = [
                    glam::Vec3::from_array(bp[i0]),
                    glam::Vec3::from_array(bp[i1]),
                    glam::Vec3::from_array(bp[i2]),
                ];
                let target = [
                    glam::Vec3::from_array(tp[i0]),
                    glam::Vec3::from_array(tp[i1]),
                    glam::Vec3::from_array(tp[i2]),
                ];
                if !base.iter().all(|v| v.is_finite()) || !target.iter().all(|v| v.is_finite()) {
                    continue;
                }
                let fb = tri_frame(base[0], base[1], base[2]);
                let ft = tri_frame(target[0], target[1], target[2]);
                let base_n = fb.map_or(glam::Vec3::ZERO, |(f, _)| f.z_axis);
                let (rot, scale) = match (fb, ft) {
                    (Some((fb, ba)), Some((ft, ta))) => {
                        let r = ft * fb.transpose();
                        let r = if r.determinant() > 0.5 { r } else { glam::Mat3::IDENTITY };
                        let s = if ba > 1e-8 && ta > 1e-8 { (ta / ba).sqrt().clamp(0.25, 4.0) } else { 1.0 };
                        (r, s)
                    }
                    _ => (glam::Mat3::IDENTITY, 1.0),
                };
                let ti = tris.len();
                tris.push(MatchedSurfaceTri { base, target, base_n, rot, scale });
                let lo = base[0].min(base[1]).min(base[2]);
                let hi = base[0].max(base[1]).max(base[2]);
                let (x0, x1) = ((lo.x / cell).floor() as i32, (hi.x / cell).floor() as i32);
                let (y0, y1) = ((lo.y / cell).floor() as i32, (hi.y / cell).floor() as i32);
                let (z0, z1) = ((lo.z / cell).floor() as i32, (hi.z / cell).floor() as i32);
                for cx in x0..=x1 {
                    for cy in y0..=y1 {
                        for cz in z0..=z1 {
                            grid.entry((cx, cy, cz)).or_default().push(ti);
                        }
                    }
                }
            }
        }
        (!tris.is_empty()).then_some(Self { cell, tris, grid })
    }

    /// Build for CLI baked-shape exports (`--rig simple` / `helpers`) by
    /// matching the neutral LOD-0 garment drawable in `packs.rpf` against its
    /// shaped primitives inside the exported model GLB (`<placeholder>/...`).
    pub fn from_drawable_and_glb(
        a: &crate::game::ArchiveInfo,
        entry: &crate::scan::Entry,
        glb_bytes: &[u8],
        placeholder: &str,
    ) -> Option<Self> {
        let r = crate::resource::Resource::load(&a.path, entry).ok()?;
        let bufs = crate::drawable::find_buffers(&r);
        let geoms = crate::drawable::find_geometries(&r, &bufs);
        let models = crate::drawable::find_models(&r, &geoms);
        let lod0_geoms: Vec<usize> = if models.is_empty() {
            (0..geoms.len()).collect()
        } else {
            let min_lod = models.iter().map(|m| m.lod).min().unwrap_or(0);
            let mut gs = Vec::new();
            for m in models.iter().filter(|m| m.lod == min_lod) {
                for &gi in &m.geometries {
                    if gi < geoms.len() && !gs.contains(&gi) {
                        gs.push(gi);
                    }
                }
            }
            if gs.is_empty() { (0..geoms.len()).collect() } else { gs }
        };
        let slice = |i: usize| {
            let b = &bufs[i];
            let end = (b.gfx_off + b.bytes).min(r.gfx.len() as u64) as usize;
            &r.gfx[(b.gfx_off as usize).min(end)..end]
        };
        let mut base_pos: Vec<[f32; 3]> = Vec::new();
        let mut base_uv0: Vec<[f32; 2]> = Vec::new();
        let mut base_idx: Vec<u32> = Vec::new();
        for gi in lod0_geoms {
            let g = &geoms[gi];
            let Some(h) = bufs.get(g.vertex_buffer).and_then(|b| b.mesh_blob.as_ref()) else { continue };
            let m = crate::drawable::decode_mesh(slice(g.vertex_buffer), h, slice(g.index_buffer));
            let Some(uv0) = m.uvs.first().map(|u| &u.1) else { continue };
            if uv0.len() != m.positions.len() || m.indices.len() < 3 {
                continue;
            }
            let off = base_pos.len() as u32;
            base_pos.extend_from_slice(&m.positions);
            base_uv0.extend_from_slice(uv0);
            base_idx.extend(m.indices.iter().map(|&i| i + off));
        }
        if base_pos.is_empty() || base_idx.len() < 3 {
            return None;
        }

        let (doc, bin) = glb_parts(glb_bytes)?;
        let target_lo = placeholder.to_ascii_lowercase();
        let target_stem = target_lo.trim_end_matches("_full");
        let match_all = target_lo.is_empty();
        let mut target_pos: Vec<[f32; 3]> = Vec::new();
        let mut target_uv0: Vec<[f32; 2]> = Vec::new();
        for node in doc["nodes"].as_array()? {
            let Some(mi) = node["mesh"].as_u64() else { continue };
            if !match_all {
                let Some(name) = node["name"].as_str() else { continue };
                let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
                if d != target_lo && d.trim_end_matches("_full") != target_stem {
                    continue;
                }
            }
            for pr in doc["meshes"][mi as usize]["primitives"].as_array().into_iter().flatten() {
                let Some(pos) = glb_floats(&doc, bin, &pr["attributes"]["POSITION"]) else { continue };
                let Some(uv) = glb_floats(&doc, bin, &pr["attributes"]["TEXCOORD_0"]) else { continue };
                let n = (pos.len() / 3).min(uv.len() / 2);
                for i in 0..n {
                    // glTF Y-up -> RAGE Z-up
                    target_pos.push([pos[3 * i], -pos[3 * i + 2], pos[3 * i + 1]]);
                    target_uv0.push([uv[2 * i], uv[2 * i + 1]]);
                }
            }
        }
        if target_pos.is_empty() {
            return None;
        }
        let uv_key = |u: [f32; 2], scale: f32| -> (i32, i32) {
            ((u[0] * scale).round() as i32, (u[1] * scale).round() as i32)
        };
        let mut tmap_fine: std::collections::HashMap<(i32, i32), Vec<usize>> = Default::default();
        let mut tmap_coarse: std::collections::HashMap<(i32, i32), Vec<usize>> = Default::default();
        for (ti, &u) in target_uv0.iter().enumerate() {
            tmap_fine.entry(uv_key(u, 1e4)).or_default().push(ti);
            tmap_coarse.entry(uv_key(u, 1e3)).or_default().push(ti);
        }
        let dist2 = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
        let mut b_to_t: Vec<Option<usize>> = Vec::with_capacity(base_pos.len());
        for (bi, (&bp, &bu)) in base_pos.iter().zip(base_uv0.iter()).enumerate() {
            let _ = bi;
            let cands = tmap_fine.get(&uv_key(bu, 1e4)).or_else(|| tmap_coarse.get(&uv_key(bu, 1e3)));
            let best = cands.and_then(|cs| {
                cs.iter()
                    .copied()
                    .min_by(|&a, &b| dist2(bp, target_pos[a]).total_cmp(&dist2(bp, target_pos[b])))
                    .filter(|&ti| dist2(bp, target_pos[ti]) < 0.12 * 0.12)
            });
            b_to_t.push(best);
        }
        let mut matched_bp = Vec::new();
        let mut matched_tp = Vec::new();
        let mut matched_idx = Vec::new();
        let mut remap: Vec<Option<u32>> = vec![None; base_pos.len()];
        let mut matched_tris = 0usize;
        let total_tris = base_idx.len() / 3;
        for tri in base_idx.chunks_exact(3) {
            let (b0, b1, b2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(Some(t0)), Some(Some(t1)), Some(Some(t2))) =
                (b_to_t.get(b0).copied(), b_to_t.get(b1).copied(), b_to_t.get(b2).copied())
            else {
                continue;
            };
            matched_tris += 1;
            for (bi, ti) in [(b0, t0), (b1, t1), (b2, t2)] {
                let ni = match remap[bi] {
                    Some(ni) => ni,
                    None => {
                        let ni = matched_bp.len() as u32;
                        matched_bp.push(base_pos[bi]);
                        matched_tp.push(target_pos[ti]);
                        remap[bi] = Some(ni);
                        ni
                    }
                };
                matched_idx.push(ni);
            }
        }
        if matched_tris == 0 || matched_tris * 2 < total_tris {
            return None;
        }
        Self::from_matched_meshes(&[(&matched_bp, &matched_tp, &matched_idx)])
    }

    fn nearest_tri(&self, p: glam::Vec3, strand_dir: Option<glam::Vec3>) -> Option<(usize, [f32; 3], glam::Vec3, f32)> {
        let cx = (p.x / self.cell).floor() as i32;
        let cy = (p.y / self.cell).floor() as i32;
        let cz = (p.z / self.cell).floor() as i32;
        let mut best_any: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
        let mut best_fwd: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
        let consider = |ti: usize,
                        best_any: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>,
                        best_fwd: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>| {
            let t = &self.tris[ti];
            let (bary, q, d2) = closest_point_on_tri(p, t.base[0], t.base[1], t.base[2]);
            if best_any.is_none_or(|b| d2 < b.3) {
                *best_any = Some((ti, bary, q, d2));
            }
            if let Some(dir) = strand_dir {
                if t.base_n.length_squared() > 0.5 && t.base_n.dot(dir) >= -0.25 && best_fwd.is_none_or(|b| d2 < b.3) {
                    *best_fwd = Some((ti, bary, q, d2));
                }
            }
        };
        for rad in [1i32, 2] {
            for dx in -rad..=rad {
                for dy in -rad..=rad {
                    for dz in -rad..=rad {
                        if rad > 1 && dx.abs() < rad && dy.abs() < rad && dz.abs() < rad {
                            continue;
                        }
                        if let Some(list) = self.grid.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &ti in list {
                                consider(ti, &mut best_any, &mut best_fwd);
                            }
                        }
                    }
                }
            }
            if best_any.is_some() {
                break;
            }
        }
        if best_any.is_none() {
            for ti in 0..self.tris.len() {
                consider(ti, &mut best_any, &mut best_fwd);
            }
        }
        match (best_fwd, best_any) {
            (Some(f), Some(a)) if f.3 <= 0.005 * 0.005 && f.3.sqrt() <= a.3.sqrt() + 0.002 => Some(f),
            (_, a) => a,
        }
    }

    /// Deform all guide strands of `g` from neutral garment triangles onto
    /// shaped garment triangles. Returns `true` if applied, or `false` if the
    /// groom's roots are too far from the neutral surface (`> 25 mm` median).
    pub fn deform_groom(&self, g: &mut Groom) -> bool {
        let k = g.points_per_strand;
        if k == 0 || g.strands == 0 || g.points.len() < g.strands * k || self.tris.is_empty() {
            return false;
        }
        let mut hits: Vec<(usize, [f32; 3], glam::Vec3, f32)> = Vec::with_capacity(g.strands);
        let mut dists_sq: Vec<f32> = Vec::with_capacity(g.strands);
        for s in 0..g.strands {
            let r = glam::Vec3::from_array(g.points[s * k]);
            let dir = (k > 1)
                .then(|| glam::Vec3::from_array(g.points[s * k + 1]) - r)
                .filter(|v| v.length_squared() > 1e-10)
                .map(|v| v.normalize());
            let Some(h) = self.nearest_tri(r, dir) else {
                return false;
            };
            dists_sq.push(h.3);
            hits.push(h);
        }
        dists_sq.sort_by(|a, b| a.total_cmp(b));
        let med_d2 = dists_sq[dists_sq.len() / 2];
        if med_d2 > 0.025 * 0.025 {
            return false;
        }
        let mut rmin = [f32::INFINITY; 3];
        let mut rmax = [f32::NEG_INFINITY; 3];
        let mut shift_sum = glam::Vec3::ZERO;
        let mut scale_sum = 0.0f32;
        for (s, &(ti, bary, p_base, _)) in hits.iter().enumerate() {
            let tri = &self.tris[ti];
            let p_target = tri.target[0] * bary[0] + tri.target[1] * bary[1] + tri.target[2] * bary[2];
            let base_i = s * k;
            let r_old = glam::Vec3::from_array(g.points[base_i]);
            let r_new = p_target + (tri.rot * (r_old - p_base)) * tri.scale;
            shift_sum += r_new - r_old;
            scale_sum += tri.scale;
            for j in 0..k {
                let q = glam::Vec3::from_array(g.points[base_i + j]);
                let qn = p_target + (tri.rot * (q - p_base)) * tri.scale;
                g.points[base_i + j] = if qn.is_finite() { qn.to_array() } else { q.to_array() };
            }
            if let Some(l) = g.lengths.get_mut(s) {
                *l *= tri.scale;
            }
            if let Some(sim) = g.sim.as_mut() {
                if sim.rest.len() == g.points.len() {
                    for j in 1..k {
                        sim.rest[base_i + j] *= tri.scale;
                    }
                }
            }
            let rn = g.points[base_i];
            for axis in 0..3 {
                rmin[axis] = rmin[axis].min(rn[axis]);
                rmax[axis] = rmax[axis].max(rn[axis]);
            }
        }
        if rmin[0].is_finite() {
            g.root_box = [rmin, rmax];
            if let Some(gb) = g.group_box.as_mut() {
                let n = g.strands.max(1) as f32;
                let avg_shift = shift_sum / n;
                let avg_scale = (scale_sum / n).clamp(0.25, 4.0);
                let old_c = (glam::Vec3::from_array(gb[0]) + glam::Vec3::from_array(gb[1])) * 0.5;
                let half = (glam::Vec3::from_array(gb[1]) - glam::Vec3::from_array(gb[0])) * (0.5 * avg_scale);
                let new_c = old_c + avg_shift;
                *gb = [(new_c - half).to_array(), (new_c + half).to_array()];
            }
        }
        true
    }
}

/// Replace any pieces in `base` whose slot (case-insensitive) appears in
/// `overrides`, then append `overrides`. Keeps non-overridden slots (such as
/// `brows` and `lashes`) intact when overriding `hair` or `beard`.
pub fn merge_slot_overrides(
    mut base: Vec<(String, String, Vec<u64>, f32)>,
    overrides: Vec<(String, String, Vec<u64>, f32)>,
) -> Vec<(String, String, Vec<u64>, f32)> {
    if overrides.is_empty() {
        return base;
    }
    let slots: Vec<String> = overrides.iter().map(|p| p.0.to_ascii_lowercase()).collect();
    base.retain(|p| !slots.iter().any(|s| s == &p.0.to_ascii_lowercase()));
    base.extend(overrides);
    base
}

/// Compute a generic `.abc` centimetre translation offset in `space` from an
/// exported model GLB for `--abc-origin`:
/// - `"model"`: `[0, 0, 0]` (character model space, matching the exported GLB).
/// - `"floor"`: shifts the groom upward so the exported model's lowest vertex
///   sits on the ground plane (`Z = 0` in `Ue`, `Y = 0` in `Maya`).
/// - `"head"`: shifts the groom so the model's `SKEL_Head` / `BM_Head` bone
///   (or head mesh centroid fallback) sits at the origin `(0, 0, 0)`.
pub fn glb_origin_offset_cm(
    model: &[u8],
    origin: &str,
    space: crate::alembic::AbcSpace,
) -> Result<[f32; 3], String> {
    match origin.trim().to_ascii_lowercase().as_str() {
        "" | "model" | "none" => Ok([0.0; 3]),
        "floor" | "ground" | "feet" => {
            let Some((doc, bin)) = glb_parts(model) else {
                return Ok([0.0; 3]);
            };
            let mut min_y = f32::INFINITY;
            for node in doc["nodes"].as_array().into_iter().flatten() {
                let Some(mi) = node["mesh"].as_u64() else { continue };
                for pr in doc["meshes"][mi as usize]["primitives"].as_array().into_iter().flatten() {
                    let Some(pos) = glb_floats(&doc, bin, &pr["attributes"]["POSITION"]) else { continue };
                    for c in pos.chunks_exact(3) {
                        if c[1].is_finite() && c[1] < min_y {
                            min_y = c[1];
                        }
                    }
                }
            }
            if !min_y.is_finite() {
                return Ok([0.0; 3]);
            }
            let shift_yup_cm = [0.0, -min_y * crate::alembic::METRES_TO_CM, 0.0];
            Ok(space.from_yup(shift_yup_cm))
        }
        "head" => {
            // Prefer SKEL_Head (or BM_Head) bind/world translation from the GLB skeleton;
            // fall back to head mesh centroid if the GLB has no skeleton.
            let head_yup_m = glb_joints(model)
                .into_iter()
                .find(|(n, _)| n.eq_ignore_ascii_case("SKEL_Head"))
                .or_else(|| {
                    glb_joints(model)
                        .into_iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case("BM_Head"))
                })
                .map(|(_, ibm)| {
                    let world = glam::Mat4::from_cols_array(&ibm).inverse();
                    world.w_axis.truncate().to_array()
                })
                .or_else(|| {
                    let h = head_from_glb(model)?;
                    if h.pos.is_empty() {
                        return None;
                    }
                    let mut sum = [0.0f64; 3];
                    for p in &h.pos {
                        sum[0] += p[0] as f64;
                        sum[1] += p[1] as f64;
                        sum[2] += p[2] as f64;
                    }
                    let n = h.pos.len() as f64;
                    Some([(sum[0] / n) as f32, (sum[1] / n) as f32, (sum[2] / n) as f32])
                });
            let Some(h) = head_yup_m else {
                return Ok([0.0; 3]);
            };
            let neg_yup_cm = [
                -h[0] * crate::alembic::METRES_TO_CM,
                -h[1] * crate::alembic::METRES_TO_CM,
                -h[2] * crate::alembic::METRES_TO_CM,
            ];
            Ok(space.from_yup(neg_yup_cm))
        }
        other => Err(format!("unknown --abc-origin {other:?} (expected `model`, `floor`, or `head`)")),
    }
}

/// A character's head mesh read back from its model GLB: the vertex
/// positions (glTF space) and every UV set (`TEXCOORD_n`).
pub struct HeadUvs {
    /// The head's node name (the Blender object name after import); empty
    /// when the file has no head-named mesh.
    pub name: String,
    pub pos: Vec<[f32; 3]>,
    pub sets: Vec<Vec<[f32; 2]>>,
}

/// The head mesh of a model GLB: the largest mesh named like a head
/// drawable (`…_head_…` or `head_…`, not its eyes), or in a file with no
/// such name (a head drawable exported on its own) its largest mesh. None
/// when there is none.
pub fn head_from_glb(b: &[u8]) -> Option<HeadUvs> {
    if b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    let bin = b.get(bo + 8..bo + 8 + bl)?;
    // float accessor `i` as rows of `w` values
    let floats = |i: &Value, w: usize| -> Option<Vec<f32>> {
        let a = &doc["accessors"][i.as_u64()? as usize];
        if a["componentType"].as_u64()? != 5126 {
            return None;
        }
        let v = &doc["bufferViews"][a["bufferView"].as_u64()? as usize];
        let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
        let n = a["count"].as_u64()? as usize * w;
        let raw = bin.get(off..off + n * 4)?;
        Some(raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    };
    let is_head = |n: &str| (n.contains("_head_") || n.starts_with("head_")) && !n.contains("eyes");
    let named = doc["nodes"].as_array()?.iter().any(|n| n["mesh"].is_u64() && n["name"].as_str().is_some_and(is_head));
    let mut best: Option<HeadUvs> = None;
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        if named && !is_head(name) {
            continue;
        }
        let Some(prim) = doc["meshes"][mi as usize]["primitives"].get(0) else { continue };
        let at = &prim["attributes"];
        let Some(p) = floats(&at["POSITION"], 3) else { continue };
        let pos: Vec<[f32; 3]> = p.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
        let mut sets = Vec::new();
        while let Some(u) = at.get(format!("TEXCOORD_{}", sets.len())).and_then(|i| floats(i, 2)) {
            sets.push(u.chunks_exact(2).map(|c| [c[0], c[1]]).collect::<Vec<[f32; 2]>>());
        }
        if best.as_ref().is_none_or(|h| pos.len() > h.pos.len()) {
            // a head drawable on its own has generic mesh names: no name to give
            best = Some(HeadUvs { name: if named { name.to_string() } else { String::new() }, pos, sets });
        }
    }
    best
}

/// The hat of a model GLB the exporters wrote, as the viewer builds it for
/// pressing the scalp hair (`groom::Shell`, with the hat's triangles as its
/// lining): the meshes of the drawables `hats` (lower case; nodes are named
/// `<drawable>/<geometry>`), seen from 10 cm under the crown, in the middle
/// of the top 12 cm of the head. None without a hat or a head in the file.
pub fn hat_shell(b: &[u8], hats: &[String]) -> Option<Shell> {
    if hats.is_empty() || b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    let bin = b.get(bo + 8..bo + 8 + bl)?;
    let is_head = |n: &str| n.contains("_head_") || n.starts_with("head_");
    let (mut hat, mut head, mut tris) = (Vec::new(), Vec::new(), Vec::new());
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        let drawable = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
        let is_hat = hats.contains(&drawable);
        if !is_hat && !is_head(&drawable) {
            continue;
        }
        let Some(prim) = doc["meshes"][mi as usize]["primitives"].get(0) else { continue };
        let Some(i) = prim["attributes"]["POSITION"].as_u64() else { continue };
        let a = &doc["accessors"][i as usize];
        if a["componentType"].as_u64() != Some(5126) {
            continue;
        }
        let v = &doc["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let Some(raw) = bin.get(off..off + n * 12) else { continue };
        // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
        let pts: Vec<[f32; 3]> = raw
            .chunks_exact(12)
            .map(|c| {
                let f = |j: usize| f32::from_le_bytes([c[j], c[j + 1], c[j + 2], c[j + 3]]);
                [f(0), -f(8), f(4)]
            })
            .collect();
        if !is_hat {
            head.extend(pts);
            continue;
        }
        // the hat's triangles (u16 or u32 indices)
        if let Some(ia) = prim["indices"].as_u64().map(|i| &doc["accessors"][i as usize]) {
            let iv = &doc["bufferViews"][ia["bufferView"].as_u64().unwrap_or(0) as usize];
            let io = (iv["byteOffset"].as_u64().unwrap_or(0) + ia["byteOffset"].as_u64().unwrap_or(0)) as usize;
            let n = ia["count"].as_u64().unwrap_or(0) as usize;
            let idx: Vec<usize> = match ia["componentType"].as_u64() {
                Some(5125) => bin.get(io..io + n * 4).map(|r| r.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize).collect()),
                Some(5123) => bin.get(io..io + n * 2).map(|r| r.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as usize).collect()),
                _ => None,
            }
            .unwrap_or_default();
            tris.extend(idx.chunks_exact(3).filter_map(|t| Some([*pts.get(t[0])?, *pts.get(t[1])?, *pts.get(t[2])?])));
        }
        hat.extend(pts);
    }
    if hat.is_empty() || head.is_empty() {
        return None;
    }
    let top = head.iter().map(|p| p[2]).fold(f32::MIN, f32::max);
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in head.iter().filter(|p| p[2] > top - 0.12) {
        for a in 0..2 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    Some(Shell::new([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, top - 0.10], &hat, &head).with_lining(tris).with_crown(&hat))
}

/// A GLB's JSON and binary chunk.
fn glb_parts(b: &[u8]) -> Option<(Value, &[u8])> {
    if b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    Some((doc, b.get(bo + 8..bo + 8 + bl)?))
}

/// Float accessor `i` of a GLB as its values in order.
fn glb_floats(doc: &Value, bin: &[u8], i: &Value) -> Option<Vec<f32>> {
    let a = &doc["accessors"][i.as_u64()? as usize];
    if a["componentType"].as_u64()? != 5126 {
        return None;
    }
    let w = match a["type"].as_str()? {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        _ => return None,
    };
    let v = &doc["bufferViews"][a["bufferView"].as_u64()? as usize];
    let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
    let n = a["count"].as_u64()? as usize * w;
    let raw = bin.get(off..off + n * 4)?;
    Some(raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// The joints of a model GLB the exporters wrote: per joint of its first
/// skin, its node name and inverse bind matrix (glTF space, column-major).
pub fn glb_joints(b: &[u8]) -> Vec<(String, [f32; 16])> {
    let Some((doc, bin)) = glb_parts(b) else { return Vec::new() };
    let skin = &doc["skins"][0];
    let Some(joints) = skin["joints"].as_array() else { return Vec::new() };
    let ibm = glb_floats(&doc, bin, &skin["inverseBindMatrices"]).unwrap_or_default();
    joints
        .iter()
        .enumerate()
        .filter_map(|(i, j)| {
            let name = doc["nodes"][j.as_u64()? as usize]["name"].as_str()?.to_string();
            let m: [f32; 16] = ibm.get(i * 16..i * 16 + 16).and_then(|s| s.try_into().ok()).unwrap_or([1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
            Some((name, m))
        })
        .collect()
}

/// Skinning matrix (`world_posed * inverseBindMatrix`, column-major glTF Y-up)
/// for every joint of a model GLB's first skin. For body-shaped or posed models,
/// bones whose node hierarchy moves or scales them away from neutral bind pose
/// (such as `BM_Head` under a character's game body-shape preset) carry their
/// exact bind-to-posed transform here.
pub fn glb_joint_skins(b: &[u8]) -> std::collections::HashMap<String, [f32; 16]> {
    use glam::{Mat4, Quat, Vec3};
    let Some((doc, bin)) = glb_parts(b) else { return Default::default() };
    let Some(nodes) = doc["nodes"].as_array() else { return Default::default() };
    let skin = &doc["skins"][0];
    let Some(joints) = skin["joints"].as_array() else { return Default::default() };
    let ibm = glb_floats(&doc, bin, &skin["inverseBindMatrices"]).unwrap_or_default();

    let n = nodes.len();
    let mut parent = vec![None::<usize>; n];
    for (pi, node) in nodes.iter().enumerate() {
        for c in node["children"].as_array().into_iter().flatten() {
            if let Some(ci) = c.as_u64().map(|x| x as usize).filter(|&ci| ci < n) {
                parent[ci] = Some(pi);
            }
        }
    }
    let locals: Vec<Mat4> = nodes
        .iter()
        .map(|node| {
            if let Some(arr) = node["matrix"].as_array().filter(|a| a.len() == 16) {
                let mut m = [0.0f32; 16];
                for (dst, v) in m.iter_mut().zip(arr) {
                    *dst = v.as_f64().unwrap_or(0.0) as f32;
                }
                return Mat4::from_cols_array(&m);
            }
            let t = node["translation"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32))
                .unwrap_or(Vec3::ZERO);
            let r = node["rotation"]
                .as_array()
                .filter(|a| a.len() == 4)
                .map(|a| Quat::from_xyzw(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32, a[3].as_f64().unwrap_or(1.0) as f32).normalize())
                .unwrap_or(Quat::IDENTITY);
            let s = node["scale"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32))
                .unwrap_or(Vec3::ONE);
            Mat4::from_scale_rotation_translation(s, r, t)
        })
        .collect();

    let mut worlds: Vec<Option<Mat4>> = vec![None; n];
    let mut visiting = vec![false; n];
    fn world_of(i: usize, parent: &[Option<usize>], locals: &[Mat4], worlds: &mut [Option<Mat4>], visiting: &mut [bool]) -> Mat4 {
        if let Some(w) = worlds[i] {
            return w;
        }
        if visiting[i] {
            return locals[i];
        }
        visiting[i] = true;
        let w = match parent[i] {
            Some(p) => world_of(p, parent, locals, worlds, visiting) * locals[i],
            None => locals[i],
        };
        visiting[i] = false;
        worlds[i] = Some(w);
        w
    }

    let mut out = std::collections::HashMap::with_capacity(joints.len());
    for (i, j) in joints.iter().enumerate() {
        let Some(ni) = j.as_u64().map(|x| x as usize).filter(|&ni| ni < n) else { continue };
        let Some(name) = nodes[ni]["name"].as_str() else { continue };
        let ibm_m = ibm
            .get(i * 16..i * 16 + 16)
            .and_then(|s| <[f32; 16]>::try_from(s).ok())
            .map(|a| Mat4::from_cols_array(&a))
            .unwrap_or(Mat4::IDENTITY);
        let skin_m = world_of(ni, &parent, &locals, &mut worlds, &mut visiting) * ibm_m;
        if skin_m.is_finite() {
            out.insert(name.to_string(), skin_m.to_cols_array());
        }
    }
    out
}

/// Select the attachment bone skinning matrix (column-major glTF Y-up) for a
/// strand piece given its `slot`, groom `bones`, and the model's joint skin
/// matrices (`glb_joint_skins`). Applies `BM_Head` (or a `*_head` bone) for
/// head/facial hair, or the sole bone of a single-bone groom; skips multi-bone
/// full-body/limb grooms (e.g. `body hair`, `leghairfull`) that cannot be
/// represented by one rigid bone transform. Returns `None` when no matching
/// bone is posed away from its neutral bind pose (within `1e-4`).
pub fn piece_skin_transform(
    slot: &str,
    bones: &[String],
    skins: &std::collections::HashMap<String, [f32; 16]>,
) -> Option<[f32; 16]> {
    let slot_lc = slot.to_ascii_lowercase();
    let is_head_slot = matches!(slot_lc.as_str(), "hair" | "brows" | "lashes" | "beard");
    let single_head_bone = bones.len() == 1 && bones[0].to_ascii_lowercase().ends_with("_head");
    let chosen = if (is_head_slot || single_head_bone) && skins.contains_key("BM_Head") {
        Some("BM_Head")
    } else if is_head_slot || single_head_bone {
        bones
            .iter()
            .find(|b| b.to_ascii_lowercase().ends_with("_head") && skins.contains_key(b.as_str()))
            .map(String::as_str)
    } else if bones.len() == 1 {
        bones.first().filter(|b| skins.contains_key(b.as_str())).map(String::as_str)
    } else {
        None
    }?;
    let m = *skins.get(chosen)?;
    let mat = glam::Mat4::from_cols_array(&m);
    (mat.is_finite() && !mat.abs_diff_eq(glam::Mat4::IDENTITY, 1e-4)).then_some(m)
}

/// Convert glTF Y-up joint skinning matrices (keyed by joint name, e.g. from
/// [`glb_joint_skins`]) to RAGE Z-up `Mat4` keyed by `meta7a::joaat(name)`.
/// Duplicate-renamed garment bones (`Name.2`) also register their base name if
/// absent so groom A4/A5 hashes still resolve.
pub fn skin_mats_yup_to_hash_rage(
    skins_yup: &std::collections::HashMap<String, [f32; 16]>,
) -> std::collections::HashMap<u32, glam::Mat4> {
    let c = crate::hairsim::rage_to_yup_mat();
    let ct = c.transpose();
    let mut out = std::collections::HashMap::with_capacity(skins_yup.len());
    for (name, arr) in skins_yup {
        let m_yup = glam::Mat4::from_cols_array(arr);
        if !m_yup.is_finite() || m_yup.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5) {
            continue;
        }
        let m_rage = ct * m_yup * c;
        if !m_rage.is_finite() {
            continue;
        }
        out.insert(crate::meta7a::joaat(name), m_rage);
        if let Some((base, _)) = name.split_once('.') {
            out.entry(crate::meta7a::joaat(base)).or_insert(m_rage);
        }
    }
    out
}

/// Blended 4x4 RAGE-space skinning matrix for guide strand `s` using all 8
/// A4/A5 influences in `g.skin_bones` / `g.skin_weights`, falling back to a
/// single-bone groom's sole bone when A4/A5 is absent or unmapped.
fn guide_skin_mat_rage(
    g: &Groom,
    s: usize,
    skin_by_hash_rage: &std::collections::HashMap<u32, glam::Mat4>,
) -> Option<glam::Mat4> {
    if let (Some(bi), Some(bw)) = (g.skin_bones.get(s), g.skin_weights.get(s)) {
        let mut cols = [glam::Vec4::ZERO; 4];
        let mut wsum = 0.0f32;
        let mut any_non_id = false;
        for k in 0..8 {
            let w = bw[k] as f32;
            if w <= 0.0 {
                continue;
            }
            let Some(&bh) = g.bones.get(bi[k] as usize) else { continue };
            let m = match skin_by_hash_rage.get(&bh) {
                Some(&m) => {
                    any_non_id = true;
                    m
                }
                None => glam::Mat4::IDENTITY,
            };
            cols[0] += m.x_axis * w;
            cols[1] += m.y_axis * w;
            cols[2] += m.z_axis * w;
            cols[3] += m.w_axis * w;
            wsum += w;
        }
        if any_non_id && wsum > 0.0 {
            let inv = 1.0 / wsum;
            let m = glam::Mat4::from_cols(cols[0] * inv, cols[1] * inv, cols[2] * inv, cols[3] * inv);
            return (m.is_finite() && !m.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5)).then_some(m);
        }
        if wsum > 0.0 {
            return None;
        }
    }
    if g.bones.len() == 1 {
        let m = *skin_by_hash_rage.get(&g.bones[0])?;
        return (m.is_finite() && !m.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5)).then_some(m);
    }
    None
}

/// Deform a groom's guide strands in RAGE Z-up space by per-bone skinning
/// matrices (`skin_by_hash_rage`, keyed by `meta7a::joaat(bone_name)`), using
/// each guide's A4/A5 weights (all 8 influences) with single-bone fallback.
/// Updates `g.points`, `g.lengths`, `g.sim.rest` (so settling preserves scaled
/// lengths), `g.root_box`, and `g.group_box`. Returns `true` if any guide moved.
pub fn deform_groom_by_skin(
    g: &mut Groom,
    skin_by_hash_rage: &std::collections::HashMap<u32, glam::Mat4>,
) -> bool {
    let k = g.points_per_strand;
    if skin_by_hash_rage.is_empty()
        || k == 0
        || g.strands == 0
        || g.points.len() < g.strands * k
        || skin_by_hash_rage.values().all(|m| m.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5))
    {
        return false;
    }
    let mut any_moved = false;
    let mut rmin = [f32::INFINITY; 3];
    let mut rmax = [f32::NEG_INFINITY; 3];
    let mut shift_sum = glam::Vec3::ZERO;
    let mut scale_sum = 0.0f32;
    for s in 0..g.strands {
        let base = s * k;
        if let Some(m) = guide_skin_mat_rage(g, s, skin_by_hash_rage) {
            let old_pts: Vec<glam::Vec3> = (0..k).map(|j| glam::Vec3::from_array(g.points[base + j])).collect();
            let mut old_len = 0.0f32;
            let mut new_len = 0.0f32;
            let mut new_pts: Vec<glam::Vec3> = Vec::with_capacity(k);
            for (j, &op) in old_pts.iter().enumerate() {
                let np = m.transform_point3(op);
                let np = if np.is_finite() { np } else { op };
                if j > 0 {
                    old_len += (op - old_pts[j - 1]).length();
                    new_len += (np - new_pts[j - 1]).length();
                }
                new_pts.push(np);
                g.points[base + j] = np.to_array();
            }
            let ratio = if old_len > 1e-6 && new_len > 1e-6 { (new_len / old_len).clamp(0.1, 10.0) } else { 1.0 };
            if let Some(l) = g.lengths.get_mut(s) {
                *l *= ratio;
            }
            if let Some(sim) = g.sim.as_mut() {
                if sim.rest.len() == g.points.len() {
                    for j in 1..k {
                        let oseg = (old_pts[j] - old_pts[j - 1]).length();
                        let nseg = (new_pts[j] - new_pts[j - 1]).length();
                        let sr = if oseg > 1e-6 && nseg > 1e-6 { (nseg / oseg).clamp(0.1, 10.0) } else { ratio };
                        sim.rest[base + j] *= sr;
                    }
                }
            }
            shift_sum += new_pts[0] - old_pts[0];
            scale_sum += ratio;
            any_moved = true;
        } else {
            scale_sum += 1.0;
        }
        let rn = g.points[base];
        for axis in 0..3 {
            rmin[axis] = rmin[axis].min(rn[axis]);
            rmax[axis] = rmax[axis].max(rn[axis]);
        }
    }
    if any_moved && rmin[0].is_finite() {
        g.root_box = [rmin, rmax];
        if let Some(gb) = g.group_box.as_mut() {
            let n = g.strands.max(1) as f32;
            let avg_shift = shift_sum / n;
            let avg_scale = (scale_sum / n).clamp(0.1, 10.0);
            let old_c = (glam::Vec3::from_array(gb[0]) + glam::Vec3::from_array(gb[1])) * 0.5;
            let half = (glam::Vec3::from_array(gb[1]) - glam::Vec3::from_array(gb[0])) * (0.5 * avg_scale);
            let new_c = old_c + avg_shift;
            *gb = [(new_c - half).to_array(), (new_c + half).to_array()];
        }
    }
    any_moved
}

/// Rigidly/affinely deform every guide strand of `g` by one RAGE Z-up `Mat4`
/// (fallback when a garment was moved by `transform_part(head_shape)` rather
/// than skinned bones).
pub fn deform_groom_by_mat4(g: &mut Groom, mat_rage: glam::Mat4) -> bool {
    let k = g.points_per_strand;
    if k == 0 || g.strands == 0 || g.points.len() < g.strands * k || !mat_rage.is_finite() || mat_rage.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5) {
        return false;
    }
    let mut rmin = [f32::INFINITY; 3];
    let mut rmax = [f32::NEG_INFINITY; 3];
    for s in 0..g.strands {
        let base = s * k;
        let old_pts: Vec<glam::Vec3> = (0..k).map(|j| glam::Vec3::from_array(g.points[base + j])).collect();
        let mut old_len = 0.0f32;
        let mut new_len = 0.0f32;
        let mut new_pts: Vec<glam::Vec3> = Vec::with_capacity(k);
        for (j, &op) in old_pts.iter().enumerate() {
            let np = mat_rage.transform_point3(op);
            let np = if np.is_finite() { np } else { op };
            if j > 0 {
                old_len += (op - old_pts[j - 1]).length();
                new_len += (np - new_pts[j - 1]).length();
            }
            new_pts.push(np);
            g.points[base + j] = np.to_array();
        }
        let ratio = if old_len > 1e-6 && new_len > 1e-6 { (new_len / old_len).clamp(0.1, 10.0) } else { 1.0 };
        if let Some(l) = g.lengths.get_mut(s) {
            *l *= ratio;
        }
        if let Some(sim) = g.sim.as_mut() {
            if sim.rest.len() == g.points.len() {
                for j in 1..k {
                    sim.rest[base + j] *= ratio;
                }
            }
        }
        let rn = g.points[base];
        for axis in 0..3 {
            rmin[axis] = rmin[axis].min(rn[axis]);
            rmax[axis] = rmax[axis].max(rn[axis]);
        }
    }
    if rmin[0].is_finite() {
        g.root_box = [rmin, rmax];
        if let Some(gb) = g.group_box.as_mut() {
            let mut gmin = glam::Vec3::splat(f32::INFINITY);
            let mut gmax = glam::Vec3::splat(f32::NEG_INFINITY);
            for cx in [gb[0][0], gb[1][0]] {
                for cy in [gb[0][1], gb[1][1]] {
                    for cz in [gb[0][2], gb[1][2]] {
                        let q = mat_rage.transform_point3(glam::Vec3::new(cx, cy, cz));
                        gmin = gmin.min(q);
                        gmax = gmax.max(q);
                    }
                }
            }
            if gmin.is_finite() && gmax.is_finite() {
                *gb = [gmin.to_array(), gmax.to_array()];
            }
        }
    }
    true
}

/// Fallback deformer for unskinned `Wrap`-deformed garments: shifts each guide
/// strand by the inverse-distance-weighted displacement `(shaped - neutral)` of
/// its nearest neutral garment vertices in RAGE Z-up metres.
pub fn deform_groom_by_vertex_deltas(g: &mut Groom, deltas_rage: &[([f32; 3], [f32; 3])]) -> bool {
    let k = g.points_per_strand;
    if k == 0 || g.strands == 0 || g.points.len() < g.strands * k || deltas_rage.is_empty() {
        return false;
    }
    if deltas_rage.iter().all(|(_, d)| d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < 1e-10) {
        return false;
    }
    const CELL: f32 = 0.04;
    const SOFT2: f32 = 0.02 * 0.02;
    let key = |p: [f32; 3]| ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32, (p[2] / CELL).floor() as i32);
    let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<usize>> = Default::default();
    for (i, (p, _)) in deltas_rage.iter().enumerate() {
        grid.entry(key(*p)).or_default().push(i);
    }
    let mut rmin = [f32::INFINITY; 3];
    let mut rmax = [f32::NEG_INFINITY; 3];
    let mut shift_sum = glam::Vec3::ZERO;
    for s in 0..g.strands {
        let base = s * k;
        let r = g.points[base];
        let ck = key(r);
        let mut cands: Vec<(f32, usize)> = Vec::new();
        for rad in [1i32, 3, 6] {
            cands.clear();
            for dx in -rad..=rad {
                for dy in -rad..=rad {
                    for dz in -rad..=rad {
                        if let Some(list) = grid.get(&(ck.0 + dx, ck.1 + dy, ck.2 + dz)) {
                            for &i in list {
                                let p = deltas_rage[i].0;
                                let d2 = (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                                cands.push((d2, i));
                            }
                        }
                    }
                }
            }
            if cands.len() >= 8 {
                break;
            }
        }
        if cands.is_empty() {
            for (i, (p, _)) in deltas_rage.iter().enumerate() {
                let d2 = (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                cands.push((d2, i));
            }
        }
        cands.sort_by(|a, b| a.0.total_cmp(&b.0));
        cands.truncate(8);
        let (mut off, mut wsum) = ([0.0f32; 3], 0.0f32);
        for (d2, i) in cands {
            let w = 1.0 / (d2 + SOFT2);
            let d = deltas_rage[i].1;
            for c in 0..3 {
                off[c] += d[c] * w;
            }
            wsum += w;
        }
        if wsum > 0.0 {
            let off = off.map(|x| x / wsum);
            shift_sum += glam::Vec3::from_array(off);
            for j in 0..k {
                for c in 0..3 {
                    g.points[base + j][c] += off[c];
                }
            }
        }
        let rn = g.points[base];
        for axis in 0..3 {
            rmin[axis] = rmin[axis].min(rn[axis]);
            rmax[axis] = rmax[axis].max(rn[axis]);
        }
    }
    if rmin[0].is_finite() {
        g.root_box = [rmin, rmax];
        if let Some(gb) = g.group_box.as_mut() {
            let avg = (shift_sum / g.strands.max(1) as f32).to_array();
            for corner in gb.iter_mut() {
                for axis in 0..3 {
                    corner[axis] += avg[axis];
                }
            }
        }
    }
    true
}

fn deform_coat_prim_by_skin(
    sp: &mut StrandPrim,
    g: &Groom,
    coat: &Coat,
    skin_by_hash_rage: &std::collections::HashMap<u32, glam::Mat4>,
) {
    let kk = sp.k;
    if kk == 0 || skin_by_hash_rage.is_empty() || sp.positions.len() != coat.guides.len() * kk {
        return;
    }
    let guide_mats: Vec<glam::Mat4> = (0..g.strands)
        .map(|s| guide_skin_mat_rage(g, s, skin_by_hash_rage).unwrap_or(glam::Mat4::IDENTITY))
        .collect();
    for (s, &(gd, wt)) in coat.guides.iter().enumerate() {
        let m0 = guide_mats.get(gd[0] as usize).copied().unwrap_or(glam::Mat4::IDENTITY);
        let m1 = guide_mats.get(gd[1] as usize).copied().unwrap_or(glam::Mat4::IDENTITY);
        let m2 = guide_mats.get(gd[2] as usize).copied().unwrap_or(glam::Mat4::IDENTITY);
        let m = glam::Mat4::from_cols(
            m0.x_axis * wt[0] + m1.x_axis * wt[1] + m2.x_axis * wt[2],
            m0.y_axis * wt[0] + m1.y_axis * wt[1] + m2.y_axis * wt[2],
            m0.z_axis * wt[0] + m1.z_axis * wt[1] + m2.z_axis * wt[2],
            m0.w_axis * wt[0] + m1.w_axis * wt[1] + m2.w_axis * wt[2],
        );
        if !m.is_finite() || m.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5) {
            continue;
        }
        let base = s * kk;
        for j in 0..kk {
            let p = m.transform_point3(glam::Vec3::from_array(sp.positions[base + j]));
            if p.is_finite() {
                sp.positions[base + j] = p.to_array();
            }
        }
    }
}

fn deform_guide_prim_by_skin(
    sp: &mut StrandPrim,
    g: &Groom,
    skin_by_hash_rage: &std::collections::HashMap<u32, glam::Mat4>,
) {
    let kk = sp.k;
    if kk == 0 || skin_by_hash_rage.is_empty() || sp.positions.len() != g.strands * kk {
        return;
    }
    for s in 0..g.strands {
        let Some(m) = guide_skin_mat_rage(g, s, skin_by_hash_rage) else { continue };
        let base = s * kk;
        for j in 0..kk {
            let p = m.transform_point3(glam::Vec3::from_array(sp.positions[base + j]));
            if p.is_finite() {
                sp.positions[base + j] = p.to_array();
            }
        }
    }
}

/// One bone-attached body/garment/animal collision piece (`fragphys::body_pieces`)
/// ready to be placed in any animated skeleton pose in RAGE model space (Z-up).
#[derive(Debug, Clone)]
pub struct BoneBoundPiece {
    /// Index into the character/animal skeleton's `joints` array.
    pub joint: usize,
    /// Bind-pose transform of this piece in RAGE model space (`bind_bone * local`).
    /// For any live skinning matrix `skin_rage[joint]` (bind -> posed in RAGE Z-up),
    /// the live world transform is `skin_rage[joint] * bind_world`.
    pub bind_world: [f32; 16],
    /// `3` = cuboid (`bbox`), other = tapered capsule (`length`, `r_pos`, `r_neg`).
    pub kind: u8,
    pub length: f32,
    pub r_pos: f32,
    pub r_neg: f32,
    pub bbox: [[f32; 3]; 2],
}

impl BoneBoundPiece {
    /// Evaluate this piece under `skin_rage` (bind -> posed in RAGE Z-up).
    pub fn evaluate(&self, skin_rage: glam::Mat4) -> (Option<Taper>, Option<Cuboid>) {
        use glam::{Mat4, Vec3};
        let m = skin_rage * Mat4::from_cols_array(&self.bind_world);
        if self.kind == 3 {
            let [lo, hi] = self.bbox.map(Vec3::from);
            let axes = [m.x_axis, m.y_axis, m.z_axis].map(|v| v.truncate());
            let half: [f32; 3] = std::array::from_fn(|i| (hi[i] - lo[i]) / 2.0 * axes[i].length());
            (None, Some(Cuboid { centre: m.transform_point3((lo + hi) / 2.0).into(), axes: axes.map(|v| v.normalize_or_zero().into()), half }))
        } else {
            let h = self.length / 2.0;
            (Some(Taper { a: m.transform_point3(Vec3::new(0.0, h, 0.0)).into(), b: m.transform_point3(Vec3::new(0.0, -h, 0.0)).into(), ra: self.r_pos, rb: self.r_neg }), None)
        }
    }
}

/// Bone-attached round pieces and boxes of the fragment bound `name` (human
/// `defaultfemale_fr1_000_bounds`, garment `char_bipedbounds_*`, or animal root
/// fragment `crm_*` / `crb_*` — 262/302 retail animals carry `fragphys` pieces).
pub fn body_bound_pieces(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], name: &str, joints: &[(String, [f32; 16])]) -> Vec<BoneBoundPiece> {
    use glam::Mat4;
    let Some(e) = entries.iter().find(|e| e.rtype.as_deref() == Some("ft") && e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))) else {
        return Vec::new();
    };
    let Ok(r) = crate::resource::Resource::load(&a.path, e) else { return Vec::new() };
    let c = Mat4::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    let bone: std::collections::HashMap<u32, (usize, Mat4)> = joints
        .iter()
        .enumerate()
        .map(|(i, (n, ibm))| (crate::meta7a::joaat(n), (i, c.transpose() * Mat4::from_cols_array(ibm).inverse() * c)))
        .collect();
    let mut out = Vec::new();
    for p in crate::fragphys::body_pieces(&r) {
        let Some(&(joint, b)) = bone.get(&p.bone_hash) else { continue };
        let m = b * Mat4::from_cols_array(&p.local);
        out.push(BoneBoundPiece {
            joint,
            bind_world: m.to_cols_array(),
            kind: p.kind,
            length: p.length,
            r_pos: p.r_pos,
            r_neg: p.r_neg,
            bbox: p.bbox,
        });
    }
    out
}

/// The round pieces and boxes of the body bound `name` (`fragphys::body_pieces`)
/// placed on the bind pose of `joints` (`glb_joints`: names and inverse
/// bind matrices in glTF space), in RAGE model space (Z-up): the game frame
/// of a joint is C^T W C, C the turn from Z-up to Y-up. Empty when there is
/// no such bound.
pub fn body_bound(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], name: &str, joints: &[(String, [f32; 16])]) -> (Vec<Taper>, Vec<Cuboid>) {
    let (mut tapers, mut boxes) = (Vec::new(), Vec::new());
    for p in body_bound_pieces(a, entries, name, joints) {
        let (t, b) = p.evaluate(glam::Mat4::IDENTITY);
        if let Some(t) = t { tapers.push(t); }
        if let Some(b) = b { boxes.push(b); }
    }
    (tapers, boxes)
}

/// The colliders a character's strand hair settles against, as the viewer
/// builds them from a model GLB the exporters wrote (nodes named
/// `<drawable>/<geometry>`): the round pieces and boxes of the body bound
/// of its rig (`defaultfemale_fr1_000_bounds` for `_fr1_` parts,
/// `defaultmale_mr1_000_bounds` for `_mr1_`) and of each worn drawable's
/// own bound (`char_bipedbounds_<sex>_<drawable>`); without a body bound,
/// the vertices of its meshes other than hair, eyes, teeth and the hats
/// `hats` (lower case). Returns the colliders and a note of what they are.
pub fn character_colliders(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], model: &[u8], hats: &[String]) -> Option<(Colliders, String)> {
    let (doc, bin) = glb_parts(model)?;
    let mut drawables: Vec<String> = Vec::new();
    for n in doc["nodes"].as_array()?.iter().filter(|n| n["mesh"].is_u64()).filter_map(|n| n["name"].as_str()) {
        let d = n.split('/').next().unwrap_or(n).to_ascii_lowercase();
        if !drawables.contains(&d) {
            drawables.push(d);
        }
    }
    let rig = |k: &str| drawables.iter().any(|n| n.contains(k));
    let bound = if rig("_fr1_") { Some(("defaultfemale_fr1_000_bounds", "female")) } else if rig("_mr1_") { Some(("defaultmale_mr1_000_bounds", "male")) } else { None };
    let joints = glb_joints(model);
    let (mut shapes, mut boxes) = bound.map(|(b, _)| body_bound(a, entries, b, &joints)).unwrap_or_default();
    let mut bound_label: String = bound.map(|b| b.0.to_string()).unwrap_or_default();
    let mut worn = 0;
    if let (Some((_, sex)), false) = (bound, shapes.is_empty()) {
        for n in &drawables {
            let (t, bx) = body_bound(a, entries, &format!("char_bipedbounds_{sex}_{n}"), &joints);
            worn += usize::from(!t.is_empty() || !bx.is_empty());
            shapes.extend(t);
            boxes.extend(bx);
        }
    }
    // Animals (`crm_*`, `crb_*`, `crr_*`, `crf_*`, `cra_*`): load the animal
    // root fragment's `fragphys` capsule & box colliders (262/302 retail animals).
    if bound.is_none() && shapes.is_empty() {
        if let Some(root) = animal_root_from_drawables(&drawables, entries) {
            let (t, bx) = body_bound(a, entries, &root, &joints);
            if !t.is_empty() || !bx.is_empty() {
                shapes = t;
                boxes = bx;
                bound_label = root;
            }
        }
    }
    if !shapes.is_empty() || !boxes.is_empty() {
        let note = if bound.is_some() {
            format!("{} round pieces and {} boxes of the body bound {} and of {worn} garment bounds", shapes.len(), boxes.len(), bound_label)
        } else {
            format!("{} round pieces and {} boxes of the animal fragment bound {}", shapes.len(), boxes.len(), bound_label)
        };
        // Match the GUI preview 1:1: rely on XPBD `Groom::settle_in` against
        // capsule/box body & garment bounds rather than unconstrained per-point
        // `Surface::clear` (whose inward-facing normals on thin necklaces,
        // straps, glasses, and piercings yank nearby hair strands sideways).
        return Some((Colliders::shapes(shapes).with_boxes(boxes), note));
    }
    let hairy = ["hair", "brows", "beard", "lashes", "body hair", "eyes", "eyecaps", "teeth", "teeth accessory"];
    let mut pts: Vec<[f32; 3]> = Vec::new();
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
        if hats.contains(&d) || hairy.contains(&crate::pedlook::slot_of(&d).as_str()) {
            continue;
        }
        let Some(p) = doc["meshes"][mi as usize]["primitives"].get(0).and_then(|p| glb_floats(&doc, bin, &p["attributes"]["POSITION"])) else { continue };
        // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
        pts.extend(p.chunks_exact(3).map(|c| [c[0], -c[2], c[1]]));
    }
    (!pts.is_empty()).then(|| (Colliders::new(&pts), format!("the vertices of the model's {} meshes other than hair, eyes, teeth and hats (no body bound)", drawables.len())))
}

/// Find the animal root fragment (`.ft`) name whose drawables appear in `drawables`
/// (e.g. `crm_bear_blackamerican_m_00_body_00` -> `crm_bear_blackamerican_m_00`).
fn animal_root_from_drawables(drawables: &[String], entries: &[crate::scan::Entry]) -> Option<String> {
    if !drawables.iter().any(|d| crate::outfit::is_animal(d)) {
        return None;
    }
    // Prefer the longest matching animal `.ft` name so sub-variants don't collide.
    entries
        .iter()
        .filter(|e| e.rtype.as_deref() == Some("ft"))
        .filter_map(|e| e.name.as_deref())
        .filter(|n| crate::outfit::is_animal(n))
        .filter(|n| {
            let nl = n.to_ascii_lowercase();
            let pfx = format!("{nl}_");
            drawables.iter().any(|d| *d == nl || d.starts_with(&pfx))
        })
        .max_by_key(|n| n.len())
        .map(|n| n.to_ascii_lowercase())
}

/// Which of the head's UV sets a groom's root UVs belong to: at every guide
/// root, the UV of the nearest head vertex in each set against the root's
/// stored UV; the set with the smallest median distance wins when that is
/// under 0.05 (UV units) and under half the next set's. Returns (set,
/// median distance). On the player
/// heads checked, scalp hair matched set 3 and brows, lashes and beards set
/// 2, to within 0.01; which set a groom uses is not found in the groom
/// itself, hence the match.
pub fn root_uv_set(g: &Groom, head: &HeadUvs) -> Option<(usize, f32)> {
    let k = g.points_per_strand.max(1);
    if g.root_uv.len() != g.strands || head.pos.is_empty() || head.sets.is_empty() {
        return None;
    }
    // the nearest head vertex to each guide root (glTF space, as the head)
    let near: Vec<usize> = (0..g.strands)
        .map(|s| {
            let r = g.points[s * k];
            let q = [r[0], r[2], -r[1]];
            let d = |p: &[f32; 3]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
            (0..head.pos.len()).min_by(|&a, &b| d(&head.pos[a]).total_cmp(&d(&head.pos[b]))).unwrap_or(0)
        })
        .collect();
    let mut med: Vec<(usize, f32)> = head
        .sets
        .iter()
        .enumerate()
        .map(|(si, set)| {
            let mut e: Vec<f32> = near.iter().zip(&g.root_uv).map(|(&v, uv)| ((set[v][0] - uv[0]).powi(2) + (set[v][1] - uv[1]).powi(2)).sqrt()).collect();
            e.sort_by(f32::total_cmp);
            (si, e[e.len() / 2])
        })
        .collect();
    med.sort_by(|a, b| a.1.total_cmp(&b.1));
    let next = med.get(1).map_or(f32::MAX, |m| m.1);
    med.first().copied().filter(|b| b.1 < 0.05 && b.1 < next * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_uvs_find_their_head_uv_set() {
        // a head of three vertices whose UV set 1 is the groom's root UV
        let head = HeadUvs { name: "h".into(), pos: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], sets: vec![vec![[0.9, 0.9], [0.1, 0.5], [0.5, 0.1]], vec![[0.2, 0.3], [0.4, 0.3], [0.2, 0.6]]] };
        // guide roots in RAGE space: glTF (x, y, z) is RAGE (x, -z, y)
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 0.0, 1.0], [0.0, 0.0, 1.1]];
        let g = Groom { tint_weight: 1.0, strands: 3, points_per_strand: 2, points: pts, w: vec![0.0; 6], roots: vec![[0, 1, 2]], lengths: vec![], root_uv: vec![[0.2, 0.3], [0.4, 0.3], [0.2, 0.6]], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: None };
        assert_eq!(root_uv_set(&g, &head), Some((1, 0.0)));
        // no set close enough
        let far = Groom { root_uv: vec![[0.7, 0.7]; 3], ..g.clone() };
        assert_eq!(root_uv_set(&far, &head), None);
    }

    #[test]
    fn resampled_strand_keeps_its_ends_and_spacing() {
        let pts = [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 3.0], [0.0, 0.0, 3.0]];
        let r = resample(&pts, 4);
        assert_eq!(r.len(), 4);
        assert!((r[1][2] - 1.0).abs() < 1e-6 && (r[2][2] - 2.0).abs() < 1e-6 && (r[3][2] - 3.0).abs() < 1e-6, "{r:?}");
        assert_eq!(resample(&pts, 0), pts.to_vec());
    }

    #[test]
    fn piece_writes_grown_strands_with_their_attributes() {
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 1.0, 0.0], [0.0, 1.0, 0.1]];
        let g = Groom { tint_weight: 1.0, strands: 3, points_per_strand: 2, points: pts, w: vec![0.0; 6], roots: vec![[0, 1, 2]], lengths: vec![], root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![[40, 10, 2, 0]], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: None };
        let (p, s) = piece(&g, "t", &Options { points: 3, ..Default::default() }, None, None, json!({}));
        assert_eq!(p.len(), 2);
        assert_eq!((s["written"].as_u64(), s["guides"].as_u64()), (Some(50), Some(3)));
        let c = &p[0];
        assert_eq!((c.k, c.positions.len(), c.uv.len()), (3, 150, 150));
        let clump = &c.attrs.iter().find(|a| a.0 == "_CLUMP").unwrap().1;
        // 40 scattered strands and 10 in two clumps (shuffled together), 3 points each
        assert_eq!(clump.iter().filter(|&&x| x == 0.0).count(), 120);
        assert_eq!(clump.iter().filter(|&&x| x == 1.0 || x == 2.0).count(), 30);
        assert!(clump.contains(&2.0));
        // the cap
        let (p, s) = piece(&g, "t", &Options { max_strands: 10, guides: false, ..Default::default() }, None, None, json!({}));
        assert!(p[0].colour.is_empty());
        // with colours: one per point, root to tip of the strand's variant
        let pr = |a: [u8; 3], b: [u8; 3]| crate::hairtone::Preset { a, b, texture: 0, flag: false, values: Default::default() };
        let hc = HairColour::Presets(Box::new([pr([255, 0, 0], [0, 0, 255]), pr([0, 255, 0], [0, 255, 0]), pr([0, 255, 0], [0, 255, 0]), pr([0, 255, 0], [0, 255, 0])]));
        let (p, _) = piece(&g, "t", &Options { points: 3, guides: false, ..Default::default() }, Some(&hc), None, json!({}));
        let c = &p[0];
        assert_eq!(c.colour.len(), c.positions.len());
        let var = &c.attrs.iter().find(|a| a.0 == "_VARIANT").unwrap().1;
        let s0 = (0..c.positions.len() / 3).find(|&s| var[s * 3] == 0.0).unwrap();
        assert_eq!(c.colour[s0 * 3], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(c.colour[s0 * 3 + 2], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(p.len(), 1);
        assert!(s["written"].as_u64().unwrap() <= 11);
        // with a parameter set: each strand's width along it from its variant's ramp
        let flat = [0.0, 1.0, 0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        let taper = [0.0, 1.0, 0.33, 1.0, 0.66, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0];
        let ramp = |w: f32, a: [f32; 20]| crate::hairtone::ParamRamp { width: w, mul: [1.0; 3], curves: [a, flat, flat, flat] };
        let ps = [ramp(0.0002, taper), ramp(0.0001, flat), ramp(0.0001, flat), ramp(0.0001, flat)];
        let (p, _) = piece_with(&g, "t", &Options { points: 3, guides: false, ..Default::default() }, None, Some(&ps), None, None, json!({}));
        let (var, wid) = (&p[0].attrs.iter().find(|a| a.0 == "_VARIANT").unwrap().1, &p[0].attrs.iter().find(|a| a.0 == "_WIDTH").unwrap().1);
        let s0 = (0..wid.len() / 3).find(|&s| var[s * 3] == 0.0).unwrap();
        assert!((wid[s0 * 3] - 0.0002).abs() < 1e-7 && wid[s0 * 3 + 2] < 0.00002, "{:?}", &wid[s0 * 3..s0 * 3 + 3]);
        let s1 = (0..wid.len() / 3).find(|&s| var[s * 3] != 0.0).unwrap();
        assert!((wid[s1 * 3 + 2] - 0.0001).abs() < 1e-7);
        let glb = crate::gltf::strands_glb("t", &p, json!({}));
        assert_eq!(&glb[0..4], b"glTF");
        // under a hat (a dome of 5 cm): every point above its rim, guide or
        // grown, ends up under its lining
        let mut dome = Vec::new();
        for i in 0..30 {
            for j in 0..120 {
                let (lat, lon) = ((i as f32 * 3.0).to_radians(), (j as f32 * 3.0).to_radians());
                dome.push([0.5 + 0.05 * lat.cos() * lon.cos(), 0.5 + 0.05 * lat.cos() * lon.sin(), 0.05 * lat.sin()]);
            }
        }
        let hat = Shell::new([0.5, 0.5, 0.0], &dome, &[]);
        let (p, s) = piece(&g, "t", &Options { points: 3, ..Default::default() }, None, Some(&hat), json!({}));
        assert!(s["hat_pressed"].as_u64().unwrap() > 0);
        for c in &p {
            for q in c.positions.iter().filter(|q| q[2] > 0.01) {
                let r = ((q[0] - 0.5).powi(2) + (q[1] - 0.5).powi(2) + q[2].powi(2)).sqrt();
                assert!(r < 0.05, "{} {q:?} {r}", c.name);
            }
        }
    }

    #[test]
    fn skin_tint_blends_animal_fur_colours_by_tint_weight() {
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 1.0, 0.0], [0.0, 1.0, 0.1]];
        let g = Groom {
            tint_weight: 0.5,
            strands: 3,
            points_per_strand: 2,
            points: pts,
            w: vec![0.0; 6],
            roots: vec![[0, 1, 2]],
            lengths: vec![],
            root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[10, 0, 0, 0]],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        let skin = SkinTint::new(vec![([0.0, 0.0, 0.0], [0.2, 0.4, 0.6]), ([1.0, 0.0, 0.0], [0.2, 0.4, 0.6])]).unwrap();
        let pr = crate::hairtone::Preset { a: [255, 255, 255], b: [255, 255, 255], texture: 0, flag: false, values: Default::default() };
        let hc = HairColour::Presets(Box::new([pr.clone(), pr.clone(), pr.clone(), pr]));
        let (p, _) = piece_with_skin(&g, "fur", &Options { guides: false, settle: false, ..Default::default() }, Some(&hc), Some(&skin), None, None, None, json!({}));
        assert!(!p[0].colour.is_empty());
        // With base = [1, 1, 1], skin = [0.2, 0.4, 0.6], tint_weight = 0.5 -> mix(1, skin, 0.5) = [0.6, 0.7, 0.8]
        let c = p[0].colour[0];
        assert!((c[0] - 0.6).abs() < 1e-5 && (c[1] - 0.7).abs() < 1e-5 && (c[2] - 0.8).abs() < 1e-5, "{c:?}");

        // Skin-only fallback (no colour set): takes skin colour directly
        let (p2, _) = piece_with_skin(&g, "fur", &Options { guides: false, settle: false, ..Default::default() }, None, Some(&skin), None, None, None, json!({}));
        let c2 = p2[0].colour[0];
        assert!((c2[0] - 0.2).abs() < 1e-5 && (c2[1] - 0.4).abs() < 1e-5 && (c2[2] - 0.6).abs() < 1e-5, "{c2:?}");
    }

    #[test]
    fn glb_joint_skins_and_piece_skin_transform_match_body_shape() {
        use crate::gltf::{mesh_glb_with, GlbOptions, Joint};
        use glam::{Mat4, Quat, Vec3};
        // RAGE Z-up skeleton: SKEL_Spine3 -> SKEL_Head (z = 1.55) -> BM_Head (z = 1.55, posed scale 1.08)
        let spine_bind = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.20)).to_cols_array();
        let head_bind = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.55)).to_cols_array();
        let bm_head_pose = Mat4::from_scale_rotation_translation(
            Vec3::splat(1.08),
            Quat::IDENTITY,
            Vec3::new(0.0, 0.0, 1.55),
        )
        .to_cols_array();
        let joints = vec![
            Joint { name: "SKEL_Spine3".into(), parent: None, bind: spine_bind, pose: None },
            Joint { name: "SKEL_Head".into(), parent: Some(0), bind: head_bind, pose: None },
            Joint { name: "BM_Head".into(), parent: Some(1), bind: head_bind, pose: Some(bm_head_pose) },
        ];
        let glb = mesh_glb_with("char", &[], &[], &joints, json!({}), &GlbOptions { trs_joints: true, ..Default::default() });
        let skins = glb_joint_skins(&glb);
        assert!(skins.contains_key("BM_Head") && skins.contains_key("SKEL_Head") && skins.contains_key("SKEL_Spine3"));

        // BM_Head skinning matrix in glTF Y-up: scale 1.08 about y = 1.55 -> translation y = 1.55 * (1 - 1.08) = -0.124
        let bm = Mat4::from_cols_array(skins.get("BM_Head").unwrap());
        let (sc, _, tr) = bm.to_scale_rotation_translation();
        assert!((sc.x - 1.08).abs() < 1e-4 && (sc.y - 1.08).abs() < 1e-4 && (sc.z - 1.08).abs() < 1e-4, "{sc:?}");
        assert!(tr.x.abs() < 1e-4 && (tr.y + 0.124).abs() < 1e-4 && tr.z.abs() < 1e-4, "{tr:?}");

        // Head-slot piece with only EarRig/SKEL_Head still selects BM_Head's body-shape skin matrix
        let got = piece_skin_transform("hair", &["SKEL_Head".into()], &skins).expect("BM_Head skin");
        assert!(Mat4::from_cols_array(&got).abs_diff_eq(bm, 1e-5));
        let got_ear = piece_skin_transform("brows", &["EarRig_L_Top".into()], &skins).expect("head slot -> BM_Head");
        assert!(Mat4::from_cols_array(&got_ear).abs_diff_eq(bm, 1e-5));
        // Non-head body hair on neutral SKEL_Spine3 gets None (no head scale applied)
        assert!(piece_skin_transform("body hair", &["SKEL_Spine3".into()], &skins).is_none());
        // Multi-bone full-body / limb hair never scales the whole body by a single limb bone
        let mut limb_skins = skins.clone();
        limb_skins.insert("BM_L_Forearm".into(), bm.to_cols_array());
        assert!(piece_skin_transform("body hair", &["BM_L_Forearm".into(), "SKEL_Spine3".into()], &limb_skins).is_none());
    }

    #[test]
    fn merge_slot_overrides_replaces_matching_slots_and_preserves_others() {
        let base = vec![
            ("hair".into(), "default_ponytail".into(), vec![0x10], 1.0),
            ("brows".into(), "default_brows".into(), vec![0x20], 1.0),
            ("lashes".into(), "default_lashes".into(), vec![0x30], 1.0),
        ];
        let overrides = vec![("hair".into(), "custom_bob".into(), vec![0x40], 1.0)];
        let merged = merge_slot_overrides(base, overrides);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|p| p.0 == "brows" && p.1 == "default_brows"));
        assert!(merged.iter().any(|p| p.0 == "lashes" && p.1 == "default_lashes"));
        assert!(merged.iter().any(|p| p.0 == "hair" && p.1 == "custom_bob"));
        assert!(!merged.iter().any(|p| p.1 == "default_ponytail"));
    }

    #[test]
    fn glb_origin_offset_cm_computes_floor_and_head_in_ue_and_maya_spaces() {
        use crate::alembic::AbcSpace;
        use crate::gltf::{mesh_glb_with, GlbOptions, Joint, NodeGroup, TriPrim};
        use glam::{Mat4, Vec3};

        // Mesh with feet at RAGE z = -0.89 m (glTF y = -0.89 m) and SKEL_Head at RAGE (0.0, -0.02, 0.66) m
        let prim = TriPrim {
            name: "body".into(),
            positions: vec![[0.0, 0.0, -0.89], [0.1, 0.0, -0.89], [0.0, 0.0, 0.70]],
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
            morphs: vec![],
        };
        let head_bind = Mat4::from_translation(Vec3::new(0.0, -0.02, 0.66)).to_cols_array();
        let joints = vec![Joint { name: "SKEL_Head".into(), parent: None, bind: head_bind, pose: None }];
        let groups = [NodeGroup { name: "body".into(), prims: vec![prim] }];
        let glb = mesh_glb_with("char", &groups, &[], &joints, json!({}), &GlbOptions::default());

        assert_eq!(glb_origin_offset_cm(&glb, "model", AbcSpace::Ue).unwrap(), [0.0, 0.0, 0.0]);

        let floor_ue = glb_origin_offset_cm(&glb, "floor", AbcSpace::Ue).unwrap();
        assert!((floor_ue[0]).abs() < 1e-4 && (floor_ue[1]).abs() < 1e-4 && (floor_ue[2] - 89.0).abs() < 1e-3, "{floor_ue:?}");
        let floor_maya = glb_origin_offset_cm(&glb, "floor", AbcSpace::Maya).unwrap();
        assert!((floor_maya[0]).abs() < 1e-4 && (floor_maya[1] - 89.0).abs() < 1e-3 && (floor_maya[2]).abs() < 1e-4, "{floor_maya:?}");

        // RAGE SKEL_Head (0, -0.02, 0.66) m -> glTF/Maya (0, 0.66, +0.02) m -> UE (0, +2.0, +66.0) cm -> negated (0, -2.0, -66.0) cm
        let head_ue = glb_origin_offset_cm(&glb, "head", AbcSpace::Ue).unwrap();
        assert!((head_ue[0]).abs() < 1e-4 && (head_ue[1] + 2.0).abs() < 1e-3 && (head_ue[2] + 66.0).abs() < 1e-3, "{head_ue:?}");
        assert!(glb_origin_offset_cm(&glb, "bogus", AbcSpace::Ue).is_err());
    }

    #[test]
    fn head_conform_warps_shared_rig_grooms_and_skips_character_specific_ones() {
        assert_eq!(head_rig_class("cs_char_head_fr1_cau_000_m_full").as_deref(), Some("fr1"));
        assert_eq!(head_rig_class("head_mr1_afr_017_m_full").as_deref(), Some("mr1"));
        assert_eq!(head_rig_class("a_head_base_fb1_cau_000_m_full").as_deref(), Some("fb1"));
        assert_eq!(head_rig_class("crm_bear_head_00"), None);

        assert_eq!(shared_groom_rig_class("browsflat_fr1_000_short_m_full", "cs_char_head_fr1_cau_000_m_full", "cs_char").as_deref(), Some("fr1"));
        assert_eq!(shared_groom_rig_class("lashescat_fr1_001_full", "cs_char_head_fr1_cau_000_m_full", "cs_char").as_deref(), Some("fr1"));
        // Cross-class: fr1 shared lashes/brows worn on fb1/fo1 heads, mr1 worn on mb1/mo1 heads
        assert_eq!(shared_groom_rig_class("lashesnatural_fr1_000_full", "cs_char_head_fb1_cau_000_m_full", "cs_char").as_deref(), Some("fr1"));
        assert_eq!(shared_groom_rig_class("browsangle_fr1_000_medium_n_full", "cs_char_head_fo1_afr_000_m_full", "cs_char").as_deref(), Some("fr1"));
        assert_eq!(shared_groom_rig_class("lashesnatural_mr1_000_full", "cs_char_head_mb1_afr_000_m_full", "cs_char").as_deref(), Some("mr1"));
        assert!(!is_shared_rig_groom("cs_char_hairbun_fr1_000_straight_l06_non_sm_m_full", "cs_char_head_fr1_cau_000_m_full", "cs_char"));
        assert!(!is_shared_rig_groom("player_story000_01_browsflat_mr1_000_medium_m_full", "player_story000_01_head_mr1_cau_000_m", "cs_story"));
        assert!(!is_shared_rig_groom("browsflat_fr1_000_short_m_full", "head_fr1_base_000_m_full", "head_fr1"));
        assert_eq!(shared_groom_rig_class("lashesnatural_fr1_000_full", "head_fb1_base_000_m_full", "head_fb1").as_deref(), Some("fr1"));

        // Base brow quad shifted +4 mm in X and -2 mm in Z on target head (with permuted vertex order!)
        let base_pos = [[0.0, 0.0, 0.0], [0.02, 0.0, 0.0], [0.02, 0.0, 0.02], [0.0, 0.0, 0.02]];
        let base_idx = [0u32, 1, 2, 0, 2, 3];
        let base_uv0 = [[0.1, 0.1], [0.2, 0.1], [0.2, 0.2], [0.1, 0.2]];
        let base_uv2 = [[0.3, 0.3], [0.4, 0.3], [0.4, 0.4], [0.3, 0.4]];
        let shift = [0.004f32, -0.001, -0.002];
        // Permute target vertex order to prove (UV0, UV2) correspondence works across reordered buffers.
        let perm = [2usize, 0, 3, 1];
        let target_pos: Vec<[f32; 3]> = perm.iter().map(|&i| [base_pos[i][0] + shift[0], base_pos[i][1] + shift[1], base_pos[i][2] + shift[2]]).collect();
        let target_uv0: Vec<[f32; 2]> = perm.iter().map(|&i| base_uv0[i]).collect();
        let target_uv2: Vec<[f32; 2]> = perm.iter().map(|&i| base_uv2[i]).collect();

        let hc = HeadConform::from_meshes(&base_pos, &base_idx, &base_uv0, Some(&base_uv2), &target_pos, &target_uv0, Some(&target_uv2)).unwrap();
        let mut g = Groom {
            tint_weight: 1.0,
            strands: 1,
            points_per_strand: 2,
            points: vec![[0.01, -0.0005, 0.01], [0.01, -0.0055, 0.01]],
            w: vec![0.0; 2],
            roots: vec![],
            lengths: vec![],
            root_uv: vec![[0.35, 0.35]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.01, -0.0005, 0.01]; 2],
            group_box: None,
            tri_counts: vec![],
            width: 0.0002,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        assert!(hc.conform_groom(&mut g));
        assert!((g.points[0][0] - (0.01 + shift[0])).abs() < 1e-5);
        assert!((g.points[0][1] - (-0.0005 + shift[1])).abs() < 1e-5);
        assert!((g.points[0][2] - (0.01 + shift[2])).abs() < 1e-5);
        assert!((g.points[1][1] - (-0.0055 + shift[1])).abs() < 1e-5);
    }

    #[test]
    fn slot_colour_prefers_item_colour_set_and_slot_mat_map_resolves() {
        let base_h = crate::meta7a::joaat("base_brown");
        let item_h = crate::meta7a::joaat("multicolor_brown_blonde_000");
        let outfit_h = crate::meta7a::joaat("outfit_override");
        let mmp_h = crate::meta7a::joaat("multi_color_highlights_012");
        let curve = [[0.0, 0.0], [0.1, 0.1], [0.2, 0.2], [0.3, 0.3], [0.4, 0.4], [0.5, 0.5], [0.6, 0.6], [0.7, 0.7], [0.8, 0.8], [1.0, 1.0]];
        let tables_json = json!({
            "colour_ramps": {
                "R0": { "colours": [[0.1, 0.1, 0.1], [0.1, 0.1, 0.1], [0.1, 0.1, 0.1], [0.1, 0.1, 0.1]], "curve": curve },
                "R1": { "colours": [[0.9, 0.2, 0.5], [0.9, 0.2, 0.5], [0.9, 0.2, 0.5], [0.9, 0.2, 0.5]], "curve": curve }
            },
            "colour_sets": {
                "Base_Brown": { "hash": format!("{base_h:08x}"), "colours": ["R0", "R0", "R0", "R0"] },
                "MultiColor_Brown_Blonde_000": { "hash": format!("{item_h:08x}"), "colours": ["R0", "R1", "R0", "R0"] },
                "Outfit_Override": { "hash": format!("{outfit_h:08x}"), "colours": ["R1", "R1", "R1", "R1"] }
            },
            "material_map_presets": {
                "Multi_Color_Highlights_012": {
                    "hash": format!("{mmp_h:08x}"),
                    "texture": "Multi_Color_Highlights_012_MatMap"
                }
            }
        });
        let sd = crate::hairtone::StrandData::from_json(&tables_json);
        let mk_outfit = |strand_colours: Vec<(String, String)>, item_set: Option<String>| crate::pedlook::Outfit {
            id: "1".into(),
            outfit_type: String::new(),
            scale: 1.0,
            label: "test".into(),
            body_shape: None,
            body_preset_items: vec![],
            parts: vec![crate::pedlook::LookPart {
                slot: "hair".into(),
                drawable: "hair_test_full".into(),
                item: "1".into(),
                state: None,
                strands: true,
                guid: None,
                tint: None,
                colour: None,
                colour_tag: None,
                hair_preset: Some(format!("{base_h:08x}")),
                hair_colour_set: item_set,
                material_map_preset: Some(format!("{mmp_h:08x}")),
                layer_set: None,
                preset_colours: vec![],
                preset: None,
                tex_remap: vec![],
                skins: vec![],
                decorations: vec![],
                skin_tone: None,
                skin_overlays: vec![],
                rig_presets: vec![],
                rig_asset_guids: vec![],
                found_by: "test",
                category: None,
                layer: None,
                hides: vec![],
                hides_sub: vec![],
                hair_state: None,
                skin_from: None,
                state_guids: vec![],
            }],
            strand_colours,
            strand_colour_families: vec![],
            unresolved: vec![],
            not_shown: vec![],
            variations: vec![],
        };

        // 1. Hair item's direct `0x3938f375` colour set beats parent `hair_preset`
        let o1 = mk_outfit(vec![], Some(format!("{item_h:08x}")));
        assert_eq!(slot_colour(&o1, "hair", Some(&sd), None).map(|x| x.1), Some(item_h));
        // 2. Outfit-level `strand_colours` (`0xb28c2b3f`) still beats item colour set
        let o2 = mk_outfit(vec![("864b03ae".into(), format!("{outfit_h:08x}"))], Some(format!("{item_h:08x}")));
        assert_eq!(slot_colour(&o2, "hair", Some(&sd), None).map(|x| x.1), Some(outfit_h));
        // 3. `slot_mat_map` resolves wardrobe `0x2cd31b46` to texture name + asset_id
        let (tex, h) = slot_mat_map(&o1, "hair", Some(&tables_json)).expect("mat_map resolved");
        assert_eq!(tex, "Multi_Color_Highlights_012_MatMap");
        assert_eq!(h, crate::meta7a::asset_id("Multi_Color_Highlights_012_MatMap"));
    }

    #[test]
    fn garment_fur_sets_distinguish_albedo_white_from_pigmented_wig() {
        let white_h = crate::meta7a::joaat("albedo_white_000");
        let red_h = crate::meta7a::joaat("neon_red_002");
        let param_h = crate::meta7a::joaat("garment_furry_000");
        let curve = [[0.0, 0.0], [0.1, 0.1], [0.2, 0.2], [0.3, 0.3], [0.4, 0.4], [0.5, 0.5], [0.6, 0.6], [0.7, 0.7], [0.8, 0.8], [1.0, 1.0]];
        let tables_json = json!({
            "colour_ramps": {
                "W": { "colours": [[1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0]], "curve": curve },
                "R": { "colours": [[0.9, 0.1, 0.1], [0.9, 0.1, 0.1], [0.9, 0.1, 0.1], [0.9, 0.1, 0.1]], "curve": curve }
            },
            "colour_sets": {
                "Albedo_White_000": { "hash": format!("{white_h:08x}"), "colours": ["W", "W", "W", "W"] },
                "Neon_Red_002": { "hash": format!("{red_h:08x}"), "colours": ["R", "R", "R", "R"] }
            },
            "parameter_ramps": {
                "Furry": {
                    "Thickness": 0.00036,
                    "ThicknessCurve": curve,
                    "Roughness": 1.0,
                    "RoughnessCurve": curve,
                    "BinormalRoughness": 0.9,
                    "BinormalRoughnessCurve": curve,
                    "Translucency": 1.0,
                    "TranslucencyCurve": curve
                }
            },
            "parameter_sets": {
                "Garment_Furry_000": { "hash": format!("{param_h:08x}"), "materials": ["Furry", "Furry", "Furry", "Furry"] }
            }
        });
        let sd = crate::hairtone::StrandData::from_json(&tables_json);
        let suit_guid = crate::meta7a::asset_id("garment_suit_test_full");
        let wig_guid = crate::meta7a::asset_id("garment_wig_test_full");
        let mut sets = crate::hairsets::AssetSets::default();
        sets.sets.insert(format!("{suit_guid:016x}"), crate::hairsets::Sets { colour: white_h, param: param_h });
        sets.sets.insert(format!("{wig_guid:016x}"), crate::hairsets::Sets { colour: red_h, param: param_h });

        let (c1, ps1, pr1, tint1) = garment_fur_sets(&sets, None, "garment_suit_test_full", Some(&sd));
        assert_eq!(c1.as_ref().map(|x| x.1), Some(white_h));
        assert_eq!(ps1, Some(param_h));
        assert!(pr1.is_some());
        assert!(tint1, "pure white colour set must request garment surface albedo tinting");

        let (c2, ps2, _, tint2) = garment_fur_sets(&sets, None, "garment_wig_test_full", Some(&sd));
        assert_eq!(c2.as_ref().map(|x| x.1), Some(red_h));
        assert_eq!(ps2, Some(param_h));
        assert!(!tint2, "pigmented colour set must not multiply by garment surface albedo");

        let (c3, ps3, _, tint3) = garment_fur_sets(&sets, None, "garment_missing_test_full", Some(&sd));
        assert!(c3.is_none() && ps3.is_none() && tint3);
    }

    #[test]
    fn piece_skin_transform_skips_multi_bone_garment_with_head_bone() {
        let mut skins = std::collections::HashMap::new();
        let moved = glam::Mat4::from_translation(glam::Vec3::new(0.0, 0.1, 0.0)).to_cols_array();
        skins.insert("BM_Head".to_string(), moved);
        skins.insert("BM_pelvis".to_string(), moved);
        // Multi-bone clothing-with-fur groom that includes BM_Head must NOT be forced rigidly onto BM_Head
        let multi = vec!["BM_Head".to_string(), "BM_Neck0".to_string(), "BM_Spine4".to_string()];
        assert!(piece_skin_transform("mask", &multi, &skins).is_none());
        // Single-bone BM_Head mask and single-bone BM_pelvis tail still resolve their bone
        assert_eq!(piece_skin_transform("mask", &["BM_Head".to_string()], &skins), Some(moved));
        assert_eq!(piece_skin_transform("beltattachmentnovelty", &["BM_pelvis".to_string()], &skins), Some(moved));
        // Human hair slot still resolves BM_Head even with multiple bones
        assert_eq!(piece_skin_transform("hair", &multi, &skins), Some(moved));
    }

    #[test]
    fn deform_groom_by_skin_blends_weights_scales_lengths_and_updates_box() {
        let bh0 = crate::meta7a::joaat("BM_Head");
        let bh1 = crate::meta7a::joaat("BM_Neck1");
        let mut g = Groom {
            strands: 2,
            points_per_strand: 2,
            points: vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.1],
                [0.1, 0.0, 1.0],
                [0.1, 0.0, 1.1],
            ],
            w: vec![0.1; 4],
            roots: Vec::new(),
            lengths: vec![0.1, 0.1],
            root_uv: vec![[0.25, 0.25], [0.75, 0.75]],
            bones: vec![bh0, bh1],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0], [0, 1, 0, 0, 0, 0, 0, 0]],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0], [128, 127, 0, 0, 0, 0, 0, 0]],
            root_box: [[0.0, 0.0, 1.0], [0.1, 0.0, 1.0]],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let mut skins = std::collections::HashMap::new();
        // BM_Head: uniform 1.25x scale about origin; BM_Neck1: translate +0.04 in Z
        skins.insert(bh0, glam::Mat4::from_scale(glam::Vec3::splat(1.25)));
        skins.insert(bh1, glam::Mat4::from_translation(glam::Vec3::new(0.0, 0.0, 0.04)));

        assert!(deform_groom_by_skin(&mut g, &skins));
        // Strand 0 is 100% BM_Head -> scaled 1.25x
        assert!((g.points[0][2] - 1.25).abs() < 1e-5);
        assert!((g.points[1][2] - 1.375).abs() < 1e-5);
        assert!((g.lengths[0] - 0.125).abs() < 1e-5);
        // Strand 1 is ~50% BM_Head (1.25) + 50% BM_Neck1 (1.04) -> ~1.145
        assert!((g.points[2][2] - 1.1454118).abs() < 1e-4);
        assert!((g.root_box[0][2] - 1.1454118).abs() < 1e-4);
        assert!((g.root_box[1][2] - 1.25).abs() < 1e-5);
    }

    #[test]
    fn skin_tint_matching_uv_surface_wraps_udim_and_separates_materials() {
        // Two 2x2 RGBA surfaces: surf 0 is bright orange (255, 128, 0), surf 1 is olive green (128, 128, 64)
        let orange = std::sync::Arc::new(vec![255, 128, 0, 255].repeat(4));
        let olive = std::sync::Arc::new(vec![128, 128, 64, 255].repeat(4));
        let s0 = SurfaceUvTex {
            w: 2,
            h: 2,
            rgba: orange,
            factor: [1.0; 3],
            tint_mask: false,
            verts: vec![([0.0, 0.0, 0.5], [0.25, 0.5]), ([0.1, 0.0, 0.5], [0.75, 0.5])],
        };
        let s1 = SurfaceUvTex {
            w: 2,
            h: 2,
            rgba: olive,
            factor: [1.0; 3],
            tint_mask: false,
            verts: vec![([0.0, 0.0, 0.501], [0.9, 0.9]), ([0.1, 0.0, 0.501], [0.1, 0.1])],
        };
        let tint = SkinTint::with_uv_surfaces(
            vec![([0.0, 0.0, 0.5], [1.0, 0.5, 0.0]), ([0.0, 0.0, 0.501], [0.5, 0.5, 0.25])],
            vec![s0, s1],
        )
        .unwrap();
        // Groom has UDIM-wrapped u = 1.25 and 1.75 matching surface 0's u = 0.25 and 0.75 modulo 1.0
        let g = Groom {
            strands: 2,
            points_per_strand: 2,
            points: vec![[0.0, 0.0, 0.5], [0.0, 0.0, 0.52], [0.1, 0.0, 0.5], [0.1, 0.0, 0.52]],
            w: vec![0.1; 4],
            roots: Vec::new(),
            lengths: vec![0.02; 2],
            root_uv: vec![[1.25, 0.5], [1.75, 0.5]],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.0, 0.0, 0.5], [0.1, 0.0, 0.5]],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        assert_eq!(tint.matching_uv_surface(&g), Some(0));
        assert!(tint.uv_matches_groom(&g));
        let rgb = tint.sample_uv_surface(0, [1.25, 0.5]).unwrap();
        assert!(rgb[0] > 0.95 && rgb[1] > 0.15 && rgb[1] < 0.3 && rgb[2] < 0.01);
    }

    #[test]
    fn glb_skeleton_and_piece_with_ribbons_build_skinned_cards_without_double_deform() {
        use glam::{Mat4, Vec3};
        let root_bind = Mat4::IDENTITY;
        let head_bind = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.60));
        let head_pose = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.62)) * Mat4::from_scale(Vec3::splat(1.25));
        let skel = vec![
            crate::gltf::Joint { name: "SKEL_ROOT".into(), parent: None, bind: root_bind.to_cols_array(), pose: None },
            crate::gltf::Joint { name: "SKEL_Head".into(), parent: Some(0), bind: head_bind.to_cols_array(), pose: Some(head_pose.to_cols_array()) },
        ];
        let dummy = crate::gltf::TriPrim {
            name: "dummy".into(),
            positions: vec![[0.0, 0.0, 1.6], [0.1, 0.0, 1.6], [0.0, 0.1, 1.6]],
            normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
            tangents: None,
            uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(0),
            joints: Some(vec![[1, 0, 0, 0]; 3]),
            weights: Some(vec![[255, 0, 0, 0]; 3]),
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        };
        let glb_bytes = ribbons_glb("test_skel", vec![dummy], &skel, json!({}));
        let rt_skel = glb_skeleton(&glb_bytes);
        assert_eq!(rt_skel.len(), 2);
        assert_eq!(rt_skel[0].name, "SKEL_ROOT");
        assert_eq!(rt_skel[1].name, "SKEL_Head");
        assert_eq!(rt_skel[1].parent, Some(0));
        assert!(rt_skel[0].pose.is_none());
        let rt_pose = Mat4::from_cols_array(&rt_skel[1].pose.expect("head pose preserved"));
        assert!((rt_pose.w_axis.z - 1.62).abs() < 1e-4);
        assert!((rt_pose.x_axis.length() - 1.25).abs() < 1e-4);

        let bh_head = crate::meta7a::joaat("SKEL_Head");
        let bh_bm = crate::meta7a::joaat("BM_Head");
        let g = Groom {
            strands: 2,
            points_per_strand: 4,
            points: vec![
                [0.05, 0.0, 1.65], [0.06, 0.0, 1.67], [0.07, 0.0, 1.69], [0.08, 0.0, 1.71],
                [-0.05, 0.0, 1.65], [-0.06, 0.0, 1.67], [-0.07, 0.0, 1.69], [-0.08, 0.0, 1.71],
            ],
            w: vec![0.1; 8],
            roots: Vec::new(),
            lengths: vec![0.065; 2],
            root_uv: vec![[0.2, 0.3], [0.8, 0.3]],
            bones: vec![bh_head, bh_bm],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0], [1, 0, 0, 0, 0, 0, 0, 0]],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0], [255, 0, 0, 0, 0, 0, 0, 0]],
            root_box: [[-0.05, 0.0, 1.65], [0.05, 0.0, 1.65]],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.001,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let mut post_skin = std::collections::HashMap::new();
        post_skin.insert(bh_head, Mat4::from_translation(Vec3::new(0.0, 0.0, 0.5)));

        // Native rig (`skeleton_has_pose = true`): must NOT bake `post_skin` into ribbon vertices
        let fb = vec!["SKEL_Head".to_string()];
        let ro_native = RibbonOptions {
            half_width_m: Some(0.002),
            style: HairMeshStyle::Ribbons,
            max_triangles: 0,
            skeleton: &rt_skel,
            fallback_bones: &fb,
            skeleton_has_pose: true,
        };
        let opts = Options { density: 0.25, max_strands: 0, points: 4, guides: false, settle: false };
        let (_, rp_opt, _) = piece_with_ribbons(&g, "test_fur", &opts, None, None, None, None, None, None, Some(&post_skin), Some(&ro_native), json!({}));
        let rp = rp_opt.expect("ribbon prim built");
        // 2 strands * 4 points * 2 verts = 16 verts; 2 strands * 3 quads * 6 indices = 36 indices (12 tris)
        assert_eq!(rp.positions.len(), 16);
        assert_eq!(rp.indices.len(), 36);
        // Root midpoint stays at neutral z ~ 1.65 (NOT shifted +0.5 by post_skin!)
        let root_mid_z = 0.5 * (rp.positions[0][2] + rp.positions[1][2]);
        assert!((root_mid_z - 1.65).abs() < 1e-3, "unexpected double-deform z={root_mid_z}");
        // Explicit half_width_m = 0.002 -> root width = 0.004 m, tip width = 0.004 * 0.28 = 0.00112 m
        let root_w = (Vec3::from_array(rp.positions[1]) - Vec3::from_array(rp.positions[0])).length();
        let tip_w = (Vec3::from_array(rp.positions[7]) - Vec3::from_array(rp.positions[6])).length();
        assert!((root_w - 0.004).abs() < 1e-4, "root_w={root_w}");
        assert!((tip_w - 0.00112).abs() < 1e-4, "tip_w={tip_w}");
        // Skinning: strand 0 mapped directly to SKEL_Head (1); strand 1 had stripped BM_Head -> fallback SKEL_Head (1)
        let js = rp.joints.as_ref().unwrap();
        let ws = rp.weights.as_ref().unwrap();
        assert_eq!(js.len(), 16);
        for i in 0..16 {
            assert_eq!(js[i][0], 1);
            let wsum: u32 = ws[i].iter().map(|&x| x as u32).sum();
            assert_eq!(wsum, 255);
        }
        // Serializes cleanly to a valid GLB with TRIANGLES + JOINTS_0 + COLOR_0
        let out_glb = ribbons_glb("out_ribbons", vec![rp], &rt_skel, json!({}));
        assert!(out_glb.starts_with(b"glTF"));
    }

    #[test]
    fn hair_mesh_styles_crossed_and_tubes_build_outward_skinned_geometry_and_deform_cleanly() {
        use glam::{Mat4, Vec3};
        assert_eq!(HairMeshStyle::parse("ribbons").unwrap(), HairMeshStyle::Ribbons);
        assert_eq!(HairMeshStyle::parse("flat").unwrap(), HairMeshStyle::Ribbons);
        assert_eq!(HairMeshStyle::parse("cards").unwrap(), HairMeshStyle::Cards);
        assert_eq!(HairMeshStyle::parse("alpha-cards").unwrap(), HairMeshStyle::Cards);
        assert_eq!(HairMeshStyle::parse("crossed").unwrap(), HairMeshStyle::Crossed);
        assert_eq!(HairMeshStyle::parse("tubes").unwrap(), HairMeshStyle::Tubes(3));
        assert_eq!(HairMeshStyle::parse("tubes6").unwrap(), HairMeshStyle::Tubes(6));
        assert_eq!(HairMeshStyle::parse("tube-8").unwrap(), HairMeshStyle::Tubes(8));
        assert!(HairMeshStyle::parse("tubes2").is_err());
        assert!(HairMeshStyle::parse("tubes9").is_err());
        assert!(HairMeshStyle::parse("bogus").is_err());

        let bh_head = crate::meta7a::joaat("SKEL_Head");
        let skel = vec![crate::gltf::Joint {
            name: "SKEL_Head".into(),
            parent: None,
            bind: Mat4::IDENTITY.to_cols_array(),
            pose: None,
        }];
        let g = Groom {
            strands: 2,
            points_per_strand: 4,
            points: vec![
                [0.05, 0.0, 1.60], [0.05, 0.0, 1.63], [0.05, 0.0, 1.66], [0.05, 0.0, 1.69],
                [-0.05, 0.0, 1.60], [-0.05, 0.0, 1.63], [-0.05, 0.0, 1.66], [-0.05, 0.0, 1.69],
            ],
            w: vec![0.1; 8],
            roots: Vec::new(),
            lengths: vec![0.09; 2],
            root_uv: vec![[0.2, 0.3], [0.8, 0.3]],
            bones: vec![bh_head],
            skin_bones: vec![[0; 8]; 2],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 2],
            root_box: [[-0.05, 0.0, 1.60], [0.05, 0.0, 1.60]],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.002,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let opts = Options { density: 1.0, max_strands: 0, points: 4, guides: false, settle: false };
        let fb = vec!["SKEL_Head".to_string()];
        let mut post_skin = std::collections::HashMap::new();
        post_skin.insert(bh_head, Mat4::from_translation(Vec3::new(0.0, 0.0, 0.25)));

        // Crossed cards: 2 strands * (4 pts * 4 verts) = 32 verts; 2 * (3 segs * 4 tris) = 24 tris (72 indices)
        let ro_cross = RibbonOptions {
            half_width_m: Some(0.003),
            style: HairMeshStyle::Crossed,
            max_triangles: 0,
            skeleton: &skel,
            fallback_bones: &fb,
            skeleton_has_pose: false,
        };
        let (_, rp_cross, sum_cross) = piece_with_ribbons(
            &g, "test_cross", &opts, None, None, None, None, None, None, Some(&post_skin), Some(&ro_cross), json!({}),
        );
        let rp_cross = rp_cross.expect("crossed prim built");
        assert_eq!(rp_cross.positions.len(), 32);
        assert_eq!(rp_cross.indices.len(), 72);
        assert_eq!(sum_cross["mesh_style"], "crossed");
        assert_eq!(sum_cross["mesh_sides"], 2);
        // Post-skinning (skeleton_has_pose = false) must shift EVERY vertex of both strands by +0.25 Z (not just kk*2!)
        for (vi, p) in rp_cross.positions.iter().enumerate() {
            assert!(p[2] >= 1.84, "vertex {vi} not post-skinned: z={}", p[2]);
        }
        let cross_glb = ribbons_glb_with_style("cross", vec![rp_cross], &skel, HairMeshStyle::Crossed, json!({}));
        let (doc_c, _) = glb_parts(&cross_glb).expect("valid crossed glb");
        assert_eq!(doc_c["materials"][0]["doubleSided"], true);
        assert_eq!(doc_c["scenes"][0]["extras"]["hair_mesh_style"], "crossed");

        // 3D Tubes (3-sided and 6-sided): check vert/tri counts, apex closure, outward CCW winding, and post-skinning
        for sides in [3u8, 6u8] {
            let style = HairMeshStyle::Tubes(sides);
            let ro_tube = RibbonOptions {
                half_width_m: Some(0.003),
                style,
                max_triangles: 0,
                skeleton: &skel,
                fallback_bones: &fb,
                skeleton_has_pose: false,
            };
            let (_, rp_tube, sum_tube) = piece_with_ribbons(
                &g, "test_tube", &opts, None, None, None, None, None, None, Some(&post_skin), Some(&ro_tube), json!({}),
            );
            let rp_tube = rp_tube.expect("tube prim built");
            let vps = style.verts_per_strand(4);
            let tps = style.tris_per_strand(4);
            assert_eq!(rp_tube.positions.len(), 2 * vps);
            assert_eq!(rp_tube.indices.len(), 2 * tps * 3);
            assert_eq!(sum_tube["mesh_sides"], sides);
            // Every vertex of every strand shifted by +0.25 Z via non-ribbon `vps` stride
            for (vi, p) in rp_tube.positions.iter().enumerate() {
                assert!(p[2] >= 1.84, "sides={sides} vertex {vi} missed by post-skinning: z={}", p[2]);
            }
            // Apex tip of strand 0 sits cleanly at the shifted strand tip (0.05, 0.0, 1.69 + 0.25 = 1.94)
            let tip = Vec3::from_array(rp_tube.positions[vps - 1]);
            assert!((tip - Vec3::new(0.05, 0.0, 1.94)).length() < 1e-4, "tip={tip:?}");
            // Outward CCW winding check: every triangle face normal must agree with its vertex normals
            let nrms = rp_tube.normals.as_ref().unwrap();
            for tri in rp_tube.indices.chunks_exact(3) {
                let a = Vec3::from_array(rp_tube.positions[tri[0] as usize]);
                let b = Vec3::from_array(rp_tube.positions[tri[1] as usize]);
                let c = Vec3::from_array(rp_tube.positions[tri[2] as usize]);
                let fnrm = (b - a).cross(c - a);
                assert!(fnrm.length_squared() > 1e-12, "degenerate tube tri");
                let avg_vn = (Vec3::from_array(nrms[tri[0] as usize])
                    + Vec3::from_array(nrms[tri[1] as usize])
                    + Vec3::from_array(nrms[tri[2] as usize]))
                .normalize();
                assert!(
                    fnrm.normalize().dot(avg_vn) > 0.2,
                    "sides={sides} inward-facing tube tri: fnrm={:?} avg_vn={:?}",
                    fnrm.normalize(),
                    avg_vn
                );
            }
            let tube_glb = ribbons_glb_with_style("tube", vec![rp_tube], &skel, style, json!({}));
            let (doc_t, _) = glb_parts(&tube_glb).expect("valid tube glb");
            assert_eq!(doc_t["materials"][0]["doubleSided"], false);
            assert_eq!(doc_t["scenes"][0]["extras"]["hair_mesh_sides"], sides);
        }
    }

    #[test]
    fn hair_mesh_geometry_budget_guard_caps_dense_groom_and_widens_strands() {
        // Synthetic grown groom with 1 root triangle storing 4,000 child strands
        let g = Groom {
            strands: 3,
            points_per_strand: 4,
            points: vec![
                [0.00, 0.00, 0.00], [0.00, 0.00, 0.03], [0.00, 0.00, 0.06], [0.00, 0.00, 0.09],
                [0.05, 0.00, 0.00], [0.05, 0.00, 0.03], [0.05, 0.00, 0.06], [0.05, 0.00, 0.09],
                [0.00, 0.05, 0.00], [0.00, 0.05, 0.03], [0.00, 0.05, 0.06], [0.00, 0.05, 0.09],
            ],
            w: vec![0.1; 12],
            roots: vec![[0, 1, 2]; 20],
            lengths: vec![0.09; 3],
            root_uv: vec![[0.1, 0.1], [0.2, 0.1], [0.1, 0.2]],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.0, 0.0, 0.0], [0.05, 0.05, 0.0]],
            group_box: None,
            tri_counts: vec![[200, 0, 0, 0]; 20],
            width: 0.0008,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 42,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let opts = Options { density: 1.0, max_strands: 0, points: 4, guides: false, settle: false };
        // Tubes(3) with 4 pts = 15 tris/strand -> 4,000 strands would be 60,000 tris; cap at 6,000 tris (~400 strands).
        let ro_cap = RibbonOptions {
            half_width_m: None,
            style: HairMeshStyle::Tubes(3),
            max_triangles: 6_000,
            skeleton: &[],
            fallback_bones: &[],
            skeleton_has_pose: false,
        };
        let (_, rp_cap, sum_cap) = piece_with_ribbons(
            &g, "dense_capped", &opts, None, None, None, None, None, None, None, Some(&ro_cap), json!({}),
        );
        let rp_cap = rp_cap.expect("capped tube prim");
        let tris_cap = rp_cap.indices.len() / 3;
        assert!(tris_cap <= 6_000 + 60, "expected <= ~6000 tris, got {tris_cap}");
        assert_eq!(sum_cap["budget_capped"], true);
        assert!(sum_cap["effective_share"].as_f64().unwrap() <= 0.11);

        // Compare against uncapped auto-width: capped strands must widen via density_boost to preserve visual volume
        let ro_full = RibbonOptions {
            half_width_m: None,
            style: HairMeshStyle::Tubes(3),
            max_triangles: 200_000,
            skeleton: &[],
            fallback_bones: &[],
            skeleton_has_pose: false,
        };
        let (_, rp_full, sum_full) = piece_with_ribbons(
            &g, "dense_full", &opts, None, None, None, None, None, None, None, Some(&ro_full), json!({}),
        );
        let rp_full = rp_full.expect("full tube prim");
        assert!(sum_full.get("budget_capped").is_none());
        let ring_radius = |rp: &crate::gltf::TriPrim| {
            let p0 = glam::Vec3::from_array(rp.positions[0]);
            let p1 = glam::Vec3::from_array(rp.positions[1]);
            let p2 = glam::Vec3::from_array(rp.positions[2]);
            let ctr = (p0 + p1 + p2) / 3.0;
            (p0 - ctr).length()
        };
        assert!(
            ring_radius(&rp_cap) > ring_radius(&rp_full) * 1.5,
            "capped tube radius ({}) should widen vs full ({})",
            ring_radius(&rp_cap),
            ring_radius(&rp_full)
        );
    }

    #[test]
    fn coat_uvs_handles_interior_udim_and_island_seams() {
        let g = Groom {
            strands: 6,
            points_per_strand: 2,
            points: Vec::new(),
            w: Vec::new(),
            roots: Vec::new(),
            lengths: Vec::new(),
            root_uv: vec![
                // Interior triangle (indices 0, 1, 2)
                [0.20, 0.30],
                [0.24, 0.31],
                [0.22, 0.35],
                // UDIM-shifted triangle (indices 3, 4, 5): tile 0 vs tile 1
                [0.02, 0.50],
                [1.03, 0.51],
                [1.01, 0.49],
            ],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let mut g_seam = g.clone();
        // Add two guides on distinct UV islands (v=0.78 vs v=0.35 -> dist 0.43 > 0.15)
        g_seam.root_uv.push([0.52, 0.78]); // 6
        g_seam.root_uv.push([0.52, 0.35]); // 7
        g_seam.root_uv.push([0.53, 0.77]); // 8
        g_seam.strands = 9;

        let coat = Coat {
            points: Vec::new(),
            normals: Vec::new(),
            k: 2,
            stored: 3,
            guides: vec![
                // 0: smooth interior blend
                ([0, 1, 2], [0.5, 0.3, 0.2]),
                // 1: UDIM-shifted blend aligned modulo 1.0 to dominant corner (index 3)
                ([3, 4, 5], [0.5, 0.3, 0.2]),
                // 2: cross-island seam -> must snap to dominant-weight corner (index 6)
                ([6, 7, 8], [0.45, 0.40, 0.15]),
                // 3: interior edge with zero-weight distant 3rd corner -> still blends smoothly
                ([0, 1, 7], [0.6, 0.4, 0.0]),
            ],
            variants: vec![0; 4],
            clumps: Vec::new(),
        };
        let uvs = coat_uvs(&g_seam, &coat);
        assert_eq!(uvs.len(), 4);
        // Interior blend
        assert!((uvs[0][0] - (0.20 * 0.5 + 0.24 * 0.3 + 0.22 * 0.2)).abs() < 1e-6);
        assert!((uvs[0][1] - (0.30 * 0.5 + 0.31 * 0.3 + 0.35 * 0.2)).abs() < 1e-6);
        // UDIM-aligned blend (aligned to anchor [0.02, 0.50] -> [0.02, 0.50], [0.03, 0.51], [0.01, 0.49])
        assert!((uvs[1][0] - (0.02 * 0.5 + 0.03 * 0.3 + 0.01 * 0.2)).abs() < 1e-5, "udim u={}", uvs[1][0]);
        assert!((uvs[1][1] - (0.50 * 0.5 + 0.51 * 0.3 + 0.49 * 0.2)).abs() < 1e-5, "udim v={}", uvs[1][1]);
        // Cross-island seam snaps to dominant corner [0.52, 0.78] (not interpolated ~0.606)
        assert!((uvs[2][0] - 0.52).abs() < 1e-6 && (uvs[2][1] - 0.78).abs() < 1e-6, "seam uv={:?}", uvs[2]);
        // Zero-weight distant 3rd corner does not disrupt smooth 2-guide blend
        assert!((uvs[3][0] - (0.20 * 0.6 + 0.24 * 0.4)).abs() < 1e-6);
        assert!((uvs[3][1] - (0.30 * 0.6 + 0.31 * 0.4)).abs() < 1e-6);
    }

    fn test_groom(points: Vec<[f32; 3]>, k: usize) -> Groom {
        let strands = points.len() / k;
        let lengths = (0..strands)
            .map(|s| {
                (1..k)
                    .map(|j| {
                        let a = glam::Vec3::from_array(points[s * k + j - 1]);
                        let b = glam::Vec3::from_array(points[s * k + j]);
                        (b - a).length()
                    })
                    .sum()
            })
            .collect();
        Groom {
            strands,
            points_per_strand: k,
            points,
            w: vec![0.1; strands * k],
            roots: Vec::new(),
            lengths,
            root_uv: vec![[0.5, 0.5]; strands],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        }
    }

    #[test]
    fn head_conform_lifts_buried_stubble_roots_without_disturbing_surface_roots() {
        // Base and target quads in XY plane with outward normal +Z; target shifted +0.01 in Z.
        let base_pos = [[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.1, 0.1, 0.0], [0.0, 0.1, 0.0]];
        let target_pos = [[0.0, 0.0, 0.01], [0.1, 0.0, 0.01], [0.1, 0.1, 0.01], [0.0, 0.1, 0.01]];
        let idx = [0u32, 1, 2, 0, 2, 3];
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let hc = HeadConform::from_meshes(&base_pos, &idx, &uv0, None, &target_pos, &uv0, None).unwrap();

        // Strand 0: buried -2.5 mm inside base head, length 3.5 mm outward (+Z).
        // Strand 1: already +0.5 mm outside base head, length 3.5 mm outward (+Z).
        let mut g = test_groom(
            vec![
                [0.04, 0.04, -0.0025],
                [0.04, 0.04, 0.0010],
                [0.06, 0.06, 0.0005],
                [0.06, 0.06, 0.0040],
            ],
            2,
        );
        assert!(hc.conform_groom(&mut g));
        // Buried strand 0 root lifted flush onto target Z = 0.010, tip at 0.0135
        assert!((g.points[0][2] - 0.0100).abs() < 1e-5, "buried root z={}", g.points[0][2]);
        assert!((g.points[1][2] - 0.0135).abs() < 1e-5, "buried tip z={}", g.points[1][2]);
        // Already-outside strand 1 keeps its +0.5 mm clearance (root 0.0105, tip 0.0140)
        assert!((g.points[2][2] - 0.0105).abs() < 1e-5, "surface root z={}", g.points[2][2]);
        assert!((g.points[3][2] - 0.0140).abs() < 1e-5, "surface tip z={}", g.points[3][2]);
    }

    #[test]
    fn surface_deform_tracks_shifted_and_scaled_garment_triangles() {
        // Neutral garment triangle at y = 0.20, shifted +0.022 m in Y and scaled 1.1x on target.
        let bp = [[0.0, 0.20, 0.0], [0.10, 0.20, 0.0], [0.0, 0.20, 0.10]];
        let tp = [[0.0, 0.222, 0.0], [0.11, 0.222, 0.0], [0.0, 0.222, 0.11]];
        let idx = [0u32, 1, 2];
        let sd = SurfaceDeform::from_matched_meshes(&[(&bp, &tp, &idx)]).unwrap();

        let mut g = test_groom(
            vec![
                [0.02, 0.20, 0.02],
                [0.02, 0.23, 0.02],
            ],
            2,
        );
        assert!(sd.deform_groom(&mut g));
        // Root tracks exact barycentric point (0.02*1.1, 0.222, 0.02*1.1)
        assert!((g.points[0][0] - 0.022).abs() < 1e-5);
        assert!((g.points[0][1] - 0.222).abs() < 1e-5);
        assert!((g.points[0][2] - 0.022).abs() < 1e-5);
        // Tip scales outward by 1.1x (+0.033 m in Y)
        assert!((g.points[1][1] - 0.255).abs() < 1e-4, "tip y={}", g.points[1][1]);
        assert!((g.lengths[0] - 0.033).abs() < 1e-4, "len={}", g.lengths[0]);
    }

    #[test]
    fn slot_colour_with_assets_falls_back_to_asset_colour_set() {
        let col_hash = crate::meta7a::joaat("eyelashes_brown_medium_000");
        let curve = [[0.0, 0.0], [0.1, 0.1], [0.2, 0.2], [0.3, 0.3], [0.4, 0.4], [0.5, 0.5], [0.6, 0.6], [0.7, 0.7], [0.8, 0.8], [1.0, 1.0]];
        let tables_json = serde_json::json!({
            "colour_ramps": {
                "Lash_Brown": { "colours": [[0.1, 0.06, 0.03], [0.1, 0.06, 0.03], [0.1, 0.06, 0.03], [0.1, 0.06, 0.03]], "curve": curve }
            },
            "colour_sets": {
                "Eyelashes_Brown_Medium_000": {
                    "hash": format!("{col_hash:08x}"),
                    "colours": ["Lash_Brown", "Lash_Brown", "Lash_Brown", "Lash_Brown"]
                }
            }
        });
        let sd = crate::hairtone::StrandData::from_json(&tables_json);
        let guid = 0x6676_c747_80b2_bb9du64;
        let mut sets = crate::hairsets::AssetSets::default();
        sets.sets.insert(format!("{guid:016x}"), crate::hairsets::Sets { colour: col_hash, param: 0 });
        let outfit = crate::pedlook::Outfit {
            id: "o".into(),
            label: "o".into(),
            outfit_type: String::new(),
            body_shape: None,
            body_preset_items: Vec::new(),
            scale: 1.0,
            parts: vec![crate::pedlook::LookPart {
                item: "i".into(),
                state: None,
                drawable: "lashes_test_000_full".into(),
                slot: "lashes".into(),
                strands: true,
                guid: Some(format!("{guid:016x}")),
                tint: None,
                colour: None,
                colour_tag: None,
                hair_preset: None,
                hair_colour_set: None,
                material_map_preset: None,
                layer_set: None,
                preset_colours: Vec::new(),
                preset: None,
                tex_remap: Vec::new(),
                skins: Vec::new(),
                decorations: Vec::new(),
                skin_tone: None,
                skin_overlays: Vec::new(),
                rig_presets: Vec::new(),
                rig_asset_guids: Vec::new(),
                found_by: "test",
                category: Some("83a664e7".into()),
                layer: None,
                hides: Vec::new(),
                hides_sub: Vec::new(),
                hair_state: None,
                skin_from: None,
                state_guids: Vec::new(),
            }],
            strand_colours: Vec::new(),
            strand_colour_families: Vec::new(),
            unresolved: Vec::new(),
            not_shown: Vec::new(),
            variations: Vec::new(),
        };
        assert!(slot_colour(&outfit, "lashes", Some(&sd), None).is_none());
        let resolved = slot_colour_with_assets(&outfit, "lashes", &sets, Some(&sd), None);
        assert_eq!(resolved.map(|x| x.1), Some(col_hash));
    }

    #[test]
    fn surface_clear_is_skipped_when_capsule_or_box_bounds_are_present() {
        let g = Groom {
            strands: 1,
            points_per_strand: 4,
            points: vec![
                [0.10, 0.0, 0.60],
                [0.10, 0.0, 0.55],
                [0.10, 0.0, 0.50],
                [0.10, 0.0, 0.45],
            ],
            w: vec![0.1; 4],
            roots: Vec::new(),
            lengths: vec![0.15],
            root_uv: vec![[0.5, 0.5]],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.10, 0.0, 0.60]; 2],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.001,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        // Thin choker/strap vertex 1.5 cm inward of the hanging strand with an inward (-X) normal:
        // `(p - v) · n = (0.10 - 0.085) * (-1) = -0.015` (within Surface::DEPTH), which previously
        // yanked the strand horizontally inward to x = 0.083.
        let inward_surface = || {
            Surface::new(&[(
                vec![[0.085, 0.0, 0.50]],
                vec![[-1.0, 0.0, 0.0]],
            )])
        };
        let opts = Options { density: 1.0, max_strands: 0, points: 0, guides: false, settle: true };

        // 1. Capsule bounds present: Surface::clear must NOT run.
        let col_cap = Colliders::shapes(vec![Taper { a: [0.0, 0.0, 0.45], b: [0.0, 0.0, 0.60], ra: 0.05, rb: 0.05 }])
            .with_surface(inward_surface());
        let (prims_cap, _, sum_cap) = piece_with_ribbons(
            &g, "hair_test", &opts, None, None, None, Some(&col_cap), None, None, None, None, json!({"slot": "hair"}),
        );
        assert_eq!(sum_cap["lifted_out_of_body"], 0);
        assert!((prims_cap[0].positions[2][0] - 0.10).abs() < 1e-5, "capsule-bound strand should not be yanked inward");

        // 2. Box bounds present: Surface::clear must NOT run.
        let col_box = Colliders::shapes(Vec::new())
            .with_boxes(vec![Cuboid {
                centre: [0.0, 0.0, 0.50],
                axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                half: [0.05, 0.05, 0.08],
            }])
            .with_surface(inward_surface());
        let (prims_box, _, sum_box) = piece_with_ribbons(
            &g, "hair_test", &opts, None, None, None, Some(&col_box), None, None, None, None, json!({"slot": "hair"}),
        );
        assert_eq!(sum_box["lifted_out_of_body"], 0);
        assert!((prims_box[0].positions[2][0] - 0.10).abs() < 1e-5, "box-bound strand should not be yanked inward");

        // 3. Point-only Colliders (no capsule/box bounds) on scalp hair: Surface::clear still applies.
        let col_pts = Colliders::new(&[]).with_surface(inward_surface());
        let (_, _, sum_pts) = piece_with_ribbons(
            &g, "hair_test", &opts, None, None, None, Some(&col_pts), None, None, None, None, json!({"slot": "hair"}),
        );
        assert_eq!(sum_pts["lifted_out_of_body"], 1);
    }

    #[test]
    fn surface_clear_is_never_run_on_facial_grooms() {
        let g = Groom {
            strands: 1,
            points_per_strand: 3,
            points: vec![
                [0.03, -0.09, 0.65],
                [0.03, -0.095, 0.65],
                [0.03, -0.10, 0.65],
            ],
            w: vec![0.1; 3],
            roots: Vec::new(),
            lengths: vec![0.01],
            root_uv: vec![[0.5, 0.5]],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.03, -0.09, 0.65]; 2],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0005,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let accessory_surface = Surface::new(&[(
            vec![[0.03, -0.105, 0.65]],
            vec![[0.0, -1.0, 0.0]],
        )]);
        let col_pts = Colliders::new(&[]).with_surface(accessory_surface);
        let opts = Options { density: 1.0, max_strands: 0, points: 0, guides: false, settle: true };

        for (piece_name, ex) in [
            ("brows_001", json!({"slot": "brows"})),
            ("lashes_001", json!({"slot": "lashes"})),
            ("beard_001", json!({"slot": "beard"})),
            ("brows_by_name_only", json!({})),
            ("lashes_by_name_only", json!({})),
            ("beard_by_name_only", json!({})),
        ] {
            let (prims, _, sum) = piece_with_ribbons(
                &g, piece_name, &opts, None, None, None, Some(&col_pts), None, None, None, None, ex,
            );
            assert_eq!(sum["lifted_out_of_body"], 0, "facial groom {piece_name} must never be cleared");
            assert!(
                (prims[0].positions[2][1] - (-0.10)).abs() < 1e-5,
                "facial groom {piece_name} tip moved unexpectedly: {:?}",
                prims[0].positions[2]
            );
        }
    }

    #[test]
    fn hair_piece_meta_and_export_log_cover_presets_palette_and_linear_rgb() {
        use crate::hairtone::{HairColourOverride, StrandData};
        use crate::shops::ShopCatalog;

        let dye_hash = crate::meta7a::joaat("Blonde_Golden_000");
        let strand_data = StrandData::from_json(&json!({
            "colour_ramps": {
                "Blonde_Golden_000": {
                    "colours": [[0.40, 0.25, 0.08], [0.55, 0.38, 0.14], [0.65, 0.48, 0.20], [0.75, 0.58, 0.28]],
                    "curve": [[0.0, 0.0], [1.0, 1.0]]
                }
            },
            "colour_sets": {
                "Blonde_Golden_000": {
                    "hash": format!("{dye_hash:08x}"),
                    "colours": ["Blonde_Golden_000", "Blonde_Golden_000", "Blonde_Golden_000", "Blonde_Golden_000"]
                }
            }
        }));
        let tmp_work = std::env::temp_dir().join(format!("sixng_test_hair_meta_{}", std::process::id()));
        let idx_dir = tmp_work.join("index");
        let _ = std::fs::create_dir_all(&idx_dir);
        let shop_json = json!({
            "version": crate::shops::VERSION,
            "has_stores": true,
            "items": [{
                "id": "11223344",
                "id_hash": 0x1122_3344u32,
                "kind": "barbershop",
                "label": "Layered Waves",
                "label_hash": "a1b2c3d4",
                "slot": "Hair",
                "category": "hair",
                "fit": "female",
                "drawable": "hairwaves_fr1_001_full",
                "price": 150
            }],
            "hair_dyes": [{
                "id": "55667788",
                "id_hash": 0x5566_7788u32,
                "label": "Golden Blonde",
                "category": "hair",
                "colour_set": format!("{dye_hash:08x}"),
                "price": 50
            }]
        });
        std::fs::write(idx_dir.join("shops_v1.json"), serde_json::to_vec(&shop_json).unwrap()).unwrap();
        let shops = ShopCatalog::load(&tmp_work).expect("load synthetic ShopCatalog");
        let _ = std::fs::remove_dir_all(&tmp_work);

        // 1. Default colour set resolved via shops + strand_data
        let ramps = strand_data.colour_set(dye_hash).unwrap().clone();
        let hc = HairColour::Set(Box::new(ramps));
        let meta = resolve_piece_meta(
            "hairwaves_fr1_001_full",
            Some("11223344"),
            Some("aabbccdd"),
            Some((&hc, dye_hash)),
            None,
            Some(&shops),
            Some(&strand_data),
        );
        assert_eq!(meta.hairstyle_name.as_deref(), Some("Layered Waves"));
        assert_eq!(meta.colour_name.as_deref(), Some("Golden Blonde"));
        assert_eq!(meta.colour_set_hash.as_deref(), Some(format!("{dye_hash:08x}").as_str()));
        assert_eq!(meta.hair_preset_hash.as_deref(), Some("aabbccdd"));
        assert!(meta.colour_palette_index.is_none());
        let rl = meta.root_linear.unwrap();
        let tl = meta.tip_linear.unwrap();
        let exp_rl = hc.at(0, 0.0);
        let exp_tl = hc.at(0, 1.0);
        assert!((rl[0] - exp_rl[0]).abs() < 1e-4 && (tl[0] - exp_tl[0]).abs() < 1e-4, "rl={rl:?} tl={tl:?}");
        assert!(tl[0] > rl[0], "tip should be brighter than root");

        let mut ex = json!({"slot": "hair", "placeholder": "hairwaves_fr1_001_full"});
        apply_piece_meta_to_json(&mut ex, &meta);
        assert_eq!(ex["hairstyle_name"], "Layered Waves");
        assert_eq!(ex["colour_name"], "Golden Blonde");
        assert_eq!(ex["hair_preset"], "aabbccdd");
        assert_eq!(ex["colour_set"], format!("{dye_hash:08x}"));

        // 2. Palette RGB override carries palette_index + exact sRGB swatch + linear RGB
        let ov = HairColourOverride::Rgb {
            srgb: [220, 40, 80],
            name: "Palette #12".into(),
            palette_index: Some(12),
        };
        let ov_ramps = crate::hairtone::override_strand_ramps(&ov, Some(&strand_data), None).unwrap();
        let ov_hc = HairColour::Set(Box::new(ov_ramps));
        let meta_ov = resolve_piece_meta(
            "hairwaves_fr1_001_full",
            None,
            None,
            Some((&ov_hc, ov.hash_or_zero())),
            Some(&ov),
            Some(&shops),
            Some(&strand_data),
        );
        assert_eq!(meta_ov.hairstyle_name.as_deref(), Some("Layered Waves"));
        assert_eq!(meta_ov.colour_name.as_deref(), Some("Palette #12"));
        assert_eq!(meta_ov.colour_palette_index, Some(12));
        assert_eq!(meta_ov.swatch_srgb, Some([220, 40, 80]));
        assert!(meta_ov.root_linear.unwrap()[0] > 0.45 && meta_ov.tip_linear.unwrap()[0] > meta_ov.root_linear.unwrap()[0]);

        let mut piece_sum = json!({"name": "hair_1", "slot": "hair", "placeholder": "hairwaves_fr1_001_full"});
        apply_piece_meta_to_json(&mut piece_sum, &meta_ov);
        let rep = json!({
            "format": "curves",
            "file": "char.hair.glb",
            "abc_file": "char.hair.abc",
            "pieces": [piece_sum],
        });
        let log = format_hair_export_log("test_char", &rep);
        assert!(log.contains("hairstyle=\"Layered Waves\""), "{log}");
        assert!(log.contains("colour=\"Palette #12\""), "{log}");
        assert!(log.contains("palette_index=12"), "{log}");
        assert!(log.contains("swatch=#dc2850"), "{log}");
        assert!(log.contains("root_linear="), "{log}");
    }

    #[test]
    fn hair_colour_override_propagates_identically_to_curves_ribbons_tubes_and_alembic() {
        let g = Groom {
            strands: 1,
            points_per_strand: 3,
            points: vec![[0.0, 0.0, 0.80], [0.0, -0.02, 0.78], [0.0, -0.04, 0.75]],
            w: vec![0.1; 3],
            roots: Vec::new(),
            lengths: vec![0.06],
            root_uv: vec![[0.5, 0.5]],
            bones: Vec::new(),
            skin_bones: Vec::new(),
            skin_weights: Vec::new(),
            root_box: [[0.0, 0.0, 0.80]; 2],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.001,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            sim: None,
        };
        let ov = crate::hairtone::HairColourOverride::Rgb {
            srgb: [200, 64, 32],
            name: "Crimson Test".into(),
            palette_index: Some(7),
        };
        let ramps = crate::hairtone::override_strand_ramps(&ov, None, None).unwrap();
        let hc = HairColour::Set(Box::new(ramps));
        let expected_pts = [hc.at(0, 0.0), hc.at(0, 0.5), hc.at(0, 1.0)];
        let opts = Options { density: 1.0, max_strands: 0, points: 0, guides: false, settle: false };
        let meta = resolve_piece_meta("hair_test_001", None, None, Some((&hc, 0)), Some(&ov), None, None);

        for style in [HairMeshStyle::Ribbons, HairMeshStyle::Crossed, HairMeshStyle::Tubes(4)] {
            let mut ex = json!({"slot": "hair", "placeholder": "hair_test_001"});
            apply_piece_meta_to_json(&mut ex, &meta);
            let ro = RibbonOptions {
                half_width_m: Some(0.001),
                style,
                max_triangles: 0,
                skeleton: &[],
                fallback_bones: &[],
                skeleton_has_pose: false,
            };
            let (prims, rprim, _) = piece_with_ribbons(
                &g, "hair_0", &opts, Some(&hc), None, None, None, None, None, None, Some(&ro), ex,
            );
            // 1. Curves COLOR_0 matches override linear RGB root-to-tip
            assert_eq!(prims[0].colour.len(), 3);
            for (j, c) in prims[0].colour.iter().enumerate() {
                let exp = expected_pts[j];
                assert!(
                    (c[0] - exp[0]).abs() < 1e-4 && (c[1] - exp[1]).abs() < 1e-4 && (c[2] - exp[2]).abs() < 1e-4,
                    "curve pt {j} mismatch: got {c:?} vs {exp:?}"
                );
            }
            // 2. Ribbons / Crossed / Tubes COLOR_0 (`TriPrim::tint`, u8 normalized) matches override linear RGB root-to-tip
            let rp = rprim.expect("expected polygon prim");
            let rc = rp.tint.as_ref().expect("expected ribbon linear COLOR_0 tint");
            assert!(!rc.is_empty());
            let min_r = expected_pts.iter().map(|e| e[0]).fold(f32::INFINITY, f32::min);
            let max_r = expected_pts.iter().map(|e| e[0]).fold(0.0f32, f32::max);
            for c in rc {
                let r = c[0] as f32 / 255.0;
                assert!(
                    r >= min_r - 0.01 && r <= max_r + 0.01,
                    "ribbon red {r} out of expected linear range [{min_r}, {max_r}]"
                );
            }
            // First ribbon ring matches root colour closely
            let r0 = rc[0];
            assert!(
                (r0[0] as f32 / 255.0 - expected_pts[0][0]).abs() < 0.01
                    && (r0[1] as f32 / 255.0 - expected_pts[0][1]).abs() < 0.01
                    && (r0[2] as f32 / 255.0 - expected_pts[0][2]).abs() < 0.01,
                "ribbon root color mismatch: got {r0:?} vs {:?}",
                expected_pts[0]
            );
            // 3. Curves & ribbon GLB carry metadata cleanly; Alembic compiles cleanly
            let curve_glb = crate::gltf::strands_glb("test", &prims, json!({"pieces": [prims[0].extras.clone()]}));
            let (cdoc, _) = glb_parts(&curve_glb).unwrap();
            assert_eq!(cdoc["meshes"][0]["extras"]["colour_name"], "Crimson Test");
            assert_eq!(cdoc["meshes"][0]["extras"]["colour_palette_index"], 7);
            let mesh_glb = ribbons_glb_with_style("test", vec![rp], &[], style, json!({"pieces": [prims[0].extras.clone()]}));
            let (mdoc, _) = glb_parts(&mesh_glb).unwrap();
            assert_eq!(mdoc["scenes"][0]["extras"]["pieces"][0]["colour_name"], "Crimson Test");
            let abc = crate::alembic::strands_abc("test", &prims);
            assert_eq!(&abc[..5], b"Ogawa");
        }
    }

    #[test]
    fn multi_set_braid_respects_max_strands_ribbon_budget_and_u16_cards() {
        let guide_k = 4usize;
        let pts: Vec<[f32; 3]> = [(0.0f32, 0.0), (0.04, 0.0), (0.0, 0.04)]
            .into_iter()
            .flat_map(|(x, y)| (0..guide_k).map(move |j| [x, y, 0.04 * j as f32]))
            .collect();
        let pack = |x: u32, y: u32, z: u32| (x & 1023) | ((y & 1023) << 10) | ((z & 4095) << 20);
        let samples: Vec<u32> = (0..12u32).map(|i| pack(if i % 2 == 0 { 900 } else { 124 }, 512, i * 4095 / 11)).collect();
        let st = crate::groom::Style { lo: [-0.008, -0.008], hi: [0.008, 0.008], samples };
        let mut head = vec![0u8; 0xC0];
        head[0x54] = 1; // 1 shape per set -> 3 sets (braid plaits)
        let g = Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: guide_k,
            points: pts,
            w: vec![0.0; 3 * guide_k],
            roots: vec![[0, 1, 2]],
            lengths: vec![0.12; 3],
            root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[40, 0, 0, 0]],
            width: 0.0005,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 5,
            length_var: [0.0, 1.0],
            head,
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![st.clone(), st.clone(), st],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![[128; 4]; 3],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        assert_eq!(g.stored_strands(), 40);
        assert_eq!(g.grown_strands(), 120);
        assert_eq!(g.grown_points(), 12);

        // 1. max_strands caps total emitted strands (after shape_sets multiplication).
        let opts_cap = Options { density: 1.0, max_strands: 30, points: 0, guides: false, settle: false };
        assert!((share(&g, &opts_cap) - 0.25).abs() < 1e-5);
        let (prims, _, summary) = piece_with_ribbons(&g, "braid", &opts_cap, None, None, None, None, None, None, None, None, json!({"slot": "hair"}));
        assert_eq!(prims[0].k, 12);
        let written = summary["written"].as_u64().unwrap() as usize;
        assert!(written <= 30 && written >= 24, "expected written <= 30 (respecting shape_sets=3), got {written}");
        assert_eq!(summary["stored"].as_u64(), Some(120));
        assert_eq!(summary["points_per_strand"].as_u64(), Some(12));

        // 2. Cards mode produces u16-safe cards from the expanded 12-point braided coat.
        let ro_cards = RibbonOptions {
            half_width_m: None,
            style: HairMeshStyle::Cards,
            max_triangles: 0,
            skeleton: &[],
            fallback_bones: &[],
            skeleton_has_pose: false,
        };
        let opts_cards = Options { density: 1.0, max_strands: 0, points: 0, guides: false, settle: false };
        let (_, rprim, csum) = piece_with_ribbons(&g, "braid_cards", &opts_cards, None, None, None, None, None, None, None, Some(&ro_cards), json!({"slot": "hair"}));
        let rp = rprim.expect("expected card mesh");
        assert!(!rp.positions.is_empty() && rp.positions.len() < 65_535, "cards must stay u16-safe");
        assert!(csum["cards"].as_u64().unwrap_or(0) > 0);
    }
}
