//! Unified world reflection probe decoder (`sixng probes`) for `levels.rpf`.
//!
//! Decodes every reflection probe box (`0x7bef699e`, 96 B) across an archive:
//!
//! 1. **Exterior world reflection probes (`CMapData.4d4a0635`):** stored on
//!    `CMapData` (`0xd3593fa6`) resources directly in RAGE world space (Z-up, m).
//! 2. **Interior MLO room reflection probes (`CMloRoomDef.4b496f93`):** stored
//!    in interior-local space on `CMloArchetypeDef` rooms and transformed into
//!    world space through every placed `CMloInstanceDef` (`0x09cc28be`).
//!
//! ```text
//! ReflectionProbe (0x7bef699e, 96 B):
//!   +0x00 672d4771 center_offset     (vec3)
//!   +0x10 98474238 min_extents       (vec3)
//!   +0x20 ea55969b max_extents       (vec3)
//!   +0x30 77dd4010 rotation          (vec4 quaternion x, y, z, w)
//!   +0x40 0ed751b9 influence_extents (vec3)
//!   +0x50 b835b0fa priority          (u8)
//!   +0x58 9a7b6e6d guid              (u64)
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::gltf::{self, Material, NodeGroup, TriPrim};
use crate::lights;
use crate::meta7a::{self, Meta, MloInstance, MloReflectionProbe};
use crate::resource::Resource;
use crate::scan::Entry;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;

/// `CMapData` member hash holding the exterior reflection probe array.
pub const MAPDATA_PROBES_FIELD: u32 = 0x4d4a_0635;
/// Reflection probe struct hash (`7bef699e`, 96 B).
pub const REFLECTION_PROBE: u32 = meta7a::MLO_REFLECTION_PROBE;

#[derive(Debug, Clone, Serialize)]
pub struct WorldProbe {
    /// `"exterior"` (`CMapData.4d4a0635`) or `"interior"` (`CMloRoomDef.4b496f93`).
    pub kind: &'static str,
    pub entry_id: String,
    pub guid: String,
    pub priority: u8,
    /// Probe capture/sample center offset (interior-local for interior, world/local offset for exterior).
    pub center_offset: [f32; 3],
    /// Stored `min_extents` / `max_extents` before MLO world transform.
    pub min_extents: [f32; 3],
    pub max_extents: [f32; 3],
    /// World-space box center (RAGE Z-up, m).
    pub center_world: [f32; 3],
    /// World-space half-extents along the probe's oriented axes `[hx, hy, hz]`.
    pub half_extents: [f32; 3],
    /// World-space orientation quaternion `(x, y, z, w)`.
    pub rotation_world: [f32; 4],
    /// World-space axis-aligned bounding box `[min, max]`.
    pub bbox_world: [[f32; 3]; 2],
    /// Per-axis blend/influence extents (`0ed751b9`).
    pub influence_extents: [f32; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interior_arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProbeDataset {
    pub metas_scanned: usize,
    pub exterior_files: usize,
    pub interior_files: usize,
    pub interior_archetype_probes: usize,
    pub probes: Vec<WorldProbe>,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Optional world XY bounding box `[min_x, min_y, max_x, max_y]`.
    pub bbox: Option<[f32; 4]>,
    pub exterior_only: bool,
    pub interior_only: bool,
    pub min_priority: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeSummary {
    pub archive: String,
    pub metas_scanned: usize,
    pub exterior_files: usize,
    pub interior_files: usize,
    pub interior_archetype_probes: usize,
    pub total_probes: usize,
    pub exterior_probes: usize,
    pub interior_probes: usize,
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub priorities: BTreeMap<u8, usize>,
}

fn norm_quat(q: [f32; 4]) -> [f32; 4] {
    let l2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !l2.is_finite() || l2 < 1e-12 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        let inv = 1.0 / l2.sqrt();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    }
}

fn mul_quat(b: [f32; 4], a: [f32; 4]) -> [f32; 4] {
    norm_quat([
        b[3] * a[0] + b[0] * a[3] + b[1] * a[2] - b[2] * a[1],
        b[3] * a[1] - b[0] * a[2] + b[1] * a[3] + b[2] * a[0],
        b[3] * a[2] + b[0] * a[1] - b[1] * a[0] + b[2] * a[3],
        b[3] * a[3] - b[0] * a[0] - b[1] * a[1] - b[2] * a[2],
    ])
}

/// Extract exterior `CMapData.4d4a0635` reflection probes (`7bef699e`) from one `Meta`.
pub fn exterior_probes(m: &Meta) -> Vec<MloReflectionProbe> {
    let r = m.r;
    let off = |sh: u32, mh: u32| -> Option<usize> {
        m.structs.get(&sh)?.members.iter().find(|mb| mb.hash == mh).map(|mb| mb.off as usize)
    };
    let Some(md_field) = off(meta7a::MAPDATA, MAPDATA_PROBES_FIELD) else {
        return Vec::new();
    };
    let probe_sz = m.structs.get(&REFLECTION_PROBE).map(|s| s.size as usize).unwrap_or(0);
    if probe_sz == 0 {
        return Vec::new();
    }
    let pr_center = off(REFLECTION_PROBE, 0x672d_4771);
    let pr_min = off(REFLECTION_PROBE, 0x9847_4238);
    let pr_max = off(REFLECTION_PROBE, 0xea55_969b);
    let pr_rot = off(REFLECTION_PROBE, 0x77dd_4010);
    let pr_infl = off(REFLECTION_PROBE, 0x0ed7_51b9);
    let pr_prio = off(REFLECTION_PROBE, 0xb835_b0fa);
    let pr_guid = off(REFLECTION_PROBE, 0x9a7b_6e6d);

    let v3 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8)];
    let v4 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8), r.f32(a + 12)];

    let mut out = Vec::new();
    for mo in m.objects(meta7a::MAPDATA) {
        let at = mo + md_field;
        if at + 16 > r.sys.len() {
            continue;
        }
        let Some((_, base)) = m.ptr(r.u64(at)) else { continue };
        let n = r.u16(at + 8) as usize;
        for k in 0..n.min(8192) {
            let po = base + k * probe_sz;
            if po + probe_sz > r.sys.len() {
                break;
            }
            out.push(MloReflectionProbe {
                center_offset: pr_center.map(|f| v3(po + f)).unwrap_or([0.0; 3]),
                min_extents: pr_min.map(|f| v3(po + f)).unwrap_or([0.0; 3]),
                max_extents: pr_max.map(|f| v3(po + f)).unwrap_or([0.0; 3]),
                rotation: pr_rot.map(|f| v4(po + f)).unwrap_or([0.0, 0.0, 0.0, 1.0]),
                influence_extents: pr_infl.map(|f| v3(po + f)).unwrap_or([0.0; 3]),
                priority: pr_prio.and_then(|f| r.sys.get(po + f).copied()).unwrap_or(0),
                guid: pr_guid.map(|f| r.u64(po + f)).unwrap_or(0),
            });
        }
    }
    out
}

fn obb_corners(center: [f32; 3], half: [f32; 3], rot: [f32; 4]) -> [[f32; 3]; 8] {
    let q = norm_quat(rot);
    let signs: [[f32; 3]; 8] = [
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let mut out = [[0.0; 3]; 8];
    for (i, s) in signs.iter().enumerate() {
        let local = [s[0] * half[0], s[1] * half[1], s[2] * half[2]];
        let r = lights::rotate(q, local);
        out[i] = [center[0] + r[0], center[1] + r[1], center[2] + r[2]];
    }
    out
}

fn corners_aabb(corners: &[[f32; 3]; 8]) -> [[f32; 3]; 2] {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for c in corners {
        for k in 0..3 {
            lo[k] = lo[k].min(c[k]);
            hi[k] = hi[k].max(c[k]);
        }
    }
    [lo, hi]
}

fn probe_to_world(
    kind: &'static str,
    entry_id: &str,
    pr: &MloReflectionProbe,
    mlo_inst: Option<(&str, u32, &MloInstance, Option<String>)>,
) -> WorldProbe {
    let lo = [
        pr.min_extents[0].min(pr.max_extents[0]),
        pr.min_extents[1].min(pr.max_extents[1]),
        pr.min_extents[2].min(pr.max_extents[2]),
    ];
    let hi = [
        pr.min_extents[0].max(pr.max_extents[0]),
        pr.min_extents[1].max(pr.max_extents[1]),
        pr.min_extents[2].max(pr.max_extents[2]),
    ];
    let local_center = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let half = [(hi[0] - lo[0]) * 0.5, (hi[1] - lo[1]) * 0.5, (hi[2] - lo[2]) * 0.5];
    let local_q = norm_quat(pr.rotation);

    let (center_world, rotation_world, interior_arch, map_id, room) = match mlo_inst {
        Some((mid, arch, inst, rname)) => {
            let rot_c = lights::rotate(inst.rotation_world, local_center);
            let cw = [
                inst.position[0] + rot_c[0],
                inst.position[1] + rot_c[1],
                inst.position[2] + rot_c[2],
            ];
            let rw = mul_quat(inst.rotation_world, local_q);
            (cw, rw, Some(format!("{arch:08x}")), Some(mid.to_string()), rname)
        }
        None => (local_center, local_q, None, None, None),
    };
    let corners = obb_corners(center_world, half, rotation_world);
    let bbox_world = corners_aabb(&corners);

    WorldProbe {
        kind,
        entry_id: entry_id.to_string(),
        guid: format!("{:016x}", pr.guid),
        priority: pr.priority,
        center_offset: pr.center_offset,
        min_extents: pr.min_extents,
        max_extents: pr.max_extents,
        center_world,
        half_extents: half,
        rotation_world,
        bbox_world,
        influence_extents: pr.influence_extents,
        interior_arch,
        map_id,
        room,
    }
}

/// Scan an archive (`levels.rpf`) for all exterior (`CMapData.4d4a0635`) and
/// interior (`CMloRoomDef.4b496f93` placed via `CMloInstanceDef`) reflection probes.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> ProbeDataset {
    let metas: Vec<&Entry> = entries
        .iter()
        .copied()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .collect();
    let metas_scanned = metas.len();

    struct FileHit {
        id: String,
        off: u64,
        ext: Vec<MloReflectionProbe>,
        // (mlo_arch, room_name_opt, probe)
        int: Vec<(u32, Option<String>, MloReflectionProbe)>,
        insts: Vec<MloInstance>,
    }

    let hits: Vec<FileHit> = metas
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&archive.path, e).ok()?;
            let m = Meta::parse(&r)?;
            let has_probe_struct = m.structs.contains_key(&REFLECTION_PROBE);
            let has_inst = !m.objects(meta7a::MLO_INSTANCE).is_empty();
            if !has_probe_struct && !has_inst {
                return None;
            }
            let ext = if has_probe_struct { exterior_probes(&m) } else { Vec::new() };
            let mut int = Vec::new();
            if has_probe_struct && !m.objects(meta7a::MLO_ARCHETYPE).is_empty() {
                for mlo in meta7a::mlos(&m) {
                    for (ri, rm) in mlo.room_defs.iter().enumerate() {
                        if rm.reflection_probes.is_empty() {
                            continue;
                        }
                        let rname = crate::names::lookup(rm.name, crate::names::Ctx::Field)
                            .unwrap_or_else(|| format!("room_{ri:02}_{:08x}", rm.name));
                        for pr in &rm.reflection_probes {
                            int.push((mlo.name, Some(rname.clone()), pr.clone()));
                        }
                    }
                }
            }
            let insts = if has_inst { meta7a::mlo_instances(&m) } else { Vec::new() };
            if ext.is_empty() && int.is_empty() && insts.is_empty() {
                return None;
            }
            Some(FileHit { id: e.id.clone(), off: e.off, ext, int, insts })
        })
        .collect();

    let mut inst_by_arch: HashMap<u32, Vec<(String, MloInstance)>> = HashMap::new();
    for h in &hits {
        for inst in &h.insts {
            inst_by_arch.entry(inst.archetype).or_default().push((h.id.clone(), inst.clone()));
        }
    }

    let mut hits_sorted = hits;
    hits_sorted.sort_by_key(|h| h.off);

    let mut ds = ProbeDataset {
        metas_scanned,
        ..Default::default()
    };

    for h in &hits_sorted {
        if !h.ext.is_empty() {
            ds.exterior_files += 1;
            for pr in &h.ext {
                ds.probes.push(probe_to_world("exterior", &h.id, pr, None));
            }
        }
        if !h.int.is_empty() {
            ds.interior_files += 1;
            ds.interior_archetype_probes += h.int.len();
            for (arch, rname, pr) in &h.int {
                if let Some(insts) = inst_by_arch.get(arch) {
                    for (mid, inst) in insts {
                        ds.probes.push(probe_to_world(
                            "interior",
                            &h.id,
                            pr,
                            Some((mid.as_str(), *arch, inst, rname.clone())),
                        ));
                    }
                }
            }
        }
    }

    ds
}

fn matches_filter(p: &WorldProbe, f: &Filter) -> bool {
    if f.exterior_only && p.kind != "exterior" {
        return false;
    }
    if f.interior_only && p.kind != "interior" {
        return false;
    }
    if let Some(mp) = f.min_priority {
        if p.priority < mp {
            return false;
        }
    }
    if let Some([x0, y0, x1, y1]) = f.bbox {
        if p.bbox_world[1][0] < x0 || p.bbox_world[0][0] > x1 || p.bbox_world[1][1] < y0 || p.bbox_world[0][1] > y1 {
            return false;
        }
    }
    true
}

pub fn summarize(archive: &str, ds: &ProbeDataset, f: &Filter) -> ProbeSummary {
    let mut exterior_probes = 0usize;
    let mut interior_probes = 0usize;
    let mut priorities: BTreeMap<u8, usize> = BTreeMap::new();
    let mut wmin = [f32::INFINITY; 3];
    let mut wmax = [f32::NEG_INFINITY; 3];

    for p in ds.probes.iter().filter(|p| matches_filter(p, f)) {
        if p.kind == "exterior" {
            exterior_probes += 1;
        } else {
            interior_probes += 1;
        }
        *priorities.entry(p.priority).or_default() += 1;
        for k in 0..3 {
            if p.center_world[k].is_finite() && p.center_world[k].abs() < 50_000.0 {
                wmin[k] = wmin[k].min(p.bbox_world[0][k]);
                wmax[k] = wmax[k].max(p.bbox_world[1][k]);
            }
        }
    }
    if !wmin[0].is_finite() {
        wmin = [0.0; 3];
        wmax = [0.0; 3];
    }

    ProbeSummary {
        archive: archive.to_string(),
        metas_scanned: ds.metas_scanned,
        exterior_files: ds.exterior_files,
        interior_files: ds.interior_files,
        interior_archetype_probes: ds.interior_archetype_probes,
        total_probes: exterior_probes + interior_probes,
        exterior_probes,
        interior_probes,
        world_min: wmin,
        world_max: wmax,
        priorities,
    }
}

fn build_probes_glb(probes: &[&WorldProbe]) -> Vec<u8> {
    let faces: [[usize; 4]; 6] = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
    ];
    let build_layer = |name: &str, mat_idx: usize, list: &[&WorldProbe]| -> Option<TriPrim> {
        let mut positions = Vec::with_capacity(list.len() * 24);
        let mut normals = Vec::with_capacity(list.len() * 24);
        let mut indices = Vec::with_capacity(list.len() * 36);
        for p in list {
            if !p.center_world.iter().all(|v| v.is_finite() && v.abs() < 50_000.0) {
                continue;
            }
            let pts = obb_corners(p.center_world, p.half_extents, p.rotation_world);
            for f in faces {
                let base = positions.len() as u32;
                let (a, b, c, d) = (pts[f[0]], pts[f[1]], pts[f[2]], pts[f[3]]);
                let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let nx = e1[1] * e2[2] - e1[2] * e2[1];
                let ny = e1[2] * e2[0] - e1[0] * e2[2];
                let nz = e1[0] * e2[1] - e1[1] * e2[0];
                let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
                let n = [nx / nl, ny / nl, nz / nl];
                positions.extend_from_slice(&[a, b, c, d]);
                normals.extend_from_slice(&[n; 4]);
                indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        }
        (!indices.is_empty()).then_some(TriPrim {
            name: name.to_string(),
            positions,
            normals: Some(normals),
            tangents: None,
            uvs: Vec::new(),
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices,
            material: Some(mat_idx),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        })
    };

    let ext: Vec<&WorldProbe> = probes.iter().copied().filter(|p| p.kind == "exterior").collect();
    let int: Vec<&WorldProbe> = probes.iter().copied().filter(|p| p.kind == "interior").collect();
    let mut groups = Vec::new();
    if let Some(tp) = build_layer("exterior_probes", 0, &ext) {
        groups.push(NodeGroup { name: "ExteriorProbes".into(), prims: vec![tp] });
    }
    if let Some(tp) = build_layer("interior_probes", 1, &int) {
        groups.push(NodeGroup { name: "InteriorProbes".into(), prims: vec![tp] });
    }
    let mats = vec![
        Material {
            name: "exterior_reflection_probe".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.15, 0.80, 0.95, 0.25],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.4,
                }
            }),
            extras: json!({"kind": "exterior"}),
        },
        Material {
            name: "interior_reflection_probe".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.95, 0.25, 0.85, 0.28],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.4,
                }
            }),
            extras: json!({"kind": "interior"}),
        },
    ];
    gltf::mesh_glb(
        "world_reflection_probes",
        &groups,
        &mats,
        &[],
        json!({"exterior": ext.len(), "interior": int.len()}),
    )
}

pub fn export_dataset(
    archive: &str,
    ds: &ProbeDataset,
    f: &Filter,
    write_glb: bool,
    out: &Path,
) -> Result<Value> {
    let dir = out.join("probes");
    fs::create_dir_all(&dir)?;

    let summary = summarize(archive, ds, f);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;

    let kept: Vec<&WorldProbe> = ds.probes.iter().filter(|p| matches_filter(p, f)).collect();
    let mut jw = crate::atomic::AtomicFile::create(dir.join("probes.jsonl"))?;
    let mut features = Vec::with_capacity(kept.len());

    for p in &kept {
        writeln!(jw, "{}", serde_json::to_string(p)?)?;
        let pts = obb_corners(p.center_world, p.half_extents, p.rotation_world);
        // Bottom-face 4 rotated XY corners (0,1,2,3) form the oriented footprint.
        let ring = json!([[
            [pts[0][0], pts[0][1]],
            [pts[1][0], pts[1][1]],
            [pts[2][0], pts[2][1]],
            [pts[3][0], pts[3][1]],
            [pts[0][0], pts[0][1]],
        ]]);
        features.push(json!({
            "type": "Feature",
            "geometry": { "type": "Polygon", "coordinates": ring },
            "properties": {
                "kind": p.kind,
                "entry_id": p.entry_id,
                "guid": p.guid,
                "priority": p.priority,
                "center_z": p.center_world[2],
                "half_extents": p.half_extents,
                "influence_extents": p.influence_extents,
                "interior_arch": p.interior_arch,
                "room": p.room,
            }
        }));
    }
    jw.commit()?;

    let geo = json!({ "type": "FeatureCollection", "features": features });
    crate::atomic::write(dir.join("probes.geojson"), serde_json::to_vec(&geo)?)?;

    let mut glb_path_out: Option<String> = None;
    if write_glb && !kept.is_empty() {
        let gp = dir.join("probes.glb");
        crate::atomic::write(&gp, build_probes_glb(&kept))?;
        glb_path_out = Some(gp.to_string_lossy().replace('\\', "/"));
    }

    Ok(json!({
        "summary": summary,
        "exported": kept.len(),
        "glb": glb_path_out,
        "out": dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta7a::{Member, StructDef};

    #[test]
    fn decodes_synthetic_exterior_mapdata_probe_and_builds_glb() {
        let mut sys = vec![0u8; 0x200];
        let put32 = |s: &mut [u8], o: usize, v: u32| s[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |s: &mut [u8], o: usize, v: u64| s[o..o + 8].copy_from_slice(&v.to_le_bytes());
        let putf = |s: &mut [u8], o: usize, v: f32| put32(s, o, v.to_bits());

        // CMapData at 0x00, probes array ptr at +0x20 -> block 2 (index 2) @ 0x80, count 1
        put64(&mut sys, 0x20, 2u64);
        sys[0x28..0x2A].copy_from_slice(&1u16.to_le_bytes());

        // Probe at 0x80 (96 B)
        let pr = 0x80usize;
        putf(&mut sys, pr + 0x00, 1.0);
        putf(&mut sys, pr + 0x10, 100.0);
        putf(&mut sys, pr + 0x14, 200.0);
        putf(&mut sys, pr + 0x18, 10.0);
        putf(&mut sys, pr + 0x20, 120.0);
        putf(&mut sys, pr + 0x24, 240.0);
        putf(&mut sys, pr + 0x28, 30.0);
        putf(&mut sys, pr + 0x3C, 1.0); // identity quat w=1
        putf(&mut sys, pr + 0x40, 0.8);
        putf(&mut sys, pr + 0x44, 0.8);
        putf(&mut sys, pr + 0x48, 0.9);
        sys[pr + 0x50] = 42;
        put64(&mut sys, pr + 0x58, 0xdead_beef_cafe_babe);

        let mem = |hash, off| Member { hash, off, ty: 0, sub: 0, reference: 0, extra: 0 };
        let mut structs = HashMap::new();
        structs.insert(
            meta7a::MAPDATA,
            StructDef { hash: meta7a::MAPDATA, size: 0x60, members: vec![mem(MAPDATA_PROBES_FIELD, 0x20)] },
        );
        structs.insert(
            REFLECTION_PROBE,
            StructDef {
                hash: REFLECTION_PROBE,
                size: 0x60,
                members: vec![
                    mem(0x672d_4771, 0x00),
                    mem(0x9847_4238, 0x10),
                    mem(0xea55_969b, 0x20),
                    mem(0x77dd_4010, 0x30),
                    mem(0x0ed7_51b9, 0x40),
                    mem(0xb835_b0fa, 0x50),
                    mem(0x9a7b_6e6d, 0x58),
                ],
            },
        );
        let r = Resource { sys, gfx: vec![], gfx_base: 0 };
        let blocks = vec![(meta7a::MAPDATA, 0x60, 0x00), (REFLECTION_PROBE, 0x60, 0x80)];
        let meta = Meta { r: &r, structs, blocks, pso: false };

        let ext = exterior_probes(&meta);
        assert_eq!(ext.len(), 1);
        assert_eq!(ext[0].priority, 42);
        assert_eq!(ext[0].guid, 0xdead_beef_cafe_babe);

        let wp = probe_to_world("exterior", "levels.rpf@1000", &ext[0], None);
        assert_eq!(wp.center_world, [110.0, 220.0, 20.0]);
        assert_eq!(wp.half_extents, [10.0, 20.0, 10.0]);

        let glb = build_probes_glb(&[&wp]);
        assert_eq!(&glb[0..4], b"glTF");
    }
}
