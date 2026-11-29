//! Ped clothing surface baked into a viewer model's garment texture: the
//! viewer's side of `sixng_core::fabric` (which the export shares), taking
//! the triangles from the viewer's meshes.

use crate::glb;
pub use sixng_core::fabric::{fabric, transmission, Fabric};

/// Bake the fabric into base image `image` of `m`, shared by the materials
/// `mats` (`sixng_core::fabric::bake`). The materials in `by_vertex` have no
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
    fab: &Fabric,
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
    let b = sixng_core::fabric::bake(sw, sh, &m.images[image].mips[0].2, spec, None, &tris, fab, ids, detail, false)?;
    m.images[image].mips = glb::mip_chain(b.w, b.h, b.px);
    Some(b.main)
}
