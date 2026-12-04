//! Standalone clothing skins: default wardrobe textures, normal maps,
//! material asset ids, tints, and garment presets for ped clothing drawables
//! whose own shader slots bind only the engine's 1x1 white placeholder
//! (`5d7a3a87cc19967d`).
//!
//! Several hundred `ped_standard_muv*` clothing and accessory drawables in
//! `packs.rpf` bind `5d7a3a87cc19967d` in `speculartex`, `bumptex`, and
//! `speculartex2`, expecting their real textures to be supplied by a wardrobe
//! item (`f795e8ba`). Those items live in two places in `packs.rpf`:
//! * The master PSO wardrobe catalog (`f795e8ba` items inside PSO files —
//!   covering player / shop / unowned clothing drawables that no NPC wears).
//! * NPC `0x7a` meta wardrobe resources (`f795e8ba` items per ped model).
//!
//! Each item's `States` (`37e52277`) carries an `Asset` (`147fdab5`) with
//! `Drawable` (`asset_id` of the drawable name), `Albedo`, `Normal`, and
//! `Material` (`skinspec`), while colour variants inherit `Drawable`,
//! `Normal`, and `Material` up their `TemplateName` (`080eec39`) chain and
//! override `Albedo`, `GarmentPreset`, `Palette`/`Tint0..2`, or flat colour
//! (`46d26d93`).
//!
//! Built once from the `packs.rpf` index on first use and cached as
//! `<work>/index/cloth_skins.json`.

use crate::meta7a::{field_name, joaat, Meta};
use crate::resource::Resource;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

const CACHE_VERSION: u32 = 1;
/// Wardrobe item struct (`f795e8ba`).
const ITEM: u32 = 0xf795_e8ba;
/// Base state name (`joaat("base")` / `0x44e2_1c90`).
const STATE_BASE: u32 = 0x44e2_1c90;
/// `ped_tint_generic_clean`: base-template placeholder palette whose `[0,0,0]`
/// rows mean unset rather than row 0.
const PALETTE_GENERIC_CLEAN: u32 = 0xa7c8_d8e0;

/// Built-in 1x1 white default texture (`5d7a3a87cc19967d`) and shared dummy
/// clothing/detail maps that are not real garment albedos.
pub fn is_placeholder_albedo(h: u64) -> bool {
    matches!(
        h,
        0 | 0x5d7a_3a87_cc19_967d | 0x2e67_9672_2388_9f9d | 0xd228_8f45_8ac8_c7e2
    )
}

/// Built-in 1x1 white default texture and shared dummy normal map.
pub fn is_placeholder_normal(h: u64) -> bool {
    matches!(h, 0 | 0x5d7a_3a87_cc19_967d | 0x13b3_a5b9_16ac_7f30)
}

/// True when a DXGI format code is sRGB (ready-painted colour texture rather
/// than a linear shade/tint-mask data map).
pub fn is_srgb_format(dxgi_format: u32) -> bool {
    matches!(dxgi_format, 29 | 72 | 75 | 78 | 91 | 99)
}

fn default_rows() -> [u8; 3] {
    [255; 3]
}

/// Resolved standalone clothing skin / variant for a drawable GUID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClothSkin {
    /// Stored `.ttpf` albedo, shade, or 3-channel tint-mask texture hash (`0` on
    /// `GarmentPreset` items whose `Asset.Albedo` is the shared dummy texture
    /// and whose fabric shade lives in `spec` / `spec2`).
    #[serde(default)]
    pub albedo: u64,
    /// Stored `.ttpf` normal map texture hash (`0` if none).
    #[serde(default)]
    pub normal: u64,
    /// Wardrobe `Asset.Material` GUID (`0` if none).
    #[serde(default)]
    pub material: u64,
    /// Stored `.ttpf` `speculartex` (`c6f46e79`) resolved from `material` via
    /// `skinspec` (`0` if none).
    #[serde(default)]
    pub spec: u64,
    /// Stored `.ttpf` `speculartex2` (`739e3d0d`) resolved from `material` via
    /// `skinspec` (`0` if none).
    #[serde(default)]
    pub spec2: u64,
    /// Layered-material `GarmentPreset` hash (`0` if none; resolves via `fabric`).
    #[serde(default)]
    pub preset: u32,
    /// Tint palette hash (`0` if none).
    #[serde(default)]
    pub palette: u32,
    /// Tint palette rows `[r0, r1, r2]` (`255` = off).
    #[serde(default = "default_rows")]
    pub rows: [u8; 3],
    /// Stored flat sRGB colour `[r, g, b]` from state field `46d26d93`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flat_colour: Option<[u8; 3]>,
    /// True when `albedo` is a ready-painted sRGB texture (`is_srgb_format`)
    /// rather than a linear shade or 3-channel tint mask.
    #[serde(default)]
    pub srgb_painted: bool,
    /// Wardrobe item `KitName` hash that produced this skin.
    #[serde(default)]
    pub kit: u32,
    /// True when sourced from a PSO wardrobe catalog (`false` = NPC `0x7a`).
    #[serde(default)]
    pub from_pso: bool,
}

impl ClothSkin {
    /// True when this skin carries an active tint palette + row 0.
    pub fn has_tint(&self) -> bool {
        self.palette != 0 && self.rows[0] != 255
    }
}

/// Cached standalone clothing skins indexed by drawable `asset_id` GUID.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ClothSkins {
    pub version: u32,
    /// `meta7a::asset_id(drawable_name)` -> best standalone [`ClothSkin`].
    pub by_guid: BTreeMap<u64, ClothSkin>,
}

impl ClothSkins {
    /// Look up the best standalone clothing skin for `drawable_name` (case-insensitive,
    /// also checking `<name>_full` when `_full` is omitted).
    pub fn of_drawable(&self, drawable_name: &str) -> Option<&ClothSkin> {
        let low = drawable_name.trim().to_ascii_lowercase();
        if low.is_empty() {
            return None;
        }
        let aid = crate::meta7a::asset_id(&low);
        if let Some(s) = self.by_guid.get(&aid) {
            return Some(s);
        }
        if !low.ends_with("_full") {
            let full_id = crate::meta7a::asset_id(&format!("{low}_full"));
            if let Some(s) = self.by_guid.get(&full_id) {
                return Some(s);
            }
        }
        None
    }
}

/// Raw fields extracted from one `f795e8ba` wardrobe item before `TemplateName`
/// inheritance is resolved.
#[derive(Debug, Clone)]
pub(crate) struct RawItem {
    kit: u32,
    template: u32,
    preset: u32,
    palette: u32,
    rows: [u8; 3],
    drawable: u64,
    albedo: u64,
    normal: u64,
    material: u64,
    flat_colour: Option<[u8; 3]>,
}

fn hex64(v: &Value) -> u64 {
    v.as_str()
        .and_then(|s| u64::from_str_radix(s.trim(), 16).ok())
        .unwrap_or(0)
}

fn u32_val(v: &Value) -> u32 {
    v.as_u64().unwrap_or(0) as u32
}

fn u8_val(v: &Value, default: u8) -> u8 {
    v.as_u64().map(|x| x as u8).unwrap_or(default)
}

struct FieldKeys {
    kit: String,
    template: String,
    preset: String,
    palette: String,
    t0: String,
    t1: String,
    t2: String,
    states: String,
    state_name: String,
    asset: String,
    drawable: String,
    albedo: String,
    normal: String,
    material: String,
    colour: String,
}

impl FieldKeys {
    fn new() -> Self {
        Self {
            kit: field_name(0x6512_1749),
            template: field_name(0x080e_ec39),
            preset: field_name(0xe13e_baf8),
            palette: field_name(0x5ecf_9331),
            t0: field_name(0xc4d7_5d79),
            t1: field_name(0xf4fb_3dec),
            t2: field_name(0xab5d_2a85),
            states: field_name(0xebac_f18c),
            state_name: field_name(0x3ead_dcd7),
            asset: field_name(0xe7cb_9e1b),
            drawable: field_name(0x41ac_f8eb),
            albedo: field_name(0xead7_33fc),
            normal: field_name(0xd689_b17f),
            material: field_name(crate::names::joaat_exact("Material")),
            colour: field_name(0x46d2_6d93),
        }
    }
}

fn parse_raw_item(v: &Value, k: &FieldKeys) -> Option<RawItem> {
    let kit = u32_val(&v[k.kit.as_str()]);
    let template = u32_val(&v[k.template.as_str()]);
    let preset = u32_val(&v[k.preset.as_str()]);
    let palette = u32_val(&v[k.palette.as_str()]);
    let rows = [
        u8_val(&v[k.t0.as_str()], 255),
        u8_val(&v[k.t1.as_str()], 255),
        u8_val(&v[k.t2.as_str()], 255),
    ];

    let mut drawable = 0u64;
    let mut albedo = 0u64;
    let mut normal = 0u64;
    let mut material = 0u64;
    let mut flat_colour = None;

    if let Some(states) = v[k.states.as_str()].as_array() {
        // Prefer the base state (`0x44e2_1c90`), then fall back to remaining states.
        let mut order: Vec<usize> = Vec::with_capacity(states.len());
        for (i, st) in states.iter().enumerate() {
            if u32_val(&st[k.state_name.as_str()]) == STATE_BASE {
                order.push(i);
            }
        }
        for i in 0..states.len() {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        for i in order {
            let st = &states[i];
            let a = &st[k.asset.as_str()];
            if drawable == 0 {
                drawable = hex64(&a[k.drawable.as_str()]);
            }
            if is_placeholder_albedo(albedo) {
                let cand = hex64(&a[k.albedo.as_str()]);
                if !is_placeholder_albedo(cand) {
                    albedo = cand;
                }
            }
            if is_placeholder_normal(normal) {
                let cand = hex64(&a[k.normal.as_str()]);
                if !is_placeholder_normal(cand) {
                    normal = cand;
                }
            }
            if material == 0 {
                material = hex64(&a[k.material.as_str()]);
            }
            if flat_colour.is_none() {
                let c = u32_val(&st[k.colour.as_str()]);
                if c != 0 {
                    let b = c.to_be_bytes();
                    flat_colour = Some([b[1], b[2], b[3]]);
                }
            }
        }
    }

    if kit == 0 && drawable == 0 && is_placeholder_albedo(albedo) {
        return None;
    }
    Some(RawItem {
        kit,
        template,
        preset,
        palette,
        rows,
        drawable,
        albedo,
        normal,
        material,
        flat_colour,
    })
}

/// Extract all `f795e8ba` items from a parsed `Meta` (either a `0x7a` resource
/// or a PSO via `Pso::meta()`).
fn items_from_meta(m: &Meta, k: &FieldKeys) -> Vec<RawItem> {
    let offs = m.objects(ITEM);
    if offs.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(offs.len());
    for o in offs {
        if let Some(v) = m.object(ITEM, o, 4) {
            if let Some(raw) = parse_raw_item(&v, k) {
                out.push(raw);
            }
        }
    }
    out
}

/// Resolve `TemplateName` inheritance within one catalog/wardrobe file and emit
/// `(drawable_guid, ClothSkin)` candidates that carry at least one stored
/// texture (`albedo`, `spec`, or `normal`).
///
/// * `tex_info(hash)` returns `Some(is_srgb)` when `hash` exists in a retail
///   `.ttpf` store, or `None` when absent.
/// * `mat_specs(material_guid)` returns `Some([spec, spec2])` from `skinspec`
///   material records.
pub(crate) fn resolve_items(
    items: &[RawItem],
    from_pso: bool,
    allowed_guids: Option<&HashSet<u64>>,
    tex_info: impl Fn(u64) -> Option<bool>,
    mat_specs: impl Fn(u64) -> Option<[u64; 2]>,
) -> Vec<(u64, ClothSkin)> {
    let mut by_kit: HashMap<u32, usize> = HashMap::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        if it.kit != 0 {
            by_kit.entry(it.kit).or_insert(i);
        }
    }

    let mut out = Vec::new();
    for it in items {
        let mut drawable = it.drawable;
        let mut albedo = if !is_placeholder_albedo(it.albedo) && tex_info(it.albedo).is_some() {
            it.albedo
        } else {
            0
        };
        let mut normal = if !is_placeholder_normal(it.normal) && tex_info(it.normal).is_some() {
            it.normal
        } else {
            0
        };
        let mut material = it.material;
        let mut preset = it.preset;
        let mut flat_colour = it.flat_colour;

        // Resolve tint along the chain: skip `[255,255,255]` (inherit) and
        // `[0,0,0]` on unset (`0`) or `ped_tint_generic_clean` (`a7c8d8e0`),
        // keeping `[0,0,0]` when an item names an explicit non-placeholder palette.
        let mut tint: Option<(u32, [u8; 3])> = None;
        let consider_tint = |pal: u32, rows: [u8; 3], slot: &mut Option<(u32, [u8; 3])>| {
            if slot.is_some() || rows == [255; 3] {
                return;
            }
            if rows == [0; 3] && (pal == 0 || pal == PALETTE_GENERIC_CLEAN) {
                return;
            }
            let resolved_pal = if pal == 0 {
                joaat(crate::pedtint::DEFAULT_PALETTE)
            } else {
                pal
            };
            *slot = Some((resolved_pal, rows));
        };
        consider_tint(it.palette, it.rows, &mut tint);

        let mut cur = it.template;
        let mut seen = [0u32; 6];
        let mut depth = 0usize;
        while cur != 0 && depth < seen.len() {
            if seen[..depth].contains(&cur) {
                break;
            }
            seen[depth] = cur;
            depth += 1;
            let Some(&pi) = by_kit.get(&cur) else { break };
            let p = &items[pi];
            if drawable == 0 {
                drawable = p.drawable;
            }
            if albedo == 0 && !is_placeholder_albedo(p.albedo) && tex_info(p.albedo).is_some() {
                albedo = p.albedo;
            }
            if normal == 0 && !is_placeholder_normal(p.normal) && tex_info(p.normal).is_some() {
                normal = p.normal;
            }
            if material == 0 {
                material = p.material;
            }
            if preset == 0 {
                preset = p.preset;
            }
            if flat_colour.is_none() {
                flat_colour = p.flat_colour;
            }
            consider_tint(p.palette, p.rows, &mut tint);
            cur = p.template;
        }

        if drawable == 0 {
            continue;
        }
        if let Some(allowed) = allowed_guids {
            if !allowed.contains(&drawable) {
                continue;
            }
        }
        let [raw_spec, raw_spec2] = if material != 0 {
            mat_specs(material).unwrap_or([0, 0])
        } else {
            [0, 0]
        };
        let spec = if raw_spec != 0 && tex_info(raw_spec).is_some() {
            raw_spec
        } else {
            0
        };
        let spec2 = if raw_spec2 != 0 && tex_info(raw_spec2).is_some() {
            raw_spec2
        } else {
            0
        };
        if albedo == 0 && spec == 0 && normal == 0 {
            continue;
        }
        let srgb_painted = albedo != 0 && tex_info(albedo) == Some(true);
        let (palette, rows) = tint.unwrap_or((0, [255; 3]));
        out.push((
            drawable,
            ClothSkin {
                albedo,
                normal,
                material,
                spec,
                spec2,
                preset,
                palette,
                rows,
                flat_colour,
                srgb_painted,
                kit: it.kit,
                from_pso,
            },
        ));
    }
    out
}

/// Visual-fidelity ranking key (higher is better) for selecting the best
/// standalone [`ClothSkin`] among all wardrobe variants of a single drawable.
fn skin_rank(s: &ClothSkin, freq: u32) -> (u8, bool, bool, bool, bool, u32, bool, u64) {
    let explicit_tint = s.has_tint() && s.palette != PALETTE_GENERIC_CLEAN;
    let has_shade = s.albedo != 0 || s.spec != 0;
    let tier = if s.srgb_painted {
        5 // Ready-painted sRGB albedo (renders true colour directly)
    } else if s.preset != 0 && has_shade {
        4 // Layered garment preset (full fabric bake)
    } else if has_shade && explicit_tint {
        3 // Linear 3-channel tint mask with explicit non-placeholder palette
    } else if has_shade && s.flat_colour.is_some() {
        2 // Linear shade map with stored flat RGB colour
    } else if has_shade && s.has_tint() {
        1 // Fallback palette (e.g. generic_clean with non-zero rows)
    } else {
        0 // Raw shade/spec/normal map (still gives real surface detail vs white)
    };
    (
        tier,
        s.albedo != 0 || s.spec != 0,
        s.normal != 0,
        s.spec != 0 || s.spec2 != 0,
        s.from_pso,
        freq,
        s.rows != [0; 3],
        std::cmp::Reverse(if s.albedo != 0 { s.albedo } else { s.spec }).0,
    )
}

/// Choose the highest-ranked standalone skin per drawable GUID from candidate
/// observations (counting frequency of identical skins across wardrobes).
pub(crate) fn select_best(candidates: Vec<(u64, ClothSkin)>) -> BTreeMap<u64, ClothSkin> {
    let mut grouped: HashMap<u64, Vec<(ClothSkin, u32)>> = HashMap::new();
    for (guid, skin) in candidates {
        let list = grouped.entry(guid).or_default();
        if let Some((_, count)) = list.iter_mut().find(|(x, _)| {
            x.albedo == skin.albedo
                && x.normal == skin.normal
                && x.material == skin.material
                && x.spec == skin.spec
                && x.spec2 == skin.spec2
                && x.preset == skin.preset
                && x.palette == skin.palette
                && x.rows == skin.rows
                && x.flat_colour == skin.flat_colour
        }) {
            *count += 1;
        } else {
            list.push((skin, 1));
        }
    }
    let mut by_guid = BTreeMap::new();
    for (guid, mut list) in grouped {
        list.sort_by(|(a, fa), (b, fb)| skin_rank(b, *fb).cmp(&skin_rank(a, *fa)));
        if let Some((best, _)) = list.into_iter().next() {
            by_guid.insert(guid, best);
        }
    }
    by_guid
}

fn build(game_root: &Path, ix: &crate::scan::ArchiveIndex) -> ClothSkins {
    let packs = game_root.join("packs.rpf");
    let set = crate::ttpf::global(game_root);
    let ss = crate::skinspec::get(game_root).ok();
    let keys = FieldKeys::new();

    // Limit to real non-animal, non-head drawables that exist in packs.rpf so
    // the cache stays compact and focused on ped clothing & accessories.
    let allowed_guids: HashSet<u64> = ix
        .entries
        .iter()
        .filter(|e| e.rtype.as_deref() == Some("dr"))
        .filter_map(|e| e.name.as_deref())
        .filter(|n| !crate::outfit::is_animal(n) && !crate::headskin::is_head(n))
        .map(|n| crate::meta7a::asset_id(&n.to_ascii_lowercase()))
        .collect();

    let tex_info = |h: u64| set.get(h).map(|(_, tx)| is_srgb_format(tx.dxgi_format));
    let mat_specs = |m: u64| ss.and_then(|t| t.materials.get(&m).copied());

    let candidates: Vec<(u64, ClothSkin)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a" || e.kind == crate::classify::Kind::Pso)
        .flat_map_iter(|e| {
            if e.kind == crate::classify::Kind::Pso {
                let Ok(data) = crate::scan::read_entry(&packs, e) else {
                    return Vec::new();
                };
                let Some(p) = crate::pso::parse(&data) else {
                    return Vec::new();
                };
                if !p.structs.contains_key(&ITEM) {
                    return Vec::new();
                }
                let raw = items_from_meta(&p.meta(), &keys);
                resolve_items(&raw, true, Some(&allowed_guids), tex_info, mat_specs)
            } else {
                let Ok(r) = Resource::load_meta(&packs, e) else {
                    return Vec::new();
                };
                let Some(m) = Meta::parse(&r) else {
                    return Vec::new();
                };
                let raw = items_from_meta(&m, &keys);
                resolve_items(&raw, false, Some(&allowed_guids), tex_info, mat_specs)
            }
        })
        .collect();

    ClothSkins {
        version: CACHE_VERSION,
        by_guid: select_best(candidates),
    }
}

/// The standalone clothing-skin table (built from the `packs.rpf` index on
/// first use, then cached in `<work>/index/cloth_skins.json`).
pub fn get(game_root: &Path) -> Result<&'static ClothSkins, String> {
    static T: crate::names::WorkCache<ClothSkins> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("cloth_skins.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<ClothSkins>(&b) {
                if t.version == CACHE_VERSION && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| {
            format!(
                "packs.rpf index ({}): {e}; index packs.rpf first",
                ixp.display()
            )
        })?;
        let t = build(game_root, &ix);
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kit: u32, template: u32) -> RawItem {
        RawItem {
            kit,
            template,
            preset: 0,
            palette: 0,
            rows: [255; 3],
            drawable: 0,
            albedo: 0,
            normal: 0,
            material: 0,
            flat_colour: None,
        }
    }

    #[test]
    fn template_inheritance_prefers_srgb_painted_child_and_inherits_normal_and_material() {
        let dr_guid = crate::meta7a::asset_id("sample_mask_mr1_000_full");
        let base_mask = 0x1111_2222_3333_4444u64;
        let painted_srgb = 0x5555_6666_7777_8888u64;
        let normal_map = 0x9999_aaaa_bbbb_ccccu64;
        let mat_guid = 0xdddd_eeee_ffff_0001u64;

        let mut base = raw(0x100, 0);
        base.drawable = dr_guid;
        base.albedo = base_mask;
        base.normal = normal_map;
        base.material = mat_guid;
        base.palette = PALETTE_GENERIC_CLEAN;
        base.rows = [0, 0, 0]; // placeholder unset

        let mut child = raw(0x101, 0x100);
        child.albedo = painted_srgb; // inherits drawable, normal, material from 0x100

        let tex_info = |h: u64| match h {
            x if x == base_mask => Some(false),
            x if x == painted_srgb => Some(true),
            x if x == normal_map => Some(false),
            _ => None,
        };
        let mat_specs = |m: u64| (m == mat_guid).then_some([0, 0]);

        let cands = resolve_items(&[base, child], true, None, tex_info, mat_specs);
        assert_eq!(cands.len(), 2);

        let skins = ClothSkins {
            version: CACHE_VERSION,
            by_guid: select_best(cands),
        };
        let picked = skins.of_drawable("SAMPLE_MASK_MR1_000").expect("should match without _full");
        assert_eq!(picked.albedo, painted_srgb);
        assert!(picked.srgb_painted);
        assert_eq!(picked.normal, normal_map);
        assert_eq!(picked.material, mat_guid);
        assert_eq!(picked.kit, 0x101);
        assert!(picked.from_pso);
    }

    #[test]
    fn explicit_non_placeholder_palette_keeps_row_zero_and_ranks_above_uncolored_base() {
        let dr_guid = crate::meta7a::asset_id("sample_paws_mr1_000_full");
        let mask_tex = 0xaaaa_1111_2222_3333u64;
        let norm_tex = 0xbbbb_1111_2222_3333u64;
        let vibrant_pal = joaat("ped_tint_garment_vibrant");

        let mut tmpl = raw(0x200, 0);
        tmpl.drawable = dr_guid;
        tmpl.albedo = mask_tex;
        tmpl.normal = norm_tex;
        tmpl.palette = PALETTE_GENERIC_CLEAN;
        tmpl.rows = [0, 0, 0];

        let mut black_variant = raw(0x201, 0x200);
        black_variant.palette = vibrant_pal;
        black_variant.rows = [0, 0, 0]; // explicit row 0 = black on non-placeholder palette!

        let tex_info = |h: u64| (h == mask_tex || h == norm_tex).then_some(false);
        let cands = resolve_items(&[tmpl, black_variant], false, None, tex_info, |_| None);
        let best = select_best(cands);
        let picked = best.get(&dr_guid).expect("resolved");
        assert_eq!(picked.palette, vibrant_pal);
        assert_eq!(picked.rows, [0, 0, 0]);
        assert!(picked.has_tint());
        assert_eq!(picked.normal, norm_tex);
        assert!(!picked.srgb_painted);
    }

    #[test]
    fn skips_placeholder_textures_and_ranks_preset_above_tint_above_flat() {
        let dr_guid = crate::meta7a::asset_id("sample_item_fr1_001_full");
        let real_tex = 0x1234_5678_9abc_def0u64;

        let mut placeholder_only = raw(0x300, 0);
        placeholder_only.drawable = dr_guid;
        placeholder_only.albedo = 0x5d7a_3a87_cc19_967d; // built-in 1x1 white
        placeholder_only.normal = 0x13b3_a5b9_16ac_7f30; // dummy normal

        let mut flat_item = raw(0x301, 0);
        flat_item.drawable = dr_guid;
        flat_item.albedo = real_tex;
        flat_item.flat_colour = Some([180, 90, 40]);

        let mut preset_item = raw(0x302, 0);
        preset_item.drawable = dr_guid;
        preset_item.albedo = real_tex;
        preset_item.preset = 0x1122_3344;

        let tex_info = |h: u64| (h == real_tex || h == 0x5d7a_3a87_cc19_967d).then_some(false);
        let cands = resolve_items(&[placeholder_only, flat_item, preset_item], false, None, tex_info, |_| None);
        assert_eq!(cands.len(), 2, "placeholder-only item must be skipped");
        let best = select_best(cands);
        let picked = best.get(&dr_guid).unwrap();
        assert_eq!(picked.preset, 0x1122_3344);
        assert_eq!(picked.kit, 0x302);
    }

    #[test]
    fn garment_preset_with_dummy_albedo_resolves_material_spec_and_normal() {
        let dr_guid = crate::meta7a::asset_id("sample_muv_mask_mr1_012_full");
        let mat_guid = 0x4444_5555_6666_7777u64;
        let spec_tex = 0x8888_1111_2222_3333u64;
        let spec2_tex = 0x9999_1111_2222_3333u64;
        let norm_tex = 0xaaaa_bbbb_cccc_ddddu64;

        let mut base = raw(0x400, 0);
        base.drawable = dr_guid;
        base.albedo = 0x2e67_9672_2388_9f9d; // shared dummy albedo
        base.normal = norm_tex;
        base.material = mat_guid;

        let mut variant = raw(0x401, 0x400);
        variant.preset = 0x5566_7788;

        let tex_info = |h: u64| matches!(h, x if x == spec_tex || x == spec2_tex || x == norm_tex).then_some(false);
        let mat_specs = |m: u64| (m == mat_guid).then_some([spec_tex, spec2_tex]);

        let cands = resolve_items(&[base, variant], true, None, tex_info, mat_specs);
        let best = select_best(cands);
        let picked = best.get(&dr_guid).expect("resolved via material spec + normal");
        assert_eq!(picked.albedo, 0);
        assert_eq!(picked.spec, spec_tex);
        assert_eq!(picked.spec2, spec2_tex);
        assert_eq!(picked.normal, norm_tex);
        assert_eq!(picked.preset, 0x5566_7788);
    }
}
