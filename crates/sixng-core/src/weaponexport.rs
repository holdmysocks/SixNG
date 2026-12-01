//! An assembled weapon as one GLB / OBJ+MTL: base weapon skeleton with all
//! fitted modular parts, shared attachments (`w_at_*`), named retail presets
//! (`8d690ccf`), and layered-material (`matlib`) finishes baked in
//! (`sixng weapon`).
//!
//! Assembly matches the Model Viewer 1:1:
//! - base weapon model (`w_<class>_<make>_<NN>`) supplies the `WAP_*` attach
//!   skeleton; its placeholder shell triangles are dropped once parts mount;
//! - each fitted part (receiver/frame, barrel, stock, magazine, grips, sights,
//!   optics, suppressors, flashlights, rails, etc.) is placed through
//!   [`crate::weapon::place`] (`AAP_<slot>` -> `WAP_<slot>` multi-pass chain);
//! - every `weapon` shader (`e68a4a98`) material receives its resolved
//!   `matlib` layered-material preset colours and `[metallic, roughness]`
//!   surface values (baked to per-texel sRGB albedo + glTF metallic-roughness
//!   PNGs when a `materialid` texture exists, or per-vertex `COLOR_0` +
//!   dominant PBR factors otherwise);
//! - optical glass attachments (`weapon_muv_alpha` `348b6795`,
//!   `standard_alpha_looking_glass` `706a491e`, `standard_looking_glass_tube`
//!   `9a1c2a40`) retain their `KHR_materials_transmission` glTF properties.

use crate::export::{ExportOptions, ExportedItem};
use crate::game::ArchiveInfo;
use crate::gltf::{Joint, Material, NodeGroup, TriPrim};
use crate::matlib;
use crate::meta7a::joaat;
use crate::scan::{ArchiveIndex, Entry};
use crate::weapon::{self, Mat, WeaponBuild, WeaponCatalog};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// User overrides for [`export_weapon`].
#[derive(Clone, Debug, Default)]
pub struct WeaponExportOptions<'a> {
    /// Retail `8d690ccf` preset selector: 0-based index, 8-hex hash, or unique prefix.
    pub preset: Option<&'a str>,
    /// Extra or replacement parts/attachments to mount (part name, stem, hex hash, or substring).
    pub with: &'a [String],
    /// Parts or slot names to omit.
    pub without: &'a [String],
    /// Per-slot layered-material finish overrides: `(slot_hex_or_name, preset_hex)`.
    pub finishes: &'a [(String, String)],
    /// Requested logical LOD tier (`0` = `_hi` LOD 0, `1` = `_mid` LOD 0, `2` = `_mid` LOD 1, `3+` = base).
    pub lod: usize,
}

/// Normalize a weapon or part drawable name to its lowercase stem without `_hi` / `_mid`.
pub fn strip_lod_stem(s: &str) -> String {
    let low = s.trim().to_ascii_lowercase();
    low.strip_suffix("_hi")
        .or_else(|| low.strip_suffix("_mid"))
        .unwrap_or(&low)
        .to_string()
}

/// Parse a CLI `--finish <slot>=<preset>` override string.
pub fn parse_finish_override(spec: &str) -> Result<(String, String)> {
    let (slot, preset) = spec
        .split_once('=')
        .ok_or_else(|| anyhow!("--finish expects <slot>=<preset_hex> (got {spec:?})"))?;
    let slot = slot.trim().to_ascii_lowercase();
    let preset = preset.trim().to_ascii_lowercase();
    if slot.is_empty() || preset.is_empty() {
        bail!("--finish expects non-empty <slot>=<preset_hex> (got {spec:?})");
    }
    Ok((slot, preset))
}

/// Sibling LOD entries for one weapon or weapon-part model stem.
#[derive(Clone, Copy, Default)]
struct StemLods<'x> {
    hi: Option<&'x Entry>,
    mid: Option<&'x Entry>,
    low: Option<&'x Entry>,
}

impl<'x> StemLods<'x> {
    fn update(slot: &mut Option<&'x Entry>, e: &'x Entry) {
        if slot.map_or(true, |x| (e.usize, std::cmp::Reverse(e.off)) > (x.usize, std::cmp::Reverse(x.off))) {
            *slot = Some(e);
        }
    }

    /// Choose `(entry, internal_lod)` for a logical LOD tier (`0` = `_hi`,
    /// `1` = `_mid` LOD 0, `2` = `_mid` LOD 1, `3+` = base/low), falling back
    /// cleanly to `_hi` when a weapon part has no `_mid`/low copy.
    fn pick(&self, lod: usize) -> Option<(&'x Entry, usize)> {
        if self.hi.is_none() && self.mid.is_none() {
            return self.low.map(|e| (e, lod));
        }
        match lod {
            0 => self.hi.map(|e| (e, 0)).or_else(|| self.mid.map(|e| (e, 0))).or_else(|| self.low.map(|e| (e, 0))),
            1 => self.mid.map(|e| (e, 0)).or_else(|| self.low.map(|e| (e, 0))).or_else(|| self.hi.map(|e| (e, 1))),
            2 => self.mid.map(|e| (e, 1)).or_else(|| self.low.map(|e| (e, 0))).or_else(|| self.hi.map(|e| (e, 2))),
            _ => self.low.map(|e| (e, 0)).or_else(|| self.mid.map(|e| (e, 1))).or_else(|| self.hi.map(|e| (e, lod))),
        }
    }

    fn tier_count(&self) -> usize {
        (self.hi.is_some() as usize + if self.mid.is_some() { 2 } else { 0 } + self.low.is_some() as usize).max(1)
    }
}

/// All drawable/fragment stems in `ix` with their sibling LOD entries.
fn stems_by_lod<'x>(ix: &'x ArchiveIndex) -> HashMap<String, StemLods<'x>> {
    let mut out: HashMap<String, StemLods<'x>> = HashMap::new();
    for e in ix.entries.iter().filter(|e| matches!(e.rtype.as_deref(), Some("ft") | Some("dr"))) {
        let Some(n) = e.name.as_deref() else { continue };
        let n = n.to_ascii_lowercase();
        if let Some(stem) = n.strip_suffix("_hi") {
            StemLods::update(&mut out.entry(stem.to_string()).or_default().hi, e);
        } else if let Some(stem) = n.strip_suffix("_mid") {
            StemLods::update(&mut out.entry(stem.to_string()).or_default().mid, e);
        } else {
            StemLods::update(&mut out.entry(n).or_default().low, e);
        }
    }
    out
}

/// Resolve a base weapon query (exact stem, `_hi`/`_mid` name, 8-hex joaat
/// hash, or unique substring) against `stems`.
fn find_weapon_stem<'x>(stems: &HashMap<String, StemLods<'x>>, query: &str) -> Result<(String, StemLods<'x>)> {
    let q = strip_lod_stem(query);
    if q.is_empty() {
        bail!("empty weapon name");
    }
    if let Some(&sl) = stems.get(&q).filter(|_| weapon::is_weapon(&q)) {
        return Ok((q, sl));
    }
    // Try matching by 8-hex joaat hash.
    if q.len() == 8 && q.bytes().all(|b| b.is_ascii_hexdigit()) {
        for (stem, &sl) in stems {
            if weapon::is_weapon(stem) && weapon::model_hash(stem) == q {
                return Ok((stem.clone(), sl));
            }
        }
    }
    // Unique substring match among base weapon stems.
    let mut hits: Vec<(&String, StemLods<'x>)> = stems
        .iter()
        .filter(|(stem, _)| weapon::is_weapon(stem) && stem.contains(&q))
        .map(|(s, &sl)| (s, sl))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(b.0));
    match hits.len() {
        1 => Ok((hits[0].0.clone(), hits[0].1)),
        0 => bail!("no base weapon model matching {query:?} in archive (try `sixng weapon --list`)"),
        _ => {
            let names: Vec<&str> = hits.iter().take(10).map(|h| h.0.as_str()).collect();
            bail!("ambiguous weapon query {query:?}; matches: {}{}", names.join(", "), if hits.len() > 10 { ", ..." } else { "" });
        }
    }
}

/// Resolve a `--preset` query against a weapon family's `8d690ccf` builds.
fn resolve_preset<'a>(builds: &'a [WeaponBuild], query: &str) -> Result<(usize, &'a WeaponBuild)> {
    let q = query.trim().to_ascii_lowercase();
    if builds.is_empty() {
        bail!("this weapon has no retail 8d690ccf presets in weapon_presets.json");
    }
    if let Ok(idx) = q.parse::<usize>() {
        if let Some(b) = builds.get(idx) {
            return Ok((idx, b));
        }
    }
    if let Some((idx, b)) = builds.iter().enumerate().find(|(_, b)| b.preset.eq_ignore_ascii_case(&q)) {
        return Ok((idx, b));
    }
    let prefix_hits: Vec<(usize, &'a WeaponBuild)> = builds
        .iter()
        .enumerate()
        .filter(|(_, b)| b.preset.to_ascii_lowercase().starts_with(&q))
        .collect();
    match prefix_hits.len() {
        1 => Ok(prefix_hits[0]),
        0 => bail!("no preset matching {query:?} (valid indices: 0..{})", builds.len()),
        _ => bail!(
            "ambiguous preset prefix {query:?}: {}",
            prefix_hits.iter().take(8).map(|(i, b)| format!("#{i} {}", b.preset)).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// List all discoverable base weapons in `ix` with LOD counts, part counts,
/// and retail preset counts (`sixng weapon --list`).
pub fn list_weapons(ix: &ArchiveIndex, catalog: Option<&WeaponCatalog>) -> Value {
    let stems = stems_by_lod(ix);
    let mut rows: Vec<Value> = stems
        .iter()
        .filter(|(stem, _)| weapon::is_weapon(stem))
        .map(|(stem, sl)| {
            let base_name = sl.pick(0).and_then(|(e, _)| e.name.as_deref()).unwrap_or(stem.as_str());
            let opts = weapon::weapon_options_for(&ix.entries, base_name, catalog);
            let default_parts = opts.iter().filter(|o| o.default).count();
            let presets = catalog.and_then(|c| c.family(stem)).map_or(0, |f| f.builds.len());
            json!({
                "weapon": stem,
                "model_hash": weapon::model_hash(stem),
                "lods": sl.tier_count(),
                "default_parts": default_parts,
                "total_parts": opts.len(),
                "presets": presets,
            })
        })
        .collect();
    rows.sort_by(|a, b| a["weapon"].as_str().cmp(&b["weapon"].as_str()));
    json!({
        "weapons": rows.len(),
        "items": rows,
    })
}

/// List all parts, attachments, finishes, and retail `8d690ccf` presets for one
/// weapon (`sixng weapon <weapon> --list`).
pub fn list_weapon(
    ix: &ArchiveIndex,
    query: &str,
    catalog: Option<&WeaponCatalog>,
    presets: Option<&matlib::Index>,
) -> Result<Value> {
    let stems = stems_by_lod(ix);
    let (weapon_stem, sl) = find_weapon_stem(&stems, query)?;
    let (base_entry, _) = sl.pick(0).ok_or_else(|| anyhow!("no drawable entry for {weapon_stem}"))?;
    let base_name = base_entry.name.as_deref().unwrap_or(weapon_stem.as_str());
    let opts = weapon::weapon_options_for(&ix.entries, base_name, catalog);
    let fam = catalog.and_then(|c| c.family(&weapon_stem));

    let mut hash_to_stem: HashMap<String, String> = HashMap::new();
    for stem in stems.keys().filter(|s| s.starts_with("w_")) {
        hash_to_stem.entry(weapon::model_hash(stem)).or_insert_with(|| stem.clone());
    }

    let mut model_slot_hex: HashMap<&str, &str> = HashMap::new();
    if let Some(f) = fam {
        for (sh, mhs) in &f.slots {
            for mh in mhs {
                model_slot_hex.entry(mh.as_str()).or_insert(sh.as_str());
            }
        }
    }

    let mut parts_by_group: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for o in &opts {
        let pstem = strip_lod_stem(&o.name);
        let mh = weapon::model_hash(&pstem);
        let slot_hex = model_slot_hex.get(mh.as_str()).copied();
        let fin_info = presets.and_then(|px| px.weapon_finishes(&o.name)).map(|(slot, list)| {
            let options: Vec<Value> = list
                .iter()
                .map(|(var, pr)| {
                    let swatches: Vec<String> = presets
                        .and_then(|px| px.colours(pr))
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|c| format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
                        .collect();
                    json!({"variant": var, "preset": pr, "colours": swatches})
                })
                .collect();
            json!({"slot": slot, "slot_name": matlib::part_type_name(slot), "options": options})
        });
        parts_by_group.entry(o.group.clone()).or_default().push(json!({
            "name": pstem,
            "model_hash": mh,
            "slot_hex": slot_hex,
            "slot_name": slot_hex.and_then(matlib::part_type_name),
            "default": o.default,
            "default_preset": presets.and_then(|px| px.weapon_presets(&o.name).first().cloned()),
            "finishes": fin_info,
        }));
    }

    let builds_json: Vec<Value> = fam
        .map(|f| {
            f.builds
                .iter()
                .enumerate()
                .map(|(idx, b)| {
                    let resolved: Vec<Value> = b
                        .parts
                        .iter()
                        .map(|(slot, mh, fin)| {
                            json!({
                                "slot": slot,
                                "slot_name": matlib::part_type_name(slot),
                                "model_hash": mh,
                                "part": hash_to_stem.get(mh),
                                "finish": fin,
                            })
                        })
                        .collect();
                    json!({
                        "index": idx,
                        "preset": b.preset,
                        "spec": b.spec,
                        "weathering": b.weathering,
                        "pickup": b.pickup,
                        "parts": resolved,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "weapon": weapon_stem,
        "model_hash": weapon::model_hash(&weapon_stem),
        "available_lods": sl.tier_count(),
        "parts_by_slot": parts_by_group,
        "presets": builds_json,
    }))
}

/// Selected weapon part prior to drawable loading and attachment placement.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectedPart {
    stem: String,
    slot_group: String,
    slot_hex: Option<String>,
    finish_override: Option<String>,
}

/// Apply `--without` and `--with` filters to an initial selected part list.
/// A `--with` part sharing `slot_group` with an already-selected part replaces
/// that slot's part; optional attachments in a new slot are appended.
fn apply_part_overrides(
    selected: &mut Vec<SelectedPart>,
    weapon_stem: &str,
    catalog_opts: &[(String, String, Option<String>)], // (stem, slot_group, slot_hex)
    all_w_stems: &[String],
    with: &[String],
    without: &[String],
    warnings: &mut Vec<String>,
) {
    // 1. Remove `--without` matches (by exact stem, model hash, slot group, or substring).
    for q in without {
        let ql = strip_lod_stem(q);
        if ql.is_empty() {
            continue;
        }
        let before = selected.len();
        selected.retain(|p| {
            let mh = weapon::model_hash(&p.stem);
            let slot_name = p.slot_hex.as_deref().and_then(matlib::part_type_name).unwrap_or("");
            !(p.stem == ql
                || mh == ql
                || p.slot_group.eq_ignore_ascii_case(&ql)
                || p.slot_hex.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&ql))
                || slot_name.eq_ignore_ascii_case(&ql)
                || p.stem.contains(&ql))
        });
        if selected.len() == before {
            warnings.push(format!("--without {q:?} matched no equipped part"));
        }
    }

    // 2. Equip or swap `--with` parts.
    for q in with {
        let ql = strip_lod_stem(q);
        if ql.is_empty() {
            continue;
        }
        let found: Option<(String, String, Option<String>)> = catalog_opts
            .iter()
            .find(|(s, _, _)| *s == ql || weapon::model_hash(s) == ql)
            .cloned()
            .or_else(|| {
                let hits: Vec<_> = catalog_opts.iter().filter(|(s, _, _)| s.contains(&ql)).collect();
                (hits.len() == 1).then(|| hits[0].clone())
            })
            .or_else(|| {
                // Allow attaching any shared `w_at_*` or cross-family `w_*` model from the archive.
                let exact = all_w_stems.iter().find(|s| **s == ql || weapon::model_hash(s) == ql);
                let chosen = exact.or_else(|| {
                    let hits: Vec<_> = all_w_stems.iter().filter(|s| s.contains(&ql)).collect();
                    (hits.len() == 1).then(|| hits[0])
                });
                chosen.map(|s| {
                    let group = weapon::part_slot_any(weapon_stem, s).unwrap_or_else(|| s.clone());
                    (s.clone(), group, None)
                })
            });

        let Some((stem, slot_group, slot_hex)) = found else {
            warnings.push(format!("--with {q:?} matched no unique weapon part or attachment"));
            continue;
        };

        if let Some(pos) = selected.iter().position(|p| p.stem == stem) {
            selected[pos].slot_group = slot_group;
            if slot_hex.is_some() {
                selected[pos].slot_hex = slot_hex;
            }
            continue;
        }
        if let Some(pos) = selected.iter().position(|p| p.slot_group == slot_group) {
            let keep_fin = selected[pos].finish_override.clone();
            selected[pos] = SelectedPart { stem, slot_group, slot_hex, finish_override: keep_fin };
        } else {
            selected.push(SelectedPart { stem, slot_group, slot_hex, finish_override: None });
        }
    }
}

fn srgb_to_linear_u8(c: u8) -> u8 {
    let x = c as f32 / 255.0;
    let lin = if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    (lin * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

fn is_weapon_layered_material(m: &Material) -> bool {
    m.name.len() >= 8 && m.name.get(m.name.len() - 8..) == Some("e68a4a98")
        || m.extras.get("shader_hash").and_then(|v| v.as_str()) == Some("e68a4a98")
        || matches!(
            m.extras.get("shader").and_then(|v| v.as_str()),
            Some("weapon" | "weapon_standard" | "weapon_standard_dirt")
        )
}

/// Resolve the finish preset for a weapon part from CLI `--finish` overrides,
/// a retail preset build's finish override, or the part's own `matlib` default.
fn pick_part_finish<'a>(
    part_stem: &str,
    slot_group: &str,
    slot_hex: Option<&str>,
    build_finish: Option<&'a str>,
    cli_finishes: &'a [(String, String)],
    presets: &'a matlib::Index,
) -> Option<String> {
    let offered_slot = presets.weapon_finishes(part_stem).map(|(s, _)| s);
    let effective_slot = offered_slot.or(slot_hex);
    let slot_type_name = effective_slot.and_then(matlib::part_type_name);

    // 1. CLI `--finish <slot>=<preset>` override.
    for (k, pr) in cli_finishes {
        let kl = k.to_ascii_lowercase();
        let matched = effective_slot.is_some_and(|s| s.eq_ignore_ascii_case(&kl))
            || slot_hex.is_some_and(|s| s.eq_ignore_ascii_case(&kl))
            || slot_type_name.is_some_and(|n| n.eq_ignore_ascii_case(&kl))
            || slot_group.eq_ignore_ascii_case(&kl)
            || part_stem.eq_ignore_ascii_case(&kl)
            || kl == "all"
            || kl == "*";
        if matched && presets.colours(pr).is_some() {
            return Some(pr.clone());
        }
    }
    // 2. Retail `8d690ccf` build finish override for this slot.
    if let Some(pr) = build_finish.filter(|pr| presets.colours(pr).is_some()) {
        return Some(pr.to_string());
    }
    // 3. Part's own default weapon preset.
    presets.weapon_presets(part_stem).first().cloned()
}

/// Bake a `matlib` layered-material preset's sub-material colours and
/// `[metallic, roughness]` surface values onto `weapon` (`e68a4a98`) materials
/// and primitives of a part.
///
/// When a material has an exported `materialid` PNG, bakes per-texel sRGB
/// base-colour and glTF metallic-roughness PNGs under `<out_dir>/textures/`
/// and binds them directly on the glTF material. Otherwise writes per-vertex
/// linear RGB + surface code to `COLOR_0` (`prim.tint`) and sets dominant
/// `metallicFactor` / `roughnessFactor` on the material.
/// Ensure optical weapon glass (`weapon_muv_alpha` `348b6795`) carries glTF
/// `KHR_materials_transmission` + `KHR_materials_ior` for external DCCs
/// (Blender, Unreal, Unity).
fn apply_optic_glass_transmission(mats: &mut [Material]) {
    for m in mats.iter_mut() {
        let is_optic_glass = m.name.len() >= 8 && m.name.get(m.name.len() - 8..) == Some("348b6795")
            || m.extras.get("shader_hash").and_then(|v| v.as_str()) == Some("348b6795");
        if is_optic_glass {
            if let Some(o) = m.gltf.as_object_mut() {
                if let Some(exts) = o.entry("extensions").or_insert_with(|| json!({})).as_object_mut() {
                    exts.entry("KHR_materials_transmission")
                        .or_insert_with(|| json!({"transmissionFactor": 0.92}));
                    exts.entry("KHR_materials_ior")
                        .or_insert_with(|| json!({"ior": 1.52}));
                }
            }
        }
    }
}

fn bake_weapon_finish(
    part_stem: &str,
    preset: &str,
    subs: &[Option<[u8; 4]>],
    surf: &[[f32; 2]],
    out_dir: &Path,
    prims: &mut [TriPrim],
    mats: &mut [Material],
) -> Result<bool> {
    let Some(first) = subs.iter().flatten().next().copied() else {
        return Ok(false);
    };
    let matid_hash = format!("{:08x}", joaat("materialid"));
    let tex_dir = out_dir.join("textures");
    let mut baked_any = false;

    for (mi, m) in mats.iter_mut().enumerate() {
        if !is_weapon_layered_material(m) {
            continue;
        }
        baked_any = true;
        let alpha = m.gltf["pbrMetallicRoughness"]["baseColorFactor"]
            .as_array()
            .and_then(|a| a.get(3))
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let matid_png = m.extras["textures"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["param_hash"].as_str() == Some(matid_hash.as_str()))
            .and_then(|t| t["png"].as_str())
            .map(str::to_string);

        let baked_tex = matid_png.and_then(|rel| {
            let full = out_dir.join(&rel);
            image::open(&full).ok().map(|im| im.to_rgba8())
        });

        match baked_tex {
            Some(id_img) => {
                std::fs::create_dir_all(&tex_dir)?;
                let (w, h) = id_img.dimensions();
                let mut base_px = Vec::with_capacity((w * h * 4) as usize);
                let mut mr_px = Vec::with_capacity((w * h * 4) as usize);
                let has_surf = !surf.is_empty();
                for p in id_img.pixels() {
                    let s = ((p.0[0] as u32 * 63 + 127) / 255).min(7) as usize;
                    let c = subs.get(s).copied().flatten().unwrap_or(first);
                    base_px.extend_from_slice(&[c[0], c[1], c[2], 255]);
                    let [metal, rough] = surf.get(s).copied().unwrap_or([0.0, 0.5]);
                    let r_u8 = (rough.clamp(0.04, 1.0) * 255.0 + 0.5) as u8;
                    let m_u8 = (metal.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    mr_px.extend_from_slice(&[255, r_u8, m_u8, 255]);
                }
                let base_file = format!("{part_stem}_{preset}_m{mi}_base.png");
                let base_path = tex_dir.join(&base_file);
                image::save_buffer(&base_path, &base_px, w, h, image::ColorType::Rgba8)?;
                m.base_color_uri = Some(format!("textures/{base_file}"));
                let pbr = m.gltf.as_object_mut().and_then(|o| {
                    o.entry("pbrMetallicRoughness")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                });
                if let Some(pbr) = pbr {
                    pbr.insert("baseColorFactor".into(), json!([1.0, 1.0, 1.0, alpha]));
                    if has_surf {
                        let mr_file = format!("{part_stem}_{preset}_m{mi}_mr.png");
                        let mr_path = tex_dir.join(&mr_file);
                        image::save_buffer(&mr_path, &mr_px, w, h, image::ColorType::Rgba8)?;
                        pbr.insert("metallicRoughnessTexture".into(), json!({"uri": format!("textures/{mr_file}")}));
                        pbr.insert("metallicFactor".into(), json!(1.0));
                        pbr.insert("roughnessFactor".into(), json!(1.0));
                    }
                }
                m.extras["weapon_preset"] = json!({"preset": preset, "mode": "materialid_baked"});
            }
            None => {
                // No `materialid` texture: sub-material per vertex in `_COLOR0.g >> 2` (matching viewer).
                let mut counts = [0usize; 8];
                for p in prims.iter_mut().filter(|p| p.material == Some(mi)) {
                    let Some(cols) = p.colors.as_ref() else { continue };
                    let mut tint = Vec::with_capacity(cols.len());
                    for col in cols {
                        let s = (col[1] >> 2).min(7) as usize;
                        counts[s] += 1;
                        let c = subs.get(s).copied().flatten().unwrap_or(first);
                        let code = surf.get(s).map_or(255, |&x| crate::export::surface_code(x));
                        tint.push([srgb_to_linear_u8(c[0]), srgb_to_linear_u8(c[1]), srgb_to_linear_u8(c[2]), code]);
                    }
                    p.tint = Some(tint);
                }
                let dom = counts
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, &n)| n)
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                if let Some(pbr) = m.gltf.as_object_mut().and_then(|o| {
                    o.entry("pbrMetallicRoughness")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                }) {
                    pbr.insert("baseColorFactor".into(), json!([1.0, 1.0, 1.0, alpha]));
                    if let Some(&[metal, rough]) = surf.get(dom) {
                        pbr.insert("metallicFactor".into(), json!(metal.clamp(0.0, 1.0)));
                        pbr.insert("roughnessFactor".into(), json!(rough.clamp(0.04, 1.0)));
                    }
                }
                m.extras["weapon_preset"] = json!({"preset": preset, "mode": "vertex_submaterial"});
            }
        }
    }
    Ok(baked_any)
}

fn point(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

fn dir(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    let v: [f32; 3] = std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2]);
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { v }
}

fn transform_rigid(prims: &mut [TriPrim], m: &Mat) {
    for p in prims {
        for v in &mut p.positions {
            *v = point(m, *v);
        }
        for n in p.normals.iter_mut().flatten() {
            *n = dir(m, *n);
        }
        for t in p.tangents.iter_mut().flatten() {
            let d = dir(m, [t[0], t[1], t[2]]);
            *t = [d[0], d[1], d[2], t[3]];
        }
    }
}

fn pin_joint(prims: &mut [TriPrim], joint: Option<usize>) {
    for p in prims {
        let n = p.positions.len();
        p.joints = joint.map(|j| vec![[j as u16, 0, 0, 0]; n]);
        p.weights = joint.map(|_| vec![[255, 0, 0, 0]; n]);
        p.joints1 = None;
        p.weights1 = None;
    }
}

/// Assemble and export a complete weapon with its modular parts, shared
/// attachments, retail preset configuration, and baked `matlib` finishes to a
/// single `.glb` (and optional `.obj` + `.mtl`).
pub fn export_weapon(
    a: &ArchiveInfo,
    ix: &ArchiveIndex,
    query: &str,
    out: &Path,
    catalog: Option<&WeaponCatalog>,
    presets: Option<&matlib::Index>,
    opts: &WeaponExportOptions<'_>,
    export_opts: &ExportOptions,
) -> Result<Value> {
    let stems = stems_by_lod(ix);
    let (weapon_stem, base_sl) = find_weapon_stem(&stems, query)?;
    let (base_entry, base_ilod) = base_sl
        .pick(opts.lod)
        .ok_or_else(|| anyhow!("no drawable entry for {weapon_stem}"))?;
    let base_name = base_entry.name.as_deref().unwrap_or(weapon_stem.as_str());

    let dir = out.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    std::fs::create_dir_all(&dir)?;

    let fam = catalog.and_then(|c| c.family(&weapon_stem));
    let mut hash_to_stem: HashMap<String, String> = HashMap::new();
    let mut all_w_stems: Vec<String> = Vec::new();
    for stem in stems.keys().filter(|s| s.starts_with("w_")) {
        all_w_stems.push(stem.clone());
        hash_to_stem.entry(weapon::model_hash(stem)).or_insert_with(|| stem.clone());
    }
    all_w_stems.sort();

    let mut model_slot_hex: HashMap<String, String> = HashMap::new();
    if let Some(f) = fam {
        for (sh, mhs) in &f.slots {
            for mh in mhs {
                model_slot_hex.entry(mh.clone()).or_insert_with(|| sh.clone());
            }
        }
    }

    let part_opts = weapon::weapon_options_for(&ix.entries, base_name, catalog);
    let catalog_opts: Vec<(String, String, Option<String>)> = part_opts
        .iter()
        .map(|o| {
            let ps = strip_lod_stem(&o.name);
            let sh = model_slot_hex.get(&weapon::model_hash(&ps)).cloned();
            (ps, o.group.clone(), sh)
        })
        .collect();

    let mut warnings: Vec<String> = Vec::new();
    let mut selected: Vec<SelectedPart> = Vec::new();
    let mut preset_report = Value::Null;

    if let Some(pq) = opts.preset {
        let Some(f) = fam else {
            bail!("{weapon_stem} has no weapon_presets.json family entry for --preset {pq:?}");
        };
        let (idx, build) = resolve_preset(&f.builds, pq)?;
        let mut seen_stems: HashSet<String> = HashSet::new();
        for (slot_hex, mh, fin) in &build.parts {
            let Some(ps) = hash_to_stem.get(mh) else {
                warnings.push(format!("preset {} slot {slot_hex}: model hash {mh} not found in archive", build.preset));
                continue;
            };
            if !seen_stems.insert(ps.clone()) {
                continue;
            }
            let slot_group = weapon::part_slot_any(&weapon_stem, ps)
                .or_else(|| matlib::part_type_name(slot_hex).map(str::to_string))
                .unwrap_or_else(|| slot_hex.clone());
            selected.push(SelectedPart {
                stem: ps.clone(),
                slot_group,
                slot_hex: Some(slot_hex.clone()),
                finish_override: fin.clone(),
            });
        }
        preset_report = json!({
            "index": idx,
            "preset": build.preset,
            "spec": build.spec,
            "weathering": build.weathering,
            "pickup": build.pickup,
        });
    } else {
        for o in part_opts.iter().filter(|o| o.default) {
            let ps = strip_lod_stem(&o.name);
            let sh = model_slot_hex.get(&weapon::model_hash(&ps)).cloned();
            selected.push(SelectedPart {
                stem: ps,
                slot_group: o.group.clone(),
                slot_hex: sh,
                finish_override: None,
            });
        }
    }

    apply_part_overrides(
        &mut selected,
        &weapon_stem,
        &catalog_opts,
        &all_w_stems,
        opts.with,
        opts.without,
        &mut warnings,
    );

    let mut eo = export_opts.clone();
    eo.lod = crate::export::LodSelection::Only(vec![opts.lod]);
    eo.obj = false; // weaponexport writes the combined OBJ+MTL once at the end

    let build_entry = |e: &Entry, want_lod: usize| -> Result<(Vec<TriPrim>, Vec<Material>, Vec<Joint>, Vec<(String, Mat)>, Vec<String>)> {
        let mut item = ExportedItem {
            id: e.id.clone(),
            archive: a.id.clone(),
            kind: e.kind.name(),
            rtype: e.rtype.clone(),
            name: e.name.clone(),
            status: "ok".into(),
            files: vec![],
            error: None,
            warnings: vec![],
        };
        let r = crate::resource::Resource::load(&a.path, e)?;
        let info = crate::drawable::describe(&r);
        let bones: Vec<(String, Mat)> = info
            .skeleton
            .iter()
            .filter_map(|b| Some((b.name.clone(), b.bind_matrix?)))
            .collect();
        let mut b = crate::export::build_drawable(a, e, &r, &info, &dir, false, &eo, &mut item);
        let (_, prims) = crate::export::pick_lod_prims(&mut b.lod_groups, want_lod);
        Ok((prims, b.materials, std::mem::take(&mut b.joints), bones, item.warnings))
    };

    // 1. Base weapon skeleton & attach points.
    let (base_prims, base_mats, base_joints, base_bones, base_warns) = build_entry(base_entry, base_ilod)?;
    warnings.extend(base_warns.into_iter().map(|w| format!("{weapon_stem}: {w}")));
    let base_joint_by_lower: HashMap<String, usize> = base_joints
        .iter()
        .enumerate()
        .map(|(i, j)| (j.name.to_ascii_lowercase(), i))
        .collect();
    let root_joint = (!base_joints.is_empty()).then_some(0usize);

    // 2. Build every selected part and collect its bones for `weapon::place`.
    struct BuiltPart {
        part: SelectedPart,
        id: String,
        prims: Vec<TriPrim>,
        mats: Vec<Material>,
        bones: Vec<(String, Mat)>,
        finish_used: Option<String>,
    }

    let mut built: Vec<BuiltPart> = Vec::new();
    for part in selected {
        let Some(sl) = stems.get(&part.stem) else {
            warnings.push(format!("{}: model not found in archive", part.stem));
            continue;
        };
        let Some((pe, pilod)) = sl.pick(opts.lod) else {
            warnings.push(format!("{}: no drawable LOD entry", part.stem));
            continue;
        };
        match build_entry(pe, pilod) {
            Ok((mut prims, mut mats, _pjoints, bones, pwarns)) => {
                warnings.extend(pwarns.into_iter().map(|w| format!("{}: {w}", part.stem)));
                apply_optic_glass_transmission(&mut mats);
                let finish_used = presets.and_then(|px| {
                    let pr = pick_part_finish(
                        &part.stem,
                        &part.slot_group,
                        part.slot_hex.as_deref(),
                        part.finish_override.as_deref(),
                        opts.finishes,
                        px,
                    )?;
                    let subs = px.colours(&pr)?;
                    let surf = px.surface(&pr).unwrap_or(&[]);
                    match bake_weapon_finish(&part.stem, &pr, &subs, surf, &dir, &mut prims, &mut mats) {
                        Ok(true) => Some(pr),
                        Ok(false) => None,
                        Err(err) => {
                            warnings.push(format!("{} finish {pr}: {err:#}", part.stem));
                            None
                        }
                    }
                });
                built.push(BuiltPart { part, id: pe.id.clone(), prims, mats, bones, finish_used });
            }
            Err(err) => warnings.push(format!("{}: {err:#}", part.stem)),
        }
    }

    // 3. Solve `AAP_*` -> `WAP_*` attachment chain.
    let place_in: Vec<(String, Vec<(String, Mat)>)> = built
        .iter()
        .map(|b| (b.part.slot_group.clone(), b.bones.clone()))
        .collect();
    let placed = weapon::place(&base_bones, &place_in);
    let any_placed = placed.iter().any(Option::is_some);

    let mut groups: Vec<NodeGroup> = Vec::new();
    let mut materials: Vec<Material> = Vec::new();
    let mut piece_reports: Vec<Value> = Vec::new();
    let mut unmounted: Vec<String> = Vec::new();
    let mut applied_finishes: Vec<Value> = Vec::new();

    // Keep the base placeholder shell only when no modular parts mounted (e.g. melee / standalone weapons).
    if !any_placed && !base_prims.is_empty() {
        let mut prims = base_prims;
        let off = materials.len();
        for p in &mut prims {
            p.material = p.material.map(|m| m + off);
            p.name = format!("{weapon_stem}/{}", p.name);
        }
        piece_reports.push(json!({
            "name": weapon_stem,
            "id": base_entry.id,
            "slot": "base",
            "vertices": prims.iter().map(|p| p.positions.len()).sum::<usize>(),
            "triangles": prims.iter().map(|p| p.indices.len() / 3).sum::<usize>(),
        }));
        materials.extend(base_mats.into_iter().map(|mut m| {
            m.name = format!("{weapon_stem}/{}", m.name);
            m
        }));
        groups.push(NodeGroup { name: weapon_stem.clone(), prims });
    }

    for (mut bp, xform) in built.into_iter().zip(placed) {
        let Some(t) = xform else {
            unmounted.push(bp.part.stem);
            continue;
        };
        transform_rigid(&mut bp.prims, &t);
        // Pin vertices to the matching `WAP_<slot>` joint on the base skeleton if present, else root.
        let mount_joint = bp
            .bones
            .iter()
            .find_map(|(bn, _)| {
                let low = bn.to_ascii_lowercase();
                low.strip_prefix("aap_")
                    .and_then(|rest| base_joint_by_lower.get(&format!("wap_{rest}")).copied())
            })
            .or_else(|| base_joint_by_lower.get(&format!("wap_{}", bp.part.slot_group.to_ascii_lowercase())).copied())
            .or(root_joint);
        pin_joint(&mut bp.prims, mount_joint);

        let off = materials.len();
        for p in &mut bp.prims {
            p.material = p.material.map(|m| m + off);
            p.name = format!("{}/{}", bp.part.stem, p.name);
        }
        if let Some(fin) = &bp.finish_used {
            applied_finishes.push(json!({
                "part": bp.part.stem,
                "slot": bp.part.slot_group,
                "preset": fin,
            }));
        }
        piece_reports.push(json!({
            "name": bp.part.stem,
            "id": bp.id,
            "slot": bp.part.slot_group,
            "finish": bp.finish_used,
            "vertices": bp.prims.iter().map(|p| p.positions.len()).sum::<usize>(),
            "triangles": bp.prims.iter().map(|p| p.indices.len() / 3).sum::<usize>(),
        }));
        materials.extend(bp.mats.into_iter().map(|mut m| {
            m.name = format!("{}/{}", bp.part.stem, m.name);
            m
        }));
        groups.push(NodeGroup { name: bp.part.stem, prims: bp.prims });
    }

    let out_is_obj = out.extension().and_then(|s| s.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("obj"));
    let write_obj = out_is_obj || export_opts.obj;

    let glb_len = if !out_is_obj {
        let extras = json!({
            "weapon": weapon_stem,
            "lod": opts.lod,
            "preset": preset_report,
            "pieces": piece_reports.len(),
            "finishes": applied_finishes,
            "coordinate_system": crate::export::COORDS,
        });
        let glb = crate::gltf::mesh_glb_with(
            &weapon_stem,
            &groups,
            &materials,
            &base_joints,
            extras,
            &crate::gltf::GlbOptions {
                animations: &[],
                trs_joints: true,
                skinned_meshes_at_root: true,
                ..Default::default()
            },
        );
        crate::atomic::write(out, &glb)?;
        Some(glb.len())
    } else {
        None
    };

    let (obj_written, mtl_written) = if write_obj {
        let obj_path = if out_is_obj { out.to_path_buf() } else { out.with_extension("obj") };
        let (op, mp) = crate::obj::write_obj_mtl(&obj_path, &weapon_stem, &groups, &materials)?;
        (Some(op), Some(mp))
    } else {
        (None, None)
    };

    let mut rep = json!({
        "glb": (!out_is_obj).then_some(out),
        "bytes": glb_len.unwrap_or(0),
        "weapon": weapon_stem,
        "lod": opts.lod,
        "available_lods": base_sl.tier_count(),
        "preset": preset_report,
        "pieces": piece_reports,
        "joints": base_joints.len(),
        "finishes": applied_finishes,
        "unmounted": unmounted,
        "warnings": warnings,
    });
    if let (Some(op), Some(mp)) = (obj_written, mtl_written) {
        rep["obj"] = json!(op);
        rep["mtl"] = json!(mp);
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_finish_and_strip_stem() {
        assert_eq!(strip_lod_stem("W_AR_ADB_01_HI"), "w_ar_adb_01");
        assert_eq!(strip_lod_stem("w_at_optic_holo_01_mid"), "w_at_optic_holo_01");
        assert_eq!(parse_finish_override("receiver=abcdef01").unwrap(), ("receiver".into(), "abcdef01".into()));
        assert!(parse_finish_override("missing_equals").is_err());
        assert!(parse_finish_override("=abcdef01").is_err());
    }

    #[test]
    fn part_overrides_swap_same_slot_add_attachments_and_remove() {
        let mut selected = vec![
            SelectedPart { stem: "w_ar_adb_01_receiver_01".into(), slot_group: "receiver".into(), slot_hex: Some("aaaa1111".into()), finish_override: Some("12345678".into()) },
            SelectedPart { stem: "w_ar_adb_01_barrel_01".into(), slot_group: "barrel".into(), slot_hex: Some("bbbb2222".into()), finish_override: None },
            SelectedPart { stem: "w_ar_adb_01_stock_01".into(), slot_group: "stock".into(), slot_hex: None, finish_override: None },
        ];
        let catalog_opts = vec![
            ("w_ar_adb_01_barrel_02".into(), "barrel".into(), Some("bbbb2222".into())),
            ("w_at_optic_holo_01".into(), "optic_holo".into(), Some("cccc3333".into())),
        ];
        let all_w = vec!["w_at_supp_01".into()];
        let with = vec!["barrel_02".into(), "w_at_optic_holo_01".into(), "w_at_supp_01".into()];
        let without = vec!["stock".into()];
        let mut warns = Vec::new();

        apply_part_overrides(&mut selected, "w_ar_adb_01", &catalog_opts, &all_w, &with, &without, &mut warns);
        assert!(warns.is_empty(), "warns={warns:?}");
        let stems: Vec<&str> = selected.iter().map(|p| p.stem.as_str()).collect();
        assert_eq!(stems, vec!["w_ar_adb_01_receiver_01", "w_ar_adb_01_barrel_02", "w_at_optic_holo_01", "w_at_supp_01"]);
    }

    #[test]
    fn bake_weapon_finish_writes_materialid_base_and_mr_and_vertex_fallback() {
        let tmp = std::env::temp_dir().join(format!("sixng_weaponexport_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("textures")).unwrap();

        // 2x1 materialid PNG: pixel 0 -> sub 0 (r=0), pixel 1 -> sub 1 (r=4 -> (4*63+127)/255 = 1).
        let matid_rel = "textures/test_matid.png";
        image::save_buffer(tmp.join(matid_rel), &[0, 0, 0, 255, 4, 0, 0, 255], 2, 1, image::ColorType::Rgba8).unwrap();

        let matid_hash = format!("{:08x}", joaat("materialid"));
        let subs = vec![Some([40, 42, 46, 255]), Some([180, 120, 60, 255])];
        let surf = [[0.9, 0.25], [0.1, 0.75]];

        let mut mats = vec![
            Material {
                name: "mat_0_e68a4a98".into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: json!({"pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}),
                extras: json!({"shader_hash": "e68a4a98", "textures": [{"param_hash": matid_hash, "png": matid_rel}]}),
            },
            Material {
                name: "mat_1_e68a4a98".into(),
                base_color_uri: None,
                normal_uri: None,
                gltf: json!({"pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}),
                extras: json!({"shader_hash": "e68a4a98", "textures": []}),
            },
        ];
        let mut prims = vec![TriPrim {
            name: "p1".into(),
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            // green byte 4*1 + 2 = 6 -> sub 1
            colors: Some(vec![[0, 6, 0, 255], [0, 6, 0, 255]]),
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 0],
            material: Some(1),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        }];

        let ok = bake_weapon_finish("w_test_part", "deadbeef", &subs, &surf, &tmp, &mut prims, &mut mats).unwrap();
        assert!(ok);
        // Material 0 baked base + MR textures.
        assert_eq!(mats[0].base_color_uri.as_deref(), Some("textures/w_test_part_deadbeef_m0_base.png"));
        let mr_uri = mats[0].gltf["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"].as_str().unwrap();
        assert_eq!(mr_uri, "textures/w_test_part_deadbeef_m0_mr.png");
        let base_img = image::open(tmp.join("textures/w_test_part_deadbeef_m0_base.png")).unwrap().to_rgba8();
        assert_eq!(base_img.get_pixel(0, 0).0, [40, 42, 46, 255]);
        assert_eq!(base_img.get_pixel(1, 0).0, [180, 120, 60, 255]);
        let mr_img = image::open(tmp.join(mr_uri)).unwrap().to_rgba8();
        // glTF MR: G = roughness, B = metallic
        assert!((mr_img.get_pixel(0, 0).0[2] as i32 - 230).abs() <= 2); // 0.9 metal
        assert!((mr_img.get_pixel(1, 0).0[1] as i32 - 191).abs() <= 2); // 0.75 rough
        // Material 1 baked per-vertex tint + dominant sub 1 surface factors.
        assert!(prims[0].tint.is_some());
        assert!((mats[1].gltf["pbrMetallicRoughness"]["roughnessFactor"].as_f64().unwrap() - 0.75).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
