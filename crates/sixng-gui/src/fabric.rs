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
    let udim2 = sixng_core::fabric::detect_udim2(&tris);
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
                    let (tile_w, tile_h) = if u2.is_v() { (b.w, (b.h / 2).max(1)) } else { ((b.w / 2).max(1), b.h) };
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
    if let Some(u2) = udim2 {
        for me in m.meshes.iter_mut().filter(|me| me.material.is_some_and(|k| mats.contains(&k)) && me.uv_sets >= 2) {
            for v in &mut me.verts {
                v.uv0 = u2.unfold_uv(v.uv0);
            }
        }
        let udim_key = if u2.is_v() { "#udim2v" } else { "#udim2" };
        if !m.images[image].key.contains(udim_key) {
            m.images[image].key.push_str(udim_key);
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

/// MR-only fallback bake for `srgb_painted` MUV wearables that carry a
/// `GarmentPreset` without an authored `Asset.Material` (`*_muv_mr.png`) spec
/// map: computes per-pixel `verified_rg_pbr` metallic/roughness `packed` image
/// from the preset without touching the already-bound painted `base` diffuse.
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
) -> bool {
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
    let flat_shade = vec![128u8, 128, 128, 255].repeat((sw as usize) * (sh as usize));
    let Some(b) = sixng_core::fabric::bake(sw, sh, &flat_shade, spec, spec2, &tris, fab, ids, false, true) else {
        return false;
    };
    let Some(mut mr) = b.mr_px else { return false };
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
    let sf = fab.specular_factor(b.main.unwrap_or(0));
    if (sf - 1.0).abs() > 0.01 {
        for &k in mats {
            let mut ext = glb::material_pbr_ext(&m.materials[k]).unwrap_or_default();
            ext.specular_factor = Some(sf);
            glb::register_material_pbr_ext(&m.materials[k], ext);
        }
    }
    true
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
}
