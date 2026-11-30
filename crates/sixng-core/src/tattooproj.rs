//! Tattoo projection meshes: the drawables the game draws a decoration
//! record's bake on (named by the record, see [`crate::peddeco`]), such as
//! `a_head_base_mr1_cau_000_m_tattooprojection`,
//! `hand_mr1_000_nude_full_tattooprojection` (the upper body) and
//! `feet_mr1_000_nude_full_tattooprojection` (the legs) in packs.rpf. They
//! have six UV sets where ped parts have four.

use crate::resource::Resource;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// The vertex streams of the six UV sets, in set order.
pub const UV_SLOTS: [u32; 6] = [3, 4, 14, 15, 16, 17];

/// UVs at or below this mark a vertex outside a set: the upper body's
/// sets 2 to 5 hold -20 to -21.1 at the vertices they leave out, the legs'
/// sets 3 to 5 hold u -4.85 to -4.99 at the soles (783 vertices, v 0.95 to
/// 0.98). No vertex of the three meshes is inside a set below u or v -1.
pub const OUTSIDE: f32 = -4.5;

/// Name suffix of the projection drawables.
pub const SUFFIX: &str = "_tattooprojection";

/// A projection mesh's triangles (LOD0): each corner with its six UV sets
/// (`None` for a set the mesh does not have).
#[derive(Debug, Default)]
pub struct Projection {
    pub tris: Vec<[[Option<[f32; 2]>; 6]; 3]>,
}

impl Projection {
    pub fn from_resource(r: &Resource) -> Projection {
        let bufs = crate::drawable::find_buffers(r);
        let geoms = crate::drawable::find_geometries(r, &bufs);
        let models = crate::drawable::find_models(r, &geoms);
        let lod = models.iter().map(|m| m.lod).min();
        let slice = |b: &crate::drawable::GfxBuffer| {
            let end = (b.gfx_off + b.bytes).min(r.gfx.len() as u64) as usize;
            r.gfx.get((b.gfx_off as usize).min(end)..end).unwrap_or_default()
        };
        let mut tris = Vec::new();
        for gi in models.iter().filter(|m| Some(m.lod) == lod).flat_map(|m| &m.geometries) {
            let g = &geoms[*gi];
            let vb = &bufs[g.vertex_buffer];
            let Some(h) = &vb.mesh_blob else { continue };
            let blob = slice(vb);
            let m = crate::drawable::decode_mesh(blob, h, slice(&bufs[g.index_buffer]));
            let v = m.positions.len();
            let sets: Vec<Option<Vec<[f32; 2]>>> = UV_SLOTS.iter().map(|&s| crate::drawable::decode_uv_stream(blob, h, s, v)).collect();
            for t in m.indices.chunks_exact(3) {
                tris.push(std::array::from_fn(|k| std::array::from_fn(|s| sets[s].as_ref().and_then(|x| x.get(t[k] as usize).copied()))));
            }
        }
        Projection { tris }
    }

    /// The triangles that have both sets, as (set `at`, set `carry`) per
    /// corner: the input of [`crate::peddeco::UvMap::new`]. A vertex outside
    /// a set holds about -20 in it ([`OUTSIDE`]); triangles with such a
    /// corner are left out.
    pub fn pairs(&self, at: usize, carry: usize) -> Vec<[([f32; 2], [f32; 2]); 3]> {
        let inside = |p: [f32; 2]| (p[0] > OUTSIDE && p[1] > OUTSIDE).then_some(p);
        self.tris
            .iter()
            .filter_map(|t| {
                let c: Vec<([f32; 2], [f32; 2])> = t.iter().filter_map(|k| Some((inside(k.get(at).copied()??)?, inside(k.get(carry).copied()??)?))).collect();
                (c.len() == 3).then(|| [c[0], c[1], c[2]])
            })
            .collect()
    }

    /// Every triangle with a valid `at` UV set (regardless of whether any
    /// other set is inside): used to distinguish true UV gutters from
    /// triangles belonging to other regions when dilating a [`crate::peddeco::UvMap`].
    pub fn at_tris(&self, at: usize) -> Vec<[[f32; 2]; 3]> {
        let inside = |p: [f32; 2]| (p[0] > OUTSIDE && p[1] > OUTSIDE).then_some(p);
        self.tris
            .iter()
            .filter_map(|t| {
                let c: Vec<[f32; 2]> = t.iter().filter_map(|k| inside(k.get(at).copied()??)).collect();
                (c.len() == 3).then(|| [c[0], c[1], c[2]])
            })
            .collect()
    }
}

/// The projection mesh with this asset id, from the packs.rpf index (the
/// largest copy of that name); None without a work folder or index, or when
/// no projection drawable has that id. Loaded once per run.
pub fn get(game_root: &Path, id: u64) -> Option<Arc<Projection>> {
    static ENTRIES: OnceLock<Option<(crate::game::ArchiveInfo, HashMap<u64, crate::scan::Entry>)>> = OnceLock::new();
    static MESHES: OnceLock<Mutex<HashMap<u64, Option<Arc<Projection>>>>> = OnceLock::new();
    let (a, by_id) = ENTRIES
        .get_or_init(|| {
            let ws = crate::export::Workspace::new(game_root, crate::names::work_dir()?);
            let a = ws.resolve("packs").ok()?;
            let ix = ws.load_index(&a).ok()?;
            let mut m: HashMap<u64, crate::scan::Entry> = HashMap::new();
            for e in ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")) {
                let Some(n) = e.name.as_ref().map(|n| n.to_ascii_lowercase()).filter(|n| n.ends_with(SUFFIX)) else { continue };
                let id = crate::meta7a::asset_id(&n);
                if m.get(&id).is_none_or(|o| o.usize < e.usize) {
                    m.insert(id, e.clone());
                }
            }
            Some((a, m))
        })
        .as_ref()?;
    let e = by_id.get(&id)?;
    let mut cache = MESHES.get_or_init(Default::default).lock().unwrap();
    cache.entry(id).or_insert_with(|| Resource::load(&a.path, e).ok().map(|r| Arc::new(Projection::from_resource(&r)))).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_keep_triangles_with_both_sets() {
        let c = |a: Option<[f32; 2]>, b: Option<[f32; 2]>| [a, None, None, b, None, None];
        let p = Projection { tris: vec![[c(Some([0.0, 0.0]), Some([0.5, 0.5])), c(Some([1.0, 0.0]), Some([0.6, 0.5])), c(Some([0.0, 1.0]), Some([0.5, 0.6]))], [c(Some([0.0, 0.0]), None), c(Some([1.0, 0.0]), Some([0.6, 0.5])), c(Some([0.0, 1.0]), Some([0.5, 0.6]))]] };
        let t = p.pairs(0, 3);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0][1], ([1.0, 0.0], [0.6, 0.5]));
        assert!(p.pairs(0, 1).is_empty());
        // a corner outside the carried set drops the triangle
        let q = Projection { tris: vec![[c(Some([0.0, 0.0]), Some([-20.0, 0.5])), c(Some([1.0, 0.0]), Some([0.6, 0.5])), c(Some([0.0, 1.0]), Some([0.5, 0.6]))]] };
        assert!(q.pairs(0, 3).is_empty());
        // the legs' marker at the soles
        let q = Projection { tris: vec![[c(Some([0.0, 0.0]), Some([-4.9, 0.96])), c(Some([1.0, 0.0]), Some([0.6, 0.5])), c(Some([0.0, 1.0]), Some([0.5, 0.6]))]] };
        assert!(q.pairs(0, 3).is_empty());
    }

    #[test]
    fn the_suffix_names_the_record_ids() {
        // the ids decoration records carry for the head and upper body
        assert_eq!(crate::meta7a::asset_id("a_head_base_mr1_cau_000_m_tattooprojection"), 0x76cb_2c61_018a_0468);
        assert_eq!(crate::meta7a::asset_id("hand_mr1_000_nude_full_tattooprojection"), 0x72c4_8ac3_58ff_ca2a);
        assert_eq!(crate::meta7a::asset_id("feet_mr1_000_nude_full_tattooprojection"), 0xb3cb_4058_a670_8dab);
    }
}
