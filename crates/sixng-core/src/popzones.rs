//! World population schedules, zone model-set schedules, scenario point
//! manifests, and GameShapes layer manifests (`levels.rpf` PSOs,
//! `sixng popzones`).
//!
//! Decodes four world-population & spatial-manifest PSO formats in `levels.rpf`:
//!
//! 1. **`CPopScheduleList` (`0x3ae4b192`, `2.14 MB`)**:
//!    - `137` `CPopSchedule` (`0xc46f7dd8`) schedules
//!    - `1,334` `PopGroup` assignments (`0x1ae5437f`, 88 B: inline `0x3a1f2351`
//!      72 B + 12 two-hour spawn-weight bytes `0x840a5c6f` at `+0x48`)
//!    - `2,651` group items (`0xd2ff10c8`, 56 B), `9,763` sub-entries
//!      (`0xd403984c`, 48 B), and `1,288` override records (`0x52899eb9`, 24 B)
//!
//! 2. **Zone ModelSet Schedules (`0x84ad3cfd`, `411 KB`)**:
//!    - `751` named zone schedules (`0xb0e8c51c`, 24 B, e.g. `BEACH`)
//!    - `1,310` time-of-day windows (`0x480a91d7`, 104 B: `StartTime`, `EndTime`,
//!      `Flags`, `DesiredCount`, `Density`, `ModelSets`)
//!    - `9,040` `ModelSet` weighted spawn records (`0xd65bc8f8`, 24 B)
//!    - `8` population budget tiers (`0x436d7d1c`, 40 B + `64` `0xea2fe81f` rules)
//!
//! 3. **`CScenarioPointManifest` (`0x54fa14df`, `63 KB`)**:
//!    - `1,358` scenario groups (`0xc9aedc3f`, 8 B: `Name` + 3 boolean flags)
//!
//! 4. **GameShapes Layer Manifests (`0xb00ffafc` × `64` PSOs)**:
//!    - Regional catalog of GameShapes layers (`0xec610df1`, 280 B: `Group`,
//!      `Color`, `enabled`, `Name`, and `platform:/levels/...` layer path)

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::Meta;
use crate::pso::{self, EnumDef};
use crate::scan::Entry;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

pub const POP_SCHEDULE_LIST_STRUCT: u32 = 0x3ae4_b192;
pub const POP_SCHEDULE_STRUCT: u32 = 0xc46f_7dd8;
pub const POP_GROUP_SLOT_STRUCT: u32 = 0x1ae5_437f;
pub const POP_GROUP_ITEM_STRUCT: u32 = 0xd2ff_10c8;
pub const POP_GROUP_SUB_STRUCT: u32 = 0xd403_984c;
pub const POP_GROUP_OVERRIDE_STRUCT: u32 = 0x5289_9eb9;

pub const ZONE_MODELSET_ROOT_STRUCT: u32 = 0x84ad_3cfd;
pub const ZONE_MODELSET_ZONE_STRUCT: u32 = 0xb0e8_c51c;
pub const ZONE_MODELSET_WINDOW_STRUCT: u32 = 0x480a_91d7;
pub const ZONE_MODELSET_ENTRY_STRUCT: u32 = 0xd65b_c8f8;
pub const ZONE_MODELSET_BUDGET_STRUCT: u32 = 0x436d_7d1c;

pub const SCENARIO_MANIFEST_STRUCT: u32 = 0x54fa_14df;
pub const SCENARIO_GROUP_STRUCT: u32 = 0xc9ae_dc3f;

pub const GAMESHAPES_MANIFEST_STRUCT: u32 = 0xb00f_fafc;
pub const GAMESHAPES_LAYER_STRUCT: u32 = 0xec61_0df1;

// ============================================================================
// 1. CPopScheduleList (0x3ae4b192)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct PopGroupSubEntry {
    pub flag_0: bool,
    pub weight: u8,
    pub model_or_tag_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub flag_28: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PopGroupItem {
    pub group_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub weight: u8,
    pub sub_entries: Vec<PopGroupSubEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PopGroupAssignment {
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tag_hash: String,
    /// 12 two-hour spawn-weight bins across the 24-hour day (00:00..24:00).
    pub hourly_weights_2h: [u8; 12],
    pub meta_bytes: [u8; 3],
    pub enabled_flag: bool,
    pub override_weights: Vec<u8>,
    pub items: Vec<PopGroupItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PopSchedule {
    pub index: usize,
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub pop_groups: Vec<PopGroupAssignment>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PopScheduleListFile {
    pub entry_id: String,
    pub schedules: Vec<PopSchedule>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<(i64, String)>>,
}

// ============================================================================
// 2. Zone ModelSet Schedules (0x84ad3cfd)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ZoneModelSetEntry {
    pub model_set_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub weight: u32,
    pub min_count: u32,
    pub max_count: u32,
    pub group_hash: String,
    pub flag_a: bool,
    pub flag_b: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneScheduleWindow {
    pub start_time: String,
    pub end_time: String,
    pub flags: u32,
    pub tag_hash: String,
    pub desired_count_enum: u32,
    pub density_enum: u32,
    pub limits: [u32; 4],
    pub model_sets: Vec<ZoneModelSetEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneModelSetSchedule {
    pub index: usize,
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub windows: Vec<ZoneScheduleWindow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneBudgetRule {
    pub category_enum: u32,
    pub min_val: u32,
    pub max_val: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneBudgetTier {
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub limit_a: u32,
    pub limit_b: u32,
    pub scale_a: f32,
    pub scale_b: f32,
    pub rules: Vec<ZoneBudgetRule>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ZoneModelSetFile {
    pub entry_id: String,
    pub zones: Vec<ZoneModelSetSchedule>,
    pub budgets: Vec<ZoneBudgetTier>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<(i64, String)>>,
}

// ============================================================================
// 3. CScenarioPointManifest (0x54fa14df)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioManifestGroup {
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub flag_a: bool,
    pub flag_b: bool,
    pub flag_c: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioManifestFile {
    pub entry_id: String,
    pub name_hash: String,
    pub version: i32,
    pub groups: Vec<ScenarioManifestGroup>,
}

// ============================================================================
// 4. GameShapes Layer Manifests (0xb00ffafc)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct GameShapesLayerRef {
    pub group_hash: String,
    pub sub_hash: String,
    pub color_rgba: String,
    pub enabled: bool,
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub path: String,
    pub extra_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameShapesManifestFile {
    pub entry_id: String,
    pub name_hash: String,
    pub enabled: bool,
    pub layers: Vec<GameShapesLayerRef>,
}

// ============================================================================
// Combined Dataset
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct Dataset {
    pub pop_schedules: Vec<PopScheduleListFile>,
    pub zone_modelsets: Vec<ZoneModelSetFile>,
    pub scenario_manifests: Vec<ScenarioManifestFile>,
    pub gameshapes_manifests: Vec<GameShapesManifestFile>,
}

// ============================================================================
// Helpers
// ============================================================================

fn iter_array_52(meta: &Meta, arr_off: usize, inline_stride: usize) -> Vec<(u32, usize)> {
    let r = meta.r;
    if arr_off + 10 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u16(arr_off + 8) as usize;
    if cnt == 0 {
        return Vec::new();
    }
    let Some((bh, base)) = meta.ptr(r.u64(arr_off)) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cnt);
    if bh == 7 {
        for i in 0..cnt {
            let p = base + i * 8;
            if p + 8 > r.sys.len() {
                break;
            }
            if let Some(target) = meta.ptr(r.u64(p)) {
                out.push(target);
            }
        }
    } else if inline_stride > 0 {
        for i in 0..cnt {
            let p = base + i * inline_stride;
            if p + inline_stride > r.sys.len() {
                break;
            }
            out.push((bh, p));
        }
    }
    out
}

fn iter_array_5c(meta: &Meta, arr_off: usize, inline_stride: usize) -> Vec<(u32, usize)> {
    let r = meta.r;
    if arr_off + 16 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u32(arr_off) as usize;
    if cnt == 0 || cnt > 100_000 {
        return Vec::new();
    }
    let Some((bh, base)) = meta.ptr(r.u64(arr_off + 8)) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cnt);
    if bh == 7 {
        for i in 0..cnt {
            let p = base + i * 8;
            if p + 8 > r.sys.len() {
                break;
            }
            if let Some(target) = meta.ptr(r.u64(p)) {
                out.push(target);
            }
        }
    } else if inline_stride > 0 {
        for i in 0..cnt {
            let p = base + i * inline_stride;
            if p + inline_stride > r.sys.len() {
                break;
            }
            out.push((bh, p));
        }
    }
    out
}

fn read_at_string(meta: &Meta, off: usize) -> String {
    let r = meta.r;
    if off + 16 > r.sys.len() {
        return String::new();
    }
    let b15 = r.sys[off + 15];
    if (b15 & 0x80) != 0 {
        let len = (b15 & 0x7f) as usize;
        let end = (off + len.min(15)).min(r.sys.len());
        return String::from_utf8_lossy(&r.sys[off..end])
            .trim_end_matches('\0')
            .to_string();
    }
    if let Some((_, base)) = meta.ptr(r.u64(off)) {
        if base < r.sys.len() {
            let slice = &r.sys[base..(base + 128).min(r.sys.len())];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            return String::from_utf8_lossy(&slice[..end]).to_string();
        }
    }
    String::new()
}

fn read_fixed_cstr(buf: &[u8], off: usize, max_len: usize) -> String {
    if off >= buf.len() {
        return String::new();
    }
    let slice = &buf[off..(off + max_len).min(buf.len())];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).to_string()
}

fn format_enums(enums: &HashMap<u32, EnumDef>) -> BTreeMap<String, Vec<(i64, String)>> {
    let mut out = BTreeMap::new();
    for (&h, ed) in enums {
        let vals = ed
            .values
            .iter()
            .map(|v| (v.value, format!("{:08x}", v.name_hash)))
            .collect();
        out.insert(format!("{h:08x}"), vals);
    }
    out
}

fn lookup(h: u32) -> Option<String> {
    if h == 0 {
        return None;
    }
    crate::names::lookup(h, crate::names::Ctx::Field)
}

// ============================================================================
// Decoders
// ============================================================================

fn parse_pop_schedule_list(entry_id: &str, pso: &pso::Pso) -> Option<PopScheduleListFile> {
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(POP_SCHEDULE_LIST_STRUCT).first()?;

    let mut schedules = Vec::new();
    for (index, (_, so)) in iter_array_52(&meta, root_off, 24).into_iter().enumerate() {
        if so + 24 > r.sys.len() {
            continue;
        }
        let s_hash = r.u32(so);
        let mut pop_groups = Vec::new();
        for (_, go) in iter_array_5c(&meta, so + 8, 88) {
            if go + 88 > r.sys.len() {
                continue;
            }
            let g_hash = r.u32(go);
            let mut items = Vec::new();
            for (_, io) in iter_array_5c(&meta, go + 8, 56) {
                if io + 56 > r.sys.len() {
                    continue;
                }
                let ih = r.u32(io);
                let iweight = r.sys[io + 4];
                let mut sub_entries = Vec::new();
                for (_, subo) in iter_array_5c(&meta, io + 8, 48) {
                    if subo + 48 > r.sys.len() {
                        continue;
                    }
                    let mh = r.u32(subo + 0x24);
                    sub_entries.push(PopGroupSubEntry {
                        flag_0: r.sys[subo] != 0,
                        weight: r.sys[subo + 0x20],
                        model_or_tag_hash: format!("{mh:08x}"),
                        name: lookup(mh),
                        flag_28: r.sys[subo + 0x28] != 0,
                    });
                }
                items.push(PopGroupItem {
                    group_hash: format!("{ih:08x}"),
                    name: lookup(ih),
                    weight: iweight,
                    sub_entries,
                });
            }

            let override_weights: Vec<u8> = iter_array_5c(&meta, go + 0x28, 24)
                .into_iter()
                .filter_map(|(_, oo)| r.sys.get(oo + 0x10).copied())
                .collect();

            let mut hourly_weights_2h = [0u8; 12];
            hourly_weights_2h.copy_from_slice(&r.sys[go + 0x48..go + 0x54]);

            pop_groups.push(PopGroupAssignment {
                name_hash: format!("{g_hash:08x}"),
                name: lookup(g_hash),
                tag_hash: format!("{:08x}", r.u32(go + 0x40)),
                hourly_weights_2h,
                meta_bytes: [r.sys[go + 0x44], r.sys[go + 0x45], r.sys[go + 0x46]],
                enabled_flag: r.sys[go + 0x47] != 0,
                override_weights,
                items,
            });
        }
        schedules.push(PopSchedule {
            index,
            name_hash: format!("{s_hash:08x}"),
            name: lookup(s_hash),
            pop_groups,
        });
    }

    Some(PopScheduleListFile {
        entry_id: entry_id.to_string(),
        schedules,
        enums: format_enums(&pso.enums),
    })
}

fn parse_zone_modelsets(entry_id: &str, pso: &pso::Pso) -> Option<ZoneModelSetFile> {
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(ZONE_MODELSET_ROOT_STRUCT).first()?;

    let mut zones = Vec::new();
    for (index, (_, zo)) in iter_array_52(&meta, root_off, 24).into_iter().enumerate() {
        if zo + 24 > r.sys.len() {
            continue;
        }
        let z_hash = r.u32(zo);
        let mut windows = Vec::new();
        for (_, wo) in iter_array_52(&meta, zo + 8, 104) {
            if wo + 0x58 > r.sys.len() {
                continue;
            }
            let start_time = read_at_string(&meta, wo);
            let end_time = read_at_string(&meta, wo + 0x10);
            let flags = r.u32(wo + 0x20);
            let tag_hash = format!("{:08x}", r.u32(wo + 0x24));
            let desired_count_enum = r.u32(wo + 0x40);
            let density_enum = r.u32(wo + 0x44);
            let limits = [
                r.u32(wo + 0x48),
                r.u32(wo + 0x4C),
                r.u32(wo + 0x50),
                r.u32(wo + 0x54),
            ];
            let mut model_sets = Vec::new();
            for (_, mo) in iter_array_52(&meta, wo + 0x30, 24) {
                if mo + 24 > r.sys.len() {
                    continue;
                }
                let mh = r.u32(mo);
                model_sets.push(ZoneModelSetEntry {
                    model_set_hash: format!("{mh:08x}"),
                    name: lookup(mh),
                    weight: r.u32(mo + 4),
                    min_count: r.u32(mo + 8),
                    max_count: r.u32(mo + 12),
                    group_hash: format!("{:08x}", r.u32(mo + 16)),
                    flag_a: r.sys[mo + 20] != 0,
                    flag_b: r.sys[mo + 21] != 0,
                });
            }
            windows.push(ZoneScheduleWindow {
                start_time,
                end_time,
                flags,
                tag_hash,
                desired_count_enum,
                density_enum,
                limits,
                model_sets,
            });
        }
        zones.push(ZoneModelSetSchedule {
            index,
            name_hash: format!("{z_hash:08x}"),
            name: lookup(z_hash),
            windows,
        });
    }

    let mut budgets = Vec::new();
    for (_, bo) in iter_array_52(&meta, root_off + 0x10, 40) {
        if bo + 40 > r.sys.len() {
            continue;
        }
        let bh = r.u32(bo);
        let rules: Vec<ZoneBudgetRule> = iter_array_52(&meta, bo + 8, 12)
            .into_iter()
            .filter_map(|(_, ro)| {
                (ro + 12 <= r.sys.len()).then(|| ZoneBudgetRule {
                    category_enum: r.u32(ro),
                    min_val: r.u32(ro + 4),
                    max_val: r.u32(ro + 8),
                })
            })
            .collect();
        budgets.push(ZoneBudgetTier {
            name_hash: format!("{bh:08x}"),
            name: lookup(bh),
            limit_a: r.u32(bo + 0x18),
            limit_b: r.u32(bo + 0x1C),
            scale_a: r.f32(bo + 0x20),
            scale_b: r.f32(bo + 0x24),
            rules,
        });
    }

    Some(ZoneModelSetFile {
        entry_id: entry_id.to_string(),
        zones,
        budgets,
        enums: format_enums(&pso.enums),
    })
}

fn parse_scenario_manifest(entry_id: &str, pso: &pso::Pso) -> Option<ScenarioManifestFile> {
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(SCENARIO_MANIFEST_STRUCT).first()?;
    if root_off + 24 > r.sys.len() {
        return None;
    }
    let name_hash = format!("{:08x}", r.u32(root_off));
    let version = r.u32(root_off + 4) as i32;
    let mut groups = Vec::new();
    for (_, go) in iter_array_5c(&meta, root_off + 8, 8) {
        if go + 8 > r.sys.len() {
            continue;
        }
        let gh = r.u32(go);
        groups.push(ScenarioManifestGroup {
            name_hash: format!("{gh:08x}"),
            name: lookup(gh),
            flag_a: r.sys[go + 4] != 0,
            flag_b: r.sys[go + 5] != 0,
            flag_c: r.sys[go + 6] != 0,
        });
    }
    Some(ScenarioManifestFile {
        entry_id: entry_id.to_string(),
        name_hash,
        version,
        groups,
    })
}

fn parse_gameshapes_manifest(entry_id: &str, pso: &pso::Pso) -> Option<GameShapesManifestFile> {
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(GAMESHAPES_MANIFEST_STRUCT).first()?;
    if root_off + 25 > r.sys.len() {
        return None;
    }
    let name_hash = format!("{:08x}", r.u32(root_off));
    let enabled = r.sys[root_off + 0x18] != 0;
    let mut layers = Vec::new();
    for (_, lo) in iter_array_52(&meta, root_off + 8, 280) {
        if lo + 280 > r.sys.len() {
            continue;
        }
        let nh = r.u32(lo + 0x10);
        layers.push(GameShapesLayerRef {
            group_hash: format!("{:08x}", r.u32(lo)),
            sub_hash: format!("{:08x}", r.u32(lo + 4)),
            color_rgba: format!("{:08x}", r.u32(lo + 8)),
            enabled: r.sys[lo + 0x0C] != 0,
            name_hash: format!("{nh:08x}"),
            name: lookup(nh),
            path: read_fixed_cstr(&r.sys, lo + 0x14, 256),
            extra_hash: format!("{:08x}", r.u32(lo + 0x114)),
        });
    }
    Some(GameShapesManifestFile {
        entry_id: entry_id.to_string(),
        name_hash,
        enabled,
        layers,
    })
}

enum ParsedPso {
    PopSchedules(PopScheduleListFile),
    ZoneModelSets(ZoneModelSetFile),
    ScenarioManifest(ScenarioManifestFile),
    GameShapesManifest(GameShapesManifestFile),
}

/// Scan `Kind::Pso` entries in `archive` (typically `levels.rpf`) for all four
/// world-population & manifest PSO formats in one parallel pass.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> Dataset {
    let psos: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let parsed: Vec<ParsedPso> = psos
        .par_iter()
        .filter_map(|e| {
            let data = crate::scan::read_entry(&archive.path, e).ok()?;
            let pso = pso::parse(&data)?;
            if pso.structs.contains_key(&POP_SCHEDULE_LIST_STRUCT) {
                parse_pop_schedule_list(&e.id, &pso).map(ParsedPso::PopSchedules)
            } else if pso.structs.contains_key(&ZONE_MODELSET_ROOT_STRUCT) {
                parse_zone_modelsets(&e.id, &pso).map(ParsedPso::ZoneModelSets)
            } else if pso.structs.contains_key(&SCENARIO_MANIFEST_STRUCT) {
                parse_scenario_manifest(&e.id, &pso).map(ParsedPso::ScenarioManifest)
            } else if pso.structs.contains_key(&GAMESHAPES_MANIFEST_STRUCT) {
                parse_gameshapes_manifest(&e.id, &pso).map(ParsedPso::GameShapesManifest)
            } else {
                None
            }
        })
        .collect();

    let mut ds = Dataset::default();
    for item in parsed {
        match item {
            ParsedPso::PopSchedules(v) => ds.pop_schedules.push(v),
            ParsedPso::ZoneModelSets(v) => ds.zone_modelsets.push(v),
            ParsedPso::ScenarioManifest(v) => ds.scenario_manifests.push(v),
            ParsedPso::GameShapesManifest(v) => ds.gameshapes_manifests.push(v),
        }
    }
    ds.pop_schedules.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds.zone_modelsets.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds.scenario_manifests.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds.gameshapes_manifests.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds
}

// ============================================================================
// Summaries & Export
// ============================================================================

pub fn summarize(archive_id: &str, ds: &Dataset) -> Value {
    let pop_schedules: usize = ds.pop_schedules.iter().map(|f| f.schedules.len()).sum();
    let pop_groups: usize = ds
        .pop_schedules
        .iter()
        .flat_map(|f| &f.schedules)
        .map(|s| s.pop_groups.len())
        .sum();
    let pop_items: usize = ds
        .pop_schedules
        .iter()
        .flat_map(|f| &f.schedules)
        .flat_map(|s| &s.pop_groups)
        .map(|g| g.items.len())
        .sum();
    let pop_sub_entries: usize = ds
        .pop_schedules
        .iter()
        .flat_map(|f| &f.schedules)
        .flat_map(|s| &s.pop_groups)
        .flat_map(|g| &g.items)
        .map(|it| it.sub_entries.len())
        .sum();
    let pop_overrides: usize = ds
        .pop_schedules
        .iter()
        .flat_map(|f| &f.schedules)
        .flat_map(|s| &s.pop_groups)
        .map(|g| g.override_weights.len())
        .sum();

    let zone_count: usize = ds.zone_modelsets.iter().map(|f| f.zones.len()).sum();
    let zone_windows: usize = ds
        .zone_modelsets
        .iter()
        .flat_map(|f| &f.zones)
        .map(|z| z.windows.len())
        .sum();
    let zone_modelsets: usize = ds
        .zone_modelsets
        .iter()
        .flat_map(|f| &f.zones)
        .flat_map(|z| &z.windows)
        .map(|w| w.model_sets.len())
        .sum();
    let zone_budgets: usize = ds.zone_modelsets.iter().map(|f| f.budgets.len()).sum();

    let scenario_groups: usize = ds.scenario_manifests.iter().map(|f| f.groups.len()).sum();
    let gs_layers: usize = ds.gameshapes_manifests.iter().map(|f| f.layers.len()).sum();
    let gs_enabled_layers: usize = ds
        .gameshapes_manifests
        .iter()
        .flat_map(|f| &f.layers)
        .filter(|l| l.enabled)
        .count();

    json!({
        "archive": archive_id,
        "pop_schedule_list": {
            "files": ds.pop_schedules.len(),
            "schedules": pop_schedules,
            "pop_group_assignments": pop_groups,
            "group_items": pop_items,
            "sub_entries": pop_sub_entries,
            "overrides": pop_overrides,
        },
        "zone_modelset_schedules": {
            "files": ds.zone_modelsets.len(),
            "zones": zone_count,
            "time_windows": zone_windows,
            "model_set_entries": zone_modelsets,
            "budget_tiers": zone_budgets,
        },
        "scenario_point_manifest": {
            "files": ds.scenario_manifests.len(),
            "groups": scenario_groups,
        },
        "gameshapes_layer_manifests": {
            "manifests": ds.gameshapes_manifests.len(),
            "layers": gs_layers,
            "enabled_layers": gs_enabled_layers,
        },
    })
}

fn write_json(path: &Path, v: &Value) -> Result<()> {
    crate::atomic::write(path, serde_json::to_vec_pretty(v)?)?;
    Ok(())
}

/// Export all four world-population & manifest datasets into `<out>/popzones/`.
pub fn export_dataset(archive_id: &str, ds: &Dataset, out_root: &Path) -> Result<Value> {
    let dir = out_root.join("popzones");
    fs::create_dir_all(&dir)?;

    let mut sum = summarize(archive_id, ds);
    write_json(&dir.join("summary.json"), &sum)?;
    write_json(&dir.join("pop_schedules.json"), &json!({"files": ds.pop_schedules}))?;
    write_json(&dir.join("zone_modelsets.json"), &json!({"files": ds.zone_modelsets}))?;
    write_json(&dir.join("scenario_manifest.json"), &json!({"files": ds.scenario_manifests}))?;
    write_json(&dir.join("gameshapes_manifests.json"), &json!({"manifests": ds.gameshapes_manifests}))?;

    sum["out"] = json!(dir);
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_aggregates_all_four_datasets() {
        let ds = Dataset {
            pop_schedules: vec![PopScheduleListFile {
                entry_id: "levels.rpf@1".into(),
                schedules: vec![PopSchedule {
                    index: 0,
                    name_hash: "c1aa17e2".into(),
                    name: None,
                    pop_groups: vec![PopGroupAssignment {
                        name_hash: "4d0b3e1e".into(),
                        name: None,
                        tag_hash: "00000000".into(),
                        hourly_weights_2h: [4; 12],
                        meta_bytes: [0; 3],
                        enabled_flag: true,
                        override_weights: vec![10],
                        items: vec![PopGroupItem {
                            group_hash: "bbf9f554".into(),
                            name: None,
                            weight: 60,
                            sub_entries: vec![PopGroupSubEntry {
                                flag_0: false,
                                weight: 10,
                                model_or_tag_hash: "11223344".into(),
                                name: None,
                                flag_28: false,
                            }],
                        }],
                    }],
                }],
                enums: BTreeMap::new(),
            }],
            zone_modelsets: vec![ZoneModelSetFile {
                entry_id: "levels.rpf@2".into(),
                zones: vec![ZoneModelSetSchedule {
                    index: 0,
                    name_hash: "4f7403a5".into(),
                    name: Some("BEACH".into()),
                    windows: vec![ZoneScheduleWindow {
                        start_time: "00:00".into(),
                        end_time: "24:00".into(),
                        flags: 0,
                        tag_hash: "00000000".into(),
                        desired_count_enum: 0,
                        density_enum: 2,
                        limits: [150, 150, 100, 0],
                        model_sets: vec![ZoneModelSetEntry {
                            model_set_hash: "c2532605".into(),
                            name: None,
                            weight: 50,
                            min_count: 0,
                            max_count: 0,
                            group_hash: "00000000".into(),
                            flag_a: false,
                            flag_b: false,
                        }],
                    }],
                }],
                budgets: vec![],
                enums: BTreeMap::new(),
            }],
            scenario_manifests: vec![ScenarioManifestFile {
                entry_id: "levels.rpf@3".into(),
                name_hash: "00000000".into(),
                version: 0,
                groups: vec![ScenarioManifestGroup {
                    name_hash: "624519ad".into(),
                    name: None,
                    flag_a: true,
                    flag_b: false,
                    flag_c: true,
                }],
            }],
            gameshapes_manifests: vec![GameShapesManifestFile {
                entry_id: "levels.rpf@4".into(),
                name_hash: "11111111".into(),
                enabled: true,
                layers: vec![GameShapesLayerRef {
                    group_hash: "3de172e0".into(),
                    sub_hash: "00000000".into(),
                    color_rgba: "ffffffff".into(),
                    enabled: true,
                    name_hash: "4a04a54b".into(),
                    name: None,
                    path: "platform:/levels/test/layer.pso.meta".into(),
                    extra_hash: "00000000".into(),
                }],
            }],
        };

        let sum = summarize("levels.rpf", &ds);
        assert_eq!(sum["pop_schedule_list"]["schedules"], 1);
        assert_eq!(sum["pop_schedule_list"]["sub_entries"], 1);
        assert_eq!(sum["zone_modelset_schedules"]["zones"], 1);
        assert_eq!(sum["zone_modelset_schedules"]["model_set_entries"], 1);
        assert_eq!(sum["scenario_point_manifest"]["groups"], 1);
        assert_eq!(sum["gameshapes_layer_manifests"]["enabled_layers"], 1);
    }
}
