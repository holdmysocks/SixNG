//! World visibility occlusion geometry (`CMapData.boxOccluders` `BoxOccluder`
//! `0x3a282e1d` and `CMapData.occludeModels` `OccludeModel` `0xa36c4ead`) in
//! `levels.rpf` `0x7a` meta resources.
//!
//! ```text
//! BoxOccluder (0x3a282e1d, 80 B) — embeds rage__spdOBB (0x1e5be266, 80 B):
//!   +0x00 aabb.min (vec4): local OBB min [min_x, min_y, min_z, 1.0]
//!   +0x10 aabb.max (vec4): local OBB max [max_x, max_y, max_z, 1.0]
//!   +0x20 axes     (mat3, 3 x 16 B columns: col0, col1, col2)
//!   World point: p_world = p_local.x * col0 + p_local.y * col1 + p_local.z * col2
//!
//! OccludeModel (0xa36c4ead, 64 B):
//!   +0x00 bmin            (vec3): world AABB min (RAGE Z-up, metres)
//!   +0x10 bmax            (vec3): world AABB max
//!   +0x20 dataSize        (u32):  total byte size of verts+indices buffer
//!   +0x28 verts           (u64):  pool ref -> raw byte buffer:
//!                                   [0 .. numVertsInBytes]:       packed [f32; 3] world vertices (12 B each)
//!                                   [numVertsInBytes .. dataSize]: packed [u8; 3] triangle indices (3 B each)
//!   +0x30 numVertsInBytes (u16):  num_verts * 12 (max 255 verts = 3060 B)
//!   +0x32 numTris         (u16):  triangle count (up to 426 shared-vertex tris in retail)
//!   +0x34 flags           (u32)
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::gltf::{self, Material, NodeGroup, TriPrim};
use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use crate::scan::Entry;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

pub const BOX_OCCLUDER: u32 = 0x3a28_2e1d;
pub const OCCLUDE_MODEL: u32 = 0xa36c_4ead;

#[derive(Debug, Clone, Serialize)]
pub struct BoxOccluder {
    pub entry_id: String,
    /// Local-space OBB min/max before basis transform.
    pub local_min: [f32; 3],
    pub local_max: [f32; 3],
    /// Orthonormal 3x3 basis columns `[col0, col1, col2]`.
    pub axes: [[f32; 3]; 3],
    /// World-space box centre (RAGE Z-up, metres).
    pub center: [f32; 3],
    /// Half-extents along `col0`, `col1`, `col2`.
    pub half_extents: [f32; 3],
    /// World-space AABB enclosing all 8 transformed corners.
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub volume_m3: f32,
}

impl BoxOccluder {
    /// Transform a local-space point into RAGE world space:
    /// `p_world = p.x * col0 + p.y * col1 + p.z * col2`.
    pub fn transform(&self, p: [f32; 3]) -> [f32; 3] {
        let [c0, c1, c2] = self.axes;
        [
            p[0] * c0[0] + p[1] * c1[0] + p[2] * c2[0],
            p[0] * c0[1] + p[1] * c1[1] + p[2] * c2[1],
            p[0] * c0[2] + p[1] * c1[2] + p[2] * c2[2],
        ]
    }

    /// All 8 corners in world space (bottom ring 0..4, top ring 4..8).
    pub fn world_corners(&self) -> [[f32; 3]; 8] {
        let [x0, y0, z0] = self.local_min;
        let [x1, y1, z1] = self.local_max;
        [
            self.transform([x0, y0, z0]),
            self.transform([x1, y0, z0]),
            self.transform([x1, y1, z0]),
            self.transform([x0, y1, z0]),
            self.transform([x0, y0, z1]),
            self.transform([x1, y0, z1]),
            self.transform([x1, y1, z1]),
            self.transform([x0, y1, z1]),
        ]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OccludeModel {
    pub entry_id: String,
    pub bmin: [f32; 3],
    pub bmax: [f32; 3],
    pub data_size: u32,
    pub num_verts: u16,
    pub num_tris: u16,
    pub flags: u32,
    #[serde(skip)]
    pub vertices: Vec<[f32; 3]>,
    #[serde(skip)]
    pub indices: Vec<[u8; 3]>,
    pub aabb_ok: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OccluderSummary {
    pub archive: String,
    pub metas_scanned: usize,
    pub files_with_boxes: usize,
    pub files_with_models: usize,
    pub box_occluders: usize,
    pub occlude_models: usize,
    pub total_box_triangles: usize,
    pub total_model_vertices: usize,
    pub total_model_triangles: usize,
    pub shared_vertex_models: usize,
    pub max_tris_per_model: u16,
    pub max_verts_per_model: u16,
    pub aabb_mismatches: usize,
    pub unresolved_model_buffers: usize,
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub model_flags_histogram: BTreeMap<u32, usize>,
}

#[derive(Debug, Clone, Default)]
pub struct OccluderDataset {
    pub boxes: Vec<BoxOccluder>,
    pub models: Vec<OccludeModel>,
    pub metas_scanned: usize,
    pub files_with_boxes: usize,
    pub files_with_models: usize,
    pub unresolved_model_buffers: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// World XY bounding box `[min_x, min_y, max_x, max_y]`.
    pub bbox: Option<[f32; 4]>,
    pub boxes_only: bool,
    pub models_only: bool,
}

/// Fast pre-filter: checks whether the `0x7a` resource's struct table mentions
/// `BOX_OCCLUDER` or `OCCLUDE_MODEL` before allocating full `Meta` maps.
fn resource_has_occluders(r: &Resource) -> bool {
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
        if h == BOX_OCCLUDER || h == OCCLUDE_MODEL {
            return true;
        }
    }
    false
}

/// Decode all `BoxOccluder` and `OccludeModel` records from one `0x7a` resource.
/// Returns `(boxes, models, unresolved_model_buffers)`.
pub fn parse_resource(entry_id: &str, r: &Resource) -> (Vec<BoxOccluder>, Vec<OccludeModel>, usize) {
    if !resource_has_occluders(r) {
        return (vec![], vec![], 0);
    }
    let Some(m) = Meta::parse(r) else { return (vec![], vec![], 0) };

    let box_offs = m.objects(BOX_OCCLUDER);
    let mut boxes = Vec::with_capacity(box_offs.len());
    for o in box_offs {
        if o + 80 > r.sys.len() {
            continue;
        }
        let local_min = [r.f32(o), r.f32(o + 4), r.f32(o + 8)];
        let local_max = [r.f32(o + 16), r.f32(o + 20), r.f32(o + 24)];
        let axes = [
            [r.f32(o + 32), r.f32(o + 36), r.f32(o + 40)],
            [r.f32(o + 48), r.f32(o + 52), r.f32(o + 56)],
            [r.f32(o + 64), r.f32(o + 68), r.f32(o + 72)],
        ];
        let local_center = [
            (local_min[0] + local_max[0]) * 0.5,
            (local_min[1] + local_max[1]) * 0.5,
            (local_min[2] + local_max[2]) * 0.5,
        ];
        let half_extents = [
            (local_max[0] - local_min[0]).abs() * 0.5,
            (local_max[1] - local_min[1]).abs() * 0.5,
            (local_max[2] - local_min[2]).abs() * 0.5,
        ];
        let mut bx = BoxOccluder {
            entry_id: entry_id.to_string(),
            local_min,
            local_max,
            axes,
            center: [0.0; 3],
            half_extents,
            world_min: [f32::INFINITY; 3],
            world_max: [f32::NEG_INFINITY; 3],
            volume_m3: 8.0 * half_extents[0] * half_extents[1] * half_extents[2],
        };
        bx.center = bx.transform(local_center);
        for c in bx.world_corners() {
            for k in 0..3 {
                if c[k].is_finite() {
                    bx.world_min[k] = bx.world_min[k].min(c[k]);
                    bx.world_max[k] = bx.world_max[k].max(c[k]);
                }
            }
        }
        boxes.push(bx);
    }

    let model_offs = m.objects(OCCLUDE_MODEL);
    let mut models = Vec::with_capacity(model_offs.len());
    let mut unresolved = 0usize;
    for o in model_offs {
        if o + 64 > r.sys.len() {
            continue;
        }
        let bmin = [r.f32(o), r.f32(o + 4), r.f32(o + 8)];
        let bmax = [r.f32(o + 16), r.f32(o + 20), r.f32(o + 24)];
        let data_size = r.u32(o + 32);
        let vptr = r.u64(o + 40);
        let num_verts_bytes = r.u16(o + 48) as usize;
        let num_tris = r.u16(o + 50);
        let flags = r.u32(o + 52);

        let Some((_, base)) = m.ptr(vptr) else {
            unresolved += 1;
            continue;
        };
        let dsz = data_size as usize;
        if base + dsz > r.sys.len() || num_verts_bytes > dsz || num_verts_bytes % 12 != 0 {
            unresolved += 1;
            continue;
        }

        let num_verts = (num_verts_bytes / 12) as u16;
        let mut vertices = Vec::with_capacity(num_verts as usize);
        let mut aabb_ok = true;
        for i in 0..num_verts as usize {
            let vo = base + i * 12;
            let p = [r.f32(vo), r.f32(vo + 4), r.f32(vo + 8)];
            for k in 0..3 {
                if !p[k].is_finite() || p[k] < bmin[k] - 0.1 || p[k] > bmax[k] + 0.1 {
                    aabb_ok = false;
                }
            }
            vertices.push(p);
        }

        let idx_off = base + num_verts_bytes;
        let idx_avail = dsz.saturating_sub(num_verts_bytes);
        let tri_count = (num_tris as usize).min(idx_avail / 3);
        let mut indices = Vec::with_capacity(tri_count);
        for t in 0..tri_count {
            let io = idx_off + t * 3;
            let tri = [r.sys[io], r.sys[io + 1], r.sys[io + 2]];
            if (tri[0] as u16) < num_verts && (tri[1] as u16) < num_verts && (tri[2] as u16) < num_verts {
                indices.push(tri);
            }
        }

        models.push(OccludeModel {
            entry_id: entry_id.to_string(),
            bmin,
            bmax,
            data_size,
            num_verts,
            num_tris: indices.len() as u16,
            flags,
            vertices,
            indices,
            aabb_ok,
        });
    }

    (boxes, models, unresolved)
}

/// Scan every `0x7a` meta resource in an archive (e.g. `levels.rpf`) and
/// collect all `BoxOccluder` and `OccludeModel` geometry.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> OccluderDataset {
    let metas: Vec<&Entry> = entries
        .iter()
        .copied()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .collect();
    let metas_scanned = metas.len();

    let per_file: Vec<(Vec<BoxOccluder>, Vec<OccludeModel>, usize)> = metas
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&archive.path, e).ok()?;
            let res = parse_resource(&e.id, &r);
            (!res.0.is_empty() || !res.1.is_empty() || res.2 > 0).then_some(res)
        })
        .collect();

    let mut ds = OccluderDataset { metas_scanned, ..Default::default() };
    for (bxs, mds, unres) in per_file {
        if !bxs.is_empty() {
            ds.files_with_boxes += 1;
            ds.boxes.extend(bxs);
        }
        if !mds.is_empty() {
            ds.files_with_models += 1;
            ds.models.extend(mds);
        }
        ds.unresolved_model_buffers += unres;
    }
    ds.boxes.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds.models.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    ds
}

fn aabb_overlaps_xy(min: [f32; 3], max: [f32; 3], bb: [f32; 4]) -> bool {
    max[0] >= bb[0] && min[0] <= bb[2] && max[1] >= bb[1] && min[1] <= bb[3]
}

fn filter_box(b: &BoxOccluder, filter: &Filter) -> bool {
    if filter.models_only {
        return false;
    }
    if let Some(bb) = filter.bbox {
        if !aabb_overlaps_xy(b.world_min, b.world_max, bb) {
            return false;
        }
    }
    true
}

fn filter_model(m: &OccludeModel, filter: &Filter) -> bool {
    if filter.boxes_only {
        return false;
    }
    if let Some(bb) = filter.bbox {
        if !aabb_overlaps_xy(m.bmin, m.bmax, bb) {
            return false;
        }
    }
    true
}

pub fn summarize(archive_id: &str, ds: &OccluderDataset, filter: &Filter) -> OccluderSummary {
    let mut box_occluders = 0usize;
    let mut occlude_models = 0usize;
    let mut total_model_vertices = 0usize;
    let mut total_model_triangles = 0usize;
    let mut shared_vertex_models = 0usize;
    let mut max_tris_per_model = 0u16;
    let mut max_verts_per_model = 0u16;
    let mut aabb_mismatches = 0usize;
    let mut world_min = [f32::INFINITY; 3];
    let mut world_max = [f32::NEG_INFINITY; 3];
    let mut model_flags_histogram: BTreeMap<u32, usize> = BTreeMap::new();
    let mut box_files = std::collections::HashSet::new();
    let mut model_files = std::collections::HashSet::new();

    for b in &ds.boxes {
        if !filter_box(b, filter) {
            continue;
        }
        box_occluders += 1;
        box_files.insert(b.entry_id.as_str());
        for k in 0..3 {
            world_min[k] = world_min[k].min(b.world_min[k]);
            world_max[k] = world_max[k].max(b.world_max[k]);
        }
    }
    for m in &ds.models {
        if !filter_model(m, filter) {
            continue;
        }
        occlude_models += 1;
        model_files.insert(m.entry_id.as_str());
        total_model_vertices += m.num_verts as usize;
        total_model_triangles += m.num_tris as usize;
        if (m.num_verts as usize) < (m.num_tris as usize) * 3 {
            shared_vertex_models += 1;
        }
        max_tris_per_model = max_tris_per_model.max(m.num_tris);
        max_verts_per_model = max_verts_per_model.max(m.num_verts);
        if !m.aabb_ok {
            aabb_mismatches += 1;
        }
        *model_flags_histogram.entry(m.flags).or_default() += 1;
        for k in 0..3 {
            world_min[k] = world_min[k].min(m.bmin[k]);
            world_max[k] = world_max[k].max(m.bmax[k]);
        }
    }

    if !world_min[0].is_finite() {
        world_min = [0.0; 3];
        world_max = [0.0; 3];
    }

    OccluderSummary {
        archive: archive_id.to_string(),
        metas_scanned: ds.metas_scanned,
        files_with_boxes: box_files.len(),
        files_with_models: model_files.len(),
        box_occluders,
        occlude_models,
        total_box_triangles: box_occluders * 12,
        total_model_vertices,
        total_model_triangles,
        shared_vertex_models,
        max_tris_per_model,
        max_verts_per_model,
        aabb_mismatches,
        unresolved_model_buffers: ds.unresolved_model_buffers,
        world_min,
        world_max,
        model_flags_histogram,
    }
}

/// Build a 3D glTF 2.0 binary (`GLB`) containing all matching `BoxOccluder`
/// boxes (12 tris each) and `OccludeModel` meshes in separate nodes/materials.
pub fn build_glb(ds: &OccluderDataset, filter: &Filter) -> Vec<u8> {
    const BOX_TRIS: [[u32; 3]; 12] = [
        [0, 2, 1], [0, 3, 2], // bottom (-Z)
        [4, 5, 6], [4, 6, 7], // top (+Z)
        [0, 1, 5], [0, 5, 4], // -Y
        [2, 3, 7], [2, 7, 6], // +Y
        [0, 4, 7], [0, 7, 3], // -X
        [1, 2, 6], [1, 6, 5], // +X
    ];

    let mut groups = Vec::new();
    let mut materials = Vec::new();

    let mut box_pos = Vec::new();
    let mut box_idx = Vec::new();
    for b in &ds.boxes {
        if !filter_box(b, filter) {
            continue;
        }
        let base = box_pos.len() as u32;
        box_pos.extend_from_slice(&b.world_corners());
        for t in BOX_TRIS {
            box_idx.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
        }
    }
    if !box_idx.is_empty() {
        let mat_id = materials.len();
        materials.push(Material {
            name: "BoxOccluder".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.15, 0.55, 0.95, 0.55],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.8
                },
                "alphaMode": "BLEND",
                "doubleSided": true
            }),
            extras: serde_json::json!({}),
        });
        groups.push(NodeGroup {
            name: "BoxOccluders".into(),
            prims: vec![TriPrim {
                name: "BoxOccluders".into(),
                positions: box_pos,
                normals: None,
                tangents: None,
                uvs: vec![],
                colors: None,
                colors1: None,
                regions: None,
                tint: None,
                indices: box_idx,
                material: Some(mat_id),
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: vec![],
            }],
        });
    }

    let mut mod_pos = Vec::new();
    let mut mod_idx = Vec::new();
    for m in &ds.models {
        if !filter_model(m, filter) {
            continue;
        }
        let base = mod_pos.len() as u32;
        mod_pos.extend_from_slice(&m.vertices);
        for &[i0, i1, i2] in &m.indices {
            mod_idx.extend_from_slice(&[base + i0 as u32, base + i1 as u32, base + i2 as u32]);
        }
    }
    if !mod_idx.is_empty() {
        let mat_id = materials.len();
        materials.push(Material {
            name: "OccludeModel".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.95, 0.45, 0.15, 0.55],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.8
                },
                "alphaMode": "BLEND",
                "doubleSided": true
            }),
            extras: serde_json::json!({}),
        });
        groups.push(NodeGroup {
            name: "OccludeModels".into(),
            prims: vec![TriPrim {
                name: "OccludeModels".into(),
                positions: mod_pos,
                normals: None,
                tangents: None,
                uvs: vec![],
                colors: None,
                colors1: None,
                regions: None,
                tint: None,
                indices: mod_idx,
                material: Some(mat_id),
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: vec![],
            }],
        });
    }

    gltf::mesh_glb("world_occluders", &groups, &materials, &[], serde_json::json!({}))
}

/// Export `<out>/occluders/{summary.json,boxes.jsonl,models.jsonl,occluders.geojson}`
/// and optionally `occluders.glb`.
pub fn export_dataset(
    archive_id: &str,
    ds: &OccluderDataset,
    filter: &Filter,
    write_glb: bool,
    out: &Path,
) -> anyhow::Result<serde_json::Value> {
    use std::io::Write;
    let dir = out.join("occluders");
    std::fs::create_dir_all(&dir)?;

    let summary = summarize(archive_id, ds, filter);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;

    let mut boxes_buf = Vec::new();
    let mut models_buf = Vec::new();
    let mut gj_buf = Vec::new();
    gj_buf.extend_from_slice(b"{\"type\":\"FeatureCollection\",\"features\":[\n");
    let mut first = true;
    let mut gj_count = 0usize;

    for b in &ds.boxes {
        if !filter_box(b, filter) {
            continue;
        }
        serde_json::to_writer(&mut boxes_buf, b)?;
        boxes_buf.push(b'\n');

        let corners = b.world_corners();
        if !first {
            gj_buf.extend_from_slice(b",\n");
        }
        first = false;
        let feat = serde_json::json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[
                    [corners[0][0], corners[0][1]],
                    [corners[1][0], corners[1][1]],
                    [corners[2][0], corners[2][1]],
                    [corners[3][0], corners[3][1]],
                    [corners[0][0], corners[0][1]],
                ]]
            },
            "properties": {
                "kind": "box_occluder",
                "entry_id": b.entry_id,
                "z_min": b.world_min[2],
                "z_max": b.world_max[2],
                "volume_m3": b.volume_m3,
            }
        });
        serde_json::to_writer(&mut gj_buf, &feat)?;
        gj_count += 1;
    }

    for m in &ds.models {
        if !filter_model(m, filter) {
            continue;
        }
        serde_json::to_writer(&mut models_buf, m)?;
        models_buf.push(b'\n');

        if !first {
            gj_buf.extend_from_slice(b",\n");
        }
        first = false;
        let feat = serde_json::json!({
            "type": "Feature",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[
                    [m.bmin[0], m.bmin[1]],
                    [m.bmax[0], m.bmin[1]],
                    [m.bmax[0], m.bmax[1]],
                    [m.bmin[0], m.bmax[1]],
                    [m.bmin[0], m.bmin[1]],
                ]]
            },
            "properties": {
                "kind": "occlude_model",
                "entry_id": m.entry_id,
                "z_min": m.bmin[2],
                "z_max": m.bmax[2],
                "num_verts": m.num_verts,
                "num_tris": m.num_tris,
                "flags": m.flags,
            }
        });
        serde_json::to_writer(&mut gj_buf, &feat)?;
        gj_count += 1;
    }
    let _ = write!(&mut gj_buf, "\n]}}\n");

    crate::atomic::write(dir.join("boxes.jsonl"), &boxes_buf)?;
    crate::atomic::write(dir.join("models.jsonl"), &models_buf)?;
    crate::atomic::write(dir.join("occluders.geojson"), &gj_buf)?;

    let mut glb_bytes = 0usize;
    if write_glb {
        let glb = build_glb(ds, filter);
        glb_bytes = glb.len();
        crate::atomic::write(dir.join("occluders.glb"), &glb)?;
    }

    Ok(serde_json::json!({
        "summary": summary,
        "written_geojson_features": gj_count,
        "written_glb_bytes": glb_bytes,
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
    fn parses_synthetic_box_occluder_obb_and_occlude_model_mesh() {
        // Minimal 0x7a resource with 2 structs (BOX_OCCLUDER, OCCLUDE_MODEL) and 3 blocks:
        // blk 1: BoxOccluder (80 B) rotated 90 deg around Z: col0=(0,1,0), col1=(-1,0,0), col2=(0,0,1)
        // blk 2: OccludeModel (64 B) referencing blk 3 (2 tris, 4 shared verts)
        // blk 3: 4 * 12 B verts + 2 * 3 B indices = 54 B
        let mut sys = vec![0u8; 0x400];
        sys[0x10..0x15].copy_from_slice(b"0DRPz");
        let sys_ptr = |off: usize| 0x5000_0000u64 | off as u64;
        put64(&mut sys, 0x28, sys_ptr(0x60)); // struct table
        put64(&mut sys, 0x38, sys_ptr(0xC0)); // instance block table
        put16(&mut sys, 0x48, 2); // 2 structs
        put16(&mut sys, 0x4C, 3); // 3 blocks

        // Struct table at 0x60
        put32(&mut sys, 0x60, BOX_OCCLUDER);
        put64(&mut sys, 0x70, sys_ptr(0xB0));
        put32(&mut sys, 0x78, 80);
        put16(&mut sys, 0x7E, 0);

        put32(&mut sys, 0x80, OCCLUDE_MODEL);
        put64(&mut sys, 0x90, sys_ptr(0xB0));
        put32(&mut sys, 0x98, 64);
        put16(&mut sys, 0x9E, 0);

        // Instance blocks at 0xC0
        // blk 1: BoxOccluder @ 0x100
        put32(&mut sys, 0xC0, BOX_OCCLUDER);
        put32(&mut sys, 0xC4, 80);
        put64(&mut sys, 0xC8, sys_ptr(0x100));
        // blk 2: OccludeModel @ 0x160
        put32(&mut sys, 0xD0, OCCLUDE_MODEL);
        put32(&mut sys, 0xD4, 64);
        put64(&mut sys, 0xD8, sys_ptr(0x160));
        // blk 3: raw verts+idx @ 0x1C0 (54 B)
        put32(&mut sys, 0xE0, 0x11);
        put32(&mut sys, 0xE4, 54);
        put64(&mut sys, 0xE8, sys_ptr(0x1C0));

        // BoxOccluder at 0x100: local min=(10, 20, 0), max=(14, 26, 5), R = 90deg Z
        // Transformed center: local=(12, 23, 2.5) -> world=(-23, 12, 2.5)
        putf(&mut sys, 0x100, 10.0); putf(&mut sys, 0x104, 20.0); putf(&mut sys, 0x108, 0.0); putf(&mut sys, 0x10C, 1.0);
        putf(&mut sys, 0x110, 14.0); putf(&mut sys, 0x114, 26.0); putf(&mut sys, 0x118, 5.0); putf(&mut sys, 0x11C, 1.0);
        putf(&mut sys, 0x120, 0.0);  putf(&mut sys, 0x124, 1.0);  putf(&mut sys, 0x128, 0.0); // col0
        putf(&mut sys, 0x130, -1.0); putf(&mut sys, 0x134, 0.0);  putf(&mut sys, 0x138, 0.0); // col1
        putf(&mut sys, 0x140, 0.0);  putf(&mut sys, 0x144, 0.0);  putf(&mut sys, 0x148, 1.0); // col2

        // OccludeModel at 0x160: quad in XY plane [0..10, 0..10, z=2]
        putf(&mut sys, 0x160, 0.0);  putf(&mut sys, 0x164, 0.0);  putf(&mut sys, 0x168, 2.0);
        putf(&mut sys, 0x170, 10.0); putf(&mut sys, 0x174, 10.0); putf(&mut sys, 0x178, 2.0);
        put32(&mut sys, 0x180, 54); // dataSize
        put64(&mut sys, 0x188, 3);  // pool ref: blk 3, off 0
        put16(&mut sys, 0x190, 48); // 4 verts * 12 B
        put16(&mut sys, 0x192, 2);  // 2 tris
        put32(&mut sys, 0x194, 0);  // flags

        // Verts + indices at 0x1C0
        let verts = [[0.0f32, 0.0, 2.0], [10.0, 0.0, 2.0], [10.0, 10.0, 2.0], [0.0, 10.0, 2.0]];
        for (i, v) in verts.iter().enumerate() {
            for k in 0..3 {
                putf(&mut sys, 0x1C0 + i * 12 + k * 4, v[k]);
            }
        }
        sys[0x1C0 + 48..0x1C0 + 54].copy_from_slice(&[0, 1, 2, 0, 2, 3]);

        let r = Resource { sys, gfx: vec![], gfx_base: 0 };
        let (boxes, models, unres) = parse_resource("test_occ", &r);
        assert_eq!(unres, 0);
        assert_eq!(boxes.len(), 1);
        assert_eq!(models.len(), 1);

        let b = &boxes[0];
        assert!((b.center[0] - (-23.0)).abs() < 1e-4);
        assert!((b.center[1] - 12.0).abs() < 1e-4);
        assert!((b.center[2] - 2.5).abs() < 1e-4);
        assert!((b.volume_m3 - 120.0).abs() < 1e-3);
        assert_eq!(b.world_min, [-26.0, 10.0, 0.0]);
        assert_eq!(b.world_max, [-20.0, 14.0, 5.0]);

        let m = &models[0];
        assert!(m.aabb_ok);
        assert_eq!(m.num_verts, 4);
        assert_eq!(m.num_tris, 2);
        assert_eq!(m.indices, vec![[0, 1, 2], [0, 2, 3]]);

        let ds = OccluderDataset { boxes, models, metas_scanned: 1, files_with_boxes: 1, files_with_models: 1, unresolved_model_buffers: 0 };
        let sum = summarize("levels.rpf", &ds, &Filter::default());
        assert_eq!(sum.total_box_triangles, 12);
        assert_eq!(sum.total_model_triangles, 2);
        assert_eq!(sum.shared_vertex_models, 1);
        assert_eq!(sum.aabb_mismatches, 0);

        let glb = build_glb(&ds, &Filter::default());
        assert!(glb.starts_with(b"glTF"));
        assert!(glb.len() > 200);
    }
}
