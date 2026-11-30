//! Pedestrian pavement / sidewalk & walkway network (`CPavementRegion` PSOs
//! in `levels.rpf`).
//!
//! Each `CPavementRegion` (`0x79986c4a`) covers one 512 m x 512 m world tile
//! indexed by `Region = (floor(y / 512) + 40) * 60 + (floor(x / 512) + 30)`,
//! and stitches seamlessly across tile boundaries via cross-region
//! `CPavementNodeAddress { Region, Index }` links.
//!
//! ```text
//! CPavementRegion (0x79986c4a, 32 B):
//!   +0x00 PavementNodes (0x24f98f0c): array<CPavementNode>
//!   +0x10 PavementLinks (0x1d883a9c): array<CPavementNodeLink>
//!
//! CPavementNodeAddress (0x04da4a78, 4 B):
//!   +0x00 Region (0x9e70e58e): u16
//!   +0x02 Index  (0x3dbcf2f4): u16
//!
//! CPavementNode (0x45210129, 64 B):
//!   +0x00 Address       (0x65f1b6a3): CPavementNodeAddress
//!   +0x08 Links         (0xd6353998): array<CPavementNodeAddress>
//!   +0x20 Position      (0x0c928991): vec3 (RAGE world Z-up, metres)
//!   +0x30 Heading       (0xe8abc762): u16 (CCW degrees 0..359 from +Y North)
//!   +0x34 HeadingLength (0xd7c0440f): i32
//!   +0x38 Flags         (0x4b621302): 3-bit bitset (LENM enum 0x32c03c5a)
//!
//! CPavementNodeLink (0x06191e31, 24 B):
//!   +0x00 SourceNode     (0xa0227ad4): CPavementNodeAddress
//!   +0x04 TargetNode     (0xe8756d2a): CPavementNodeAddress
//!   +0x08 WidthLeft      (0xe1133363): u8
//!   +0x09 WidthRight     (0xbc796b34): u8
//!   +0x0C Flags          (0x4b621302): 27-bit bitset (LENM enum 0xe4b48e12)
//!   +0x10 DirectionFlags (0x36e139d4): 4-bit bitset  (LENM enum 0x72c755fe)
//!   +0x14 PedDensity     (0xe69e7db0): u8
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::StructDef;
use crate::pso::{self, EnumDef};
use crate::scan::Entry;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const REGION_STRUCT: u32 = 0x7998_6c4a;
pub const NODE_STRUCT: u32 = 0x4521_0129;
pub const LINK_STRUCT: u32 = 0x0619_1e31;
pub const ADDR_STRUCT: u32 = 0x04da_4a78;

pub const NODE_FLAGS_ENUM: u32 = 0x32c0_3c5a;
pub const LINK_FLAGS_ENUM: u32 = 0xe4b4_8e12;
pub const DIR_FLAGS_ENUM: u32 = 0x72c7_55fe;

/// World tile size in metres and tile-grid layout for `CPavementNodeAddress.Region`.
pub const TILE_SIZE_M: f32 = 512.0;
pub const GRID_COLS: u16 = 60;
pub const ORIGIN_TX: i32 = 30;
pub const ORIGIN_TY: i32 = 40;

/// Compute the 512 m x 512 m world tile XY bounds `([min_x, min_y], [max_x, max_y])`
/// for a pavement `Region` id (`region = ty * 60 + tx`).
pub fn region_tile_bounds(region: u16) -> ([f32; 2], [f32; 2]) {
    let tx = (region % GRID_COLS) as i32 - ORIGIN_TX;
    let ty = (region / GRID_COLS) as i32 - ORIGIN_TY;
    let min_x = tx as f32 * TILE_SIZE_M;
    let min_y = ty as f32 * TILE_SIZE_M;
    ([min_x, min_y], [min_x + TILE_SIZE_M, min_y + TILE_SIZE_M])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct PavementAddr {
    pub region: u16,
    pub index: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct PavementNode {
    pub addr: PavementAddr,
    pub position: [f32; 3],
    /// RAGE CCW heading in degrees (`0..359` from +Y North).
    pub heading_deg: u16,
    pub heading_length: i32,
    pub flags: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub link_addrs: Vec<PavementAddr>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PavementLink {
    pub source: PavementAddr,
    pub target: PavementAddr,
    pub width_left: u8,
    pub width_right: u8,
    pub flags: u32,
    pub direction_flags: u32,
    pub ped_density: u8,
    /// Euclidean 3D length in metres when both endpoints resolve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length_m: Option<f32>,
    pub cross_region: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PavementRegion {
    pub entry_id: String,
    pub region_id: u16,
    pub tile_min: [f32; 2],
    pub tile_max: [f32; 2],
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub nodes: Vec<PavementNode>,
    pub links: Vec<PavementLink>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegionSummary {
    pub entry_id: String,
    pub region_id: u16,
    pub tile_min: [f32; 2],
    pub tile_max: [f32; 2],
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub nodes: usize,
    pub links: usize,
    pub cross_region_links: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FlagBitStat {
    pub bit: u32,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PavementSummary {
    pub archive: String,
    pub psos_scanned: usize,
    pub regions: usize,
    pub total_nodes: usize,
    pub total_links: usize,
    pub intra_region_links: usize,
    pub cross_region_links: usize,
    pub cross_region_resolved: usize,
    pub total_length_km: f64,
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub width_left_max: u8,
    pub width_right_max: u8,
    pub ped_density_histogram: BTreeMap<u8, usize>,
    pub node_flag_bits: Vec<FlagBitStat>,
    pub link_flag_bits: Vec<FlagBitStat>,
    pub direction_flag_bits: Vec<FlagBitStat>,
}

#[derive(Debug, Clone)]
pub struct PavementDataset {
    pub regions: Vec<PavementRegion>,
    pub enums: HashMap<u32, EnumDef>,
    pub psos_scanned: usize,
}

fn member_off(sd: &StructDef, hash: u32, default: usize) -> usize {
    sd.members.iter().find(|m| m.hash == hash).map(|m| m.off as usize).unwrap_or(default)
}

/// Parse one `CPavementRegion` PSO buffer. Returns `(region, enums)` if the
/// PSO contains a `CPavementRegion` (`0x79986c4a`) schema.
pub fn parse_region(entry_id: &str, data: &[u8]) -> Option<(PavementRegion, HashMap<u32, EnumDef>)> {
    let pso = pso::parse(data)?;
    if !pso.structs.contains_key(&REGION_STRUCT) {
        return None;
    }
    let meta = pso.meta();
    let r = &pso.res;

    let node_sd = pso.structs.get(&NODE_STRUCT);
    let link_sd = pso.structs.get(&LINK_STRUCT);

    let off_n_addr = node_sd.map_or(0x00, |s| member_off(s, 0x65f1_b6a3, 0x00));
    let off_n_links = node_sd.map_or(0x08, |s| member_off(s, 0xd635_3998, 0x08));
    let off_n_pos = node_sd.map_or(0x20, |s| member_off(s, 0x0c92_8991, 0x20));
    let off_n_hdg = node_sd.map_or(0x30, |s| member_off(s, 0xe8ab_c762, 0x30));
    let off_n_hlen = node_sd.map_or(0x34, |s| member_off(s, 0xd7c0_440f, 0x34));
    let off_n_flags = node_sd.map_or(0x38, |s| member_off(s, 0x4b62_1302, 0x38));

    let off_l_src = link_sd.map_or(0x00, |s| member_off(s, 0xa022_7ad4, 0x00));
    let off_l_dst = link_sd.map_or(0x04, |s| member_off(s, 0xe875_6d2a, 0x04));
    let off_l_wl = link_sd.map_or(0x08, |s| member_off(s, 0xe113_3363, 0x08));
    let off_l_wr = link_sd.map_or(0x09, |s| member_off(s, 0xbc79_6b34, 0x09));
    let off_l_flags = link_sd.map_or(0x0C, |s| member_off(s, 0x4b62_1302, 0x0C));
    let off_l_dflags = link_sd.map_or(0x10, |s| member_off(s, 0x36e1_39d4, 0x10));
    let off_l_dens = link_sd.map_or(0x14, |s| member_off(s, 0xe69e_7db0, 0x14));

    let node_offs = meta.objects(NODE_STRUCT);
    let mut nodes = Vec::with_capacity(node_offs.len());
    let mut bbox_min = [f32::INFINITY; 3];
    let mut bbox_max = [f32::NEG_INFINITY; 3];
    let mut region_counts: HashMap<u16, usize> = HashMap::new();

    for o in node_offs {
        let addr = PavementAddr {
            region: r.u16(o + off_n_addr),
            index: r.u16(o + off_n_addr + 2),
        };
        *region_counts.entry(addr.region).or_default() += 1;

        let position = [r.f32(o + off_n_pos), r.f32(o + off_n_pos + 4), r.f32(o + off_n_pos + 8)];
        for k in 0..3 {
            if position[k].is_finite() {
                bbox_min[k] = bbox_min[k].min(position[k]);
                bbox_max[k] = bbox_max[k].max(position[k]);
            }
        }

        let heading_deg = r.u16(o + off_n_hdg);
        let heading_length = r.u32(o + off_n_hlen) as i32;
        let flags = r.u32(o + off_n_flags);

        let l_cnt = r.u16(o + off_n_links + 8) as usize;
        let mut link_addrs = Vec::new();
        if l_cnt > 0 && l_cnt <= 256 {
            if let Some((_, base)) = meta.ptr(r.u64(o + off_n_links)) {
                link_addrs.reserve(l_cnt);
                for i in 0..l_cnt {
                    let p = base + i * 4;
                    if p + 4 <= r.sys.len() {
                        link_addrs.push(PavementAddr { region: r.u16(p), index: r.u16(p + 2) });
                    }
                }
            }
        }

        nodes.push(PavementNode { addr, position, heading_deg, heading_length, flags, link_addrs });
    }

    let link_offs = meta.objects(LINK_STRUCT);
    let mut links = Vec::with_capacity(link_offs.len());
    for o in link_offs {
        let source = PavementAddr { region: r.u16(o + off_l_src), index: r.u16(o + off_l_src + 2) };
        let target = PavementAddr { region: r.u16(o + off_l_dst), index: r.u16(o + off_l_dst + 2) };
        let width_left = r.sys.get(o + off_l_wl).copied().unwrap_or(0);
        let width_right = r.sys.get(o + off_l_wr).copied().unwrap_or(0);
        let flags = r.u32(o + off_l_flags);
        let direction_flags = r.u32(o + off_l_dflags);
        let ped_density = r.sys.get(o + off_l_dens).copied().unwrap_or(0);
        let cross_region = source.region != target.region;
        links.push(PavementLink {
            source,
            target,
            width_left,
            width_right,
            flags,
            direction_flags,
            ped_density,
            length_m: None,
            cross_region,
        });
    }

    if nodes.is_empty() && links.is_empty() {
        return None;
    }

    let region_id = region_counts
        .into_iter()
        .max_by_key(|&(_, c)| c)
        .map(|(reg, _)| reg)
        .or_else(|| links.first().map(|l| l.source.region))
        .unwrap_or(0);
    let (tile_min, tile_max) = region_tile_bounds(region_id);
    if !bbox_min[0].is_finite() {
        bbox_min = [tile_min[0], tile_min[1], 0.0];
        bbox_max = [tile_max[0], tile_max[1], 0.0];
    }

    let region = PavementRegion {
        entry_id: entry_id.to_string(),
        region_id,
        tile_min,
        tile_max,
        bbox_min,
        bbox_max,
        nodes,
        links,
    };
    Some((region, pso.enums))
}

/// Resolve Euclidean 3D link lengths across all loaded regions (including
/// cross-region boundary stitches). Returns `(node_lookup, cross_resolved)`.
pub fn stitch_lengths(regions: &mut [PavementRegion]) -> (HashMap<PavementAddr, [f32; 3]>, usize) {
    let total_nodes: usize = regions.iter().map(|r| r.nodes.len()).sum();
    let mut positions = HashMap::with_capacity(total_nodes);
    for reg in regions.iter() {
        for n in &reg.nodes {
            positions.insert(n.addr, n.position);
        }
    }
    let mut cross_resolved = 0usize;
    for reg in regions.iter_mut() {
        for l in &mut reg.links {
            if let (Some(&p0), Some(&p1)) = (positions.get(&l.source), positions.get(&l.target)) {
                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let dz = p1[2] - p0[2];
                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                if dist.is_finite() {
                    l.length_m = Some(dist);
                    if l.cross_region {
                        cross_resolved += 1;
                    }
                }
            }
        }
    }
    (positions, cross_resolved)
}

/// Scan every PSO in an archive (e.g. `levels.rpf`) and collect all
/// `CPavementRegion` tiles, stitching cross-region link lengths.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> PavementDataset {
    let pso_entries: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let psos_scanned = pso_entries.len();

    let parsed: Vec<(PavementRegion, HashMap<u32, EnumDef>)> = pso_entries
        .par_iter()
        .filter_map(|e| {
            let bytes = crate::scan::read_entry(&archive.path, e).ok()?;
            if !pso::is_pso(&bytes) {
                return None;
            }
            parse_region(&e.id, &bytes)
        })
        .collect();

    let mut regions = Vec::with_capacity(parsed.len());
    let mut enums: HashMap<u32, EnumDef> = HashMap::new();
    for (reg, em) in parsed {
        regions.push(reg);
        for (h, def) in em {
            enums.entry(h).or_insert(def);
        }
    }
    regions.sort_by_key(|r| (r.region_id, r.entry_id.clone()));
    stitch_lengths(&mut regions);

    PavementDataset { regions, enums, psos_scanned }
}

/// Filter options for pavement queries and exports.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// World XY bounding box `[min_x, min_y, max_x, max_y]`.
    pub bbox: Option<[f32; 4]>,
    pub min_density: Option<u8>,
    pub flag_bit: Option<u32>,
    pub cross_region_only: bool,
}

fn in_bbox_xy(p: [f32; 3], bb: [f32; 4]) -> bool {
    p[0] >= bb[0] && p[0] <= bb[2] && p[1] >= bb[1] && p[1] <= bb[3]
}

fn region_overlaps_bbox(r: &PavementRegion, bb: [f32; 4]) -> bool {
    r.bbox_max[0] >= bb[0] && r.bbox_min[0] <= bb[2] && r.bbox_max[1] >= bb[1] && r.bbox_min[1] <= bb[3]
}

fn build_bit_stats(counts: &BTreeMap<u32, usize>, enum_def: Option<&EnumDef>) -> Vec<FlagBitStat> {
    counts
        .iter()
        .map(|(&bit, &count)| {
            let hash = enum_def
                .and_then(|ed| ed.values.iter().find(|v| v.value == bit as i64))
                .map(|v| format!("{:08x}", v.name_hash));
            FlagBitStat { bit, count, hash }
        })
        .collect()
}

/// Build a summary over the dataset (optionally filtered by `filter`).
pub fn summarize(archive_id: &str, ds: &PavementDataset, filter: &Filter) -> PavementSummary {
    let mut pos_map: HashMap<PavementAddr, [f32; 3]> = HashMap::new();
    if filter.bbox.is_some() {
        for r in &ds.regions {
            for n in &r.nodes {
                pos_map.insert(n.addr, n.position);
            }
        }
    }

    let mut regions_matched = 0usize;
    let mut total_nodes = 0usize;
    let mut total_links = 0usize;
    let mut intra_region_links = 0usize;
    let mut cross_region_links = 0usize;
    let mut cross_region_resolved = 0usize;
    let mut total_length_m = 0.0f64;
    let mut world_min = [f32::INFINITY; 3];
    let mut world_max = [f32::NEG_INFINITY; 3];
    let mut width_left_max = 0u8;
    let mut width_right_max = 0u8;
    let mut ped_density_histogram: BTreeMap<u8, usize> = BTreeMap::new();
    let mut node_bits: BTreeMap<u32, usize> = BTreeMap::new();
    let mut link_bits: BTreeMap<u32, usize> = BTreeMap::new();
    let mut dir_bits: BTreeMap<u32, usize> = BTreeMap::new();

    for r in &ds.regions {
        if let Some(bb) = filter.bbox {
            if !region_overlaps_bbox(r, bb) {
                continue;
            }
        }
        let mut reg_has_match = false;
        for n in &r.nodes {
            if let Some(bb) = filter.bbox {
                if !in_bbox_xy(n.position, bb) {
                    continue;
                }
            }
            reg_has_match = true;
            total_nodes += 1;
            for k in 0..3 {
                world_min[k] = world_min[k].min(n.position[k]);
                world_max[k] = world_max[k].max(n.position[k]);
            }
            for bit in 0..32u32 {
                if (n.flags >> bit) & 1 != 0 {
                    *node_bits.entry(bit).or_default() += 1;
                }
            }
        }
        for l in &r.links {
            if filter.cross_region_only && !l.cross_region {
                continue;
            }
            if let Some(md) = filter.min_density {
                if l.ped_density < md {
                    continue;
                }
            }
            if let Some(bit) = filter.flag_bit {
                if bit >= 32 || (l.flags >> bit) & 1 == 0 {
                    continue;
                }
            }
            if let Some(bb) = filter.bbox {
                let p0_in = pos_map.get(&l.source).is_some_and(|&p| in_bbox_xy(p, bb));
                let p1_in = pos_map.get(&l.target).is_some_and(|&p| in_bbox_xy(p, bb));
                if !p0_in && !p1_in {
                    continue;
                }
            }
            reg_has_match = true;
            total_links += 1;
            if l.cross_region {
                cross_region_links += 1;
                if l.length_m.is_some() {
                    cross_region_resolved += 1;
                }
            } else {
                intra_region_links += 1;
            }
            if let Some(d) = l.length_m {
                total_length_m += d as f64;
            }
            width_left_max = width_left_max.max(l.width_left);
            width_right_max = width_right_max.max(l.width_right);
            *ped_density_histogram.entry(l.ped_density).or_default() += 1;
            for bit in 0..32u32 {
                if (l.flags >> bit) & 1 != 0 {
                    *link_bits.entry(bit).or_default() += 1;
                }
                if (l.direction_flags >> bit) & 1 != 0 {
                    *dir_bits.entry(bit).or_default() += 1;
                }
            }
        }
        if reg_has_match {
            regions_matched += 1;
        }
    }

    if !world_min[0].is_finite() {
        world_min = [0.0; 3];
        world_max = [0.0; 3];
    }

    PavementSummary {
        archive: archive_id.to_string(),
        psos_scanned: ds.psos_scanned,
        regions: regions_matched,
        total_nodes,
        total_links,
        intra_region_links,
        cross_region_links,
        cross_region_resolved,
        total_length_km: (total_length_m / 1000.0 * 1000.0).round() / 1000.0,
        world_min,
        world_max,
        width_left_max,
        width_right_max,
        ped_density_histogram,
        node_flag_bits: build_bit_stats(&node_bits, ds.enums.get(&NODE_FLAGS_ENUM)),
        link_flag_bits: build_bit_stats(&link_bits, ds.enums.get(&LINK_FLAGS_ENUM)),
        direction_flag_bits: build_bit_stats(&dir_bits, ds.enums.get(&DIR_FLAGS_ENUM)),
    }
}

/// Write pavement outputs under `<out>/pavement/`:
/// - `summary.json`: aggregate census and `LENM` flag bit statistics.
/// - `regions.jsonl`: one summary record per tile.
/// - When `write_graph` is true: `nodes.jsonl`, `links.jsonl`, and
///   `pavement.geojson` (3D `LineString` features for every resolved link).
pub fn export_dataset(
    archive_id: &str,
    ds: &PavementDataset,
    filter: &Filter,
    write_graph: bool,
    out: &Path,
) -> anyhow::Result<serde_json::Value> {
    use std::io::Write;
    let dir = out.join("pavement");
    std::fs::create_dir_all(&dir)?;

    let summary = summarize(archive_id, ds, filter);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;

    let mut reg_buf = Vec::new();
    for r in &ds.regions {
        if let Some(bb) = filter.bbox {
            if !region_overlaps_bbox(r, bb) {
                continue;
            }
        }
        let rs = RegionSummary {
            entry_id: r.entry_id.clone(),
            region_id: r.region_id,
            tile_min: r.tile_min,
            tile_max: r.tile_max,
            bbox_min: r.bbox_min,
            bbox_max: r.bbox_max,
            nodes: r.nodes.len(),
            links: r.links.len(),
            cross_region_links: r.links.iter().filter(|l| l.cross_region).count(),
        };
        serde_json::to_writer(&mut reg_buf, &rs)?;
        reg_buf.push(b'\n');
    }
    crate::atomic::write(dir.join("regions.jsonl"), &reg_buf)?;

    let mut written_nodes = 0usize;
    let mut written_links = 0usize;
    let mut written_geojson = 0usize;

    if write_graph {
        let mut pos_map: HashMap<PavementAddr, [f32; 3]> = HashMap::new();
        for r in &ds.regions {
            for n in &r.nodes {
                pos_map.insert(n.addr, n.position);
            }
        }

        let mut nodes_buf = Vec::new();
        let mut links_buf = Vec::new();
        let mut gj_buf = Vec::new();
        gj_buf.extend_from_slice(b"{\"type\":\"FeatureCollection\",\"features\":[\n");
        let mut first_feat = true;

        for r in &ds.regions {
            if let Some(bb) = filter.bbox {
                if !region_overlaps_bbox(r, bb) {
                    continue;
                }
            }
            for n in &r.nodes {
                if let Some(bb) = filter.bbox {
                    if !in_bbox_xy(n.position, bb) {
                        continue;
                    }
                }
                serde_json::to_writer(&mut nodes_buf, n)?;
                nodes_buf.push(b'\n');
                written_nodes += 1;
            }
            for l in &r.links {
                if filter.cross_region_only && !l.cross_region {
                    continue;
                }
                if let Some(md) = filter.min_density {
                    if l.ped_density < md {
                        continue;
                    }
                }
                if let Some(bit) = filter.flag_bit {
                    if bit >= 32 || (l.flags >> bit) & 1 == 0 {
                        continue;
                    }
                }
                let p0 = pos_map.get(&l.source).copied();
                let p1 = pos_map.get(&l.target).copied();
                if let Some(bb) = filter.bbox {
                    let ok0 = p0.is_some_and(|p| in_bbox_xy(p, bb));
                    let ok1 = p1.is_some_and(|p| in_bbox_xy(p, bb));
                    if !ok0 && !ok1 {
                        continue;
                    }
                }
                serde_json::to_writer(&mut links_buf, l)?;
                links_buf.push(b'\n');
                written_links += 1;

                if let (Some(a), Some(b)) = (p0, p1) {
                    if !first_feat {
                        gj_buf.extend_from_slice(b",\n");
                    }
                    first_feat = false;
                    let feat = serde_json::json!({
                        "type": "Feature",
                        "geometry": {
                            "type": "LineString",
                            "coordinates": [
                                [a[0], a[1], a[2]],
                                [b[0], b[1], b[2]],
                            ]
                        },
                        "properties": {
                            "source": [l.source.region, l.source.index],
                            "target": [l.target.region, l.target.index],
                            "width_left": l.width_left,
                            "width_right": l.width_right,
                            "ped_density": l.ped_density,
                            "flags": format!("{:08x}", l.flags),
                            "direction_flags": l.direction_flags,
                            "length_m": l.length_m,
                            "cross_region": l.cross_region,
                        }
                    });
                    serde_json::to_writer(&mut gj_buf, &feat)?;
                    written_geojson += 1;
                }
            }
        }
        let _ = write!(&mut gj_buf, "\n]}}\n");

        crate::atomic::write(dir.join("nodes.jsonl"), &nodes_buf)?;
        crate::atomic::write(dir.join("links.jsonl"), &links_buf)?;
        crate::atomic::write(dir.join("pavement.geojson"), &gj_buf)?;
    }

    Ok(serde_json::json!({
        "summary": summary,
        "written_nodes": written_nodes,
        "written_links": written_links,
        "written_geojson_features": written_geojson,
        "out": dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_sec(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(body);
    }

    fn build_synthetic_region_pso(
        region: u16,
        nodes: &[(u16, [f32; 3], u16, u32)],
        links: &[(PavementAddr, PavementAddr, u8, u8, u32, u32, u8)],
    ) -> Vec<u8> {
        // LSCH: CPavementRegion, CPavementNode, CPavementNodeLink
        let mut lsch = Vec::new();
        let hdr = |buf: &mut Vec<u8>, h32: u32, size: u32, mc: u16| {
            buf.extend_from_slice(&(h32 as u64).to_le_bytes());
            buf.extend_from_slice(&0u64.to_le_bytes());
            buf.extend_from_slice(&[0xaa; 8]);
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&mc.to_le_bytes());
        };
        let mem = |buf: &mut Vec<u8>, hash: u32, off: u32, ty: u8, extra: u32| {
            buf.extend_from_slice(&hash.to_le_bytes());
            buf.extend_from_slice(&off.to_le_bytes());
            buf.push(ty);
            buf.push(0);
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&extra.to_le_bytes());
        };

        hdr(&mut lsch, REGION_STRUCT, 32, 0);
        hdr(&mut lsch, NODE_STRUCT, 64, 6);
        hdr(&mut lsch, LINK_STRUCT, 24, 7);
        // NODE members
        mem(&mut lsch, 0x65f1_b6a3, 0x00, 0x05, ADDR_STRUCT);
        mem(&mut lsch, 0xd635_3998, 0x08, 0x52, 0);
        mem(&mut lsch, 0x0c92_8991, 0x20, 0x33, 0);
        mem(&mut lsch, 0xe8ab_c762, 0x30, 0x13, 0);
        mem(&mut lsch, 0xd7c0_440f, 0x34, 0x14, 0);
        mem(&mut lsch, 0x4b62_1302, 0x38, 0x65, NODE_FLAGS_ENUM);
        // LINK members
        mem(&mut lsch, 0xa022_7ad4, 0x00, 0x05, ADDR_STRUCT);
        mem(&mut lsch, 0xe875_6d2a, 0x04, 0x05, ADDR_STRUCT);
        mem(&mut lsch, 0xe113_3363, 0x08, 0x11, 0);
        mem(&mut lsch, 0xbc79_6b34, 0x09, 0x11, 0);
        mem(&mut lsch, 0x4b62_1302, 0x0C, 0x65, LINK_FLAGS_ENUM);
        mem(&mut lsch, 0x36e1_39d4, 0x10, 0x65, DIR_FLAGS_ENUM);
        mem(&mut lsch, 0xe69e_7db0, 0x14, 0x11, 0);

        // LENM: 1 sample entry for LINK_FLAGS_ENUM bit 5
        let mut lenm = Vec::new();
        lenm.extend_from_slice(&(0x1c83_4dbb_0000_0000u64 | LINK_FLAGS_ENUM as u64).to_le_bytes());
        lenm.extend_from_slice(&[0xee; 8]);
        lenm.extend_from_slice(&1u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        lenm.extend_from_slice(&5i64.to_le_bytes());
        lenm.extend_from_slice(&0x2519_9a2du32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());

        // PSIN payload (table + aligned blocks: 1=Region, 2=Nodes, 3=Links)
        let mut psin = Vec::new();
        let node_bytes_len = (nodes.len() * 64) as u32;
        let link_bytes_len = (links.len() * 24) as u32;
        for (h, len) in [(REGION_STRUCT, 32u32), (NODE_STRUCT, node_bytes_len), (LINK_STRUCT, link_bytes_len)] {
            psin.extend_from_slice(&h.to_le_bytes());
            psin.extend_from_slice(&len.to_le_bytes());
            psin.extend_from_slice(&[0xaa; 8]);
        }
        // Align relative to PSIN section start (+8 header)
        let pad_to_16 = |v: &mut Vec<u8>| {
            while (v.len() + 8) % 16 != 0 {
                v.push(0);
            }
        };
        pad_to_16(&mut psin);
        psin.extend_from_slice(&[0u8; 32]); // region root
        pad_to_16(&mut psin);
        for &(idx, pos, hdg, fl) in nodes {
            let mut b = [0u8; 64];
            b[0..2].copy_from_slice(&region.to_le_bytes());
            b[2..4].copy_from_slice(&idx.to_le_bytes());
            for k in 0..3 {
                b[0x20 + k * 4..0x24 + k * 4].copy_from_slice(&pos[k].to_le_bytes());
            }
            b[0x30..0x32].copy_from_slice(&hdg.to_le_bytes());
            b[0x38..0x3C].copy_from_slice(&fl.to_le_bytes());
            psin.extend_from_slice(&b);
        }
        pad_to_16(&mut psin);
        for &(src, dst, wl, wr, fl, dfl, dens) in links {
            let mut b = [0u8; 24];
            b[0..2].copy_from_slice(&src.region.to_le_bytes());
            b[2..4].copy_from_slice(&src.index.to_le_bytes());
            b[4..6].copy_from_slice(&dst.region.to_le_bytes());
            b[6..8].copy_from_slice(&dst.index.to_le_bytes());
            b[8] = wl;
            b[9] = wr;
            b[0x0C..0x10].copy_from_slice(&fl.to_le_bytes());
            b[0x10..0x14].copy_from_slice(&dfl.to_le_bytes());
            b[0x14] = dens;
            psin.extend_from_slice(&b);
        }

        let mut out = Vec::new();
        push_sec(&mut out, b"PSIN", &psin);
        push_sec(&mut out, b"LSCH", &lsch);
        push_sec(&mut out, b"LENM", &lenm);
        out
    }

    #[test]
    fn tile_grid_bounds_match_retail_regions() {
        assert_eq!(region_tile_bounds(2494), ([2048.0, 512.0], [2560.0, 1024.0]));
        assert_eq!(region_tile_bounds(2067), ([-1536.0, -3072.0], [-1024.0, -2560.0]));
        assert_eq!(region_tile_bounds(2909), ([-512.0, 4096.0], [0.0, 4608.0]));
    }

    #[test]
    fn pavement_struct_and_field_names_resolve_by_exact_joaat() {
        for (h, name) in [
            (REGION_STRUCT, "CPavementRegion"),
            (NODE_STRUCT, "CPavementNode"),
            (LINK_STRUCT, "CPavementNodeLink"),
            (ADDR_STRUCT, "CPavementNodeAddress"),
        ] {
            assert_eq!(crate::meta7a::struct_name(h), Some(name), "struct {name}");
        }
        for (h, name) in [
            (0x24f9_8f0c, "PavementNodes"),
            (0x1d88_3a9c, "PavementLinks"),
            (0x9e70_e58e, "Region"),
            (0x3dbc_f2f4, "Index"),
            (0x65f1_b6a3, "Address"),
            (0xd635_3998, "Links"),
            (0x0c92_8991, "Position"),
            (0xe8ab_c762, "Heading"),
            (0xd7c0_440f, "HeadingLength"),
            (0x4b62_1302, "Flags"),
            (0xa022_7ad4, "SourceNode"),
            (0xe875_6d2a, "TargetNode"),
            (0xe113_3363, "WidthLeft"),
            (0xbc79_6b34, "WidthRight"),
            (0x36e1_39d4, "DirectionFlags"),
            (0xe69e_7db0, "PedDensity"),
        ] {
            assert_eq!(crate::names::joaat_exact(name), h, "field {name}");
            assert_eq!(crate::meta7a::field_name(h), name);
        }
    }

    #[test]
    fn decodes_and_stitches_cross_region_pavement_links() {
        let pso_a = build_synthetic_region_pso(
            2494,
            &[(0, [2050.0, 1020.0, 2.0], 0, 0), (1, [2050.0, 1023.0, 2.0], 0, 2)],
            &[
                (PavementAddr { region: 2494, index: 0 }, PavementAddr { region: 2494, index: 1 }, 6, 5, 1 << 5, 0, 7),
                (PavementAddr { region: 2494, index: 1 }, PavementAddr { region: 2554, index: 0 }, 8, 8, 1 << 5, 1, 9),
            ],
        );
        let pso_b = build_synthetic_region_pso(
            2554,
            &[(0, [2050.0, 1027.0, 2.0], 180, 0)],
            &[],
        );

        let (r_a, em_a) = parse_region("tile_a", &pso_a).expect("parse tile_a");
        let (r_b, _) = parse_region("tile_b", &pso_b).expect("parse tile_b");
        let mut ds = PavementDataset { regions: vec![r_a, r_b], enums: em_a, psos_scanned: 2 };
        let (_, cross_ok) = stitch_lengths(&mut ds.regions);
        assert_eq!(cross_ok, 1);

        assert!((ds.regions[0].links[0].length_m.unwrap() - 3.0).abs() < 1e-4);
        assert!((ds.regions[0].links[1].length_m.unwrap() - 4.0).abs() < 1e-4);

        let sum = summarize("levels.rpf", &ds, &Filter::default());
        assert_eq!(sum.regions, 2);
        assert_eq!(sum.total_nodes, 3);
        assert_eq!(sum.total_links, 2);
        assert_eq!(sum.cross_region_links, 1);
        assert_eq!(sum.cross_region_resolved, 1);
        assert_eq!(sum.width_left_max, 8);
        assert_eq!(sum.link_flag_bits.len(), 1);
        assert_eq!(sum.link_flag_bits[0].bit, 5);
        assert_eq!(sum.link_flag_bits[0].hash.as_deref(), Some("25199a2d"));

        let cross_only = summarize("levels.rpf", &ds, &Filter { cross_region_only: true, ..Default::default() });
        assert_eq!(cross_only.total_links, 1);
        assert_eq!(cross_only.cross_region_links, 1);
    }
}
