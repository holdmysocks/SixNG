//! Ped clothing surface baked into a viewer model's garment texture: the
//! viewer's side of `sixng_core::fabric` (which the export shares), taking
//! the triangles from the viewer's meshes.

use crate::glb;
pub use sixng_core::fabric::{fabric, stitch_atlas, transmission, Fabric, StitchAtlas};

/// Decode IEEE-754 binary16 (`f16`) bits back to `f32` (for `Vertex::uv23`).
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits >> 10) & 0x1f) as i32;
    let mant = (bits & 0x03ff) as u32;
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = -14i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | (((exp + 112) as u32) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

/// Convert glTF `metallicRoughness` RGBA (`[255, rough, metal, 255]`) in-place
/// into the viewer's `verified_rg_pbr` RGBA (`[metal, rough, 255, 255]`).
pub fn gltf_mr_to_verified_rg(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        p[0] = p[2];
        p[2] = 255;
        p[3] = 255;
    }
}

/// Convert the viewer's `verified_rg_pbr` RGBA (`[metal, rough, 255, 255]`) into
/// glTF `metallicRoughness` RGBA (`[255, rough, metal, 255]`).
pub fn verified_rg_to_gltf_mr(px: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; px.len()];
    for (dst, src) in out.chunks_exact_mut(4).zip(px.chunks_exact(4)) {
        dst[0] = 255;
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    out
}

/// Bake the fabric into base image `image` (and per-pixel `verified_rg_pbr`
/// metallic/roughness `packed` image, plus stitched normal image when seam
/// stitches paint non-zero coverage) of `m`, shared by the materials `mats`
/// (`sixng_core::fabric::bake` + `sixng_core::fabric::bake_stitches`). The
/// materials in `by_vertex` have no `materialid` texture of their own (a lens
/// that shares its frame's texture): their texels take the vertex's part number
/// even where the frame's map has one. The texels of the materials in `glass`
/// (`ped_standard_muv_alpha*`) take `speculartex.A * tilematerialmap.A`, and
/// `cutout` (`ped_standard_muv_cutout*`) take `min(speculartex.A, tilematerialmap.A)`.
/// None (and nothing changed) when no triangle maps into the texture; else the
/// sub-material whose weave is left to the shader (with `detail`).
/// Apply a [`sixng_core::fabric::UdimPlan`] (optional integer sub-material tile
/// relocations + UDIM canvas unfolding) to a viewer mesh's `uv0`. Any vertex
/// shared between triangles needing different integer tile shifts is cloned
/// losslessly across `verts`, `region2`, and `morphs`.
fn apply_udim_plan_to_mesh(me: &mut glb::Mesh, plan: &sixng_core::fabric::UdimPlan, is_muv: bool) {
    if !plan.is_active() || me.uv_sets < 2 {
        return;
    }
    if !plan.shifts.is_empty() {
        let per_vertex = is_muv
            && sixng_core::fabric::has_encoded_vertex_sub_ids(me.verts.iter().map(|v| v.col[1]));
        if per_vertex {
            let mut vert_shift: Vec<Option<[i32; 2]>> = vec![None; me.verts.len()];
            let mut clones: std::collections::HashMap<(usize, [i32; 2]), u32> = std::collections::HashMap::new();
            let tri_count = me.indices.len() / 3;
            for ti in 0..tri_count {
                let base_i = ti * 3;
                let idx = [
                    me.indices[base_i] as usize,
                    me.indices[base_i + 1] as usize,
                    me.indices[base_i + 2] as usize,
                ];
                if idx.iter().any(|&v| v >= me.verts.len()) {
                    continue;
                }
                let uv0 = [me.verts[idx[0]].uv0, me.verts[idx[1]].uv0, me.verts[idx[2]].uv0];
                let subs = idx.map(|v| (me.verts[v].col[1] >> 2) & 7);
                let mixed = subs[0] != subs[1] || subs[0] != subs[2];
                let sh = plan.shift_for(uv0, subs[0], true, mixed);
                for k in 0..3 {
                    let v = idx[k];
                    if v < vert_shift.len() {
                        match vert_shift[v] {
                            None => vert_shift[v] = Some(sh),
                            Some(prev) if prev == sh => {}
                            Some(_) => {
                                let new_idx = *clones.entry((v, sh)).or_insert_with(|| {
                                    let ni = me.verts.len() as u32;
                                    let vert = me.verts[v];
                                    me.verts.push(vert);
                                    if v < me.region2.len() {
                                        let r2 = me.region2[v];
                                        me.region2.push(r2);
                                    }
                                    for (_, m) in &mut me.morphs {
                                        if v < m.len() {
                                            let d = m[v];
                                            m.push(d);
                                        }
                                    }
                                    vert_shift.push(Some(sh));
                                    ni
                                });
                                me.indices[base_i + k] = new_idx;
                            }
                        }
                    }
                }
            }
            for (v, sh) in me.verts.iter_mut().zip(vert_shift.iter()) {
                if let Some([du, dv]) = *sh {
                    v.uv0[0] += du as f32;
                    v.uv0[1] += dv as f32;
                }
            }
        }
    }
    if let Some(u2) = plan.udim {
        for v in &mut me.verts {
            v.uv0 = u2.unfold_uv(v.uv0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn bake(
    m: &mut glb::Model,
    mats: &[usize],
    by_vertex: &[usize],
    glass: &[usize],
    cutout: &[usize],
    image: usize,
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    normal: Option<(u32, u32, Vec<u8>)>,
    fab: &Fabric,
    stitch_atlas: Option<&StitchAtlas>,
    preset: u32,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
) -> Option<Option<usize>> {
    let (sw, sh) = (m.images[image].mips[0].0, m.images[image].mips[0].1);
    let mut tris = Vec::new();
    let mut stitch_tris = Vec::new();
    let want_stitches = stitch_atlas.is_some() && fab.stitches.blend > 0.0;
    for me in m.meshes.iter().filter(|me| me.material.is_some_and(|k| mats.contains(&k)) && me.uv_sets >= 2) {
        let is_muv = me.material.is_some_and(|k| sixng_core::fabric::is_muv_shader(&m.materials[k].shader_hash));
        let has_vtx_ids = is_muv
            && sixng_core::fabric::has_encoded_vertex_sub_ids(me.verts.iter().map(|v| v.col[1]));
        let per_vertex = has_vtx_ids || me.material.is_some_and(|k| by_vertex.contains(&k));
        let cutout = me.material.is_some_and(|k| cutout.contains(&k));
        let glass = !cutout && me.material.is_some_and(|k| glass.contains(&k));
        let has_uv2 = want_stitches && me.uv_sets >= 3;
        for t in me.indices.chunks_exact(3) {
            let v = [&me.verts[t[0] as usize], &me.verts[t[1] as usize], &me.verts[t[2] as usize]];
            let subs = v.map(|v| (v.col[1] >> 2) & 7);
            tris.push(sixng_core::fabric::Tri {
                uv0: v.map(|v| v.uv0),
                uv1: v.map(|v| v.uv1),
                sub: subs[0],
                mixed_sub: subs[0] != subs[1] || subs[0] != subs[2],
                per_vertex,
                glass,
                cutout,
                hard_alpha: 0.0,
            });
            if has_uv2 {
                stitch_tris.push(sixng_core::fabric::StitchTri {
                    uv0: v.map(|v| v.uv0),
                    uv2: v.map(|v| [f16_to_f32(v.uv23[0]), f16_to_f32(v.uv23[1])]),
                });
            }
        }
    }
    let udim_plan = sixng_core::fabric::detect_udim_plan(&tris);
    if !udim_plan.shifts.is_empty() {
        udim_plan.apply_to_stitch_tris(&tris, &mut stitch_tris);
        udim_plan.apply_to_tris(&mut tris);
    }
    let udim2 = udim_plan.udim;
    let want_nrm = fab.has_tile_normal();
    let base_normal = normal.or_else(|| {
        if !want_nrm && udim2.is_none() {
            return None;
        }
        mats.iter().find_map(|&k| m.materials[k].normal).and_then(|ni| {
            let im = m.images.get(ni)?;
            if im.bc.is_none() && !im.mips.is_empty() && !im.mips[0].2.is_empty() {
                let (nw, nh, ref px) = im.mips[0];
                Some((nw, nh, px.clone()))
            } else {
                let path_str = im.key.split('#').next().unwrap_or(&im.key);
                image::open(path_str).ok().map(|img| {
                    let rgba = img.to_rgba8();
                    let (nw, nh) = rgba.dimensions();
                    (nw, nh, rgba.into_raw())
                })
            }
        })
    });
    let base_nrm_arg = base_normal.as_ref().map(|(nw, nh, px)| (*nw, *nh, px.as_slice()));
    let mut b = sixng_core::fabric::bake_with_normal_udim(
        sw,
        sh,
        &m.images[image].mips[0].2,
        spec,
        spec2,
        base_nrm_arg,
        &tris,
        fab,
        ids,
        detail,
        true,
        want_nrm,
        sixng_core::export::bake_res(),
        udim2,
    )?;
    let had_tile_nrm = b.nrm_px.is_some();
    let mut final_nrm: Option<(u32, u32, Vec<u8>)> = b.nrm_px.take().map(|px| (b.w, b.h, px));
    if let Some(atlas) = stitch_atlas.filter(|_| !stitch_tris.is_empty()) {
        if let Some(u2) = udim2 {
            for st in &mut stitch_tris {
                for q in &mut st.uv0 {
                    *q = u2.unfold_uv(*q);
                }
            }
        }
        let mut nrm = final_nrm.take().unwrap_or_else(|| {
            if let Some((nw, nh, npx)) = base_normal {
                if let Some(u2) = udim2 {
                    let (tile_w, tile_h) = u2.tile_dims(b.w, b.h);
                    let (sw, sh, single) = if nw.max(nh) < tile_w.max(tile_h) {
                        (tile_w, tile_h, sixng_core::export::resize_normal_rgba(&npx, nw, nh, tile_w, tile_h))
                    } else {
                        (nw, nh, npx)
                    };
                    u2.tile_rgba(&single, sw, sh)
                } else {
                    (nw, nh, npx)
                }
            } else {
                let mut px = vec![0u8; (b.w as usize) * (b.h as usize) * 4];
                for chunk in px.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&[128, 128, 255, 255]);
                }
                (b.w, b.h, px)
            }
        });
        let painted = sixng_core::fabric::bake_stitches(
            b.w,
            b.h,
            &mut b.px,
            b.mr_px.as_deref_mut(),
            Some((&mut nrm.2, nrm.0, nrm.1)),
            &stitch_tris,
            atlas,
            &fab.stitches,
        );
        if painted > 0 || had_tile_nrm {
            final_nrm = Some(nrm);
        }
    } else if final_nrm.is_none() {
        if let (Some(u2), Some((nw, nh, npx))) = (udim2, base_normal) {
            final_nrm = Some(u2.tile_rgba(&npx, nw, nh));
        }
    }
    if udim_plan.is_active() {
        for me in m.meshes.iter_mut().filter(|me| me.material.is_some_and(|k| mats.contains(&k)) && me.uv_sets >= 2) {
            let is_muv = me.material.is_some_and(|k| sixng_core::fabric::is_muv_shader(&m.materials[k].shader_hash));
            apply_udim_plan_to_mesh(me, &udim_plan, is_muv);
        }
        if let Some(u2) = udim2 {
            let udim_key = u2.key_tag();
            if !m.images[image].key.contains(udim_key) {
                m.images[image].key.push_str(udim_key);
            }
        }
    }
    m.images[image].mips = glb::mip_chain(b.w, b.h, b.px);
    if let Some((nw, nh, nrm_px)) = final_nrm {
        let key = format!("{}#fabric4_{preset:08x}#nrm", m.images[image].key);
        m.images.push(glb::Image { key, mips: glb::mip_chain(nw, nh, nrm_px), srgb: false, bc: None });
        let nrm_idx = m.images.len() - 1;
        for &k in mats {
            m.materials[k].normal = Some(nrm_idx);
        }
    }
    if let Some(mut mr) = b.mr_px {
        gltf_mr_to_verified_rg(&mut mr);
        let key = format!("{}#fabric4_{preset:08x}#mr", m.images[image].key);
        m.images.push(glb::Image { key, mips: glb::mip_chain(b.w, b.h, mr), srgb: false, bc: None });
        let mr_idx = m.images.len() - 1;
        for &k in mats {
            m.materials[k].packed = Some(mr_idx);
            m.materials[k].verified_rg_pbr = true;
            m.materials[k].occlusion_only = false;
            m.materials[k].mr = None;
        }
    }
    let sf = fab.specular_factor(b.main.unwrap_or(0));
    if (sf - 1.0).abs() > 0.01 {
        for &k in mats {
            let mut ext = glb::material_pbr_ext(&m.materials[k]).unwrap_or_default();
            ext.specular_factor = Some(sf);
            glb::register_material_pbr_ext(&m.materials[k], ext);
        }
    }
    Some(b.main)
}

/// Preset MR + detail-normal fallback bake for `srgb_painted` MUV wearables
/// that carry a `GarmentPreset`: computes per-pixel `verified_rg_pbr`
/// metallic/roughness `packed` image (when `bake_mr` is true) and/or
/// `tilenormalmap` RNM-composited normal image (when `bake_nrm` is true)
/// without touching the already-bound painted `base` diffuse.
#[allow(clippy::too_many_arguments)]
pub fn bake_mr_only(
    m: &mut glb::Model,
    mats: &[usize],
    by_vertex: &[usize],
    image: usize,
    spec: Option<(u32, u32, &[u8])>,
    spec2: Option<(u32, u32, &[u8])>,
    fab: &Fabric,
    preset: u32,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    bake_mr: bool,
    bake_nrm: bool,
) -> bool {
    let want_nrm = bake_nrm && fab.has_tile_normal();
    if !bake_mr && !want_nrm {
        return false;
    }
    let (sw, sh) = (m.images[image].mips[0].0, m.images[image].mips[0].1);
    let mut tris = Vec::new();
    for me in m.meshes.iter().filter(|me| me.material.is_some_and(|k| mats.contains(&k)) && me.uv_sets >= 2) {
        let is_muv = me.material.is_some_and(|k| sixng_core::fabric::is_muv_shader(&m.materials[k].shader_hash));
        let has_vtx_ids = is_muv
            && sixng_core::fabric::has_encoded_vertex_sub_ids(me.verts.iter().map(|v| v.col[1]));
        let per_vertex = has_vtx_ids || me.material.is_some_and(|k| by_vertex.contains(&k));
        for t in me.indices.chunks_exact(3) {
            let v = [&me.verts[t[0] as usize], &me.verts[t[1] as usize], &me.verts[t[2] as usize]];
            let subs = v.map(|v| (v.col[1] >> 2) & 7);
            tris.push(sixng_core::fabric::Tri {
                uv0: v.map(|v| v.uv0),
                uv1: v.map(|v| v.uv1),
                sub: subs[0],
                mixed_sub: subs[0] != subs[1] || subs[0] != subs[2],
                per_vertex,
                glass: false,
                cutout: false,
                hard_alpha: 0.0,
            });
        }
    }
    let base_normal = if want_nrm {
        mats.iter().find_map(|&k| m.materials[k].normal).and_then(|ni| {
            let im = m.images.get(ni)?;
            if im.bc.is_none() && !im.mips.is_empty() && !im.mips[0].2.is_empty() {
                let (nw, nh, ref px) = im.mips[0];
                Some((nw, nh, px.clone()))
            } else {
                let path_str = im.key.split('#').next().unwrap_or(&im.key);
                image::open(path_str).ok().map(|img| {
                    let rgba = img.to_rgba8();
                    let (nw, nh) = rgba.dimensions();
                    (nw, nh, rgba.into_raw())
                })
            }
        })
    } else {
        None
    };
    let base_nrm_arg = base_normal.as_ref().map(|(nw, nh, px)| (*nw, *nh, px.as_slice()));
    let flat_shade = vec![128u8, 128, 128, 255].repeat((sw as usize) * (sh as usize));
    let Some(mut b) = sixng_core::fabric::bake_with_normal_udim(
        sw,
        sh,
        &flat_shade,
        spec,
        spec2,
        base_nrm_arg,
        &tris,
        fab,
        ids,
        false,
        bake_mr,
        want_nrm,
        sixng_core::export::bake_res(),
        None,
    ) else {
        return false;
    };
    let mut updated = false;
    if bake_mr {
        if let Some(mut mr) = b.mr_px.take() {
            gltf_mr_to_verified_rg(&mut mr);
            let key = format!("{}#fabric4_{preset:08x}#mr_only", m.images[image].key);
            m.images.push(glb::Image { key, mips: glb::mip_chain(b.w, b.h, mr), srgb: false, bc: None });
            let mr_idx = m.images.len() - 1;
            for &k in mats {
                m.materials[k].packed = Some(mr_idx);
                m.materials[k].verified_rg_pbr = true;
                m.materials[k].occlusion_only = false;
                m.materials[k].mr = None;
            }
            updated = true;
        }
    }
    if want_nrm {
        if let Some(nrm_px) = b.nrm_px.take() {
            let key = format!("{}#fabric4_{preset:08x}#nrm_only", m.images[image].key);
            m.images.push(glb::Image { key, mips: glb::mip_chain(b.w, b.h, nrm_px), srgb: false, bc: None });
            let nrm_idx = m.images.len() - 1;
            for &k in mats {
                m.materials[k].normal = Some(nrm_idx);
            }
            updated = true;
        }
    }
    if updated {
        let sf = fab.specular_factor(b.main.unwrap_or(0));
        if (sf - 1.0).abs() > 0.01 {
            for &k in mats {
                let mut ext = glb::material_pbr_ext(&m.materials[k]).unwrap_or_default();
                ext.specular_factor = Some(sf);
                glb::register_material_pbr_ext(&m.materials[k], ext);
            }
        }
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gltf_mr_and_verified_rg_swizzle_roundtrips_channels() {
        let mut px = vec![255, 140, 210, 255, 255, 45, 0, 255];
        gltf_mr_to_verified_rg(&mut px);
        assert_eq!(px, vec![210, 140, 255, 255, 0, 45, 255, 255]);
        let back = verified_rg_to_gltf_mr(&px);
        assert_eq!(back, vec![255, 140, 210, 255, 255, 45, 0, 255]);
    }

    #[test]
    fn f16_to_f32_roundtrips_atmo_f16_bits() {
        for v in [0.0f32, -0.0, 1.0, -2.5, 0.25, 0.75, 42.5, 128.0, 5.960_464_5e-8] {
            let bits = crate::atmo::f16_bits(v);
            let back = f16_to_f32(bits);
            assert!((back - v).abs() <= v.abs() * 1e-3 + 1e-7, "v={v} bits={bits:#06x} back={back}");
        }
    }

    #[test]
    fn apply_udim_plan_to_mesh_shifts_and_unfolds_colliding_sub_into_free_quadrant() {
        let mk_v = |uv0: [f32; 2], sub: u8| glb::Vertex {
            pos: [0.0; 3],
            nrm: [0.0, 1.0, 0.0],
            tan: [1.0, 0.0, 0.0, 1.0],
            uv0,
            uv1: [0.5, 0.5],
            uv23: [0; 4],
            col: [0, sub * 4 + 2, 0, 255],
            zone: [0; 4],
            tint: [255; 4],
            joints: [0; 4],
            weights: [0; 4],
        };
        let mut me = glb::Mesh {
            name: "test".into(),
            verts: vec![
                mk_v([1.2, 0.2], 0), mk_v([1.4, 0.2], 0), mk_v([1.3, 0.4], 0),
                mk_v([1.2, 0.2], 4), mk_v([1.4, 0.2], 4), mk_v([1.3, 0.4], 4),
            ],
            indices: vec![0, 1, 2, 3, 4, 5],
            material: Some(0),
            skinned: false,
            has_tangents: false,
            uv_sets: 2,
            centre: [0.0; 3],
            strand_lod: None,
            region2: vec![1, 1, 1, 2, 2, 2],
            morphs: Vec::new(),
        };
        let plan = sixng_core::fabric::UdimPlan {
            udim: Some(sixng_core::fabric::Udim2::UV(0, -1)),
            shifts: vec![sixng_core::fabric::SubTileShift { src_u: 1, src_v: 0, sub: 4, du: 0, dv: -1 }],
        };
        apply_udim_plan_to_mesh(&mut me, &plan, true);
        assert!((me.verts[0].uv0[0] - 0.6).abs() < 1e-5 && (me.verts[0].uv0[1] - 0.6).abs() < 1e-5);
        assert!((me.verts[3].uv0[0] - 0.6).abs() < 1e-5 && (me.verts[3].uv0[1] - 0.1).abs() < 1e-5);
    }
}
