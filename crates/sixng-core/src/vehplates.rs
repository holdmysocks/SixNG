//! Retail GTA VI vehicle license plates (`af8b78f0` family) and window tints
//! (`ef71c095`) decoded from `data.rpf` (`1c396010`) and `packs.rpf`
//! (`8edf010` / `9ae6010`), plus an SDF + emboss-normal plate compositor that
//! matches `standard_vehicle_2lyr_licenseplate`.
//!
//! Plate models (`veh_plate_1_hi`, `veh_bike_plate_01_hi`) bind a runtime
//! placeholder texture (`5d7a3a87cc19967d`) in `diffusetex`, `lyr0diffusetex`
//! and `lyr0normaltex`. At runtime the game selects a plate definition
//! (`af8b78f0`), binds its background albedo (`48d0ceca.5d97c6ec`) and
//! embossed normal map (`48d0ceca.aa94cf1f`), and composites up to 8 glyphs
//! from its 16×4 SDF font atlas (`2b002c56[0]`) using the layout record
//! (`47cb0e95`) and character format mask (`085e175b`).

use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use anyhow::{anyhow, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Struct hashes in `data.rpf@1c396010` and `packs.rpf@8edf010` / `9ae6010`.
const PLATE_DEF: u32 = 0xaf8b_78f0;
const PLATE_LAYOUT: u32 = 0x47cb_0e95;
const PLATE_FORMAT: u32 = 0x085e_175b;
const PLATE_PRESET: u32 = 0x2711_8382;
const WINDOW_TINT: u32 = 0xef71_c095;

/// Field hashes of `af8b78f0` (plate definition).
const F_BG_TEX: u32 = 0x48d0_ceca;
const F_FONTS: u32 = 0x2b00_2c56;
const F_DIGIT_START: u32 = 0xff74_88b5;
const F_LETTER_START: u32 = 0x3e9d_ae19;
const F_GLYPH_COUNT: u32 = 0xaefc_30ed;
const F_ATLAS_ROWS: u32 = 0xd5eb_6c2a;
const F_BLANK_GLYPH: u32 = 0x4e5a_41f5;

/// Field hashes of `579718f0` (plate bg triplet) and `66ccbc82` (font triplet).
const F_TEX_ALBEDO: u32 = 0x5d97_c6ec;
const F_TEX_NORMAL: u32 = 0xaa94_cf1f;
const F_FONT_LAYOUT: u32 = 0x8ed4_3d97;
const F_FONT_FORMAT: u32 = 0xacb5_f505;

/// Field hashes of `47cb0e95` (plate text layout).
const F_TEXT_BOX: u32 = 0x3c15_2d7a;
const F_TEXT_GRID: u32 = 0x4a62_4f27;
const F_TEXT_FG: u32 = 0x65c5_5be6;
const F_TEXT_OUTLINE: u32 = 0x8e39_3a79;
const F_TEXT_OUTLINE_EN: u32 = 0xd72e_b171;
const F_TEXT_SDF: u32 = 0x4a65_5433;

/// Field hashes of `085e175b` (char range), `27118382` (preset), `ef71c095` (window tint).
const F_CHAR_RANGE: u32 = 0x3e81_5469;
const F_TYPE_DATA: u32 = 0xa899_14e5;
const F_TINT_COLOUR: u32 = 0x5bdc_13e3;

/// Iconic default Leonida Goodtime State (oranges) plate id (`af8b78f0[1]`).
pub const LEONIDA_ORANGES_ID: u32 = 0x333e_05a7;
/// Fallback classic 1975 red-border Leonida plate (`joaat("default")`).
pub const DEFAULT_PLATE_ID: u32 = 0xe4df_46d5;

/// Placeholder TTPF hash bound by `veh_plate_1_hi` / `veh_bike_plate_01_hi`
/// (`diffusetex`, `lyr0diffusetex`, `lyr0normaltex`) that the engine swaps at
/// runtime with the selected plate definition's textures.
pub const PLACEHOLDER_PLATE_TEX: u64 = 0x5d7a_3a87_cc19_967d;

/// Font overlay parameters resolved from `66ccbc82` + `47cb0e95` + `085e175b`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlateFont {
    pub sdf_tex: u64,
    pub normal_tex: u64,
    /// `[min_u, min_v, max_u, max_v]` text box in plate UV (`0..1`).
    pub box_uv: [f32; 4],
    /// `[cols, rows]` character cells (`[8, 1]`).
    pub grid: [u8; 2],
    /// Letter fill sRGB colour (`0xAARRGGBB` unpacked).
    pub fg_rgb: [u8; 3],
    /// Letter outline sRGB colour (`0xAARRGGBB` unpacked).
    pub outline_rgb: [u8; 3],
    pub outline_enabled: bool,
    /// `[outline_edge, letter_edge]` SDF thresholds when outline is enabled.
    pub sdf_thresholds: [f32; 2],
    /// Per-character `[min_ascii, max_ascii]` ranges for procedural text.
    pub char_ranges: Vec<[u8; 2]>,
}

/// One retail GTA VI license plate definition (`af8b78f0`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlateDef {
    pub id: u32,
    pub id_hex: String,
    pub label: String,
    pub bg_albedo: u64,
    pub bg_normal: u64,
    pub font: Option<PlateFont>,
    pub digit_start: u8,
    pub letter_start: u8,
    pub glyph_count: u8,
    pub atlas_rows: u8,
    pub blank_glyph: u8,
}

/// One retail GTA VI window tint option (`ef71c095`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowTint {
    pub id: u32,
    pub id_hex: String,
    pub label: String,
    /// Raw `0xAARRGGBB` colour from `ef71c095.colour`.
    pub argb: u32,
    /// `[r, g, b, a]` sRGB bytes (`a` = tint opacity `0..255`).
    pub rgba: [u8; 4],
}

/// Complete retail license plate & window tint catalog.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlateCatalog {
    pub plates: Vec<PlateDef>,
    /// Preset hash (`27118382.name`) -> plate definition hash (`af8b78f0.name`).
    pub presets: BTreeMap<String, String>,
    pub window_tints: Vec<WindowTint>,
}

/// Composited RGBA8 plate albedo + DirectX tangent-space normal map.
#[derive(Clone, Debug)]
pub struct CompositedPlate {
    pub width: u32,
    pub height: u32,
    /// sRGB RGBA8 albedo.
    pub albedo: Vec<u8>,
    /// DirectX tangent-space RGBA8 normal map (`+G = +V down`).
    pub normal: Vec<u8>,
    /// The actual text composited onto the plate (empty for novelty/no-font plates).
    pub text: String,
}

fn get<'v>(v: &'v Value, h: u32) -> Option<&'v Value> {
    v.get(meta7a::field_name(h))
}

fn u32_of(v: Option<&Value>) -> u32 {
    v.and_then(|x| x.as_u64()).unwrap_or(0) as u32
}

fn u64_hex_of(v: Option<&Value>) -> u64 {
    v.and_then(|x| x.as_str())
        .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0)
}

fn argb_rgb(c: u32) -> [u8; 3] {
    [((c >> 16) & 0xff) as u8, ((c >> 8) & 0xff) as u8, (c & 0xff) as u8]
}

fn argb_rgba(c: u32) -> [u8; 4] {
    [((c >> 16) & 0xff) as u8, ((c >> 8) & 0xff) as u8, (c & 0xff) as u8, ((c >> 24) & 0xff) as u8]
}

fn known_plate_label(id: u32, has_font: bool) -> String {
    match id {
        LEONIDA_ORANGES_ID => "Leonida — Goodtime State (Oranges)".to_string(),
        DEFAULT_PLATE_ID => "Leonida 1975 Classic (Default)".to_string(),
        0x9141_41a8 => "Leonida — Largemouth Bass".to_string(),
        0x8313_a54d => "Leonida — Flamingo".to_string(),
        0x56b2_c587 => "Gloriana — Dolphin".to_string(),
        0x67f1_e805 => "Gloriana — Green Motto".to_string(),
        0x4a0d_71e3 => "Novelty — Gas Saver".to_string(),
        _ => {
            if let Some(n) = crate::names::all(id).into_iter().next().map(|x| x.0) {
                n
            } else if has_font {
                format!("Plate {id:08x}")
            } else {
                format!("Novelty {id:08x}")
            }
        }
    }
}

fn tint_label(id: u32, rgba: [u8; 4]) -> String {
    match id {
        0x7b88_3999 => "Stock / Clear".to_string(),
        0xbd70_2e79 => "Light Smoke".to_string(),
        0x0882_659e => "Dark Smoke".to_string(),
        0xf225_dd57 => "Limo".to_string(),
        0x2a13_d29a => "Pure Black".to_string(),
        _ => format!("Tint {id:08x} ({}%)", (rgba[3] as u32 * 100) / 255),
    }
}

struct RawTables {
    plates: Vec<Value>,
    layouts: HashMap<u32, Value>,
    formats: HashMap<u32, Value>,
    presets: Vec<(u32, u32)>,
    tints: Vec<Value>,
}

fn scan_archive(ws: &crate::export::Workspace, archive: &str) -> Result<Vec<RawTables>> {
    let Ok(a) = ws.resolve(archive) else { return Ok(Vec::new()) };
    let Ok(ix) = ws.load_index(&a) else { return Ok(Vec::new()) };
    let found: Vec<RawTables> = ix
        .entries
        .par_iter()
        .filter(|e| e.kind == crate::classify::Kind::Resource && e.sub == "7a")
        .filter_map(|e| {
            let r = Resource::load_sys(&a.path, e).ok()?;
            let m = Meta::parse(&r)?;
            let has_any = m.structs.contains_key(&PLATE_DEF) || m.structs.contains_key(&WINDOW_TINT);
            if !has_any {
                return None;
            }
            let dump = |h: u32, depth: u32| {
                m.objects(h)
                    .into_iter()
                    .filter_map(|o| m.object(h, o, depth))
                    .collect::<Vec<_>>()
            };
            let plates = dump(PLATE_DEF, 3);
            let layouts = dump(PLATE_LAYOUT, 1)
                .into_iter()
                .map(|v| (u32_of(get(&v, meta7a::joaat("name"))), v))
                .collect();
            let formats = dump(PLATE_FORMAT, 1)
                .into_iter()
                .map(|v| (u32_of(get(&v, meta7a::joaat("name"))), v))
                .collect();
            let presets = dump(PLATE_PRESET, 0)
                .into_iter()
                .map(|v| (u32_of(get(&v, meta7a::joaat("name"))), u32_of(get(&v, F_TYPE_DATA))))
                .filter(|(k, v)| *k != 0 && *v != 0)
                .collect();
            let tints = dump(WINDOW_TINT, 0);
            Some(RawTables { plates, layouts, formats, presets, tints })
        })
        .collect();
    Ok(found)
}

/// Load the complete retail license plate & window tint catalog, reading from
/// `<work>/plate_catalog_v1.json` when available and writing the cache on a
/// fresh scan so subsequent CLI exports and viewer sessions take < 2 ms.
pub fn load_catalog_cached(ws: &crate::export::Workspace) -> Result<PlateCatalog> {
    let cache = ws.work.join("plate_catalog_v1.json");
    if let Ok(bytes) = std::fs::read(&cache) {
        if let Ok(cat) = serde_json::from_slice::<PlateCatalog>(&bytes) {
            if !cat.plates.is_empty() {
                return Ok(cat);
            }
        }
    }
    let cat = load_catalog(ws)?;
    if !cat.plates.is_empty() {
        if let Ok(bytes) = serde_json::to_vec(&cat) {
            let _ = crate::atomic::write(&cache, &bytes);
        }
    }
    Ok(cat)
}

/// Load the complete retail license plate & window tint catalog from `packs.rpf`
/// (superset of 95 plates) and `data.rpf` (78 base plates + 5 window tints).
pub fn load_catalog(ws: &crate::export::Workspace) -> Result<PlateCatalog> {
    // Load packs first (strict superset: 95 plates / 14 layouts / 7 formats),
    // then data (fills window tints + any base-only records).
    let mut tables = scan_archive(ws, "packs")?;
    tables.extend(scan_archive(ws, "data")?);

    let mut layouts: HashMap<u32, Value> = HashMap::new();
    let mut formats: HashMap<u32, Value> = HashMap::new();
    let mut plates_by_id: HashMap<u32, Value> = HashMap::new();
    let mut presets: BTreeMap<String, String> = BTreeMap::new();
    let mut tints_by_id: HashMap<u32, WindowTint> = HashMap::new();

    for t in tables {
        for (k, v) in t.layouts {
            layouts.entry(k).or_insert(v);
        }
        for (k, v) in t.formats {
            formats.entry(k).or_insert(v);
        }
        for p in t.plates {
            let id = u32_of(get(&p, meta7a::joaat("name")));
            if id != 0 {
                plates_by_id.entry(id).or_insert(p);
            }
        }
        for (k, v) in t.presets {
            presets.entry(format!("{k:08x}")).or_insert_with(|| format!("{v:08x}"));
        }
        for w in t.tints {
            let id = u32_of(get(&w, meta7a::joaat("name")));
            if id == 0 {
                continue;
            }
            let argb = u32_of(get(&w, F_TINT_COLOUR));
            let rgba = argb_rgba(argb);
            tints_by_id.entry(id).or_insert_with(|| WindowTint {
                id,
                id_hex: format!("{id:08x}"),
                label: tint_label(id, rgba),
                argb,
                rgba,
            });
        }
    }

    let mut plates: Vec<PlateDef> = plates_by_id
        .into_iter()
        .filter_map(|(id, p)| {
            let bg = get(&p, F_BG_TEX)?;
            let bg_albedo = u64_hex_of(get(bg, F_TEX_ALBEDO));
            let bg_normal = u64_hex_of(get(bg, F_TEX_NORMAL));
            if bg_albedo == 0 {
                return None;
            }
            let font = get(&p, F_FONTS)
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|f| {
                    let sdf_tex = u64_hex_of(get(f, F_TEX_ALBEDO));
                    let normal_tex = u64_hex_of(get(f, F_TEX_NORMAL));
                    if sdf_tex == 0 {
                        return None;
                    }
                    let lay_id = u32_of(get(f, F_FONT_LAYOUT));
                    let fmt_id = u32_of(get(f, F_FONT_FORMAT));
                    let (box_uv, grid, fg_rgb, outline_rgb, outline_enabled, sdf_thresholds) =
                        if let Some(lay) = layouts.get(&lay_id) {
                            let b = get(lay, F_TEXT_BOX)
                                .and_then(|x| x.as_array())
                                .filter(|a| a.len() >= 4)
                                .map(|a| {
                                    [
                                        a[0].as_f64().unwrap_or(0.073) as f32,
                                        a[1].as_f64().unwrap_or(0.288) as f32,
                                        a[2].as_f64().unwrap_or(0.927) as f32,
                                        a[3].as_f64().unwrap_or(0.696) as f32,
                                    ]
                                })
                                .unwrap_or([0.073, 0.288, 0.927, 0.696]);
                            let g = get(lay, F_TEXT_GRID)
                                .and_then(|x| x.as_array())
                                .filter(|a| a.len() >= 2)
                                .map(|a| [a[0].as_f64().unwrap_or(8.0).clamp(1.0, 16.0) as u8, a[1].as_f64().unwrap_or(1.0).clamp(1.0, 4.0) as u8])
                                .unwrap_or([8, 1]);
                            let fg = argb_rgb(u32_of(get(lay, F_TEXT_FG)));
                            let out = argb_rgb(u32_of(get(lay, F_TEXT_OUTLINE)));
                            let out_en = get(lay, F_TEXT_OUTLINE_EN).and_then(|x| x.as_bool()).unwrap_or(false);
                            let sdf = get(lay, F_TEXT_SDF)
                                .and_then(|x| x.as_array())
                                .filter(|a| a.len() >= 2)
                                .map(|a| [a[0].as_f64().unwrap_or(0.48) as f32, a[1].as_f64().unwrap_or(0.51) as f32])
                                .unwrap_or([0.48, 0.51]);
                            (b, g, fg, out, out_en, sdf)
                        } else {
                            // Classic default plate (`0xe4df46d5`) references layout `0x689f943d`
                            // which is absent from the meta table; use standard 8×1 box + navy text.
                            ([0.073, 0.288, 0.927, 0.696], [8, 1], [0, 0, 158], [255, 255, 255], false, [0.0, 0.0])
                        };
                    let char_ranges = formats
                        .get(&fmt_id)
                        .and_then(|fm| get(fm, F_CHAR_RANGE))
                        .and_then(|x| x.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|slot| {
                                    let a = slot.as_array()?;
                                    let lo = a.first()?.as_f64()? as u8;
                                    let hi = a.get(1)?.as_f64()? as u8;
                                    Some([lo, hi.max(lo)])
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    Some(PlateFont { sdf_tex, normal_tex, box_uv, grid, fg_rgb, outline_rgb, outline_enabled, sdf_thresholds, char_ranges })
                });
            let digit_start = u32_of(get(&p, F_DIGIT_START)) as u8;
            let letter_start = u32_of(get(&p, F_LETTER_START)).max(10) as u8;
            let glyph_count = u32_of(get(&p, F_GLYPH_COUNT)).max(36) as u8;
            let atlas_rows = u32_of(get(&p, F_ATLAS_ROWS)).clamp(1, 8) as u8;
            let blank_glyph = u32_of(get(&p, F_BLANK_GLYPH)).clamp(36, 63) as u8;
            let label = known_plate_label(id, font.is_some());
            Some(PlateDef {
                id,
                id_hex: format!("{id:08x}"),
                label,
                bg_albedo,
                bg_normal,
                font,
                digit_start,
                letter_start,
                glyph_count,
                atlas_rows,
                blank_glyph,
            })
        })
        .collect();

    // Sort: Leonida Goodtime State Oranges first, then Classic Default, then named plates, then rest by hex.
    fn rank(p: &PlateDef) -> (u8, &str) {
        if p.id == LEONIDA_ORANGES_ID {
            (0, &p.label)
        } else if p.id == DEFAULT_PLATE_ID {
            (1, &p.label)
        } else if !p.label.starts_with("Plate ") && !p.label.starts_with("Novelty ") {
            (2, &p.label)
        } else if p.font.is_some() {
            (3, &p.id_hex)
        } else {
            (4, &p.id_hex)
        }
    }
    plates.sort_by(|a, b| rank(a).cmp(&rank(b)));

    // Sort window tints from lightest (stock/clear) to darkest (pure black).
    let mut window_tints: Vec<WindowTint> = tints_by_id.into_values().collect();
    window_tints.sort_by_key(|t| {
        let is_clear = t.rgba[0] > 128 && t.rgba[1] > 128 && t.rgba[2] > 128;
        (!is_clear, t.rgba[3], t.id)
    });

    Ok(PlateCatalog { plates, presets, window_tints })
}

impl PlateCatalog {
    /// Look up a plate by hex id (`af8b78f0.name` or `27118382.name` preset),
    /// label substring (case-insensitive), or `"default"` / `"leonida"`.
    pub fn find(&self, query: &str) -> Option<&PlateDef> {
        let q = query.trim();
        if q.is_empty() || q.eq_ignore_ascii_case("leonida") {
            return self.plates.iter().find(|p| p.id == LEONIDA_ORANGES_ID).or_else(|| self.plates.first());
        }
        if q.eq_ignore_ascii_case("default") {
            return self.plates.iter().find(|p| p.id == DEFAULT_PLATE_ID).or_else(|| self.plates.first());
        }
        let hex = q.trim_start_matches("0x").trim_start_matches("0X").to_ascii_lowercase();
        if let Ok(id) = u32::from_str_radix(&hex, 16) {
            if let Some(p) = self.plates.iter().find(|p| p.id == id) {
                return Some(p);
            }
            if let Some(target_hex) = self.presets.get(&format!("{id:08x}")) {
                if let Some(p) = self.plates.iter().find(|p| p.id_hex == *target_hex) {
                    return Some(p);
                }
            }
        }
        let ql = q.to_ascii_lowercase();
        self.plates.iter().find(|p| p.label.to_ascii_lowercase().contains(&ql))
    }

    /// Return the default showcase plate (Leonida Goodtime State oranges).
    pub fn default_plate(&self) -> Option<&PlateDef> {
        self.plates.iter().find(|p| p.id == LEONIDA_ORANGES_ID).or_else(|| self.plates.first())
    }
}

/// Generate a deterministic authentic plate string conforming to `font.char_ranges`
/// (e.g. `"GC4  72M"` for Leonida's `[A-I]A0__00A` split-emblem layout).
pub fn sample_text(font: &PlateFont, seed: u32) -> String {
    let mut state = seed.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    let mut next = || -> u32 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let n_cells = (font.grid[0] as usize).saturating_mul(font.grid[1] as usize).clamp(1, 16);
    if font.char_ranges.is_empty() {
        return "VI  2026".chars().take(n_cells).collect();
    }
    let mut s = String::with_capacity(n_cells);
    for &[lo, hi] in font.char_ranges.iter().take(n_cells) {
        if lo >= hi {
            s.push(lo as char);
        } else {
            let span = (hi - lo) as u32 + 1;
            let c = lo + (next() % span) as u8;
            s.push(c as char);
        }
    }
    while s.len() < n_cells {
        s.push(' ');
    }
    s
}

/// Format a custom user string into the exact `cols × rows` cell buffer,
/// respecting split-middle space slots when the user gives a short string
/// without spaces (e.g. `"VICE6"` -> centered or direct placement).
pub fn format_plate_text(text: &str, font: &PlateFont) -> String {
    let n_cells = (font.grid[0] as usize).saturating_mul(font.grid[1] as usize).clamp(1, 16);
    let cleaned: Vec<char> = text
        .chars()
        .map(|c| {
            let u = c.to_ascii_uppercase();
            if u.is_ascii_alphanumeric() || u == ' ' { u } else { ' ' }
        })
        .take(n_cells)
        .collect();
    if cleaned.len() >= n_cells {
        return cleaned.into_iter().collect();
    }
    // Center shorter strings within the 8-char plate box.
    let pad_left = (n_cells - cleaned.len()) / 2;
    let mut out = vec![' '; n_cells];
    for (i, c) in cleaned.into_iter().enumerate() {
        out[pad_left + i] = c;
    }
    out.into_iter().collect()
}

fn srgb_to_lin(u: u8) -> f32 {
    let x = u as f32 / 255.0;
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

fn lin_to_srgb(x: f32) -> u8 {
    let x = x.clamp(0.0, 1.0);
    let y = if x <= 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
    (y * 255.0 + 0.5) as u8
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let d = edge1 - edge0;
    if d.abs() < 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / d).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sample_bilinear(rgba: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
    let fx = (u.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (v.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let px = |x: u32, y: u32| -> [f32; 4] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i] as f32 / 255.0, rgba[i + 1] as f32 / 255.0, rgba[i + 2] as f32 / 255.0, rgba[i + 3] as f32 / 255.0]
    };
    let c00 = px(x0, y0);
    let c10 = px(x1, y0);
    let c01 = px(x0, y1);
    let c11 = px(x1, y1);
    std::array::from_fn(|k| {
        let a = c00[k] + (c10[k] - c00[k]) * tx;
        let b = c01[k] + (c11[k] - c01[k]) * tx;
        a + (b - a) * ty
    })
}

fn decode_ttpf_rgba(game: &Path, hash: u64) -> Result<(Vec<u8>, u32, u32)> {
    let (store, tex) = crate::ttpf::global(game)
        .get(hash)
        .ok_or_else(|| anyhow!("plate texture {hash:016x} not found in any TTPF store"))?;
    let mip = store.best_mip(tex).unwrap_or(0);
    let data = store.data(tex)?;
    crate::ttpf::decode_rgba(tex, &data, mip)
}

/// Pure CPU SDF + emboss normal compositor matching `standard_vehicle_2lyr_licenseplate`.
/// Separated from TTPF loading so unit tests can exercise it without retail files.
pub fn composite_pixels(
    plate: &PlateDef,
    bg_albedo: &[u8],
    bg_normal: Option<&[u8]>,
    w: u32,
    h: u32,
    font_sdf: Option<(&[u8], u32, u32)>,
    font_normal: Option<(&[u8], u32, u32)>,
    text_override: Option<&str>,
    seed: u32,
) -> CompositedPlate {
    let n_bytes = (w as usize) * (h as usize) * 4;
    let mut albedo = bg_albedo[..n_bytes].to_vec();
    let mut normal = match bg_normal {
        Some(n) if n.len() >= n_bytes => n[..n_bytes].to_vec(),
        _ => {
            let mut flat = vec![0u8; n_bytes];
            for px in flat.chunks_exact_mut(4) {
                px.copy_from_slice(&[128, 128, 255, 255]);
            }
            flat
        }
    };

    let (Some(font), Some((sdf_px, sw, sh))) = (&plate.font, font_sdf) else {
        return CompositedPlate { width: w, height: h, albedo, normal, text: String::new() };
    };

    let text = match text_override {
        Some(t) if !t.trim().is_empty() => format_plate_text(t, font),
        _ => sample_text(font, seed),
    };

    let cols = font.grid[0].max(1) as usize;
    let rows = font.grid[1].max(1) as usize;
    let mut glyphs = vec![plate.blank_glyph; cols * rows];
    for (i, ch) in text.bytes().take(cols * rows).enumerate() {
        glyphs[i] = match ch {
            b'0'..=b'9' => plate.digit_start.saturating_add(ch - b'0'),
            b'A'..=b'Z' => plate.letter_start.saturating_add(ch - b'A'),
            b'a'..=b'z' => plate.letter_start.saturating_add(ch - b'a'),
            _ => plate.blank_glyph,
        };
    }

    let [min_u, min_v, max_u, max_v] = font.box_uv;
    let box_w = (max_u - min_u).max(1e-4);
    let box_h = (max_v - min_v).max(1e-4);
    let atlas_cols = 16.0_f32;
    let atlas_rows = plate.atlas_rows.max(1) as f32;
    // Retail CB `59495f93` = `[0.0625, 0.24]` (1/16 × ~1/4 cell UV scale).
    let glyph_scale_u = 1.0 / atlas_cols;
    let glyph_scale_v = (1.0 / atlas_rows) * 0.96;

    let fg_lin = font.fg_rgb.map(srgb_to_lin);
    let out_lin = font.outline_rgb.map(srgb_to_lin);

    // SDF edge anti-aliasing half-width scaled to pixel density in font atlas.
    let px_per_char = (box_w * w as f32) / (cols as f32);
    let aa = (1.5 / px_per_char.max(8.0)).clamp(0.012, 0.06);

    let x_start = ((min_u * w as f32).floor().max(0.0) as u32).min(w);
    let x_end = ((max_u * w as f32).ceil().max(0.0) as u32).min(w);
    let y_start = ((min_v * h as f32).floor().max(0.0) as u32).min(h);
    let y_end = ((max_v * h as f32).ceil().max(0.0) as u32).min(h);

    for py in y_start..y_end {
        let v = (py as f32 + 0.5) / h as f32;
        let v_norm = (v - min_v) / box_h;
        if !(0.0..1.0).contains(&v_norm) {
            continue;
        }
        let gr = ((v_norm * rows as f32).floor() as usize).min(rows - 1);
        let local_v = (v_norm * rows as f32).fract();

        for px in x_start..x_end {
            let u = (px as f32 + 0.5) / w as f32;
            let u_norm = (u - min_u) / box_w;
            if !(0.0..1.0).contains(&u_norm) {
                continue;
            }
            let gc = ((u_norm * cols as f32).floor() as usize).min(cols - 1);
            let idx = glyphs[gr * cols + gc];
            if idx >= plate.glyph_count {
                continue;
            }
            let local_u = (u_norm * cols as f32).fract();

            let cell_col = (idx as usize % 16) as f32;
            let cell_row = (idx as usize / 16) as f32;
            let gu = cell_col / atlas_cols + local_u * glyph_scale_u;
            let gv = cell_row / atlas_rows + local_v * glyph_scale_v;

            let sdf = sample_bilinear(sdf_px, sw, sh, gu, gv)[0];

            let (total_mask, letter_lin) = if font.outline_enabled {
                let lo = font.sdf_thresholds[0].min(font.sdf_thresholds[1]);
                let hi = font.sdf_thresholds[0].max(font.sdf_thresholds[1]);
                let out_m = smoothstep(lo - aa, lo + aa, sdf);
                let fill_m = smoothstep(hi - aa, hi + aa, sdf);
                let rgb = std::array::from_fn(|k| out_lin[k] + (fg_lin[k] - out_lin[k]) * fill_m);
                (out_m, rgb)
            } else {
                // Retail CB `601e5d15` = 0.50 SDF cut.
                let m = smoothstep(0.5 - aa, 0.5 + aa, sdf);
                (m, fg_lin)
            };

            if total_mask <= 1e-4 {
                continue;
            }

            let off = ((py * w + px) * 4) as usize;
            for k in 0..3 {
                let bg = srgb_to_lin(albedo[off + k]);
                albedo[off + k] = lin_to_srgb(bg + (letter_lin[k] - bg) * total_mask);
            }

            // Emboss normal addition (`0572eb1b` = 1.0 on retail plates).
            if let Some((fn_px, fnw, fnh)) = font_normal {
                let fn_s = sample_bilinear(fn_px, fnw, fnh, gu, gv);
                let fnx = (fn_s[0] * 2.0 - 1.0) * total_mask;
                let fny = (fn_s[1] * 2.0 - 1.0) * total_mask;
                let bnx = (normal[off] as f32 / 255.0) * 2.0 - 1.0;
                let bny = (normal[off + 1] as f32 / 255.0) * 2.0 - 1.0;
                let nx = (bnx + fnx).clamp(-0.98, 0.98);
                let ny = (bny + fny).clamp(-0.98, 0.98);
                let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-5);
                normal[off] = (((nx / len) * 0.5 + 0.5) * 255.0 + 0.5) as u8;
                normal[off + 1] = (((ny / len) * 0.5 + 0.5) * 255.0 + 0.5) as u8;
                normal[off + 2] = (((nz / len) * 0.5 + 0.5) * 255.0 + 0.5) as u8;
            }
        }
    }

    CompositedPlate { width: w, height: h, albedo, normal, text }
}

/// Decode a retail plate's TTPF textures and composite its embossed text.
pub fn composite_plate(game: &Path, plate: &PlateDef, text_override: Option<&str>, seed: u32) -> Result<CompositedPlate> {
    let (bg_albedo, w, h) = decode_ttpf_rgba(game, plate.bg_albedo)?;
    let bg_normal = if plate.bg_normal != 0 {
        decode_ttpf_rgba(game, plate.bg_normal).ok().filter(|(_, nw, nh)| *nw == w && *nh == h).map(|(b, _, _)| b)
    } else {
        None
    };
    let font_sdf = plate.font.as_ref().and_then(|f| decode_ttpf_rgba(game, f.sdf_tex).ok());
    let font_nrm = plate.font.as_ref().and_then(|f| {
        (f.normal_tex != 0).then(|| decode_ttpf_rgba(game, f.normal_tex).ok()).flatten()
    });
    Ok(composite_pixels(
        plate,
        &bg_albedo,
        bg_normal.as_deref(),
        w,
        h,
        font_sdf.as_ref().map(|(b, sw, sh)| (b.as_slice(), *sw, *sh)),
        font_nrm.as_ref().map(|(b, nw, nh)| (b.as_slice(), *nw, *nh)),
        text_override,
        seed,
    ))
}

/// Write a composited plate's albedo and embossed normal map to PNG files in `dir`.
pub fn write_plate_pngs(comp: &CompositedPlate, dir: &Path, stem: &str) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let alb_path = dir.join(format!("{stem}_albedo.png"));
    let nrm_path = dir.join(format!("{stem}_normal.png"));
    image::save_buffer(&alb_path, &comp.albedo, comp.width, comp.height, image::ColorType::Rgba8)?;
    image::save_buffer(&nrm_path, &comp.normal, comp.width, comp.height, image::ColorType::Rgba8)?;
    Ok((alb_path, nrm_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_font() -> PlateFont {
        PlateFont {
            sdf_tex: 1,
            normal_tex: 2,
            box_uv: [0.063, 0.288, 0.937, 0.696],
            grid: [8, 1],
            fg_rgb: [3, 13, 3],
            outline_rgb: [232, 232, 232],
            outline_enabled: true,
            sdf_thresholds: [0.48, 0.51],
            char_ranges: vec![[b'A', b'I'], [b'A', b'Z'], [b'0', b'9'], [b' ', b' '], [b' ', b' '], [b'0', b'9'], [b'0', b'9'], [b'A', b'Z']],
        }
    }

    fn test_plate() -> PlateDef {
        PlateDef {
            id: LEONIDA_ORANGES_ID,
            id_hex: format!("{LEONIDA_ORANGES_ID:08x}"),
            label: "Leonida".into(),
            bg_albedo: 1,
            bg_normal: 0,
            font: Some(test_font()),
            digit_start: 0,
            letter_start: 10,
            glyph_count: 36,
            atlas_rows: 4,
            blank_glyph: 63,
        }
    }

    #[test]
    fn sample_text_honours_leonida_split_ranges() {
        let f = test_font();
        let s = sample_text(&f, 0x1234_5678);
        let b = s.as_bytes();
        assert_eq!(b.len(), 8);
        assert!((b'A'..=b'I').contains(&b[0]));
        assert!((b'A'..=b'Z').contains(&b[1]));
        assert!((b'0'..=b'9').contains(&b[2]));
        assert_eq!(b[3], b' ');
        assert_eq!(b[4], b' ');
        assert!((b'0'..=b'9').contains(&b[5]));
        assert!((b'0'..=b'9').contains(&b[6]));
        assert!((b'A'..=b'Z').contains(&b[7]));
    }

    #[test]
    fn format_plate_text_centers_short_strings_and_uppercases() {
        let f = test_font();
        assert_eq!(format_plate_text("vice", &f), "  VICE  ");
        assert_eq!(format_plate_text("ab1  23c", &f), "AB1  23C");
        assert_eq!(format_plate_text("1234567890", &f), "12345678");
    }

    #[test]
    fn composite_pixels_draws_outlined_glyphs_and_emboss_normals() {
        let plate = test_plate();
        let (w, h) = (64u32, 32u32);
        let bg = vec![240u8; (w * h * 4) as usize];
        // Synthetic 16×4 SDF atlas (128×32): solid 1.0 inside cell 10 ('A') and 0.49 ring around edge.
        let (sw, sh) = (128u32, 32u32);
        let mut sdf = vec![0u8; (sw * sh * 4) as usize];
        let mut fnrm = vec![0u8; (sw * sh * 4) as usize];
        for px in fnrm.chunks_exact_mut(4) {
            px.copy_from_slice(&[200, 128, 255, 255]); // tilted +X emboss normal
        }
        // Cell 10 ('A'): col=10, row=0 -> x in 80..88, y in 0..8
        for y in 0..8u32 {
            for x in 80..88u32 {
                let off = ((y * sw + x) * 4) as usize;
                sdf[off] = 255;
                sdf[off + 3] = 255;
            }
        }
        let comp = composite_pixels(&plate, &bg, None, w, h, Some((&sdf, sw, sh)), Some((&fnrm, sw, sh)), Some("AAAAAAAA"), 0);
        assert_eq!(comp.text, "AAAAAAAA");
        // Center of text box should be dark green letter fill (`fg_rgb = [3, 13, 3]`), not 240 white.
        let mid = ((16 * w + 32) * 4) as usize;
        assert!(comp.albedo[mid] < 30 && comp.albedo[mid + 1] < 40, "expected dark letter fill, got {:?}", &comp.albedo[mid..mid + 4]);
        // Emboss normal at center should shift +X (> 128).
        assert!(comp.normal[mid] > 150, "expected embossed +X normal, got {:?}", &comp.normal[mid..mid + 4]);
        // Outside text box (top row y=0) should stay untouched 240 white.
        assert_eq!(comp.albedo[0], 240);
    }
}
