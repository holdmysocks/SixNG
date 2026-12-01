//! World elevator / lift system decoder (`0xa41c7ed3` PSO in `levels.rpf`,
//! `sixng elevators`).
//!
//! Decodes GTA VI's complete world elevator definition PSO:
//!
//! ```text
//! ElevatorManager (0xa41c7ed3, 80 B):
//!   +0x00 Cars   (0x4ec0aeb0): array<*ElevatorCar (0x852d7582, 272 B)>
//!   +0x40 Shafts (0xe4b6e788): array<*ElevatorShaft (0xd0abe96f, 128 B)>
//!
//! ElevatorCar (0x852d7582, 272 B):
//!   +0x00 Name         (0xacec22be): u32 joaat
//!   +0x30 Speed        (0x7a78a56a): f32 (m/s)
//!   +0x34 Acceleration (0x1b2a89a7): f32 (m/s^2)
//!   +0x38 Decel        (0xe028bee5): f32
//!   +0x3C Param3C      (0x43ed6f54): f32
//!   +0x48 AudioBlock   (0xc270a54c): 0x2b67a66d (28 B: Up, Down, +5 audio hashes)
//!   +0x68 MaxRange     (0x5a593d52): f32
//!   +0x70 CabExtentsA  (0x615b5f93): vec3
//!   +0x80 CabExtentsB  (0xe5b756b2): vec3
//!   +0x90 CabExtentsC  (0xe0a33388): vec3
//!
//! ElevatorShaft (0xd0abe96f, 128 B):
//!   +0x00 Name         (0xacec22be): u32 joaat
//!   +0x04 CarName      (0xc65f0847): u32 joaat -> ElevatorCar.Name
//!   +0x08 LinkedHashes (0x7fb96813): array<u32>
//!   +0x18 TagHash      (0x0b9e2e1a): u32
//!   +0x20 LinkedGuids  (0x5507aea0): array<u64>
//!   +0x30 ShaftGuid    (0xabd56717): u64
//!   +0x38 ModeEnum     (0xa40d3a8e): u32 (LENM 0x71d100c9)
//!   +0x3C..+0x50       6x f32 timing/speed overrides
//!   +0x64 Flags        (0x4b621302): u32 bitset (LENM 0x86c13a9f, 12 bits)
//!   +0x68 Stops        (0xd1dd65aa): array<ElevatorStop (0x0a0c6b39, 112 B)>
//!
//! ElevatorStop (0x0a0c6b39, 112 B):
//!   +0x00 Position     (0x0c928991): vec3 (world Z-up metres)
//!   +0x10 Rotation     (0x38d2b66e): vec3 (Euler degrees/heading)
//!   +0x20 Short20      (0xdc65b5a5): u16
//!   +0x24 Name         (0xacec22be): u32 joaat
//!   +0x28 LabelHash    (0x53347e5c): u32 joaat
//!   +0x2C FloorIndex   (0x02915d54): i32
//!   +0x30 WaitTime     (0x5a593d52): f32
//!   +0x34 Flags        (0x4b621302): u32 bitset (LENM 0x073810d6, bit 1 = Disabled)
//!   +0x38 InteriorHash (0x5f4b0a9e): u32
//!   +0x40..+0x50       3x u64 entity/door GUIDs
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::gltf::{Material, NodeGroup, TriPrim};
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

pub const ELEVATOR_MANAGER_STRUCT: u32 = 0xa41c_7ed3;
pub const ELEVATOR_CAR_STRUCT: u32 = 0x852d_7582;
pub const ELEVATOR_SHAFT_STRUCT: u32 = 0xd0ab_e96f;
pub const ELEVATOR_STOP_STRUCT: u32 = 0x0a0c_6b39;

#[derive(Debug, Clone, Serialize)]
pub struct ElevatorCar {
    pub index: usize,
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub speed_mps: f32,
    pub acceleration: f32,
    pub decel: f32,
    pub param_3c: f32,
    pub audio_up_hash: String,
    pub audio_down_hash: String,
    pub max_range: f32,
    pub cab_extents_a: [f32; 3],
    pub cab_extents_b: [f32; 3],
    pub cab_extents_c: [f32; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct ElevatorStop {
    pub index: usize,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub name_hash: String,
    pub label_hash: String,
    pub floor_index: i32,
    pub wait_time: f32,
    pub flags: u32,
    pub disabled: bool,
    pub interior_hash: String,
    pub entity_guids: [String; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct ElevatorShaft {
    pub index: usize,
    pub name_hash: String,
    pub car_hash: String,
    pub tag_hash: String,
    pub shaft_guid: String,
    pub mode_enum: u32,
    pub flags: u32,
    pub timing_params: [f32; 6],
    pub min_z: f32,
    pub max_z: f32,
    pub travel_height_m: f32,
    pub xy_center: [f32; 2],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linked_hashes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linked_guids: Vec<String>,
    pub stops: Vec<ElevatorStop>,
}

impl ElevatorShaft {
    pub fn in_bbox(&self, bbox: [f32; 4]) -> bool {
        self.stops.iter().any(|s| {
            s.position[0] >= bbox[0]
                && s.position[0] <= bbox[2]
                && s.position[1] >= bbox[1]
                && s.position[1] <= bbox[3]
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ElevatorManagerFile {
    pub entry_id: String,
    pub cars: Vec<ElevatorCar>,
    pub shafts: Vec<ElevatorShaft>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<(i64, String)>>,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub bbox: Option<[f32; 4]>,
    pub min_stops: Option<usize>,
}

// ============================================================================
// PSO Parsing (`0xa41c7ed3`)
// ============================================================================

fn iter_array(meta: &Meta, arr_off: usize, inline_stride: usize) -> Vec<(u32, usize)> {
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

/// Parse an `ElevatorManager` (`0xa41c7ed3`) PSO buffer. Returns `None` if the
/// PSO does not contain `0xa41c7ed3`.
pub fn parse_elevator_manager_pso(entry_id: &str, data: &[u8]) -> Option<ElevatorManagerFile> {
    let pso = pso::parse(data)?;
    if !pso.structs.contains_key(&ELEVATOR_MANAGER_STRUCT) {
        return None;
    }
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(ELEVATOR_MANAGER_STRUCT).first()?;

    let mut cars = Vec::new();
    for (index, (_, o)) in iter_array(&meta, root_off, 272).into_iter().enumerate() {
        if o + 0xA0 > r.sys.len() {
            continue;
        }
        let name_h = r.u32(o);
        cars.push(ElevatorCar {
            index,
            name_hash: format!("{name_h:08x}"),
            name: crate::names::lookup(name_h, crate::names::Ctx::Field),
            speed_mps: r.f32(o + 0x30),
            acceleration: r.f32(o + 0x34),
            decel: r.f32(o + 0x38),
            param_3c: r.f32(o + 0x3C),
            audio_up_hash: format!("{:08x}", r.u32(o + 0x48)),
            audio_down_hash: format!("{:08x}", r.u32(o + 0x4C)),
            max_range: r.f32(o + 0x68),
            cab_extents_a: [r.f32(o + 0x70), r.f32(o + 0x74), r.f32(o + 0x78)],
            cab_extents_b: [r.f32(o + 0x80), r.f32(o + 0x84), r.f32(o + 0x88)],
            cab_extents_c: [r.f32(o + 0x90), r.f32(o + 0x94), r.f32(o + 0x98)],
        });
    }

    let mut shafts = Vec::new();
    for (index, (_, o)) in iter_array(&meta, root_off + 0x40, 128).into_iter().enumerate() {
        if o + 128 > r.sys.len() {
            continue;
        }
        let linked_hashes: Vec<String> = iter_array(&meta, o + 0x08, 4)
            .into_iter()
            .filter_map(|(_, ho)| (ho + 4 <= r.sys.len()).then(|| format!("{:08x}", r.u32(ho))))
            .collect();
        let linked_guids: Vec<String> = iter_array(&meta, o + 0x20, 8)
            .into_iter()
            .filter_map(|(_, go)| (go + 8 <= r.sys.len()).then(|| format!("{:016x}", r.u64(go))))
            .collect();

        let mut stops = Vec::new();
        for (si, (_, so)) in iter_array(&meta, o + 0x68, 112).into_iter().enumerate() {
            if so + 112 > r.sys.len() {
                continue;
            }
            let flags = r.u32(so + 0x34);
            stops.push(ElevatorStop {
                index: si,
                position: [r.f32(so), r.f32(so + 4), r.f32(so + 8)],
                rotation: [r.f32(so + 0x10), r.f32(so + 0x14), r.f32(so + 0x18)],
                name_hash: format!("{:08x}", r.u32(so + 0x24)),
                label_hash: format!("{:08x}", r.u32(so + 0x28)),
                floor_index: r.u32(so + 0x2C) as i32,
                wait_time: r.f32(so + 0x30),
                flags,
                disabled: (flags & (1 << 1)) != 0,
                interior_hash: format!("{:08x}", r.u32(so + 0x38)),
                entity_guids: [
                    format!("{:016x}", r.u64(so + 0x40)),
                    format!("{:016x}", r.u64(so + 0x48)),
                    format!("{:016x}", r.u64(so + 0x50)),
                ],
            });
        }

        let (min_z, max_z, xy_center) = if stops.is_empty() {
            (0.0, 0.0, [0.0, 0.0])
        } else {
            let lo = stops.iter().map(|s| s.position[2]).fold(f32::INFINITY, f32::min);
            let hi = stops.iter().map(|s| s.position[2]).fold(f32::NEG_INFINITY, f32::max);
            let n = stops.len() as f32;
            let cx = stops.iter().map(|s| s.position[0]).sum::<f32>() / n;
            let cy = stops.iter().map(|s| s.position[1]).sum::<f32>() / n;
            (lo, hi, [cx, cy])
        };

        let timing_params = [
            r.f32(o + 0x3C),
            r.f32(o + 0x40),
            r.f32(o + 0x44),
            r.f32(o + 0x48),
            r.f32(o + 0x4C),
            r.f32(o + 0x50),
        ];

        shafts.push(ElevatorShaft {
            index,
            name_hash: format!("{:08x}", r.u32(o)),
            car_hash: format!("{:08x}", r.u32(o + 0x04)),
            tag_hash: format!("{:08x}", r.u32(o + 0x18)),
            shaft_guid: format!("{:016x}", r.u64(o + 0x30)),
            mode_enum: r.u32(o + 0x38),
            flags: r.u32(o + 0x64),
            timing_params,
            min_z,
            max_z,
            travel_height_m: (max_z - min_z).max(0.0),
            xy_center,
            linked_hashes,
            linked_guids,
            stops,
        });
    }

    Some(ElevatorManagerFile {
        entry_id: entry_id.to_string(),
        cars,
        shafts,
        enums: format_enums(&pso.enums),
    })
}

/// Scan `Kind::Pso` entries in `archive` (typically `levels.rpf`) for
/// `ElevatorManager` (`0xa41c7ed3`) PSO files.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> Vec<ElevatorManagerFile> {
    let psos: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let mut files: Vec<ElevatorManagerFile> = psos
        .par_iter()
        .filter_map(|e| {
            let data = crate::scan::read_entry(&archive.path, e).ok()?;
            parse_elevator_manager_pso(&e.id, &data)
        })
        .collect();
    files.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    files
}

// ============================================================================
// Summaries, GeoJSON & GLB Export
// ============================================================================

fn filter_shafts<'a>(files: &'a [ElevatorManagerFile], filter: &Filter) -> Vec<&'a ElevatorShaft> {
    files
        .iter()
        .flat_map(|f| f.shafts.iter())
        .filter(|sh| {
            if let Some(bb) = filter.bbox {
                if !sh.in_bbox(bb) {
                    return false;
                }
            }
            if let Some(ms) = filter.min_stops {
                if sh.stops.len() < ms {
                    return false;
                }
            }
            true
        })
        .collect()
}

pub fn summarize(archive_id: &str, files: &[ElevatorManagerFile], filter: &Filter) -> Value {
    let shafts = filter_shafts(files, filter);
    let mut total_stops = 0usize;
    let mut disabled_stops = 0usize;
    let mut stops_hist: BTreeMap<usize, usize> = BTreeMap::new();
    let mut max_travel_m = 0.0f32;
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];

    for sh in &shafts {
        total_stops += sh.stops.len();
        *stops_hist.entry(sh.stops.len()).or_default() += 1;
        max_travel_m = max_travel_m.max(sh.travel_height_m);
        for st in &sh.stops {
            disabled_stops += usize::from(st.disabled);
            for k in 0..3 {
                if st.position[k].is_finite() {
                    bmin[k] = bmin[k].min(st.position[k]);
                    bmax[k] = bmax[k].max(st.position[k]);
                }
            }
        }
    }

    let cars: usize = files.iter().map(|f| f.cars.len()).sum();

    json!({
        "archive": archive_id,
        "files": files.iter().map(|f| json!({
            "entry_id": f.entry_id,
            "cars": f.cars.len(),
            "shafts": f.shafts.len(),
        })).collect::<Vec<_>>(),
        "car_configs": cars,
        "shafts": shafts.len(),
        "stops": total_stops,
        "disabled_stops": disabled_stops,
        "max_shaft_travel_m": (max_travel_m * 100.0).round() / 100.0,
        "stops_per_shaft": stops_hist,
        "world_bounds": if bmin[0].is_finite() { json!({"min": bmin, "max": bmax}) } else { Value::Null },
    })
}

fn build_geojson(shafts: &[&ElevatorShaft]) -> Value {
    let mut features = Vec::new();
    for sh in shafts {
        if !sh.stops.is_empty() {
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [sh.xy_center[0], sh.xy_center[1]]},
                "properties": {
                    "feature_kind": "elevator_shaft",
                    "shaft_index": sh.index,
                    "name_hash": sh.name_hash,
                    "car_hash": sh.car_hash,
                    "stops": sh.stops.len(),
                    "min_z": sh.min_z,
                    "max_z": sh.max_z,
                    "travel_height_m": (sh.travel_height_m * 100.0).round() / 100.0,
                }
            }));
        }
        for st in &sh.stops {
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [st.position[0], st.position[1]]},
                "properties": {
                    "feature_kind": "elevator_stop",
                    "shaft_index": sh.index,
                    "stop_index": st.index,
                    "floor_index": st.floor_index,
                    "z": st.position[2],
                    "disabled": st.disabled,
                    "label_hash": st.label_hash,
                    "interior_hash": st.interior_hash,
                }
            }));
        }
    }
    json!({"type": "FeatureCollection", "features": features})
}

fn push_box(
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    cx: f32,
    cy: f32,
    z0: f32,
    z1: f32,
    hx: f32,
    hy: f32,
) {
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        ([0.0, 0.0, 1.0], [[cx - hx, cy - hy, z1], [cx + hx, cy - hy, z1], [cx + hx, cy + hy, z1], [cx - hx, cy + hy, z1]]),
        ([0.0, 0.0, -1.0], [[cx - hx, cy + hy, z0], [cx + hx, cy + hy, z0], [cx + hx, cy - hy, z0], [cx - hx, cy - hy, z0]]),
        ([1.0, 0.0, 0.0], [[cx + hx, cy - hy, z0], [cx + hx, cy + hy, z0], [cx + hx, cy + hy, z1], [cx + hx, cy - hy, z1]]),
        ([-1.0, 0.0, 0.0], [[cx - hx, cy + hy, z0], [cx - hx, cy - hy, z0], [cx - hx, cy - hy, z1], [cx - hx, cy + hy, z1]]),
        ([0.0, 1.0, 0.0], [[cx + hx, cy + hy, z0], [cx - hx, cy + hy, z0], [cx - hx, cy + hy, z1], [cx + hx, cy + hy, z1]]),
        ([0.0, -1.0, 0.0], [[cx - hx, cy - hy, z0], [cx + hx, cy - hy, z0], [cx + hx, cy - hy, z1], [cx - hx, cy - hy, z1]]),
    ];
    for (n, verts) in faces {
        let base = positions.len() as u32;
        for v in verts {
            positions.push(v);
            normals.push(n);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

fn build_glb(shafts: &[&ElevatorShaft]) -> Vec<u8> {
    let mut sh_pos = Vec::new();
    let mut sh_nrm = Vec::new();
    let mut sh_idx = Vec::new();

    let mut st_pos = Vec::new();
    let mut st_nrm = Vec::new();
    let mut st_idx = Vec::new();

    for sh in shafts {
        if sh.stops.is_empty() {
            continue;
        }
        push_box(
            &mut sh_pos,
            &mut sh_nrm,
            &mut sh_idx,
            sh.xy_center[0],
            sh.xy_center[1],
            sh.min_z,
            (sh.max_z + 2.8).max(sh.min_z + 2.8),
            1.1,
            1.1,
        );
        for st in &sh.stops {
            push_box(
                &mut st_pos,
                &mut st_nrm,
                &mut st_idx,
                st.position[0],
                st.position[1],
                st.position[2],
                st.position[2] + 0.35,
                1.6,
                1.6,
            );
        }
    }

    let mut mats = Vec::new();
    let mut groups = Vec::new();
    for (name, rgba, positions, normals, indices) in [
        ("elevator_shafts", [0.16, 0.68, 0.92, 0.55], sh_pos, sh_nrm, sh_idx),
        ("elevator_stops", [0.98, 0.42, 0.16, 0.90], st_pos, st_nrm, st_idx),
    ] {
        if indices.is_empty() {
            continue;
        }
        let mi = mats.len();
        mats.push(Material {
            name: name.to_string(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor": rgba,
                    "metallicFactor": 0.1,
                    "roughnessFactor": 0.4
                },
                "alphaMode": "BLEND",
                "doubleSided": true
            }),
            extras: json!({"layer": name}),
        });
        groups.push(NodeGroup {
            name: name.to_string(),
            prims: vec![TriPrim {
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
                material: Some(mi),
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: Vec::new(),
            }],
        });
    }

    crate::gltf::mesh_glb(
        "elevators",
        &groups,
        &mats,
        &[],
        json!({"coordinates": "world space (RAGE Z-up converted to glTF Y-up)"}),
    )
}

fn write_json(path: &Path, v: &Value) -> Result<()> {
    crate::atomic::write(path, serde_json::to_vec_pretty(v)?)?;
    Ok(())
}

/// Export decoded elevator cars, shafts, and stops into `<out>/elevators/`.
pub fn export_dataset(
    archive_id: &str,
    files: &[ElevatorManagerFile],
    filter: &Filter,
    write_glb: bool,
    out_root: &Path,
) -> Result<Value> {
    let dir = out_root.join("elevators");
    fs::create_dir_all(&dir)?;

    let shafts = filter_shafts(files, filter);
    let cars: Vec<&ElevatorCar> = files.iter().flat_map(|f| f.cars.iter()).collect();
    let mut sum = summarize(archive_id, files, filter);

    write_json(&dir.join("summary.json"), &sum)?;
    write_json(&dir.join("elevators.json"), &json!({"cars": cars, "shafts": shafts}))?;
    write_json(&dir.join("elevators.geojson"), &build_geojson(&shafts))?;

    let mut glb_written = false;
    if write_glb && !shafts.is_empty() {
        crate::atomic::write(&dir.join("elevators.glb"), build_glb(&shafts))?;
        glb_written = true;
    }

    sum["out"] = json!(dir);
    sum["glb_written"] = json!(glb_written);
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevator_shaft_bbox_and_glb() {
        let sh = ElevatorShaft {
            index: 0,
            name_hash: "ee204db7".into(),
            car_hash: "d50ca898".into(),
            tag_hash: "00000000".into(),
            shaft_guid: "0000000000000001".into(),
            mode_enum: 0,
            flags: 0,
            timing_params: [3.0, 5.0, 0.0, 1.0, 0.0, 1.0],
            min_z: 3.3,
            max_z: 19.3,
            travel_height_m: 16.0,
            xy_center: [-1323.2, -1603.0],
            linked_hashes: vec![],
            linked_guids: vec![],
            stops: vec![
                ElevatorStop {
                    index: 0,
                    position: [-1323.2, -1603.0, 3.3],
                    rotation: [0.0, 0.0, 65.0],
                    name_hash: "bd16bca5".into(),
                    label_hash: "f9aff595".into(),
                    floor_index: 0,
                    wait_time: -1.0,
                    flags: 0,
                    disabled: false,
                    interior_hash: "e1e4dee3".into(),
                    entity_guids: ["0".into(), "0".into(), "0".into()],
                },
                ElevatorStop {
                    index: 1,
                    position: [-1323.2, -1603.0, 19.3],
                    rotation: [0.0, 0.0, 65.0],
                    name_hash: "bd16bca6".into(),
                    label_hash: "c7e51200".into(),
                    floor_index: 4,
                    wait_time: -1.0,
                    flags: 2,
                    disabled: true,
                    interior_hash: "e1e4dee3".into(),
                    entity_guids: ["0".into(), "0".into(), "0".into()],
                },
            ],
        };
        assert!(sh.in_bbox([-1400.0, -1700.0, -1300.0, -1500.0]));
        assert!(!sh.in_bbox([0.0, 0.0, 100.0, 100.0]));

        let glb = build_glb(&[&sh]);
        assert!(glb.len() > 20);
        assert_eq!(&glb[0..4], b"glTF");
    }
}
