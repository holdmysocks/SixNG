//! Wavefront OBJ + MTL writer.
//!
//! Converts the same [`NodeGroup`] / [`Material`] scene graph used by
//! [`crate::gltf`] into standard Wavefront `.obj` geometry and `.mtl` material
//! libraries so exported models open directly in legacy engines and tools that
//! do not support glTF/GLB.
//!
//! Conventions:
//! - RAGE Z-up right-handed coordinates are converted to Y-up `(x, z, -y)` for
//!   positions (`v`) and normals (`vn`), matching `gltf.rs`.
//! - UV0 is written as `(u, 1.0 - v)` because Wavefront OBJ uses a bottom-left
//!   texture origin whereas RAGE/glTF UVs use a top-left origin.
//! - OBJ has no skeleton, skin weights, morph targets, or animation tracks;
//!   those remain in `.glb`.
use crate::gltf::{Material, NodeGroup};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Rendered Wavefront `.obj` and `.mtl` text.
pub struct ObjOutput {
    pub obj: String,
    pub mtl: String,
}

#[inline]
fn clean(x: f32) -> f32 {
    if !x.is_finite() || x == 0.0 {
        0.0
    } else {
        x
    }
}

#[inline]
fn yup(v: [f32; 3]) -> [f32; 3] {
    [clean(v[0]), clean(v[2]), clean(-v[1])]
}

/// Quantize a Y-up position to 0.01 mm (10 um) so coincident UV-seam, meshlet,
/// and sub-mesh boundary vertices weld into continuous topology without
/// collapsing tight anatomical geometry (matching `drawable.rs`).
#[inline]
fn pos_key(v: [f32; 3]) -> [i64; 3] {
    [
        (v[0] as f64 * 1e5).round() as i64,
        (v[1] as f64 * 1e5).round() as i64,
        (v[2] as f64 * 1e5).round() as i64,
    ]
}

/// Quantize UV coordinates to printed 6-decimal OBJ precision (`1e-6`).
#[inline]
fn uv_key(u: f32, v: f32) -> [i64; 2] {
    [(u as f64 * 1e6).round() as i64, (v as f64 * 1e6).round() as i64]
}

/// Quantize Y-up normal components to printed 6-decimal OBJ precision (`1e-6`).
#[inline]
fn nrm_key(n: [f32; 3]) -> [i64; 3] {
    [
        (n[0] as f64 * 1e6).round() as i64,
        (n[1] as f64 * 1e6).round() as i64,
        (n[2] as f64 * 1e6).round() as i64,
    ]
}

/// Sanitize an object, group, or material identifier for Wavefront OBJ/MTL
/// (single whitespace-free ASCII token).
fn sanitize_token(raw: &str, fallback: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

fn normalize_uri(uri: &str) -> String {
    uri.replace('\\', "/")
}

fn unique_material_names(materials: &[Material]) -> Vec<String> {
    let mut used = HashSet::with_capacity(materials.len());
    let mut out = Vec::with_capacity(materials.len());
    for (i, m) in materials.iter().enumerate() {
        let base = sanitize_token(&m.name, &format!("mat_{i}"));
        let name = if used.insert(base.clone()) {
            base
        } else {
            let mut k = 2usize;
            loop {
                let cand = format!("{base}_{k}");
                if used.insert(cand.clone()) {
                    break cand;
                }
                k += 1;
            }
        };
        out.push(name);
    }
    out
}

/// Serialize `groups` and `materials` to Wavefront `.obj` and `.mtl` strings.
///
/// `mtl_filename` is written in the `mtllib` header line (e.g. `"model.mtl"`).
pub fn mesh_obj_mtl(name: &str, mtl_filename: &str, groups: &[NodeGroup], materials: &[Material]) -> ObjOutput {
    let mat_names = unique_material_names(materials);

    // Build MTL
    let mut mtl = String::with_capacity(materials.len() * 192 + 128);
    let _ = writeln!(mtl, "# SixNG Wavefront MTL for {name}");
    let _ = writeln!(mtl, "# Normal maps (map_Bump) are DirectX style (+Y down).");
    for (m, safe_name) in materials.iter().zip(mat_names.iter()) {
        let _ = writeln!(mtl);
        let _ = writeln!(mtl, "newmtl {safe_name}");
        let pbr = &m.gltf["pbrMetallicRoughness"];
        let base = pbr["baseColorFactor"]
            .as_array()
            .filter(|a| a.len() >= 3)
            .map(|a| {
                [
                    a[0].as_f64().unwrap_or(1.0) as f32,
                    a[1].as_f64().unwrap_or(1.0) as f32,
                    a[2].as_f64().unwrap_or(1.0) as f32,
                    a.get(3).and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
                ]
            })
            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let roughness = pbr["roughnessFactor"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
        let metallic = pbr["metallicFactor"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        let ns = ((1.0 - roughness).powi(2) * 1000.0).clamp(1.0, 1000.0);
        let alpha = clean(base[3]).clamp(0.0, 1.0);

        let _ = writeln!(mtl, "Ka 0.0000 0.0000 0.0000");
        let _ = writeln!(mtl, "Kd {:.4} {:.4} {:.4}", clean(base[0]), clean(base[1]), clean(base[2]));
        let _ = writeln!(mtl, "Ks 0.2000 0.2000 0.2000");
        let _ = writeln!(mtl, "Ns {:.2}", ns);
        let _ = writeln!(mtl, "Pr {:.4}", roughness);
        let _ = writeln!(mtl, "Pm {:.4}", metallic);
        let ext = &m.gltf["extensions"];
        if let Some(ior) = ext["KHR_materials_ior"]["ior"].as_f64() {
            let _ = writeln!(mtl, "Ni {:.4}", clean(ior as f32).clamp(1.0, 4.0));
        }
        if let Some(cc) = ext["KHR_materials_clearcoat"]["clearcoatFactor"].as_f64() {
            let cc = clean(cc as f32).clamp(0.0, 1.0);
            if cc > 0.0 {
                let _ = writeln!(mtl, "Pc {:.4}", cc);
                if let Some(ccr) = ext["KHR_materials_clearcoat"]["clearcoatRoughnessFactor"].as_f64() {
                    let _ = writeln!(mtl, "Pcr {:.4}", clean(ccr as f32).clamp(0.0, 1.0));
                }
            }
        }
        if let Some(sc) = ext["KHR_materials_sheen"]["sheenColorFactor"]
            .as_array()
            .filter(|a| a.len() >= 3)
        {
            let ps = sc[0]
                .as_f64()
                .unwrap_or(0.0)
                .max(sc[1].as_f64().unwrap_or(0.0))
                .max(sc[2].as_f64().unwrap_or(0.0));
            if ps > 0.0 {
                let _ = writeln!(mtl, "Ps {:.4}", clean(ps as f32).clamp(0.0, 1.0));
            }
        }
        let _ = writeln!(mtl, "d {:.4}", alpha);
        let _ = writeln!(mtl, "illum 2");

        if let Some(ef) = m.gltf["emissiveFactor"].as_array().filter(|a| a.len() >= 3) {
            let er = ef[0].as_f64().unwrap_or(0.0) as f32;
            let eg = ef[1].as_f64().unwrap_or(0.0) as f32;
            let eb = ef[2].as_f64().unwrap_or(0.0) as f32;
            if er > 0.0 || eg > 0.0 || eb > 0.0 {
                let _ = writeln!(mtl, "Ke {:.4} {:.4} {:.4}", clean(er), clean(eg), clean(eb));
            }
        }
        if let Some(uri) = &m.base_color_uri {
            let norm = normalize_uri(uri);
            let _ = writeln!(mtl, "map_Kd {norm}");
            if matches!(m.gltf["alphaMode"].as_str(), Some("MASK" | "BLEND")) {
                let _ = writeln!(mtl, "map_d {norm}");
            }
        }
        if let Some(uri) = pbr["metallicRoughnessTexture"]["uri"].as_str() {
            let norm = normalize_uri(uri);
            let _ = writeln!(mtl, "map_Pr {norm}");
            let _ = writeln!(mtl, "map_Pm {norm}");
        }
        if let Some(uri) = &m.normal_uri {
            let _ = writeln!(mtl, "map_Bump {}", normalize_uri(uri));
        }
        if let Some(uri) = m.gltf["emissiveTexture"]["uri"].as_str() {
            let _ = writeln!(mtl, "map_Ke {}", normalize_uri(uri));
        } else if m.gltf["emissiveTexture"] == "base" {
            if let Some(uri) = &m.base_color_uri {
                let _ = writeln!(mtl, "map_Ke {}", normalize_uri(uri));
            }
        }
    }

    // Build OBJ
    let total_verts: usize = groups.iter().flat_map(|g| &g.prims).map(|p| p.positions.len()).sum();
    let total_tris: usize = groups.iter().flat_map(|g| &g.prims).map(|p| p.indices.len() / 3).sum();
    let mut obj = String::with_capacity(total_verts * 64 + total_tris * 32 + 256);
    let _ = writeln!(obj, "# SixNG Wavefront OBJ for {name}");
    let _ = writeln!(obj, "# Units: metres, Y-up (glTF convention: x, z, -y from RAGE Z-up); UVs flipped to bottom-left origin.");
    if !mtl_filename.is_empty() {
        let _ = writeln!(obj, "mtllib {mtl_filename}");
    }

    let mut v_off = 0usize;
    let mut vt_off = 0usize;
    let mut vn_off = 0usize;

    for (gi, group) in groups.iter().enumerate() {
        let non_empty: Vec<_> = group.prims.iter().filter(|p| !p.positions.is_empty() && p.indices.len() >= 3).collect();
        if non_empty.is_empty() {
            continue;
        }
        let gname = sanitize_token(&group.name, &format!("object_{gi}"));
        let _ = writeln!(obj);
        let _ = writeln!(obj, "o {gname}");

        // Deduplicate `v`, `vt`, and `vn` independently per Wavefront object (`o`)
        // so UV-seam, meshlet, and multi-material boundary vertices share a single
        // welded `v` index while preserving exact per-face-corner `vt` and `vn`.
        let cap_v: usize = non_empty.iter().map(|p| p.positions.len()).sum();
        let mut v_map: HashMap<[i64; 3], usize> = HashMap::with_capacity(cap_v);
        let mut v_list: Vec<[f32; 3]> = Vec::with_capacity(cap_v);
        let mut vt_map: HashMap<[i64; 2], usize> = HashMap::with_capacity(cap_v);
        let mut vt_list: Vec<[f32; 2]> = Vec::with_capacity(cap_v);
        let mut vn_map: HashMap<[i64; 3], usize> = HashMap::with_capacity(cap_v);
        let mut vn_list: Vec<[f32; 3]> = Vec::with_capacity(cap_v);

        struct PrimRemap {
            v: Vec<usize>,
            vt: Option<Vec<usize>>,
            vn: Option<Vec<usize>>,
        }
        let mut remaps: Vec<PrimRemap> = Vec::with_capacity(non_empty.len());

        for p in &non_empty {
            let nv = p.positions.len();
            let uv0 = p.uvs.first().filter(|u| u.len() == nv);
            let normals = p.normals.as_ref().filter(|n| n.len() == nv);

            let mut v_remap = Vec::with_capacity(nv);
            for &pos in &p.positions {
                let y = yup(pos);
                let idx = *v_map.entry(pos_key(y)).or_insert_with(|| {
                    let id = v_list.len();
                    v_list.push(y);
                    id
                });
                v_remap.push(idx);
            }

            let vt_remap = uv0.map(|uvs| {
                let mut out = Vec::with_capacity(nv);
                for &[u, v] in uvs {
                    let cu = clean(u);
                    let cv = clean(1.0 - clean(v));
                    let idx = *vt_map.entry(uv_key(cu, cv)).or_insert_with(|| {
                        let id = vt_list.len();
                        vt_list.push([cu, cv]);
                        id
                    });
                    out.push(idx);
                }
                out
            });

            let vn_remap = normals.map(|ns| {
                let mut out = Vec::with_capacity(nv);
                for &n in ns {
                    let yn = yup(n);
                    let idx = *vn_map.entry(nrm_key(yn)).or_insert_with(|| {
                        let id = vn_list.len();
                        vn_list.push(yn);
                        id
                    });
                    out.push(idx);
                }
                out
            });

            remaps.push(PrimRemap { v: v_remap, vt: vt_remap, vn: vn_remap });
        }

        for &[x, y, z] in &v_list {
            let _ = writeln!(obj, "v {x:.6} {y:.6} {z:.6}");
        }
        for &[u, v] in &vt_list {
            let _ = writeln!(obj, "vt {u:.6} {v:.6}");
        }
        for &[nx, ny, nz] in &vn_list {
            let _ = writeln!(obj, "vn {nx:.6} {ny:.6} {nz:.6}");
        }

        for (pi, (p, rm)) in non_empty.iter().zip(remaps.iter()).enumerate() {
            let nv = p.positions.len();
            let pname = sanitize_token(&p.name, &format!("{gname}_prim_{pi}"));
            let _ = writeln!(obj, "g {pname}");
            if let Some(mi) = p.material.and_then(|i| mat_names.get(i)) {
                let _ = writeln!(obj, "usemtl {mi}");
            }

            match (&rm.vt, &rm.vn) {
                (Some(vt), Some(vn)) => {
                    for tri in p.indices.chunks_exact(3) {
                        let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                        if a < nv && b < nv && c < nv {
                            let (va, vb, vc) = (rm.v[a], rm.v[b], rm.v[c]);
                            if va == vb || vb == vc || vc == va {
                                continue;
                            }
                            let _ = writeln!(
                                obj,
                                "f {}/{}/{} {}/{}/{} {}/{}/{}",
                                v_off + va + 1, vt_off + vt[a] + 1, vn_off + vn[a] + 1,
                                v_off + vb + 1, vt_off + vt[b] + 1, vn_off + vn[b] + 1,
                                v_off + vc + 1, vt_off + vt[c] + 1, vn_off + vn[c] + 1,
                            );
                        }
                    }
                }
                (Some(vt), None) => {
                    for tri in p.indices.chunks_exact(3) {
                        let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                        if a < nv && b < nv && c < nv {
                            let (va, vb, vc) = (rm.v[a], rm.v[b], rm.v[c]);
                            if va == vb || vb == vc || vc == va {
                                continue;
                            }
                            let _ = writeln!(
                                obj,
                                "f {}/{} {}/{} {}/{}",
                                v_off + va + 1, vt_off + vt[a] + 1,
                                v_off + vb + 1, vt_off + vt[b] + 1,
                                v_off + vc + 1, vt_off + vt[c] + 1,
                            );
                        }
                    }
                }
                (None, Some(vn)) => {
                    for tri in p.indices.chunks_exact(3) {
                        let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                        if a < nv && b < nv && c < nv {
                            let (va, vb, vc) = (rm.v[a], rm.v[b], rm.v[c]);
                            if va == vb || vb == vc || vc == va {
                                continue;
                            }
                            let _ = writeln!(
                                obj,
                                "f {}//{} {}//{} {}//{}",
                                v_off + va + 1, vn_off + vn[a] + 1,
                                v_off + vb + 1, vn_off + vn[b] + 1,
                                v_off + vc + 1, vn_off + vn[c] + 1,
                            );
                        }
                    }
                }
                (None, None) => {
                    for tri in p.indices.chunks_exact(3) {
                        let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                        if a < nv && b < nv && c < nv {
                            let (va, vb, vc) = (rm.v[a], rm.v[b], rm.v[c]);
                            if va == vb || vb == vc || vc == va {
                                continue;
                            }
                            let _ = writeln!(obj, "f {} {} {}", v_off + va + 1, v_off + vb + 1, v_off + vc + 1);
                        }
                    }
                }
            }
        }

        v_off += v_list.len();
        vt_off += vt_list.len();
        vn_off += vn_list.len();
    }

    ObjOutput { obj, mtl }
}

/// Write `<obj_path>` and its companion `<stem>.mtl` atomically.
pub fn write_obj_mtl(obj_path: &Path, name: &str, groups: &[NodeGroup], materials: &[Material]) -> Result<(PathBuf, PathBuf)> {
    let mtl_path = obj_path.with_extension("mtl");
    let mtl_filename = mtl_path.file_name().and_then(|s| s.to_str()).unwrap_or("model.mtl");
    let out = mesh_obj_mtl(name, mtl_filename, groups, materials);
    crate::atomic::write(&mtl_path, out.mtl.as_bytes())?;
    crate::atomic::write(obj_path, out.obj.as_bytes())?;
    Ok((obj_path.to_path_buf(), mtl_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gltf::TriPrim;
    use serde_json::json;

    fn prim(name: &str, positions: Vec<[f32; 3]>, normals: Option<Vec<[f32; 3]>>, uv0: Option<Vec<[f32; 2]>>, indices: Vec<u32>, material: Option<usize>) -> TriPrim {
        TriPrim {
            name: name.into(),
            positions,
            normals,
            tangents: None,
            uvs: uv0.into_iter().collect(),
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices,
            material,
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        }
    }

    #[test]
    fn converts_coords_flips_uv_and_tracks_global_indices() {
        let g1 = NodeGroup {
            name: "body mesh".into(),
            prims: vec![prim(
                "tri_full",
                vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]],
                Some(vec![[0.0, 0.0, 1.0]; 3]),
                Some(vec![[0.25, 0.2], [0.5, 0.8], [0.75, 1.0]]),
                vec![0, 1, 2],
                Some(0),
            )],
        };
        let g2 = NodeGroup {
            name: "extra".into(),
            prims: vec![prim(
                "tri_pos_only",
                vec![[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
                None,
                None,
                vec![0, 1, 2, 99, 0, 1], // out-of-bounds second tri is skipped
                Some(1),
            )],
        };
        let mats = vec![
            Material {
                name: "paint metal".into(),
                base_color_uri: Some("textures\\albedo.png".into()),
                normal_uri: Some("textures/normal.png".into()),
                gltf: json!({
                    "pbrMetallicRoughness": {
                        "baseColorFactor": [0.8, 0.2, 0.1, 0.5],
                        "roughnessFactor": 0.25,
                        "metallicFactor": 0.9
                    },
                    "emissiveFactor": [0.5, 0.4, 0.0],
                    "emissiveTexture": "base"
                }),
                extras: json!({}),
            },
            Material {
                name: "paint metal".into(), // duplicate name should be deduplicated
                base_color_uri: None,
                normal_uri: None,
                gltf: json!({}),
                extras: json!({}),
            },
        ];

        let out = mesh_obj_mtl("test_car", "test_car.mtl", &[g1, g2], &mats);

        // OBJ assertions
        assert!(out.obj.contains("mtllib test_car.mtl\n"));
        assert!(out.obj.contains("o body_mesh\n"));
        assert!(out.obj.contains("usemtl paint_metal\n"));
        // RAGE (1, 2, 3) -> Y-up (1, 3, -2)
        assert!(out.obj.contains("v 1.000000 3.000000 -2.000000\n"));
        // RAGE normal (0, 0, 1) -> Y-up (0, 1, 0) without negative zero
        assert!(out.obj.contains("vn 0.000000 1.000000 0.000000\n"));
        // UV (0.25, 0.2) -> OBJ (0.25, 0.8)
        assert!(out.obj.contains("vt 0.250000 0.800000\n"));
        // All 3 corners share the identical normal [0, 0, 1] -> deduplicated to vn 1
        assert!(out.obj.contains("f 1/1/1 2/2/1 3/3/1\n"));
        // Second group continues vertex indices at 4..6 and uses deduplicated material name
        assert!(out.obj.contains("usemtl paint_metal_2\n"));
        assert!(out.obj.contains("f 4 5 6\n"));
        assert!(!out.obj.contains("100"));

        // MTL assertions
        assert!(out.mtl.contains("newmtl paint_metal\n"));
        assert!(out.mtl.contains("newmtl paint_metal_2\n"));
        assert!(out.mtl.contains("Kd 0.8000 0.2000 0.1000\n"));
        assert!(out.mtl.contains("Pr 0.2500\n"));
        assert!(out.mtl.contains("Pm 0.9000\n"));
        assert!(out.mtl.contains("d 0.5000\n"));
        assert!(out.mtl.contains("Ke 0.5000 0.4000 0.0000\n"));
        assert!(out.mtl.contains("map_Kd textures/albedo.png\n"));
        assert!(out.mtl.contains("map_Bump textures/normal.png\n"));
        assert!(out.mtl.contains("map_Ke textures/albedo.png\n"));
    }

    #[test]
    fn mtl_emits_pbr_maps_alpha_and_extensions() {
        let g = NodeGroup {
            name: "foliage_and_paint".into(),
            prims: vec![prim(
                "p0",
                vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                None,
                Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]),
                vec![0, 1, 2],
                Some(0),
            )],
        };
        let mats = vec![Material {
            name: "car_clearcoat_cutout".into(),
            base_color_uri: Some("textures\\leaf_d.png".into()),
            normal_uri: Some("textures\\leaf_n.png".into()),
            gltf: json!({
                "alphaMode": "MASK",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                    "roughnessFactor": 0.35,
                    "metallicFactor": 0.1,
                    "metallicRoughnessTexture": { "uri": "textures\\leaf_mr.png" }
                },
                "extensions": {
                    "KHR_materials_ior": { "ior": 1.52 },
                    "KHR_materials_clearcoat": { "clearcoatFactor": 0.9, "clearcoatRoughnessFactor": 0.08 },
                    "KHR_materials_sheen": { "sheenColorFactor": [0.4, 0.3, 0.2] }
                }
            }),
            extras: json!({}),
        }];
        let out = mesh_obj_mtl("ext_test", "ext_test.mtl", &[g], &mats);
        assert!(out.mtl.contains("Ni 1.5200\n"));
        assert!(out.mtl.contains("Pc 0.9000\n"));
        assert!(out.mtl.contains("Pcr 0.0800\n"));
        assert!(out.mtl.contains("Ps 0.4000\n"));
        assert!(out.mtl.contains("map_Kd textures/leaf_d.png\n"));
        assert!(out.mtl.contains("map_d textures/leaf_d.png\n"));
        assert!(out.mtl.contains("map_Pr textures/leaf_mr.png\n"));
        assert!(out.mtl.contains("map_Pm textures/leaf_mr.png\n"));
        assert!(out.mtl.contains("map_Bump textures/leaf_n.png\n"));
    }

    #[test]
    fn welds_uv_seams_and_multi_prim_shared_vertices_with_separate_v_vt_vn() {
        // Two triangles in prim 0 share a UV seam along (1,0,0)-(0,1,0) with distinct UVs
        // and a hard normal on one corner; prim 1 in the same NodeGroup shares edge (1,0,0)-(1,1,0).
        // Separate v/vt/vn deduplication must weld the shared positions into 5 unique `v`
        // while preserving all distinct per-corner `vt` and `vn`, and keep a second NodeGroup isolated.
        let p0 = prim(
            "island_seam",
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0], // UV-seam twin of vert 1
                [0.0, 1.0, 0.0], // UV-seam twin of vert 2
                [1.0, 1.0, 0.0],
            ],
            Some(vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0], // distinct crease normal on seam twin
                [0.0, 0.0, 1.0],
            ]),
            Some(vec![
                [0.0, 0.0],
                [0.4, 0.0],
                [0.0, 0.4],
                [0.6, 0.0], // second UV island
                [0.6, 0.4], // second UV island
                [1.0, 0.4],
            ]),
            vec![0, 1, 2, 3, 5, 4],
            Some(0),
        );
        let p1 = prim(
            "adjacent_mat",
            vec![[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
            Some(vec![[0.0, 0.0, 1.0]; 3]),
            Some(vec![[0.6, 0.0], [1.0, 0.0], [1.0, 0.4]]),
            vec![0, 1, 2],
            Some(0),
        );
        let g1 = NodeGroup { name: "head".into(), prims: vec![p0, p1] };
        let g2 = NodeGroup {
            name: "separate_prop".into(),
            prims: vec![prim(
                "prop_tri",
                vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                None,
                None,
                vec![0, 1, 2],
                None,
            )],
        };
        let mats = vec![Material {
            name: "skin".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({}),
            extras: json!({}),
        }];

        let out = mesh_obj_mtl("weld_test", "weld_test.mtl", &[g1, g2], &mats);
        let v_lines: Vec<&str> = out.obj.lines().filter(|l| l.starts_with("v ")).collect();
        let vt_lines: Vec<&str> = out.obj.lines().filter(|l| l.starts_with("vt ")).collect();
        let vn_lines: Vec<&str> = out.obj.lines().filter(|l| l.starts_with("vn ")).collect();
        let f_lines: Vec<&str> = out.obj.lines().filter(|l| l.starts_with("f ")).collect();

        // g1 has 5 unique positions (6 + 3 = 9 raw -> 5 welded); g2 adds 3 isolated positions -> 8 total.
        assert_eq!(v_lines.len(), 8, "expected 5 welded verts in g1 + 3 isolated verts in g2");
        // g1 has 7 unique UVs (p1 reuses [0.6,0.0] and [1.0,0.4] from p0, adding only [1.0,0.0]).
        assert_eq!(vt_lines.len(), 7);
        // g1 has 2 unique normals: [0,0,1] and [0,1,0].
        assert_eq!(vn_lines.len(), 2);
        // Verify seam vertices share v indices (2 and 3) while keeping distinct vt (4 and 5) and vn (2)!
        assert_eq!(f_lines[0], "f 1/1/1 2/2/1 3/3/1");
        assert_eq!(f_lines[1], "f 2/4/1 4/6/1 3/5/2");
        // Adjacent prim in same NodeGroup shares v indices 2 and 4 cleanly across material boundary!
        assert_eq!(f_lines[2], "f 2/4/1 5/7/1 4/6/1");
        // Second NodeGroup starts cleanly at v_off + 1 = 6 without sharing g1's vertices!
        assert_eq!(f_lines[3], "f 6 7 8");
    }
}
