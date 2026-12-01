//! Ped clothing surface baked into a viewer model's garment texture: the
//! viewer's side of `sixng_core::fabric` (which the export shares), taking
//! the triangles from the viewer's meshes.

use crate::glb;
pub use sixng_core::fabric::{fabric, transmission, Fabric};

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
/// metallic/roughness `packed` image) of `m`, shared by the materials `mats`
/// (`sixng_core::fabric::bake`). The materials in `by_vertex` have no
/// `materialid` texture of their own (a lens that shares its frame's
/// texture): their texels take the vertex's part number even where the
/// frame's map has one. The texels of the materials in `glass`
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
    fab: &Fabric,
    preset: u32,
    ids: &dyn Fn(u32, u32) -> Option<Vec<u8>>,
    detail: bool,
) -> Option<Option<usize>> {
    let (sw, sh) = (m.images[image].mips[0].0, m.images[image].mips[0].1);
    let mut tris = Vec::new();
    for me in m.meshes.iter().filter(|me| me.material.is_some_and(|k| mats.contains(&k)) && me.uv_sets >= 2) {
        let per_vertex = me.material.is_some_and(|k| by_vertex.contains(&k));
        let cutout = me.material.is_some_and(|k| cutout.contains(&k));
        let glass = !cutout && me.material.is_some_and(|k| glass.contains(&k));
        for t in me.indices.chunks_exact(3) {
            let v = [&me.verts[t[0] as usize], &me.verts[t[1] as usize], &me.verts[t[2] as usize]];
            tris.push(sixng_core::fabric::Tri {
                uv0: v.map(|v| v.uv0),
                uv1: v.map(|v| v.uv1),
                sub: (v[0].col[1] >> 2) & 7,
                per_vertex,
                glass,
                cutout,
                hard_alpha: 0.0,
            });
        }
    }
    let b = sixng_core::fabric::bake(sw, sh, &m.images[image].mips[0].2, spec, spec2, &tris, fab, ids, detail, true)?;
    m.images[image].mips = glb::mip_chain(b.w, b.h, b.px);
    if let Some(mut mr) = b.mr_px {
        gltf_mr_to_verified_rg(&mut mr);
        let key = format!("{}#fabric2_{preset:08x}#mr", m.images[image].key);
        m.images.push(glb::Image { key, mips: glb::mip_chain(b.w, b.h, mr), srgb: false, bc: None });
        let mr_idx = m.images.len() - 1;
        for &k in mats {
            m.materials[k].packed = Some(mr_idx);
            m.materials[k].verified_rg_pbr = true;
            m.materials[k].occlusion_only = false;
            m.materials[k].mr = None;
        }
    }
    Some(b.main)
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
}
