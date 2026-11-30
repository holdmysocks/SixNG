//! World ambient scenario points (`12b53255`), scenario chaining graphs
//! (`1fced0e2` / edges `9a19b3ae`), and scenario clusters (`cddaba88`) stored
//! inside `levels.rpf` `CMapData` (`0x7a`) resources.
//!
//! ```text
//! CScenarioPoint (0x12b53255, 80 B):
//!   +0x00 Guid         (u64):      unique 64-bit scenario point id
//!   +0x08 ScenarioType (u32):      scenario type hash
//!   +0x0C ModelSet     (u32):      ped/vehicle model-set hash
//!   +0x10 Flags        ([u64; 4]): 256-bit bitset (enum 0x29be262a, 41 named flags)
//!   +0x30 PosHeading   (vec4):     [x, y, z (RAGE Z-up m), heading_rad (-pi..+pi)]
//!   +0x40 Extensions   (0x5c):     count-first array of polymorphic pointers:
//!     - 0x5aebfd29 (32 B): TimeOfDay overrides (0x86518d50[]), TimeTillPedLeaves (u8),
//!                          PedRole (enum 0xb537650b)
//!     - 0xa01d410f (16 B): ClusterId (u64 at +0x08)
//!
//! CScenarioChain (0x1fced0e2, 56 B):
//!   +0x00 MaxUsers (u8), +0x01 Flags (u8), +0x08 ChainId (u64),
//!   +0x10 NodeGuids (0x5c u64[]), +0x20 Edges (0x5c 0x9a19b3ae[]: 24 B)
//!
//! CScenarioCluster (0xcddaba88, 80 B):
//!   +0x00 Guid (u64), +0x08 PointGuids (0x5c u64[]),
//!   +0x20 BoundingSphere (vec4: [cx, cy, cz, radius])
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::{self, Meta};
use crate::pedschedules;
use crate::resource::Resource;
use crate::scan::Entry;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const SCENARIO_POINT: u32 = 0x12b5_3255;
pub const SCENARIO_CHAIN: u32 = 0x1fce_d0e2;
pub const SCENARIO_CHAIN_EDGE: u32 = 0x9a19_b3ae;
pub const SCENARIO_CLUSTER: u32 = 0xcdda_ba88;
pub const EXT_SCHEDULE_PARAMS: u32 = 0x5aeb_fd29;
pub const EXT_TOD_OVERRIDE: u32 = 0x8651_8d50;
pub const EXT_CLUSTER_LINK: u32 = 0xa01d_410f;
pub const SCENARIO_FLAGS_ENUM: u32 = 0x29be_262a;

/// Resolve a bit index `0..256` of `CScenarioPoint.Flags` (`0x29be262a`) to its
/// name from `enum_values.txt`, if known.
pub fn scenario_flag_name(bit: u32) -> Option<&'static str> {
    meta7a::enum_value_name(SCENARIO_FLAGS_ENUM, bit as i64)
}

#[derive(Debug, Clone, Serialize)]
pub struct TodOverride {
    pub time_start: u8,
    pub time_end: u8,
    pub scenario_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_set: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioPoint {
    pub entry_id: String,
    pub guid: String,
    pub scenario_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_set: Option<String>,
    pub position: [f32; 3],
    pub heading_rad: f32,
    #[serde(skip)]
    pub flags: [u64; 4],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flag_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ped_role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_till_ped_leaves: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tod_overrides: Vec<TodOverride>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChainEdge {
    pub from_guid: String,
    pub to_guid: String,
    pub nav_mode: u8,
    pub action: u8,
    pub speed: u8,
    pub extra: i8,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioChain {
    pub entry_id: String,
    pub chain_id: String,
    pub max_users: u8,
    pub flags: u8,
    pub node_guids: Vec<String>,
    pub edges: Vec<ChainEdge>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioCluster {
    pub entry_id: String,
    pub guid: String,
    pub center: [f32; 3],
    pub radius: f32,
    pub point_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub point_guids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioSummary {
    pub archive: String,
    pub metas_scanned: usize,
    pub files_with_points: usize,
    pub files_with_chains: usize,
    pub files_with_clusters: usize,
    pub scenario_points: usize,
    pub scenario_chains: usize,
    pub chain_edges: usize,
    pub chain_edges_resolved: usize,
    pub scenario_clusters: usize,
    pub points_with_cluster: usize,
    pub points_with_tod_overrides: usize,
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub ped_roles: BTreeMap<String, usize>,
    pub top_flags: Vec<(String, usize)>,
    pub top_scenario_types: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Default)]
pub struct ScenarioDataset {
    pub points: Vec<ScenarioPoint>,
    pub chains: Vec<ScenarioChain>,
    pub clusters: Vec<ScenarioCluster>,
    pub metas_scanned: usize,
    pub files_with_points: usize,
    pub files_with_chains: usize,
    pub files_with_clusters: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// World XY bounding box `[min_x, min_y, max_x, max_y]`.
    pub bbox: Option<[f32; 4]>,
    /// Case-insensitive substring filter on named `CScenarioPoint` flag.
    pub flag: Option<String>,
    /// Case-insensitive substring filter on `PedRole`.
    pub role: Option<String>,
    /// Case-insensitive substring filter on `scenario_type`.
    pub scenario: Option<String>,
}

fn resolve_hash(h: u32, names: &HashMap<u32, String>) -> Option<String> {
    if h == 0 {
        return None;
    }
    if let Some(s) = names.get(&h) {
        return Some(s.clone());
    }
    if let Some(s) = crate::names::lookup(h, crate::names::Ctx::Field) {
        return Some(s);
    }
    Some(format!("{h:08x}"))
}

fn active_flag_names(flags: [u64; 4]) -> Vec<String> {
    let mut out = Vec::new();
    for (w_idx, &word) in flags.iter().enumerate() {
        if word == 0 {
            continue;
        }
        let mut w = word;
        while w != 0 {
            let b = w.trailing_zeros();
            let bit = (w_idx as u32) * 64 + b;
            out.push(
                scenario_flag_name(bit)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("bit{bit}")),
            );
            w &= w - 1;
        }
    }
    out
}

fn resource_has_scenarios(r: &Resource) -> bool {
    if !meta7a::is_meta(r) {
        return false;
    }
    let nst = r.u16(0x48) as usize;
    let Some(st) = r.sys_off(r.u64(0x28)) else { return false };
    for i in 0..nst {
        let o = st + 32 * i;
        if o + 4 > r.sys.len() {
            break;
        }
        let h = r.u32(o);
        if h == SCENARIO_POINT || h == SCENARIO_CHAIN || h == SCENARIO_CLUSTER {
            return true;
        }
    }
    false
}

fn read_u64_array_5c(m: &Meta<'_>, p: usize) -> Vec<u64> {
    let r = m.r;
    if p + 16 > r.sys.len() {
        return vec![];
    }
    let n = r.u32(p) as usize;
    if n == 0 || n > 100_000 {
        return vec![];
    }
    let Some((_, base)) = m.ptr(r.u64(p + 8)) else { return vec![] };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let o = base + i * 8;
        if o + 8 <= r.sys.len() {
            out.push(r.u64(o));
        }
    }
    out
}

/// Parse all `CScenarioPoint`, `CScenarioChain`, and `CScenarioCluster` records
/// from one `0x7a` resource.
pub fn parse_resource(
    entry_id: &str,
    r: &Resource,
    names: &HashMap<u32, String>,
) -> (Vec<ScenarioPoint>, Vec<ScenarioChain>, Vec<ScenarioCluster>) {
    if !resource_has_scenarios(r) {
        return (vec![], vec![], vec![]);
    }
    let Some(m) = Meta::parse(r) else { return (vec![], vec![], vec![]) };

    let pt_offs = m.objects(SCENARIO_POINT);
    let mut points = Vec::with_capacity(pt_offs.len());
    for o in pt_offs {
        if o + 80 > r.sys.len() {
            continue;
        }
        let guid = format!("{:016x}", r.u64(o));
        let scenario_type = resolve_hash(r.u32(o + 8), names).unwrap_or_else(|| "00000000".into());
        let model_set = resolve_hash(r.u32(o + 12), names);
        let flags = [r.u64(o + 0x10), r.u64(o + 0x18), r.u64(o + 0x20), r.u64(o + 0x28)];
        let flag_names = active_flag_names(flags);
        let position = [r.f32(o + 0x30), r.f32(o + 0x34), r.f32(o + 0x38)];
        let heading_rad = r.f32(o + 0x3C);

        let mut ped_role = None;
        let mut time_till_ped_leaves = None;
        let mut cluster_id = None;
        let mut tod_overrides = Vec::new();

        // Extensions at +0x40 (0x5c array of polymorphic 0x07 pointers)
        let ext_n = r.u32(o + 0x40) as usize;
        if ext_n > 0 && ext_n <= 64 {
            if let Some((_, ebase)) = m.ptr(r.u64(o + 0x48)) {
                for i in 0..ext_n {
                    let ep = ebase + i * 8;
                    if ep + 8 > r.sys.len() {
                        break;
                    }
                    let Some((eh, eo)) = m.ptr(r.u64(ep)) else { continue };
                    if eh == EXT_SCHEDULE_PARAMS && eo + 32 <= r.sys.len() {
                        let ttl = r.sys[eo + 0x18];
                        if ttl != 0 {
                            time_till_ped_leaves = Some(ttl);
                        }
                        let rv = r.u32(eo + 0x1C) as i32;
                        if rv != 0 {
                            ped_role = Some(
                                pedschedules::ped_role_name(rv)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("role_{rv}")),
                            );
                        }
                        let tn = r.u32(eo + 0x08) as usize;
                        if tn > 0 && tn <= 64 {
                            if let Some((_, tbase)) = m.ptr(r.u64(eo + 0x10)) {
                                for ti in 0..tn {
                                    let to = tbase + ti * 16;
                                    if to + 16 <= r.sys.len() {
                                        tod_overrides.push(TodOverride {
                                            time_start: r.sys[to],
                                            time_end: r.sys[to + 1],
                                            scenario_type: resolve_hash(r.u32(to + 4), names)
                                                .unwrap_or_else(|| "00000000".into()),
                                            model_set: resolve_hash(r.u32(to + 8), names),
                                        });
                                    }
                                }
                            }
                        }
                    } else if eh == EXT_CLUSTER_LINK && eo + 16 <= r.sys.len() {
                        let cid = r.u64(eo + 0x08);
                        if cid != 0 {
                            cluster_id = Some(format!("{cid:016x}"));
                        }
                    }
                }
            }
        }

        points.push(ScenarioPoint {
            entry_id: entry_id.to_string(),
            guid,
            scenario_type,
            model_set,
            position,
            heading_rad,
            flags,
            flag_names,
            ped_role,
            time_till_ped_leaves,
            cluster_id,
            tod_overrides,
        });
    }

    let ch_offs = m.objects(SCENARIO_CHAIN);
    let mut chains = Vec::with_capacity(ch_offs.len());
    for o in ch_offs {
        if o + 56 > r.sys.len() {
            continue;
        }
        let max_users = r.sys[o];
        let flags = r.sys[o + 1];
        let chain_id = format!("{:016x}", r.u64(o + 8));
        let node_guids: Vec<String> = read_u64_array_5c(&m, o + 0x10)
            .into_iter()
            .map(|g| format!("{g:016x}"))
            .collect();
        let edge_n = r.u32(o + 0x20) as usize;
        let mut edges = Vec::new();
        if edge_n > 0 && edge_n <= 10_000 {
            if let Some((_, ebase)) = m.ptr(r.u64(o + 0x28)) {
                edges.reserve(edge_n);
                for i in 0..edge_n {
                    let eo = ebase + i * 24;
                    if eo + 20 <= r.sys.len() {
                        edges.push(ChainEdge {
                            from_guid: format!("{:016x}", r.u64(eo)),
                            to_guid: format!("{:016x}", r.u64(eo + 8)),
                            nav_mode: r.sys[eo + 16],
                            action: r.sys[eo + 17],
                            speed: r.sys[eo + 18],
                            extra: r.sys[eo + 19] as i8,
                        });
                    }
                }
            }
        }
        chains.push(ScenarioChain {
            entry_id: entry_id.to_string(),
            chain_id,
            max_users,
            flags,
            node_guids,
            edges,
        });
    }

    let cl_offs = m.objects(SCENARIO_CLUSTER);
    let mut clusters = Vec::with_capacity(cl_offs.len());
    for o in cl_offs {
        if o + 80 > r.sys.len() {
            continue;
        }
        let guid = format!("{:016x}", r.u64(o));
        let point_guids: Vec<String> = read_u64_array_5c(&m, o + 0x08)
            .into_iter()
            .map(|g| format!("{g:016x}"))
            .collect();
        let center = [r.f32(o + 0x20), r.f32(o + 0x24), r.f32(o + 0x28)];
        let radius = r.f32(o + 0x2C);
        let point_count = point_guids.len();
        clusters.push(ScenarioCluster {
            entry_id: entry_id.to_string(),
            guid,
            center,
            radius,
            point_count,
            point_guids,
        });
    }

    (points, chains, clusters)
}

/// Scan every `0x7a` meta resource in an archive (e.g. `levels.rpf`) and
/// collect all world scenario points, chains, and clusters.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry], names: &HashMap<u32, String>) -> ScenarioDataset {
    let metas: Vec<&Entry> = entries
        .iter()
        .copied()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .collect();
    let metas_scanned = metas.len();

    let per_file: Vec<(Vec<ScenarioPoint>, Vec<ScenarioChain>, Vec<ScenarioCluster>)> = metas
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&archive.path, e).ok()?;
            let res = parse_resource(&e.id, &r, names);
            (!res.0.is_empty() || !res.1.is_empty() || !res.2.is_empty()).then_some(res)
        })
        .collect();

    let mut ds = ScenarioDataset { metas_scanned, ..Default::default() };
    for (pts, chs, cls) in per_file {
        if !pts.is_empty() {
            ds.files_with_points += 1;
            ds.points.extend(pts);
        }
        if !chs.is_empty() {
            ds.files_with_chains += 1;
            ds.chains.extend(chs);
        }
        if !cls.is_empty() {
            ds.files_with_clusters += 1;
            ds.clusters.extend(cls);
        }
    }
    ds.points.sort_by(|a, b| (&a.entry_id, &a.guid).cmp(&(&b.entry_id, &b.guid)));
    ds.chains.sort_by(|a, b| (&a.entry_id, &a.chain_id).cmp(&(&b.entry_id, &b.chain_id)));
    ds.clusters.sort_by(|a, b| (&a.entry_id, &a.guid).cmp(&(&b.entry_id, &b.guid)));
    ds
}

fn in_bbox_xy(p: [f32; 3], bb: [f32; 4]) -> bool {
    p[0] >= bb[0] && p[0] <= bb[2] && p[1] >= bb[1] && p[1] <= bb[3]
}

fn point_matches(pt: &ScenarioPoint, filter: &Filter) -> bool {
    if let Some(bb) = filter.bbox {
        if !in_bbox_xy(pt.position, bb) {
            return false;
        }
    }
    if let Some(fq) = &filter.flag {
        let fl = fq.to_ascii_lowercase();
        if !pt.flag_names.iter().any(|f| f.to_ascii_lowercase().contains(&fl)) {
            return false;
        }
    }
    if let Some(rq) = &filter.role {
        let rl = rq.to_ascii_lowercase();
        if !pt.ped_role.as_deref().is_some_and(|r| r.to_ascii_lowercase().contains(&rl)) {
            return false;
        }
    }
    if let Some(sq) = &filter.scenario {
        let sl = sq.to_ascii_lowercase();
        if !pt.scenario_type.to_ascii_lowercase().contains(&sl) {
            return false;
        }
    }
    true
}

pub fn summarize(archive_id: &str, ds: &ScenarioDataset, filter: &Filter) -> ScenarioSummary {
    let mut guid_pos: HashMap<&str, [f32; 3]> = HashMap::with_capacity(ds.points.len());
    for pt in &ds.points {
        guid_pos.insert(pt.guid.as_str(), pt.position);
    }

    let mut scenario_points = 0usize;
    let mut points_with_cluster = 0usize;
    let mut points_with_tod_overrides = 0usize;
    let mut world_min = [f32::INFINITY; 3];
    let mut world_max = [f32::NEG_INFINITY; 3];
    let mut ped_roles: BTreeMap<String, usize> = BTreeMap::new();
    let mut flag_counts: HashMap<String, usize> = HashMap::new();
    let mut stype_counts: HashMap<String, usize> = HashMap::new();
    let mut pt_files = std::collections::HashSet::new();

    for pt in &ds.points {
        if !point_matches(pt, filter) {
            continue;
        }
        scenario_points += 1;
        pt_files.insert(pt.entry_id.as_str());
        if pt.cluster_id.is_some() {
            points_with_cluster += 1;
        }
        if !pt.tod_overrides.is_empty() {
            points_with_tod_overrides += 1;
        }
        for k in 0..3 {
            if pt.position[k].is_finite() && pt.position[k].abs() < 50_000.0 {
                world_min[k] = world_min[k].min(pt.position[k]);
                world_max[k] = world_max[k].max(pt.position[k]);
            }
        }
        if let Some(r) = &pt.ped_role {
            *ped_roles.entry(r.clone()).or_default() += 1;
        }
        for f in &pt.flag_names {
            *flag_counts.entry(f.clone()).or_default() += 1;
        }
        *stype_counts.entry(pt.scenario_type.clone()).or_default() += 1;
    }

    let mut scenario_chains = 0usize;
    let mut chain_edges = 0usize;
    let mut chain_edges_resolved = 0usize;
    let mut ch_files = std::collections::HashSet::new();
    for ch in &ds.chains {
        let mut matched_edges = 0usize;
        let mut resolved_edges = 0usize;
        for e in &ch.edges {
            let p0 = guid_pos.get(e.from_guid.as_str()).copied();
            let p1 = guid_pos.get(e.to_guid.as_str()).copied();
            if let Some(bb) = filter.bbox {
                let ok0 = p0.is_some_and(|p| in_bbox_xy(p, bb));
                let ok1 = p1.is_some_and(|p| in_bbox_xy(p, bb));
                if !ok0 && !ok1 {
                    continue;
                }
            }
            matched_edges += 1;
            if p0.is_some() && p1.is_some() {
                resolved_edges += 1;
            }
        }
        if matched_edges > 0 || filter.bbox.is_none() {
            scenario_chains += 1;
            ch_files.insert(ch.entry_id.as_str());
            chain_edges += matched_edges;
            chain_edges_resolved += resolved_edges;
        }
    }

    let mut scenario_clusters = 0usize;
    let mut cl_files = std::collections::HashSet::new();
    for cl in &ds.clusters {
        if let Some(bb) = filter.bbox {
            if !in_bbox_xy(cl.center, bb) {
                continue;
            }
        }
        scenario_clusters += 1;
        cl_files.insert(cl.entry_id.as_str());
    }

    if !world_min[0].is_finite() {
        world_min = [0.0; 3];
        world_max = [0.0; 3];
    }

    let mut top_flags: Vec<(String, usize)> = flag_counts.into_iter().collect();
    top_flags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_flags.truncate(25);

    let mut top_scenario_types: Vec<(String, usize)> = stype_counts.into_iter().collect();
    top_scenario_types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_scenario_types.truncate(20);

    ScenarioSummary {
        archive: archive_id.to_string(),
        metas_scanned: ds.metas_scanned,
        files_with_points: pt_files.len(),
        files_with_chains: ch_files.len(),
        files_with_clusters: cl_files.len(),
        scenario_points,
        scenario_chains,
        chain_edges,
        chain_edges_resolved,
        scenario_clusters,
        points_with_cluster,
        points_with_tod_overrides,
        world_min,
        world_max,
        ped_roles,
        top_flags,
        top_scenario_types,
    }
}

/// Export `<out>/scenarios/{summary.json,chains.jsonl,clusters.jsonl}` plus
/// `points.jsonl` and `scenarios.geojson` when `write_points` is true.
pub fn export_dataset(
    archive_id: &str,
    ds: &ScenarioDataset,
    filter: &Filter,
    write_points: bool,
    out: &Path,
) -> anyhow::Result<serde_json::Value> {
    use std::io::Write;
    let dir = out.join("scenarios");
    std::fs::create_dir_all(&dir)?;

    let summary = summarize(archive_id, ds, filter);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;

    let mut ch_buf = Vec::new();
    for ch in &ds.chains {
        serde_json::to_writer(&mut ch_buf, ch)?;
        ch_buf.push(b'\n');
    }
    crate::atomic::write(dir.join("chains.jsonl"), &ch_buf)?;

    let mut cl_buf = Vec::new();
    for cl in &ds.clusters {
        if let Some(bb) = filter.bbox {
            if !in_bbox_xy(cl.center, bb) {
                continue;
            }
        }
        serde_json::to_writer(&mut cl_buf, cl)?;
        cl_buf.push(b'\n');
    }
    crate::atomic::write(dir.join("clusters.jsonl"), &cl_buf)?;

    let mut written_points = 0usize;
    let mut written_geojson = 0usize;
    if write_points {
        let mut guid_pos: HashMap<&str, [f32; 3]> = HashMap::with_capacity(ds.points.len());
        for pt in &ds.points {
            guid_pos.insert(pt.guid.as_str(), pt.position);
        }

        let mut pt_buf = Vec::new();
        let mut gj_buf = Vec::new();
        gj_buf.extend_from_slice(b"{\"type\":\"FeatureCollection\",\"features\":[\n");
        let mut first = true;

        for pt in &ds.points {
            if !point_matches(pt, filter) {
                continue;
            }
            serde_json::to_writer(&mut pt_buf, pt)?;
            pt_buf.push(b'\n');
            written_points += 1;

            if !first {
                gj_buf.extend_from_slice(b",\n");
            }
            first = false;
            let feat = serde_json::json!({
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [pt.position[0], pt.position[1], pt.position[2]]
                },
                "properties": {
                    "kind": "scenario_point",
                    "guid": pt.guid,
                    "scenario_type": pt.scenario_type,
                    "model_set": pt.model_set,
                    "heading_rad": pt.heading_rad,
                    "flags": pt.flag_names,
                    "ped_role": pt.ped_role,
                    "cluster_id": pt.cluster_id,
                }
            });
            serde_json::to_writer(&mut gj_buf, &feat)?;
            written_geojson += 1;
        }

        for ch in &ds.chains {
            for e in &ch.edges {
                let (Some(&p0), Some(&p1)) = (guid_pos.get(e.from_guid.as_str()), guid_pos.get(e.to_guid.as_str())) else {
                    continue;
                };
                if let Some(bb) = filter.bbox {
                    if !in_bbox_xy(p0, bb) && !in_bbox_xy(p1, bb) {
                        continue;
                    }
                }
                if !first {
                    gj_buf.extend_from_slice(b",\n");
                }
                first = false;
                let feat = serde_json::json!({
                    "type": "Feature",
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [[p0[0], p0[1], p0[2]], [p1[0], p1[1], p1[2]]]
                    },
                    "properties": {
                        "kind": "chain_edge",
                        "chain_id": ch.chain_id,
                        "from_guid": e.from_guid,
                        "to_guid": e.to_guid,
                        "nav_mode": e.nav_mode,
                        "action": e.action,
                        "speed": e.speed,
                    }
                });
                serde_json::to_writer(&mut gj_buf, &feat)?;
                written_geojson += 1;
            }
        }
        let _ = write!(&mut gj_buf, "\n]}}\n");

        crate::atomic::write(dir.join("points.jsonl"), &pt_buf)?;
        crate::atomic::write(dir.join("scenarios.geojson"), &gj_buf)?;
    }

    Ok(serde_json::json!({
        "summary": summary,
        "written_points": written_points,
        "written_geojson_features": written_geojson,
        "out": dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put16(b: &mut [u8], o: usize, v: u16) { b[o..o + 2].copy_from_slice(&v.to_le_bytes()); }
    fn put32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }
    fn put64(b: &mut [u8], o: usize, v: u64) { b[o..o + 8].copy_from_slice(&v.to_le_bytes()); }
    fn putf(b: &mut [u8], o: usize, v: f32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }

    #[test]
    fn decodes_synthetic_scenario_point_chain_and_cluster() {
        // Minimal 0x7a resource with 2 scenario points, 1 chain with 1 edge linking them,
        // 1 cluster, and 1 schedule-params extension (PedRole=Guard + 1 TOD override).
        let mut sys = vec![0u8; 0x800];
        sys[0x10..0x15].copy_from_slice(b"0DRPz");
        let sp = |off: usize| 0x5000_0000u64 | off as u64;
        let pref = |blk: u64, off: u64| (off << 20) | blk;
        put64(&mut sys, 0x28, sp(0x60)); // struct table (5 structs * 32B)
        put64(&mut sys, 0x38, sp(0x120)); // block table (8 blocks * 16B)
        put16(&mut sys, 0x48, 5);
        put16(&mut sys, 0x4C, 8);

        for (i, (h, sz)) in [
            (SCENARIO_POINT, 80u32),
            (SCENARIO_CHAIN, 56u32),
            (SCENARIO_CLUSTER, 80u32),
            (EXT_SCHEDULE_PARAMS, 32u32),
            (EXT_CLUSTER_LINK, 16u32),
        ].iter().enumerate() {
            let o = 0x60 + i * 32;
            put32(&mut sys, o, *h);
            put64(&mut sys, o + 16, sp(0x100));
            put32(&mut sys, o + 24, *sz);
        }

        // Blocks (1-based):
        // 1: 2 x SCENARIO_POINT @ 0x200 (160 B)
        // 2: 1 x SCENARIO_CHAIN @ 0x2C0 (56 B)
        // 3: 1 x SCENARIO_CLUSTER @ 0x300 (80 B)
        // 4: 1 x EXT_SCHEDULE_PARAMS @ 0x360 (32 B)
        // 5: 1 x EXT_CLUSTER_LINK @ 0x380 (16 B)
        // 6: ext ptr array (2 x 8 B) @ 0x3A0
        // 7: 1 x EXT_TOD_OVERRIDE (16 B) @ 0x3C0
        // 8: 1 x SCENARIO_CHAIN_EDGE (24 B) @ 0x3E0
        for (i, (h, sz, off)) in [
            (SCENARIO_POINT, 160u32, 0x200usize),
            (SCENARIO_CHAIN, 56, 0x2C0),
            (SCENARIO_CLUSTER, 80, 0x300),
            (EXT_SCHEDULE_PARAMS, 32, 0x360),
            (EXT_CLUSTER_LINK, 16, 0x380),
            (0x07, 16, 0x3A0),
            (EXT_TOD_OVERRIDE, 16, 0x3C0),
            (SCENARIO_CHAIN_EDGE, 24, 0x3E0),
        ].iter().enumerate() {
            let o = 0x120 + i * 16;
            put32(&mut sys, o, *h);
            put32(&mut sys, o + 4, *sz);
            put64(&mut sys, o + 8, sp(*off));
        }

        // Point 0 @ 0x200: SeatedChair (bit 56) + AllowDrunk (bit 126 = word1 bit 62)
        put64(&mut sys, 0x200, 0x1111_0000_0000_0001);
        put32(&mut sys, 0x208, 0xabcd_1234);
        put64(&mut sys, 0x210, 1u64 << 56);
        put64(&mut sys, 0x218, 1u64 << (126 - 64));
        putf(&mut sys, 0x230, 100.0); putf(&mut sys, 0x234, 200.0); putf(&mut sys, 0x238, 3.0); putf(&mut sys, 0x23C, 1.5);
        put32(&mut sys, 0x240, 2); // 2 extensions
        put64(&mut sys, 0x248, pref(6, 0));

        // Point 1 @ 0x250
        put64(&mut sys, 0x250, 0x1111_0000_0000_0002);
        put32(&mut sys, 0x258, 0xabcd_5678);
        putf(&mut sys, 0x280, 105.0); putf(&mut sys, 0x284, 200.0); putf(&mut sys, 0x288, 3.0); putf(&mut sys, 0x28C, -1.5);

        // Chain @ 0x2C0
        sys[0x2C0] = 4; // max_users
        put64(&mut sys, 0x2C8, 0xcccc_0001);
        put32(&mut sys, 0x2E0, 1); // 1 edge
        put64(&mut sys, 0x2E8, pref(8, 0));

        // Cluster @ 0x300
        put64(&mut sys, 0x300, 0xdddd_0001);
        putf(&mut sys, 0x320, 102.5); putf(&mut sys, 0x324, 200.0); putf(&mut sys, 0x328, 3.0); putf(&mut sys, 0x32C, 5.0);

        // Ext schedule params @ 0x360: 1 TOD override, ttl=15, PedRole=2 (Guard)
        put32(&mut sys, 0x368, 1);
        put64(&mut sys, 0x370, pref(7, 0));
        sys[0x378] = 15;
        put32(&mut sys, 0x37C, 2);

        // Ext cluster link @ 0x380
        put64(&mut sys, 0x388, 0xdddd_0001);

        // Ext ptrs @ 0x3A0
        put64(&mut sys, 0x3A0, pref(4, 0));
        put64(&mut sys, 0x3A8, pref(5, 0));

        // TOD override @ 0x3C0
        sys[0x3C0] = 8; sys[0x3C1] = 18;
        put32(&mut sys, 0x3C4, 0xdead_beef);

        // Chain edge @ 0x3E0: pt0 -> pt1
        put64(&mut sys, 0x3E0, 0x1111_0000_0000_0001);
        put64(&mut sys, 0x3E8, 0x1111_0000_0000_0002);
        sys[0x3F0] = 1; sys[0x3F1] = 2; sys[0x3F2] = 3;

        let r = Resource { sys, gfx: vec![], gfx_base: 0 };
        let (pts, chs, cls) = parse_resource("test_scen", &r, &HashMap::new());
        assert_eq!(pts.len(), 2);
        assert_eq!(chs.len(), 1);
        assert_eq!(cls.len(), 1);

        assert!(pts[0].flag_names.contains(&"SeatedChair".to_string()));
        assert!(pts[0].flag_names.contains(&"AllowDrunk".to_string()));
        assert_eq!(pts[0].ped_role.as_deref(), Some("Guard"));
        assert_eq!(pts[0].time_till_ped_leaves, Some(15));
        assert_eq!(pts[0].cluster_id.as_deref(), Some("00000000dddd0001"));
        assert_eq!(pts[0].tod_overrides.len(), 1);
        assert_eq!((pts[0].tod_overrides[0].time_start, pts[0].tod_overrides[0].time_end), (8, 18));

        let ds = ScenarioDataset { points: pts, chains: chs, clusters: cls, metas_scanned: 1, files_with_points: 1, files_with_chains: 1, files_with_clusters: 1 };
        let sum = summarize("levels.rpf", &ds, &Filter::default());
        assert_eq!(sum.scenario_points, 2);
        assert_eq!(sum.chain_edges, 1);
        assert_eq!(sum.chain_edges_resolved, 1);
        assert_eq!(sum.ped_roles.get("Guard"), Some(&1));

        let guard_only = summarize("levels.rpf", &ds, &Filter { flag: Some("SeatedChair".into()), ..Default::default() });
        assert_eq!(guard_only.scenario_points, 1);
    }
}
