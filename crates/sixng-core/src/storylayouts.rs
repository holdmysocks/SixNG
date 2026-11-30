//! Story mission layout PSO decoder (`0xf4fc446b` in `pack/story000/story000_script.rpf`).
//!
//! Each `0xf4fc446b` PSO stores one mission/encounter's stage-keyed entity and
//! spatial placement layout:
//! - Root metadata: `Name` (`0xacec22be`, `0x4d` 4-byte hash), `Version`
//!   (`0x53149a19`, `i32`), ordered stage hash list (`0xaf1d1ee7`), `StageInfos`
//!   (`0x3e10c81a`), ordered group hash list (`0xa8c47879`), and `GroupInfos`
//!   (`0x4e8a6333`).
//! - Per-stage nested `0x71` placement maps (`stage_hash -> entity_hash -> placement`):
//!   - `0x6fa94088` (`0x669e0ddd`): Ped & animal placements (`Position`, `Rotation`,
//!     `Name`, `Model` JOAAT, `0x15b4f860` 64-bit `asset_id`, `Outfit` hash).
//!   - `0x9ebcffd7` (`0x279a8513`): Vehicle placements (`Position`, `Rotation`,
//!     `Name`, `Model`, `asset_id`).
//!   - `0xa9217b9e` (`0x279a8513`): Object / prop placements (`Position`,
//!     `Rotation`, `Name`, `Model`, `asset_id`).
//!   - `0x3090c057` & `0xe9dd4db8` (`0x279a8513`): Secondary entity placements.
//!   - `0x2679dc22` (`0x9afeeacb`): Waypoint / coordinate markers (`Position`,
//!     `Rotation`, `Name`).
//!   - `0x296e1a04` (`0x8e1bce4e`): Trigger volumes / angled areas (`Position`,
//!     `Rotation`, `Scale`, `Name`, `0x094b07ce` tag hash).
//!   - `0xdd941a59` (`0xd3f3e143`): Spheres / checkpoints (`Position`, `Name`,
//!     `Heading`, `Radius`).

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::{joaat, StructDef};
use crate::pso::{self, Pso};
use crate::scan;
use anyhow::Result;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Low 32-bit hash of the mission layout root struct (`story000_script.rpf`).
pub const STORY_LAYOUT_ROOT: u32 = 0xf4fc_446b;

const FIELD_NAME: u32 = 0xacec_22be;
const FIELD_VERSION: u32 = 0x5314_9a19;
const FIELD_STAGE_ORDER: u32 = 0xaf1d_1ee7;
const FIELD_GROUP_ORDER: u32 = 0xa8c4_7879;

const FIELD_PEDS: u32 = 0x6fa9_4088;
const FIELD_VEHICLES: u32 = 0x9ebc_ffd7;
const FIELD_OBJECTS: u32 = 0xa921_7b9e;
const FIELD_WAYPOINTS: u32 = 0x2679_dc22;
const FIELD_VOLUMES: u32 = 0x296e_1a04;
const FIELD_SPHERES: u32 = 0xdd94_1a59;
const FIELD_SECONDARY_1E8: u32 = 0x3090_c057;
const FIELD_SECONDARY_230: u32 = 0xe9dd_4db8;

const FLD_POSITION: u32 = 0x0c92_8991;
const FLD_ROTATION: u32 = 0x8d55_9faf;
const FLD_SCALE: u32 = 0x3cba_3fe6;
const FLD_MODEL: u32 = 0x0aeb_2d86;
const FLD_ASSET_ID: u32 = 0x15b4_f860;
const FLD_OUTFIT: u32 = 0x3b32_5f58;
const FLD_PED_EXTRA: u32 = 0x19e4_a24b;
const FLD_VOLUME_TAG: u32 = 0x094b_07ce;
const FLD_HEADING: u32 = 0xe8ab_c762;
const FLD_RADIUS: u32 = 0xbb6a_f9a2;
const FLD_MAP_KEY: u32 = 0x6098_a50e;
const FLD_MAP_ITEM: u32 = 0x063f_a3f2;

/// Read-only lookup tables assembled from `work/index/*.json` to enrich hashes.
#[derive(Debug, Default)]
pub struct LayoutLookup {
    /// JOAAT (lower-case) hash -> model or ped name.
    pub model_names: HashMap<u32, String>,
    /// Set of known ped model hashes present in `ped_models.json`.
    pub known_ped_models: HashSet<u32>,
    /// Set of known ped outfit hashes present in `ped_models.json`.
    pub known_ped_outfits: HashSet<u32>,
}

impl LayoutLookup {
    fn insert_name(&mut self, name: &str) {
        if name.len() < 2 {
            return;
        }
        let low = name.to_ascii_lowercase();
        self.model_names.entry(joaat(&low)).or_insert_with(|| low.clone());
        for suf in ["_hi", "_mid"] {
            if let Some(stem) = low.strip_suffix(suf) {
                self.model_names.entry(joaat(stem)).or_insert_with(|| stem.to_string());
            }
        }
    }

    /// Load optional model and ped/outfit tables from `<work>/index/`.
    pub fn load(work: &Path) -> Self {
        let mut out = Self::default();
        let idx_dir = work.join("index");

        // 1. Ped model names (`{"names": {"<dec_u32>": "<name>"}}`).
        if let Ok(bytes) = std::fs::read(idx_dir.join("ped_model_names.json")) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(obj) = v.get("names").and_then(|x| x.as_object()).or_else(|| v.as_object()) {
                    for (k, val) in obj {
                        if let (Ok(h), Some(nm)) = (k.parse::<u32>(), val.as_str()) {
                            out.model_names.insert(h, nm.to_string());
                            out.insert_name(nm);
                        }
                    }
                }
            }
        }

        // 2. Ped model & outfit catalogue (`{"by_model": {"<dec_u32>": {"outfits": [[u32, u32, f32], ...]}}}`).
        if let Ok(bytes) = std::fs::read(idx_dir.join("ped_models.json")) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(bm) = v.get("by_model").and_then(|x| x.as_object()) {
                    for (k, mv) in bm {
                        if let Ok(h) = k.parse::<u32>() {
                            out.known_ped_models.insert(h);
                        }
                        for o in mv.get("outfits").and_then(|x| x.as_array()).into_iter().flatten() {
                            if let Some(arr) = o.as_array() {
                                if let Some(h0) = arr.first().and_then(|x| x.as_u64()) {
                                    out.known_ped_outfits.insert(h0 as u32);
                                }
                                if let Some(h1) = arr.get(1).and_then(|x| x.as_u64()) {
                                    out.known_ped_outfits.insert(h1 as u32);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Vehicle keys from `vehicle_parts.json`.
        if let Ok(bytes) = std::fs::read(idx_dir.join("vehicle_parts.json")) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(obj) = v.as_object() {
                    for k in obj.keys() {
                        out.insert_name(k);
                    }
                }
            }
        }

        // 4. Entry names from indexed archives (`packs`, `data`, `levels`, `story000`).
        for fname in ["packs.json", "data.json", "levels.json", "pack__story000__story000.json"] {
            let p = idx_dir.join(fname);
            if let Ok(ix) = scan::load_index(&p) {
                for e in &ix.entries {
                    if let Some(nm) = e.name.as_deref() {
                        out.insert_name(nm);
                    }
                }
            }
        }

        out
    }
}

/// One placed ped or animal (`0x669e0ddd`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PedPlacement {
    pub stage_hash: String,
    pub entity_hash: String,
    pub name_hash: String,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub model_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub known_ped_model: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outfit_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub known_ped_outfit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_hash: Option<String>,
}

/// One placed vehicle, prop/object, or secondary entity (`0x279a8513`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityPlacement {
    pub stage_hash: String,
    pub entity_hash: String,
    pub name_hash: String,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub model_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// One placed coordinate / waypoint (`0x9afeeacb`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaypointPlacement {
    pub stage_hash: String,
    pub entity_hash: String,
    pub name_hash: String,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
}

/// One placed oriented box / trigger volume (`0x8e1bce4e`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumePlacement {
    pub stage_hash: String,
    pub entity_hash: String,
    pub name_hash: String,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_hash: Option<String>,
}

/// One placed sphere / checkpoint marker (`0xd3f3e143`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpherePlacement {
    pub stage_hash: String,
    pub entity_hash: String,
    pub name_hash: String,
    pub position: [f32; 3],
    pub heading: f32,
    pub radius: f32,
}

/// One decoded `0xf4fc446b` story mission layout PSO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoryLayout {
    pub entry_id: String,
    pub offset: u64,
    pub name_hash: String,
    pub version: i32,
    pub stage_hashes: Vec<String>,
    pub group_hashes: Vec<String>,
    pub peds: Vec<PedPlacement>,
    pub vehicles: Vec<EntityPlacement>,
    pub objects: Vec<EntityPlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary_entities: Vec<EntityPlacement>,
    pub waypoints: Vec<WaypointPlacement>,
    pub volumes: Vec<VolumePlacement>,
    pub spheres: Vec<SpherePlacement>,
}

/// Compact per-layout entry written into `summary.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoryLayoutIndexRow {
    pub entry_id: String,
    pub name_hash: String,
    pub stages: usize,
    pub groups: usize,
    pub peds: usize,
    pub vehicles: usize,
    pub objects: usize,
    pub secondary_entities: usize,
    pub waypoints: usize,
    pub volumes: usize,
    pub spheres: usize,
}

/// Aggregate census across all decoded `0xf4fc446b` files in an archive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoryLayoutsSummary {
    pub archive: String,
    pub pso_scanned: usize,
    pub layouts_decoded: usize,
    pub stages: usize,
    pub groups: usize,
    pub peds: usize,
    pub peds_known_model: usize,
    pub peds_named: usize,
    pub peds_known_outfit: usize,
    pub unique_ped_models: usize,
    pub unique_ped_outfits: usize,
    pub vehicles: usize,
    pub vehicles_named: usize,
    pub unique_vehicle_models: usize,
    pub objects: usize,
    pub objects_named: usize,
    pub unique_object_models: usize,
    pub secondary_entities: usize,
    pub waypoints: usize,
    pub volumes: usize,
    pub spheres: usize,
    pub world_min: Option<[f32; 3]>,
    pub world_max: Option<[f32; 3]>,
}

fn hex32(v: u32) -> String {
    format!("{v:08x}")
}

fn hex64(v: u64) -> String {
    format!("{v:016x}")
}

fn pool_ref(pso: &Pso, v: u64) -> Option<(u32, usize)> {
    let bi = (v & 0xFFF) as usize;
    let off = (v >> 20) as usize;
    let &(h, size, base) = pso.blocks.get(bi.checked_sub(1)?)?;
    (off < size as usize && base != usize::MAX).then_some((h, base + off))
}

fn field_off(sd: &StructDef, hash: u32) -> Option<usize> {
    sd.members.iter().find(|m| m.hash == hash).map(|m| m.off as usize)
}

fn read_vec3(pso: &Pso, p: usize) -> [f32; 3] {
    [pso.res.f32(p), pso.res.f32(p + 4), pso.res.f32(p + 8)]
}

fn read_0x5c_u32_hashes(pso: &Pso, p: usize) -> Vec<String> {
    let n = (pso.res.u32(p) as usize).min(100_000);
    let Some((_, base)) = pool_ref(pso, pso.res.u64(p + 8)) else { return Vec::new() };
    let mut out = Vec::with_capacity(n.min(256));
    for i in 0..n {
        let o = base + i * 4;
        if o + 4 > pso.res.sys.len() {
            break;
        }
        out.push(hex32(pso.res.u32(o)));
    }
    out
}

/// Walk a two-level `0x71` map (`stage_hash -> (entity_hash -> embedded struct)`)
/// and invoke `f(stage_hash, entity_hash, leaf_struct_def, leaf_offset)` for each leaf.
fn walk_nested_stage_map(
    pso: &Pso,
    root_off: usize,
    map_off: usize,
    mut f: impl FnMut(u32, u32, &StructDef, usize),
) {
    let outer_n = pso.res.u16(root_off + map_off + 16) as usize;
    if outer_n == 0 {
        return;
    }
    let Some((oh, obase)) = pool_ref(pso, pso.res.u64(root_off + map_off + 8)) else { return };
    let Some(osd) = pso.structs.get(&oh) else { return };
    let osz = osd.size as usize;
    if osz == 0 {
        return;
    }
    let okey_off = field_off(osd, FLD_MAP_KEY).unwrap_or(0);
    let oitem_off = field_off(osd, FLD_MAP_ITEM).unwrap_or(8);

    for oi in 0..outer_n {
        let ep = obase + oi * osz;
        if ep + osz > pso.res.sys.len() {
            break;
        }
        let stage_h = pso.res.u32(ep + okey_off);
        let inner_n = pso.res.u16(ep + oitem_off + 16) as usize;
        if inner_n == 0 {
            continue;
        }
        let Some((ih, ibase)) = pool_ref(pso, pso.res.u64(ep + oitem_off + 8)) else { continue };
        let Some(isd) = pso.structs.get(&ih) else { continue };
        let isz = isd.size as usize;
        if isz == 0 {
            continue;
        }
        let ikey_off = field_off(isd, FLD_MAP_KEY).unwrap_or(0);
        let Some(iitem_m) = isd.members.iter().find(|m| m.hash == FLD_MAP_ITEM) else { continue };
        let iitem_off = iitem_m.off as usize;
        let Some(leaf_sd) = pso.structs.get(&iitem_m.extra) else { continue };

        for ii in 0..inner_n {
            let ip = ibase + ii * isz;
            if ip + isz > pso.res.sys.len() {
                break;
            }
            let ent_h = pso.res.u32(ip + ikey_off);
            f(stage_h, ent_h, leaf_sd, ip + iitem_off);
        }
    }
}

/// Decode one `0xf4fc446b` PSO into a [`StoryLayout`].
pub fn decode_pso(entry_id: &str, offset: u64, pso: &Pso, lookup: &LayoutLookup) -> Option<StoryLayout> {
    let root_blk = pso.root?;
    let (rh, _, roff) = *pso.blocks.get(root_blk.checked_sub(1)?)?;
    if rh != STORY_LAYOUT_ROOT || roff == usize::MAX {
        return None;
    }
    let rsd = pso.structs.get(&STORY_LAYOUT_ROOT)?;
    let name_hash = field_off(rsd, FIELD_NAME).map(|o| pso.res.u32(roff + o)).unwrap_or(0);
    let version = field_off(rsd, FIELD_VERSION).map(|o| pso.res.u32(roff + o) as i32).unwrap_or(0);
    let stage_hashes = field_off(rsd, FIELD_STAGE_ORDER).map(|o| read_0x5c_u32_hashes(pso, roff + o)).unwrap_or_default();
    let group_hashes = field_off(rsd, FIELD_GROUP_ORDER).map(|o| read_0x5c_u32_hashes(pso, roff + o)).unwrap_or_default();

    let mut peds = Vec::new();
    if let Some(moff) = field_off(rsd, FIELD_PEDS) {
        walk_nested_stage_map(pso, roff, moff, |stage_h, ent_h, sd, lp| {
            let pos = field_off(sd, FLD_POSITION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let rot = field_off(sd, FLD_ROTATION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let nm = field_off(sd, FIELD_NAME).map(|o| pso.res.u32(lp + o)).unwrap_or(ent_h);
            let mh = field_off(sd, FLD_MODEL).map(|o| pso.res.u32(lp + o)).unwrap_or(0);
            let aid = field_off(sd, FLD_ASSET_ID).map(|o| pso.res.u64(lp + o)).unwrap_or(0);
            let outfit = field_off(sd, FLD_OUTFIT).map(|o| pso.res.u32(lp + o)).unwrap_or(0);
            let extra = field_off(sd, FLD_PED_EXTRA).map(|o| pso.res.u32(lp + o)).unwrap_or(0);
            peds.push(PedPlacement {
                stage_hash: hex32(stage_h),
                entity_hash: hex32(ent_h),
                name_hash: hex32(nm),
                position: pos,
                rotation: rot,
                model_hash: hex32(mh),
                model_name: lookup.model_names.get(&mh).cloned(),
                known_ped_model: mh != 0 && lookup.known_ped_models.contains(&mh),
                asset_id: (aid != 0).then(|| hex64(aid)),
                outfit_hash: (outfit != 0).then(|| hex32(outfit)),
                known_ped_outfit: outfit != 0 && lookup.known_ped_outfits.contains(&outfit),
                extra_hash: (extra != 0).then(|| hex32(extra)),
            });
        });
    }

    let read_entities = |field_hash: u32, slot: Option<&str>| -> Vec<EntityPlacement> {
        let mut list = Vec::new();
        if let Some(moff) = field_off(rsd, field_hash) {
            walk_nested_stage_map(pso, roff, moff, |stage_h, ent_h, sd, lp| {
                let pos = field_off(sd, FLD_POSITION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
                let rot = field_off(sd, FLD_ROTATION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
                let nm = field_off(sd, FIELD_NAME).map(|o| pso.res.u32(lp + o)).unwrap_or(ent_h);
                let mh = field_off(sd, FLD_MODEL).map(|o| pso.res.u32(lp + o)).unwrap_or(0);
                let aid = field_off(sd, FLD_ASSET_ID).map(|o| pso.res.u64(lp + o)).unwrap_or(0);
                list.push(EntityPlacement {
                    stage_hash: hex32(stage_h),
                    entity_hash: hex32(ent_h),
                    name_hash: hex32(nm),
                    position: pos,
                    rotation: rot,
                    model_hash: hex32(mh),
                    model_name: lookup.model_names.get(&mh).cloned(),
                    asset_id: (aid != 0).then(|| hex64(aid)),
                    slot: slot.map(str::to_string),
                });
            });
        }
        list
    };

    let vehicles = read_entities(FIELD_VEHICLES, None);
    let objects = read_entities(FIELD_OBJECTS, None);
    let mut secondary_entities = read_entities(FIELD_SECONDARY_1E8, Some("slot_1e8"));
    secondary_entities.extend(read_entities(FIELD_SECONDARY_230, Some("slot_230")));

    let mut waypoints = Vec::new();
    if let Some(moff) = field_off(rsd, FIELD_WAYPOINTS) {
        walk_nested_stage_map(pso, roff, moff, |stage_h, ent_h, sd, lp| {
            let pos = field_off(sd, FLD_POSITION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let rot = field_off(sd, FLD_ROTATION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let nm = field_off(sd, FIELD_NAME).map(|o| pso.res.u32(lp + o)).unwrap_or(ent_h);
            waypoints.push(WaypointPlacement {
                stage_hash: hex32(stage_h),
                entity_hash: hex32(ent_h),
                name_hash: hex32(nm),
                position: pos,
                rotation: rot,
            });
        });
    }

    let mut volumes = Vec::new();
    if let Some(moff) = field_off(rsd, FIELD_VOLUMES) {
        walk_nested_stage_map(pso, roff, moff, |stage_h, ent_h, sd, lp| {
            let pos = field_off(sd, FLD_POSITION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let rot = field_off(sd, FLD_ROTATION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let scale = field_off(sd, FLD_SCALE).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let nm = field_off(sd, FIELD_NAME).map(|o| pso.res.u32(lp + o)).unwrap_or(ent_h);
            let tag = field_off(sd, FLD_VOLUME_TAG).map(|o| pso.res.u32(lp + o)).unwrap_or(0);
            volumes.push(VolumePlacement {
                stage_hash: hex32(stage_h),
                entity_hash: hex32(ent_h),
                name_hash: hex32(nm),
                position: pos,
                rotation: rot,
                scale,
                tag_hash: (tag != 0).then(|| hex32(tag)),
            });
        });
    }

    let mut spheres = Vec::new();
    if let Some(moff) = field_off(rsd, FIELD_SPHERES) {
        walk_nested_stage_map(pso, roff, moff, |stage_h, ent_h, sd, lp| {
            let pos = field_off(sd, FLD_POSITION).map(|o| read_vec3(pso, lp + o)).unwrap_or([0.0; 3]);
            let nm = field_off(sd, FIELD_NAME).map(|o| pso.res.u32(lp + o)).unwrap_or(ent_h);
            let heading = field_off(sd, FLD_HEADING).map(|o| pso.res.f32(lp + o)).unwrap_or(0.0);
            let radius = field_off(sd, FLD_RADIUS).map(|o| pso.res.f32(lp + o)).unwrap_or(0.0);
            spheres.push(SpherePlacement {
                stage_hash: hex32(stage_h),
                entity_hash: hex32(ent_h),
                name_hash: hex32(nm),
                position: pos,
                heading,
                radius,
            });
        });
    }

    Some(StoryLayout {
        entry_id: entry_id.to_string(),
        offset,
        name_hash: hex32(name_hash),
        version,
        stage_hashes,
        group_hashes,
        peds,
        vehicles,
        objects,
        secondary_entities,
        waypoints,
        volumes,
        spheres,
    })
}

fn expand_bounds(min: &mut Option<[f32; 3]>, max: &mut Option<[f32; 3]>, p: [f32; 3]) {
    if !p.iter().all(|v| v.is_finite()) || (p[0] == 0.0 && p[1] == 0.0 && p[2] == 0.0) {
        return;
    }
    if p[0].abs() > 25_000.0 || p[1].abs() > 25_000.0 || p[2].abs() > 10_000.0 {
        return;
    }
    match (min.as_mut(), max.as_mut()) {
        (Some(lo), Some(hi)) => {
            for k in 0..3 {
                if p[k] < lo[k] {
                    lo[k] = p[k];
                }
                if p[k] > hi[k] {
                    hi[k] = p[k];
                }
            }
        }
        _ => {
            *min = Some(p);
            *max = Some(p);
        }
    }
}

/// Extract all `0xf4fc446b` story mission layouts from an indexed archive
/// (typically `pack/story000/story000_script.rpf`).
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<(StoryLayoutsSummary, Vec<StoryLayout>)> {
    let ix = scan::load_index(&scan::index_path(&work.join("index"), &archive.id))?;
    let lookup = LayoutLookup::load(work);
    let psos: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == Kind::Pso).collect();

    let mut layouts: Vec<StoryLayout> = psos
        .par_iter()
        .filter_map(|e| {
            let raw = scan::read_entry(&archive.path, e).ok()?;
            let parsed = pso::parse(&raw)?;
            decode_pso(&e.id, e.off, &parsed, &lookup)
        })
        .collect();
    layouts.sort_by_key(|l| l.offset);

    let mut summary = StoryLayoutsSummary {
        archive: archive.id.clone(),
        pso_scanned: psos.len(),
        layouts_decoded: layouts.len(),
        ..Default::default()
    };
    let mut u_ped_models = HashSet::new();
    let mut u_ped_outfits = HashSet::new();
    let mut u_veh_models = HashSet::new();
    let mut u_obj_models = HashSet::new();

    for l in &layouts {
        summary.stages += l.stage_hashes.len();
        summary.groups += l.group_hashes.len();
        summary.peds += l.peds.len();
        summary.vehicles += l.vehicles.len();
        summary.objects += l.objects.len();
        summary.secondary_entities += l.secondary_entities.len();
        summary.waypoints += l.waypoints.len();
        summary.volumes += l.volumes.len();
        summary.spheres += l.spheres.len();

        for p in &l.peds {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, p.position);
            if p.model_hash != "00000000" {
                u_ped_models.insert(p.model_hash.clone());
            }
            if p.known_ped_model {
                summary.peds_known_model += 1;
            }
            if p.model_name.is_some() {
                summary.peds_named += 1;
            }
            if let Some(oh) = &p.outfit_hash {
                u_ped_outfits.insert(oh.clone());
            }
            if p.known_ped_outfit {
                summary.peds_known_outfit += 1;
            }
        }
        for v in &l.vehicles {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, v.position);
            if v.model_hash != "00000000" {
                u_veh_models.insert(v.model_hash.clone());
            }
            if v.model_name.is_some() {
                summary.vehicles_named += 1;
            }
        }
        for o in &l.objects {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, o.position);
            if o.model_hash != "00000000" {
                u_obj_models.insert(o.model_hash.clone());
            }
            if o.model_name.is_some() {
                summary.objects_named += 1;
            }
        }
        for w in &l.waypoints {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, w.position);
        }
        for vol in &l.volumes {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, vol.position);
        }
        for sp in &l.spheres {
            expand_bounds(&mut summary.world_min, &mut summary.world_max, sp.position);
        }
    }

    summary.unique_ped_models = u_ped_models.len();
    summary.unique_ped_outfits = u_ped_outfits.len();
    summary.unique_vehicle_models = u_veh_models.len();
    summary.unique_object_models = u_obj_models.len();

    Ok((summary, layouts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_sec(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(body);
    }

    fn write_vec3(buf: &mut [u8], off: usize, v: [f32; 3]) {
        for (i, x) in v.iter().enumerate() {
            buf[off + i * 4..off + i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }

    #[test]
    fn decodes_synthetic_story_layout_pso() {
        let stage_h = 0x1111_0001u32;
        let group_h = 0x2222_0001u32;
        let ped_ent = 0x3333_0001u32;
        let ped_model = joaat("sample_ped_01");
        let ped_outfit = 0x4444_0001u32;
        let obj_ent = 0x5555_0001u32;
        let obj_model = joaat("sample_prop_01");
        let wp_ent = 0x6666_0001u32;
        let vol_ent = 0x7777_0001u32;
        let sph_ent = 0x8888_0001u32;

        // Block 1 (0x4d): [stage_h, group_h]
        let mut b1 = Vec::new();
        b1.extend_from_slice(&stage_h.to_le_bytes());
        b1.extend_from_slice(&group_h.to_le_bytes());

        // Block 2 (0x101, sz=80): ped inner map entry { key@0, item(0x669e0ddd)@16 }
        let mut b2 = vec![0u8; 80];
        b2[0..4].copy_from_slice(&ped_ent.to_le_bytes());
        write_vec3(&mut b2, 16, [10.0, 20.0, 3.5]);
        write_vec3(&mut b2, 32, [0.0, 0.0, 1.5]);
        b2[48..52].copy_from_slice(&ped_ent.to_le_bytes());
        b2[52..56].copy_from_slice(&ped_model.to_le_bytes());
        b2[56..64].copy_from_slice(&0xabcd_0000_0000_0001u64.to_le_bytes());
        b2[64..68].copy_from_slice(&ped_outfit.to_le_bytes());

        // Block 3 (0x102, sz=64): object inner map entry { key@0, item(0x279a8513)@16 }
        let mut b3 = vec![0u8; 64];
        b3[0..4].copy_from_slice(&obj_ent.to_le_bytes());
        write_vec3(&mut b3, 16, [12.0, 22.0, 3.0]);
        write_vec3(&mut b3, 32, [0.0, 0.0, 0.25]);
        b3[48..52].copy_from_slice(&obj_ent.to_le_bytes());
        b3[52..56].copy_from_slice(&obj_model.to_le_bytes());
        b3[56..64].copy_from_slice(&0xabcd_0000_0000_0002u64.to_le_bytes());

        // Block 4 (0x103, sz=64): waypoint inner map entry { key@0, item(0x9afeeacb)@16 }
        let mut b4 = vec![0u8; 64];
        b4[0..4].copy_from_slice(&wp_ent.to_le_bytes());
        write_vec3(&mut b4, 16, [50.0, 60.0, 4.0]);
        write_vec3(&mut b4, 32, [0.0, 0.0, 3.14]);
        b4[48..52].copy_from_slice(&wp_ent.to_le_bytes());

        // Block 5 (0x104, sz=80): volume inner map entry { key@0, item(0x8e1bce4e)@16 }
        let mut b5 = vec![0u8; 80];
        b5[0..4].copy_from_slice(&vol_ent.to_le_bytes());
        write_vec3(&mut b5, 16, [100.0, 200.0, 5.0]);
        write_vec3(&mut b5, 32, [0.0, 0.0, 0.5]);
        write_vec3(&mut b5, 48, [12.0, 8.0, 4.0]);
        b5[64..68].copy_from_slice(&vol_ent.to_le_bytes());
        b5[68..72].copy_from_slice(&0x9999_0001u32.to_le_bytes());

        // Block 6 (0x105, sz=48): sphere inner map entry { key@0, item(0xd3f3e143)@16 }
        let mut b6 = vec![0u8; 48];
        b6[0..4].copy_from_slice(&sph_ent.to_le_bytes());
        write_vec3(&mut b6, 16, [-5.0, -10.0, 2.0]);
        b6[32..36].copy_from_slice(&sph_ent.to_le_bytes());
        b6[36..40].copy_from_slice(&1.25f32.to_le_bytes());
        b6[40..44].copy_from_slice(&15.0f32.to_le_bytes());

        // Block 7 (0x100, sz=32 * 5): outer stage-map entries pointing to blocks 2..6
        let mut b7 = vec![0u8; 5 * 32];
        for (idx, inner_blk) in [2u64, 3, 4, 5, 6].into_iter().enumerate() {
            let o = idx * 32;
            b7[o..o + 4].copy_from_slice(&stage_h.to_le_bytes());
            b7[o + 8..o + 16].copy_from_slice(&1u64.to_le_bytes());
            b7[o + 16..o + 24].copy_from_slice(&inner_blk.to_le_bytes());
            b7[o + 24..o + 26].copy_from_slice(&1u16.to_le_bytes());
            b7[o + 26..o + 28].copy_from_slice(&1u16.to_le_bytes());
        }

        // Block 8 (STORY_LAYOUT_ROOT, sz=208)
        let mut b8 = vec![0u8; 208];
        b8[8..12].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        b8[12..16].copy_from_slice(&1i32.to_le_bytes());
        // Stage order @ +16 (count=1, ptr=blk1 off 0)
        b8[16..20].copy_from_slice(&1u32.to_le_bytes());
        b8[24..32].copy_from_slice(&1u64.to_le_bytes());
        // Group order @ +32 (count=1, ptr=blk1 off 4)
        b8[32..36].copy_from_slice(&1u32.to_le_bytes());
        b8[40..48].copy_from_slice(&((4u64 << 20) | 1u64).to_le_bytes());
        // 5 outer 0x71 maps at +48, +72, +96, +120, +144 pointing to b7[0..5]
        for (idx, moff) in [48usize, 72, 96, 120, 144].into_iter().enumerate() {
            let ptr = (((idx * 32) as u64) << 20) | 7u64;
            b8[moff..moff + 8].copy_from_slice(&1u64.to_le_bytes());
            b8[moff + 8..moff + 16].copy_from_slice(&ptr.to_le_bytes());
            b8[moff + 16..moff + 18].copy_from_slice(&1u16.to_le_bytes());
            b8[moff + 18..moff + 20].copy_from_slice(&1u16.to_le_bytes());
        }

        let blocks_raw: Vec<(u32, Vec<u8>)> = vec![
            (0x4d, b1),
            (0x101, b2),
            (0x102, b3),
            (0x103, b4),
            (0x104, b5),
            (0x105, b6),
            (0x100, b7),
            (STORY_LAYOUT_ROOT, b8),
        ];

        let mut psin = Vec::new();
        for (h, data) in &blocks_raw {
            psin.extend_from_slice(&h.to_le_bytes());
            psin.extend_from_slice(&(data.len() as u32).to_le_bytes());
            psin.extend_from_slice(&[0xaa; 8]);
        }
        for (_, data) in &blocks_raw {
            let cur = 8 + psin.len();
            let pad = ((cur + 15) & !15) - cur;
            psin.resize(psin.len() + pad, 0);
            psin.extend_from_slice(data);
        }

        let mem = |h: u32, off: u32, ty: u8, r: u16, extra: u32| -> [u8; 16] {
            let mut b = [0u8; 16];
            b[0..4].copy_from_slice(&h.to_le_bytes());
            b[4..8].copy_from_slice(&off.to_le_bytes());
            b[8] = ty;
            b[10..12].copy_from_slice(&r.to_le_bytes());
            b[12..16].copy_from_slice(&extra.to_le_bytes());
            b
        };

        let sdefs: Vec<(u64, u32, Vec<[u8; 16]>)> = vec![
            (
                STORY_LAYOUT_ROOT as u64,
                208,
                vec![
                    mem(FIELD_NAME, 8, 0x4d, 0, 0),
                    mem(FIELD_VERSION, 12, 0x14, 0, 0),
                    mem(FIELD_STAGE_ORDER, 16, 0x5c, 0, 0),
                    mem(FIELD_GROUP_ORDER, 32, 0x5c, 0, 0),
                    mem(FIELD_PEDS, 48, 0x71, 0, 0),
                    mem(FIELD_OBJECTS, 72, 0x71, 0, 0),
                    mem(FIELD_WAYPOINTS, 96, 0x71, 0, 0),
                    mem(FIELD_VOLUMES, 120, 0x71, 0, 0),
                    mem(FIELD_SPHERES, 144, 0x71, 0, 0),
                ],
            ),
            (0x100, 32, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 8, 0x71, 0, 0)]),
            (0x101, 80, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 16, 0x05, 0, 0x669e_0ddd)]),
            (0x102, 64, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 16, 0x05, 0, 0x279a_8513)]),
            (0x103, 64, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 16, 0x05, 0, 0x9afe_eacb)]),
            (0x104, 80, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 16, 0x05, 0, 0x8e1b_ce4e)]),
            (0x105, 48, vec![mem(FLD_MAP_KEY, 0, 0x4d, 0, 0), mem(FLD_MAP_ITEM, 16, 0x05, 0, 0xd3f3_e143)]),
            (
                0x669e_0ddd,
                64,
                vec![
                    mem(FLD_POSITION, 0, 0x33, 0, 0),
                    mem(FLD_ROTATION, 16, 0x33, 0, 0),
                    mem(FIELD_NAME, 32, 0x4d, 0, 0),
                    mem(FLD_MODEL, 36, 0x4a, 0, 0),
                    mem(FLD_ASSET_ID, 40, 0x4f, 0, 0),
                    mem(FLD_OUTFIT, 48, 0x4a, 0, 0),
                ],
            ),
            (
                0x279a_8513,
                48,
                vec![
                    mem(FLD_POSITION, 0, 0x33, 0, 0),
                    mem(FLD_ROTATION, 16, 0x33, 0, 0),
                    mem(FIELD_NAME, 32, 0x4d, 0, 0),
                    mem(FLD_MODEL, 36, 0x4a, 0, 0),
                    mem(FLD_ASSET_ID, 40, 0x4f, 0, 0),
                ],
            ),
            (
                0x9afe_eacb,
                48,
                vec![
                    mem(FLD_POSITION, 0, 0x33, 0, 0),
                    mem(FLD_ROTATION, 16, 0x33, 0, 0),
                    mem(FIELD_NAME, 32, 0x4d, 0, 0),
                ],
            ),
            (
                0x8e1b_ce4e,
                64,
                vec![
                    mem(FLD_POSITION, 0, 0x33, 0, 0),
                    mem(FLD_ROTATION, 16, 0x33, 0, 0),
                    mem(FLD_SCALE, 32, 0x33, 0, 0),
                    mem(FIELD_NAME, 48, 0x4d, 0, 0),
                    mem(FLD_VOLUME_TAG, 52, 0x4a, 0, 0),
                ],
            ),
            (
                0xd3f3_e143,
                32,
                vec![
                    mem(FLD_POSITION, 0, 0x33, 0, 0),
                    mem(FIELD_NAME, 16, 0x4d, 0, 0),
                    mem(FLD_HEADING, 20, 0x21, 0, 0),
                    mem(FLD_RADIUS, 24, 0x21, 0, 0),
                ],
            ),
        ];

        let mut lsch = Vec::new();
        for (h64, sz, mems) in &sdefs {
            lsch.extend_from_slice(&h64.to_le_bytes());
            lsch.extend_from_slice(&0u64.to_le_bytes());
            lsch.extend_from_slice(&[0xaa; 8]);
            lsch.extend_from_slice(&sz.to_le_bytes());
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&(mems.len() as u16).to_le_bytes());
        }
        for (_, _, mems) in &sdefs {
            for m in mems {
                lsch.extend_from_slice(m);
            }
        }

        let mut lrsc = vec![0u8; 80];
        lrsc[..5].copy_from_slice(b"0DRPz");
        lrsc[0x10..0x14].copy_from_slice(&8u32.to_le_bytes());

        let mut raw = Vec::new();
        push_sec(&mut raw, b"PSIN", &psin);
        push_sec(&mut raw, b"LSCH", &lsch);
        push_sec(&mut raw, b"LRSC", &lrsc);

        let parsed = pso::parse(&raw).expect("valid synthetic story layout PSO");
        let mut lookup = LayoutLookup::default();
        lookup.insert_name("sample_ped_01");
        lookup.insert_name("sample_prop_01");
        lookup.known_ped_models.insert(ped_model);
        lookup.known_ped_outfits.insert(ped_outfit);

        let lay = decode_pso("synthetic@0", 0, &parsed, &lookup).expect("decoded layout");
        assert_eq!(lay.name_hash, "deadbeef");
        assert_eq!(lay.version, 1);
        assert_eq!(lay.stage_hashes, vec!["11110001"]);
        assert_eq!(lay.group_hashes, vec!["22220001"]);
        assert_eq!(lay.peds.len(), 1);
        assert_eq!(lay.peds[0].model_name.as_deref(), Some("sample_ped_01"));
        assert!(lay.peds[0].known_ped_model);
        assert!(lay.peds[0].known_ped_outfit);
        assert_eq!(lay.peds[0].outfit_hash.as_deref(), Some("44440001"));
        assert_eq!(lay.objects.len(), 1);
        assert_eq!(lay.objects[0].model_name.as_deref(), Some("sample_prop_01"));
        assert_eq!(lay.waypoints.len(), 1);
        assert_eq!(lay.waypoints[0].position, [50.0, 60.0, 4.0]);
        assert_eq!(lay.volumes.len(), 1);
        assert_eq!(lay.volumes[0].scale, [12.0, 8.0, 4.0]);
        assert_eq!(lay.spheres.len(), 1);
        assert_eq!(lay.spheres[0].radius, 15.0);
    }
}
