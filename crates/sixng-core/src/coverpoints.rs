//! World AI tactical cover points and swap manifest (`navmeshes.rpf` `0x7a`
//! self-describing meta resources).
//!
//! Alongside the `CNavMesh` geometry tiles (`navmesh.rs`), `navmeshes.rpf`
//! holds `9,602` companion `128 × 128 m` cover region tiles (`2283b2cb`) and
//! one global `CCoverSwapManifest` (`b6dbe11b`, `1,829` entries).
//!
//! # Layout
//!
//! - **Cover region (`2283b2cb`, 304 B):** `Version` (`5`), `Name` (`u32`),
//!   `AABB` (`f377e8c8`, `min`/`max` world box), `SubRegions` (`256` = `16 × 16`
//!   8 m spatial buckets `de5f1345`), cover points (`d3fdf10e`, array of
//!   `0bcb00e4`), and cover edge/vantage links (`a5b0f0ba` -> `9b39705a` ->
//!   `bb5a70d8`).
//! - **Cover point (`0bcb00e4`, 160 B):**
//!   - `vPos` (`22fd8635`, `[f32; 3]`): world position (RAGE Z-up, metres).
//!   - `Direction` (`a0567985`, `f32`): facing angle in degrees (`0..360`).
//!   - `fCoverHeight` (`549f516c`, `f32`): obstacle height in metres.
//!   - `Usage` (`5dfe946b`, `u8`, enum `7245ba24`): `0` wall-to-left,
//!     `1` wall-to-right, `2` wall-to-neither, `3` wall-to-both.
//!   - `Height` (`f187b0d3`, `u8`, enum `5c3b2e01`): `0` low, `1` high,
//!     `2` too-high (standing).
//!   - `Flags` (`4b621302`, 56-bit bitset, enum `42338022` = `COVFLAG_*`,
//!     28 named bits in `enum_values.txt`).
//!   - Self / neighbour links (`1863ce8e`, `81bfd8cf`, `1806fc29` -> `a33600ff`:
//!     `region_index`, `uLocalId`, 64-bit `guid`).
//! - **Swap manifest (`CCoverSwapManifest`, `b6dbe11b`):** array `Entries` of
//!   `0904902e` `{ RegionIndex, SwapName (u64), 52fb33a7, ace65c57 }`.

use crate::classify::Kind;
use crate::export::Workspace;
use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

pub const COVER_REGION: u32 = 0x2283_b2cb;
pub const COVER_POINT: u32 = 0x0bcb_00e4;
pub const COVER_EDGE: u32 = 0xbb5a_70d8;
pub const COVER_SWAP_MANIFEST: u32 = 0xb6db_e11b; // CCoverSwapManifest
pub const COVER_SWAP_ENTRY: u32 = 0x0904_902e;
pub const COVFLAG_ENUM: u32 = 0x4233_8022;

/// Decode set `COVFLAG_*` bits from a cover point's 56-bit flag mask using the
/// executable's enum table (`42338022`).
pub fn flag_names(mask: u64) -> Vec<String> {
    let mut out = Vec::new();
    for bit in 0..56u32 {
        if (mask >> bit) & 1 != 0 {
            let nm = meta7a::enum_value_name(COVFLAG_ENUM, bit as i64)
                .map(str::to_string)
                .unwrap_or_else(|| format!("bit{bit}"));
            out.push(nm);
        }
    }
    out
}

pub fn usage_name(u: u8) -> &'static str {
    match u {
        0 => "WALL_TO_LEFT",
        1 => "WALL_TO_RIGHT",
        2 => "WALL_TO_NEITHER",
        3 => "WALL_TO_BOTH",
        _ => "UNKNOWN",
    }
}

/// Cover obstacle height class (`5c3b2e01`, verified against `fCoverHeight`
/// across all 15.47 M retail cover points):
/// `0` = prone / very low (`0.00..0.57 m`), `2` = crouch (`0.62..1.51 m`),
/// `3` = standing / full wall (`1.76..4.01 m`).
pub fn height_name(h: u8) -> &'static str {
    match h {
        0 => "VERY_LOW",
        1 => "LOW",
        2 => "CROUCH",
        3 => "STANDING",
        _ => "UNKNOWN",
    }
}

/// Cover point identity / neighbour reference (`a33600ff`, 16 B).
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct CoverRef {
    pub region_index: u32,
    pub local_id: u32,
    pub guid: u64,
}

/// One tactical AI cover point (`0bcb00e4`, 160 B).
#[derive(Debug, Clone, Serialize)]
pub struct CoverPoint {
    pub self_ref: CoverRef,
    pub prev_ref: CoverRef,
    pub next_ref: CoverRef,
    /// World position (RAGE Z-up, metres).
    pub pos: [f32; 3],
    /// Facing angle in degrees (`0..360`).
    pub direction: f32,
    /// Cover obstacle height in metres (`fCoverHeight`).
    pub cover_height: f32,
    pub usage: u8,
    pub height: u8,
    /// Top-level 56-bit `COVFLAG_*` bitset (`4b621302`).
    pub flags: u64,
    /// Per-stance 56-bit `COVFLAG_*` bitsets (`94a7f161`, `ac5e4dde`, `fb8375c7`).
    pub stance_flags: [u64; 3],
    pub stance_heights: [u8; 3],
    pub material_id: u64,
}

impl CoverPoint {
    /// Union of top-level and per-stance `COVFLAG_*` bitsets.
    pub fn combined_flags(&self) -> u64 {
        self.flags | self.stance_flags[0] | self.stance_flags[1] | self.stance_flags[2]
    }
}

/// One `128 × 128 m` cover region tile (`2283b2cb`, 304 B).
#[derive(Debug, Clone, Serialize)]
pub struct CoverRegion {
    pub entry_id: String,
    pub version: i32,
    pub name_hash: u32,
    pub bbox: [[f32; 3]; 2],
    pub point_count: usize,
    pub edge_count: usize,
    pub points: Vec<CoverPoint>,
}

/// One dynamic cover swap entry (`0904902e`) from `CCoverSwapManifest`.
#[derive(Debug, Clone, Serialize)]
pub struct CoverSwapEntry {
    pub region_index: u32,
    pub swap_name: String,
    pub hash_a: u32,
    pub hash_b: u32,
}

fn off(m: &Meta, sh: u32, mh: u32) -> Option<usize> {
    m.structs.get(&sh)?.members.iter().find(|mb| mb.hash == mh).map(|mb| mb.off as usize)
}

fn read_u56(b: &[u8], o: usize) -> u64 {
    let mut v = 0u64;
    for i in 0..7 {
        if let Some(&byte) = b.get(o + i) {
            v |= (byte as u64) << (8 * i);
        }
    }
    v
}

fn read_ref(r: &Resource, o: usize, off_guid: usize, off_reg: usize, off_loc: usize) -> CoverRef {
    CoverRef {
        guid: r.u64(o + off_guid),
        region_index: r.u32(o + off_reg),
        local_id: r.u32(o + off_loc),
    }
}

/// Decode one `2283b2cb` cover region tile from a parsed `Meta` resource.
pub fn decode_region(entry_id: &str, m: &Meta) -> Option<CoverRegion> {
    let r = m.r;
    let ro = *m.objects(COVER_REGION).first()?;
    let v3 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8)];

    let version = off(m, COVER_REGION, 0x5314_9a19).map(|f| r.u32(ro + f) as i32).unwrap_or(0);
    let name_hash = off(m, COVER_REGION, 0xacec_22be).map(|f| r.u32(ro + f)).unwrap_or(0);
    let bbox = off(m, COVER_REGION, 0x6359_09d7)
        .map(|f| {
            let ao = ro + f;
            let mn = off(m, 0xf377_e8c8, 0xfe30_e6f3).unwrap_or(0);
            let mx = off(m, 0xf377_e8c8, 0x6060_68c4).unwrap_or(16);
            [v3(ao + mn), v3(ao + mx)]
        })
        .unwrap_or([[0.0; 3]; 2]);

    let edge_count = m.objects(COVER_EDGE).len();

    let cp_sz = m.structs.get(&COVER_POINT).map(|s| s.size as usize).unwrap_or(0);
    let ref_guid = off(m, 0xa336_00ff, 0xc27e_b16e).unwrap_or(0);
    let ref_reg = off(m, 0xa336_00ff, 0xbaa6_2f85).unwrap_or(8);
    let ref_loc = off(m, 0xa336_00ff, 0x80b6_4ecc).unwrap_or(12);

    let o_self = off(m, COVER_POINT, 0x1863_ce8e);
    let o_prev = off(m, COVER_POINT, 0x81bf_d8cf);
    let o_next = off(m, COVER_POINT, 0x1806_fc29);
    let o_mat = off(m, COVER_POINT, 0x9a54_27e8);
    let o_pos = off(m, COVER_POINT, 0x22fd_8635);
    let o_dir = off(m, COVER_POINT, 0xa056_7985);
    let o_cheight = off(m, COVER_POINT, 0x549f_516c);
    let o_usage = off(m, COVER_POINT, 0x5dfe_946b);
    let o_height = off(m, COVER_POINT, 0xf187_b0d3);
    let o_flags = off(m, COVER_POINT, 0x4b62_1302);
    let o_st0 = off(m, COVER_POINT, 0x94a7_f161);
    let o_st1 = off(m, COVER_POINT, 0xac5e_4dde);
    let o_st2 = off(m, COVER_POINT, 0xfb83_75c7);
    let st_h = off(m, 0x7f07_2f43, 0xf187_b0d3).unwrap_or(0);
    let st_f = off(m, 0x7f07_2f43, 0x4b62_1302).unwrap_or(1);

    let mut points = Vec::new();
    if let (Some(po_off), true) = (off(m, COVER_REGION, 0xd3fd_f10e), cp_sz > 0) {
        if let Some((_, base)) = m.ptr(r.u64(ro + po_off)) {
            let n = (r.u16(ro + po_off + 8) as usize).min(100_000);
            points.reserve(n);
            for i in 0..n {
                let p = base + i * cp_sz;
                let read_st = |mo: Option<usize>| -> (u8, u64) {
                    match mo {
                        Some(f) => (
                            r.sys.get(p + f + st_h).copied().unwrap_or(0),
                            read_u56(&r.sys, p + f + st_f),
                        ),
                        None => (0, 0),
                    }
                };
                let (sh0, sf0) = read_st(o_st0);
                let (sh1, sf1) = read_st(o_st1);
                let (sh2, sf2) = read_st(o_st2);
                points.push(CoverPoint {
                    self_ref: o_self.map(|f| read_ref(r, p + f, ref_guid, ref_reg, ref_loc)).unwrap_or_default(),
                    prev_ref: o_prev.map(|f| read_ref(r, p + f, ref_guid, ref_reg, ref_loc)).unwrap_or_default(),
                    next_ref: o_next.map(|f| read_ref(r, p + f, ref_guid, ref_reg, ref_loc)).unwrap_or_default(),
                    pos: o_pos.map(|f| v3(p + f)).unwrap_or_default(),
                    direction: o_dir.map(|f| r.f32(p + f)).unwrap_or(0.0),
                    cover_height: o_cheight.map(|f| r.f32(p + f)).unwrap_or(0.0),
                    usage: o_usage.and_then(|f| r.sys.get(p + f).copied()).unwrap_or(0),
                    height: o_height.and_then(|f| r.sys.get(p + f).copied()).unwrap_or(0),
                    flags: o_flags.map(|f| read_u56(&r.sys, p + f)).unwrap_or(0),
                    stance_flags: [sf0, sf1, sf2],
                    stance_heights: [sh0, sh1, sh2],
                    material_id: o_mat.map(|f| r.u64(p + f)).unwrap_or(0),
                });
            }
        }
    }

    Some(CoverRegion {
        entry_id: entry_id.to_string(),
        version,
        name_hash,
        bbox,
        point_count: points.len(),
        edge_count,
        points,
    })
}

/// Decode `CCoverSwapManifest` (`b6dbe11b`) entries if present in `m`.
pub fn decode_swaps(m: &Meta) -> Vec<CoverSwapEntry> {
    let r = m.r;
    if m.objects(COVER_SWAP_MANIFEST).is_empty() {
        return Vec::new();
    }
    let o_reg = off(m, COVER_SWAP_ENTRY, crate::names::joaat_exact("RegionIndex")).unwrap_or(0);
    let o_swap = off(m, COVER_SWAP_ENTRY, crate::names::joaat_exact("SwapName")).unwrap_or(8);
    let o_a = off(m, COVER_SWAP_ENTRY, 0x52fb_33a7).unwrap_or(16);
    let o_b = off(m, COVER_SWAP_ENTRY, 0xace6_5c57).unwrap_or(20);
    m.objects(COVER_SWAP_ENTRY)
        .into_iter()
        .map(|o| CoverSwapEntry {
            region_index: r.u32(o + o_reg),
            swap_name: format!("{:016x}", r.u64(o + o_swap)),
            hash_a: r.u32(o + o_a),
            hash_b: r.u32(o + o_b),
        })
        .collect()
}

pub struct Options {
    pub archive: String,
    pub bbox: Option<[f32; 4]>,
    pub flag: Option<String>,
    pub write_points: bool,
}

fn overlaps_2d(a: &[[f32; 3]; 2], b: [f32; 4]) -> bool {
    a[1][0] >= b[0] && a[0][0] <= b[2] && a[1][1] >= b[1] && a[0][1] <= b[3]
}

/// Scan every `0x7a` meta resource in `navmeshes.rpf` (in parallel) to decode
/// all cover point regions and `CCoverSwapManifest`, optionally writing
/// `<out>/coverpoints/{tiles.jsonl,swaps.json}` (and `points.jsonl` with `--points`).
pub fn export(ws: &Workspace, out_dir: Option<&Path>, opts: &Options) -> Result<Value> {
    let a = ws.resolve(&opts.archive)?;
    let ix = ws.load_index(&a)?;
    let metas: Vec<&crate::scan::Entry> = ix
        .entries
        .iter()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .collect();

    let decoded: Vec<(u64, Option<CoverRegion>, Vec<CoverSwapEntry>)> = metas
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&a.path, e).ok()?;
            let m = Meta::parse(&r)?;
            let reg = decode_region(&e.id, &m);
            let swaps = decode_swaps(&m);
            if reg.is_none() && swaps.is_empty() {
                return None;
            }
            Some((e.off, reg, swaps))
        })
        .collect();

    let mut rows = decoded;
    rows.sort_by_key(|x| x.0);

    let mut regions = Vec::new();
    let mut swaps = Vec::new();
    for (_, reg, sw) in rows {
        if let Some(reg) = reg {
            if let Some(req) = opts.bbox {
                if !overlaps_2d(&reg.bbox, req) {
                    continue;
                }
            }
            regions.push(reg);
        }
        swaps.extend(sw);
    }

    let mut total_points = 0usize;
    let mut total_edges = 0usize;
    let mut usage_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut height_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut flag_counts: BTreeMap<String, usize> = BTreeMap::new();
    let flag_filter = opts.flag.as_deref().map(|s| s.to_ascii_uppercase());

    for reg in &regions {
        total_edges += reg.edge_count;
        for pt in &reg.points {
            total_points += 1;
            *usage_counts.entry(usage_name(pt.usage)).or_default() += 1;
            *height_counts.entry(height_name(pt.height)).or_default() += 1;
            let combined = pt.combined_flags();
            for bit in 0..56u32 {
                if (combined >> bit) & 1 != 0 {
                    let nm = meta7a::enum_value_name(COVFLAG_ENUM, bit as i64)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("bit{bit}"));
                    *flag_counts.entry(nm).or_default() += 1;
                }
            }
        }
    }

    let mut top_flags: Vec<(String, usize)> = flag_counts.into_iter().collect();
    top_flags.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let mut res = json!({
        "archive": a.id,
        "metas_scanned": metas.len(),
        "tiles": regions.len(),
        "points": total_points,
        "edges": total_edges,
        "swap_entries": swaps.len(),
        "usage": usage_counts,
        "height": height_counts,
        "top_flags": top_flags.iter().take(20).map(|(k, v)| json!({"flag": k, "count": v})).collect::<Vec<_>>(),
    });

    if let Some(po) = out_dir {
        let dir = po.join("coverpoints");
        std::fs::create_dir_all(&dir)?;
        crate::atomic::write(dir.join("swaps.json"), serde_json::to_vec_pretty(&swaps)?)?;
        let mut tw = crate::atomic::AtomicFile::create(dir.join("tiles.jsonl"))?;
        for reg in &regions {
            let row = json!({
                "entry_id": reg.entry_id,
                "version": reg.version,
                "name_hash": format!("{:08x}", reg.name_hash),
                "bbox": reg.bbox,
                "points": reg.point_count,
                "edges": reg.edge_count,
            });
            writeln!(tw, "{row}")?;
        }
        tw.commit()?;
        if opts.write_points {
            let mut pw = crate::atomic::AtomicFile::create(dir.join("points.jsonl"))?;
            let mut written = 0usize;
            for reg in &regions {
                for pt in &reg.points {
                    if let Some(req) = opts.bbox {
                        if pt.pos[0] < req[0] || pt.pos[0] > req[2] || pt.pos[1] < req[1] || pt.pos[1] > req[3] {
                            continue;
                        }
                    }
                    let fnames = flag_names(pt.combined_flags());
                    if let Some(ref ff) = flag_filter {
                        if !fnames.iter().any(|f| f.to_ascii_uppercase().contains(ff)) {
                            continue;
                        }
                    }
                    let row = json!({
                        "tile": reg.entry_id,
                        "region": pt.self_ref.region_index,
                        "local_id": pt.self_ref.local_id,
                        "pos": pt.pos,
                        "dir": pt.direction,
                        "cover_height": pt.cover_height,
                        "usage": usage_name(pt.usage),
                        "height": height_name(pt.height),
                        "flags": format!("{:014x}", pt.flags),
                        "combined_flags": format!("{:014x}", pt.combined_flags()),
                        "flag_names": fnames,
                    });
                    writeln!(pw, "{row}")?;
                    written += 1;
                }
            }
            pw.commit()?;
            res["points_written"] = json!(written);
        }
        res["out"] = json!(dir);
    }

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta7a::{Member, StructDef};
    use std::collections::HashMap;

    #[test]
    fn covflag_enum_names_resolve_from_table() {
        let mask = (1u64 << 1) | (1u64 << 11) | (1u64 << 26) | (1u64 << 27);
        let names = flag_names(mask);
        assert_eq!(names, vec!["COVFLAG_THIN_POINT", "COVFLAG_INTERIOR_POINT", "COVFLAG_VANTAGE_POINT", "COVFLAG_ROOF"]);
        assert_eq!(crate::names::joaat_exact("CCoverSwapManifest"), COVER_SWAP_MANIFEST);
    }

    #[test]
    fn decodes_synthetic_cover_region() {
        let mut sys = vec![0u8; 0x300];
        let put32 = |s: &mut [u8], o: usize, v: u32| s[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |s: &mut [u8], o: usize, v: u64| s[o..o + 8].copy_from_slice(&v.to_le_bytes());
        let put16 = |s: &mut [u8], o: usize, v: u16| s[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let putf = |s: &mut [u8], o: usize, v: f32| s[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let pref = |bi: u64, off: u64| (off << 20) | bi;

        // Block 1: COVER_REGION @ 0x00 (0x60B)
        put32(&mut sys, 0x00, 5); // version
        put32(&mut sys, 0x04, 0x1234_5678); // name
        // AABB at +0x10 (32B)
        putf(&mut sys, 0x10, -128.0); putf(&mut sys, 0x14, -128.0); putf(&mut sys, 0x18, -50.0);
        putf(&mut sys, 0x20, 0.0); putf(&mut sys, 0x24, 0.0); putf(&mut sys, 0x28, 200.0);
        // points array at +0x30 -> block 2, 1 item
        put64(&mut sys, 0x30, pref(2, 0));
        put16(&mut sys, 0x38, 1);

        // Block 2: COVER_POINT @ 0x100 (0x80B)
        let p = 0x100;
        put64(&mut sys, p, 0xdead_beef); put32(&mut sys, p + 8, 104684); put32(&mut sys, p + 12, 7);
        putf(&mut sys, p + 0x30, -64.5); putf(&mut sys, p + 0x34, -32.25); putf(&mut sys, p + 0x38, 4.0);
        putf(&mut sys, p + 0x40, 180.0); // dir
        putf(&mut sys, p + 0x44, 1.45); // cover_height
        sys[p + 0x48] = 3; // usage
        sys[p + 0x49] = 2; // height
        let fl: u64 = (1u64 << 1) | (1u64 << 12); // THIN_POINT | WINDOW
        sys[p + 0x50..p + 0x57].copy_from_slice(&fl.to_le_bytes()[..7]);

        let mem = |hash: u32, off: u32| Member { hash, off, ty: 0, sub: 0, reference: 0, extra: 0 };
        let mut structs = HashMap::new();
        structs.insert(COVER_REGION, StructDef {
            hash: COVER_REGION,
            size: 0x60,
            members: vec![mem(0x5314_9a19, 0x00), mem(0xacec_22be, 0x04), mem(0x6359_09d7, 0x10), mem(0xd3fd_f10e, 0x30)],
        });
        structs.insert(0xf377_e8c8, StructDef {
            hash: 0xf377_e8c8,
            size: 32,
            members: vec![mem(0xfe30_e6f3, 0), mem(0x6060_68c4, 16)],
        });
        structs.insert(0xa336_00ff, StructDef {
            hash: 0xa336_00ff,
            size: 16,
            members: vec![mem(0xc27e_b16e, 0), mem(0xbaa6_2f85, 8), mem(0x80b6_4ecc, 12)],
        });
        structs.insert(COVER_POINT, StructDef {
            hash: COVER_POINT,
            size: 0x80,
            members: vec![
                mem(0x1863_ce8e, 0x00), mem(0x22fd_8635, 0x30), mem(0xa056_7985, 0x40),
                mem(0x549f_516c, 0x44), mem(0x5dfe_946b, 0x48), mem(0xf187_b0d3, 0x49), mem(0x4b62_1302, 0x50),
            ],
        });

        let r = Resource { sys, gfx: vec![], gfx_base: 0 };
        let meta = Meta { r: &r, structs, blocks: vec![(COVER_REGION, 0x60, 0), (COVER_POINT, 0x80, 0x100)], pso: false };
        let reg = decode_region("navmeshes.rpf@1000", &meta).unwrap();
        assert_eq!((reg.version, reg.name_hash, reg.point_count), (5, 0x1234_5678, 1));
        assert_eq!(reg.bbox, [[-128.0, -128.0, -50.0], [0.0, 0.0, 200.0]]);
        let cp = &reg.points[0];
        assert_eq!(cp.self_ref, CoverRef { region_index: 104684, local_id: 7, guid: 0xdead_beef });
        assert_eq!(cp.pos, [-64.5, -32.25, 4.0]);
        assert_eq!((cp.direction, cp.usage, cp.height), (180.0, 3, 2));
        assert_eq!(flag_names(cp.flags), vec!["COVFLAG_THIN_POINT", "COVFLAG_WINDOW"]);
    }
}
