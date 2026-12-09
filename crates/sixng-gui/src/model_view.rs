#![allow(dead_code)]
//! In-app GPU model viewer: exports a drawable/fragment to the GUI cache,
//! loads the GLB + textures and shows it with PBR shading, debug views,
//! car paint, LOD switch, skeleton and screenshots.
use crate::glb;
use crate::render3d::{self, Camera, CameraPreset, GpuModel, LineV, Look, Renderer3D};
use eframe::egui;
use eframe::egui_wgpu;
use glam::{Mat4, Quat, Vec3};
use sixng_core::export::{self, ExportOptions, Workspace};
use sixng_core::scan::ArchiveIndex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MODES: [&str; 8] = [
    "shaded",
    "albedo",
    "normals",
    "UV checker",
    "texture slot",
    "BCPack gaps",
    "vertex colour",
    "lighting only",
];
pub const RMA_ORDERS: [&str; 4] = [
    "R rough / G metal / B AO",
    "ORM (R AO / G rough / B metal)",
    "R metal / G rough / B AO",
    "ignore packed",
];
pub const FINISHES: [&str; 7] = [
    "metallic",
    "matte",
    "chrome",
    "gloss",
    "as stored",
    "chameleon",
    "satin",
];
/// `standard_vehicle_2lyr_wheel_inst`: the rim material of the shared wheels.
const RIM_SHADER: &str = "_c5cdbdd2";

/// Whether a material (named `..._<shader hash>`) has a tyre shader.
fn tyre_material(name: &str) -> bool {
    name.len() >= 8 && name.get(name.len() - 8..).is_some_and(sixng_core::material::is_tyre_shader)
}
/// Default rim colour: a plain alloy (the true per-vehicle colour is not decoded).
const RIM_ALLOY: [f32; 3] = [0.6, 0.6, 0.62];
/// Sentinel layer id (`joaat("self")`) in `PartFx::hides`: each part's own
/// self-cull mask over vertex stream 13 byte 1 (`glb::Mesh::region2`).
const SELF_HIDE_LAYER: u32 = 0x2758_22c4;
pub const SLOTS: [&str; 4] = ["base colour", "normal", "packed RMA", "emissive"];

/// Which side-panel controls do something for a model.
#[derive(Clone, Copy, Default)]
struct Caps {
    paint: bool,
    wheels: bool,
    doors: bool,
    roof: bool,
    mounts: bool,
    joints: bool,
    tint: bool,
    decals: bool,
}

impl Caps {
    fn of(l: &Loaded) -> Caps {
        let m = &l.model;
        let names: Vec<String> = m.joints.iter().map(|j| j.name.to_lowercase()).collect();
        Caps {
            paint: m.materials.iter().any(|x| x.class == "car_paint" || x.parts),
            wheels: names.iter().any(|n| n.starts_with("wheel_") && !n.contains("dummy")),
            doors: names.iter().any(|n| matches!(n.as_str(), "door_dside_f" | "door_dside_r" | "door_pside_f" | "door_pside_r" | "door_dside_m" | "door_pside_m")),
            roof: names.iter().any(|n| n == "convertible_roof"),
            mounts: l.info["wheel_mounts"].as_array().is_some_and(|a| !a.is_empty()),
            joints: !m.joints.is_empty(),
            tint: m.meshes.iter().any(|x| x.verts.iter().any(|v| v.tint != [255, 255, 255, 255] && v.tint != [0, 0, 0, 0])),
            decals: m.materials.iter().any(|x| x.decal.is_some()),
        }
    }
}

impl Loaded {
    /// A character, standalone ped piece, or animal with a skeleton: a clip of anim.rpf can be played on it.
    pub fn takes_clips(&self) -> bool {
        !self.model.joints.is_empty() && (self.look.is_some() || self.fur.is_some() || self.is_ped_piece())
    }
}

/// One material group's baked base-color texture and sampled `(pos_rage, uv0)`
/// vertices for direct `root_uv` garment fur sampling.
#[derive(Clone)]
pub struct GarmentUvSurface {
    pub w: u32,
    pub h: u32,
    pub rgba: Arc<Vec<u8>>,
    pub srgb: bool,
    pub factor: [f32; 3],
    pub tint_mask: bool,
    pub verts: Vec<([f32; 3], [f32; 2])>,
}

/// Baked/tinted surface colour sampler and body-shape deformer for a
/// clothing-with-fur garment (costume, novelty mask, gloves, shoes, tail,
/// fuzzy sliders). Supports pixel-exact per-material `root_uv` texture lookup
/// (with modulo-1 UDIM wrapping) and nearest-vertex fallback, plus per-garment
/// RAGE-space body-shape skinning matrices captured before `rig_character`
/// resets joints to neutral bind pose.
#[derive(Clone, Default)]
pub struct GarmentSurface {
    /// `(pos_rage_zup, linear_rgb_u8)` samples across the (shaped) garment mesh.
    pub samples: Vec<([f32; 3], [u8; 3])>,
    /// Per-material baked base-color textures for direct `root_uv` sampling.
    pub uv_surfaces: Vec<GarmentUvSurface>,
    /// Per-garment posed RAGE-space body-shape skin matrices (`joaat(bone) -> Mat4`)
    /// from the garment's own skeleton (including `GM_*`/`BM_*`/`MH_*`/`SKEL_*`).
    pub skin_by_hash_rage: HashMap<u32, glam::Mat4>,
    /// Rigid/scale RAGE-space transform when moved via `transform_part` (e.g. `head_shape`).
    pub rigid_xform_rage: Option<glam::Mat4>,
    /// Neutral-to-shaped `(neutral_pos_rage, delta_rage)` vertex deltas when
    /// deformed via unskinned `Wrap::apply`.
    pub wrap_deltas_rage: Vec<([f32; 3], [f32; 3])>,
    /// Exact neutral -> shaped garment mesh triangle surface deformer (tracks
    /// `GM_*` garment-surface bones, `BM_*` body-shape bones, and `Wrap` even
    /// when a fur groom's own bone palette lacks the garment's `GM_*` bones).
    pub surface_deform: Option<Arc<sixng_core::hairexport::SurfaceDeform>>,
    /// Index range of this garment's meshes inside the merged character `glb::Model`
    /// (used by `FurRig` to scope fallback root skinning strictly to this garment).
    pub mesh_range: Option<std::ops::Range<usize>>,
}

impl GarmentSurface {
    fn from_model(m: &glb::Model) -> Self {
        let lin = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let total: usize = m.meshes.iter().map(|me| me.verts.len()).sum();
        let step = (total / 20_000).max(1);
        let mut samples = Vec::with_capacity(total / step + 1);
        type UvSurfKey = (usize, [u32; 3], bool);
        let mut uv_groups: HashMap<UvSurfKey, Vec<([f32; 3], [f32; 2])>> = HashMap::new();
        let mut uv_group_order: Vec<UvSurfKey> = Vec::new();
        for me in &m.meshes {
            let Some(mat) = me.material.and_then(|i| m.materials.get(i)) else { continue };
            let factor = [mat.base_factor[0], mat.base_factor[1], mat.base_factor[2]];
            let img = mat
                .base
                .and_then(|i| m.images.get(i).and_then(|im| im.mips.first().filter(|l| l.2.len() >= (l.0 * l.1 * 4) as usize).map(|l| (i, l, im.srgb))));
            let surf_key = img.map(|(idx, _, _)| {
                let key = (idx, factor.map(f32::to_bits), mat.tint_mask);
                if !uv_groups.contains_key(&key) {
                    uv_group_order.push(key);
                    uv_groups.insert(key, Vec::new());
                }
                key
            });
            for v in me.verts.iter().step_by(step) {
                let p = [v.pos[0], -v.pos[2], v.pos[1]];
                let mut c = factor;
                if let Some((_, (w, h, px), srgb)) = img {
                    if let Some(key) = surf_key {
                        if let Some(verts) = uv_groups.get_mut(&key) {
                            verts.push((p, v.uv0));
                        }
                    }
                    let x = ((v.uv0[0].rem_euclid(1.0)) * *w as f32) as usize % *w as usize;
                    let y = ((v.uv0[1].rem_euclid(1.0)) * *h as f32) as usize % *h as usize;
                    let o = (y * *w as usize + x) * 4;
                    let t = if mat.tint_mask { [px[o + 1]; 3] } else { [px[o], px[o + 1], px[o + 2]] };
                    for k in 0..3 {
                        c[k] *= if srgb { lin(t[k]) } else { t[k] as f32 / 255.0 };
                    }
                } else if v.tint != [0, 0, 0, 0] {
                    // bare_tint stores linear RGB in v.tint
                    for k in 0..3 {
                        c[k] *= v.tint[k] as f32 / 255.0;
                    }
                }
                samples.push((p, c.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)));
            }
        }
        let mut img_arcs: HashMap<usize, (u32, u32, Arc<Vec<u8>>, bool)> = HashMap::new();
        let mut uv_surfaces = Vec::new();
        for key in uv_group_order {
            let (idx, fb, tint_mask) = key;
            let Some(verts) = uv_groups.remove(&key).filter(|v| !v.is_empty()) else { continue };
            let entry = img_arcs.entry(idx).or_insert_with(|| {
                let im = &m.images[idx];
                let (w, h, px) = &im.mips[0];
                (*w, *h, Arc::new(px.clone()), im.srgb)
            });
            uv_surfaces.push(GarmentUvSurface {
                w: entry.0,
                h: entry.1,
                rgba: entry.2.clone(),
                srgb: entry.3,
                factor: fb.map(f32::from_bits),
                tint_mask,
                verts,
            });
        }
        GarmentSurface {
            samples,
            uv_surfaces,
            skin_by_hash_rage: HashMap::new(),
            rigid_xform_rage: None,
            wrap_deltas_rage: Vec::new(),
            surface_deform: None,
            mesh_range: None,
        }
    }

    /// Deform a garment-fur groom from neutral bind pose into this garment's
    /// active body-shape pose (preferring exact neutral -> shaped triangle
    /// surface deformation, falling back to per-garment skeletal skinning,
    /// `head_shape`/attached rigid transform, or `Wrap` vertex deltas).
    fn deform_groom(&self, g: &mut sixng_core::groom::Groom) -> bool {
        if let Some(sd) = self.surface_deform.as_ref() {
            if sd.deform_groom(g) {
                return true;
            }
        }
        if !self.skin_by_hash_rage.is_empty() && sixng_core::hairexport::deform_groom_by_skin(g, &self.skin_by_hash_rage) {
            return true;
        }
        if let Some(m) = self.rigid_xform_rage {
            if sixng_core::hairexport::deform_groom_by_mat4(g, m) {
                return true;
            }
        }
        if !self.wrap_deltas_rage.is_empty() && sixng_core::hairexport::deform_groom_by_vertex_deltas(g, &self.wrap_deltas_rage) {
            return true;
        }
        false
    }

    /// Find the best-matching material UV surface whose `TEXCOORD_0` aligns
    /// with `g.root_uv` modulo 1.0 (median wrapped UV error `< 0.05`,
    /// tie-breaking by closest median 3D root distance).
    fn matching_uv_surface(&self, g: &sixng_core::groom::Groom) -> Option<usize> {
        let k = g.points_per_strand;
        if k == 0 || g.root_uv.len() != g.strands || g.strands == 0 || self.uv_surfaces.is_empty() {
            return None;
        }
        let step = (g.strands / 64).max(1);
        let mut best_surf: Option<(usize, f32, f32)> = None;
        for (si, ut) in self.uv_surfaces.iter().enumerate() {
            if ut.verts.is_empty() {
                continue;
            }
            let mut errs = Vec::with_capacity(64);
            let mut d2s = Vec::with_capacity(64);
            for s in (0..g.strands).step_by(step) {
                let Some(&r) = g.points.get(s * k) else { break };
                let best = ut
                    .verts
                    .iter()
                    .map(|&(p, uv)| {
                        let d2 = (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                        (d2, uv)
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((d2, muv)) = best {
                    let guv = g.root_uv[s];
                    let du = (muv[0] - guv[0]) - (muv[0] - guv[0]).round();
                    let dv = (muv[1] - guv[1]) - (muv[1] - guv[1]).round();
                    errs.push((du * du + dv * dv).sqrt());
                    d2s.push(d2);
                }
            }
            if errs.is_empty() {
                continue;
            }
            errs.sort_by(f32::total_cmp);
            d2s.sort_by(f32::total_cmp);
            let med_err = errs[errs.len() / 2];
            let med_d2 = d2s[d2s.len() / 2];
            if med_err < 0.05
                && best_surf.is_none_or(|(_, be, bd)| med_err < be - 1e-4 || ((med_err - be).abs() <= 1e-4 && med_d2 < bd))
            {
                best_surf = Some((si, med_err, med_d2));
            }
        }
        best_surf.map(|(si, _, _)| si)
    }

    fn sample_uv_surface_u8(&self, surface: usize, uv: [f32; 2]) -> Option<[u8; 3]> {
        let ut = self.uv_surfaces.get(surface)?;
        if ut.w == 0 || ut.h == 0 {
            return None;
        }
        let lin = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let x = ((uv[0].rem_euclid(1.0)) * ut.w as f32) as usize % ut.w as usize;
        let y = ((uv[1].rem_euclid(1.0)) * ut.h as f32) as usize % ut.h as usize;
        let o = (y * ut.w as usize + x) * 4;
        if o + 2 >= ut.rgba.len() {
            return None;
        }
        let t = if ut.tint_mask { [ut.rgba[o + 1]; 3] } else { [ut.rgba[o], ut.rgba[o + 1], ut.rgba[o + 2]] };
        Some([0, 1, 2].map(|k| {
            let ch = if ut.srgb { lin(t[k]) } else { t[k] as f32 / 255.0 };
            ((ut.factor[k] * ch).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
        }))
    }

    fn nearest_u8(&self, r: [f32; 3]) -> [u8; 3] {
        let d = |p: &[f32; 3]| (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
        self.samples
            .iter()
            .min_by(|a, b| d(&a.0).total_cmp(&d(&b.0)))
            .map_or([255; 3], |x| x.1)
    }
}

/// FNV-1a fingerprint of a `BodyShape` for `Hair::want_key` invalidation when
/// body-shape sliders or presets change on outfits with garment fur.
fn body_shape_hash(shape: &BodyShape) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for v in shape {
        for b in v.to_bits().to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Extract all non-identity joint skinning matrices (`world * ibm`, converted
/// from glTF Y-up to RAGE Z-up) from a part's posed skeleton, keyed by
/// `meta7a::joaat(joint.name)` (plus base name before `.` for renamed duplicates).
fn joint_skins_hash_rage(m: &glb::Model) -> HashMap<u32, glam::Mat4> {
    use glam::Mat4;
    let n = m.joints.len();
    if n == 0 {
        return HashMap::new();
    }
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    fn w(i: usize, js: &[glb::Joint], out: &mut Vec<Option<glam::Mat4>>, depth: usize) -> glam::Mat4 {
        if let Some(x) = out[i] {
            return x;
        }
        let l = glam::Mat4::from_cols_array(&js[i].local);
        let x = match js[i].parent.filter(|&p| p < js.len() && p != i && depth < 256) {
            Some(p) => w(p, js, out, depth + 1) * l,
            None => l,
        };
        out[i] = Some(x);
        x
    }
    let c = sixng_core::hairsim::rage_to_yup_mat();
    let ct = c.transpose();
    let mut out = HashMap::new();
    for (i, j) in m.joints.iter().enumerate() {
        let s_yup = w(i, &m.joints, &mut world, 0) * Mat4::from_cols_array(&j.ibm);
        if !s_yup.is_finite() || s_yup.abs_diff_eq(Mat4::IDENTITY, 1e-5) {
            continue;
        }
        let s_rage = ct * s_yup * c;
        if !s_rage.is_finite() {
            continue;
        }
        out.insert(sixng_core::meta7a::joaat(&j.name), s_rage);
        if let Some((base, _)) = j.name.split_once('.') {
            out.entry(sixng_core::meta7a::joaat(base)).or_insert(s_rage);
        }
    }
    out
}

pub struct Loaded {
    pub model: glb::Model,
    pub lods: Vec<PathBuf>,
    pub lod: usize,
    pub out_root: PathBuf,
    pub source: String,
    pub info: serde_json::Value,
    /// Choosable parts (animals and characters) and the offsets shown now.
    pub parts: Vec<crate::assemble::PartOpt>,
    pub selected: Vec<u64>,
    /// Query without the `#parts=` selection.
    pub base: String,
    /// Animals: the fur variants and their grooms (`furlink`), or why none.
    pub fur: Option<Result<sixng_core::furlink::FurLink, String>>,
    /// Animals: skin samples (RAGE model space position, linear colour) the
    /// fur takes its colour from.
    pub fur_skin: SkinColours,
    /// Characters: per-drawable baked surface colour samplers for clothing-with-fur
    /// garments (`costumeanimal_*`, `masksnovelty_*`, `glovesnovelty_*`, `shoesnovelty_*`,
    /// `beltattachmentnovelty_*`, `shoesflipflops_*`), keyed by lowercase drawable name.
    pub garment_skins: Arc<HashMap<String, GarmentSurface>>,
    /// Characters: the outfits of the game's outfit list (`pedlook`) and the
    /// one shown.
    pub look: Option<LookInfo>,
    /// Standalone clothing-with-fur drawables (`look == None`): attached fur
    /// grooms resolved from `hairlink` / `hairsets` so standalone pieces can
    /// preview and export colored fur without pretending to be a full outfit.
    pub standalone_hair: Vec<HairPick>,
    /// Characters & animals: live bone-attached capsule & box collision rig
    /// (`fragphys::body_pieces`) for real-time hair/fur physics.
    pub hair_bounds: Option<Arc<sixng_core::hairsim::LiveBoundRig>>,
}

impl Loaded {
    /// True when this loaded model is an assembled character outfit (`sixng outfit`),
    /// matching `ModelView::current_export`.
    /// Note: `source` is formatted as `"<prefix> (outfit, N parts)"`, while `base`
    /// holds `"<archive>#outfit:<prefix>[#look=N]"` and `look` is `Some(...)`.
    pub(crate) fn is_outfit(&self) -> bool {
        self.look.is_some() || self.base.contains("#outfit:") || self.source.contains("#outfit:")
    }

    /// Hair/fur picks attached to this loaded model: either the active outfit's
    /// `look.hair` or a standalone clothing piece's `standalone_hair`.
    pub(crate) fn hair_picks(&self) -> &[HairPick] {
        self.look.as_ref().map(|lk| lk.hair.as_slice()).unwrap_or(&self.standalone_hair)
    }

    /// True when this loaded model carries at least one clothing-with-fur pick.
    pub(crate) fn has_garment_fur(&self) -> bool {
        self.hair_picks().iter().any(|h| h.garment_fur)
    }

    /// True when this loaded model is a standalone humanoid ped piece (clothing,
    /// head, accessory, or body part — not an assembled outfit and not an animal)
    /// carrying retail `SKEL_*` skeleton joints.
    pub(crate) fn is_ped_piece(&self) -> bool {
        if self.is_outfit() || self.fur.is_some() || self.model.joints.is_empty() {
            return false;
        }
        let name = loaded_drawable_name(&self.source, &self.info);
        if name.as_deref().is_some_and(|n| {
            crate::assemble::is_animal(n) || sixng_core::partskin::animal_root(n).is_some()
        }) {
            return false;
        }
        self.model.joints.iter().any(|j| j.name.starts_with("SKEL_"))
    }
}

/// A game animation clip on the character's skeleton.
#[derive(Default)]
pub struct PedClip {
    /// `<dictionary>/<clip>` typed or passed with `--anim`.
    pub want: String,
    /// What `anim` was loaded from, with the model it was mapped to.
    loaded_key: String,
    pub anim: Option<glb::Anim>,
    /// Position 0..1 and whether it advances.
    pub pos: f32,
    pub playing: bool,
    pub status: String,
    loading: bool,
    pending: Arc<Mutex<Option<(String, Result<(glb::Anim, Vec<sixng_core::anim::ClipTrack>, String), String>)>>>,
    last: Option<std::time::Instant>,
    /// The clip's own movement over the ground (`anim::clip_mover`).
    mover: Vec<sixng_core::anim::ClipTrack>,
    /// Play in place: leave that movement out.
    pub in_place: bool,
    /// Where the finished loops have taken the character, and where it
    /// is now (viewer space); `travel` is what the camera has followed.
    base: Mat4,
    root: Mat4,
    travel: Vec3,
}

/// A character's pose: shared with `sixng outfit --pose`.
pub use sixng_core::pedpose::PedPose;

/// The skeleton and skin of an animal as its fur sees them. Fur strands
/// carry stored root skinning in groom sections A4/A5 (8 bone indices into
/// `groom.bones` and 8 weights per guide strand), blended across each
/// generated strand's three corner guides and mapped by bone hash to
/// `joints`; nearest skin vertex is kept only as a fallback when a groom
/// lacks A4/A5 or a bone hash is absent from the skeleton.
pub struct FurRig {
    verts: Vec<([f32; 3], [u16; 4], [u8; 4])>,
    joints: Vec<(String, Option<usize>, [f32; 16], [f32; 16])>,
    joint_by_hash: HashMap<u32, u16>,
    grid: HashMap<(i32, i32, i32), Vec<u32>>,
    /// Per-garment spatial grids (lowercased garment/mesh name -> cell -> vertex indices
    /// in `verts`), so clothing-with-fur fallback skinning stays strictly on its own garment
    /// mesh instead of grabbing adjacent body or accessory vertices across limb gaps.
    garment_grids: HashMap<String, HashMap<(i32, i32, i32), Vec<u32>>>,
}

impl FurRig {
    const CELL: f32 = 0.03;

    fn key(p: [f32; 3]) -> (i32, i32, i32) {
        ((p[0] / Self::CELL).floor() as i32, (p[1] / Self::CELL).floor() as i32, (p[2] / Self::CELL).floor() as i32)
    }

    /// Exact root centre of one strand's ribbon vertices (`coat_glb_ramped` `k*2`
    /// or guide `ribbons` `k*4`, where `vs[0]` and `vs[1]` straddle the root point).
    fn strand_root(vs: &[glb::Vertex]) -> [f32; 3] {
        if vs.len() >= 2 {
            [
                0.5 * (vs[0].pos[0] + vs[1].pos[0]),
                0.5 * (vs[0].pos[1] + vs[1].pos[1]),
                0.5 * (vs[0].pos[2] + vs[1].pos[2]),
            ]
        } else if let Some(v) = vs.first() {
            v.pos
        } else {
            [0.0; 3]
        }
    }

    /// From a loaded model; None when it has no skinned mesh.
    pub fn of(m: &glb::Model) -> Option<FurRig> {
        Self::of_with_garments(m, &HashMap::new())
    }

    /// Like [`FurRig::of`], also building per-garment spatial grids from
    /// `garment_skins` mesh ranges (and non-generic mesh names) so clothing-with-fur
    /// grooms whose bones are garment-local (`GM_*`) bind strictly to their own
    /// skinned garment mesh.
    pub fn of_with_garments(m: &glb::Model, garment_skins: &HashMap<String, GarmentSurface>) -> Option<FurRig> {
        let mut verts: Vec<([f32; 3], [u16; 4], [u8; 4])> = Vec::new();
        let mut mesh_vert_ranges: Vec<std::ops::Range<usize>> = Vec::with_capacity(m.meshes.len());
        for me in &m.meshes {
            let v0 = verts.len();
            if me.skinned {
                verts.extend(
                    me.verts
                        .iter()
                        .filter(|v| v.weights.iter().any(|w| *w > 0))
                        .map(|v| (v.pos, v.joints, v.weights)),
                );
            }
            mesh_vert_ranges.push(v0..verts.len());
        }
        if verts.is_empty() || m.joints.is_empty() {
            return None;
        }
        let mut grid: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        for (i, v) in verts.iter().enumerate() {
            grid.entry(Self::key(v.0)).or_default().push(i as u32);
        }
        let mut garment_grids: HashMap<String, HashMap<(i32, i32, i32), Vec<u32>>> = HashMap::new();
        for (gname, gs) in garment_skins {
            let Some(mrange) = &gs.mesh_range else { continue };
            let mut ggrid: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
            for mi in mrange.clone() {
                let Some(vrange) = mesh_vert_ranges.get(mi) else { continue };
                for vi in vrange.clone() {
                    ggrid.entry(Self::key(verts[vi].0)).or_default().push(vi as u32);
                }
            }
            if !ggrid.is_empty() {
                garment_grids.insert(gname.to_ascii_lowercase(), ggrid);
            }
        }
        for (mi, me) in m.meshes.iter().enumerate() {
            let name = me.name.to_ascii_lowercase();
            if name.is_empty() || name.starts_with("model") || garment_grids.contains_key(&name) {
                continue;
            }
            let vrange = &mesh_vert_ranges[mi];
            if vrange.is_empty() {
                continue;
            }
            let entry = garment_grids.entry(name).or_default();
            for vi in vrange.clone() {
                entry.entry(Self::key(verts[vi].0)).or_default().push(vi as u32);
            }
        }
        let mut joint_by_hash: HashMap<u32, u16> = HashMap::new();
        for (i, j) in m.joints.iter().enumerate() {
            if let Ok(idx) = u16::try_from(i) {
                joint_by_hash.entry(sixng_core::meta7a::joaat(&j.name)).or_insert(idx);
            }
        }
        Some(FurRig {
            verts,
            joints: m.joints.iter().map(|j| (j.name.clone(), j.parent, j.local, j.ibm)).collect(),
            joint_by_hash,
            grid,
            garment_grids,
        })
    }

    fn nearest_in_grid(&self, grid: &HashMap<(i32, i32, i32), Vec<u32>>, p: [f32; 3]) -> Option<([u16; 4], [u8; 4])> {
        let k = Self::key(p);
        let mut best: Option<(f32, u32)> = None;
        for r in 1..=5i32 {
            for x in -r..=r {
                for y in -r..=r {
                    for z in -r..=r {
                        // only the new shell of cells
                        if x.abs().max(y.abs()).max(z.abs()) != r && r > 1 {
                            continue;
                        }
                        for &i in grid.get(&(k.0 + x, k.1 + y, k.2 + z)).into_iter().flatten() {
                            let q = self.verts[i as usize].0;
                            let d = (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2);
                            if best.is_none_or(|b| d < b.0) {
                                best = Some((d, i));
                            }
                        }
                    }
                }
            }
            // a hit within the shells searched so far is the nearest
            if best.is_some_and(|b| b.0.sqrt() <= (r - 1).max(1) as f32 * Self::CELL) {
                break;
            }
        }
        best.map(|b| (self.verts[b.1 as usize].1, self.verts[b.1 as usize].2))
    }

    /// Joints and weights of the skin vertex nearest to `p` (within about 15 cm).
    fn nearest(&self, p: [f32; 3]) -> Option<([u16; 4], [u8; 4])> {
        self.nearest_in_grid(&self.grid, p)
    }

    /// Like [`FurRig::nearest`], preferring skinned vertices from `garment`
    /// (lowercased drawable name) when available so garment fur inherits weights
    /// strictly from its own garment mesh.
    fn nearest_for(&self, p: [f32; 3], garment: Option<&str>) -> Option<([u16; 4], [u8; 4])> {
        if let Some(g) = garment {
            if let Some(ggrid) = self.garment_grids.get(g) {
                if let Some(hit) = self.nearest_in_grid(ggrid, p) {
                    return Some(hit);
                }
            }
        }
        self.nearest(p)
    }

    /// Bind a groom's display mesh to the skin: joints and weights per strand
    /// (or per vertex if no strand stride is given), and the skeleton's joints.
    pub fn bind(&self, gm: &mut glb::Model) {
        self.bind_for(gm, None, None);
    }

    fn bind_for(&self, gm: &mut glb::Model, garment: Option<&str>, verts_per_strand: Option<usize>) {
        for me in &mut gm.meshes {
            if let Some(per) = verts_per_strand.filter(|&p| p > 0 && me.verts.len() % p == 0) {
                for vs in me.verts.chunks_exact_mut(per) {
                    let (j, w) = self.nearest_for(Self::strand_root(vs), garment).unwrap_or(([0; 4], [255, 0, 0, 0]));
                    for v in vs {
                        v.joints = j;
                        v.weights = w;
                    }
                }
            } else {
                for v in &mut me.verts {
                    if let Some((j, w)) = self.nearest_for(v.pos, garment) {
                        v.joints = j;
                        v.weights = w;
                    } else {
                        v.joints = [0; 4];
                        v.weights = [255, 0, 0, 0];
                    }
                }
            }
            me.skinned = true;
        }
        gm.joints = self.joints.iter().map(|j| glb::Joint { name: j.0.clone(), parent: j.1, local: j.2, ibm: j.3 }).collect();
    }

    /// Bind a groom's display mesh using its stored A4/A5 root skinning
    /// mapped through `g.bones` to this skeleton's joints; strands without
    /// mapped weights fall back to the nearest skin vertex at the strand's root.
    pub fn bind_groom(&self, gm: &mut glb::Model, g: &sixng_core::groom::Groom, coat: Option<&sixng_core::groom::Coat>) {
        self.bind_groom_for(gm, g, coat, None);
    }

    /// Like [`FurRig::bind_groom`], scoping any fallback nearest-root lookup
    /// to `garment` (lowercased drawable name) so garment-local (`GM_*`) fur
    /// binds strictly to its own garment mesh without cross-limb tip stretching.
    pub fn bind_groom_for(
        &self,
        gm: &mut glb::Model,
        g: &sixng_core::groom::Groom,
        coat: Option<&sixng_core::groom::Coat>,
        garment: Option<&str>,
    ) {
        let verts_per_strand = match coat {
            Some(c) if gm.meshes.len() == 1 && c.k > 0 && gm.meshes[0].verts.len() == c.guides.len() * c.k * 2 => {
                Some(c.k * 2)
            }
            None if gm.meshes.len() == 1 && g.points_per_strand > 0 && gm.meshes[0].verts.len() == g.strands * g.points_per_strand * 4 => {
                Some(g.points_per_strand * 4)
            }
            _ => None,
        };
        if g.skin_bones.len() != g.strands || g.skin_weights.len() != g.strands || gm.meshes.len() != 1 {
            self.bind_for(gm, garment, verts_per_strand);
            return;
        }
        // Guard against partial bone-palette matches on garment-fur grooms whose
        // stored A4/A5 bones span both upper (`GM_U01_*`) and lower (`GM_L01_*`)
        // garment-surface rigs: if < 90% of non-zero groom bones exist on this
        // skeleton, partial matching would drop unmatched limb weights and snap
        // strands to the remaining bones. Bind uniformly from the garment's own
        // skinned mesh at each strand's root instead.
        let a4_usable = garment.is_none() || {
            let nz = g.bones.iter().filter(|&&b| b != 0).count();
            let hit = g.bones.iter().filter(|&&b| b != 0 && self.joint_by_hash.contains_key(&b)).count();
            nz > 0 && hit * 10 >= nz * 9
        };
        let me = &mut gm.meshes[0];
        let (mut exact, mut fallback) = (0usize, 0usize);
        let handled = match coat {
            Some(c) if me.verts.len() == c.guides.len() * c.k * 2 && c.k > 0 => {
                let per = c.k * 2;
                for (s, &(gd, wt)) in c.guides.iter().enumerate() {
                    let vs = &mut me.verts[s * per..(s + 1) * per];
                    let (j, w) = if a4_usable {
                        if let Some(jw) = g.strand_skin(gd, wt, &self.joint_by_hash) {
                            exact += 1;
                            jw
                        } else {
                            fallback += 1;
                            self.nearest_for(Self::strand_root(vs), garment).unwrap_or(([0; 4], [255, 0, 0, 0]))
                        }
                    } else {
                        fallback += 1;
                        self.nearest_for(Self::strand_root(vs), garment).unwrap_or(([0; 4], [255, 0, 0, 0]))
                    };
                    for v in vs {
                        v.joints = j;
                        v.weights = w;
                    }
                }
                true
            }
            None if me.verts.len() == g.strands * g.points_per_strand * 4 && g.points_per_strand > 0 => {
                let per = g.points_per_strand * 4;
                for s in 0..g.strands {
                    let vs = &mut me.verts[s * per..(s + 1) * per];
                    let (j, w) = if a4_usable {
                        if let Some(jw) = g.guide_skin(s, &self.joint_by_hash) {
                            exact += 1;
                            jw
                        } else {
                            fallback += 1;
                            self.nearest_for(Self::strand_root(vs), garment).unwrap_or(([0; 4], [255, 0, 0, 0]))
                        }
                    } else {
                        fallback += 1;
                        self.nearest_for(Self::strand_root(vs), garment).unwrap_or(([0; 4], [255, 0, 0, 0]))
                    };
                    for v in vs {
                        v.joints = j;
                        v.weights = w;
                    }
                }
                true
            }
            _ => false,
        };
        if !handled {
            self.bind_for(gm, garment, verts_per_strand);
            return;
        }
        if std::env::var_os("SIXNG_DEBUG_RIG").is_some() {
            eprintln!("[rig] groom skin: {exact} exact A4/A5 strands, {fallback} nearest-root fallback (garment={garment:?})");
        }
        me.skinned = true;
        gm.joints = self.joints.iter().map(|j| glb::Joint { name: j.0.clone(), parent: j.1, local: j.2, ibm: j.3 }).collect();
    }
}

/// A character's outfits, for the Parts panel.
#[derive(Clone, Default)]
pub struct LookInfo {
    pub model: String,
    pub labels: Vec<String>,
    pub current: usize,
    /// Body-shape preset of the outfit shown.
    pub body_shape: Option<String>,
    /// That preset's control values (`None` when it could not be read).
    pub body_preset: Option<BodyShape>,
    /// Named retail body-shape presets dynamically loaded from `common.rpf`'s
    /// body-type XML (`CPedVariationBodyTypeManager`): `(display_label, shape)`.
    pub body_presets: Vec<(String, BodyShape)>,
    /// The body shape the outfit was loaded with.
    pub body_used: Option<BodyShape>,
    /// Strand-hair assets of the outfit shown: (slot, placeholder name, asset GUID).
    pub strands: Vec<(String, String, String)>,
    /// Their stored tints by slot: palette name hash and row of tint 0.
    pub strand_tints: Vec<(String, u32, u8)>,
    /// Hair colour preset (name hash) of the strand parts, by slot.
    pub strand_presets: Vec<(String, u32)>,
    /// Direct hair colour set override (tag `3938f375`) of strand parts, by slot.
    pub strand_colour_sets: Vec<(String, u32)>,
    /// Strand `MatMap` preset (tag `2cd31b46`) of strand parts, by slot.
    pub strand_mat_maps: Vec<(String, u32)>,
    /// Painted hair layer set per strand item (slot, tag `023e5a2f` along the item's chain).
    pub strand_layer_sets: Vec<(String, u32)>,
    /// What the viewer did or could not do (skin tone source, unresolved items).
    pub notes: Vec<String>,
    /// Strand hair found for the outfit's hair assets (`hairlink`).
    pub hair: Vec<HairPick>,
    /// Drawables of the outfit's hats (lower case).
    pub hats: Vec<String>,
    /// The hat of the outfit shown, to keep the hair under it.
    pub hat: Option<Arc<sixng_core::groom::Shell>>,
    /// The character's head, body and garments, which the strand style
    /// pass is damped against.
    pub collide: Option<Arc<sixng_core::groom::Colliders>>,
    /// The colours of the game's hair palette (`ped_tint_hair`, each row at
    /// mid shade, sRGB), to pick from.
    pub hair_swatches: Vec<[u8; 3]>,
    /// Every part of the character's outfits and wardrobe (`pedset`).
    pub parts: Option<Arc<sixng_core::pedset::PartSet>>,
}

/// The grooms of one hair asset of an outfit.
#[derive(Clone)]
pub struct HairPick {
    /// hair, brows, beard, lashes, body hair
    pub slot: String,
    /// The placeholder the grooms were placed under.
    pub placeholder: String,
    /// 1 for a link read from the game. For an inferred one the model
    /// probability of the placement (0..1); under 0.5 it is a guess and
    /// starts hidden.
    pub confidence: f32,
    /// The link was read from the game (`HairLinks::exact`), not inferred.
    pub exact: bool,
    pub grooms: Vec<u64>,
    /// Pieces of an inferred link left out because their strand roots do
    /// not lie on this head.
    pub off_head: usize,
    /// Shown when the character loads: confidence of 50 % or more, or 20 %
    /// or more with every piece rooted on this head.
    pub shown: bool,
    /// Stored colour (sRGB): row tint 0 of `ped_tint_hair`, when the item
    /// names that palette; else the first colour of its hair preset, as
    /// shown (`hairtone::display`).
    pub colour: Option<[u8; 3]>,
    /// The item's hair colour preset, when it names one.
    pub tone: Option<HairTone>,
    /// Wardrobe `MaterialMapPreset` tag hash (`0x2cd31b46`), overriding per-guide
    /// variant thresholds via `hair_tables.json["material_map_presets"]`.
    pub mat_map_preset: Option<u32>,
    /// True when these grooms are attached to a real skinned clothing mesh
    /// (`!p.strands`, e.g. animal costume, novelty mask/gloves/shoes/tail),
    /// rather than a 3-vertex human hair placeholder.
    pub garment_fur: bool,
}

/// A character's hair piece (hair, brows, lashes, beard ...) and how it is
/// coloured: its own colour or stored colours, or the same as another piece.
#[derive(Clone, Debug)]
pub struct HairPiece {
    /// The item slot (alternatives count as their piece: "other hair" as "hair").
    pub slot: String,
    /// Coloured as this other piece (which has its own colour); None: its own.
    pub link: Option<String>,
    pub colour: [f32; 3],
    /// Each groom takes the colours of the hair preset its item names.
    pub stored: bool,
}

/// The piece a hair item's slot belongs to: an alternative ("other hair",
/// "other beard") is coloured with its piece.
fn piece_slot(slot: &str) -> &str {
    slot.strip_prefix("other ").unwrap_or(slot)
}

/// The hair colour of one hair item as the viewer draws it: the preset of
/// each of the four strand variants (`hairtone::Table::variants`).
#[derive(Clone)]
pub struct HairTone {
    pub name: u32,
    /// The strand colour set: the one the outfit's colour item gives the piece's category, else `name`.
    pub set: u32,
    /// hair, brows, lashes, beard ...
    pub slot: String,
    /// The strand parameter set the hair asset names (`hairsets`; 0: none read).
    pub param: u32,
    pub variants: [sixng_core::hairtone::Preset; 4],
}

impl HairTone {
    /// Base colour of a strand of `variant` at `t` along it (0 root, 1 tip),
    /// as the hair lighting takes it (`hairtone::ramp`; the stored bytes
    /// used as linear values).
    fn rgb(&self, variant: u8, t: f32) -> [u8; 4] {
        let p = &self.variants[(variant & 3) as usize];
        let c = sixng_core::hairtone::ramp(p.a, p.b, t);
        [(c[0] * 255.0 + 0.5) as u8, (c[1] * 255.0 + 0.5) as u8, (c[2] * 255.0 + 0.5) as u8, 255]
    }

    /// Colour of each guide strand of a groom (guides drawn alone).
    fn strands(&self, g: &sixng_core::groom::Groom) -> Vec<[u8; 3]> {
        (0..g.strands).map(|s| self.rgb((s & 3) as u8, 0.5)).map(|c| [c[0], c[1], c[2]]).collect()
    }
}

/// Colouring of one loaded part of an outfit.
#[derive(Clone, Default)]
pub struct PartFx {
    /// Tint palette (name hash) and three rows `[r0, r1, r2]`.
    pub tint: Option<(u32, [u8; 3])>,
    /// Per-part texture remaps (`old_hash -> new_hash`) from wardrobe item overrides.
    pub tex_remap: Vec<(u64, u64)>,
    /// True when this garment drawable has attached clothing-with-fur grooms, so
    /// `load_parts` captures its post-tint surface albedo into `garment_skins`.
    pub has_fur: bool,
    /// Flat colour of the item (sRGB).
    pub colour: Option<[u8; 3]>,
    /// Colour word of the item's colour tag.
    pub tag: Option<&'static str>,
    /// Base colour (sRGB) per sub-material from the item's garment preset.
    pub subs: Vec<Option<[u8; 3]>>,
    /// The item's garment preset: its fabric (tiles, tint-mask layers).
    pub preset: Option<u32>,
    pub head: bool,
    /// A skin mesh without a colour texture: takes the head's neck tone.
    pub body: bool,
    /// An anatomical insert drawn over the body skin (the genitals, the
    /// nipples: `pedlook::is_skin_insert`).
    pub insert: bool,
    /// Heads and body skin: the textures the outfit item names (colour,
    /// normal); the first colour texture in a store is used.
    pub skins: Vec<(u64, u64)>,
    /// Skin, head, eyes and teeth: skinned to the shared skeleton only, so
    /// the body-shape rig moves them. Everything else follows the skin.
    pub skeletal: bool,
    /// A garment that covers skin (top, jacket, trousers, dress, shoes,
    /// gloves): skin right under it is hidden.
    pub covers: bool,
    /// Clothing layer: 1 = worn under a jacket or coat (top, bottom, one
    /// piece), 2 = the jacket or coat. Layer 1 is hidden where layer 2
    /// covers it.
    pub layer: u8,
    /// A shoe with a heel (name token `sh`, `mh` or `hh`; flat ones have
    /// `fh`): the feet are posed into it.
    pub heel: bool,
    /// Footwear (`slot == "feet"`): used to clamp footwear-sourced cross-layer
    /// hide masks on non-skin garments to the footwear top rim.
    pub feet: bool,
    /// State-level rig-preset hashes (`PropertyTags` key `0x179c8d5c`).
    pub rig_presets: Vec<u32>,
    /// Auxiliary rig/deform asset GUIDs (`Asset.b70a22c1` key `0x46e1a048`).
    pub rig_asset_guids: Vec<u64>,
    /// Heads: the painted hair layers of the outfit's hair items.
    pub under: Vec<UnderPaint>,
    /// The layer the item's vertex regions belong to (upper body skin
    /// `b4d9d470`, lower body skin `e0622b84`, …); 0 when not known.
    pub region_layer: u32,
    /// The item's hide masks: layer -> 256-bit region set (hex).
    pub hides: Vec<(u32, String)>,
    /// The item's second mask list (`hides_sub`): layer, key (1 to 3), mask.
    pub hides_sub: Vec<(u32, u32, String)>,
    /// Heads and body skin: the decorations (tattoos, makeup, body marks)
    /// the outfit bakes into the colour texture (`peddeco` names).
    pub decorations: Vec<u32>,
    /// The outfit's skin tone (`peddeco::SKIN_TONE_TAG` name; 0: none),
    /// which head makeup and Mode 4/5 skin-overlay chromophore shifts start from.
    pub skin_tone: u32,
    /// Body skin zone (`0` = head, `1` = upper body + nipples, `2` = lower body + genitals).
    pub skin_zone: Option<u8>,
    /// Retail ped skin overlays (`skinoverlay`) to bake onto this part's skin.
    pub skin_overlays: Vec<sixng_core::skinoverlay::OverlayLayer>,
}

/// The strand count rule of a piece from its hair LOD preset (a record of the parsed presets) and the first
/// ramp of its parameter set, whose mean width the game takes: Thickness x its curve at 16 samples.
/// Fallback per-strand material parameters for garment fur when the game's
/// strand material tables (`hair_tables.json`) are unavailable (e.g. non-TOC
/// installs) or do not contain a parameter set for the groom.
/// Emits camera-facing rough, backlit fur strands (`0.24..=0.42 mm`, `0.36 mm`
/// default width with tip taper, `lit = 2.0`, `thick = 0.0`) aligned with
/// retail fur parameter ramps instead of dropping back to wide flat ribbons.
fn garment_fur_fallback_params(g_width: f32, f: f32) -> [f32; 6] {
    let base_w = if g_width > 0.0 { g_width.clamp(0.00024, 0.00042) } else { 0.00036 };
    let f = f.clamp(0.0, 1.0);
    let taper = if f <= 0.8 { 1.0 } else { (1.0 - (f - 0.8) / 0.2 * 0.85).clamp(0.05, 1.0) };
    [0.78, 1.0, 0.90, base_w * taper, 2.0, 0.0]
}

/// Fallback per-strand material parameters for facial hair (`lashes`, `brows`,
/// `beard`) when `hair_tables.json` is unavailable (e.g. non-TOC installs).
/// Emits camera-facing tapered strands at realistic facial widths (`~0.13 mm`
/// lashes, `~0.16 mm` brows, `~0.20 mm` beard) instead of flat un-ramped
/// ribbons at raw `g.width` (which is `0.60 mm` on lashes).
fn facial_hair_fallback_params(slot: &str, g_width: f32, f: f32) -> Option<[f32; 6]> {
    let (lo, hi, def_w, tip_taper, rough) = match slot {
        "lashes" => (0.00010, 0.00016, 0.00013, 0.15, 0.35),
        "brows" => (0.00012, 0.00020, 0.00016, 0.25, 0.45),
        "beard" => (0.00014, 0.00024, 0.00020, 0.30, 0.50),
        _ => return None,
    };
    let base_w = if g_width > 0.0 { g_width.clamp(lo, hi) } else { def_w };
    let f = f.clamp(0.0, 1.0);
    let taper = if f <= 0.65 { 1.0 } else { (1.0 - (f - 0.65) / 0.35 * (1.0 - tip_taper)).clamp(tip_taper, 1.0) };
    Some([rough, 0.25, rough + 0.15, base_w * taper, 2.0, 1.0])
}

/// Fallback strand LOD rule for ramped garment fur when `hair_tables.json` /
/// `lod_presets` are unavailable (e.g. non-TOC installs). Uses the standard
/// `version = 1` animal/costume fur count rule so non-TOC renders get identical
/// distance thinning, `M.strand.x` width conservation, and `hair_blur`.
fn garment_fur_fallback_lod(g_width: f32, coat: &sixng_core::groom::Coat) -> glb::StrandLod {
    let t = ((0..16)
        .map(|i| garment_fur_fallback_params(g_width, i as f32 / 15.0)[3].max(1e-6))
        .sum::<f32>()
        / 16.0)
        .min(0.0255);
    glb::StrandLod {
        strands: coat.guides.len() as u32,
        stored: coat.stored as u32,
        version: 1,
        t,
        target: 1.5,
        dist_scale: 1.0,
        min_dist: 0.1,
        use_curve: 0.0,
        cutoff: 100.0,
        radius: 0.0,
        shadow_scale: 0.0,
        gi_scale: 0.0,
        gi_cutoff: 100.0,
    }
}

fn strand_lod(lp: &serde_json::Value, ramp: &sixng_core::hairtone::ParamRamp, coat: &sixng_core::groom::Coat) -> Option<glb::StrandLod> {
    let num = |k: &str| lp[k].as_f64().map(|x| x as f32);
    let t = ((0..16).map(|i| (ramp.width * ramp.at(i as f32 / 15.0)[3]).max(1e-6)).sum::<f32>() / 16.0).min(0.0255);
    let version = num("ThicknessCurveVersion")? as u8;
    if version != 1 && version != 2 {
        return None;
    }
    Some(glb::StrandLod { strands: coat.guides.len() as u32, stored: coat.stored as u32, version, t, target: num("TargetThickness")?, dist_scale: num("DistanceScale")?, min_dist: num("MinDistance")?, use_curve: num("UseThicknessCurve")?, cutoff: num("DistanceCutoff").unwrap_or(f32::MAX), radius: 0.0, shadow_scale: num("ShadowLodScale").unwrap_or(1.0), gi_scale: num("GILodScale").unwrap_or(0.0), gi_cutoff: num("GIDistanceCutoff").unwrap_or(f32::MAX) })
}

pub use sixng_core::hairtone::UnderPaint;

/// Paints the hair layers into a skin part's colour texture (head scalp/brows
/// or upper/lower body hair) using [`sixng_core::hairtone::bake_under_rgba`];
/// returns how many were painted.
fn bake_under(m: &mut glb::Model, layers: &[UnderPaint], game: &Path) -> usize {
    if layers.is_empty() {
        return 0;
    }
    let Ok(sets) = glb::uv_sets(&m.path) else { return 0 };
    let mut done = 0;
    for (k, (uv, idx)) in sets.iter().enumerate() {
        let Some((ii, base_uv, uv1_vec)) = m.meshes.get(k).and_then(|me| {
            let mt = m.materials.get(me.material?)?;
            let uv1 = (mt.base_uv == 1).then(|| me.verts.iter().map(|v| v.uv1).collect::<Vec<[f32; 2]>>());
            Some((mt.base?, mt.base_uv, uv1))
        }) else {
            continue;
        };
        let img = &mut m.images[ii];
        if img.bc.is_some() || img.mips.is_empty() {
            continue;
        }
        let uv_base: &[[f32; 2]] = if base_uv == 1 {
            uv1_vec.as_deref().unwrap_or(&uv[0])
        } else {
            &uv[0]
        };
        let (w, h, srgb) = (img.mips[0].0 as usize, img.mips[0].1 as usize, img.srgb);
        let mut px = std::mem::take(&mut img.mips[0].2);
        let painted = sixng_core::hairtone::bake_under_rgba(&mut px, None, w, h, srgb, uv_base, &uv[1], &uv[2], idx, layers, game);
        if painted > 0 {
            for l in layers {
                img.key += &format!("#under{:016x}:{:?}:{:?}", l.layer.mask, l.a.map(|c| (c * 255.0) as u8), l.b.map(|c| (c * 255.0) as u8));
            }
            done += painted;
        }
        img.mips = glb::mip_chain(w as u32, h as u32, px);
    }
    done
}

/// Paints retail ped skin overlays (areolae/nipples, genital pigmentation,
/// freckles, moles, scars) into a skin part's colour (and optional normal)
/// texture using [`sixng_core::skinoverlay::bake_rgba`].
fn bake_skin_overlays(m: &mut glb::Model, layers: &[sixng_core::skinoverlay::OverlayLayer], skin_tone: u32, game: &Path) -> usize {
    if layers.is_empty() {
        return 0;
    }
    let Ok(sets) = glb::uv_sets(&m.path) else { return 0 };
    let base_chromo = sixng_core::skinoverlay::get(game)
        .map(|t| t.chromophore((skin_tone != 0).then_some(skin_tone)))
        .unwrap_or(sixng_core::skinoverlay::DEFAULT_CHROMOPHORE);
    let fp = sixng_core::skinoverlay::fingerprint(layers, base_chromo) as u32;
    let mut done = 0;
    for (k, (uv, idx)) in sets.iter().enumerate() {
        let Some((ii, ni, base_uv, uv1_vec)) = m.meshes.get(k).and_then(|me| {
            let mt = m.materials.get(me.material?)?;
            let uv1 = (mt.base_uv == 1).then(|| me.verts.iter().map(|v| v.uv1).collect::<Vec<[f32; 2]>>());
            Some((mt.base?, mt.normal, mt.base_uv, uv1))
        }) else {
            continue;
        };
        if m.images[ii].bc.is_some() || m.images[ii].mips.is_empty() {
            continue;
        }
        let uv_base: &[[f32; 2]] = if base_uv == 1 {
            uv1_vec.as_deref().unwrap_or(&uv[0])
        } else {
            &uv[0]
        };
        let (w, h, srgb) = (m.images[ii].mips[0].0 as usize, m.images[ii].mips[0].1 as usize, m.images[ii].srgb);
        let mut px = std::mem::take(&mut m.images[ii].mips[0].2);
        let norm_idx = ni.filter(|&n| n != ii && m.images[n].bc.is_none() && !m.images[n].mips.is_empty());
        let mut norm_buf = norm_idx.map(|n| {
            let (nw, nh) = (m.images[n].mips[0].0 as usize, m.images[n].mips[0].1 as usize);
            let raw = std::mem::take(&mut m.images[n].mips[0].2);
            (n, nw, nh, raw.clone(), raw)
        });
        let uv_norm = (base_uv != 0).then_some(uv[0].as_slice());
        let ntarget = norm_buf.as_mut().map(|(_, nw, nh, _, cur)| sixng_core::skinoverlay::NormalTarget { px: cur, w: *nw, h: *nh });
        let painted = sixng_core::skinoverlay::bake_rgba_ex(&mut px, ntarget, w, h, srgb, uv_base, uv_norm, &uv[1], idx, layers, base_chromo, game);
        if painted > 0 {
            m.images[ii].key += &format!("#skinov{fp:08x}");
            done += painted;
        }
        m.images[ii].mips = glb::mip_chain(w as u32, h as u32, px);
        if let Some((n, nw, nh, orig_n, cur_n)) = norm_buf {
            if cur_n != orig_n {
                m.images[n].key += &format!("#skinov{fp:08x}");
            }
            m.images[n].mips = glb::mip_chain(nw as u32, nh as u32, cur_n);
        }
    }
    done
}

/// Extract linear RGBA8 pixels from a `glb::Image` for CPU PBR decoration baking:
/// reads `mips[0]` when uncompressed, else decodes from its PNG path or 16-hex TTPF hash.
fn extract_linear_image(im: &glb::Image, decal: &dyn Fn(u64) -> Option<Arc<sixng_core::peddeco::Image>>) -> Option<sixng_core::peddeco::Image> {
    if im.bc.is_none() && !im.mips.is_empty() {
        let (w, h, ref px) = im.mips[0];
        if !px.is_empty() {
            return Some(sixng_core::peddeco::Image { w, h, rgba: px.clone(), srgb: false });
        }
    }
    let path_str = im.key.split('#').next().unwrap_or(&im.key);
    let p = Path::new(path_str);
    if let Ok(img) = image::open(p) {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        return Some(sixng_core::peddeco::Image { w, h, rgba: rgba.into_raw(), srgb: false });
    }
    let stem = p.file_stem()?.to_str()?;
    let hash = (stem.len() == 16).then(|| u64::from_str_radix(stem, 16).ok()).flatten()?;
    let d = decal(hash)?;
    Some(sixng_core::peddeco::Image { w: d.w, h: d.h, rgba: d.rgba.clone(), srgb: false })
}

/// Paints garment decoration prints (shirt logos, patches, patterns) onto a
/// garment model's base colour, normal (`SV_Target1`), and verified RG
/// metallic/roughness (`SV_Target2`) textures after `colour_part` has baked its
/// fabric/preset colour and metallic/roughness.
fn bake_garment_decorations(m: &mut glb::Model, names: &[u32], game: &Path) -> usize {
    use sixng_core::peddeco;
    if names.is_empty() {
        return 0;
    }
    let Some(cat) = peddeco::get(game) else { return 0 };
    let found: Vec<&peddeco::Decoration> = names.iter().filter_map(|&n| cat.get(n)).collect();
    if found.is_empty() {
        return 0;
    }
    let layers: Vec<(&peddeco::Layer, Option<&peddeco::Layer>)> = found.iter().flat_map(|d| peddeco::masked(&d.layers)).collect();
    if layers.is_empty() {
        return 0;
    }
    let any_normal = layers.iter().any(|(l, _)| l.has_normal_target());
    let any_spec = layers.iter().any(|(l, _)| l.has_spec_target());
    let garment_uv: Vec<Option<usize>> = found
        .iter()
        .flat_map(|d| peddeco::masked(&d.layers).into_iter().map(|(l, _)| (l.record_uv > 0).then_some(l.record_uv as usize)))
        .collect();
    let needs_uv2 = garment_uv.iter().any(|&u| u == Some(2));
    let uv2_sets = if needs_uv2 { glb::uv_sets(&m.path).ok() } else { None };
    let set = sixng_core::ttpf::global(game);
    let cache: Mutex<std::collections::HashMap<u64, Option<Arc<peddeco::Image>>>> = Mutex::new(std::collections::HashMap::new());
    let decal = |h: u64| -> Option<Arc<peddeco::Image>> {
        if let Some(x) = cache.lock().unwrap().get(&h) {
            return x.clone();
        }
        let img = set.get(h).and_then(|(store, tx)| {
            let (data, skipped) = store.data_ex(tx).ok()?;
            let mip = if skipped == 0 { 0 } else { store.best_mip(tx)? };
            let (rgba, w, h) = sixng_core::ttpf::decode_rgba(tx, &data, mip).ok()?;
            Some(Arc::new(peddeco::Image { w, h, rgba, srgb: peddeco::dxgi_is_srgb(tx.dxgi_format) }))
        });
        cache.lock().unwrap().insert(h, img.clone());
        img
    };
    let tag: String = names.iter().map(|n| format!("#gdeco{n:08x}")).collect();
    let mut done = 0usize;
    let mut visited = std::collections::HashSet::new();
    for mi in 0..m.materials.len() {
        let Some(ii) = m.materials[mi].base else { continue };
        if !visited.insert(ii) {
            continue;
        }
        if m.images.get(ii).is_none_or(|im| im.bc.is_some() || im.mips.is_empty()) {
            continue;
        }
        let (w, h, srgb, base_key) = {
            let im = &m.images[ii];
            (im.mips[0].0, im.mips[0].1, im.srgb, im.key.clone())
        };
        let mats: Vec<usize> = (0..m.materials.len()).filter(|&k| m.materials[k].base == Some(ii)).collect();
        let mut raw_maps: std::collections::HashMap<usize, Vec<[([f32; 2], [f32; 2]); 3]>> = std::collections::HashMap::new();
        for &uv_set in garment_uv.iter().flatten() {
            raw_maps.entry(uv_set).or_insert_with(|| {
                let mut tris: Vec<[([f32; 2], [f32; 2]); 3]> = Vec::new();
                if uv_set == 1 {
                    for me in m.meshes.iter().filter(|me| me.material.is_some_and(|k| mats.contains(&k))) {
                        for t in me.indices.chunks_exact(3) {
                            let i = [t[0] as usize, t[1] as usize, t[2] as usize];
                            if i.iter().all(|&k| k < me.verts.len()) {
                                tris.push(std::array::from_fn(|c| (me.verts[i[c]].uv0, me.verts[i[c]].uv1)));
                            }
                        }
                    }
                } else if uv_set == 2 {
                    if let Some(sets) = &uv2_sets {
                        for (k, _me) in m.meshes.iter().enumerate().filter(|(_, me)| me.material.is_some_and(|mk| mats.contains(&mk))) {
                            let Some((uvs, idx)) = sets.get(k) else { continue };
                            let (u0, u2) = (&uvs[0], &uvs[1]);
                            if u0.is_empty() || u2.is_empty() {
                                continue;
                            }
                            for t in idx.chunks_exact(3) {
                                let i = [t[0] as usize, t[1] as usize, t[2] as usize];
                                if i.iter().all(|&j| j < u0.len() && j < u2.len()) {
                                    tris.push(std::array::from_fn(|c| (u0[i[c]], u2[i[c]])));
                                }
                            }
                        }
                    }
                }
                tris
            });
        }
        let udim_unfold = raw_maps.values().any(|t| peddeco::has_negative_u_udim(t));
        let (bw, bh) = if udim_unfold { (w * 2, h) } else { (w, h) };
        let mut part_maps: std::collections::HashMap<usize, peddeco::UvMap> = std::collections::HashMap::new();
        for (uv_set, mut tris) in raw_maps {
            if udim_unfold {
                for tri in &mut tris {
                    for (uv0, _) in tri.iter_mut() {
                        uv0[0] = peddeco::unfold_udim_u(uv0[0]);
                    }
                }
            }
            let at_tris: Vec<[[f32; 2]; 3]> = tris.iter().map(|tri| [tri[0].0, tri[1].0, tri[2].0]).collect();
            let mut map = peddeco::UvMap::new(bw as usize, bh as usize, &tris);
            map.dilate_gutters(&at_tris, 8);
            part_maps.insert(uv_set, map);
        }
        let empty = peddeco::UvMap { w: bw as usize, h: bh as usize, uv: vec![None; (bw as usize) * (bh as usize)] };
        let per_uv: Vec<peddeco::LayerUv> = garment_uv
            .iter()
            .map(|g| match g {
                Some(s) => peddeco::LayerUv::MappedRecord(part_maps.get(s).unwrap_or(&empty)),
                None => peddeco::LayerUv::Space,
            })
            .collect();
        let caps: Vec<Option<&[u8]>> = vec![None; layers.len()];
        let mut nrm_synthesized = false;
        let mut nrm_img = if any_normal || (udim_unfold && m.materials[mi].normal.is_some()) {
            m.materials[mi]
                .normal
                .and_then(|ni| m.images.get(ni))
                .and_then(|im| extract_linear_image(im, &decal))
                .map(|im| if udim_unfold { peddeco::tile_image_2x_wide(&im) } else { im })
                .or_else(|| {
                    if !any_normal {
                        return None;
                    }
                    nrm_synthesized = true;
                    let mut rgba = vec![0u8; (bw as usize) * (bh as usize) * 4];
                    for px in rgba.chunks_exact_mut(4) {
                        px.copy_from_slice(&[128, 128, 255, 255]);
                    }
                    Some(peddeco::Image { w: bw, h: bh, rgba, srgb: false })
                })
        } else {
            None
        };
        let mut mr_synthesized = false;
        let mut mr_img = if any_spec || (udim_unfold && m.materials[mi].verified_rg_pbr && m.materials[mi].packed.is_some()) {
            let existing = if m.materials[mi].verified_rg_pbr {
                m.materials[mi].packed.and_then(|pi| m.images.get(pi)).and_then(|im| {
                    if im.bc.is_none() && !im.mips.is_empty() && !im.mips[0].2.is_empty() {
                        let (mw, mh, ref px) = im.mips[0];
                        let base_mr = peddeco::Image { w: mw, h: mh, rgba: crate::fabric::verified_rg_to_gltf_mr(px), srgb: false };
                        Some(if udim_unfold { peddeco::tile_image_2x_wide(&base_mr) } else { base_mr })
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            existing.or_else(|| {
                if !any_spec {
                    return None;
                }
                mr_synthesized = true;
                let mut rgba = vec![0u8; (bw as usize) * (bh as usize) * 4];
                for px in rgba.chunks_exact_mut(4) {
                    px.copy_from_slice(&[255, 217, 0, 255]);
                }
                Some(peddeco::Image { w: bw, h: bh, rgba, srgb: false })
            })
        } else {
            None
        };
        let px = std::mem::take(&mut m.images[ii].mips[0].2);
        let base_in = peddeco::Image { w, h, rgba: px, srgb };
        let mut buf = if udim_unfold { peddeco::tile_image_2x_wide(&base_in) } else { base_in };
        let stats = peddeco::bake_pbr_mapped(
            &mut buf,
            peddeco::PbrTargets {
                overlay: None,
                normal: nrm_img.as_mut(),
                spec: mr_img.as_mut().map(peddeco::SpecTarget::GltfMetallicRoughness),
                spec2: None,
            },
            &layers,
            &caps,
            &per_uv,
            &decal,
            None,
            peddeco::Space::Part,
        );
        m.images[ii].mips = glb::mip_chain(buf.w, buf.h, buf.rgba);
        m.images[ii].key += &tag;
        if udim_unfold {
            m.images[ii].key += "#udim2";
            for me in m.meshes.iter_mut().filter(|me| me.material.is_some_and(|k| mats.contains(&k))) {
                for v in &mut me.verts {
                    v.uv0[0] = peddeco::unfold_udim_u(v.uv0[0]);
                }
            }
        }
        if stats.normal_layers > 0 || (udim_unfold && !nrm_synthesized) {
            if let Some(nrm) = nrm_img {
                let changed = !nrm_synthesized || nrm.rgba.chunks_exact(4).any(|p| p[0] != 128 || p[1] != 128 || p[2] != 255);
                if changed {
                    m.images.push(glb::Image { key: format!("{base_key}{tag}#nrm"), mips: glb::mip_chain(nrm.w, nrm.h, nrm.rgba), srgb: false, bc: None });
                    let ni = m.images.len() - 1;
                    for &k in &mats {
                        m.materials[k].normal = Some(ni);
                    }
                }
            }
        }
        if stats.spec_layers > 0 || (udim_unfold && !mr_synthesized) {
            if let Some(mut mr) = mr_img {
                let changed = !mr_synthesized || mr.rgba.chunks_exact(4).any(|p| p[1] != 217 || p[2] != 0);
                if changed {
                    crate::fabric::gltf_mr_to_verified_rg(&mut mr.rgba);
                    m.images.push(glb::Image { key: format!("{base_key}{tag}#mr"), mips: glb::mip_chain(mr.w, mr.h, mr.rgba), srgb: false, bc: None });
                    let pi = m.images.len() - 1;
                    for &k in &mats {
                        m.materials[k].packed = Some(pi);
                        m.materials[k].verified_rg_pbr = true;
                        m.materials[k].occlusion_only = false;
                        m.materials[k].mr = None;
                    }
                }
            }
        }
        done += 1;
    }
    done
}

/// A finished load, tagged with the request it answers.
type Pending = Arc<Mutex<Option<(u64, Result<Loaded, String>)>>>;

/// Face variant the viewer exports ped heads with (`ExportOptions::head_skin`).
pub static HEAD_SKIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Coat variation the viewer exports animal parts with (`ExportOptions::animal_coat`).
pub static ANIMAL_COAT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Body shape: one value per control of `bodyshape::CONTROLS`, in its order
/// (12 `gcweight*` -1..1, 12 `gcmuscle*` 0..1, `gcbutt` 0..1, `gcbreasts`
/// -1..1), for the game's body-shape rig on the shared skeleton
/// (`ExportOptions::body_shape`).
pub type BodyShape = [f32; sixng_core::bodyshape::CONTROLS.len()];
/// The neutral body shape (every control 0).
pub const NEUTRAL_BODY: BodyShape = [0.0; sixng_core::bodyshape::CONTROLS.len()];
/// Index of `gcbutt` and `gcbreasts` in a `BodyShape`.
const BODY_BUTT: usize = 24;
const BODY_BREASTS: usize = 25;
/// First of the further shape controls (breast height and spacing, chest
/// height, cleavage, hips, belly roundness, head scale, biceps, triceps),
/// shown under "Shape details".
const BODY_DETAILS: usize = 26;

/// Key identifying a character outfit's resolved hair set so reopening the
/// same character after indexing `texture_users` (when fallback own-parts hair
/// upgrades to the full outfit's hair/brows/lashes) refreshes `Hair::selected`,
/// while body-slider or part reloads of the same outfit keep user toggles.
pub(crate) fn hair_picks_key(prefix: &str, picks: &[HairPick]) -> String {
    use std::fmt::Write;
    let mut key = prefix.to_string();
    if picks.is_empty() {
        key.push_str("#none");
    } else {
        for h in picks {
            let _ = write!(&mut key, "#{}={}:{}", h.slot, h.placeholder, h.grooms.len());
        }
    }
    key
}

pub(crate) fn hair_look_key(look: &LookInfo) -> String {
    hair_picks_key(&format!("{}#{}", look.model, look.current), &look.hair)
}

/// Digest of active body shape, standalone variation label, and garment surface
/// albedo samples so switching `Variation:` or dragging `Body shape` sliders
/// invalidates `Hair::want_key()` and rebuilds colored garment fur immediately.
pub(crate) fn garment_surface_key(
    shape: &BodyShape,
    variant_label: Option<&str>,
    garment_skins: &HashMap<String, GarmentSurface>,
) -> u64 {
    let mut h = body_shape_hash(shape) ^ 0x9e37_79b9_7f4a_7c15;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    if let Some(lbl) = variant_label {
        mix(&mut h, b"var:");
        mix(&mut h, lbl.as_bytes());
    }
    let mut names: Vec<&String> = garment_skins.keys().collect();
    names.sort();
    for name in names {
        mix(&mut h, name.as_bytes());
        let gs = &garment_skins[name];
        mix(&mut h, &(gs.samples.len() as u64).to_le_bytes());
        let step = (gs.samples.len() / 32).max(1);
        for &(p, c) in gs.samples.iter().step_by(step).take(32) {
            for f in p {
                mix(&mut h, &f.to_bits().to_le_bytes());
            }
            mix(&mut h, &c);
        }
        mix(&mut h, &(gs.uv_surfaces.len() as u64).to_le_bytes());
        for ut in &gs.uv_surfaces {
            mix(&mut h, &ut.w.to_le_bytes());
            mix(&mut h, &ut.h.to_le_bytes());
            for f in ut.factor {
                mix(&mut h, &f.to_bits().to_le_bytes());
            }
            if !ut.rgba.is_empty() {
                let n = ut.rgba.len();
                let idxs = [0usize, n / 4, n / 2, (n * 3) / 4, n - 1];
                for i in idxs {
                    mix(&mut h, &[ut.rgba[i]]);
                }
            }
        }
    }
    h
}

/// Human-readable explanation when a character's full outfit list could not be
/// loaded and the viewer fell back to its own parts (often head + hair only).
pub(crate) fn outfit_fallback_hint(outfit_err: &str) -> String {
    if outfit_err.contains("texture-users") || outfit_err.contains("texture_users") {
        "Full character outfits need the texture-users index first: open the Textures tab → Build index (or Settings → Run setup again), then reopen this character. Showing this character's own parts only.".to_string()
    } else {
        let reason = outfit_err.strip_prefix("not used: ").unwrap_or(outfit_err);
        format!("Full outfits could not be loaded ({reason}). Showing this character's own parts only.")
    }
}

/// A body shape as `--body-shape` takes it: every control, `name=value`,
/// comma separated.
pub(crate) fn body_shape_spec(shape: &BodyShape) -> String {
    sixng_core::bodyshape::CONTROLS.iter().zip(shape).map(|(c, v)| format!("{}={v}", c.0)).collect::<Vec<_>>().join(",")
}

/// Slider label of a shape control (`gcbreastheight` -> `breast height`).
fn detail_label(name: &str) -> String {
    let n = name.trim_start_matches("gc").trim_start_matches('_');
    for (a, b) in [("breastheight", "breast height"), ("breastspacing", "breast spacing"), ("chestheight", "chest height"), ("bellyround", "belly roundness"), ("hipwidth", "hip width"), ("hipheight", "hip height"), ("headscale", "head scale"), ("musclebiceps", "biceps"), ("muscletriceps", "triceps"), ("plasticbreasts", "plastic breasts")] {
        if n == a {
            return b.to_string();
        }
    }
    n.to_string()
}
/// Body shape the viewer exports outfit parts with.
pub static BODY_SHAPE: Mutex<BodyShape> = Mutex::new(NEUTRAL_BODY);
/// Set by `--body`: outfits keep that shape instead of their preset.
static BODY_PINNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The outfit whose preset was applied last (query up to the look, and whether
/// its preset was readable), so a reload of the same outfit keeps the sliders
/// once loaded, while indexing `anim.rpf` mid-session still applies the preset
/// on the next reload.
static BODY_PRESET_FOR: Mutex<(String, bool)> = Mutex::new((String::new(), false));

/// The `--body-shape` spec of a shape (non-zero controls only).
pub fn body_spec(s: &BodyShape) -> String {
    sixng_core::bodyshape::CONTROLS.iter().zip(s).filter(|(_, v)| **v != 0.0).map(|(c, v)| format!("{}={v}", c.0)).collect::<Vec<_>>().join(",")
}

/// A shape from control values (`bodyshape::parse_spec`, `preset_controls`).
pub fn body_from(controls: &[(String, f32)]) -> BodyShape {
    let mut s = NEUTRAL_BODY;
    for (n, v) in controls {
        // Controls past the slider set (CONTROLS may grow) have no slot here.
        if let Some(slot) = sixng_core::bodyshape::CONTROLS.iter().position(|c| c.0 == n).and_then(|k| s.get_mut(k)) {
            *slot = *v;
        }
    }
    s
}

/// The game's shape for an outfit's body-shape preset (its preset items, or
/// its profile word; neutral when the outfit has none; `None` when the
/// preset cannot be read).
fn preset_shape(game: &Path, tag: Option<&str>, items: &[String]) -> Option<BodyShape> {
    match sixng_core::bodyshape::outfit_preset(game, tag, items) {
        None => Some(NEUTRAL_BODY),
        Some(r) => r.ok().map(|c| body_from(&c)),
    }
}

/// All named retail body-shape presets dynamically loaded from `common.rpf`'s
/// body-type XML, formatted for the Character panel dropdown.
fn retail_body_presets(game: &Path) -> Vec<(String, BodyShape)> {
    sixng_core::bodyshape::list_presets(game)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, c)| (sixng_core::bodyshape::preset_display_name(&k), body_from(&c)))
        .collect()
}

fn body_shape_approx_eq(a: &BodyShape, b: &BodyShape) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
}

/// Label for the Character panel's body-shape Preset dropdown matching `shape`.
pub(crate) fn active_body_preset_label(shape: &BodyShape, game_preset: Option<&BodyShape>, presets: &[(String, BodyShape)]) -> String {
    if let Some(gp) = game_preset {
        if body_shape_approx_eq(shape, gp) {
            return "Game preset".to_string();
        }
    }
    if body_shape_approx_eq(shape, &NEUTRAL_BODY) {
        return "Neutral (0)".to_string();
    }
    if let Some((label, _)) = presets.iter().find(|(_, s)| body_shape_approx_eq(shape, s)) {
        return label.clone();
    }
    "Custom".to_string()
}
/// Last head exported for the viewer: (variant, variant count, source).
static HEAD_SKIN_SEEN: Mutex<Option<(usize, usize, String)>> = Mutex::new(None);
/// Last animal loaded in the viewer: (root name, coat index, usable coat count).
static ANIMAL_COAT_SEEN: Mutex<Option<(String, usize, usize)>> = Mutex::new(None);
/// Animal root currently bound to `ANIMAL_COAT` (switching animals resets `ANIMAL_COAT` to 0).
static ANIMAL_COAT_ROOT: Mutex<String> = Mutex::new(String::new());

#[derive(Default, Clone)]
pub struct Automation {
    pub screenshot: Option<PathBuf>,
    pub exit: bool,
    pub frames: u32,
    pub ui_shot: Option<PathBuf>,
    /// Model to open once the first one is shown (`--then`, tests switching).
    pub then: Option<String>,
    /// `--find-hair`: fit grooms to the model and show the run with the
    /// most strands (tests "Find grooms on this model").
    pub find_hair: bool,
    /// `--export-hair`: export the shown grooms once they are loaded
    /// (tests the Hair panel's export button).
    pub export_hair: bool,
    /// `--hair-style TEXT`: also show the character's hair entries whose
    /// placeholder name contains this.
    pub hair_style: Option<String>,
    /// `--hair-width MM` for a character's own hair.
    pub hair_width: Option<f32>,
    /// `--hair-colour r,g,b`: one colour for a character's hair in place of
    /// its stored colours.
    pub hair_colour: Option<[f32; 3]>,
    /// `--hair-pieces "brows:r,g,b;lashes:r,g,b"`: own colours for some of
    /// a character's hair pieces.
    pub hair_pieces: Vec<(String, [f32; 3])>,
}

/// Shared-wheel scale per unit of the car's wheelScale. Every shared rim
/// model has radius 0.5 and wheelScale reads as the rim radius in metres
/// (0.217 on a BMX = 20 inch wheel, 0.303 on a cruiser bicycle, 0.25 / 0.22
/// on a dirt bike = 21 / 18 inch), so the rim is scaled by wheelScale / 0.5.
/// The tyre is scaled with it; the game shapes it through the wheel's own
/// bones (rim_scale, wheel_width_mover, tyre_profile), which is not decoded.
pub const WHEEL_FACTOR: f32 = 2.0;

pub struct ModelView {
    pub query: String,
    pub status: String,
    pending: Pending,
    /// Number of the newest load request: a load that finishes after a
    /// newer one was requested is dropped, so the viewport never shows an
    /// older model under the newer name.
    load_gen: Arc<std::sync::atomic::AtomicU64>,
    loading: bool,
    pub loaded: Option<Loaded>,
    gpu: Option<GpuModel>,
    pub renderer: Option<Renderer3D>,
    pub cam: Camera,
    pub look: Look,
    pub tod: f32,
    /// Weather type id for the game's lighting (`sixng_core::daylight`);
    /// empty = the viewer's own light set-up.
    pub weather: String,
    /// The game's lighting for `weather` has been applied to `look`.
    daylight_applied: bool,
    pub show_skeleton: bool,
    pub show_normals: bool,
    /// Depth-bias decal-bucket materials (off = raw z-fighting, for comparison).
    pub decal_bias: bool,
    pub joint_labels: bool,
    pub wheel_spin: f32,
    pub door_open: f32,
    /// Convertibles: how far the roof is folded, 0 = up, 1 = stowed (the
    /// position in the car's `va_<model>/roof` clip).
    pub roof_fold: f32,
    /// Convertibles without that clip: hide the soft top.
    pub roof_down: bool,
    /// The loaded model's roof clip (model path it was read for, the clip).
    roof_anim: (PathBuf, Option<glb::Anim>),
    /// Its other clips (a sunroof) and how far each is played, 0..1.
    clips: Vec<glb::Anim>,
    clip_pos: Vec<f32>,
    /// Automation: play every other clip to this position.
    pub clip_pos_all: f32,
    /// Steering: angle of the front wheels in radians (positive = left).
    pub steer: f32,
    /// `steerWheelMult` of the loaded vehicle (1 when it has none).
    steer_mult: f32,
    /// The loaded vehicle's steering lock in radians (`fSteeringLock`), or
    /// a default of 35 degrees with `steer_lock_known` false.
    steer_lock: f32,
    steer_lock_known: bool,
    /// The steering wheel's joint and the axis it turns about (joint space).
    steer_wheel: Option<(usize, Vec3)>,
    /// How hot the brake discs glow, 0 (cold) to 1.
    pub brake_heat: f32,
    /// Suspension ride height offset (metres, positive lifts body / lowers wheels;
    /// initialized from `fSuspensionRaise` in `data.rpf` handling).
    pub suspension_raise: f32,
    /// Wheel camber angle in radians (negative = top of wheel tilted inward).
    pub wheel_camber: f32,
    /// Active rear spoiler / wing deployment, 0 (stowed) to 1 (deployed).
    pub spoiler_deploy: f32,
    /// Windshield wiper arm sweep, 0 (parked) to 1 (full sweep).
    pub wiper_sweep: f32,
    /// Exact retail `LandingGearHandlingData` (`5ed163ea`) open angles
    /// `[front, rear, rear2, rear_mid]` in radians when available.
    gear_door_angles: Option<[f32; 4]>,
    /// Active rear spoiler / wing joints on non-aircraft vehicles: (joint, local +Y lift, local pitch axis).
    spoiler_bones: Vec<(usize, Vec3, Vec3)>,
    /// Windshield wiper joints: (joint, local sweep axis, direction sign).
    wiper_bones: Vec<(usize, Vec3, f32)>,
    /// How far the side windows are rolled down, 0 (up) to 1.
    pub windows_down: f32,
    /// The window movers of the loaded model: joint index, the downward
    /// direction along the glass and a point on its bottom edge, both in
    /// the joint's own space.
    window_movers: Vec<(usize, Vec3, Vec3)>,
    /// Retail vehicle window tint index (`ef71c095`: 0 Stock/Clear .. 4 Pure Black).
    pub window_tint: usize,
    window_tint_applied: Option<(PathBuf, usize)>,
    /// Cached retail license plate & window tint catalog (`af8b78f0` + `ef71c095`).
    plate_catalog: Option<Arc<sixng_core::vehplates::PlateCatalog>>,
    plate_catalog_pending: Arc<Mutex<Option<sixng_core::vehplates::PlateCatalog>>>,
    plate_catalog_loading: bool,
    /// Selected license plate index: 0 = blank/placeholder, 1..=N = `plate_catalog.plates[i - 1]`.
    pub plate_idx: usize,
    /// Custom plate text (empty = deterministic authentic text from plate's `085e175b` format).
    pub plate_text: String,
    plate_applied: Option<(PathBuf, usize, String)>,
    /// A reload asked for by a configuration: its parts with models.
    parts_request: Option<String>,
    /// The paint finish follows the model: a vehicle's own where its export
    /// has one, metallic otherwise (until the user picks one).
    pub finish_auto: bool,
    /// The moving parts of an aircraft among the loaded model's joints.
    air: Vec<AirPart>,
    /// Rotor and propeller speed, 0 (still) to 1; the angle they are at.
    pub rotor_speed: f32,
    rotor_angle: f32,
    /// Control surfaces in radians: flaps and air brakes out, ailerons,
    /// elevators and rudder either way.
    pub flaps: f32,
    pub ailerons: f32,
    pub elevators: f32,
    pub rudder: f32,
    pub airbrakes: f32,
    /// Retractable landing gear: legs and doors, and how far it is up (0 to 1).
    gear: Vec<GearPart>,
    pub gear_up: f32,
    /// The chosen configuration's key (its part colours), and what the
    /// loaded model's vertices currently show: (model file, look index).
    part_look_want: Option<String>,
    /// Automation: the configuration to choose when a vehicle's data is applied (0-based).
    pub cfg_request: Option<usize>,
    part_look_done: Option<(PathBuf, usize)>,
    /// The part colours on show (256 x RGBA, by part id), for the fitted
    /// wheels: a rim's and a tyre's vertices carry part ids of the vehicle.
    part_look_table: Option<Arc<Vec<[u8; 4]>>>,
    /// `--random-parts <seed>`: pick random parts once after the load.
    pub random_parts_once: bool,
    pub random_parts_seed: u64,
    /// The material palette of the loaded vehicle (its file, RGBA rows of
    /// 128) and the look whose rows the model's part materials carry.
    part_palette: Option<(PathBuf, Arc<Vec<u8>>)>,
    /// model, look and the configuration whose wear levels the image holds
    part_ramp_done: Option<(PathBuf, usize, String, u8)>,
    /// Stickers the user placed on the loaded vehicle (custom liveries).
    pub livery: crate::livery::State,
    /// The part colours the uploaded wheels were coloured with.
    wheel_look: Option<Arc<Vec<[u8; 4]>>>,
    /// Vehicle lamps that are on.
    pub lamps: Lamps,
    /// The loaded model has lamp bones.
    has_lamps: bool,
    /// The siren sound on loop (the user's choice among the game's).
    pub siren_sound: crate::siren_sound::SirenSound,
    /// On-demand per-vehicle horn sound resolved from `audio.rpf` (`cls=113`).
    pub horn_sound: crate::siren_sound::HornSound,
    /// The siren pattern playing: 0 off, n the nth of `sirens`.
    pub siren: usize,
    /// The siren patterns of the loaded vehicle that reach its bones.
    sirens: Vec<Siren>,
    /// Decoded light-animation waveform atlases (`texture64` -> atlas, None
    /// when unavailable) and the ids currently decoding on a worker thread.
    light_anims: Arc<Mutex<HashMap<u64, Option<Arc<sixng_core::vehlights::LightAnimTex>>>>>,
    light_anims_loading: std::collections::HashSet<u64>,
    /// The loaded vehicle's light patterns and the names the configuration
    /// on show links.
    veh_lights: Option<Arc<crate::vehicle_db::Lights>>,
    cfg_patterns: Vec<String>,
    siren_dirty: bool,
    /// Per joint of the loaded model: the colour of its lamp's light set
    /// (largest channel 1), where the vehicle data has one.
    lamp_rgb: Vec<Option<[f32; 3]>>,
    /// Whether Model Viewer currently has active vehicle local lights / coronas
    /// uploaded to [`Renderer3D`], so turning lamps off clears them once.
    veh_lights_active: bool,
    /// Bonnet and boot opening (radians at the hinge).
    pub bonnet_open: f32,
    pub boot_open: f32,
    /// Hinged panels of the loaded model: joint index -> (0 = door, 1 =
    /// bonnet, 2 = boot; rotation axis; sign that swings it open). A sliding
    /// door is 3, with its whole travel in the bone's own space in place of
    /// the axis.
    hinges: HashMap<usize, (u8, Vec3, f32)>,
    /// Doors, side windows, bonnet and boot left shut whatever their slider
    /// says (the tick boxes under the sliders), by bone name in lower case.
    /// Kept from one vehicle to the next.
    pub panels_off: std::collections::HashSet<String>,
    /// What the configuration's parts without a model change on the wheels:
    /// [out from the centre line, tyre width], each per axle (front, rear).
    wheel_fit_cfg: [[f32; 2]; 2],
    /// `--fit-parts <hex,hex>`: part options (archive offsets) to fit once
    /// after the load, in place of the configuration's.
    pub fit_parts_once: Option<String>,
    /// Struts and rods between a hinged panel and the body: (bone, the
    /// bone it aims at).
    aims: Vec<(usize, usize)>,
    /// Brake disc and caliper models at the wheels.
    /// (turns with the wheel, on the front / rear axle, model)
    brakes: Vec<(bool, [bool; 2], GpuModel)>,
    brake_pending: Arc<Mutex<Option<Vec<(bool, [bool; 2], Loaded)>>>>,
    brake_key: String,
    brake_loading: bool,
    veh_brake: sixng_core::vehexport::AxleBrakes,
    /// The rim light ring per axle (`lights_rims` parts), by model name.
    veh_rim_light: [Option<String>; 2],
    pub paint_on: bool,
    /// Side-panel controls that apply to the loaded model, keyed by (GLB path, triangles).
    caps: Option<(PathBuf, usize, Caps)>,
    pub material_sel: Option<usize>,
    pub auto: Automation,
    frames_since_load: u32,
    pub indexes: Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    pub game: String,
    pub work: String,
    /// Export destination folder (synced from Settings -> Export folder).
    pub out: String,
    /// Include Wavefront `.obj` + `.mtl` when clicking Export in Model Viewer.
    pub export_obj: bool,
    /// Also save original unbaked mip-0 source textures into `raw_textures/`
    /// beside the exported model (`--raw-textures`).
    pub export_raw_textures: bool,
    /// Write PNG textures when queueing GUI model exports (`--tex png` / `both`).
    pub export_tex_png: bool,
    /// Also write lossless native DX10 `.dds` textures when queueing GUI model exports (`--tex dds` / `both`).
    pub export_tex_dds: bool,
    /// Minimum target resolution for baked diffuse/normal/MR/decal/overlay textures on export
    /// (`0` = `Auto`, or `1024`/`2048`/`4096`/`8192` -> `--bake-res 1k|2k|4k|8k`).
    pub export_bake_res: u32,
    /// Target skeleton mode for character outfit exports (`sixng outfit --rig`).
    pub export_rig_mode: sixng_core::outfit::RigMode,
    /// Also export companion `.cloth.glb` (`--cloth`: garment Verlet cloth
    /// surfaces, pin weights, constraints, and bone-attached collision hulls).
    pub export_cloth: bool,
    /// Also export companion `.hair.abc` (`--hair-abc`: Unreal Engine 5 /
    /// MetaHuman Groom v1.5 Alembic Ogawa archive for hair, beard, brows & lashes).
    pub export_hair_abc: bool,
    /// Set when the user clicks Export in the Model Viewer toolbar; drained into `App.jobs`.
    pub export_request: Option<(String, Vec<String>)>,
    /// Cached pretty-printed `model.json` preview for the currently loaded model
    /// (`(loaded_source, formatted_json)`), populated lazily when `"model.json"` is expanded.
    model_json_cache: std::cell::RefCell<Option<(String, String)>>,
    pub size: [u32; 2],
    last_shot: Option<String>,
    /// Frames summed for an averaged screenshot (count, linear sums).
    shot_acc: (u32, Vec<f32>),
    pub zoom_after_load: Option<f32>,
    keep_cam_once: bool,
    /// Head bone matrix the hair models were last placed with, and how many.
    hair_head: HairHeadCache,
    /// Animation clip for the character shown (`anim.rpf`): what is asked
    /// for (`<dictionary>/<clip>`), what is loaded, and the playback state.
    pub ped_clip: PedClip,
    /// Animals: the clip dictionaries of the species shown (root name, the
    /// names), from the cached dictionary list.
    clip_picker: crate::clip_picker::ClipPicker,
    /// Pose of the character shown (degrees), see `PedPose`.
    pub ped_pose: PedPose,
    /// Body shape of the character shown (`BODY_SHAPE` when it was loaded).
    body_shape_shown: BodyShape,
    /// Face expression: the shape keys (morph targets) of the meshes shown,
    /// by name, with the weight set in the panel; and the weights the GPU
    /// vertices were last built with.
    expr: Vec<(String, f32)>,
    expr_shown: Vec<f32>,
    expr_filter: String,
    /// Weights to set on the next model that has them (`--expr`).
    pub expr_auto: Vec<(String, f32)>,
    pub wheels_on: bool,
    pub wheel_rim: String,
    /// Rim colour (linear). The game sets it per vehicle at runtime and no
    /// decoded table holds it, so it starts as a plain alloy.
    pub rim_colour: [f32; 3],
    rim_applied: [f32; 3],
    /// Material names of the loaded wheel models (rim, tyre).
    wheel_mats: Vec<Vec<String>>,
    /// The loaded wheel models and their vertex positions as loaded: the
    /// rim size is baked into the vertices before upload.
    wheel_src: Vec<Loaded>,
    wheel_orig: Vec<Vec<Vec<[f32; 3]>>>,
    /// Rim radius / tyre radius the wheels are shaped to; 0 = as modelled.
    pub rim_ratio: f32,
    /// Take the rim size from the configuration's wheel fitment record.
    pub rim_auto: bool,
    /// The loaded vehicle's wheelScale / wheelScaleRear as stored.
    veh_wheel_scale: Option<(f32, f32)>,
    rim_baked: f32,
    pub wheel_tyre: String,
    pub wheel_scale: f32,
    pub wheel_scale_rear: f32,
    /// Size the shared wheels from the car's wheelScale (WHEEL_FACTOR x).
    pub wheel_auto: bool,
    pub vehicles: crate::vehicle_db::VehicleDb,
    /// Model the vehicle data was applied to, and the chosen configuration.
    veh_applied: String,
    /// A helicopter on skids (see `vehicle_ui`): no shared wheels are fitted.
    veh_no_wheels: bool,
    /// Bounding boxes of the loaded wheel models (rim, tyre).
    wheel_boxes: Vec<[[f32; 3]; 2]>,
    /// Height of the lowest point of the fitted wheels (None without wheels).
    wheel_floor: Option<f32>,
    /// Width factor per wheel mount (two-wheelers), and what it was made for.
    /// and the arch-fit factor on the whole wheel: [width, fit].
    wheel_xs: (String, Vec<[f32; 2]>),
    pub veh_cfg: Option<usize>,
    /// Last applied configuration index for the current vehicle, retained when
    /// the user customizes paint or parts (`veh_cfg = None`) so exports still
    /// build on top of that base configuration.
    veh_last_cfg: usize,
    /// Pending preset `44cc9d8c` wraps and `86cdf3df` stickers queued by
    /// `apply_config`, applied in `sync_livery` once the vehicle (and any
    /// requested config parts) finish loading, unless the user has a saved or
    /// manually edited livery.
    pending_preset_stickers: Option<(String, Vec<sixng_core::vehstickers::WrapSpec>, Vec<crate::vehicle_db::PresetSticker>)>,
    /// Snapshot of stickers last auto-applied from a configuration preset so
    /// switching configs cleanly swaps them without clobbering user edits.
    preset_stickers_applied: Vec<crate::livery::Sticker>,
    /// Finished wheel loads, each with the rim|tyre key it was asked for:
    /// only the one for the current key is used (an older request can
    /// finish after a newer one was made).
    wheel_pending: Arc<Mutex<Vec<(String, Result<Vec<Loaded>, String>)>>>,
    wheel_key: String,
    wheels: Vec<GpuModel>,
    wheel_loading: bool,
    pub picker: crate::model_picker::ModelPicker,
    /// Set when the user asks to open a material's texture in the Textures tab.
    pub view_texture: Option<u64>,
    /// Set when the user asks for a character's cutscenes (outfit prefix).
    pub open_scenes: Option<String>,
    pub show_picker: bool,
    /// Opt-in pure-WGSL 2× frame generation (`framegen.rs`).
    pub frame_gen: crate::framegen::FrameGenMode,
    /// Render the game's timecycle sky dome, volumetric clouds, and 6-face IBL
    /// (`atmo.rs`) inside Model Viewer (auto-enabled when a game weather is chosen).
    pub game_sky: bool,
    /// Enable hardware ray-traced shadows, ground shadows, self-reflection
    /// occlusion, and hemisphere AO in Model Viewer (`gpu_rt.rs`).
    pub rt_lighting: bool,
    pub hair: Hair,
    /// Async reverse ped-usage lookup for the currently loaded non-outfit drawable.
    drawable_ped_users_key: Option<String>,
    drawable_ped_users: Option<Result<Vec<sixng_core::pedlook::PedUser>, String>>,
    drawable_ped_users_slot: PedUsersSlot<String>,
    drawable_ped_users_show_all: bool,
    /// Async deduplicated wardrobe variations (`skins`, `tint`, `preset`, `colour`,
    /// `tex_remap`, `decorations`) for the currently loaded standalone clothing/accessory drawable.
    drawable_variants_key: Option<String>,
    drawable_variants: Option<Result<sixng_core::pedlook::DrawableVariantSet, String>>,
    drawable_variants_slot: Arc<Mutex<Option<(String, Result<sixng_core::pedlook::DrawableVariantSet, String>)>>>,
    /// Active standalone variation index (`None` = Default, `Some(i)` = `variants[i]`).
    drawable_variant_pick: Option<usize>,
    /// Active standalone variation styling override (`(label, PartFx)`), cleared when opening a different model.
    standalone_fx: Option<(String, PartFx)>,
    /// Async reverse ped-usage lookup for the currently selected grooms in `hair_ui`.
    groom_ped_users_key: Vec<u64>,
    groom_ped_users: Option<Result<Vec<sixng_core::pedlook::PedUser>, String>>,
    groom_ped_users_slot: PedUsersSlot<Vec<u64>>,
    groom_ped_users_show_all: bool,
}

pub(crate) type PedUsersSlot<K> = Arc<Mutex<Option<(K, Result<Vec<sixng_core::pedlook::PedUser>, String>)>>>;

/// Compact dropdown label for a character export [`sixng_core::outfit::RigMode`].
pub(crate) fn rig_mode_label(mode: sixng_core::outfit::RigMode) -> &'static str {
    match mode {
        sixng_core::outfit::RigMode::Native => "Native",
        sixng_core::outfit::RigMode::Clean => "Clean (no clutter)",
        sixng_core::outfit::RigMode::BakedHelpers => "Baked + helpers",
        sixng_core::outfit::RigMode::Simple => "Simple SKEL",
    }
}

/// Tooltip explaining each character export [`sixng_core::outfit::RigMode`].
pub(crate) fn rig_mode_hover(mode: sixng_core::outfit::RigMode) -> &'static str {
    match mode {
        sixng_core::outfit::RigMode::Native => {
            "Full native RAGE skeleton (`SKEL_*`, `BM_*`, `GM_*`, `MH_*`, `RB_*`, `FACIAL_*`).\nTip: in Blender's glTF importer, set Armature -> Bone Dir to Temperance or Blender for visually connected bones."
        }
        sixng_core::outfit::RigMode::Clean => {
            "Export with `--rig clean`: keeps the full native deform/morph skeleton (`SKEL_*`, `BM_*`, `GM_*`, `MH_*`, `RB_*`, `FB_*`, `SEC_*`, `EarRig_*`, `EarJaw_*`, `FACIAL_*`, plus skinned accessory bones) without baking geometry, pruning only zero-weight gameplay/camera/holster/IK clutter.\nTip: in Blender's glTF importer, set Armature -> Bone Dir to Temperance or Blender for visually connected bones."
        }
        sixng_core::outfit::RigMode::BakedHelpers => {
            "Export with `--rig helpers`: bakes `BM_*`/`GM_*` body-shape deformation into rest geometry and normalizes bind scales to 1.0 while keeping `SKEL_*`, `MH_*`, `RB_*`, `FB_*`, actively skinned bend-joint `GM_*` volume helpers, and up to 8 weights/vertex (dropping gameplay clutter).\nTip: in Blender's glTF importer, set Armature -> Bone Dir to Temperance or Blender for visually connected bones."
        }
        sixng_core::outfit::RigMode::Simple => {
            "Export with `--rig simple`: bakes body-shape / `BM_*` / `GM_*` into rest-pose geometry and merges all helper bone weights onto a clean ~68-bone `SKEL_*` humanoid skeleton (for Blender Rigify, Mixamo, Unity, Unreal).\nTip: in Blender's glTF importer, set Armature -> Bone Dir to Temperance or Blender for visually connected bones."
        }
    }
}

/// Compact `Rig:` combo box shared by Model Viewer toolbar and Library character export row.
pub(crate) fn rig_mode_combo_ui(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    mode: &mut sixng_core::outfit::RigMode,
) {
    use sixng_core::outfit::RigMode;
    ui.label("Rig:");
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(rig_mode_label(*mode))
        .width(126.0)
        .show_ui(ui, |ui| {
            for choice in [RigMode::Native, RigMode::Clean, RigMode::BakedHelpers, RigMode::Simple] {
                ui.selectable_value(mode, choice, rig_mode_label(choice))
                    .on_hover_text(rig_mode_hover(choice));
            }
        })
        .response
        .on_hover_text(rig_mode_hover(*mode));
}

/// Outfit-only export options (`Rig:`, `+Cloth`, `+Hair .abc`) shared by the
/// Model Viewer export bar and the Library character export row.
pub(crate) fn outfit_export_options_ui(
    ui: &mut egui::Ui,
    id_prefix: &str,
    rig_mode: &mut sixng_core::outfit::RigMode,
    cloth: &mut bool,
    hair_abc: &mut bool,
) {
    rig_mode_combo_ui(ui, (id_prefix, "rig_mode"), rig_mode);
    ui.checkbox(cloth, "+Cloth")
        .on_hover_text("Export with `--cloth`: writes a companion `.cloth.glb` with paired garment Verlet cloth surfaces, pin weights, stretch/bend constraints, and bone-attached collision hulls");
    ui.checkbox(hair_abc, "+Hair .abc")
        .on_hover_text("Export with `--hair-abc`: writes a companion `.hair.abc` Unreal Engine 5 / MetaHuman Groom v1.5 Alembic file (UE5 Z-up cm: imports upright in UE 5.8 with default Rotation=(0,0,0), Scale=(1,1,1); groom_width, groom_root_uv, groom_group_id, groom_group_name, groom_guide, groom_color, groom_id) for hair, beard, brows & lashes");
}

/// Shared body-shape sliders (overall weight/muscle/breasts/butt, per-region
/// weights/muscles, and shape detail sliders) used by both the Character panel
/// and standalone ped piece controls.
fn body_shape_sliders_ui(
    ui: &mut egui::Ui,
    id_prefix: &str,
    shape: &mut BodyShape,
    released: &mut bool,
) {
    let mean = |s: &[f32]| s.iter().sum::<f32>() / s.len() as f32;
    let (mut weight, mut muscle) = (mean(&shape[..12]), mean(&shape[12..24]));
    let (w0, m0) = (weight, muscle);
    ui.horizontal(|ui| {
        ui.label("Body");
        *released |= ui
            .add(egui::Slider::new(&mut weight, -1.0..=1.0).text("weight"))
            .on_hover_text("The game's body-shape rig on the shared skeleton (sets all 12 weight regions). Body and clothes follow the same bones, so the clothes change with the body.")
            .drag_stopped();
    });
    ui.horizontal(|ui| {
        ui.label("        ");
        *released |= ui
            .add(egui::Slider::new(&mut muscle, 0.0..=1.0).text("muscle"))
            .on_hover_text("Sets all 12 muscle regions.")
            .drag_stopped();
    });
    if weight != w0 {
        shape[..12].fill(weight);
    }
    if muscle != m0 {
        shape[12..24].fill(muscle);
    }
    ui.horizontal(|ui| {
        ui.label("        ");
        *released |= ui
            .add(egui::Slider::new(&mut shape[BODY_BREASTS], -1.0..=1.0).text("breasts"))
            .on_hover_text("The game's gcbreasts control: -1 smaller, 1 larger (breast and pectoral bones).")
            .drag_stopped();
    });
    ui.horizontal(|ui| {
        ui.label("        ");
        *released |= ui
            .add(egui::Slider::new(&mut shape[BODY_BUTT], 0.0..=1.0).text("butt"))
            .on_hover_text("The game's gcbutt control: 0 neutral, 1 fuller.")
            .drag_stopped();
    });
    egui::CollapsingHeader::new("Regions")
        .id_salt((id_prefix, "regions"))
        .show(ui, |ui| {
            egui::Grid::new((id_prefix, "region_grid")).num_columns(3).show(ui, |ui| {
                for k in 0..12 {
                    ui.label(sixng_core::bodyshape::CONTROLS[k].0.trim_start_matches("gcweight"));
                    *released |= ui.add(egui::Slider::new(&mut shape[k], -1.0..=1.0).text("weight")).drag_stopped();
                    *released |= ui.add(egui::Slider::new(&mut shape[12 + k], 0.0..=1.0).text("muscle")).drag_stopped();
                    ui.end_row();
                }
            });
        });
    egui::CollapsingHeader::new("Shape details")
        .id_salt((id_prefix, "details"))
        .show(ui, |ui| {
            egui::Grid::new((id_prefix, "detail_grid")).num_columns(2).show(ui, |ui| {
                for k in BODY_DETAILS..shape.len() {
                    let name = sixng_core::bodyshape::CONTROLS[k].0;
                    let lo = sixng_core::bodyshape::control_min(name);
                    let more = if name == "gcheadscale" {
                        " The rig scales the head by 1 + v (x 2 at 1); below -0.5 the head shrinks out of sight (1 % at -1), so the slider stops at half size."
                    } else {
                        ""
                    };
                    ui.label(detail_label(name)).on_hover_text(format!("The game's {name} control ({lo}..1).{more}"));
                    *released |= ui.add(egui::Slider::new(&mut shape[k], lo..=1.0)).drag_stopped();
                    ui.end_row();
                }
            });
        });
}

/// Shared humanoid pose controls (preset buttons + joint angles + spine/eyes/head)
/// used by both the Character panel and standalone ped piece controls.
fn ped_pose_controls_ui(ui: &mut egui::Ui, grid_id: &str, p: &mut PedPose) {
    ui.horizontal_wrapped(|ui| {
        for name in PedPose::PRESETS {
            if ui.button(*name).clicked() {
                *p = PedPose::preset(name).unwrap_or_default();
            }
        }
    });
    let pair = |ui: &mut egui::Ui, label: &str, a: &mut f32, b: &mut f32, lo: f32, hi: f32| {
        ui.label(label);
        ui.add(egui::DragValue::new(a).range(lo..=hi).speed(1.0).suffix("°").prefix("L "));
        ui.add(egui::DragValue::new(b).range(lo..=hi).speed(1.0).suffix("°").prefix("R "));
        ui.end_row();
    };
    egui::Grid::new(grid_id).num_columns(3).show(ui, |ui| {
        let [sl, sr] = &mut p.shoulder;
        pair(ui, "shoulder shrug", &mut sl[0], &mut sr[0], -15.0, 35.0);
        pair(ui, "shoulder forward", &mut sl[1], &mut sr[1], -25.0, 35.0);
        let [al, ar] = &mut p.arm;
        pair(ui, "arm raise", &mut al[0], &mut ar[0], -90.0, 90.0);
        pair(ui, "arm swing", &mut al[1], &mut ar[1], -90.0, 120.0);
        let [tl, tr] = &mut p.arm_twist;
        pair(ui, "arm twist", tl, tr, -90.0, 90.0);
        let [el, er] = &mut p.elbow;
        pair(ui, "elbow", el, er, 0.0, 140.0);
        let [fl, fr] = &mut p.forearm_twist;
        pair(ui, "forearm twist", fl, fr, -90.0, 90.0);
        let [wl, wr] = &mut p.wrist;
        pair(ui, "wrist bend", &mut wl[0], &mut wr[0], -80.0, 70.0);
        pair(ui, "wrist side", &mut wl[1], &mut wr[1], -30.0, 20.0);
        let [ll, lr] = &mut p.leg;
        pair(ui, "leg lift", &mut ll[0], &mut lr[0], -45.0, 110.0);
        pair(ui, "leg spread", &mut ll[1], &mut lr[1], -20.0, 60.0);
        let [gl, gr] = &mut p.leg_twist;
        pair(ui, "leg twist", gl, gr, -45.0, 45.0);
        let [kl, kr] = &mut p.knee;
        pair(ui, "knee", kl, kr, 0.0, 140.0);
        let [nl, nr] = &mut p.ankle;
        pair(ui, "ankle", nl, nr, -45.0, 30.0);
    });
    if ui.button("Reset pose").on_hover_text("Every angle back to zero: the stored pose.").clicked() {
        *p = PedPose::default();
    }
    ui.horizontal(|ui| {
        ui.label("spine");
        ui.add(egui::DragValue::new(&mut p.spine[0]).range(-40.0..=80.0).suffix("°").prefix("bend "));
        ui.add(egui::DragValue::new(&mut p.spine[1]).range(-60.0..=60.0).suffix("°").prefix("twist "));
        ui.add(egui::DragValue::new(&mut p.spine[2]).range(-40.0..=40.0).suffix("°").prefix("lean "));
    });
    ui.horizontal(|ui| {
        ui.label("eyes");
        ui.add(egui::DragValue::new(&mut p.eyes[0]).range(-35.0..=35.0).suffix("°").prefix("left "));
        ui.add(egui::DragValue::new(&mut p.eyes[1]).range(-25.0..=25.0).suffix("°").prefix("up "));
    });
    ui.horizontal(|ui| {
        ui.label("head");
        ui.add(egui::DragValue::new(&mut p.head[0]).range(-50.0..=60.0).suffix("°").prefix("nod "));
        ui.add(egui::DragValue::new(&mut p.head[1]).range(-80.0..=80.0).suffix("°").prefix("turn "));
        ui.add(egui::DragValue::new(&mut p.head[2]).range(-40.0..=40.0).suffix("°").prefix("tilt "));
    });
    ui.label(
        egui::RichText::new(
            "Angles on the main bones of the shared skeleton (collar bone, upper arm, forearm, hand, thigh, calf, foot, spine, neck and head); zero is the stored pose. The limits are a person's rough range, not from the game. Drag a value or type it.",
        )
        .weak()
        .small(),
    );
}

/// Texture output format choice for queued GUI model exports (`--tex png|both|dds`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TexExportFormat {
    Png,
    Both,
    Dds,
}

impl TexExportFormat {
    pub(crate) const ALL: [Self; 3] = [Self::Png, Self::Both, Self::Dds];

    pub(crate) fn from_flags(png: bool, dds: bool) -> Self {
        match (png, dds) {
            (true, true) => Self::Both,
            (false, true) => Self::Dds,
            (true, false) | (false, false) => Self::Png,
        }
    }

    pub(crate) fn to_flags(self) -> (bool, bool) {
        match self {
            Self::Png => (true, false),
            Self::Both => (true, true),
            Self::Dds => (false, true),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Both => "PNG + DDS",
            Self::Dds => "DDS",
        }
    }

    pub(crate) fn hover(self) -> &'static str {
        match self {
            Self::Png => "Export decoded PNG textures (--tex png, default). Synced with the Archives tab.",
            Self::Both => "Export both decoded PNG and lossless native DX10 .dds textures (--tex both). Synced with the Archives tab.",
            Self::Dds => "Export lossless native DX10 .dds textures only, without PNG files (--tex dds). Synced with the Archives tab.",
        }
    }
}

/// Compact `Tex:` combo box shared by the Model Viewer toolbar and Library export rows.
pub(crate) fn tex_format_combo_ui(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    png: &mut bool,
    dds: &mut bool,
) {
    let mut fmt = TexExportFormat::from_flags(*png, *dds);
    let mut picked = false;
    ui.label("Tex:");
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(fmt.label())
        .width(86.0)
        .show_ui(ui, |ui| {
            for choice in TexExportFormat::ALL {
                let resp = ui
                    .selectable_value(&mut fmt, choice, choice.label())
                    .on_hover_text(choice.hover());
                if resp.clicked() {
                    picked = true;
                }
            }
        })
        .response
        .on_hover_text(fmt.hover());
    if picked {
        (*png, *dds) = fmt.to_flags();
    }
}

/// CLI `--bake-res` argument value for a GUI bake resolution setting (`None` for `Auto`).
pub(crate) fn bake_res_cli_arg(res: u32) -> Option<&'static str> {
    match sixng_core::export::normalize_bake_res(res) {
        0 => None,
        1024 => Some("1k"),
        2048 => Some("2k"),
        4096 => Some("4k"),
        8192 => Some("8k"),
        _ => None,
    }
}

fn bake_res_hover(res: u32) -> &'static str {
    match sixng_core::export::normalize_bake_res(res) {
        0 => "Auto (default): uses 2K for tiled fabric bakes and native dimensions for decals/overlays. Applies to baked diffuse/normal/MR textures on export; raw textures and lossless .dds stay untouched. Synced across Library, Model viewer, and Archives.",
        1024 => "1K (1024 px minimum) for baked diffuse, normal, MR, stitch, decal, skin-overlay, and hair-underlayer textures on export (never downscales larger sources; leaves raw textures & .dds untouched). Synced across Library, Model viewer, and Archives.",
        2048 => "2K (2048 px minimum) for baked diffuse, normal, MR, stitch, decal, skin-overlay, and hair-underlayer textures on export (never downscales larger sources; leaves raw textures & .dds untouched). Synced across Library, Model viewer, and Archives.",
        4096 => "4K (4096 px minimum) for baked diffuse, normal, MR, stitch, decal, skin-overlay, and hair-underlayer textures on export (UDIM 2W×H clamped to 4096 max edge; leaves raw textures & .dds untouched). Synced across Library, Model viewer, and Archives.",
        8192 => "8K (8192 px minimum) for baked diffuse, normal, MR, stitch, decal, skin-overlay, and hair-underlayer textures on export (high RAM/export time; UDIM 2W×H clamped to 8192 max edge; leaves raw textures & .dds untouched). Synced across Library, Model viewer, and Archives.",
        _ => "Minimum target resolution for baked diffuse, normal, MR, stitch, decal, skin-overlay, and hair-underlayer textures on export.",
    }
}

/// Compact `Bake:` combo box (`Auto` / `1K` / `2K` / `4K` / `8K`) shared by
/// Model Viewer export bar, Library export rows, and Archives bar.
pub(crate) fn bake_res_combo_ui(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    bake_res: &mut u32,
) {
    let cur = sixng_core::export::normalize_bake_res(*bake_res);
    ui.label("Bake:");
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(sixng_core::export::format_bake_res(cur))
        .width(62.0)
        .show_ui(ui, |ui| {
            for &choice in sixng_core::export::BAKE_RES_PRESETS {
                ui.selectable_value(
                    bake_res,
                    choice,
                    sixng_core::export::format_bake_res(choice),
                )
                .on_hover_text(bake_res_hover(choice));
            }
        })
        .response
        .on_hover_text(bake_res_hover(cur));
}

/// Format a `PedUser` link label: `"cs_ali (Ali)"` when a distinct display name is known,
/// otherwise `"cs_ali"` or `"ped_0x1234abcd"`.
pub(crate) fn ped_user_label(u: &sixng_core::pedlook::PedUser) -> String {
    match u
        .display
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case(&u.name))
    {
        Some(d) => format!("{} ({d})", u.name),
        None => u.name.clone(),
    }
}

/// Query ID to open a `PedUser` (named character or unnamed `ped_0x<hash>`) in the 3D Model Viewer.
pub(crate) fn ped_user_open_id(u: &sixng_core::pedlook::PedUser) -> String {
    format!("packs.rpf#outfit:{}", u.name)
}

/// Human-readable count summary for a `PedUser` list (e.g. `"5 peds (2 named, 3 unnamed)"`).
pub(crate) fn ped_users_summary(peds: &[sixng_core::pedlook::PedUser]) -> String {
    let total = peds.len();
    let named = peds.iter().filter(|p| p.named).count();
    let unnamed = total - named;
    let s = |n: usize| if n == 1 { "" } else { "s" };
    match (named, unnamed) {
        (n, 0) => format!("{n} named ped{}", s(n)),
        (0, u) => format!("{u} unnamed ped{}", s(u)),
        (n, u) => format!("{total} peds ({n} named, {u} unnamed)"),
    }
}

/// Render a scrollable list of clickable `PedUser` links (named characters +
/// unnamed `ped_0x<hash>` models), returning `Some("packs.rpf#outfit:<name>")`
/// when one is clicked.
pub(crate) fn ped_users_links_ui(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    peds: &[sixng_core::pedlook::PedUser],
    show_all: &mut bool,
    max_height: f32,
) -> Option<String> {
    const INITIAL_LIMIT: usize = 60;
    let mut clicked = None;
    let shown = if *show_all {
        peds.len()
    } else {
        peds.len().min(INITIAL_LIMIT)
    };
    egui::ScrollArea::vertical()
        .id_salt(id_salt)
        .max_height(max_height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            for u in &peds[..shown] {
                let label = ped_user_label(u);
                let tip = if u.named {
                    format!("Open character {} in the 3D Model viewer", u.name)
                } else {
                    format!("Open unnamed ped {} (0x{}) in the 3D Model viewer", u.name, u.hash)
                };
                let text = if u.named {
                    egui::RichText::new(label).small()
                } else {
                    egui::RichText::new(label).monospace().small()
                };
                if ui.link(text).on_hover_text(tip).clicked() {
                    clicked = Some(ped_user_open_id(u));
                }
            }
            if !*show_all && peds.len() > INITIAL_LIMIT {
                if ui
                    .small_button(format!(
                        "Show all {} peds (+{} more)",
                        peds.len(),
                        peds.len() - INITIAL_LIMIT
                    ))
                    .clicked()
                {
                    *show_all = true;
                }
            }
        });
    clicked
}

/// Extract the drawable name for a loaded non-outfit model (`Loaded.source` or `Loaded.info["name"]`).
pub(crate) fn loaded_drawable_name(source: &str, info: &serde_json::Value) -> Option<String> {
    if source.contains("#outfit:") || source.contains("(outfit,") {
        return None;
    }
    let from_src = source
        .split_whitespace()
        .nth(1)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let from_info = info["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    from_src.or(from_info).map(str::to_string)
}

type GroomList = Result<Vec<sixng_core::groom::GroomInfo>, String>;
/// Nominal strand budget for a 10-point human hairstyle (9 ribbon quads per
/// strand); total ribbon quads across all grooms on a model stay within
/// `COAT_SEGMENTS`, while short `k = 2..3` clothing/animal fur coats may build
/// up to `COAT_MAX_STRANDS` real strands for dense, fine-fibred coverage.
const COAT_STRANDS: usize = 90_000;
const COAT_SEGMENTS: usize = COAT_STRANDS * 9;
const COAT_MAX_STRANDS: usize = 360_000;

fn coat_share(density: f32, stored_strands: usize, stored_segments: usize) -> f32 {
    let by_segs = COAT_SEGMENTS as f32 / stored_segments.max(1) as f32;
    let by_strands = COAT_MAX_STRANDS as f32 / stored_strands.max(1) as f32;
    density * by_segs.min(by_strands).min(1.0)
}

/// Parameter set (fibre widths, roughness, translucency) per hair slot for a piece whose hair asset
/// is not known (each asset names its own, `hairsets`): the sets one character's assets name.
use sixng_core::hairexport::DEFAULT_PARAMSETS;
/// Skin samples: position (RAGE model space) and linear colour.
pub type SkinColours = Arc<Vec<([f32; 3], [u8; 3])>>;

/// Per-groom live XPBD/Verlet physics state and scratch buffers for real-time
/// vertex-buffer updates in Model Viewer.
struct LiveHairPiece {
    sim: sixng_core::hairsim::HairSim,
    deform: sixng_core::hairsim::CoatDeformer,
    base_verts: Vec<glb::Vertex>,
    centrelines: Vec<([f32; 3], [f32; 3], [f32; 3])>,
    out_verts: Vec<glb::Vertex>,
    dirty_gpu: bool,
}

impl LiveHairPiece {
    fn apply_centrelines(&mut self, wetness: f32) {
        let wet = wetness.clamp(0.0, 1.0);
        // Physical keratin water absorption (n_water 1.33 vs n_keratin 1.55)
        // darkens multiple-scattered albedo and tightens water-film specular gloss.
        let albedo_scale = 1.0 - 0.42 * wet;
        for (i, &(pos, tan, nrm)) in self.centrelines.iter().enumerate() {
            let v0 = i * 2;
            let v1 = v0 + 1;
            if v1 >= self.out_verts.len() {
                break;
            }
            let b0 = &self.base_verts[v0];
            let b1 = &self.base_verts[v1];
            let w0 = b0.tan[3];
            if w0.abs() >= 1.5 {
                // Shader-expanded closed ribbon: both edges share the centreline
                // and `tan[3]` carries the signed half-width + target thickness index.
                self.out_verts[v0].pos = pos;
                self.out_verts[v0].nrm = nrm;
                self.out_verts[v0].tan = [tan[0], tan[1], tan[2], w0];
                self.out_verts[v1].pos = pos;
                self.out_verts[v1].nrm = nrm;
                self.out_verts[v1].tan = [tan[0], tan[1], tan[2], b1.tan[3]];
            } else {
                // Pre-expanded fallback ribbon: preserve half-width perpendicular to tangent & root normal.
                let bp0 = Vec3::from(b0.pos);
                let bp1 = Vec3::from(b1.pos);
                let rr = 0.5 * (bp1 - bp0).length();
                let side = Vec3::from(tan).cross(Vec3::from(nrm)).normalize_or_zero();
                let p = Vec3::from(pos);
                self.out_verts[v0].pos = (p - side * rr).to_array();
                self.out_verts[v0].nrm = nrm;
                self.out_verts[v0].tan = [tan[0], tan[1], tan[2], w0];
                self.out_verts[v1].pos = (p + side * rr).to_array();
                self.out_verts[v1].nrm = nrm;
                self.out_verts[v1].tan = [tan[0], tan[1], tan[2], b1.tan[3]];
            }
            for (vi, bv) in [(v0, b0), (v1, b1)] {
                let dst = &mut self.out_verts[vi];
                if wet > 1e-4 {
                    dst.tint = [
                        (bv.tint[0] as f32 * albedo_scale + 0.5).clamp(0.0, 255.0) as u8,
                        (bv.tint[1] as f32 * albedo_scale + 0.5).clamp(0.0, 255.0) as u8,
                        (bv.tint[2] as f32 * albedo_scale + 0.5).clamp(0.0, 255.0) as u8,
                        bv.tint[3],
                    ];
                    if bv.uv1[1] > 500.0 {
                        // Standard-BSDF strands: uv0.x = roughness, uv1.y = 1000 + FresnelScale.
                        let r = bv.uv0[0];
                        let fs = (bv.uv1[1] - 1000.0).clamp(0.0, 1.0);
                        dst.uv0[0] = (r * (1.0 - 0.55 * wet)).max(0.16);
                        dst.uv1[1] = 1000.0 + (fs + (1.0 - fs) * 0.7 * wet).clamp(0.0, 1.0);
                    } else if bv.uv1[1] > 0.5 {
                        // Hair-fibre strands: uv0.x = g0 (1 - roughness), uv1.y = 1 + FresnelScale.
                        let g0 = bv.uv0[0];
                        let fs = (bv.uv1[1] - 1.0).clamp(0.0, 1.0);
                        dst.uv0[0] = (g0 + (0.84 - g0).max(0.0) * 0.65 * wet).clamp(0.0, 1.0);
                        dst.uv1[1] = 1.0 + (fs + (1.0 - fs) * 0.7 * wet).clamp(0.0, 1.0);
                    } else {
                        dst.uv0 = bv.uv0;
                        dst.uv1 = bv.uv1;
                    }
                } else {
                    dst.tint = bv.tint;
                    dst.uv0 = bv.uv0;
                    dst.uv1 = bv.uv1;
                }
            }
        }
    }
}

/// Orthonormal tangent frame `[e1, n x e1, n]` for a triangle `(a, b, c)`, or
/// `None` if the triangle is degenerate.
fn facial_tri_frame(a: glam::Vec3, b: glam::Vec3, c: glam::Vec3) -> Option<(glam::Mat3, glam::Vec3)> {
    let e1 = b - a;
    let e2 = c - a;
    let n = e1.cross(e2);
    let nl = n.length();
    let e1l = e1.length();
    if nl <= 1e-12 || e1l <= 1e-12 {
        return None;
    }
    let u = e1 / e1l;
    let n_hat = n / nl;
    let v = n_hat.cross(u);
    Some((glam::Mat3::from_cols(u, v, n_hat), n_hat))
}

/// Closest point on triangle `(a, b, c)` to `p` (Ericson §5.1.5), returning
/// `(barycentric [u, v, w], closest_point, squared_distance)`.
fn facial_closest_tri(p: glam::Vec3, a: glam::Vec3, b: glam::Vec3, c: glam::Vec3) -> ([f32; 3], glam::Vec3, f32) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return ([1.0, 0.0, 0.0], a, (p - a).length_squared());
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return ([0.0, 1.0, 0.0], b, (p - b).length_squared());
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        let q = a + ab * v;
        return ([1.0 - v, v, 0.0], q, (p - q).length_squared());
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return ([0.0, 0.0, 1.0], c, (p - c).length_squared());
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        let q = a + ac * w;
        return ([1.0 - w, 0.0, w], q, (p - q).length_squared());
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let q = b + (c - b) * w;
        return ([0.0, 1.0 - w, w], q, (p - q).length_squared());
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let u = 1.0 - v - w;
    let q = a * u + b * v + c * w;
    ([u, v, w], q, (p - q).length_squared())
}

/// Per-strand surface binding of a facial groom piece (`brows`, `lashes`, `beard`)
/// to the morphable head mesh so live expression shape keys (`face_*`) and animated
/// facial clips deform facial strands cleanly with the eyelids, brow ridge, cheeks,
/// and jaw.
struct FacialHairBind {
    head_mesh: usize,
    head_shape_inv: glam::Mat4,
    verts_per_strand: usize,
    base_verts: Vec<glb::Vertex>,
    out_verts: Vec<glb::Vertex>,
    /// Per strand: `(tri_indices, bary, p_rest, base_frame_transpose)`.
    strands: Vec<([u32; 3], [f32; 3], glam::Vec3, glam::Mat3)>,
    dirty: bool,
}

impl FacialHairBind {
    fn build(
        head_mesh: usize,
        me: &glb::Mesh,
        head_shape_inv: glam::Mat4,
        base_verts: Vec<glb::Vertex>,
        verts_per_strand: usize,
    ) -> Option<Self> {
        if verts_per_strand < 4 || base_verts.len() < verts_per_strand || base_verts.len() % verts_per_strand != 0 || me.indices.len() < 3 {
            return None;
        }
        let rest_pos: Vec<glam::Vec3> = me
            .verts
            .iter()
            .map(|v| head_shape_inv.transform_point3(glam::Vec3::from_array(v.pos)))
            .collect();
        let cell = 0.012f32;
        let mut tris: Vec<([u32; 3], [glam::Vec3; 3], glam::Vec3, glam::Mat3)> = Vec::with_capacity(me.indices.len() / 3);
        let mut grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for c in me.indices.chunks_exact(3) {
            let (i0, i1, i2) = (c[0] as usize, c[1] as usize, c[2] as usize);
            if i0 >= rest_pos.len() || i1 >= rest_pos.len() || i2 >= rest_pos.len() {
                continue;
            }
            let (a, b, d) = (rest_pos[i0], rest_pos[i1], rest_pos[i2]);
            let Some((frame, n_hat)) = facial_tri_frame(a, b, d) else {
                continue;
            };
            let idx = tris.len();
            tris.push(([c[0], c[1], c[2]], [a, b, d], n_hat, frame.transpose()));
            let lo = a.min(b).min(d);
            let hi = a.max(b).max(d);
            let (x0, x1) = ((lo.x / cell).floor() as i32, (hi.x / cell).floor() as i32);
            let (y0, y1) = ((lo.y / cell).floor() as i32, (hi.y / cell).floor() as i32);
            let (z0, z1) = ((lo.z / cell).floor() as i32, (hi.z / cell).floor() as i32);
            for cx in x0..=x1 {
                for cy in y0..=y1 {
                    for cz in z0..=z1 {
                        grid.entry((cx, cy, cz)).or_default().push(idx);
                    }
                }
            }
        }
        if tris.is_empty() {
            return None;
        }
        let n_strands = base_verts.len() / verts_per_strand;
        let mut strands = Vec::with_capacity(n_strands);
        let mut dists_sq = Vec::with_capacity(n_strands);
        for s in 0..n_strands {
            let b0 = s * verts_per_strand;
            let p0 = (glam::Vec3::from_array(base_verts[b0].pos) + glam::Vec3::from_array(base_verts[b0 + 1].pos)) * 0.5;
            let p1 = (glam::Vec3::from_array(base_verts[b0 + 2].pos) + glam::Vec3::from_array(base_verts[b0 + 3].pos)) * 0.5;
            let dir = {
                let d = p1 - p0;
                if d.length_squared() > 1e-10 {
                    Some(d.normalize())
                } else {
                    let t = glam::Vec3::new(base_verts[b0].tan[0], base_verts[b0].tan[1], base_verts[b0].tan[2]);
                    (t.length_squared() > 1e-10).then(|| t.normalize())
                }
            };
            let cx = (p0.x / cell).floor() as i32;
            let cy = (p0.y / cell).floor() as i32;
            let cz = (p0.z / cell).floor() as i32;
            let mut best_any: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
            let mut best_fwd: Option<(usize, [f32; 3], glam::Vec3, f32)> = None;
            let consider = |ti: usize,
                            best_any: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>,
                            best_fwd: &mut Option<(usize, [f32; 3], glam::Vec3, f32)>| {
                let (_, pts, n_hat, _) = tris[ti];
                let (bary, q, d2) = facial_closest_tri(p0, pts[0], pts[1], pts[2]);
                if best_any.is_none_or(|b| d2 < b.3) {
                    *best_any = Some((ti, bary, q, d2));
                }
                if let Some(d_hat) = dir {
                    if n_hat.dot(d_hat) >= -0.25 && best_fwd.is_none_or(|b| d2 < b.3) {
                        *best_fwd = Some((ti, bary, q, d2));
                    }
                }
            };
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(list) = grid.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &ti in list {
                                consider(ti, &mut best_any, &mut best_fwd);
                            }
                        }
                    }
                }
            }
            if best_any.is_none() {
                for ti in 0..tris.len() {
                    consider(ti, &mut best_any, &mut best_fwd);
                }
            }
            // Outward-normal eyelid tiebreak: prefer a front-facing triangle consistent
            // with strand growth direction when within 5 mm of the root and 2 mm of the
            // unconstrained hit so eyelashes do not snap to interior eyelid sockets.
            let hit = match (best_fwd, best_any) {
                (Some(f), Some(a)) if f.3 <= 0.005 * 0.005 && f.3.sqrt() <= a.3.sqrt() + 0.002 => f,
                (_, Some(a)) => a,
                _ => return None,
            };
            let (tri_v, _, _, frame_t) = tris[hit.0];
            dists_sq.push(hit.3);
            strands.push((tri_v, hit.1, hit.2, frame_t));
        }
        dists_sq.sort_by(|a, b| a.total_cmp(b));
        if dists_sq[dists_sq.len() / 2] > 0.015 * 0.015 {
            return None;
        }
        let out_verts = base_verts.clone();
        Some(Self { head_mesh, head_shape_inv, verts_per_strand, base_verts, out_verts, strands, dirty: false })
    }

    fn apply(&mut self, morphed_head: &[glb::Vertex]) -> &[glb::Vertex] {
        let hs = self.head_shape_inv;
        let vps = self.verts_per_strand;
        for (s, &(tri_v, bary, p_rest, base_frame_t)) in self.strands.iter().enumerate() {
            let (i0, i1, i2) = (tri_v[0] as usize, tri_v[1] as usize, tri_v[2] as usize);
            if i0 >= morphed_head.len() || i1 >= morphed_head.len() || i2 >= morphed_head.len() {
                continue;
            }
            let a = hs.transform_point3(glam::Vec3::from_array(morphed_head[i0].pos));
            let b = hs.transform_point3(glam::Vec3::from_array(morphed_head[i1].pos));
            let c = hs.transform_point3(glam::Vec3::from_array(morphed_head[i2].pos));
            let p_target = a * bary[0] + b * bary[1] + c * bary[2];
            let rot = facial_tri_frame(a, b, c)
                .map(|(f_t, _)| f_t * base_frame_t)
                .unwrap_or(glam::Mat3::IDENTITY);
            let start = s * vps;
            for j in start..start + vps {
                let bv = &self.base_verts[j];
                let dv = &mut self.out_verts[j];
                let q = glam::Vec3::from_array(bv.pos);
                dv.pos = (p_target + rot * (q - p_rest)).to_array();
                let n = rot * glam::Vec3::from_array(bv.nrm);
                let nl = n.length();
                dv.nrm = if nl > 1e-6 { (n / nl).to_array() } else { bv.nrm };
                let t = rot * glam::Vec3::new(bv.tan[0], bv.tan[1], bv.tan[2]);
                let tl = t.length();
                let tn = if tl > 1e-6 { t / tl } else { glam::Vec3::new(bv.tan[0], bv.tan[1], bv.tan[2]) };
                dv.tan = [tn.x, tn.y, tn.z, bv.tan[3]];
            }
        }
        &self.out_verts
    }
}

/// Primary morphable head skin mesh index in `model.meshes` (prefers meshes with
/// `face_*` shape keys, skipping teeth and picking the largest head skin mesh).
fn primary_morphed_head_mesh(model: &glb::Model) -> Option<usize> {
    let has_face = |me: &glb::Mesh| me.morphs.iter().any(|x| x.0.starts_with("face_"));
    model
        .meshes
        .iter()
        .enumerate()
        .filter(|(_, me)| has_face(me) && !me.name.to_ascii_lowercase().contains("teeth"))
        .max_by_key(|(_, me)| (sixng_core::headskin::is_head(&me.name), me.verts.len()))
        .map(|(i, _)| i)
}

type HairBuildResult = Result<(Vec<(glb::Model, Option<LiveHairPiece>, u64, usize, bool)>, Option<Arc<serde_json::Value>>), String>;

/// Strand hair / fur shown with the model: grooms picked from the packs
/// catalog (no groom-to-ped link is stored), drawn as crossed ribbons.
/// Export quality preset for character hair/fur (`sixng outfit --hair`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HairExportPreset {
    /// Full-detail `LINE_STRIP` curves (default for Blender Hair Curves / Cycles).
    #[default]
    FullCurves,
    /// Low-poly skinned triangle ribbons (`--hair-ribbons --hair-density 0.25
    /// --hair-max 12000 --hair-points 4 --hair-no-guides`) ready for game mods.
    GameRibbons,
    /// User-customized density, strand cap, points/strand, and ribbon settings.
    Custom,
}

impl HairExportPreset {
    pub const ALL: [HairExportPreset; 3] = [
        HairExportPreset::FullCurves,
        HairExportPreset::GameRibbons,
        HairExportPreset::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HairExportPreset::FullCurves => "Full curves",
            HairExportPreset::GameRibbons => "Game-ready ribbons",
            HairExportPreset::Custom => "Custom",
        }
    }

    pub fn hover(self) -> &'static str {
        match self {
            HairExportPreset::FullCurves => "Default full-density LINE_STRIP curves for Blender Hair Curves (`scripts/blender_hair_curves.py`) and UE5 Alembic.",
            HairExportPreset::GameRibbons => "Optimized low-poly skinned triangle ribbons (`--hair-ribbons --hair-density 0.25 --hair-max 12000 --hair-points 4 --hair-no-guides`) with auto density-aware width, baked COLOR_0, and skeleton skin weights — ready for game mods.",
            HairExportPreset::Custom => "Customize ribbons/curves mode, ribbon half-width (0 = auto), density, max strands per piece, points per strand, and guide strands.",
        }
    }
}

pub struct Hair {
    /// The character outfit the selection was made for (`model#outfit`).
    pub look_key: String,
    catalog: Arc<Mutex<Option<GroomList>>>,
    list: Option<GroomList>,
    listing: bool,
    pub region: String,
    pub search: String,
    pub selected: Vec<u64>,
    /// The hat worn and the grooms it presses down (the scalp hair).
    hat: Option<Arc<sixng_core::groom::Shell>>,
    under_hat: Vec<u64>,
    collide: Option<Arc<sixng_core::groom::Colliders>>,
    /// Live bone-attached capsule & box collision rig (characters & animals).
    bounds: Option<Arc<sixng_core::hairsim::LiveBoundRig>>,
    /// Index of `SKEL_Head` on the loaded character skeleton (for single-bone hair sim).
    head_joint: u16,
    /// Animals: the skinned vertices and joints of the model shown, so the
    /// fur can be bound to the skin under it and move with a clip.
    rig: Option<Arc<FurRig>>,
    /// Cached `hair_tables.json` (contains retail `context_setups`).
    tables: Option<Arc<serde_json::Value>>,
    /// Export of the shown grooms: write the full strand set, a run in
    /// progress, its result and where the last one went.
    pub export_full: bool,
    /// Also write UE5 / MetaHuman Groom v1.5 Alembic (`.abc`) beside each `.glb`.
    pub export_abc: bool,
    /// Character `--hair` export preset (`FullCurves` / `GameRibbons` / `Custom`).
    pub export_preset: HairExportPreset,
    /// Character `--hair`: export skinned triangle ribbons (`--hair-ribbons`).
    pub export_ribbons: bool,
    /// Character `--hair-ribbons`: explicit half-width in mm (`0.0` = automatic).
    pub export_ribbon_width_mm: f32,
    /// Character `--hair-max`: max strands per piece (`0` = no cap).
    pub export_max_strands: usize,
    /// Character `--hair-points`: points per strand (`0` = as stored).
    pub export_points: usize,
    /// Character `--hair-no-guides`: omit guide strands.
    pub export_no_guides: bool,
    exporting: bool,
    export_done: Arc<Mutex<Option<String>>>,
    export_status: String,
    pub width_mm: f32,
    pub colour: [f32; 3],
    pending: Arc<Mutex<Option<HairBuildResult>>>,
    key: String,
    loading: bool,
    gpu: Vec<GpuModel>,
    /// Parallel to `gpu`: true when the groom was bound to the full character/animal
    /// skeleton via `FurRig::bind_groom` (animals and clothing-with-fur pieces) rather
    /// than riding rigidly on `SKEL_Head * head_shape`.
    gpu_skinned: Vec<bool>,
    sims: Vec<Option<LiveHairPiece>>,
    facial_binds: Vec<Option<FacialHairBind>>,
    facial_expr_dirty: bool,
    pub status: String,
    /// Real-time hair & fur physics controls.
    pub physics_on: bool,
    pub physics_context: sixng_core::hairsim::HairContextKind,
    pub wind_speed: f32,
    pub wind_yaw_deg: f32,
    pub turbulence: f32,
    /// Rotating-frame turntable spin rate (rad/s) for live centrifugal flare & whip.
    pub turntable_spin: f32,
    /// Deterministic CLI step count (`--hair-sim-steps N`); 0 = continuous live clock.
    pub sim_steps_target: u32,
    pub sim_steps_done: u32,
    physics_reset: bool,
    physics_was_on: bool,
    last_step: Option<std::time::Instant>,
    /// Animals: the fur link of the model shown, and the body / head
    /// variants chosen from it.
    fur: Option<sixng_core::furlink::FurLink>,
    fur_note: String,
    fur_pick: [String; 2],
    /// Colour each strand from the skin under its root (automatic fur).
    pub skin_colour: bool,
    /// Characters: the hair colour preset of each groom shown.
    pub tones: HashMap<u64, HairTone>,
    /// Colour the grooms that have a preset with it (else the one colour).
    pub stored_colours: bool,
    /// Characters: the colour of each hair piece, and the piece of each groom.
    pub pieces: Vec<HairPiece>,
    slot_of: HashMap<u64, String>,
    /// The piece the hair palette swatches paint.
    paint: usize,
    /// Draw the chosen grooms (the guide strands); off hides them without
    /// dropping the choice.
    pub show: bool,
    /// Automatic fur: grow the coat between the guides from the stored
    /// per-triangle strand counts, instead of drawing the guides alone.
    pub full_coat: bool,
    /// Share of the strand budget (`COAT_STRANDS`) to draw, 0.05-1.
    pub density: f32,
    /// What the last coat build drew (strands drawn / stored).
    coat_note: Arc<Mutex<String>>,
    /// Grooms found on the loaded model's skin ("Find grooms on this model").
    fits: Option<Result<Vec<sixng_core::furlink::OnSkin>, String>>,
    fits_pending: Arc<Mutex<Option<Result<Vec<sixng_core::furlink::OnSkin>, String>>>>,
    fitting: bool,
    skin: SkinColours,
    garment_skins: Arc<HashMap<String, GarmentSurface>>,
    garment_shape_key: u64,
}

impl Default for Hair {
    fn default() -> Self {
        Hair {
            look_key: String::new(),
            catalog: Arc::new(Mutex::new(None)),
            list: None,
            listing: false,
            region: "scalp".into(),
            search: String::new(),
            selected: Vec::new(),
            hat: None,
            under_hat: Vec::new(),
            collide: None,
            bounds: None,
            head_joint: 0,
            rig: None,
            tables: None,
            export_full: true,
            export_abc: true,
            export_preset: HairExportPreset::FullCurves,
            export_ribbons: false,
            export_ribbon_width_mm: 0.0,
            export_max_strands: 0,
            export_points: 0,
            export_no_guides: false,
            exporting: false,
            export_done: Arc::new(Mutex::new(None)),
            export_status: String::new(),
            width_mm: 1.0,
            colour: [0.10, 0.06, 0.035],
            pending: Arc::new(Mutex::new(None)),
            key: String::new(),
            loading: false,
            gpu: Vec::new(),
            gpu_skinned: Vec::new(),
            sims: Vec::new(),
            facial_binds: Vec::new(),
            facial_expr_dirty: false,
            status: String::new(),
            physics_on: false,
            physics_context: sixng_core::hairsim::HairContextKind::Dry,
            wind_speed: 0.0,
            wind_yaw_deg: 0.0,
            turbulence: 1.0,
            turntable_spin: 0.0,
            sim_steps_target: 0,
            sim_steps_done: 0,
            physics_reset: false,
            physics_was_on: false,
            last_step: None,
            fur: None,
            fur_note: String::new(),
            fur_pick: [String::new(), String::new()],
            skin_colour: true,
            tones: HashMap::new(),
            stored_colours: true,
            pieces: Vec::new(),
            slot_of: HashMap::new(),
            paint: 0,
            show: true,
            full_coat: true,
            density: 1.0,
            coat_note: Arc::new(Mutex::new(String::new())),
            fits: None,
            fits_pending: Arc::new(Mutex::new(None)),
            fitting: false,
            skin: Default::default(),
            garment_skins: Default::default(),
            garment_shape_key: 0,
        }
    }
}

impl Hair {
    /// Apply a character `--hair` export preset to the export settings.
    pub fn apply_export_preset(&mut self, preset: HairExportPreset) {
        self.export_preset = preset;
        match preset {
            HairExportPreset::FullCurves => {
                self.export_ribbons = false;
                self.export_ribbon_width_mm = 0.0;
                self.export_max_strands = 0;
                self.export_points = 0;
                self.export_no_guides = false;
            }
            HairExportPreset::GameRibbons => {
                self.export_ribbons = true;
                self.export_ribbon_width_mm = 0.0;
                self.density = 0.25;
                self.export_max_strands = 12_000;
                self.export_points = 4;
                self.export_no_guides = true;
            }
            HairExportPreset::Custom => {}
        }
    }

    /// The piece whose colour piece `i` takes: itself, or the one it links to.
    fn resolve(&self, mut i: usize) -> usize {
        for _ in 0..self.pieces.len() {
            match self.pieces[i].link.as_ref().and_then(|l| self.pieces.iter().position(|p| p.slot == *l)) {
                Some(j) if j != i => i = j,
                _ => break,
            }
        }
        i
    }

    /// Per groom of a character: its colour and whether it takes its stored colours.
    fn groom_colours(&self) -> HashMap<u64, ([f32; 3], bool)> {
        self.slot_of
            .iter()
            .filter_map(|(g, slot)| {
                let i = self.resolve(self.pieces.iter().position(|p| p.slot == *slot)?);
                Some((*g, (self.pieces[i].colour, self.pieces[i].stored)))
            })
            .collect()
    }

    /// The stored colours drawn: per piece for a character, else all or none.
    fn tones_drawn(&self) -> HashMap<u64, HairTone> {
        if self.pieces.is_empty() {
            return if self.stored_colours { self.tones.clone() } else { HashMap::new() };
        }
        let gc = self.groom_colours();
        self.tones.iter().filter(|(g, _)| gc.get(*g).is_none_or(|c| c.1)).map(|(g, t)| (*g, t.clone())).collect()
    }

    fn want_key(&self) -> String {
        let mut tones: Vec<(u64, u32)> = self.tones_drawn().iter().map(|(k, t)| (*k, t.name)).collect();
        tones.sort();
        let mut own: Vec<(u64, [u32; 3])> = self.groom_colours().iter().map(|(g, c)| (*g, c.0.map(f32::to_bits))).collect();
        own.sort();
        format!("{tones:?}|{own:?}|{:?}|{:?}|{}|{:?}|{}|{}|{}|{:?}|{:?}|{:?}|{}|{:016x}", self.selected, self.fur_pick, self.width_mm, self.colour, self.skin_colour && !self.skin.is_empty(), self.full_coat, self.density, self.hat.as_ref().map(|h| h.id), self.collide.as_ref().map(|c| c.id), self.rig.as_ref().map(|r| (r.verts.len(), r.joints.len())), self.garment_skins.len(), self.garment_shape_key)
    }
    pub fn settled(&self) -> bool {
        !self.loading && !self.listing && !self.exporting && self.key == self.want_key()
    }

    /// Show the grooms of the chosen body and head variants.
    fn apply_fur(&mut self) {
        let Some(l) = &self.fur else { return };
        let mut sel: Vec<u64> = Vec::new();
        for g in self.fur_pick.iter().filter_map(|n| l.variants.iter().find(|v| v.name == *n)).flat_map(|v| v.grooms.iter().copied()) {
            if !sel.contains(&g) {
                sel.push(g);
            }
        }
        self.selected = sel;
    }

    /// A model finished loading: take its fur link (animals) and show the
    /// default variants, or drop the fur of the previous animal.
    fn on_loaded(&mut self, fur: &Option<Result<sixng_core::furlink::FurLink, String>>, skin: &SkinColours, source: &str) {
        match fur {
            Some(Ok(l)) => {
                self.skin = skin.clone();
                if self.fur.as_ref().is_some_and(|f| f.root == l.root) {
                    return;
                }
                // guide strands are sparse: wider ribbons read as a coat
                if self.width_mm == 1.0 {
                    self.width_mm = 3.0;
                }
                self.fur_pick = ["body", "head"].map(|s| l.default_variant(s).map(|v| v.name.clone()).unwrap_or_default());
                self.fur_note.clear();
                self.fur = Some(l.clone());
                self.apply_fur();
            }
            other => {
                // a LOD or part change of the same animal keeps its fur
                if self.fur.as_ref().is_some_and(|f| !source.contains(&f.root)) {
                    self.fur = None;
                    self.selected.clear();
                    self.skin = Default::default();
                    if self.width_mm == 3.0 {
                        self.width_mm = 1.0;
                    }
                }
                if self.fur.is_none() {
                    self.fur_note = match other {
                        Some(Err(e)) => e.clone(),
                        _ => String::new(),
                    };
                }
            }
        }
    }
}

impl ModelView {
    pub fn new(game: &str, work: &str) -> Self {
        ModelView {
            query: String::new(),
            status:
                "Type an entry id (levels.rpf@219c8b010), a name regex (^phoenix) or open a .glb."
                    .into(),
            pending: Arc::new(Mutex::new(None)),
            load_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            loading: false,
            loaded: None,
            gpu: None,
            renderer: None,
            cam: Camera::default(),
            look: Look::default(),
            tod: 13.0,
            weather: String::new(),
            daylight_applied: false,
            show_skeleton: false,
            show_normals: false,
            decal_bias: true,
            joint_labels: true,
            wheel_spin: 0.0,
            door_open: 0.0,
            roof_fold: 0.0,
            roof_down: false,
            roof_anim: (PathBuf::new(), None),
            clips: Vec::new(),
            clip_pos: Vec::new(),
            clip_pos_all: 0.0,
            steer: 0.0,
            steer_mult: 1.0,
            steer_lock: 35f32.to_radians(),
            steer_lock_known: false,
            steer_wheel: None,
            brake_heat: 0.0,
            suspension_raise: 0.0,
            wheel_camber: 0.0,
            spoiler_deploy: 0.0,
            wiper_sweep: 0.0,
            gear_door_angles: None,
            spoiler_bones: Vec::new(),
            wiper_bones: Vec::new(),
            windows_down: 0.0,
            window_movers: Vec::new(),
            window_tint: 0,
            window_tint_applied: None,
            plate_catalog: None,
            plate_catalog_pending: Arc::new(Mutex::new(None)),
            plate_catalog_loading: false,
            plate_idx: 1,
            plate_text: String::new(),
            plate_applied: None,
            parts_request: None,
            finish_auto: true,
            air: Vec::new(),
            rotor_speed: 0.0,
            rotor_angle: 0.0,
            flaps: 0.0,
            ailerons: 0.0,
            elevators: 0.0,
            rudder: 0.0,
            airbrakes: 0.0,
            gear: Vec::new(),
            gear_up: 0.0,
            part_look_want: None,
            cfg_request: None,
            part_look_done: None,
            random_parts_once: false,
            random_parts_seed: 0,
            part_palette: None,
            part_ramp_done: None,
            livery: Default::default(),
            part_look_table: None,
            wheel_look: None,
            lamps: Lamps::default(),
            has_lamps: false,
            siren_sound: Default::default(),
            horn_sound: Default::default(),
            siren: 0,
            sirens: Vec::new(),
            light_anims: Arc::new(Mutex::new(HashMap::new())),
            light_anims_loading: std::collections::HashSet::new(),
            veh_lights: None,
            cfg_patterns: Vec::new(),
            siren_dirty: false,
            lamp_rgb: Vec::new(),
            veh_lights_active: false,
            bonnet_open: 0.0,
            boot_open: 0.0,
            hinges: HashMap::new(),
            panels_off: Default::default(),
            wheel_fit_cfg: [[0.0; 2]; 2],
            fit_parts_once: None,
            aims: Vec::new(),
            brakes: Vec::new(),
            brake_pending: Arc::new(Mutex::new(None)),
            brake_key: String::new(),
            brake_loading: false,
            veh_brake: Default::default(),
            veh_rim_light: Default::default(),
            paint_on: true,
            caps: None,
            material_sel: None,
            auto: Automation::default(),
            frames_since_load: 0,
            indexes: Arc::new(Mutex::new(HashMap::new())),
            game: game.into(),
            work: work.into(),
            out: Path::new(work).join("out").display().to_string(),
            export_obj: false,
            export_raw_textures: false,
            export_tex_png: true,
            export_tex_dds: false,
            export_bake_res: 0,
            export_rig_mode: sixng_core::outfit::RigMode::Native,
            export_cloth: false,
            export_hair_abc: false,
            export_request: None,
            model_json_cache: std::cell::RefCell::new(None),
            size: [0, 0],
            last_shot: None,
            shot_acc: (0, Vec::new()),
            zoom_after_load: None,
            keep_cam_once: false,
            hair_head: HairHeadCache::default(),
            ped_clip: PedClip::default(),
            clip_picker: Default::default(),
            ped_pose: PedPose::default(),
            body_shape_shown: NEUTRAL_BODY,
            expr: Vec::new(),
            expr_shown: Vec::new(),
            expr_filter: String::new(),
            expr_auto: Vec::new(),
            wheels_on: true,
            wheel_rim: "rim_muscle_001_hi".into(),
            rim_colour: RIM_ALLOY,
            rim_applied: RIM_ALLOY,
            wheel_mats: Vec::new(),
            wheel_src: Vec::new(),
            wheel_orig: Vec::new(),
            rim_ratio: 0.0,
            rim_auto: true,
            veh_wheel_scale: None,
            rim_baked: -1.0,
            wheel_tyre: "tyre_muscle_001_hi".into(),
            wheel_scale: 0.37,
            wheel_scale_rear: 0.37,
            wheel_auto: true,
            vehicles: crate::vehicle_db::VehicleDb::new(),
            veh_applied: String::new(),
            veh_no_wheels: false,
            wheel_boxes: Vec::new(),
            wheel_floor: None,
            wheel_xs: (String::new(), Vec::new()),
            veh_cfg: None,
            veh_last_cfg: 0,
            pending_preset_stickers: None,
            preset_stickers_applied: Vec::new(),
            wheel_pending: Arc::new(Mutex::new(Vec::new())),
            wheel_key: String::new(),
            wheels: Vec::new(),
            wheel_loading: false,
            picker: crate::model_picker::ModelPicker::new(work),
            view_texture: None,
            show_picker: true,
            frame_gen: crate::framegen::FrameGenMode::from_env(),
            game_sky: std::env::var("SIXNG_GAME_SKY")
                .is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0"),
            rt_lighting: crate::gpu_rt::enabled_by_env(),
            hair: Hair::default(),
            open_scenes: None,
            drawable_ped_users_key: None,
            drawable_ped_users: None,
            drawable_ped_users_slot: Arc::new(Mutex::new(None)),
            drawable_ped_users_show_all: false,
            drawable_variants_key: None,
            drawable_variants: None,
            drawable_variants_slot: Arc::new(Mutex::new(None)),
            drawable_variant_pick: None,
            standalone_fx: None,
            groom_ped_users_key: Vec::new(),
            groom_ped_users: None,
            groom_ped_users_slot: Arc::new(Mutex::new(None)),
            groom_ped_users_show_all: false,
        }
    }

    /// Nothing loading (model or picker list): for automation screenshots.
    pub fn idle(&self) -> bool {
        !self.loading && self.idle_for_shot() && (!self.show_picker || self.picker.loaded())
    }

    /// Start reading the groom catalog (cached in <work>/index after the
    /// first time).
    fn start_hair_list(&mut self, ctx: &egui::Context) {
        if self.hair.listing || self.hair.list.is_some() {
            return;
        }
        self.hair.listing = true;
        let ws = Workspace::new(&self.game, &self.work);
        let idx = self.indexes.clone();
        let slot = self.hair.catalog.clone();
        let work = PathBuf::from(&self.work);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = index_for(&ws, "packs", &idx)
                .and_then(|(a, ix)| {
                    let mut cat = sixng_core::groom::catalog_cached(&work, &a, &ix.entries)?;
                    // LOD chains by the files' names where the table of contents is readable
                    if let Ok(t) = sixng_core::hairlink::get(&work, &a, &ix.entries) {
                        t.relabel(&mut cat);
                    }
                    Ok(cat)
                })
                .map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    /// Load the chosen grooms when the choice, width or colour changed, and
    /// upload finished loads.
    fn update_hair(&mut self, rs: &egui_wgpu::RenderState, ctx: &egui::Context) {
        if let Some(r) = self.hair.export_done.lock().unwrap().take() {
            self.hair.exporting = false;
            eprintln!("[hair] {r}");
            self.hair.export_status = r;
        }
        // `--export-hair`: once the hair of the model is shown
        if self.auto.export_hair && !self.hair.selected.is_empty() && !self.hair.loading && !self.hair.exporting && self.hair.key == self.hair.want_key() {
            self.auto.export_hair = false;
            self.start_hair_export(ctx);
        }
        if let Some(r) = self.hair.catalog.lock().unwrap().take() {
            self.hair.listing = false;
            self.hair.list = Some(r);
        }
        if let Some(r) = self.hair.pending.lock().unwrap().take() {
            self.hair.loading = false;
            match r {
                Ok((built, tables)) => {
                    let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
                    // strands are lit with the game's hair tables
                    if let Some(note) = ren.load_hair_luts(rs, std::path::Path::new(&self.game)) {
                        eprintln!("[hair] {note}");
                    }
                    let total_tris: usize = built.iter().map(|(m, _, _, _, _)| m.triangles).sum();
                    let head_bind_target: Option<(usize, &glb::Mesh, glam::Mat4)> = self.loaded.as_ref().and_then(|l| {
                        let hi = primary_morphed_head_mesh(&l.model)?;
                        let head_shape = l.model.extras["head_shape"]
                            .as_array()
                            .filter(|a| a.len() == 16)
                            .map(|a| {
                                let mut c = [0f32; 16];
                                c.iter_mut().zip(a).for_each(|(c, v)| *c = v.as_f64().unwrap_or(0.0) as f32);
                                glam::Mat4::from_cols_array(&c)
                            })
                            .unwrap_or(glam::Mat4::IDENTITY);
                        Some((hi, &l.model.meshes[hi], head_shape.inverse()))
                    });
                    let mut gpus = Vec::with_capacity(built.len());
                    let mut gpu_skinned = Vec::with_capacity(built.len());
                    let mut sims = Vec::with_capacity(built.len());
                    let mut facial_binds = Vec::with_capacity(built.len());
                    for (m, sim, off, verts_per_strand, is_skinned_rig) in built {
                        let bind = head_bind_target.and_then(|(hi, hme, hs_inv)| {
                            if is_skinned_rig || m.meshes.len() != 1 || verts_per_strand == 0 {
                                return None;
                            }
                            let slot = self.hair.slot_of.get(&off).map(|s| s.as_str()).unwrap_or("");
                            let is_facial = matches!(slot, "brows" | "lashes" | "beard")
                                || (slot.is_empty() && m.meshes[0].verts.len() / verts_per_strand <= 4_000);
                            if !is_facial {
                                return None;
                            }
                            FacialHairBind::build(hi, hme, hs_inv, m.meshes[0].verts.clone(), verts_per_strand)
                        });
                        gpus.push(ren.upload(rs, &m, &[]));
                        gpu_skinned.push(is_skinned_rig);
                        sims.push(sim);
                        facial_binds.push(bind);
                    }
                    self.hair.gpu = gpus;
                    self.hair.gpu_skinned = gpu_skinned;
                    self.hair.sims = sims;
                    self.hair.facial_binds = facial_binds;
                    self.hair.facial_expr_dirty = true;
                    if tables.is_some() {
                        self.hair.tables = tables;
                    }
                    self.hair.sim_steps_done = 0;
                    self.hair.last_step = None;
                    self.hair.physics_was_on = false;
                    // Newly uploaded hair GpuModels start at Mat4::IDENTITY:
                    // invalidate the cached head-bone transform so the current
                    // frame re-applies `SKEL_Head * head_shape` even when the
                    // groom count and head matrix match the previous outfit.
                    self.hair_head.invalidate();
                    self.hair.status = format!("{} groom(s) shown", self.hair.gpu.len());
                    if std::env::var_os("SIXNG_DEBUG_FUR").is_some() {
                        eprintln!("[hair] {} groom(s), {} triangles, selected {:x?}", self.hair.gpu.len(), total_tris, self.hair.selected);
                    }
                }
                Err(e) => {
                    eprintln!("[hair] {e}");
                    self.hair.gpu.clear();
                    self.hair.gpu_skinned.clear();
                    self.hair.sims.clear();
                    self.hair.facial_binds.clear();
                    self.hair.facial_expr_dirty = false;
                    self.hair.sim_steps_done = 0;
                    self.hair.physics_was_on = false;
                    self.hair_head.invalidate();
                    self.hair.status = e;
                }
            }
        }
        let want = self.hair.want_key();
        if self.hair.loading || self.hair.key == want {
            return;
        }
        self.hair.key = want;
        if self.hair.selected.is_empty() {
            self.hair.gpu.clear();
            self.hair.gpu_skinned.clear();
            self.hair.sims.clear();
            self.hair.facial_binds.clear();
            self.hair.facial_expr_dirty = false;
            self.hair.sim_steps_done = 0;
            self.hair.physics_was_on = false;
            self.hair_head.invalidate();
            self.hair.status.clear();
            return;
        }
        self.hair.loading = true;
        if std::env::var_os("SIXNG_DEBUG_FUR").is_some() {
            eprintln!("[hair] loading {} groom(s)", self.hair.selected.len());
        }
        let ws = Workspace::new(&self.game, &self.work);
        let idx = self.indexes.clone();
        let slot = self.hair.pending.clone();
        let dir = self.cache_dir().join("grooms");
        let (sel, hw, rgb) = (
            self.hair.selected.clone(),
            self.hair.width_mm / 1000.0,
            self.hair.colour,
        );
        let skin = if self.hair.skin_colour { self.hair.skin.clone() } else { Default::default() };
        // for an animal's chosen fur variants, map each groom offset to its
        // fur variant placeholder name so we can resolve its colour & parameter
        // sets from the game's asset registries (`hairsets`) automatically
        let mut fur_variant_of: HashMap<u64, String> = HashMap::new();
        if let Some(fl) = &self.hair.fur {
            for pick in &self.hair.fur_pick {
                if let Some(v) = fl.variants.iter().find(|v| v.name == *pick) {
                    for &g in &v.grooms {
                        fur_variant_of.entry(g).or_insert_with(|| v.name.clone());
                    }
                }
            }
        }
        // Active character head drawable + per-groom placeholder map so shared generic
        // rig grooms (brows, lashes, beard, shared hair) conform from the rig's canonical
        // base head onto the character's sculpted head mesh in the live viewer too.
        let head_target: Option<(u64, String, String)> = self.loaded.as_ref().and_then(|l| {
            let head_opt = l.parts.iter().find(|o| l.selected.contains(&o.off) && sixng_core::headskin::is_head(&o.name))?;
            let prefix = l
                .base
                .split_once("#outfit:")
                .map(|(_, r)| r.split('#').next().unwrap_or(r))
                .unwrap_or("")
                .to_string();
            Some((head_opt.off, head_opt.name.clone(), prefix))
        });
        let mut groom_placeholder: HashMap<u64, String> = HashMap::new();
        let mut groom_mat_map_preset: HashMap<u64, u32> = HashMap::new();
        let mut groom_garment: HashMap<u64, String> = HashMap::new();
        if let Some(l) = self.loaded.as_ref() {
            for h in l.hair_picks() {
                for &g in &h.grooms {
                    groom_placeholder.entry(g).or_insert_with(|| h.placeholder.clone());
                    if let Some(mm) = h.mat_map_preset {
                        groom_mat_map_preset.entry(g).or_insert(mm);
                    }
                    if h.garment_fur {
                        groom_garment.entry(g).or_insert_with(|| h.placeholder.to_ascii_lowercase());
                    }
                }
            }
        }
        let garment_skins = self.hair.garment_skins.clone();
        let is_animal_model = self.hair.fur.is_some();
        // the coat: automatic fur (coloured from the skin) and hand-picked
        // grooms (one colour)
        let coat_on = self.hair.full_coat;
        let (density, width_scale) = (self.hair.density.clamp(0.05, 1.0), self.hair.width_mm / 3.0);
        let note = self.hair.coat_note.clone();
        let (hat, under_hat) = (self.hair.hat.clone(), self.hair.under_hat.clone());
        let collide = self.hair.collide.clone();
        let rig = self.hair.rig.clone();
        let head_joint = self.hair.head_joint;
        let tones = self.hair.tones_drawn();
        let own: HashMap<u64, [f32; 3]> = self.hair.groom_colours().into_iter().map(|(g, c)| (g, c.0)).collect();
        // The game's strand tables (colour and parameter ramps and sets, hair LOD presets) are read from the
        // game's own files (`hairtables`, cached in the index folder) when the hair is built. Overrides for
        // research: SIXNG_HAIR_DATA=<json> and SIXNG_HAIR_LOD=<json> take parsed tables from files;
        // SIXNG_HAIR_COLOURSET=<name> forces one colour set; SIXNG_HAIR_PARAMSETS=hair=<set>,brows=<set>
        // names the parameter set per slot over the one the hair asset names (`hairsets`; for a piece of no
        // known asset: `DEFAULT_PARAMSETS`); SIXNG_FUR_SETS=<colour set>,<parameter set> gives an animal's strands those sets.
        let joaat = sixng_core::meta7a::joaat;
        let env_data: Option<serde_json::Value> = std::env::var("SIXNG_HAIR_DATA").ok().and_then(|f| serde_json::from_slice(&std::fs::read(f).ok()?).ok());
        // SIXNG_HAIR_SUM=1 lights every strand by the hair lighting, whatever its set's UseStandardBsdf says
        let force_hair_sum = std::env::var("SIXNG_HAIR_SUM").is_ok();
        let force_colour: Option<u32> = std::env::var("SIXNG_HAIR_COLOURSET").ok().map(|n| joaat(&n.to_ascii_lowercase()));
        let env_params: Option<HashMap<String, u32>> = std::env::var("SIXNG_HAIR_PARAMSETS").ok().map(|s| s.split(',').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), joaat(&v.to_ascii_lowercase()))).collect());
        let default_params: HashMap<String, u32> = DEFAULT_PARAMSETS.iter().map(|(k, v)| (k.to_string(), joaat(&v.to_ascii_lowercase()))).collect();
        // the parameter set of a piece: the forced one, else its asset's, else the slot's default
        let param_of = move |t: &HairTone| -> Option<u32> {
            match &env_params {
                Some(m) => m.get(&t.slot).copied(),
                None => (t.param != 0).then_some(t.param).or_else(|| default_params.get(&t.slot).copied()),
            }
        };
        // SIXNG_HAIR_LOD=<json of the parsed hair LOD presets> applies the game's strand count rule to a character's pieces
        // (head hair by the preset Default: whether its items name another one is not traced; brows, lashes, beard and
        // body hair by the presets of those names) and to an animal's fur given with SIXNG_FUR_SETS (the preset Animal)
        let env_lod: Option<serde_json::Value> = std::env::var("SIXNG_HAIR_LOD").ok().and_then(|f| serde_json::from_slice(&std::fs::read(f).ok()?).ok());
        let fur_sets: Option<(u32, u32)> = std::env::var("SIXNG_FUR_SETS").ok().and_then(|s| s.split_once(',').map(|(c, p)| (joaat(&c.to_ascii_lowercase()), joaat(&p.to_ascii_lowercase()))));
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = (|| -> anyhow::Result<(Vec<(glb::Model, Option<LiveHairPiece>, u64, usize, bool)>, Option<Arc<serde_json::Value>>)> {
                let (a, ix) = index_for(&ws, "packs", &idx)?;
                std::fs::create_dir_all(&dir)?;
                // the game's tables (unless given by file); without them the hair keeps its stored preset colours
                let game_tables = if env_data.is_some() && env_lod.is_some() { None } else {
                    match sixng_core::hairtables::load_or_build(&ws, &a) {
                        Ok(v) => Some(v),
                        Err(e) => { eprintln!("[hair] strand tables not read: {e:#}"); None }
                    }
                };
                let strand_data: Option<Arc<sixng_core::hairtone::StrandData>> = env_data.as_ref().or(game_tables.as_ref()).map(|v| Arc::new(sixng_core::hairtone::StrandData::from_json(v)));
                let lod_presets: Option<serde_json::Value> = env_lod.clone().or_else(|| game_tables.as_ref().map(|v| v["lod_presets"].clone()));
                // automatic animal fur colour & parameter sets from the game's asset registries (`hairsets`)
                let fur_asset_sets = (!fur_variant_of.is_empty() && fur_sets.is_none()).then(|| sixng_core::hairsets::get(&ws.work, &a, &ix.entries));
                let fur_preset_guids: HashMap<String, u64> = if fur_asset_sets.is_some() {
                    sixng_core::partskin::get(&ws.game)
                        .ok()
                        .map(|ps| ps.sets.iter().flat_map(|s| &s.presets).filter(|p| p.guid != 0).filter_map(|p| p.own.as_ref().map(|o| (o.to_ascii_lowercase(), p.guid))).collect())
                        .unwrap_or_default()
                } else {
                    HashMap::new()
                };
                let fur_sets_for = |off: u64| -> Option<(u32, u32)> {
                    if let Some(f) = fur_sets {
                        return Some(f);
                    }
                    let sets = fur_asset_sets?;
                    let vname = fur_variant_of.get(&off)?;
                    let s = sets.of(sixng_core::meta7a::asset_id(vname)).or_else(|| fur_preset_guids.get(&vname.to_ascii_lowercase()).and_then(|&g| sets.of(g)))?;
                    Some((s.colour, s.param))
                };
                if std::env::var("SIXNG_DEBUG_HAIR").is_ok() { eprintln!("strand tables: {:?}, LOD presets {}", strand_data.as_ref().map(|d| d.counts()), lod_presets.as_ref().and_then(|v| v.as_object()).map_or(0, |m| m.len())); }
                // research: SIXNG_NO_STRANDS=1 draws no strand pieces (to see the skin under them)
                let grooms: Vec<(u64, sixng_core::groom::Groom)> = sel.iter().filter(|_| std::env::var("SIXNG_NO_STRANDS").is_err()).map(|&off| sixng_core::groom::load(&a, &ix.entries, off).map(|g| (off, g))).collect::<anyhow::Result<_>>()?;
                let head_entry: Option<(&sixng_core::scan::Entry, String, String)> = head_target.as_ref().and_then(|(hoff, hname, pfx)| {
                    let e = ix.entries.iter().find(|e| e.off == *hoff)?;
                    Some((e, hname.clone(), pfx.clone()))
                });
                let mut head_conforms: std::collections::HashMap<String, Option<sixng_core::hairexport::HeadConform>> =
                    std::collections::HashMap::new();
                let mut mat_maps: std::collections::HashMap<u64, Option<sixng_core::groom::MatMap>> =
                    std::collections::HashMap::new();
                let stored: usize = grooms.iter().map(|g| g.1.stored_strands()).sum();
                let stored_segs: usize = grooms
                    .iter()
                    .map(|g| g.1.stored_strands().saturating_mul(g.1.points_per_strand.saturating_sub(1).max(1)))
                    .sum();
                let share = coat_share(density, stored, stored_segs);
                let mut drawn = 0;
                let mut out = Vec::new();
                for (off, mut g) in grooms {
                    let garment_surf: Option<&GarmentSurface> = groom_garment
                        .get(&off)
                        .and_then(|ph| garment_skins.get(ph).or_else(|| garment_skins.get(ph.trim_end_matches("_full"))));
                    if let Some(gs) = garment_surf {
                        // Deform clothing-with-fur guides into the garment's active
                        // body-shape pose BEFORE rest_pts, settling, UV/surface colour
                        // lookup, coat growth, and Pose/Animation rig binding.
                        gs.deform_groom(&mut g);
                    }
                    if let (Some((he, hname, pfx)), Some(ph)) = (&head_entry, groom_placeholder.get(&off)) {
                        if let Some(gcls) = sixng_core::hairexport::shared_groom_rig_class(ph, hname, pfx) {
                            let hc = head_conforms.entry(gcls.clone()).or_insert_with(|| {
                                sixng_core::hairexport::HeadConform::from_archive_for_class(&a, &ix.entries, he, &gcls)
                            });
                            if let Some(hc) = hc.as_ref() {
                                hc.conform_groom(&mut g);
                            }
                        }
                    }
                    // Capture stored bind-pose guides before static settling so live XPBD
                    // physics keeps exact rest targets while starting from the settled pose.
                    let rest_pts = g.points.clone();
                    let crown_for_sim = hat.as_ref().filter(|_| under_hat.contains(&off)).and_then(|h| h.crown);
                    // the guides as the game's strand simulation settles them on a still character (gravity,
                    // rest lengths, the pull back to the stored shape, the body's colliders); research:
                    // SIXNG_HAIR_NO_SIM=1 keeps the stored guides
                    if coat_on && std::env::var_os("SIXNG_HAIR_NO_SIM").is_none() {
                        // scalp hair under a hat stays inside its crown
                        let settled = g.settle_in(collide.as_deref(), crown_for_sim.as_ref());
                        if std::env::var("SIXNG_DEBUG_HAIR").is_ok() { eprintln!("coat {off:x}: settled {settled}"); }
                    }
                    // scalp hair stays under the hat (3 mm inside its lining)
                    if let Some(h) = hat.as_ref().filter(|_| under_hat.contains(&off)) {
                        h.press_strands(&mut g.points, g.points_per_strand, 0.003);
                    }
                    // linear colour from the sRGB picker value
                    let lin = own.get(&off).copied().unwrap_or(rgb).map(|c| c.powf(2.2));
                    let p = dir.join(format!("{off:x}.glb"));
                    let nearest = |r: [f32; 3], skin: &[([f32; 3], [u8; 3])]| {
                        let d = |p: &[f32; 3]| (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                        skin.iter().min_by(|a, b| d(&a.0).total_cmp(&d(&b.0))).map_or([255; 3], |x| x.1)
                    };
                    let mut lod: Option<glb::StrandLod> = None;
                    let mut built_coat: Option<sixng_core::groom::Coat> = None;
                    let glb_bytes = if coat_on && g.stored_strands() > 0 {
                        let k = g.points_per_strand.max(1);
                        let one = lin.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        let cols: Vec<[u8; 3]> = match tones.get(&off) {
                            // a character's hair: the two colours of its preset
                            Some(t) if garment_surf.is_none() => t.strands(&g),
                            _ => (0..g.strands)
                                .map(|s| {
                                    if let Some(gs) = garment_surf {
                                        gs.nearest_u8(g.points[s * k])
                                    } else if skin.is_empty() {
                                        one
                                    } else {
                                        nearest(g.points[s * k], &skin)
                                    }
                                })
                                .collect(),
                        };
                        // Long hair has many points per strand: keep one groom
                        // under about 1.5 million ribbon vertices (a vertex
                        // buffer may not exceed 256 MiB). Exempt small facial
                        // grooms (lashes, brows <= 2,000 strands) from the
                        // global COAT_STRANDS throttle so dense scalp hair
                        // never thins eyelashes or eyebrows.
                        let piece_share = if g.stored_strands() <= 2_000 { density } else { share };
                        let piece_share = piece_share.min(750_000.0 / (g.stored_strands() * k).max(1) as f32);
                        let wardrobe_mm = groom_mat_map_preset
                            .get(&off)
                            .and_then(|&preset| game_tables.as_ref().and_then(|gt| sixng_core::hairtables::resolve_material_map_texture(gt, preset)))
                            .map(|(_, h)| h);
                        let mm_hash = if let Some(h) = wardrobe_mm {
                            if mat_maps.entry(h).or_insert_with(|| sixng_core::groom::MatMap::load(&ws.game, h)).is_some() {
                                h
                            } else if g.mat_map != 0 {
                                mat_maps.entry(g.mat_map).or_insert_with(|| sixng_core::groom::MatMap::load(&ws.game, g.mat_map));
                                g.mat_map
                            } else {
                                0
                            }
                        } else if g.mat_map != 0 {
                            mat_maps.entry(g.mat_map).or_insert_with(|| sixng_core::groom::MatMap::load(&ws.game, g.mat_map));
                            g.mat_map
                        } else {
                            0
                        };
                        let mat_map = (mm_hash != 0).then(|| mat_maps.get(&mm_hash).and_then(|o| o.as_ref())).flatten();
                        let mut coat = g.coat_with_mat_map(piece_share, collide.as_deref(), mat_map);
                        // noise, curl and clumping move grown strands off the
                        // pressed guides: press them again
                        if let Some(h) = hat.as_ref().filter(|_| under_hat.contains(&off)) {
                            h.press_strands(&mut coat.points, k, 0.003);
                        }
                        drawn += coat.guides.len();
                        // fewer strands than stored: wider ones, for the same cover
                        let base = if g.width > 0.0 { g.width } else { 0.0003 };
                        let w = (base / share.max(1e-3)).clamp(base, 0.004) * width_scale;
                        let var = |s: usize| (coat.variants.get(s).copied().unwrap_or(0) & 3) as usize;
                        // with the game's tables the strand keeps its own width (Thickness x curve): the game's divisor on it
                        // reads as 1 in the normal state (its per-instance scale is not fully read), and drawing fewer
                        // strands does not widen the rest
                        let share_widen = 1.0f32;
                        if std::env::var("SIXNG_DEBUG_HAIR").is_ok() { let mut h = [0usize; 4]; for s in 0..coat.guides.len() { h[var(s)] += 1; } let mut st: std::collections::BTreeMap<[u8; 4], usize> = Default::default(); for p in &g.pick_steps { *st.entry(*p).or_default() += 1; } eprintln!("coat {off:x}: stored {} k {} share {share:.3} width {:.2} mm (base {:.2} mm) tint weight {:.3} mat_map {:016x} ({}) variants {h:?} thresholds {:?}", g.stored_strands(), k, w * 1000.0, base * 1000.0, g.tint_weight, mm_hash, mat_map.is_some(), st.iter().take(6).collect::<Vec<_>>()); eprintln!("  head +0x20 {:x} +0x24 {:x} clump {} styles {:?}", g.head.get(0x20..0x24).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())), g.head.get(0x24..0x28).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())), g.clump_type, g.styles.iter().map(|s| (s.lo, s.hi, s.samples.len())).collect::<Vec<_>>()); }
                        // the atlas colour is stored sRGB-encoded: the linear base colour is its sRGB decode
                        let lin8 = |c: [f32; 3], m: [u8; 3]| -> [u8; 4] { [0, 1, 2].map(|q| ({ let x = c[q].clamp(0.0, 1.0); if x < 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) } } * m[q] as f32 + 0.5) as u8).iter().copied().chain([255u8]).collect::<Vec<u8>>().try_into().unwrap() };
                        let blend = |s: usize| -> [u8; 3] {
                            let (gd, wt) = coat.guides[s];
                            let at = |i: u32| cols.get(i as usize).copied().unwrap_or([255; 3]);
                            let (a, b, d) = (at(gd[0]), at(gd[1]), at(gd[2]));
                            [0, 1, 2].map(|q| (a[q] as f32 * wt[0] + b[q] as f32 * wt[1] + d[q] as f32 * wt[2] + 0.5) as u8)
                        };
                        let name = format!("coat_{off:x}");
                        lod = None;
                        // Resolve the groom's own `HairLODPresetDatabase` entry (`sys+0xCC`),
                        // falling back to slot/animal defaults when absent.
                        let exact_lod: Option<(&str, &serde_json::Value)> = if env_lod.is_none() {
                            game_tables.as_ref().and_then(|gt| sixng_core::hairtables::resolve_lod_preset(gt, g.lod_preset))
                        } else {
                            None
                        };
                        let thick_from_lod = |lp_val: Option<&serde_json::Value>, fallback: f32| -> f32 {
                            match lp_val.and_then(|v| v.get("TargetThickness")).and_then(|v| v.as_f64()) {
                                Some(tt) if tt <= 0.32 => 2.0,
                                Some(tt) if tt <= 0.85 => 1.0,
                                Some(_) => 0.0,
                                None => fallback,
                            }
                        };
                        let garment_uv_surf = garment_surf.and_then(|gs| gs.matching_uv_surface(&g));
                        let coat_uvs: Vec<[f32; 2]> = if garment_uv_surf.is_some() {
                            sixng_core::hairexport::coat_uvs(&g, &coat)
                        } else {
                            Vec::new()
                        };
                        let garment_rgb = |s: usize| -> [u8; 3] {
                            let Some(gs) = garment_surf else { return [255; 3] };
                            if let Some(si) = garment_uv_surf {
                                if let Some(c) = coat_uvs.get(s).and_then(|&u| gs.sample_uv_surface_u8(si, u)) {
                                    return c;
                                }
                            }
                            blend(s)
                        };
                        let garment_pf = |_s: usize, f: f32| {
                            let mut pv = garment_fur_fallback_params(g.width, f);
                            pv[3] *= share_widen;
                            pv
                        };
                        let bytes = match (tones.get(&off), strand_data.as_deref()) {
                            // a character's hair (or clothing-with-fur) with the game's tables:
                            // clothing-with-fur pieces whose colour set is pure white
                            // (`Albedo_White_000`, `Fur_Albedo_White_00`, `Pure_White`) multiply by
                            // the underlying garment's baked/tinted albedo (`mix(C, C * T, tint_weight)`),
                            // while coloured wig/mask sets (e.g. `Neon_Red_002`) render directly.
                            (Some(t), Some(d)) if d.colour_set(force_colour.unwrap_or(t.set)).is_some() => {
                                let cs = d.colour_set(force_colour.unwrap_or(t.set)).unwrap();
                                let pn = param_of(t);
                                let ps = pn.and_then(|n| d.param_set(n));
                                let is_garment = groom_garment.contains_key(&off);
                                let fallback_lod_name = if is_garment {
                                    "Animal"
                                } else {
                                    match t.slot.as_str() { "brows" => "Brows", "lashes" => "Lashes", "beard" => "Beard", "body hair" => "BodyHair", _ => "Default" }
                                };
                                let lod_entry = exact_lod.map(|(_, v)| v).or_else(|| lod_presets.as_ref().map(|lp| &lp[fallback_lod_name]));
                                let fallback_thick = if is_garment {
                                    0.0
                                } else {
                                    match t.slot.as_str() { "brows" | "lashes" | "beard" => 1.0, "body hair" => 2.0, _ => 0.0 }
                                };
                                let thick = thick_from_lod(lod_entry, fallback_thick);
                                let lit = pn.and_then(|n| d.param_flags(n)).map_or(2.0, |(std, fs)| if std && !force_hair_sum { 1000.0 + fs } else { 1.0 + fs });
                                if std::env::var("SIXNG_DEBUG_HAIR").is_ok() { eprintln!("coat {off:x}: slot {:?} lod={:?} (hash {:08x}) lighting flag {lit} (sets flags {:?}, forced hair sum {force_hair_sum})", t.slot, exact_lod.map_or(fallback_lod_name, |(n, _)| n), g.lod_preset, pn.map(|n| d.param_flags(n))); }
                                if let (Some(ps), Some(lp_val)) = (ps, lod_entry) {
                                    lod = strand_lod(lp_val, &ps[0], &coat);
                                }
                                if lod.is_none() && is_garment && garment_surf.is_some() {
                                    lod = Some(garment_fur_fallback_lod(g.width, &coat));
                                }
                                let pf = |s: usize, f: f32| { let r = &ps.unwrap()[var(s)]; let v = r.at(f); [v[0], v[1], v[2], r.width * v[3].max(0.05) * share_widen, lit, thick] };
                                let params_fn: Option<&dyn Fn(usize, f32) -> [f32; 6]> = if ps.is_some() {
                                    Some(&pf)
                                } else if is_garment && garment_surf.is_some() {
                                    Some(&garment_pf)
                                } else {
                                    None
                                };
                                let use_garment_albedo = is_garment
                                    && garment_surf.is_some()
                                    && sixng_core::hairexport::is_albedo_tinted_colour_set(cs);
                                if use_garment_albedo {
                                    let tint_mul = |s: usize| garment_rgb(s).map(|m| (m as f32 * g.tint_weight + 255.0 * (1.0 - g.tint_weight) + 0.5) as u8);
                                    g.coat_glb_ramped(&name, &coat, w, &|s, f| lin8(cs[var(s)].at(f), tint_mul(s)), params_fn, serde_json::json!({}))
                                } else {
                                    g.coat_glb_ramped(&name, &coat, w, &|s, f| lin8(cs[var(s)].at(f), [255; 3]), params_fn, serde_json::json!({}))
                                }
                            }
                            // a clothing-with-fur piece whose asset has a parameter set (or falls back
                            // to rough camera-facing fur parameters when tables are incomplete):
                            // tint directly from the underlying garment albedo
                            (Some(t), Some(d)) if groom_garment.contains_key(&off) && garment_surf.is_some() => {
                                let pn = param_of(t);
                                let ps = pn.and_then(|n| d.param_set(n));
                                let lod_entry = exact_lod.map(|(_, v)| v).or_else(|| lod_presets.as_ref().map(|lp| &lp["Animal"]));
                                let thick = thick_from_lod(lod_entry, 0.0);
                                let lit = pn.and_then(|n| d.param_flags(n)).map_or(2.0, |(std, fs)| if std && !force_hair_sum { 1000.0 + fs } else { 1.0 + fs });
                                if let (Some(ps), Some(lp_val)) = (ps, lod_entry) {
                                    lod = strand_lod(lp_val, &ps[0], &coat);
                                }
                                if lod.is_none() {
                                    lod = Some(garment_fur_fallback_lod(g.width, &coat));
                                }
                                let pf = |s: usize, f: f32| { let r = &ps.unwrap()[var(s)]; let v = r.at(f); [v[0], v[1], v[2], r.width * v[3].max(0.05) * share_widen, lit, thick] };
                                let params_fn: &dyn Fn(usize, f32) -> [f32; 6] = if ps.is_some() { &pf } else { &garment_pf };
                                g.coat_glb_ramped(&name, &coat, w, &|s, _f| { let c = garment_rgb(s); [c[0], c[1], c[2], 255] }, Some(params_fn), serde_json::json!({}))
                            }
                            // a character's hair without them: the appearance preset of each strand's variant
                            // (using tapered camera-facing fallback widths for facial slots so lashes/brows/stubble
                            // never render as raw 0.60 mm flat ribbons on non-TOC installs)
                            (Some(t), _) if !groom_garment.contains_key(&off) => {
                                if facial_hair_fallback_params(&t.slot, g.width, 0.0).is_some() {
                                    let facial_pf = |_s: usize, f: f32| {
                                        let mut pv = facial_hair_fallback_params(&t.slot, g.width, f).unwrap();
                                        pv[3] *= share_widen;
                                        pv
                                    };
                                    g.coat_glb_ramped(&name, &coat, w, &|s, f| t.rgb(coat.variants.get(s).copied().unwrap_or(0), f), Some(&facial_pf), serde_json::json!({}))
                                } else {
                                    g.coat_glb_with(&name, &coat, w, &|s, f| t.rgb(coat.variants.get(s).copied().unwrap_or(0), f), serde_json::json!({}))
                                }
                            }
                            // an animal's strands with the game's tables: the colour and parameter sets the fur asset
                            // names (`hairsets`, or `SIXNG_FUR_SETS` override), mixed with the body skin under the root:
                            // colour = mix(C, C x T, tint_weight) as the game's strand resolve does (item tag 2f9afe84
                            // names the body component; tint_weight is groom system +0x12C).
                            (None, Some(d)) if fur_sets_for(off).is_some_and(|f| d.colour_set(f.0).is_some() || d.param_set(f.1).is_some()) => {
                                let (cn, pn) = fur_sets_for(off).unwrap();
                                let (cs, ps) = (d.colour_set(cn), d.param_set(pn));
                                let lod_entry = exact_lod.map(|(_, v)| v).or_else(|| lod_presets.as_ref().map(|lp| &lp["Animal"]));
                                let thick = thick_from_lod(lod_entry, 0.0);
                                if let (Some(ps), Some(lp_val)) = (ps, lod_entry) {
                                    lod = strand_lod(lp_val, &ps[0], &coat);
                                }
                                let lit = d.param_flags(pn).map_or(2.0, |(std, fs)| if std && !force_hair_sum { 1000.0 + fs } else { 1.0 + fs });
                                if std::env::var("SIXNG_DEBUG_HAIR").is_ok() { eprintln!("coat {off:x}: animal fur sets colour={cn:08x} ({}) param={pn:08x} ({}) lod={:?} (hash {:08x}) lighting flag {lit} skin={}", cs.is_some(), ps.is_some(), exact_lod.map_or("Animal", |(n, _)| n), g.lod_preset, !skin.is_empty()); }
                                let pf = |s: usize, f: f32| { let r = &ps.unwrap()[var(s)]; let v = r.at(f); [v[0], v[1], v[2], r.width * v[3].max(0.05) * share_widen, lit, thick] };
                                let tint_mul = |s: usize| if skin.is_empty() { [255u8; 3] } else { blend(s).map(|m| (m as f32 * g.tint_weight + 255.0 * (1.0 - g.tint_weight) + 0.5) as u8) };
                                g.coat_glb_ramped(&name, &coat, w, &|s, f| match cs { Some(cs) => lin8(cs[var(s)].at(f), tint_mul(s)), None => { let c = blend(s); [c[0], c[1], c[2], 255] } }, ps.map(|_| &pf as &dyn Fn(usize, f32) -> [f32; 6]), serde_json::json!({}))
                            }
                            // clothing-with-fur without strand tables or tones (e.g. non-TOC installs):
                            // sample the tinted garment texture by root_uv and render with camera-facing
                            // rough-fur fallback parameters + LOD rule instead of wide flat un-ramped ribbons
                            _ if groom_garment.contains_key(&off) && garment_surf.is_some() => {
                                lod = Some(garment_fur_fallback_lod(g.width, &coat));
                                g.coat_glb_ramped(&name, &coat, w, &|s, _f| { let c = garment_rgb(s); [c[0], c[1], c[2], 255] }, Some(&garment_pf), serde_json::json!({}))
                            }
                            _ => g.coat_glb(&name, &coat, w, &cols, serde_json::json!({})),
                        };
                        built_coat = Some(coat);
                        bytes
                    } else if let Some(gs) = garment_surf {
                        let k = g.points_per_strand.max(1);
                        let surf_i = gs.matching_uv_surface(&g);
                        let cols: Vec<[u8; 3]> = (0..g.strands)
                            .map(|s| {
                                surf_i
                                    .and_then(|si| g.root_uv.get(s).and_then(|&u| gs.sample_uv_surface_u8(si, u)))
                                    .unwrap_or_else(|| gs.nearest_u8(g.points[s * k]))
                            })
                            .collect();
                        g.ribbon_glb_coloured(&format!("groom_{off:x}"), hw, &cols, serde_json::json!({}))
                    } else if let Some(t) = tones.get(&off) {
                        g.ribbon_glb_coloured(&format!("groom_{off:x}"), hw, &t.strands(&g), serde_json::json!({}))
                    } else if skin.is_empty() {
                        g.ribbon_glb(&format!("groom_{off:x}"), hw, lin, serde_json::json!({}))
                    } else {
                        // each strand takes the colour of the nearest skin sample to its root
                        let k = g.points_per_strand.max(1);
                        let cols: Vec<[u8; 3]> = (0..g.strands)
                            .map(|s| {
                                let r = g.points[s * k];
                                let d = |p: &[f32; 3]| (p[0] - r[0]).powi(2) + (p[1] - r[1]).powi(2) + (p[2] - r[2]).powi(2);
                                skin.iter().min_by(|a, b| d(&a.0).total_cmp(&d(&b.0))).map_or([255; 3], |x| x.1)
                            })
                            .collect();
                        g.ribbon_glb_coloured(&format!("groom_{off:x}"), hw, &cols, serde_json::json!({}))
                    };
                    sixng_core::atomic::write(&p, glb_bytes)?;
                    let mut gm = glb::load(&p, &dir)?;
                    if let Some(mut l) = lod.filter(|l| gm.meshes.len() == 1 && l.strands > 0 && gm.meshes[0].indices.len() as u32 % l.strands == 0) {
                        // the piece's extent: the largest half-size of its box
                        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
                        for v in &gm.meshes[0].verts {
                            for q in 0..3 {
                                lo[q] = lo[q].min(v.pos[q]);
                                hi[q] = hi[q].max(v.pos[q]);
                            }
                        }
                        l.radius = 0.5 * (0..3).map(|q| (hi[q] - lo[q]).max(0.0)).fold(0.0, f32::max);
                        if std::env::var("SIXNG_DEBUG_HAIR").is_ok() {
                            eprintln!("coat {off:x}: count rule version {} t {:.2e} m extent {:.2} m", l.version, l.t, l.radius);
                        }
                        gm.meshes[0].strand_lod = Some(l);
                    }
                    let garment_name = groom_garment.get(&off).map(String::as_str);
                    let use_full_rig = is_animal_model || garment_name.is_some();
                    if let Some(r) = rig.as_ref().filter(|_| use_full_rig) {
                        r.bind_groom_for(&mut gm, &g, built_coat.as_ref(), garment_name);
                    }
                    let is_skinned_rig = !gm.joints.is_empty();
                    let live_piece = if let (Some(coat), true) = (built_coat.as_ref(), g.sim.is_some()) {
                        if gm.meshes.len() == 1 && gm.meshes[0].verts.len() == coat.guides.len() * coat.k * 2 && coat.k > 0 {
                            let k = g.points_per_strand.max(1);
                            let guide_skin: Vec<([u16; 4], [f32; 4])> = if let Some(r) = rig.as_ref().filter(|_| use_full_rig) {
                                (0..g.strands)
                                    .map(|s| {
                                        if let Some((j, wb)) = g.guide_skin(s, &r.joint_by_hash) {
                                            let sum = wb.iter().map(|&x| x as f32).sum::<f32>().max(1.0);
                                            (j, wb.map(|x| x as f32 / sum))
                                        } else if let Some((j, wb)) = r.nearest_for(sixng_core::hairsim::rage_to_yup(rest_pts[s * k]), garment_name) {
                                            let sum = wb.iter().map(|&x| x as f32).sum::<f32>().max(1.0);
                                            (j, wb.map(|x| x as f32 / sum))
                                        } else {
                                            ([0; 4], [1.0, 0.0, 0.0, 0.0])
                                        }
                                    })
                                    .collect()
                            } else {
                                vec![([head_joint, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]); g.strands]
                            };
                            sixng_core::hairsim::HairSim::new(
                                &g,
                                rest_pts,
                                g.points.clone(),
                                guide_skin,
                                collide.as_deref(),
                                crown_for_sim,
                                use_full_rig && rig.is_some(),
                            )
                            .map(|sim| {
                                let deform = sixng_core::hairsim::CoatDeformer::from_coat(coat, &g.points);
                                let base_verts = gm.meshes[0].verts.clone();
                                let out_verts = base_verts.clone();
                                let centrelines = vec![([0.0; 3], [0.0; 3], [0.0; 3]); coat.guides.len() * coat.k];
                                LiveHairPiece { sim, deform, base_verts, centrelines, out_verts, dirty_gpu: false }
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let verts_per_strand = if let Some(coat) = built_coat.as_ref() {
                        coat.k * 2
                    } else {
                        g.points_per_strand * 4
                    };
                    out.push((gm, live_piece, off, verts_per_strand, is_skinned_rig));
                }
                *note.lock().unwrap() = if coat_on && stored > 0 { format!("coat: {drawn} of the {stored} stored strands drawn") } else { String::new() };
                Ok((out, game_tables.map(Arc::new)))
            })()
            .map_err(|e| format!("hair: {e:#}"));
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    /// "Find grooms on this model": for people, whose hair has no decoded
    /// link. Lists the groom pieces whose roots lie on the loaded mesh, in
    /// archive order with a gap between runs (the pieces of one style are
    /// neighbours), to tick on and off.
    fn hair_fit_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(r) = self.hair.fits_pending.lock().unwrap().take() {
            self.hair.fitting = false;
            self.hair.fits = Some(r);
        }
        if self.hair.fur.is_some() || self.loaded.is_none() {
            return;
        }
        // automation: start the fit, then show the run with the most strands
        let auto_start = self.auto.find_hair && !self.hair.fitting && self.hair.fits.is_none();
        if let (true, Some(Ok(list))) = (self.auto.find_hair, &self.hair.fits) {
            let mut runs: Vec<Vec<&sixng_core::furlink::OnSkin>> = Vec::new();
            for g in list {
                match runs.last_mut() {
                    Some(r) if r.last().is_some_and(|p| g.piece == p.piece + 1) => r.push(g),
                    _ => runs.push(vec![g]),
                }
            }
            if let Some(r) = runs.iter().filter(|r| r.len() <= 8).max_by_key(|r| r.iter().map(|g| g.strands).sum::<u32>()) {
                self.hair.selected = r.iter().map(|g| g.off).collect();
                // let the screenshot wait for these grooms
                self.frames_since_load = 0;
                if std::env::var_os("SIXNG_DEBUG_FUR").is_some() {
                    eprintln!("[hair] picked run #{} with {} piece(s)", r[0].piece, r.len());
                }
            }
            self.auto.find_hair = false;
        } else if matches!(self.hair.fits, Some(Err(_))) {
            self.auto.find_hair = false;
        }
        if self.hair.fitting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("fitting grooms to the model …");
            });
        } else if ui.button("Find grooms on this model").on_hover_text("Lists the grooms whose strand roots lie on this mesh (a head, or a whole character). Hair made for this head shape fits; which style a character wears is not decoded.").clicked() || auto_start {
            let pts: Vec<[f32; 3]> = self
                .loaded
                .as_ref()
                .map(|l| {
                    let p: Vec<[f32; 3]> = l.model.meshes.iter().flat_map(|me| sixng_core::furlink::skin_points(&me.verts.iter().map(|v| [v.pos[0], -v.pos[2], v.pos[1]]).collect::<Vec<_>>(), &me.indices)).collect();
                    let step = (p.len() / 60_000).max(1);
                    p.into_iter().step_by(step).collect()
                })
                .unwrap_or_default();
            self.hair.fitting = true;
            let (ws, idx, slot, work, ctx) = (Workspace::new(&self.game, &self.work), self.indexes.clone(), self.hair.fits_pending.clone(), PathBuf::from(&self.work), ui.ctx().clone());
            std::thread::spawn(move || {
                let r = index_for(&ws, "packs", &idx).and_then(|(a, ix)| sixng_core::furlink::on_skin(&work, &a, &ix.entries, &pts)).map_err(|e| format!("{e:#}"));
                *slot.lock().unwrap() = Some(r);
                ctx.request_repaint();
            });
        }
        match &self.hair.fits {
            Some(Err(e)) => {
                ui.label(egui::RichText::new(e).weak());
            }
            Some(Ok(list)) if list.is_empty() => {
                ui.label(egui::RichText::new("No groom lies on this mesh.").weak());
            }
            Some(Ok(list)) => {
                // runs of neighbouring pieces: one row each
                let mut runs: Vec<Vec<sixng_core::furlink::OnSkin>> = Vec::new();
                for g in list {
                    match runs.last_mut() {
                        Some(r) if r.last().is_some_and(|p| g.piece == p.piece + 1) => r.push(g.clone()),
                        _ => runs.push(vec![g.clone()]),
                    }
                }
                ui.label(egui::RichText::new(format!("{} groom pieces in {} runs lie on this mesh. The pieces of one style are neighbours, but styles made for the same head follow each other without a marker: a short run is one style, a long run is many (open it and tick pieces).", list.len(), runs.len())).weak().small());
                egui::ScrollArea::vertical().id_salt("hair_fits").max_height(260.0).show(ui, |ui| {
                    for r in &runs {
                        let offs: Vec<u64> = r.iter().map(|g| g.off).collect();
                        let n_on = offs.iter().filter(|o| self.hair.selected.contains(o)).count();
                        let strands: u32 = r.iter().map(|g| g.strands).sum();
                        let longest = r.iter().map(|g| g.length_mm).fold(0.0, f32::max);
                        let label = format!("#{}{} · {} piece(s) · {} strands · up to {:.0} mm", r[0].piece, if r.len() > 1 { format!("-{}", r[r.len() - 1].piece) } else { String::new() }, r.len(), strands, longest);
                        if r.len() <= 8 {
                            let mut on = n_on == offs.len();
                            if ui.checkbox(&mut on, label).on_hover_text(format!("packs.rpf@{:x} onwards", r[0].off)).changed() {
                                self.hair.selected.retain(|x| !offs.contains(x));
                                if on {
                                    self.hair.selected.extend(offs);
                                }
                            }
                        } else {
                            // many styles in a row: tick pieces one by one
                            egui::CollapsingHeader::new(format!("{label}{}", if n_on > 0 { format!(" · {n_on} shown") } else { String::new() })).id_salt(("hair_run", r[0].piece)).show(ui, |ui| {
                                for g in r {
                                    let mut on = self.hair.selected.contains(&g.off);
                                    if ui.checkbox(&mut on, format!("#{} · {} strands · {:.0} mm", g.piece, g.strands, g.length_mm)).on_hover_text(format!("packs.rpf@{:x}", g.off)).changed() {
                                        if on {
                                            self.hair.selected.push(g.off);
                                        } else {
                                            self.hair.selected.retain(|x| *x != g.off);
                                        }
                                    }
                                }
                            });
                        }
                    }
                });
            }
            None => {}
        }
    }

    /// Destination folder for Model Viewer hair/groom exports: honors
    /// Settings -> Export folder (`self.out`), falling back to `<work>/out`.
    fn hair_export_dir(&self, model: &str) -> PathBuf {
        let root = if self.out.trim().is_empty() {
            Path::new(&self.work).join("out")
        } else {
            PathBuf::from(self.out.trim())
        };
        root.join("hair").join(model)
    }

    /// Hair and fur panel: browse the grooms by region and bone, add them
    /// to the view, set width and colour.
    /// Write the shown grooms to `<out>/hair/<model>/grooms/packs` on a worker
    /// thread (the "Export shown grooms" button, `--export-hair`).
    fn start_hair_export(&mut self, ctx: &egui::Context) {
        self.hair.exporting = true;
        self.hair.export_status.clear();
        let ws = Workspace::new(&self.game, &self.work);
        let (idx, sel, slot, ctx) = (self.indexes.clone(), self.hair.selected.clone(), self.hair.export_done.clone(), ctx.clone());
        let full = self.hair.export_full.then_some(self.hair.density.clamp(0.05, 1.0));
        let abc = self.hair.export_abc;
        let (shown, cache): (Vec<u64>, PathBuf) = (self.loaded.as_ref().map_or_else(Vec::new, |l| l.selected.clone()), self.cache_dir());
        let head_target: Option<(u64, String, String)> = self.loaded.as_ref().and_then(|l| {
            let head_off = l.selected.iter().copied().find(|off| {
                l.parts.iter().any(|p| p.off == *off && sixng_core::headskin::is_head(&p.name))
            })?;
            let head_name = l.parts.iter().find(|p| p.off == head_off)?.name.clone();
            let char_prefix = l.source.split_whitespace().next().unwrap_or("")
                .rsplit([':', '#', '/'])
                .find(|s| !s.is_empty() && !s.starts_with("look="))
                .unwrap_or("")
                .to_string();
            Some((head_off, head_name, char_prefix))
        });
        let groom_placeholder: std::collections::HashMap<u64, String> = self
            .loaded
            .as_ref()
            .map(|l| {
                l.hair_picks()
                    .iter()
                    .flat_map(|h| h.grooms.iter().map(|&off| (off, h.placeholder.clone())))
                    .collect()
            })
            .unwrap_or_default();
        let groom_mat_map_preset: std::collections::HashMap<u64, u32> = self
            .loaded
            .as_ref()
            .map(|l| {
                l.hair_picks()
                    .iter()
                    .filter_map(|h| h.mat_map_preset.map(|mm| (h, mm)))
                    .flat_map(|(h, mm)| h.grooms.iter().map(move |&off| (off, mm)))
                    .collect()
            })
            .unwrap_or_default();
        // a folder per model, so an earlier `sixng grooms` export and its index stay as they are
        let model: String = self.loaded.as_ref().map_or("grooms", |l| l.source.split_whitespace().next().unwrap_or("").rsplit([':', '#', '/']).find(|s| !s.is_empty() && !s.starts_with("look=")).unwrap_or("grooms")).chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        let out = self.hair_export_dir(&model);
        std::thread::spawn(move || {
            let r = (|| -> anyhow::Result<String> {
                let (a, ix) = index_for(&ws, "packs", &idx)?;
                let wardrobe_mat_maps: std::collections::HashMap<u64, u64> = if groom_mat_map_preset.is_empty() {
                    Default::default()
                } else if let Ok(gt) = sixng_core::hairtables::load_or_build(&ws, &a) {
                    let ttpf = sixng_core::ttpf::global(&ws.game);
                    groom_mat_map_preset
                        .iter()
                        .filter_map(|(&off, &preset)| {
                            let (_, h) = sixng_core::hairtables::resolve_material_map_texture(&gt, preset)?;
                            ttpf.get(h).map(|_| (off, h))
                        })
                        .collect()
                } else {
                    Default::default()
                };
                // the shown character's head as the viewer exported it, to name the
                // head UV set the root UVs are in (`hairexport::tag_uv_set`)
                let head = shown
                    .iter()
                    .filter_map(|o| ix.entries.iter().find(|e| e.off == *o))
                    .filter(|e| e.name.as_deref().is_some_and(sixng_core::headskin::is_head))
                    .find_map(|e| std::fs::read(cache.join("models").join(sixng_core::game::index_stem(&a.id)).join(export::export_base_name(e)).join("model.glb")).ok())
                    .and_then(|b| sixng_core::hairexport::head_from_glb(&b));
                let head_conforms: Option<(String, String, std::collections::HashMap<String, sixng_core::hairexport::HeadConform>)> =
                    head_target.as_ref().and_then(|(hoff, hname, pfx)| {
                        let he = ix.entries.iter().find(|e| e.off == *hoff)?;
                        let mut map = std::collections::HashMap::new();
                        for &off in &sel {
                            if let Some(ph) = groom_placeholder.get(&off) {
                                if let Some(gcls) = sixng_core::hairexport::shared_groom_rig_class(ph, hname, pfx) {
                                    if !map.contains_key(&gcls) {
                                        if let Some(hc) = sixng_core::hairexport::HeadConform::from_archive_for_class(&a, &ix.entries, he, &gcls) {
                                            map.insert(gcls, hc);
                                        }
                                    }
                                }
                            }
                        }
                        (!map.is_empty()).then(|| (hname.clone(), pfx.clone(), map))
                    });
                let conform_hook = |off: u64, g: &mut sixng_core::groom::Groom| -> bool {
                    if let Some(&h) = wardrobe_mat_maps.get(&off) {
                        g.mat_map = h;
                    }
                    if let (Some((hname, pfx, map)), Some(ph)) = (&head_conforms, groom_placeholder.get(&off)) {
                        if let Some(gcls) = sixng_core::hairexport::shared_groom_rig_class(ph, hname, pfx) {
                            if let Some(hc) = map.get(&gcls) {
                                return hc.conform_groom(g);
                            }
                        }
                    }
                    false
                };
                let (written, errors) = sixng_core::groom::export_grooms_with_conform(
                    &a,
                    &ix.entries,
                    &sel,
                    &out,
                    false,
                    None,
                    full,
                    head.as_ref(),
                    abc.then(sixng_core::alembic::AbcOptions::default),
                    (head_conforms.is_some() || !wardrobe_mat_maps.is_empty()).then_some(&conform_hook as &(dyn Fn(u64, &mut sixng_core::groom::Groom) -> bool + Sync)),
                    sixng_core::export::no_progress(),
                )?;
                let dir = out.join("grooms").join("packs");
                Ok(format!("{written} groom(s) written to {}{}{}{}", dir.display(), if full.is_some() { " with the full strand set and a growth.json each" } else { " (guide strands)" }, if abc { " + UE5 Groom .abc" } else { "" }, if errors > 0 { format!("; {errors} failed") } else { String::new() }))
            })()
            .unwrap_or_else(|e| format!("export failed: {e:#}"));
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    fn groom_ped_users_ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        if self.hair.selected.is_empty() || self.game.is_empty() {
            return None;
        }
        let mut key = self.hair.selected.clone();
        key.sort_unstable();
        key.dedup();
        if let Some((done_key, res)) = self.groom_ped_users_slot.lock().unwrap().take() {
            if done_key == key {
                self.groom_ped_users = Some(res);
            }
        }
        if self.groom_ped_users_key != key {
            self.groom_ped_users_key = key.clone();
            self.groom_ped_users = None;
            self.groom_ped_users_show_all = false;
            let game = PathBuf::from(&self.game);
            let slot = self.groom_ped_users_slot.clone();
            let ctx = ui.ctx().clone();
            let req = key.clone();
            std::thread::spawn(move || {
                let mut by_hash: HashMap<String, sixng_core::pedlook::PedUser> = HashMap::new();
                let mut first_err: Option<String> = None;
                for off in &req {
                    match sixng_core::pedlook::peds_using_groom(&game, *off) {
                        Ok(list) => {
                            for u in list {
                                by_hash.entry(u.hash.clone()).or_insert(u);
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                let res = if by_hash.is_empty() {
                    match first_err {
                        Some(e) => Err(e),
                        None => Ok(Vec::new()),
                    }
                } else {
                    let mut peds: Vec<sixng_core::pedlook::PedUser> = by_hash.into_values().collect();
                    peds.sort_by(|a, b| (!a.named).cmp(&!b.named).then_with(|| a.name.cmp(&b.name)));
                    Ok(peds)
                };
                *slot.lock().unwrap() = Some((req, res));
                ctx.request_repaint();
            });
        }
        let mut clicked = None;
        match &self.groom_ped_users {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("looking up peds using selected groom(s) …");
                });
                ui.ctx().request_repaint();
            }
            Some(Err(e)) => {
                ui.weak(format!("Ped lookup unavailable: {e}"));
            }
            Some(Ok(peds)) if peds.is_empty() => {
                ui.weak("No ped wardrobe links directly to the selected groom(s).");
            }
            Some(Ok(peds)) => {
                let summary = ped_users_summary(peds);
                egui::CollapsingHeader::new(format!("Selected groom(s) used by {summary}"))
                    .id_salt(("groom_ped_users", &self.groom_ped_users_key))
                    .default_open(peds.len() <= 20)
                    .show(ui, |ui| {
                        clicked = ped_users_links_ui(
                            ui,
                            ("groom_ped_users_scroll", &self.groom_ped_users_key),
                            peds,
                            &mut self.groom_ped_users_show_all,
                            160.0,
                        );
                    });
            }
        }
        clicked
    }

    fn drawable_ped_users_ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let Some(l) = &self.loaded else {
            return None;
        };
        if self.game.is_empty() || l.is_outfit() {
            return None;
        }
        let Some(name) = loaded_drawable_name(&l.source, &l.info) else {
            return None;
        };
        let may_be_ped = sixng_core::outfit::is_ped_part(&name)
            || name.to_ascii_lowercase().starts_with("p_")
            || l.source.starts_with("packs.rpf@");
        if !may_be_ped {
            return None;
        }
        if let Some((done_key, res)) = self.drawable_ped_users_slot.lock().unwrap().take() {
            if done_key == name {
                self.drawable_ped_users = Some(res);
            }
        }
        if self.drawable_ped_users_key.as_deref() != Some(name.as_str()) {
            self.drawable_ped_users_key = Some(name.clone());
            self.drawable_ped_users = None;
            self.drawable_ped_users_show_all = false;
            let game = PathBuf::from(&self.game);
            let slot = self.drawable_ped_users_slot.clone();
            let ctx = ui.ctx().clone();
            let req = name.clone();
            std::thread::spawn(move || {
                let res = sixng_core::pedlook::peds_using_drawable(&game, &req);
                *slot.lock().unwrap() = Some((req, res));
                ctx.request_repaint();
            });
        }
        let mut clicked = None;
        let mut picked_change: Option<Option<usize>> = None;
        match &self.drawable_ped_users {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("checking which peds use this model …");
                });
                ui.ctx().request_repaint();
            }
            Some(Err(_)) => {}
            Some(Ok(peds)) if peds.is_empty() => {}
            Some(Ok(peds)) => {
                // Discover deduplicated wardrobe variations (skins, presets,
                // tints, colours, decals, texture remaps) across the peds that
                // wear this standalone piece so users can preview them directly
                // without switching away from the item.
                if let Some((done_key, res)) = self.drawable_variants_slot.lock().unwrap().take() {
                    if done_key == name {
                        self.drawable_variants = Some(res);
                    }
                }
                if self.drawable_variants_key.as_deref() != Some(name.as_str()) {
                    self.drawable_variants_key = Some(name.clone());
                    self.drawable_variants = None;
                    let ws = Workspace::new(&self.game, &self.work);
                    let idx = self.indexes.clone();
                    let slot = self.drawable_variants_slot.clone();
                    let ctx = ui.ctx().clone();
                    let req = name.clone();
                    std::thread::spawn(move || {
                        let res = index_for(&ws, "packs.rpf", &idx)
                            .map_err(|e| format!("{e:#}"))
                            .and_then(|(a, ix)| sixng_core::pedlook::drawable_variants(&ws.game, &a, &ix, &req));
                        *slot.lock().unwrap() = Some((req, res));
                        ctx.request_repaint();
                    });
                }
                match &self.drawable_variants {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("loading outfit variations …");
                        });
                        ui.ctx().request_repaint();
                    }
                    Some(Err(_)) => {}
                    Some(Ok(vset)) if !vset.variants.is_empty() => {
                        picked_change = standalone_variant_stepper_ui(ui, &name, vset, self.drawable_variant_pick);
                    }
                    Some(Ok(_)) => {}
                }
                let summary = ped_users_summary(peds);
                egui::CollapsingHeader::new(format!("Used by {summary}"))
                    .id_salt(("mv_drawable_ped_users", &name))
                    .default_open(true)
                    .show(ui, |ui| {
                        clicked = ped_users_links_ui(
                            ui,
                            ("mv_drawable_ped_users_scroll", &name),
                            peds,
                            &mut self.drawable_ped_users_show_all,
                            180.0,
                        );
                    });
                ui.separator();
            }
        }
        if let Some(new_pick) = picked_change {
            self.apply_standalone_variant(new_pick, ui.ctx());
        }
        clicked
    }

    fn hair_ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let mut open_ped = None;
        egui::CollapsingHeader::new("Hair and fur (grooms)").default_open(!self.hair.selected.is_empty() || self.hair.physics_on || self.auto.find_hair || self.auto.export_hair).show(ui, |ui| {
            ui.label(egui::RichText::new("Strand grooms from packs.rpf. Characters get their hair and animals their fur automatically, read from the game's own link (where the archive's table of contents cannot be read, worked out from the order of the files and a fit to the skin instead); other grooms can be picked here. Shown as ribbons; width and colour are display choices.").weak());
            self.hair_fit_ui(ui);
            if let Some(l) = self.hair.fur.clone() {
                let mut changed = false;
                for (k, slot) in ["body", "head"].iter().enumerate() {
                    let opts: Vec<&sixng_core::furlink::Variant> = l.variants.iter().filter(|v| v.slot == *slot && !v.grooms.is_empty()).collect();
                    if opts.is_empty() {
                        continue;
                    }
                    let short = |n: &str| n.split_once("_fur_").map_or(n.to_string(), |x| x.1.to_string());
                    ui.horizontal(|ui| {
                        ui.label(format!("{slot} fur"));
                        egui::ComboBox::from_id_salt(("fur_variant", k)).selected_text(if self.hair.fur_pick[k].is_empty() { "none".to_string() } else { short(&self.hair.fur_pick[k]) }).show_ui(ui, |ui| {
                            changed |= ui.selectable_value(&mut self.hair.fur_pick[k], String::new(), "none").changed();
                            for v in &opts {
                                let label = format!("{} · {} piece(s){}", short(&v.name), v.grooms.len(), if v.known || l.read { "" } else { " · count inferred" });
                                changed |= ui.selectable_value(&mut self.hair.fur_pick[k], v.name.clone(), label).changed();
                            }
                        });
                    });
                }
                if changed {
                    self.hair.apply_fur();
                }
                let with = if l.read {
                    String::new()
                } else if l.roots.len() > 1 { format!("; walked together with {}", l.roots.iter().filter(|r| **r != l.root).cloned().collect::<Vec<_>>().join(", ")) } else { String::new() };
                let text = if l.read {
                    format!("{} groom pieces, read from the game (each variant lists its pieces).", l.block)
                } else {
                    format!("{} of {} groom pieces in this run fit the skin; {:.0} % of the pieces with a known count sit on their own slot{with}. Inferred: the game's own link could not be read here.", l.fitting, l.block, l.agreement * 100.0)
                };
                ui.label(egui::RichText::new(text).weak().small());
            } else if !self.hair.fur_note.is_empty() {
                ui.label(egui::RichText::new(format!("No automatic fur: {}", self.hair.fur_note)).weak().small());
            }
            // export of the grooms shown (a character's hair, an animal's fur, or the ones ticked below)
            if !self.hair.selected.is_empty() {
                ui.horizontal(|ui| {
                    let n = self.hair.selected.len();
                    if ui.add_enabled(!self.hair.exporting, egui::Button::new(format!("Export {n} shown groom(s)"))).on_hover_text("Writes each shown groom as a GLB of line strips (strand width as _WIDTH), in model space so it sits on the exported model, to <work>/out/hair/<model>/grooms/packs/<offset>.glb. Same as `sixng grooms --only ...`.").clicked() {
                        let ctx = ui.ctx().clone();
                        self.start_hair_export(&ctx);
                    }
                    ui.checkbox(&mut self.hair.export_full, "full strands").on_hover_text("Write the strands the groom stores per root triangle, grown between its guides, instead of the guide strands alone, with clumping, curl and noise as the viewer draws them (same as `sixng grooms --full`; the density slider below sets the share). Each groom names the head UV set its root UVs are in, for scripts/blender_hair_curves.py.");
                    ui.checkbox(&mut self.hair.export_abc, "UE5 .abc").on_hover_text("Also write each groom as an Unreal Engine 5 / MetaHuman Groom v1.5 Alembic Ogawa file (<offset>.abc, UE5 Z-up cm: imports upright in UE 5.8 with default Rotation=(0,0,0), Scale=(1,1,1); groom_width, groom_root_uv, groom_group_id, groom_group_name, groom_guide, groom_id).");
                    if self.hair.exporting {
                        ui.spinner();
                        ui.label("exporting (the first run reads the groom list, about a minute) …");
                    }
                });
                if !self.hair.export_status.is_empty() {
                    ui.label(egui::RichText::new(&self.hair.export_status).weak().small());
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("Character export:");
                    let mut chosen = self.hair.export_preset;
                    egui::ComboBox::from_id_salt("hair_export_preset")
                        .selected_text(chosen.label())
                        .width(142.0)
                        .show_ui(ui, |ui| {
                            for p in HairExportPreset::ALL {
                                ui.selectable_value(&mut chosen, p, p.label())
                                    .on_hover_text(p.hover());
                            }
                        })
                        .response
                        .on_hover_text(chosen.hover());
                    if chosen != self.hair.export_preset {
                        self.hair.apply_export_preset(chosen);
                    }
                });
                if self.hair.export_preset != HairExportPreset::FullCurves {
                    let mut edited = false;
                    ui.horizontal_wrapped(|ui| {
                        edited |= ui
                            .checkbox(&mut self.hair.export_ribbons, "ribbons (game mesh)")
                            .on_hover_text("Export skinned triangle ribbons (`--hair-ribbons`) with baked COLOR_0 and skeleton skin weights instead of LINE_STRIP curves.")
                            .changed();
                        if self.hair.export_ribbons {
                            edited |= ui
                                .add(
                                    egui::DragValue::new(&mut self.hair.export_ribbon_width_mm)
                                        .range(0.0..=10.0)
                                        .speed(0.05)
                                        .suffix(" mm")
                                        .prefix("width "),
                                )
                                .on_hover_text("Ribbon half-width in mm (`0` = automatic density-aware width scaling).")
                                .changed();
                        }
                        edited |= ui
                            .add(
                                egui::DragValue::new(&mut self.hair.export_max_strands)
                                    .range(0..=200_000)
                                    .speed(250.0)
                                    .prefix("max "),
                            )
                            .on_hover_text("Maximum strands per piece (`--hair-max`; `0` = no cap).")
                            .changed();
                        edited |= ui
                            .add(
                                egui::DragValue::new(&mut self.hair.export_points)
                                    .range(0..=32)
                                    .prefix("pts "),
                            )
                            .on_hover_text("Resampled points per strand (`--hair-points`; `0` = as stored; `3–5` for game mods).")
                            .changed();
                        edited |= ui
                            .checkbox(&mut self.hair.export_no_guides, "no guides")
                            .on_hover_text("Omit extra guide-strand overlays (`--hair-no-guides`).")
                            .changed();
                    });
                    if edited {
                        self.hair.export_preset = HairExportPreset::Custom;
                    }
                }
                // Real-time guide-strand hair & fur physics (XPBD/Verlet + retail HairContextSetupDatabase + live bone colliders)
                let sim_count = self.hair.sims.iter().filter(|s| s.is_some()).count();
                let total_count = self.hair.gpu.len();
                ui.separator();
                ui.horizontal(|ui| {
                    let lbl = if total_count > 0 {
                        format!("Live hair / fur physics ({sim_count}/{total_count} sim pieces)")
                    } else {
                        "Live hair / fur physics".to_string()
                    };
                    if ui.checkbox(&mut self.hair.physics_on, lbl).on_hover_text("Steps guide strands in real time using each groom's SimData (softness, bend, leash, damping, velocity clamping), retail HairContextSetupDatabase presets, live bone-attached capsule/box colliders, and turbulent wind.").changed() {
                        self.hair.last_step = None;
                        self.hair.sim_steps_done = 0;
                    }
                    if self.hair.physics_on && ui.button("Reset").on_hover_text("Snap simulated strands back to the current posed bind shape.").clicked() {
                        self.hair.physics_reset = true;
                    }
                });
                if self.hair.physics_on {
                    ui.horizontal(|ui| {
                        ui.label("Context");
                        egui::ComboBox::from_id_salt("hair_phys_ctx")
                            .selected_text(self.hair.physics_context.label())
                            .show_ui(ui, |ui| {
                                for kind in sixng_core::hairsim::HairContextKind::ALL {
                                    ui.selectable_value(&mut self.hair.physics_context, kind, kind.label());
                                }
                            });
                    });
                    ui.add(egui::Slider::new(&mut self.hair.wind_speed, 0.0..=25.0).text("wind (m/s)"));
                    ui.add(egui::Slider::new(&mut self.hair.wind_yaw_deg, 0.0..=360.0).text("wind angle (°)"));
                    ui.add(egui::Slider::new(&mut self.hair.turntable_spin, -8.0..=8.0).text("spin inertia (rad/s)"))
                        .on_hover_text("Rotating-frame turntable angular velocity (centrifugal flare, Coriolis swirl, Euler whip, and rotational air drag).");
                    if sim_count == 0 && !self.hair.loading && total_count > 0 {
                        ui.label(egui::RichText::new("None of the currently shown grooms store simulation data (SimData).").weak().small());
                    }
                }
            }
            let Some(list) = &self.hair.list else {
                if self.hair.listing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("reading the groom list (first time about 2 minutes) …");
                    });
                } else if ui.button("Load the groom list").clicked() {
                    let ctx = ui.ctx().clone();
                    self.start_hair_list(&ctx);
                }
                if !self.hair.status.is_empty() {
                    ui.label(egui::RichText::new(&self.hair.status).weak());
                }
                return;
            };
            let list = match list {
                Ok(l) => l.clone(),
                Err(e) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                    return;
                }
            };
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("hair_region").selected_text(self.hair.region.clone()).show_ui(ui, |ui| {
                    for r in ["scalp", "face", "brows / lashes", "body", "animal", "other", "all"] {
                        ui.selectable_value(&mut self.hair.region, r.to_string(), r);
                    }
                });
                ui.add(egui::TextEdit::singleline(&mut self.hair.search).hint_text("bone or offset").desired_width(120.0));
            });
            let q = self.hair.search.to_lowercase();
            let rows: Vec<&sixng_core::groom::GroomInfo> = list
                .iter()
                .filter(|g| g.lod == 0 && (self.hair.region == "all" || g.category == self.hair.region))
                .filter(|g| q.is_empty() || format!("{:x}", g.off).contains(&q) || g.bones.iter().any(|b| b.to_lowercase().contains(&q)))
                .collect();
            ui.label(format!("{} grooms (densest LOD of each chain)", rows.len()));
            egui::ScrollArea::vertical().id_salt("hair_list").max_height(180.0).show_rows(ui, 18.0, rows.len(), |ui, range| {
                for g in &rows[range] {
                    let on = self.hair.selected.contains(&g.off);
                    let text = format!("{:x} · {} strands · {}", g.off, g.strands, g.bones.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
                    if ui.selectable_label(on, text).on_hover_text(g.bones.join(", ")).clicked() {
                        if on {
                            self.hair.selected.retain(|x| *x != g.off);
                        } else {
                            self.hair.selected.push(g.off);
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.add(egui::Slider::new(&mut self.hair.width_mm, 0.2..=5.0).text("width (mm)"));
                ui.color_edit_button_rgb(&mut self.hair.colour);
                {
                    ui.checkbox(&mut self.hair.full_coat, "full coat").on_hover_text("Grow the coat between the guide strands: each root triangle gets the strand count the groom stores for it, blended from its three guides. Placement, clumping and curl are not the game's (not decoded), and the strands drawn are capped and widened to match.");
                    if self.hair.full_coat {
                        ui.add(egui::Slider::new(&mut self.hair.density, 0.05..=1.0).text("density"));
                    }
                }
                if !self.hair.tones.is_empty() && !self.hair.pieces.is_empty() {
                    let mut all = self.hair.pieces.iter().filter(|p| p.link.is_none()).all(|p| p.stored);
                    if ui.checkbox(&mut all, "stored hair colours").on_hover_text("Each piece takes the colours of the hair preset its item names. Per piece: Hair colours in the Character panel.").changed() {
                        for p in &mut self.hair.pieces {
                            p.stored = all;
                        }
                    }
                } else if !self.hair.tones.is_empty() {
                    ui.checkbox(&mut self.hair.stored_colours, "stored hair colours").on_hover_text("Each hair, brow, lash and beard piece takes the two colours of the hair preset its item names, mixed per strand by the preset's noise texture (how the game mixes them is not decoded). Shown brighter than stored: the game's hair shader scatters light and the viewer's does not. Off: the one colour above.");
                }
                if !self.hair.skin.is_empty() {
                    ui.checkbox(&mut self.hair.skin_colour, "colour from the skin").on_hover_text("Tint each fur strand with the body skin colour under its root using the groom's tint weight (mix(C, C x T, w), where C is the fur asset's root-to-tip colour ramp). Off: show the fur asset's colour ramp alone.");
                }
                if ui.button("Clear").clicked() {
                    self.hair.selected.clear();
                }
            });
            if !self.hair.selected.is_empty() {
                if let Some(ped) = self.groom_ped_users_ui(ui) {
                    open_ped = Some(ped);
                }
            }
            if self.hair.loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("loading grooms …");
                });
            } else if !self.hair.status.is_empty() {
                let note = self.hair.coat_note.lock().unwrap().clone();
                ui.label(egui::RichText::new(if note.is_empty() { self.hair.status.clone() } else { format!("{} · {note}", self.hair.status) }).weak());
            }
        });
        open_ped
    }

    /// Car extras settled: vehicle data applied and the fitted wheels loaded.
    fn idle_for_shot(&self) -> bool {
        self.idle_for_model() && !self.livery.ed.busy()
    }

    /// The loaded model is complete (a vehicle has its data, parts and wheels).
    fn idle_for_model(&self) -> bool {
        if self.parts_request.is_some() || self.fit_parts_once.is_some() || self.random_parts_once || !self.hair.settled() || (self.hair.physics_on && self.hair.sim_steps_target > 0 && self.hair.sim_steps_done < self.hair.sim_steps_target && self.hair.sims.iter().any(|s| s.is_some())) || self.auto.then.is_some() || self.auto.find_hair || self.auto.export_hair || self.hair.fitting || self.ped_clip.loading || self.clip_picker.busy() || (!self.ped_clip.want.trim().is_empty() && self.ped_clip.anim.is_none() && self.ped_clip.status.starts_with("loading")) || (self.siren > 0 && !self.light_anims_loading.is_empty()) {
            return false;
        }
        let Some(l) = self
            .loaded
            .as_ref()
            // a vehicle: it has wheels, or part colours (boats, aircraft)
            .filter(|l| l.info["wheel_mounts"].as_array().is_some_and(|a| !a.is_empty()) || l.info["part_colours"].is_object())
        else {
            return true;
        };
        let veh = match &*self.vehicles.state.lock().unwrap() {
            crate::vehicle_db::State::Idle | crate::vehicle_db::State::Loading(_) => false,
            crate::vehicle_db::State::Failed(_) => true,
            crate::vehicle_db::State::Ready(db) => {
                let key = crate::vehicle_db::model_key(&l.source);
                crate::vehicle_db::find(db, &key).is_none() || self.veh_applied == key
            }
        };
        let wheels = !self.wheels_on
            || self.veh_no_wheels
            || (!self.wheel_loading
                && self.wheel_key == format!("{}|{}", self.wheel_rim, self.wheel_tyre));
        veh && wheels && !self.brake_loading
    }

    pub fn cache_dir(&self) -> PathBuf {
        Path::new(&self.work).join(crate::GUI_CACHE)
    }

    /// Load the clip asked for (on a worker thread) and advance playback.
    fn update_ped_clip(&mut self, ctx: &egui::Context) {
        if let Some((key, r)) = self.ped_clip.pending.lock().unwrap().take() {
            self.ped_clip.loading = false;
            self.ped_clip.loaded_key = key;
            match r {
                Ok((a, mover, note)) => {
                    self.ped_clip.status = note;
                    self.ped_clip.anim = Some(a);
                    self.ped_clip.mover = mover;
                    self.ped_clip.base = Mat4::IDENTITY;
                }
                Err(e) => {
                    self.ped_clip.status = e;
                    self.ped_clip.anim = None;
                }
            }
        }
        let Some(l) = self.loaded.as_ref().filter(|l| l.takes_clips()) else { return };
        let want = self.ped_clip.want.trim().to_string();
        let mut part_names: Vec<String> = l.parts.iter().filter(|p| l.selected.contains(&p.off)).map(|p| p.name.clone()).collect();
        if part_names.is_empty() {
            if let Some(dname) = loaded_drawable_name(&l.source, &l.info) {
                part_names.push(dname);
            }
        }
        let head_key = part_names.iter().find(|n| n.to_ascii_lowercase().contains("_head_")).map(String::as_str).unwrap_or("");
        let key = format!("{want}#{}#{}#{head_key}", l.model.joints.len(), l.model.joints[0].name);
        if want.is_empty() {
            self.ped_clip.anim = None;
            self.ped_clip.loaded_key.clear();
        } else if !self.ped_clip.loading && self.ped_clip.loaded_key != key {
            self.ped_clip.loading = true;
            self.ped_clip.status = format!("loading {want} …");
            let joint_info: Vec<(String, Option<usize>, [f32; 16])> = l.model.joints.iter().map(|j| (j.name.clone(), j.parent, j.ibm)).collect();
            let female = l.parts.iter().any(|p| l.selected.contains(&p.off) && sixng_core::pedskel::is_female_name(&p.name))
                || sixng_core::pedskel::is_female_name(&l.source);
            let model = l.base.split_once("#outfit:").map(|x| x.1.split('#').next().unwrap_or("").to_string()).unwrap_or_default();
            let (game, work, slot, ctx2) = (PathBuf::from(&self.game), PathBuf::from(&self.work), self.ped_clip.pending.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = (|| -> anyhow::Result<(glb::Anim, Vec<sixng_core::anim::ClipTrack>, String)> {
                    // "<dictionary>/<clip>", or a dictionary alone: then its `move` or `idle` clip, else the first that binds an animation
                    let (dq, cq) = want.rsplit_once('/').unwrap_or((want.as_str(), ""));
                    // a cutscene (`cin@<scene>[/<clip>]`): its sections joined; no clip = this character's own
                    let (d, cq) = if crate::scenes_view::is_scene(dq) {
                        crate::scenes_view::scene_clip(&game, &work, dq, cq, &model)?
                    } else {
                        (sixng_core::anim::load_dictionary(&game, &work, dq)?.1, cq.to_string())
                    };
                    let cq = cq.as_str();
                    let c = if cq.is_empty() {
                        sixng_core::anim::default_clip(&d).ok_or_else(|| anyhow::anyhow!("{} holds no clip with animation data that is decoded (its {} clip(s) bind none here)", d.name, d.clips.len()))?
                    } else {
                        d.clip(cq).ok_or_else(|| anyhow::anyhow!("no clip {cq:?} in {}; it has: {}", d.name, d.clips.iter().map(|c| c.short_name()).collect::<Vec<_>>().join(", ")))?
                    };
                    if c.bindings.is_empty() {
                        anyhow::bail!("clip {} of {} binds no animation in this dictionary (not decoded yet); pick another clip", c.short_name(), d.name);
                    }
                    let c_mat = Mat4::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
                    let joints: Vec<sixng_core::gltf::Joint> = joint_info
                        .iter()
                        .map(|(n, parent, ibm)| {
                            let inv = Mat4::from_cols_array(ibm).inverse();
                            let bind = if inv.is_finite() { (c_mat.transpose() * inv * c_mat).to_cols_array() } else { [0.0; 16] };
                            sixng_core::gltf::Joint { name: n.clone(), parent: *parent, bind, pose: None }
                        })
                        .collect();
                    let (mut ch, stats) = sixng_core::outfit::clip_channels(&d, c, &joints);
                    let mut facial_driven = 0u64;
                    let mut morphs = Vec::new();
                    let mut morph_keys_driven = 0usize;
                    let is_animal = part_names.iter().any(|nm| sixng_core::partskin::animal_root(nm).is_some());
                    if stats["facial_control_tracks"].as_u64().unwrap_or(0) > 0 || is_animal {
                        let _ = sixng_core::names::set_work_dir(&work);
                        let archives = sixng_core::game::discover(&game);
                        if !is_animal {
                            let rigs = sixng_core::outfit::load_human_facial_rigs(&game, female);
                            facial_driven = sixng_core::outfit::add_facial_rigs(&mut ch, &d, c, &joints, &rigs)
                                .and_then(|v| v["bones_driven"].as_u64())
                                .unwrap_or(0);
                            if let Some(packs) = archives.iter().find(|a| a.id == "packs.rpf") {
                                if let Some(solver) = part_names.iter().find_map(|nm| sixng_core::facegraph::solver_for_head(packs, nm, false)) {
                                    if let Some((times, frames, _)) = sixng_core::outfit::eval_facial_clip(&d, c, &solver) {
                                        let active_idx: Vec<usize> = (0..solver.formula.outputs)
                                            .filter(|&k| frames.iter().any(|fw| fw.get(k).copied().unwrap_or(0.0).abs() > 1e-4))
                                            .collect();
                                        if !active_idx.is_empty() {
                                            morph_keys_driven = active_idx.len();
                                            let solver_names = solver.morph_names();
                                            let target_names: Vec<String> = active_idx
                                                .iter()
                                                .map(|&k| solver_names.get(k).cloned().unwrap_or_else(|| sixng_core::facegraph::control_name(k)))
                                                .collect();
                                            let mut weights = Vec::with_capacity(times.len() * active_idx.len());
                                            for fw in &frames {
                                                for &k in &active_idx {
                                                    weights.push(fw.get(k).copied().unwrap_or(0.0));
                                                }
                                            }
                                            morphs.push(glb::MorphAnim { times, target_names, weights });
                                        }
                                    }
                                }
                            }
                        } else if let Some(packs) = archives.iter().find(|a| a.id == "packs.rpf") {
                            if let Some(asolver) = part_names.iter().find_map(|nm| sixng_core::facegraph::animal_solver_for(packs, nm)) {
                                facial_driven = sixng_core::outfit::add_animal_facial_expressions(&mut ch, &d, c, &joints, &asolver)
                                    .and_then(|v| v["bones_driven"].as_u64())
                                    .unwrap_or(0);
                            }
                        }
                    }
                    // RAGE (Z-up) values to the viewer's Y-up, as the GLB export does
                    let channels: Vec<glb::AnimChannel> = ch
                        .into_iter()
                        .map(|c| {
                            let (path, f): (u8, fn([f32; 4]) -> [f32; 4]) = match c.path {
                                sixng_core::gltf::AnimPath::Translation => (0, |v| [v[0], v[2], -v[1], 0.0]),
                                sixng_core::gltf::AnimPath::Rotation => (1, |v| [v[0], v[2], -v[1], v[3]]),
                                sixng_core::gltf::AnimPath::Scale => (2, |v| [v[0], v[2], v[1], 0.0]),
                            };
                            glb::AnimChannel { joint: c.joint, path, times: c.times, values: c.values.into_iter().map(f).collect() }
                        })
                        .collect();
                    let duration = channels
                        .iter()
                        .filter_map(|c| c.times.last().copied())
                        .chain(morphs.iter().filter_map(|m| m.times.last().copied()))
                        .fold(c.duration, f32::max)
                        .max(1e-3);
                    let mover = sixng_core::anim::clip_mover(&d, c);
                    let (moved, turned) = sixng_core::anim::mover_at(&mover, c.duration);
                    let ground = if mover.is_empty() {
                        "The clip stores no movement over the ground, so it plays in place.".to_string()
                    } else {
                        format!("Over the ground the clip moves {:.2} m and turns {:.0} degrees (its mover tracks); each loop carries on from where the last one ended, and the camera follows.", (moved[0] * moved[0] + moved[1] * moved[1] + moved[2] * moved[2]).sqrt(), (2.0 * turned[2].atan2(turned[3]).to_degrees()).abs())
                    };
                    let mut facial_parts = Vec::new();
                    if facial_driven > 0 {
                        facial_parts.push(format!("+{facial_driven} facial-rig bones"));
                    }
                    if morph_keys_driven > 0 {
                        facial_parts.push(format!("+{morph_keys_driven} face shape keys"));
                    }
                    let facial_note = if facial_parts.is_empty() { String::new() } else { format!(" ({})", facial_parts.join(", ")) };
                    let note = format!("{} bone tracks of {} on this skeleton{facial_note}, {:.2} s. {ground}", stats["bone_tracks_on_joints"], stats["bone_tracks"], duration);
                    Ok((glb::Anim { name: want.clone(), duration, channels, morphs }, mover, note))
                })()
                .map_err(|e| format!("{e:#}"));
                *slot.lock().unwrap() = Some((key, r));
                ctx2.request_repaint();
            });
        }
        // playback
        let now = std::time::Instant::now();
        let dt = self.ped_clip.last.replace(now).map_or(0.0, |t| (now - t).as_secs_f32()).min(0.1);
        // the mover in viewer space (Y-up) at a clip time
        let at = |m: &[sixng_core::anim::ClipTrack], t: f32| {
            let (p, q) = sixng_core::anim::mover_at(m, t);
            Mat4::from_rotation_translation(Quat::from_xyzw(q[0], q[2], -q[1], q[3]).normalize(), Vec3::new(p[0], p[2], -p[1]))
        };
        if let (true, Some(a)) = (self.ped_clip.playing, &self.ped_clip.anim) {
            let next = self.ped_clip.pos + dt / a.duration;
            if next >= 1.0 {
                // a loop ended: the next one starts where this one stopped
                self.ped_clip.base *= at(&self.ped_clip.mover, a.duration);
            }
            self.ped_clip.pos = next.fract();
            ctx.request_repaint();
        }
        let root = match &self.ped_clip.anim {
            Some(a) if !self.ped_clip.in_place && !self.ped_clip.mover.is_empty() => self.ped_clip.base * at(&self.ped_clip.mover, self.ped_clip.pos * a.duration),
            _ => {
                self.ped_clip.base = Mat4::IDENTITY;
                Mat4::IDENTITY
            }
        };
        // the camera goes with the character
        let moved = root.w_axis.truncate();
        self.cam.target += moved - self.ped_clip.travel;
        self.cam.eye += moved - self.ped_clip.travel;
        self.ped_clip.travel = moved;
        self.ped_clip.root = root;
        if std::env::var_os("SIXNG_DEBUG_RIG").is_some() && self.ped_clip.anim.is_some() {
            eprintln!("[clip] pos {:.2} moved {moved:?} cam target {:?} fly {}", self.ped_clip.pos, self.cam.target, self.cam.fly);
        }
    }

    /// Body shape for characters, before a model is opened (`--body`:
    /// outfits keep it instead of their own preset).
    pub fn set_body_shape(&mut self, shape: BodyShape) {
        BODY_PINNED.store(true, std::sync::atomic::Ordering::Relaxed);
        *BODY_SHAPE.lock().unwrap() = shape;
        self.body_shape_shown = shape;
    }

    /// Open by entry id, name regex or .glb path, on a worker thread.
    pub fn open(&mut self, query: &str, lod: usize, ctx: &egui::Context) {
        let (clean_q, want_var) = split_variant(query);
        let same_model = self
            .loaded
            .as_ref()
            .is_some_and(|l| split_variant(&l.base).0 == clean_q);
        if !same_model {
            self.standalone_fx = None;
            self.drawable_variant_pick = want_var;
            if !query.contains("#outfit:") && !BODY_PINNED.load(std::sync::atomic::Ordering::Relaxed) {
                *BODY_SHAPE.lock().unwrap() = NEUTRAL_BODY;
                self.body_shape_shown = NEUTRAL_BODY;
            }
        } else if want_var.is_some() {
            self.drawable_variant_pick = want_var;
        }
        self.query = query.to_string();
        if query.contains('@') && !query.contains("#parts=") {
            self.picker.opened(clean_q.trim());
        }
        self.loading = true;
        *HEAD_SKIN_SEEN.lock().unwrap() = None;
        *ANIMAL_COAT_SEEN.lock().unwrap() = None;
        self.status = format!("loading {query} …");
        let q = query.to_string();
        let ws = Workspace::new(&self.game, &self.work);
        let cache = self.cache_dir();
        let slot = self.pending.clone();
        let (gen, latest) = self.next_load();
        let idx = self.indexes.clone();
        let ctx = ctx.clone();
        let fx_pass = if same_model && want_var.is_none() { self.standalone_fx.clone() } else { None };
        std::thread::spawn(move || {
            let r = load_query_with_standalone_fx(&ws, &cache, &q, lod, &idx, fx_pass.as_ref().map(|(l, f)| (l.as_str(), f)))
                .map_err(|e| format!("{e:#}"));
            finish_load(&slot, &latest, gen, r);
            ctx.request_repaint();
        });
    }

    /// Apply (or reset to `None` = Default) a wardrobe variation on the currently
    /// loaded standalone clothing/accessory drawable without losing camera angle.
    fn apply_standalone_variant(&mut self, pick: Option<usize>, ctx: &egui::Context) {
        let Some(l) = self.loaded.as_ref() else { return };
        let base_q = split_variant(&l.base).0.to_string();
        let lod = l.lod;
        let fx_opt = pick.and_then(|i| {
            let vset = self.drawable_variants.as_ref()?.as_ref().ok()?;
            let v = vset.variants.get(i)?;
            Some((v.label.clone(), part_fx_from_look_part(&v.part)))
        });
        self.drawable_variant_pick = pick.filter(|_| fx_opt.is_some());
        self.standalone_fx = fx_opt.clone();
        self.keep_cam_once = true;
        self.loading = true;
        self.status = match &fx_opt {
            Some((lbl, _)) => format!("applying variation {lbl} …"),
            None => format!("reloading default {base_q} …"),
        };
        let ws = Workspace::new(&self.game, &self.work);
        let cache = self.cache_dir();
        let slot = self.pending.clone();
        let (gen, latest) = self.next_load();
        let idx = self.indexes.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = load_query_with_standalone_fx(&ws, &cache, &base_q, lod, &idx, fx_opt.as_ref().map(|(l, f)| (l.as_str(), f)))
                .map_err(|e| format!("{e:#}"));
            finish_load(&slot, &latest, gen, r);
            ctx.request_repaint();
        });
    }

    /// Entry ids of the parts the viewer shows for `id` now (root first for
    /// animals), when that is the open model and it has parts.
    pub fn selected_parts(&self, id: &str) -> Option<Vec<String>> {
        let l = self.loaded.as_ref()?;
        if l.base != id || l.parts.is_empty() {
            return None;
        }
        let root = (!id.contains("#outfit:")).then(|| id.to_string());
        Some(
            root.into_iter()
                .chain(
                    l.parts
                        .iter()
                        .filter(|o| l.selected.contains(&o.off))
                        .map(|o| o.id.clone()),
                )
                .collect(),
        )
    }

    /// The outfit-list state of the character `id` (`<archive>#outfit:<prefix>`),
    /// when the viewer shows it.
    fn look_of(&self, id: &str) -> Option<&LookInfo> {
        self.loaded.as_ref().filter(|l| l.base.split("#look=").next() == Some(id)).and_then(|l| l.look.as_ref())
    }

    /// Whether the viewer shows the character `id` with its outfit list.
    pub fn shows_look_of(&self, id: &str) -> bool {
        self.look_of(id).is_some()
    }

    /// The export of a character (`<archive>#outfit:<prefix>`) as the viewer
    /// shows it: `sixng outfit`, one rigged GLB under `<out_root>/characters`.
    /// The outfit is the one picked in the Character panel when the viewer
    /// shows this character, else the first of the game's outfit list (the
    /// viewer's default too). The body shape is the panel's when the viewer
    /// shows it, else the outfit's own preset (the export's default). A
    /// character the game lists no outfit for exports its own default parts.
    /// `lod`: `Some(n)` exports LOD `n` (0 = highest detail); `None` exports
    /// all available LOD levels (`--lod all`).
    /// Returns the file name and the job arguments.
    pub(crate) fn outfit_export(&self, id: &str, out_root: &str, lod: Option<usize>, obj: bool) -> Option<(String, Vec<String>)> {
        let (archive, prefix) = id.split_once("#outfit:")?;
        let prefix = prefix.split('#').next().unwrap_or(prefix);
        let shown = self.look_of(id);
        let look = match shown {
            Some(li) => Some(li.current),
            None => {
                let ws = Workspace::new(&self.game, &self.work);
                index_for(&ws, archive, &self.indexes)
                    .ok()
                    .and_then(|(a, ix)| sixng_core::pedlook::look(&ws.game, &a, &ix, prefix).ok())
                    .filter(|l| !l.outfits.is_empty())
                    .map(|_| 0)
            }
        };
        let stem = match look {
            Some(k) => format!("{prefix}_outfit{}", k + 1),
            None => prefix.to_string(),
        };
        let file = match lod {
            Some(n) if n > 0 => format!("{stem}_lod{n}.glb"),
            _ => format!("{stem}.glb"),
        };
        let out = Path::new(out_root)
            .join("characters")
            .join(export_sanitize(prefix))
            .join(&file);
        let mut args: Vec<String> = vec![
            "outfit".into(),
            prefix.into(),
            "--archive".into(),
            archive.into(),
            "-o".into(),
            out.display().to_string(),
            "--tex".into(),
            tex_cli_arg(self.export_tex_png, self.export_tex_dds).into(),
        ];
        match lod {
            None => args.extend(["--lod".into(), "all".into()]),
            Some(n) if n > 0 => args.extend(["--lod".into(), n.to_string()]),
            Some(_) => {}
        }
        if obj {
            args.push("--obj".into());
        }
        if self.export_raw_textures {
            args.push("--raw-textures".into());
        }
        if let Some(br) = bake_res_cli_arg(self.export_bake_res) {
            args.extend(["--bake-res".into(), br.into()]);
        }
        match self.export_rig_mode {
            sixng_core::outfit::RigMode::Native => {}
            sixng_core::outfit::RigMode::Clean => {
                args.extend(["--rig".into(), "clean".into()]);
            }
            sixng_core::outfit::RigMode::BakedHelpers => {
                args.extend(["--rig".into(), "helpers".into()]);
            }
            sixng_core::outfit::RigMode::Simple => {
                args.extend(["--rig".into(), "simple".into()]);
            }
        }
        if self.export_cloth {
            args.push("--cloth".into());
        }
        if self.export_hair_abc {
            args.push("--hair-abc".into());
        }
        if let Some(k) = look {
            args.extend(["--look".into(), k.to_string()]);
        }
        // When the user hid/removed or swapped parts in the Parts panel (e.g.
        // removing clothes to export only the body and head), forward the exact
        // selected drawables so `sixng outfit` exports only those parts and
        // does not apply hide masks from removed garments.
        if let Some(l) = self.loaded.as_ref().filter(|l| l.base.split("#look=").next() == Some(id)) {
            if !l.parts.is_empty() && !l.selected.is_empty() {
                let mut def_offs: Vec<u64> = l.parts.iter().filter(|o| o.default).map(|o| o.off).collect();
                def_offs.sort_unstable();
                def_offs.dedup();
                let mut sel_offs = l.selected.clone();
                sel_offs.sort_unstable();
                sel_offs.dedup();
                if sel_offs != def_offs {
                    let escape_exact = |s: &str| -> String {
                        let mut out = String::with_capacity(s.len() + 2);
                        out.push('^');
                        for ch in s.chars() {
                            if matches!(ch, '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$') {
                                out.push('\\');
                            }
                            out.push(ch);
                        }
                        out.push('$');
                        out
                    };
                    let pats: Vec<String> = l
                        .parts
                        .iter()
                        .filter(|o| l.selected.contains(&o.off))
                        .map(|o| escape_exact(&o.name))
                        .collect();
                    if !pats.is_empty() {
                        args.extend(["--parts".into(), pats.join(",")]);
                    }
                }
            }
        }
        let coat = ANIMAL_COAT.load(std::sync::atomic::Ordering::Relaxed);
        if coat > 0 {
            let bound = ANIMAL_COAT_ROOT.lock().unwrap().clone();
            if !bound.is_empty() && prefix.eq_ignore_ascii_case(&bound) {
                args.extend(["--coat".into(), coat.to_string()]);
            }
        }
        if let Some(li) = shown {
            args.extend(["--body-shape".into(), body_shape_spec(&self.body_shape_shown)]);
            let head_skin = HEAD_SKIN.load(std::sync::atomic::Ordering::Relaxed);
            if head_skin > 0 {
                args.extend(["--head-skin".into(), head_skin.to_string()]);
            }
            let clip = self.ped_clip.want.trim();
            if !clip.is_empty() {
                args.extend(["--clip".into(), clip.to_string()]);
                if self.ped_clip.in_place {
                    args.push("--in-place".into());
                }
            }
            if !self.ped_pose.is_zero() {
                args.extend(["--pose".into(), self.ped_pose.spec()]);
            }
            let expr_spec = sixng_core::pedpose::format_expr_spec(&self.expr);
            if !expr_spec.is_empty() {
                args.extend(["--expr".into(), expr_spec]);
            }
            if self.hair.show && !self.hair.selected.is_empty() {
                let mut slots: Vec<&str> = Vec::new();
                for h in &li.hair {
                    if h.grooms.iter().any(|g| self.hair.selected.contains(g)) && !slots.contains(&h.slot.as_str()) {
                        slots.push(h.slot.as_str());
                    }
                }
                if !slots.is_empty() {
                    args.push("--hair".into());
                    args.extend(["--hair-slots".into(), slots.join(",")]);
                    if self.hair.export_ribbons {
                        args.push("--hair-ribbons".into());
                        if self.hair.export_ribbon_width_mm > 0.0 {
                            args.push(format!("{:.2}", self.hair.export_ribbon_width_mm));
                        }
                    }
                    if (self.hair.density - 1.0).abs() > 1e-3 {
                        args.extend(["--hair-density".into(), format!("{:.3}", self.hair.density.clamp(0.05, 1.0))]);
                    }
                    if self.hair.export_max_strands > 0 {
                        args.extend(["--hair-max".into(), self.hair.export_max_strands.to_string()]);
                    }
                    if self.hair.export_points >= 2 {
                        args.extend(["--hair-points".into(), self.hair.export_points.to_string()]);
                    }
                    if self.hair.export_no_guides {
                        args.push("--hair-no-guides".into());
                    }
                    if let Some(style) = self.auto.hair_style.as_deref().filter(|s| !s.trim().is_empty()) {
                        args.extend(["--hair-style".into(), style.trim().to_string()]);
                    }
                }
            }
        }
        Some((file, args))
    }

    /// Build a lightweight animation-only (`--anim-only`) export command for one
    /// or more clips on the currently viewed character or animal.
    /// Writes to `<out>/animations/<model>/<clip_stem>.glb` (skeleton + animation
    /// tracks only, no meshes or textures), honoring `in place`, character `Rig:`
    /// mode, active `--look`, `--body-shape`, and `--pose`.
    pub(crate) fn clip_export(
        &self,
        out_root: &str,
        clips: &[String],
        batch_label: Option<&str>,
    ) -> Option<(String, Vec<String>)> {
        let l = self.loaded.as_ref()?;
        build_clip_export_for_loaded(
            l,
            out_root,
            clips,
            batch_label,
            self.ped_clip.in_place,
            self.export_rig_mode,
            &self.body_shape_shown,
            &self.ped_pose,
        )
    }

    /// True when the 3D viewer currently shows the vehicle model `name` (with
    /// or without `_hi` / `_mid`).
    pub(crate) fn shows_vehicle(&self, name: &str) -> bool {
        let want = crate::vehicle_db::model_key(name);
        !want.is_empty() && self.loaded.as_ref().is_some_and(|l| crate::vehicle_db::model_key(&l.source).eq_ignore_ascii_case(&want))
    }

    /// Current viewer vehicle customizations (config, custom mod parts,
    /// primary paint override, wheels toggle, rim & tyre overrides) for both
    /// Library export (`sixng vehicle`) and Liveries panel export.
    fn vehicle_export_choice(&self) -> crate::livery_ui::VehicleExportChoice {
        let db = self.vehicles.loaded();
        let key = self.loaded.as_ref().map(|l| crate::vehicle_db::model_key(&l.source)).unwrap_or_default();
        let v = db.as_deref().and_then(|d| crate::vehicle_db::find(d, &key));
        self.vehicle_export_choice_for(v)
    }

    fn vehicle_export_choice_for(&self, v: Option<&crate::vehicle_db::Vehicle>) -> crate::livery_ui::VehicleExportChoice {
        let cfg_idx = self.veh_cfg.unwrap_or(self.veh_last_cfg);
        let config = v.map_or(cfg_idx, |v| if v.configs.is_empty() { 0 } else { cfg_idx.min(v.configs.len() - 1) });
        let wheels = self.wheels_on && !self.veh_no_wheels;
        let mut with = Vec::new();
        let mut without = Vec::new();
        let mut paint = None;
        let mut rim = None;
        let mut tyre = None;
        if let Some(v) = v {
            let c = v.configs.get(config);
            // Primary paint override when the user picked a colour that differs
            // from the base configuration's default colour.
            let default_paint = c
                .and_then(|c| c.colour)
                .or_else(|| v.palettes.iter().flatten().map(|p| p.0).find(|col| !crate::vehicle_db::is_placeholder(*col)))
                .map(srgb_to_linear);
            let paint_changed = match default_paint {
                Some(def) => (0..3).any(|k| (self.look.paint[k] - def[k]).abs() > 1e-3),
                None => self.veh_cfg.is_none(),
            };
            if paint_changed {
                paint = Some(self.look.paint);
            }
            // Rim / tyre overrides when the viewer's wheel models differ from
            // the base configuration's rim/tyre stems.
            let rim_stem = sixng_core::vehexport::strip_lod_stem(&self.wheel_rim);
            let cfg_rim = c.and_then(|c| c.rim.as_deref()).map(sixng_core::vehexport::strip_lod_stem);
            if !rim_stem.is_empty() && cfg_rim.as_deref() != Some(rim_stem.as_str()) {
                rim = Some(rim_stem);
            }
            let tyre_stem = sixng_core::vehexport::strip_lod_stem(&self.wheel_tyre);
            let cfg_tyre = c.and_then(|c| c.tyre.as_deref()).map(sixng_core::vehexport::strip_lod_stem);
            if !tyre_stem.is_empty() && cfg_tyre.as_deref() != Some(tyre_stem.as_str()) {
                tyre = Some(tyre_stem);
            }
            // Custom mod parts diff against the base configuration's parts.
            if let (Some(c), Some(l)) = (c, self.loaded.as_ref().filter(|l| !l.parts.is_empty())) {
                let archive = l.parts[0].id.split('@').next().unwrap_or("");
                let ix = self.indexes.lock().unwrap().values().find(|x| x.entries.first().is_some_and(|e| e.id.split('@').next() == Some(archive))).cloned();
                if let Some(ix) = ix {
                    let model = l.source.split_whitespace().nth(1).unwrap_or("");
                    let (_, _, part_names, _, _) = vehicle_part_options(&ix, model, v);
                    let sel: std::collections::HashSet<u64> = l.selected.iter().copied().collect();
                    for o in &l.parts {
                        let Some(names) = part_names.get(&o.off) else { continue };
                        let in_cfg = names.iter().any(|n| c.parts.contains(n));
                        if sel.contains(&o.off) {
                            if !in_cfg {
                                if let Some(&first) = names.first() {
                                    with.push(first);
                                }
                            }
                        } else if in_cfg {
                            for &n in names {
                                if c.parts.contains(&n) {
                                    without.push(n);
                                }
                            }
                        }
                    }
                    with.sort_unstable();
                    with.dedup();
                    without.sort_unstable();
                    without.dedup();
                    without.retain(|p| !with.contains(p));
                }
            }
        }
        let plate = if self.plate_idx == 0 {
            Some("none".to_string())
        } else {
            self.plate_catalog
                .as_ref()
                .and_then(|c| c.plates.get(self.plate_idx - 1))
                .map(|p| p.id_hex.clone())
        };
        let plate_text = (!self.plate_text.trim().is_empty()).then(|| self.plate_text.clone());
        let window_tint = (self.window_tint > 0).then_some(self.window_tint);
        let def_look = crate::render3d::Look::default();
        let paint2 = ((0..3).any(|k| (self.look.paint2nd[k] - def_look.paint2nd[k]).abs() > 1e-3))
            .then_some(self.look.paint2nd);
        let (pearl, pearl_amount) = if self.look.pearl_amount > 1e-3 {
            (Some(self.look.pearl), Some(self.look.pearl_amount.clamp(0.0, 1.0)))
        } else {
            (None, None)
        };
        let finish = if !self.finish_auto && self.look.finish != 4 {
            FINISHES.get(self.look.finish as usize).map(|s| (*s).to_string())
        } else {
            None
        };
        let wear = if !(self.look.wear_levels && self.look.wear_from_config) && self.look.wear > 1e-3 {
            Some(self.look.wear.clamp(0.0, 1.0))
        } else {
            None
        };
        let lamps = {
            let mut s = self.lamps.to_cli_arg();
            if self.siren > 0 {
                s = Some(match s {
                    Some(prev) => format!("{prev},siren"),
                    None => "siren".to_string(),
                });
            }
            s
        };
        crate::livery_ui::VehicleExportChoice {
            config,
            with,
            without,
            wheels,
            paint,
            paint2,
            pearl,
            pearl_amount,
            finish,
            wear,
            lamps,
            rim,
            tyre,
            plate,
            plate_text,
            window_tint,
        }
    }

    /// True when `name` is a known assembled vehicle in the loaded `vehicles.json`
    /// table (read-only check, no disk writes).
    pub(crate) fn can_vehicle_export(&self, name: &str) -> bool {
        let model = crate::vehicle_db::model_key(name);
        !model.is_empty()
            && self
                .vehicles
                .loaded()
                .and_then(|db| crate::vehicle_db::find(&db, &model).map(|v| !v.configs.is_empty()))
                .unwrap_or(false)
    }

    /// The export of an assembled vehicle (`sixng vehicle <model>`) as the
    /// viewer shows it (configuration, custom parts, paint, wheels, livery,
    /// LOD and optional OBJ), or config 0 when not currently open in the 3D
    /// viewer. Returns `None` for loose vehicle parts or when `vehicles.json`
    /// has not loaded yet.
    pub(crate) fn vehicle_export(&self, id: &str, name: &str, out_root: &str, lod: Option<usize>, obj: bool) -> Option<(String, Vec<String>)> {
        let model = crate::vehicle_db::model_key(name);
        if model.is_empty() {
            return None;
        }
        let db = self.vehicles.loaded()?;
        let v = crate::vehicle_db::find(&db, &model)?;
        if v.configs.is_empty() {
            return None;
        }
        let archive = id.split('@').next().unwrap_or("levels").strip_suffix(".rpf").unwrap_or("levels");
        let shown = self.shows_vehicle(&model);
        let choice = if shown {
            self.vehicle_export_choice_for(Some(v))
        } else {
            crate::livery_ui::VehicleExportChoice {
                wheels: !crate::vehicle_db::is_boat(v.vtype),
                ..Default::default()
            }
        };
        let livery_file = if shown && !self.livery.livery.stickers.is_empty() {
            let tmp = Path::new(out_root)
                .join("vehicles")
                .join(export_sanitize(&model))
                .join(format!("{model}.livery.json"));
            let _ = tmp.parent().map(std::fs::create_dir_all);
            crate::livery::save(&tmp, &self.livery.livery).ok().map(|()| tmp)
        } else {
            let saved = sixng_core::vehlivery::saved_file(Path::new(&self.work), &model);
            saved.is_file().then_some(saved)
        };
        let data = crate::vehicle_db::VehicleDb::path(&self.work);
        let data = data.is_file().then_some(data);
        let (file, mut args) = build_vehicle_export_args(
            &model,
            archive,
            out_root,
            &choice,
            data.as_deref(),
            livery_file.as_deref(),
            lod,
            obj,
            self.export_raw_textures,
            tex_cli_arg(self.export_tex_png, self.export_tex_dds),
        );
        if let Some(br) = bake_res_cli_arg(self.export_bake_res) {
            args.extend(["--bake-res".into(), br.into()]);
        }
        Some((file, args))
    }

    /// Build a `sixng weapon` export command for the modular weapon currently
    /// shown in Model Viewer, preserving active attachment selections and
    /// layered-material finish overrides.
    pub(crate) fn weapon_export(&self, id: &str, name: &str, out_root: &str, lod: Option<usize>, obj: bool) -> Option<(String, Vec<String>)> {
        if !sixng_core::weapon::is_weapon(name) {
            return None;
        }
        let stem = sixng_core::weaponexport::strip_lod_stem(name);
        let archive = id.split('@').next().unwrap_or("data").strip_suffix(".rpf").unwrap_or("data");
        let mut with: Vec<String> = Vec::new();
        let mut without: Vec<String> = Vec::new();
        let mut finishes: Vec<(String, String)> = Vec::new();
        if let Some(l) = self.loaded.as_ref().filter(|l| {
            let cur = l.source.split_whitespace().nth(1).unwrap_or("");
            sixng_core::weaponexport::strip_lod_stem(cur) == stem
        }) {
            let sel: std::collections::HashSet<u64> = l.selected.iter().copied().collect();
            let active_groups: std::collections::HashSet<&str> = l
                .parts
                .iter()
                .filter(|p| sel.contains(&p.off))
                .map(|p| p.group.as_str())
                .collect();
            for p in &l.parts {
                let pstem = sixng_core::weaponexport::strip_lod_stem(&p.name);
                if sel.contains(&p.off) {
                    if !p.default {
                        with.push(pstem);
                    }
                } else if p.default && !active_groups.contains(p.group.as_str()) {
                    without.push(pstem);
                }
            }
            for f in l.info["weapon_finishes"].as_array().into_iter().flatten() {
                if let (Some(slot), Some(pr)) = (f["slot"].as_str(), f["selected"].as_str()) {
                    if !slot.is_empty() && !pr.is_empty() {
                        finishes.push((slot.to_string(), pr.to_string()));
                    }
                }
            }
        }
        let file = match lod {
            Some(n) if n > 0 => format!("{stem}_lod{n}.glb"),
            _ => format!("{stem}.glb"),
        };
        let out = Path::new(out_root)
            .join("weapons")
            .join(export_sanitize(&stem))
            .join(&file);
        let mut args: Vec<String> = vec![
            "weapon".into(),
            stem.clone(),
            "--archive".into(),
            archive.into(),
            "-o".into(),
            out.display().to_string(),
            "--tex".into(),
            tex_cli_arg(self.export_tex_png, self.export_tex_dds).into(),
        ];
        if !with.is_empty() {
            args.extend(["--with".into(), with.join(",")]);
        }
        if !without.is_empty() {
            args.extend(["--without".into(), without.join(",")]);
        }
        if !finishes.is_empty() {
            let joined = finishes
                .iter()
                .map(|(s, p)| format!("{s}={p}"))
                .collect::<Vec<_>>()
                .join(",");
            args.extend(["--finish".into(), joined]);
        }
        if let Some(n) = lod {
            args.extend(["--lod".into(), n.to_string()]);
        }
        if obj {
            args.push("--obj".into());
        }
        if self.export_raw_textures {
            args.push("--raw-textures".into());
        }
        if let Some(br) = bake_res_cli_arg(self.export_bake_res) {
            args.extend(["--bake-res".into(), br.into()]);
        }
        Some((stem, args))
    }

    /// Extra `sixng extract` flags preserving active Model Viewer choices
    /// (animal coat variation `--coat`, standalone ped head skin `--head-skin`,
    /// standalone ped rig mode `--rig`, wardrobe variation `--variant`, and
    /// non-neutral `--body-shape`) when exporting a matching model from Library
    /// or Model Viewer.
    pub(crate) fn extract_extra_args(&self, id: &str, name: &str) -> Vec<String> {
        let mut extra = Vec::new();
        let coat = ANIMAL_COAT.load(std::sync::atomic::Ordering::Relaxed);
        if coat > 0 {
            let bound = ANIMAL_COAT_ROOT.lock().unwrap().clone();
            let target_root = sixng_core::partskin::animal_root(name)
                .or_else(|| sixng_core::partskin::animal_root(id));
            if !bound.is_empty()
                && (target_root.is_some_and(|r| r.eq_ignore_ascii_case(&bound))
                    || name.eq_ignore_ascii_case(&bound))
            {
                extra.extend(["--coat".into(), coat.to_string()]);
            }
        }
        let head = HEAD_SKIN.load(std::sync::atomic::Ordering::Relaxed);
        if head > 0
            && (sixng_core::headskin::is_head(name)
                || self.loaded.as_ref().is_some_and(|l| {
                    l.source.contains(id) && sixng_core::headskin::is_head(&l.source)
                }))
        {
            extra.extend(["--head-skin".into(), head.to_string()]);
        }
        let matches_loaded = self.loaded.as_ref().is_some_and(|l| {
            l.source.split_whitespace().next() == Some(id)
                || split_variant(&l.base).0 == id
                || l.source.contains(id)
        });
        let is_ped = sixng_core::outfit::is_ped_part(name)
            || (matches_loaded && self.loaded.as_ref().is_some_and(Loaded::is_ped_piece));
        if is_ped && self.export_rig_mode != sixng_core::outfit::RigMode::Native {
            extra.extend(["--rig".into(), self.export_rig_mode.as_str().into()]);
        }
        if matches_loaded {
            if let Some(vi) = self.drawable_variant_pick {
                extra.extend(["--variant".into(), (vi + 1).to_string()]);
            }
            if is_ped && self.body_shape_shown != NEUTRAL_BODY {
                extra.extend(["--body-shape".into(), body_shape_spec(&self.body_shape_shown)]);
            }
            if self.hair.show
                && !self.hair.selected.is_empty()
                && self.loaded.as_ref().is_some_and(|l| {
                    l.standalone_hair
                        .iter()
                        .any(|h| h.grooms.iter().any(|g| self.hair.selected.contains(g)))
                })
            {
                extra.push("--hair".into());
                if self.export_hair_abc {
                    extra.push("--hair-abc".into());
                }
                if self.hair.export_ribbons {
                    extra.push("--hair-ribbons".into());
                    if self.hair.export_ribbon_width_mm > 0.0 {
                        extra.push(format!("{:.2}", self.hair.export_ribbon_width_mm));
                    }
                }
                if (self.hair.density - 1.0).abs() > 1e-3 {
                    extra.extend(["--hair-density".into(), format!("{:.3}", self.hair.density.clamp(0.05, 1.0))]);
                }
                if self.hair.export_max_strands > 0 {
                    extra.extend(["--hair-max".into(), self.hair.export_max_strands.to_string()]);
                }
                if self.hair.export_points >= 2 {
                    extra.extend(["--hair-points".into(), self.hair.export_points.to_string()]);
                }
                if self.hair.export_no_guides {
                    extra.push("--hair-no-guides".into());
                }
            }
        }
        extra
    }

    /// Build a Jobs export command for the model currently shown in Model Viewer
    /// at its active LOD level, preserving all active viewer customizations
    /// (character outfit/pose/expressions/clip/hair, vehicle config/parts/paint/wheels/livery,
    /// animal coat, head skin, and multi-part/weapon attachment selections).
    pub(crate) fn current_export(&self, out_root: &str, obj: bool) -> Option<(String, Vec<String>)> {
        let l = self.loaded.as_ref()?;
        let active_lod = l
            .lods
            .get(l.lod)
            .and_then(|p| lod_level(p))
            .unwrap_or_else(|| primary_lod(&l.info));
        if let Some(look) = &l.look {
            let id = l
                .base
                .split("#look=")
                .next()
                .filter(|s| s.contains("#outfit:"))
                .map(str::to_string)
                .unwrap_or_else(|| format!("packs.rpf#outfit:{}", look.model));
            return self.outfit_export(&id, out_root, Some(active_lod), obj);
        }
        if l.base.contains("#outfit:") {
            let id = l.base.split("#look=").next().unwrap_or(&l.base);
            return self.outfit_export(id, out_root, Some(active_lod), obj);
        }
        let first_tok = l.source.split_whitespace().next().unwrap_or("");
        let name_tok = l.source.split_whitespace().nth(1).unwrap_or(first_tok);
        if self.is_vehicle() {
            if let Some(res) = self.vehicle_export(first_tok, name_tok, out_root, Some(active_lod), obj) {
                return Some(res);
            }
        }
        if sixng_core::weapon::is_weapon(name_tok) {
            if let Some(res) = self.weapon_export(first_tok, name_tok, out_root, Some(active_lod), obj) {
                return Some(res);
            }
        }
        // External local .glb files cannot be re-extracted from game archives.
        if !first_tok.contains('@') {
            return None;
        }
        let archive = first_tok.split('@').next().unwrap_or("");
        if archive.is_empty() {
            return None;
        }
        let selected_ids: Vec<String> = if !l.parts.is_empty() && !l.selected.is_empty() {
            l.parts
                .iter()
                .filter(|p| l.selected.contains(&p.off))
                .map(|p| p.id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let ids = if selected_ids.is_empty() {
            first_tok.to_string()
        } else {
            selected_ids.join(",")
        };
        let mut args = vec![
            "extract".into(),
            archive.into(),
            "--id".into(),
            ids,
            "-o".into(),
            out_root.into(),
            "--tex".into(),
            tex_cli_arg(self.export_tex_png, self.export_tex_dds).into(),
            "--lod".into(),
            active_lod.to_string(),
        ];
        args.extend(self.extract_extra_args(first_tok, name_tok));
        if obj {
            args.push("--obj".into());
        }
        if self.export_raw_textures {
            args.push("--raw-textures".into());
        }
        if let Some(br) = bake_res_cli_arg(self.export_bake_res) {
            args.extend(["--bake-res".into(), br.into()]);
        }
        Some((name_tok.to_string(), args))
    }

    /// Build an assembled MLO interior export command (`sixng interior-export`)
    /// when the currently viewed model belongs to the Interiors category.
    pub(crate) fn current_interior_export(&self, out_root: &str, obj: bool) -> Option<(String, Vec<String>)> {
        let l = self.loaded.as_ref()?;
        let first_tok = l.source.split_whitespace().next()?;
        if !first_tok.contains('@') {
            return None;
        }
        let name_tok = l.source.split_whitespace().nth(1).unwrap_or(first_tok);
        let name_low = name_tok.to_ascii_lowercase();
        let is_int = self
            .picker
            .items()
            .and_then(|items| items.iter().find(|i| i.id == first_tok).map(|i| i.cat))
            == Some(crate::model_picker::Cat::Interiors)
            || name_low.starts_with("int_")
            || name_low.starts_with("v_")
            || name_low.contains("_int_");
        if !is_int {
            return None;
        }
        let archive = first_tok
            .split('@')
            .next()
            .unwrap_or("levels")
            .strip_suffix(".rpf")
            .unwrap_or("levels");
        let active_lod = l
            .lods
            .get(l.lod)
            .and_then(|p| lod_level(p))
            .unwrap_or_else(|| primary_lod(&l.info));
        let args = crate::library::build_interior_export_args(
            name_tok,
            archive,
            out_root,
            Some(active_lod),
            crate::library::InteriorExportOptions::default(),
            obj,
        );
        Some((name_tok.to_string(), args))
    }
}

/// Convert linear RGB `[0..1]` to 6-digit sRGB hex `RRGGBB` (matching
/// `sixng_core::material::parse_paint`).
fn linear_to_srgb_hex(c: [f32; 3]) -> String {
    let ch = |x: f32| -> u8 {
        let x = x.clamp(0.0, 1.0);
        let s = if x <= 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
        (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    };
    format!("{:02x}{:02x}{:02x}", ch(c[0]), ch(c[1]), ch(c[2]))
}

/// Map the GUI PNG/DDS export checkboxes to a CLI `--tex` argument.
/// Falls back to `"png"` if both checkboxes are cleared so exports still produce textures.
pub fn tex_cli_arg(png: bool, dds: bool) -> &'static str {
    match (png, dds) {
        (true, true) => "both",
        (false, true) => "dds",
        (true, false) | (false, false) => "png",
    }
}

fn build_vehicle_export_args(
    model: &str,
    archive: &str,
    out_root: &str,
    choice: &crate::livery_ui::VehicleExportChoice,
    data: Option<&Path>,
    livery: Option<&Path>,
    lod: Option<usize>,
    obj: bool,
    raw_textures: bool,
    tex_arg: &str,
) -> (String, Vec<String>) {
    let stem = if choice.config > 0 { format!("{model}_cfg{}", choice.config + 1) } else { model.to_string() };
    let file = match lod {
        Some(n) if n > 0 => format!("{stem}_lod{n}.glb"),
        _ => format!("{stem}.glb"),
    };
    let out = Path::new(out_root)
        .join("vehicles")
        .join(export_sanitize(model))
        .join(&file);
    let mut args: Vec<String> = vec![
        "vehicle".into(),
        model.into(),
        "--archive".into(),
        archive.into(),
        "-o".into(),
        out.display().to_string(),
        "--tex".into(),
        tex_arg.into(),
    ];
    if choice.config > 0 {
        args.extend(["--config".into(), choice.config.to_string()]);
    }
    if !choice.wheels {
        args.push("--no-wheels".into());
    }
    if !choice.with.is_empty() {
        args.extend(["--with".into(), choice.with.iter().map(|p| format!("{p:08x}")).collect::<Vec<_>>().join(",")]);
    }
    if !choice.without.is_empty() {
        args.extend(["--without".into(), choice.without.iter().map(|p| format!("{p:08x}")).collect::<Vec<_>>().join(",")]);
    }
    if let Some(c) = choice.paint {
        args.extend(["--paint".into(), linear_to_srgb_hex(c)]);
    }
    if let Some(c2) = choice.paint2 {
        args.extend(["--paint2".into(), linear_to_srgb_hex(c2)]);
    }
    if let (Some(pr), Some(pa)) = (choice.pearl, choice.pearl_amount.filter(|&a| a > 1e-3)) {
        args.extend(["--pearl".into(), linear_to_srgb_hex(pr)]);
        args.extend(["--pearl-amount".into(), format!("{pa:.3}")]);
    }
    if let Some(fin) = choice.finish.as_deref().filter(|s| !s.is_empty() && *s != "as stored" && *s != "stored") {
        args.extend(["--finish".into(), fin.into()]);
    }
    if let Some(w) = choice.wear.filter(|&w| w > 1e-3) {
        args.extend(["--wear".into(), format!("{w:.3}")]);
    }
    if let Some(ls) = choice.lamps.as_deref().filter(|s| !s.is_empty()) {
        args.extend(["--lamps".into(), ls.into()]);
    }
    if let Some(r) = choice.rim.as_deref().filter(|s| !s.is_empty()) {
        args.extend(["--rim".into(), r.into()]);
    }
    if let Some(t) = choice.tyre.as_deref().filter(|s| !s.is_empty()) {
        args.extend(["--tyre".into(), t.into()]);
    }
    if let Some(p) = choice.plate.as_deref().filter(|s| !s.is_empty()) {
        args.extend(["--plate".into(), p.into()]);
    }
    if let Some(pt) = choice.plate_text.as_deref().filter(|s| !s.trim().is_empty()) {
        args.extend(["--plate-text".into(), pt.into()]);
    }
    if let Some(wt) = choice.window_tint {
        args.extend(["--window-tint".into(), wt.to_string()]);
    }
    if let Some(d) = data {
        args.extend(["--data".into(), d.display().to_string()]);
    }
    if let Some(l) = livery {
        args.extend(["--livery".into(), l.display().to_string()]);
    }
    match lod {
        None => args.extend(["--lod".into(), "all".into()]),
        Some(n) if n > 0 => args.extend(["--lod".into(), n.to_string()]),
        Some(_) => {}
    }
    if obj {
        args.push("--obj".into());
    }
    if raw_textures {
        args.push("--raw-textures".into());
    }
    (file, args)
}

impl ModelView {

    /// Character panel: the outfit of the game's outfit list, the body shape
    /// and what the viewer filled in. Returns the query to reload with.
    /// "Animation" for an animal: the clip dictionaries of its species to
    /// pick from, and the same playback controls as a character has.
    fn animal_clip_ui(&mut self, ui: &mut egui::Ui) {
        let Some(l) = self.loaded.as_ref().filter(|l| l.look.is_none() && !l.is_ped_piece() && l.takes_clips()) else { return };
        let fit = sixng_core::anim::ClipFit::Animal(l.source.clone());
        let out_root = if self.out.trim().is_empty() {
            Path::new(&self.work).join("out").display().to_string()
        } else {
            self.out.trim().to_string()
        };
        let mut req: Option<(String, Vec<String>)> = None;
        egui::CollapsingHeader::new("Animation").default_open(true).show(ui, |ui| {
            if self.clip_picker.ui(ui, &mut self.ped_clip.want, fit, &self.game, &self.work) {
                self.ped_clip.playing = !self.ped_clip.want.trim().is_empty();
            }
            if self.ped_clip.anim.is_some() {
                ui.horizontal(|ui| {
                    if ui.button(if self.ped_clip.playing { "⏸" } else { "▶" }).clicked() {
                        self.ped_clip.playing = !self.ped_clip.playing;
                    }
                    ui.add(egui::Slider::new(&mut self.ped_clip.pos, 0.0..=1.0).show_value(false));
                    ui.checkbox(&mut self.ped_clip.in_place, "in place").on_hover_text("Leave out the clip's own movement over the ground (its mover tracks), so the animal stays where it is.");
                });
            }
            if let Some(r) = clip_export_buttons_ui(
                ui,
                l,
                &out_root,
                &self.ped_clip,
                &self.clip_picker,
                self.export_rig_mode,
                &self.body_shape_shown,
                &self.ped_pose,
            ) {
                req = Some(r);
            }
            if !self.ped_clip.status.is_empty() {
                ui.label(egui::RichText::new(&self.ped_clip.status).weak().small());
            }
            ui.label(egui::RichText::new("A clip of anim.rpf on this animal's skeleton. A dictionary alone plays its move or idle clip; some dictionaries hold clips whose animation data is stored elsewhere and is not decoded. Fur uses the groom's stored bone weights (falling back to nearest skin where absent).").weak().small());
        });
        if req.is_some() {
            self.export_request = req;
        }
    }

    fn look_ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let l = self.loaded.as_ref()?;
        let Some(look) = l.look.as_ref() else {
            if let Some((_, p)) = l.base.split_once("#outfit:") {
                if let Some(err) = l.info.get("outfit_list").and_then(|v| v.as_str()) {
                    ui.horizontal(|ui| {
                        ui.heading("Character");
                        if ui.button("🎬 Open in scenes").on_hover_text("The Scenes tab, filtered to every cutscene with this character in the cast").clicked() {
                            self.open_scenes = Some(p.split('#').next().unwrap_or(p).to_string());
                        }
                    });
                    ui.colored_label(egui::Color32::from_rgb(230, 175, 95), outfit_fallback_hint(err));
                    ui.separator();
                }
            }
            return None;
        };
        let mut reload = None;
        ui.horizontal(|ui| {
            ui.heading("Character");
            if let Some((_, p)) = l.base.split_once("#outfit:") {
                if ui.button("🎬 Open in scenes").on_hover_text("The Scenes tab, filtered to every cutscene with this character in the cast").clicked() {
                    self.open_scenes = Some(p.split('#').next().unwrap_or(p).to_string());
                }
            }
        });
        if let Some(err) = l.info.get("outfit_list").and_then(|v| v.as_str()) {
            ui.colored_label(egui::Color32::from_rgb(230, 175, 95), outfit_fallback_hint(err));
        }
        egui::Grid::new("look_grid").num_columns(2).show(ui, |ui| {
            ui.label("Outfit");
            let text = |k: usize| format!("{}: {}", k + 1, look.labels.get(k).map(String::as_str).unwrap_or("?"));
            egui::ComboBox::from_id_salt("look_outfit")
                .selected_text(text(look.current))
                .width((ui.available_width() - 60.0).clamp(120.0, 260.0))
                .truncate()
                .show_ui(ui, |ui| {
                for k in 0..look.labels.len() {
                    let label = if k == 0 { format!("{}  (default)", text(k)) } else { text(k) };
                    if ui.selectable_label(k == look.current, label).clicked() && k != look.current {
                        let base = l.base.split("#look=").next().unwrap_or(&l.base);
                        reload = Some(format!("{base}#look={k}"));
                    }
                }
            });
            ui.end_row();
        });
        ui.label(egui::RichText::new("The outfits the game lists for this character, in its order. The first one is shown by default.").weak().small());
        if let Some(k) = look.parts.as_deref().and_then(|set| crate::ped_parts::ui(ui, set, look.current)) {
            let base = l.base.split("#look=").next().unwrap_or(&l.base);
            reload = Some(format!("{base}#look={k}"));
        }
        let mut shape = *BODY_SHAPE.lock().unwrap();
        let before = shape;
        let mut released = false;
        body_shape_sliders_ui(ui, "body", &mut shape, &mut released);
        ui.horizontal(|ui| {
            let preset = look.body_preset;
            ui.label("Preset");
            let selected = active_body_preset_label(&shape, preset.as_ref(), &look.body_presets);
            egui::ComboBox::from_id_salt("body_shape_preset")
                .selected_text(selected)
                .width(150.0)
                .show_ui(ui, |ui| {
                    if let Some(gp) = preset {
                        if ui.selectable_label(body_shape_approx_eq(&shape, &gp), "Game preset").clicked() {
                            shape = gp;
                            released = true;
                        }
                    }
                    if ui.selectable_label(body_shape_approx_eq(&shape, &NEUTRAL_BODY), "Neutral (0)").clicked() {
                        shape = NEUTRAL_BODY;
                        released = true;
                    }
                    if !look.body_presets.is_empty() {
                        ui.separator();
                        for (label, ps) in &look.body_presets {
                            if ui.selectable_label(body_shape_approx_eq(&shape, ps), label).clicked() {
                                shape = *ps;
                                released = true;
                            }
                        }
                    }
                });
            if ui.add_enabled(preset.is_some(), egui::Button::new("Game preset")).on_hover_text("Back to this outfit's in-game body-shape preset.").clicked() {
                shape = preset.unwrap_or(NEUTRAL_BODY);
                released = true;
            }
            if ui.button("Neutral (0)").on_hover_text("Every control 0 (0 weight, 0 muscle — unshaped base skeleton, not this character's in-game preset).").clicked() {
                shape = NEUTRAL_BODY;
                released = true;
            }
        });
        if let Some(p) = &look.body_shape {
            let how = if look.body_preset.is_some() { "the sliders open in its values" } else { "its values could not be read (index anim.rpf and common.rpf); the sliders open neutral (0 weight, 0 muscle)" };
            ui.label(egui::RichText::new(format!("Body-shape preset of this outfit: {p} ({how}).")).weak().small());
        }
        ui.checkbox(&mut self.look.skin_detail, "skin detail").on_hover_text("The engine's skin detail maps (pores, fine wrinkles) on the bare skin, as the game draws them up close. Turn it off to see whether a pattern on the skin comes from them. Also --skin-detail off or SIXNG_SKIN_DETAIL=0.");
        if shape != before {
            *BODY_SHAPE.lock().unwrap() = shape;
        }
        // reload when a drag ends (or a value was typed), not on every step,
        // and never while a background character load is already updating BODY_SHAPE
        if !self.loading && (released || !ui.ctx().input(|i| i.pointer.any_down())) && shape != self.body_shape_shown {
            self.body_shape_shown = shape;
            reload = reload.or_else(|| Some(self.query.clone()));
        }
        egui::CollapsingHeader::new("Pose").default_open(true).show(ui, |ui| {
            ped_pose_controls_ui(ui, "pose_grid", &mut self.ped_pose);
        });
        let mut clip_export_req: Option<(String, Vec<String>)> = None;
        let out_root = if self.out.trim().is_empty() {
            Path::new(&self.work).join("out").display().to_string()
        } else {
            self.out.trim().to_string()
        };
        egui::CollapsingHeader::new("Animation").default_open(true).show(ui, |ui| {
            let female = look.model.is_empty() || l.parts.iter().any(|p| l.selected.contains(&p.off) && p.name.contains("_fr1_"));
            if self.clip_picker.ui(ui, &mut self.ped_clip.want, sixng_core::anim::ClipFit::Person, &self.game, &self.work) {
                self.ped_clip.playing = !self.ped_clip.want.trim().is_empty();
            }
            if ui.button("Walk").on_hover_text("A walk clip of the game for this body type").clicked() {
                self.ped_clip.want = format!("gameplay@locomotion@{}_character@{}@normal@standing@walk@stance_neutral/move", if female { "female" } else { "male" }, if female { "kat" } else { "raul" });
                self.ped_clip.playing = true;
                self.ped_pose = PedPose::default();
            }
            if self.ped_clip.anim.is_some() {
                ui.horizontal(|ui| {
                    if ui.button(if self.ped_clip.playing { "⏸" } else { "▶" }).clicked() {
                        self.ped_clip.playing = !self.ped_clip.playing;
                    }
                    ui.add(egui::Slider::new(&mut self.ped_clip.pos, 0.0..=1.0).show_value(false));
                    ui.checkbox(&mut self.ped_clip.in_place, "in place").on_hover_text("Leave out the clip's own movement over the ground (its mover tracks), so the character stays where it is.");
                });
            }
            if let Some(r) = clip_export_buttons_ui(
                ui,
                l,
                &out_root,
                &self.ped_clip,
                &self.clip_picker,
                self.export_rig_mode,
                &self.body_shape_shown,
                &self.ped_pose,
            ) {
                clip_export_req = Some(r);
            }
            if !self.ped_clip.status.is_empty() {
                ui.label(egui::RichText::new(&self.ped_clip.status).weak().small());
            }
            ui.label(egui::RichText::new("A clip of anim.rpf on this skeleton: pick a dictionary (type words of its name to narrow the list), then a clip in it; greyed clips store their animation data elsewhere and do not play. ✏ takes a typed or pasted name, also a cutscene: cin@<scene> plays this character's clip of that scene. The Pose angles are added on top.").weak().small());
        });
        for n in &look.notes {
            ui.label(egui::RichText::new(n).weak().small());
        }
        if !look.hair.is_empty() {
            ui.label("Hair");
            for h in &look.hair {
                let mut on = !h.grooms.is_empty() && h.grooms.iter().all(|g| self.hair.selected.contains(g));
                let name = h.placeholder.trim_end_matches("_full");
                let mut text = if h.exact { format!("{}: {name}", h.slot) } else { format!("{}: {name} ({:.0} %)", h.slot, h.confidence * 100.0) };
                if h.off_head > 0 {
                    text += &format!(", {} piece(s) not on this head left out", h.off_head);
                }
                if h.colour.is_some() {
                    text += ", stored colour";
                }
                if ui.checkbox(&mut on, text).on_hover_text(if h.exact { "The strand grooms of this hair asset, read from the game: the asset lists its pieces by the ids of their files." } else { "The strand grooms placed for this hair asset. The game's own link could not be read here (it needs the archive's table of contents), so they are placed by name words, archive order, piece counts and where the strand roots lie. The percentage is that model's probability of this placement. Shown at the start: 50 % or more, or 20 % or more when every piece is rooted on this head (a probable style, not a certain one). Pieces whose strand roots do not lie on this head are left out." }).changed() {
                    self.hair.selected.retain(|g| !h.grooms.contains(g));
                    if on {
                        self.hair.selected.extend(h.grooms.iter().copied());
                    }
                }
            }
        }
        let unplaced: Vec<String> = look.strands.iter().filter(|s| !look.hair.iter().any(|h| h.slot == s.0)).map(|s| s.1.clone()).collect();
        let swatches = (!look.hair.is_empty()).then(|| look.hair_swatches.clone());
        if let Some(sw) = swatches {
            self.hair_pieces_ui(ui, &sw);
        }
        if !unplaced.is_empty() {
            ui.label(egui::RichText::new(format!("Strand hair with no grooms placed: {}", unplaced.join(", "))).weak().small());
        }
        if clip_export_req.is_some() {
            self.export_request = clip_export_req;
        }
        ui.separator();
        reload
    }

    /// Standalone humanoid ped piece controls (clothing, heads, body parts):
    /// Body shape sliders (reloading with `BODY_SHAPE`), compact Pose angles,
    /// and Animation clip picker (so facial expression clips & animations play
    /// live alongside `Expression` morph sliders).
    fn standalone_ped_ui(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let l = self.loaded.as_ref().filter(|l| l.is_ped_piece())?;
        let female = sixng_core::pedskel::is_female_name(&l.source);
        let standalone_fur = l.standalone_hair.clone();
        let mut reload = None;
        let mut shape = *BODY_SHAPE.lock().unwrap();
        let before = shape;
        let mut released = false;
        egui::CollapsingHeader::new("Body shape")
            .id_salt("standalone_body_shape")
            .show(ui, |ui| {
                body_shape_sliders_ui(ui, "standalone_body", &mut shape, &mut released);
                if ui
                    .button("Neutral (0)")
                    .on_hover_text("Reset every body-shape control back to 0 (unshaped neutral skeleton).")
                    .clicked()
                {
                    shape = NEUTRAL_BODY;
                    released = true;
                }
            });
        if shape != before {
            *BODY_SHAPE.lock().unwrap() = shape;
        }
        if !self.loading && (released || !ui.ctx().input(|i| i.pointer.any_down())) && shape != self.body_shape_shown {
            self.body_shape_shown = shape;
            reload = Some(self.query.clone());
        }
        egui::CollapsingHeader::new("Pose")
            .id_salt("standalone_ped_pose")
            .show(ui, |ui| {
                ped_pose_controls_ui(ui, "standalone_pose_grid", &mut self.ped_pose);
            });
        egui::CollapsingHeader::new("Animation")
            .id_salt("standalone_ped_anim")
            .show(ui, |ui| {
                if self.clip_picker.ui(
                    ui,
                    &mut self.ped_clip.want,
                    sixng_core::anim::ClipFit::Person,
                    &self.game,
                    &self.work,
                ) {
                    self.ped_clip.playing = !self.ped_clip.want.trim().is_empty();
                }
                if ui
                    .button("Walk")
                    .on_hover_text("A walk clip of the game for this body type")
                    .clicked()
                {
                    self.ped_clip.want = format!(
                        "gameplay@locomotion@{}_character@{}@normal@standing@walk@stance_neutral/move",
                        if female { "female" } else { "male" },
                        if female { "kat" } else { "raul" }
                    );
                    self.ped_clip.playing = true;
                    self.ped_pose = PedPose::default();
                }
                if self.ped_clip.anim.is_some() {
                    ui.horizontal(|ui| {
                        if ui.button(if self.ped_clip.playing { "⏸" } else { "▶" }).clicked() {
                            self.ped_clip.playing = !self.ped_clip.playing;
                        }
                        ui.add(egui::Slider::new(&mut self.ped_clip.pos, 0.0..=1.0).show_value(false));
                        ui.checkbox(&mut self.ped_clip.in_place, "in place")
                            .on_hover_text("Leave out the clip's own movement over the ground (its mover tracks).");
                    });
                }
                if !self.ped_clip.status.is_empty() {
                    ui.label(egui::RichText::new(&self.ped_clip.status).weak().small());
                }
                ui.label(
                    egui::RichText::new(
                        "Play any humanoid body or facial clip from anim.rpf directly on this standalone piece (facial clips also drive head shape keys alongside the Expression panel).",
                    )
                    .weak()
                    .small(),
                );
            });
        if !standalone_fur.is_empty() {
            egui::CollapsingHeader::new("Fur")
                .id_salt("standalone_ped_fur")
                .default_open(true)
                .show(ui, |ui| {
                    for h in &standalone_fur {
                        let mut on = !h.grooms.is_empty() && h.grooms.iter().all(|g| self.hair.selected.contains(g));
                        let name = h.placeholder.trim_end_matches("_full");
                        let text = if h.exact {
                            format!("{}: {name} ({} piece{})", h.slot, h.grooms.len(), if h.grooms.len() == 1 { "" } else { "s" })
                        } else {
                            format!("{}: {name} ({:.0} %)", h.slot, h.confidence * 100.0)
                        };
                        if ui
                            .checkbox(&mut on, text)
                            .on_hover_text("Show/hide strand fur linked to this garment; exported automatically with `--hair` when checked.")
                            .changed()
                        {
                            self.hair.selected.retain(|g| !h.grooms.contains(g));
                            if on {
                                self.hair.selected.extend(h.grooms.iter().copied());
                            }
                        }
                    }
                    ui.label(
                        egui::RichText::new(
                            "Fur takes its colour from the active outfit Variation above (or the garment's stored hair colour table). Open \"Hair and fur (grooms)\" for ribbon/density export presets.",
                        )
                        .weak()
                        .small(),
                    );
                });
        }
        ui.separator();
        reload
    }

    /// A character's hair colours: one row per piece (hair, brows, lashes,
    /// beard ...), each with its own colour, its stored colours, or the same
    /// colour as another piece; the palette swatches paint the chosen piece.
    fn hair_pieces_ui(&mut self, ui: &mut egui::Ui, swatches: &[[u8; 3]]) {
        let n = self.hair.pieces.len();
        if n == 0 {
            return;
        }
        let has_tones = !self.hair.tones.is_empty();
        ui.label("Hair colours").on_hover_text("Each piece has its own colour, or the same colour as another piece. Click a piece's name to choose it for the palette swatches below.");
        egui::Grid::new("hair_pieces").num_columns(3).spacing([6.0, 2.0]).show(ui, |ui| {
            for i in 0..n {
                let slot = self.hair.pieces[i].slot.clone();
                if ui.selectable_label(self.hair.paint == i, &slot).on_hover_text("Paint this piece with the palette swatches").clicked() {
                    self.hair.paint = i;
                }
                let link = self.hair.pieces[i].link.clone();
                let targets: Vec<String> = self.hair.pieces.iter().enumerate().filter(|(j, p)| *j != i && p.link.is_none()).map(|(_, p)| p.slot.clone()).collect();
                let mut pick = link.clone();
                egui::ComboBox::from_id_salt(("hair_link", i))
                    .selected_text(link.as_ref().map_or("own colour".to_string(), |l| format!("same as {l}")))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut pick, None, "own colour");
                        for t in &targets {
                            ui.selectable_value(&mut pick, Some(t.clone()), format!("same as {t}"));
                        }
                    });
                if pick != link {
                    // keep what is drawn: a piece cut loose starts from the colour it showed
                    let r = self.hair.resolve(i);
                    let (c, st) = (self.hair.pieces[r].colour, self.hair.pieces[r].stored);
                    let p = &mut self.hair.pieces[i];
                    p.colour = c;
                    p.stored = st;
                    p.link = pick.clone();
                    // pieces that followed this one now follow its new target
                    if let Some(t) = pick {
                        for q in &mut self.hair.pieces {
                            if q.link.as_deref() == Some(slot.as_str()) {
                                q.link = Some(t.clone());
                            }
                        }
                    }
                }
                ui.horizontal(|ui| {
                    if self.hair.pieces[i].link.is_none() {
                        let p = &mut self.hair.pieces[i];
                        // a colour picked here is drawn: it turns the stored colours off
                        if ui.color_edit_button_rgb(&mut p.colour).changed() {
                            p.stored = false;
                        }
                        if has_tones {
                            ui.checkbox(&mut p.stored, "stored").on_hover_text("On: each groom of this piece (and of the pieces linked to it) takes the colours of the hair preset its item names. Off: the colour picked here.");
                        }
                    } else {
                        let r = self.hair.resolve(i);
                        let p = &self.hair.pieces[r];
                        let c = p.colour.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 2.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
                        if p.stored {
                            ui.label(egui::RichText::new("stored").weak());
                        }
                    }
                });
                ui.end_row();
            }
        });
        ui.label(egui::RichText::new("(stored for items that name the hair palette; most leave it to the game, so pick one)").weak().small());
        if !swatches.is_empty() {
            let r = self.hair.resolve(self.hair.paint.min(n - 1));
            ui.label(egui::RichText::new(format!("palette: paints {}", self.hair.pieces[r].slot)).weak().small());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                for c in swatches.iter().take(64) {
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                    ui.painter().rect_filled(rect, 2.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
                    if resp.on_hover_text("A colour of the game's hair palette (ped_tint_hair)").clicked() {
                        let p = &mut self.hair.pieces[r];
                        p.colour = c.map(|x| x as f32 / 255.0);
                        p.stored = false;
                    }
                }
            });
        }
    }

    /// Parts panel for animals and characters: one choice (or none) per
    /// group, plus buttons for the named alternate sets. Returns the query to
    /// reload with when the choice changes.
    fn parts_ui(&self, ui: &mut egui::Ui) -> Option<String> {
        let l = self.loaded.as_ref()?;
        if l.parts.is_empty() {
            return None;
        }
        let mut groups: std::collections::BTreeMap<&str, Vec<&crate::assemble::PartOpt>> =
            Default::default();
        for o in &l.parts {
            groups.entry(o.group.as_str()).or_default().push(o);
        }
        let mut sel = l.selected.clone();
        let mut changed = false;
        ui.heading(format!(
            "Parts ({} shown of {})",
            l.selected.len(),
            l.parts.len()
        ));
        ui.label(
            egui::RichText::new("One choice per group. Accessories and alternate sets start off; a vehicle starts with the parts of its first configuration.")
                .weak(),
        );
        egui::Grid::new("parts_grid")
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                for (g, opts) in &groups {
                    let cur = opts.iter().find(|o| l.selected.contains(&o.off));
                    ui.label(*g);
                    let text = cur
                        .map(|o| o.label.clone())
                        .unwrap_or_else(|| "none".into());
                    egui::ComboBox::from_id_salt(("part", *g))
                        .selected_text(text)
                        .width(240.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            let mut set = |keep: Option<u64>| {
                                sel.retain(|x| !opts.iter().any(|o| o.off == *x));
                                sel.extend(keep);
                                changed = true;
                            };
                            if ui.selectable_label(cur.is_none(), "none").clicked() && cur.is_some()
                            {
                                set(None);
                            }
                            for o in opts {
                                let mut label = o.label.clone();
                                if o.default && o.label != "default" {
                                    label += "  (default)";
                                }
                                let on = cur.map(|c| c.off) == Some(o.off);
                                if ui
                                    .selectable_label(on, label)
                                    .on_hover_text(&o.name)
                                    .clicked()
                                    && !on
                                {
                                    set(Some(o.off));
                                }
                            }
                        });
                    ui.end_row();
                }
            });
        // weapon finishes: the variant presets of the weapon's finish mods, per part type
        let mut finish: Vec<(String, Option<String>)> = Vec::new();
        let mut finish_changed = false;
        if let Some(builds) = l.info["weapon_builds"].as_array().filter(|a| !a.is_empty()) {
            let mut sel_sorted = l.selected.clone();
            sel_sorted.sort_unstable();
            let build_offs = |b: &serde_json::Value| -> Vec<u64> {
                b["parts"].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).collect()
            };
            let build_label = |b: &serde_json::Value| -> String {
                let pr = b["preset"].as_str().unwrap_or("");
                let np = b["parts"].as_array().map_or(0, Vec::len);
                let nf = b["finishes"].as_array().map_or(0, Vec::len);
                let w = b["weathering"].as_u64().unwrap_or(0);
                let mut s = format!("{pr} ({np} parts");
                if nf > 0 {
                    s.push_str(&format!(", {nf} fin"));
                }
                if w > 0 {
                    s.push_str(&format!(", wear {w}"));
                }
                s.push(')');
                s
            };
            let active = builds.iter().find(|b| {
                let mut bo = build_offs(b);
                bo.sort_unstable();
                bo == sel_sorted
            });
            ui.horizontal(|ui| {
                ui.label(format!("Preset ({})", builds.len()));
                egui::ComboBox::from_id_salt("weapon_build_preset")
                    .selected_text(active.map(build_label).unwrap_or_else(|| "custom".into()))
                    .width(240.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for b in builds {
                            let on = active.is_some_and(|a| a["preset"] == b["preset"]);
                            if ui.selectable_label(on, build_label(b)).clicked() && !on {
                                sel = build_offs(b);
                                finish = b["finishes"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|pair| {
                                        let a = pair.as_array()?;
                                        Some((a.first()?.as_str()?.to_string(), Some(a.get(1)?.as_str()?.to_string())))
                                    })
                                    .collect();
                                changed = true;
                                finish_changed = true;
                            }
                        }
                    });
            });
        }
        let preset_override_finish = finish_changed;
        if let Some(fs) = l.info["weapon_finishes"].as_array().filter(|a| !a.is_empty()) {
            ui.label(egui::RichText::new("Finishes (the colour variants a weapon's finish mods offer for this part; their names are not recovered, so each is labelled by its colours)").weak());
            let squares = |ui: &mut egui::Ui, o: &serde_json::Value| {
                for c in o["colours"].as_array().into_iter().flatten().filter_map(|c| u32::from_str_radix(c.as_str()?, 16).ok()) {
                    ui.label(egui::RichText::new("\u{25a0}").color(egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)));
                }
            };
            egui::Grid::new("finish_grid").num_columns(2).striped(true).show(ui, |ui| {
                for f in fs {
                    let slot = f["slot"].as_str().unwrap_or("").to_string();
                    let mut cur = f["selected"].as_str().map(str::to_string);
                    ui.label(f["group"].as_str().filter(|g| !g.is_empty()).unwrap_or(&slot));
                    let name_of = |o: &serde_json::Value| format!("{} ({})", o["label"].as_str().filter(|l| !l.is_empty()).unwrap_or("finish"), o["variant"].as_str().unwrap_or(""));
                    let text = match &cur {
                        Some(p) => f["options"].as_array().into_iter().flatten().find(|o| o["preset"] == p.as_str()).map(name_of).unwrap_or_else(|| p.clone()),
                        None => "default".to_string(),
                    };
                    egui::ComboBox::from_id_salt(("finish", slot.as_str()))
                        .selected_text(text)
                        .width(240.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                        if ui.selectable_label(cur.is_none(), "default").clicked() && cur.is_some() {
                            cur = None;
                            finish_changed = true;
                        }
                        for o in f["options"].as_array().into_iter().flatten() {
                            let pr = o["preset"].as_str().unwrap_or("");
                            let on = cur.as_deref() == Some(pr);
                            ui.horizontal(|ui| {
                                squares(ui, o);
                                if ui.selectable_label(on, name_of(o)).on_hover_text(format!("preset {pr}")).clicked() && !on {
                                    cur = Some(pr.to_string());
                                    finish_changed = true;
                                }
                            });
                        }
                    });
                    ui.end_row();
                    if !preset_override_finish {
                        finish.push((slot, cur));
                    }
                }
            });
        }
        // named sets that span several groups (`08 collarharness`: body + harness)
        let mut sets: Vec<&str> = l
            .parts
            .iter()
            .filter(|o| {
                o.label != "default"
                    && o.label.contains(' ')
                    && l.parts.iter().filter(|p| p.label == o.label).count() > 1
            })
            .map(|o| o.label.as_str())
            .collect();
        sets.sort();
        sets.dedup();
        ui.horizontal_wrapped(|ui| {
            for s in &sets {
                if ui
                    .button(format!("set {s}"))
                    .on_hover_text("Switch every group that has this set to it")
                    .clicked()
                {
                    for opts in groups.values() {
                        if let Some(o) = opts.iter().find(|o| o.label == *s) {
                            sel.retain(|x| !opts.iter().any(|p| p.off == *x));
                            sel.push(o.off);
                        }
                    }
                    changed = true;
                }
            }
            // vehicles: a random choice in every group
            if l.info["wheel_mounts"].as_array().is_some_and(|a| !a.is_empty())
                && ui
                    .button("🎲 Randomize")
                    .on_hover_text("A random choice for every group of parts (bonnet, bumpers, exhaust, spoiler, body ...), from the options this vehicle has. A group that starts with a part always gets one; a group that starts empty may stay empty.")
                    .clicked()
            {
                let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64) | 1;
                let mut next = |n: usize| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 11) as usize % n.max(1)
                };
                sel = random_parts(&groups, &mut next);
                changed = true;
            }
            if ui
                .button("Defaults")
                .on_hover_text("Back to the default parts")
                .clicked()
            {
                sel = l
                    .parts
                    .iter()
                    .filter(|o| o.default)
                    .map(|o| o.off)
                    .collect();
                changed = true;
            }
        });
        ui.separator();
        (changed || finish_changed).then(|| {
            // a changed finish replaces the query's `#finish=` list
            let mut base = l.base.clone();
            if finish_changed {
                base = base.split("#finish=").next().unwrap_or(&base).to_string();
                let f: Vec<String> = finish.iter().filter_map(|(s, p)| Some(format!("{s}:{}", p.as_ref()?))).collect();
                if !f.is_empty() {
                    base = format!("{base}#finish={}", f.join(","));
                }
            }
            format!(
                "{}#parts={}",
                base,
                sel.iter()
                    .map(|o| format!("{o:x}"))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
    }

    pub fn open_lod(&mut self, lod: usize, ctx: &egui::Context) {
        let Some(l) = &self.loaded else { return };
        let Some(p) = l.lods.get(lod).cloned() else {
            return;
        };
        let root = l.out_root.clone();
        let lods = l.lods.clone();
        let source = l.source.clone();
        let info = l.info.clone();
        let (parts, selected, base, look, standalone_hair, garment_skins) = (
            l.parts.clone(),
            l.selected.clone(),
            l.base.clone(),
            l.look.clone(),
            l.standalone_hair.clone(),
            l.garment_skins.clone(),
        );
        self.loading = true;
        let slot = self.pending.clone();
        let (gen, latest) = self.next_load();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = glb::load(&p, &root)
                .map(|model| Loaded {
                    model,
                    lods,
                    lod,
                    out_root: root,
                    source,
                    info,
                    parts,
                    selected,
                    base,
                    fur: None,
                    fur_skin: Default::default(),
                    garment_skins,
                    look,
                    standalone_hair,
                    hair_bounds: None,
                })
                .map_err(|e| format!("{e:#}"));
            finish_load(&slot, &latest, gen, r);
            ctx.request_repaint();
        });
    }

    /// Start a new load request: its number and the shared newest number.
    fn next_load(&self) -> (u64, Arc<std::sync::atomic::AtomicU64>) {
        let gen = self.load_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        (gen, self.load_gen.clone())
    }

    fn poll(&mut self, rs: &egui_wgpu::RenderState) {
        let Some((gen, r)) = self.pending.lock().unwrap().take() else {
            return;
        };
        if gen != self.load_gen.load(std::sync::atomic::Ordering::SeqCst) {
            // answer to an older request; the newest one is still loading
            return;
        }
        self.loading = false;
        match r {
            Ok(l) => {
                // the shape the outfit opened in (its preset): no reload for it
                if let Some(li) = &l.look {
                    self.body_shape_shown = li.body_used.unwrap_or(NEUTRAL_BODY);
                }
                let keep_cam = std::mem::take(&mut self.keep_cam_once)
                    || self
                        .loaded
                        .as_ref()
                        .map(|o| o.source == l.source)
                        .unwrap_or(false);
                let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
                let mut g = ren.upload(rs, &l.model, &[]);
                ren.ensure_edges(rs, &mut g, &l.model);
                if !keep_cam {
                    self.cam.frame_bbox(g.bbox[0], g.bbox[1]);
                    // framed on the stored pose: the walked distance is added again
                    self.ped_clip.travel = Vec3::ZERO;
                    if let Some(z) = self.zoom_after_load {
                        self.cam.dist *= z;
                    }
                    // research: SIXNG_CAM_UP=<metres> raises the point the camera looks at (close-ups of a head)
                    if let Some(u) = std::env::var("SIXNG_CAM_UP").ok().and_then(|v| v.parse::<f32>().ok()) {
                        self.cam.target.y += u;
                    }
                    self.material_sel = None;
                }
                self.status = format!(
                    "{} — LOD{} · {} meshes · {} materials · {} tris · {} verts · {} joints · {} textures",
                    l.source,
                    shown_lod(&l.lods, l.lod, &l.info),
                    l.model.meshes.len(),
                    l.model.materials.len(),
                    l.model.triangles,
                    l.model.vertices,
                    l.model.joints.len(),
                    l.model.images.len()
                );
                let missing = l
                    .model
                    .materials
                    .iter()
                    .filter(|m| m.gap == "no colour texture")
                    .count();
                if missing > 0 {
                    self.status += &format!(
                        " · {missing} of {} materials have no colour texture (not decodable or not in the game files; shown plain white, not guessed)",
                        l.model.materials.len()
                    );
                }
                self.gpu = Some(g);
                self.plate_applied = None;
                self.window_tint_applied = None;
                self.hair.on_loaded(&l.fur, &l.fur_skin, &l.source);
                self.hair.garment_skins = l.garment_skins.clone();
                self.hair.garment_shape_key = if l.garment_skins.is_empty() {
                    0
                } else {
                    let shape = l
                        .look
                        .as_ref()
                        .and_then(|lk| lk.body_used)
                        .unwrap_or_else(|| *BODY_SHAPE.lock().unwrap());
                    let var_lbl = l.info["standalone_variant"].as_str();
                    garment_surface_key(&shape, var_lbl, &l.garment_skins)
                };
                let has_garment_fur = l.has_garment_fur();
                self.hair.rig = ((l.look.is_none() && l.fur.is_some()) || has_garment_fur)
                    .then(|| FurRig::of_with_garments(&l.model, &l.garment_skins))
                    .flatten()
                    .map(Arc::new);
                self.hair.bounds = l.hair_bounds.clone();
                self.hair.head_joint = l.model.joints.iter().position(|j| j.name == "SKEL_Head").and_then(|i| u16::try_from(i).ok()).unwrap_or(0);
                if l.look.is_none() && (l.fur.is_some() || has_garment_fur) {
                    self.hair.collide = l.hair_bounds.as_ref().map(|b| Arc::new(b.evaluate(&[])));
                }
                if std::env::var_os("SIXNG_DEBUG_RIG").is_some() {
                    eprintln!("[rig] loaded: {} meshes, {} skinned, {} joints, fur rig {}, max joint index {:?}", l.model.meshes.len(), l.model.meshes.iter().filter(|m| m.skinned).count(), l.model.joints.len(), self.hair.rig.is_some(), l.model.meshes.iter().flat_map(|m| m.verts.iter().flat_map(|v| v.joints)).max());
                }
                let active_picks = l.hair_picks();
                if l.look.is_some() || !active_picks.is_empty() {
                    if let Some(look) = &l.look {
                        self.hair.hat = look.hat.clone();
                        self.hair.collide = look.collide.clone();
                        self.hair.under_hat = look.hair.iter().filter(|h| h.slot == "hair").flat_map(|h| h.grooms.iter().copied()).collect();
                    } else {
                        self.hair.hat = None;
                        self.hair.under_hat.clear();
                    }
                    // a character or standalone fur garment: its confident hair/fur, grown to full density
                    let key = match &l.look {
                        Some(look) => hair_look_key(look),
                        None => hair_picks_key(&format!("standalone:{}", split_variant(&l.base).0), active_picks),
                    };
                    if self.hair.look_key != key {
                        self.hair.look_key = key;
                        let want = self.auto.hair_style.clone();
                        self.hair.selected = active_picks.iter().filter(|h| h.shown || want.as_ref().is_some_and(|w| h.placeholder.contains(w.as_str()))).flat_map(|h| h.grooms.iter().copied()).collect();
                        if let Some(c) = self.auto.hair_colour {
                            self.hair.colour = c;
                            self.hair.stored_colours = false;
                        } else if let Some(c) = active_picks.iter().find(|h| h.slot == "hair").or(active_picks.first()).and_then(|h| h.colour) {
                            self.hair.colour = c.map(|x| x as f32 / 255.0);
                        }
                        self.hair.tones = active_picks.iter().filter_map(|h| Some((h, h.tone.as_ref()?))).flat_map(|(h, t)| h.grooms.iter().map(move |g| (*g, t.clone()))).collect();
                        // one piece per slot: hair has its own colour, the rest start linked to it
                        self.hair.pieces.clear();
                        self.hair.slot_of.clear();
                        self.hair.paint = 0;
                        for h in active_picks {
                            let slot = piece_slot(&h.slot).to_string();
                            if !self.hair.pieces.iter().any(|p| p.slot == slot) {
                                let colour = active_picks.iter().filter(|x| piece_slot(&x.slot) == slot).find_map(|x| x.colour).map_or(self.hair.colour, |c| c.map(|x| x as f32 / 255.0));
                                self.hair.pieces.push(HairPiece { slot: slot.clone(), link: None, colour, stored: self.auto.hair_colour.is_none() });
                            }
                            for g in &h.grooms {
                                self.hair.slot_of.insert(*g, slot.clone());
                            }
                        }
                        self.hair.pieces.sort_by_key(|p| p.slot != "hair");
                        let garment_slots: std::collections::HashSet<&str> = active_picks.iter().filter(|h| h.garment_fur).map(|h| piece_slot(&h.slot)).collect();
                        if let Some(first) = self.hair.pieces.iter().find(|p| !garment_slots.contains(p.slot.as_str())).map(|p| p.slot.clone()) {
                            for p in self.hair.pieces.iter_mut() {
                                if p.slot != first && !garment_slots.contains(p.slot.as_str()) {
                                    p.link = Some(first.clone());
                                }
                            }
                        }
                        if let Some(c) = self.auto.hair_colour {
                            for p in &mut self.hair.pieces {
                                p.colour = c;
                            }
                        }
                        for (slot, c) in &self.auto.hair_pieces {
                            if let Some(p) = self.hair.pieces.iter_mut().find(|p| p.slot == *slot) {
                                p.link = None;
                                p.colour = *c;
                                p.stored = false;
                            }
                        }
                        if !active_picks.is_empty() {
                            self.hair.full_coat = true;
                            self.hair.skin_colour = false;
                            // hair strands are thinner than a pixel at
                            // viewing distance: wider ribbons read as hair
                            self.hair.density = 1.0;
                            if self.hair.width_mm == 1.0 {
                                self.hair.width_mm = self.auto.hair_width.unwrap_or(6.0);
                            }
                            if self.hair.colour == Hair::default().colour {
                                self.hair.colour = [0.09, 0.06, 0.045];
                            }
                        }
                    }
                } else if !self.hair.look_key.is_empty() {
                    self.hair.look_key.clear();
                    self.hair.pieces.clear();
                    self.hair.slot_of.clear();
                    self.hair.hat = None;
                    self.hair.collide = None;
                    if self.hair.fur.is_none() {
                        self.hair.selected.clear();
                    }
                }
                // the morph targets of the new meshes, all at 0 (as uploaded)
                self.hair.facial_binds.clear();
                self.hair.facial_expr_dirty = false;
                self.expr.clear();
                for me in &l.model.meshes {
                    for (n, _) in &me.morphs {
                        if !self.expr.iter().any(|e| &e.0 == n) {
                            self.expr.push((n.clone(), 0.0));
                        }
                    }
                }
                self.expr_shown = vec![0.0; self.expr.len()];
                for (n, w) in &self.expr_auto {
                    if let Some(e) = self.expr.iter_mut().find(|e| sixng_core::facegraph::morph_name_matches(n, &e.0)) {
                        e.1 = *w;
                    }
                }
                self.loaded = Some(l);
                *self.model_json_cache.borrow_mut() = None;
                self.frames_since_load = 0;
                // the new meshes carry the colours of their files
                self.part_look_done = None;
                self.part_ramp_done = None;
                self.apply_paint(rs);
            }
            Err(e) => {
                // do not keep showing the previous model under the new name
                self.gpu = None;
                self.loaded = None;
                *self.model_json_cache.borrow_mut() = None;
                self.status = format!("error: {e}");
            }
        }
    }

    fn apply_paint(&mut self, _rs: &egui_wgpu::RenderState) {}

    /// Decoded vehicle data for the loaded car: spawn configurations (body
    /// colour + rim + tyre), paint palettes, wheelScale. The first
    /// configuration is applied when a car opens.
    fn vehicle_ui(&mut self, ui: &mut egui::Ui) {
        let Some(l) = &self.loaded else { return };
        // a vehicle has wheels, or part colours (boats, aircraft without
        // wheel bones): those get their configurations and paint too
        let wheeled = l.info["wheel_mounts"].as_array().is_some_and(|a| !a.is_empty());
        if !wheeled && !l.info["part_colours"].is_object() {
            return;
        }
        // the body paint's own finish, from the surfaces of its painted parts
        let stored = &l.info["part_colours"]["paint_finish"];
        let stored = stored["metalness"].as_f64().zip(stored["roughness"].as_f64()).map(|(m, r)| [m as f32, r as f32]);
        if let Some(f) = stored {
            self.look.stored_finish = f;
        }
        if self.finish_auto {
            self.look.finish = if stored.is_some() { 4 } else { 0 };
        }
        let key = crate::vehicle_db::model_key(&l.source);
        let Some(db) = self.vehicles.get(&self.game, &self.work, ui.ctx()) else {
            if let Some(s) = self.vehicles.status() {
                ui.label(egui::RichText::new(s).weak());
                ui.separator();
            }
            return;
        };
        let Some(v) = crate::vehicle_db::find(&db, &key) else {
            if !wheeled {
                return;
            }
            // No wheelScale to go by: plain car wheels, sized so the tyre
            // reaches 5 cm below the lowest point of the body (an estimate).
            if self.veh_applied != key {
                let floor = l.model.bbox[0][1];
                let axle = self.mounts().iter().map(|m| m.1.y).fold(f32::MAX, f32::min);
                self.veh_applied = key.clone();
                self.veh_cfg = None;
            self.veh_last_cfg = 0;
                self.veh_no_wheels = false;
                if self.wheel_auto && axle < f32::MAX {
                    // tyre_car_001 has radius 0.79 at unit scale
                    let sc = ((axle - floor + 0.05) / 0.79).clamp(0.1, 1.2);
                    let (rim, tyre) = self.plain_wheels();
                    self.wheel_rim = rim.into();
                    self.wheel_tyre = tyre.into();
                    self.veh_brake = Default::default();
                    self.veh_rim_light = Default::default();
                    self.wheel_scale = sc;
                    self.wheel_scale_rear = sc;
                }
            }
            ui.label(egui::RichText::new(format!("no vehicle data for '{key}': wheel size estimated from the model")).weak());
            ui.separator();
            return;
        };
        if self.veh_applied != key {
            self.veh_applied = key.clone();
            // helicopters: no configuration names a rim and wheelScale is a
            // token value (0.05 to 0.08); their wheel bones mark the skids
            // (an electric scooter has the same token wheelScale and no rim,
            // but its wheels have collision discs)
            // boats: an airboat has wheel bones and an ordinary wheelScale,
            // but it is a boat
            self.veh_no_wheels = crate::vehicle_db::is_boat(v.vtype)
                || (!v.configs.is_empty() && v.configs.iter().all(|c| c.rim.is_none()) && v.wheel_scale.is_some_and(|w| w < 0.1) && self.discs().iter().all(|d| d.is_none()));
            self.veh_cfg = None;
            self.veh_last_cfg = 0;
            self.pending_preset_stickers = None;
            self.preset_stickers_applied.clear();
            if !v.configs.is_empty() {
                self.apply_config(v, self.cfg_request.filter(|i| *i < v.configs.len()).unwrap_or(0));
            } else {
                // no configuration names a rim or tyre: plain ones of a kind
                // that suits the stored tyre size, not those of the vehicle
                // opened before
                let (rim, tyre) = self.plain_wheels();
                self.wheel_rim = rim.into();
                self.wheel_tyre = tyre.into();
                self.veh_brake = Default::default();
                self.veh_rim_light = Default::default();
                self.apply_scale(v);
            }
        }
        match &v.display {
            // the game's own name, with the model name kept beside it
            Some(d) => {
                ui.heading(format!("Vehicle: {d}"));
                ui.label(format!("model {key}")).on_hover_text("The game's text for this model's name and make (vehicles.json display_name and make). The model name and id stay as they are in the files.");
            }
            None => {
                ui.heading(format!("Vehicle: {key}"));
            }
        }
        let ws = |x: Option<f32>| x.map(|x| format!("{x:.4}")).unwrap_or_else(|| "?".into());
        ui.label(format!(
            "wheelScale {} / rear {}",
            ws(v.wheel_scale),
            ws(v.wheel_scale_rear)
        ));
        if !v.configs.is_empty() {
            let label = |i: usize| v.configs[i].label(i);
            let mut pick = None;
            egui::ComboBox::from_label(format!("config ({})", v.configs.len()))
                .selected_text(self.veh_cfg.map(label).unwrap_or_else(|| "custom".into()))
                .width(220.0)
                .truncate()
                .show_ui(ui, |ui| {
                    for i in 0..v.configs.len() {
                        ui.horizontal(|ui| {
                            if let Some(c) = v.configs[i].colour {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(12.0, 12.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(r, 2.0, srgb32(c));
                            }
                            if ui
                                .selectable_label(self.veh_cfg == Some(i), label(i))
                                .on_hover_text(v.configs[i].hover_text(i))
                                .clicked()
                            {
                                pick = Some(i);
                            }
                        });
                    }
                });
            // Surface localized Standout / named custom presets directly as one-click chips.
            let named_presets: Vec<(usize, &str)> = v
                .configs
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.display_name.as_deref().map(|dn| (i, dn)))
                .collect();
            if !named_presets.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Presets:").weak().small());
                    for (i, dn) in named_presets {
                        if ui
                            .selectable_label(self.veh_cfg == Some(i), format!("★ {dn}"))
                            .on_hover_text(v.configs[i].hover_text(i))
                            .clicked()
                        {
                            pick = Some(i);
                        }
                    }
                });
            }
            if let Some(i) = pick {
                self.apply_config(v, i);
            }
        }
        for (pi, p) in v.palettes.iter().enumerate().take(4) {
            ui.label(format!("palette {} · {} colours", pi + 1, p.len())).on_hover_text("Weighted paint colours (the stored list repeats colours; hover a swatch for its share). Click one to use it as the primary colour.");
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(300.0);
                ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                for (c, w) in p {
                    let (r, resp) =
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                    ui.painter().rect_filled(r, 2.0, srgb32(*c));
                    ui.painter().rect_stroke(
                        r,
                        2.0,
                        egui::Stroke::new(1.0_f32, egui::Color32::from_gray(90)),
                        egui::StrokeKind::Inside,
                    );
                    let col = srgb32(*c);
                    if resp
                        .on_hover_text(format!(
                            "#{:02x}{:02x}{:02x} · {:.1} %",
                            col.r(),
                            col.g(),
                            col.b(),
                            w * 100.0
                        ))
                        .clicked()
                    {
                        self.look.paint = srgb_to_linear(*c);
                        self.veh_cfg = None;
                    }
                }
            });
        }
        if v.palettes.len() > 4 {
            ui.label(
                egui::RichText::new(format!(
                    "{} more palettes in vehicles.json",
                    v.palettes.len() - 4
                ))
                .weak()
                .small(),
            );
        }
        ui.label(egui::RichText::new("Colours read as linear, shown in sRGB (unverified).").weak().small()).on_hover_text("Spawn configurations each set a body colour, rim and tyre; the first is applied when a car opens. Stored colours are all dark, so they are taken as linear values; not checked in game.");
        ui.separator();
    }

    /// A plain rim and tyre for a vehicle whose data names none, by the
    /// largest stored tyre radius: tractor-sized over 0.7 m, truck-sized over
    /// 0.45 m, else a car's.
    fn plain_wheels(&self) -> (&'static str, &'static str) {
        let r = self.discs().iter().flatten().map(|d| d[0]).fold(0.0f32, f32::max);
        if r > 0.7 {
            ("rim_industrial_020_hi", "tyre_tractor_001_hi")
        } else if r > 0.45 {
            ("rim_truck_003_hi", "tyre_truck_001_hi")
        } else {
            ("rim_muscle_001_hi", "tyre_car_001_hi")
        }
    }

    /// The rim radius / tyre radius the wheels are shaped to. A
    /// configuration's wheel fitment record gives it on cars. Two-wheelers
    /// have no such record; there wheelScale is the rim radius (0.217 on a
    /// BMX whose tyre is 0.268, 0.254 / 0.223 on a dirt bike), so the ratio
    /// is wheelScale over the tyre radius of the collision discs. On cars
    /// wheelScale is not the rim radius, so it is only used where no
    /// fitment record exists and the result is a plausible wheel.
    fn rim_ratio_now(&self) -> f32 {
        if self.rim_ratio > 0.0 || !self.rim_auto {
            return self.rim_ratio;
        }
        let Some((front, rear)) = self.veh_wheel_scale else { return 0.0 };
        let mounts = self.mounts();
        let ratios: Vec<f32> = mounts
            .iter()
            .zip(self.discs())
            .filter_map(|((bone, _), d)| {
                let r = d?[0];
                (r > 0.0).then(|| if is_rear(bone) { rear } else { front } / r)
            })
            .collect();
        if ratios.is_empty() {
            return 0.0;
        }
        let mean = ratios.iter().sum::<f32>() / ratios.len() as f32;
        if (0.55..=0.95).contains(&mean) { mean } else { 0.0 }
    }

    fn apply_scale(&mut self, v: &crate::vehicle_db::Vehicle) {
        self.veh_wheel_scale = v.wheel_scale.map(|f| (f, v.wheel_scale_rear.unwrap_or(f)));
        self.steer_mult = v.steer_wheel_mult.filter(|m| *m > 0.0).unwrap_or(1.0);
        if !matches!((&self.veh_lights, &v.lights), (Some(a), Some(b)) if Arc::ptr_eq(a, b)) {
            self.veh_lights = v.lights.clone();
            self.cfg_patterns.clear();
            self.siren_dirty = true;
        }
        let lock = v.steer_lock.filter(|l| *l > 0.01 && *l < 1.6);
        self.steer_lock_known = lock.is_some();
        self.steer_lock = lock.unwrap_or(35f32.to_radians());
        self.steer = self.steer.clamp(-self.steer_lock, self.steer_lock);
        self.suspension_raise = v.suspension_raise.filter(|r| r.is_finite()).unwrap_or(0.0).clamp(-0.15, 0.20);
        self.gear_door_angles = v.landing_gear_doors;
        if let (Some(l), Some(doors)) = (&self.loaded, self.gear_door_angles) {
            apply_gear_door_angles(&mut self.gear, &l.model, doors);
        }
        if self.wheel_auto {
            if let Some(f) = v.wheel_scale {
                self.wheel_scale = f * WHEEL_FACTOR;
                self.wheel_scale_rear = v.wheel_scale_rear.unwrap_or(f) * WHEEL_FACTOR;
            }
        }
    }

    fn apply_config(&mut self, v: &crate::vehicle_db::Vehicle, i: usize) {
        let c = &v.configs[i];
        // What the configuration's parts without a model change on the
        // wheels (spacers, fitment parts): out from the centre line and
        // wider, per axle. Parts with a model are counted where they are
        // fitted (the loader), so a kit taken off takes its change along.
        let with_model: std::collections::HashSet<u32> = v.mods.iter().map(|m| m.name).collect();
        let mut fit = [[0.0f32; 2]; 2];
        for f in c.parts.iter().filter(|p| !with_model.contains(p)).flat_map(|p| v.wheel_fits.get(p).into_iter().flatten()) {
            for axle in 0..2 {
                if crate::vehicle_db::fit_on_axle(f.axles, axle) {
                    fit[0][axle] += f.offset + f.spacing;
                    fit[1][axle] += f.width;
                }
            }
        }
        self.wheel_fit_cfg = fit;
        // A configuration without a colour of its own (stored as pure
        // magenta) takes the most frequent colour of the vehicle's first
        // paint list that has one.
        let listed = || v.palettes.iter().flatten().map(|p| p.0).find(|c| !crate::vehicle_db::is_placeholder(*c));
        if let Some(col) = c.colour.or_else(listed) {
            // the lists hold display (sRGB) values, the paint is linear
            self.look.paint = srgb_to_linear(col);
        }
        if self.rim_auto {
            self.rim_ratio = c.rim_ratio.unwrap_or(0.0);
        }
        self.part_look_want = c.parts_key.clone();
        // the parts with models this configuration names
        if let Some(l) = self.loaded.as_ref().filter(|l| !l.parts.is_empty()) {
            // the index its parts come from (ids are "<archive>@<offset>")
            let archive = l.parts[0].id.split('@').next().unwrap_or("");
            let ix = self.indexes.lock().unwrap().values().find(|x| x.entries.first().is_some_and(|e| e.id.split('@').next() == Some(archive))).cloned();
            if let Some(ix) = ix {
                // the model's own name, LOD suffix and all ("<id> <name> (+3 parts)")
                let model = l.source.split_whitespace().nth(1).unwrap_or("");
                let (_, _, part_names, _, _) = vehicle_part_options(&ix, model, v);
                // one part per group: a part list also holds the choices
                // of its option lists, of which the game takes one
                let mut groups = std::collections::HashSet::new();
                let named = |o: &crate::assemble::PartOpt| part_names.get(&o.off).is_some_and(|n| n.iter().any(|n| c.parts.contains(n)));
                // a body the configuration does not name stays as it was
                let names_body = l.parts.iter().any(|o| o.group.starts_with("body") && named(o));
                let mut want: Vec<u64> = l.parts.iter().filter(|o| (named(o) || (o.default && !names_body && o.group.starts_with("body"))) && groups.insert(o.group.clone())).map(|o| o.off).collect();
                let mut have = l.selected.clone();
                want.sort_unstable();
                have.sort_unstable();
                if want != have {
                    self.parts_request = Some(format!("{}#parts={}", l.base.split("#parts=").next().unwrap_or(&l.base), want.iter().map(|o| format!("{o:x}")).collect::<Vec<_>>().join(",")));
                }
            }
        }
        self.cfg_patterns = c.light_patterns.clone();
        self.siren_dirty = true;
        if let Some(r) = &c.rim {
            self.wheel_rim = format!("{r}_hi");
        }
        // A configuration without a tyre takes the tyre of another
        // configuration of the same vehicle, else a plain one of the rim's kind
        // (not the tyre of whatever vehicle was open before).
        let kind = |r: &str| {
            if r.starts_with("rim_motorbike_bicycle") {
                "tyre_bicycle_hybrid_001"
            } else if r.starts_with("rim_motorbike") {
                "tyre_motorbike_001"
            } else if r.starts_with("rim_industrial") || r.starts_with("rim_truck") {
                "tyre_truck_001"
            } else if r.starts_with("rim_train") || r.starts_with("rim_metrotrain") {
                // a rail wheel: no tyre
                ""
            } else {
                "tyre_car_001"
            }
        };
        let tyre = c
            .tyre
            .clone()
            .or_else(|| v.configs.iter().find_map(|x| x.tyre.clone()))
            .or_else(|| c.rim.as_deref().map(|r| kind(r).to_string()));
        if let Some(t) = &tyre {
            self.wheel_tyre = if t.is_empty() { String::new() } else { format!("{t}_hi") };
        }
        // a configuration with a tyre and no rim (an electric scooter): a
        // rim of the tyre's kind, not the one of the vehicle opened before
        if c.rim.is_none() {
            self.wheel_rim = match tyre.as_deref() {
                Some(t) if t.starts_with("tyre_bicycle") => "rim_motorbike_bicycle_001_hi",
                Some(t) if t.starts_with("tyre_motorbike") => "rim_motorbike_sports_001_hi",
                _ => "rim_muscle_001_hi",
            }
            .into();
        }
        // Brakes per axle: named by model, or the model of a part in a
        // brake slot (drums come that way). Like the tyre, a configuration
        // without any brake part takes those of another configuration.
        let brake_names: HashMap<u32, String> = self
            .indexes
            .lock()
            .unwrap()
            .values()
            .flat_map(|ix| ix.entries.iter())
            .filter_map(|e| e.name.as_deref())
            .filter(|n| ["brakedisc_", "drumbrake_", "caliper_"].iter().any(|w| n.starts_with(w)))
            .map(|n| {
                let s = n.strip_suffix("_hi").unwrap_or(n);
                (sixng_core::meta7a::joaat(s), s.to_string())
            })
            .collect();
        let axles = |c: &crate::vehicle_db::Config| {
            let slot_models: Vec<(u32, String)> = v
                .mods
                .iter()
                .filter(|m| sixng_core::vehexport::BRAKE_SLOTS.contains(&m.slot) && c.parts.contains(&m.name))
                .filter_map(|m| Some((m.slot, m.models.iter().find_map(|h| brake_names.get(h))?.clone())))
                .collect();
            sixng_core::vehexport::brake_axles(c.brake_disc.as_deref(), c.caliper.as_deref(), &slot_models)
        };
        let none = |b: &sixng_core::vehexport::AxleBrakes| b.iter().all(|a| a.0.is_none() && a.1.is_none());
        let mut brakes = axles(c);
        if none(&brakes) {
            brakes = v.configs.iter().map(axles).find(|b| !none(b)).unwrap_or_default();
        }
        self.veh_brake = brakes;
        // the rim light rings: only what this configuration's own parts give
        let ring_models: Vec<(u32, String)> = v
            .mods
            .iter()
            .filter(|m| sixng_core::vehexport::RIM_LIGHT_SLOTS.contains(&m.slot) && c.parts.contains(&m.name))
            .filter_map(|m| Some((m.slot, m.models.iter().find_map(|h| brake_names.get(h))?.clone())))
            .collect();
        self.veh_rim_light = sixng_core::vehexport::rim_light_axles(&ring_models);
        self.veh_cfg = Some(i);
        self.veh_last_cfg = i;
        let title = c
            .display_name
            .clone()
            .or_else(|| c.name.clone())
            .unwrap_or_else(|| format!("config {}", i + 1));
        self.pending_preset_stickers = Some((title, c.wraps.clone(), c.stickers.clone()));
        self.apply_scale(v);
    }

    /// Wheel mounts of the loaded car (bone, glTF-space pivot).
    /// The turn steering gives what is fitted at a wheel bone (shared
    /// wheels, brake discs, calipers): a rotation about the vertical through
    /// the wheel's `wheel_turn_*` ancestor; identity for unsteered wheels.
    fn steer_at(&self, bone: &str) -> Mat4 {
        let Some(l) = self.loaded.as_ref().filter(|_| self.steer != 0.0) else { return Mat4::IDENTITY };
        let js = &l.model.joints;
        let mut k = js.iter().position(|j| j.name.eq_ignore_ascii_case(bone));
        let mut depth = 0;
        while let Some(i) = k.filter(|_| depth < 64) {
            if is_steer_bone(&js[i].name) {
                let pivot = Mat4::from_cols_array(&js[i].ibm).inverse().w_axis.truncate();
                return Mat4::from_translation(pivot) * Mat4::from_rotation_y(self.steer) * Mat4::from_translation(-pivot);
            }
            k = js[i].parent.filter(|p| *p != i);
            depth += 1;
        }
        Mat4::IDENTITY
    }

    /// The move of the landing gear leg a bone hangs on (model space):
    /// what is fitted at the bone (a wheel, a brake) goes up with the leg.
    fn gear_at(&self, bone: &str) -> Mat4 {
        let Some(l) = self.loaded.as_ref().filter(|_| self.gear_up > 0.0 && !self.gear.is_empty()) else { return Mat4::IDENTITY };
        let js = &l.model.joints;
        let turn = |g: &GearPart| {
            let to_model = Mat4::from_cols_array(&js[g.joint].ibm).inverse();
            let (pivot, axis) = g.follow.unwrap_or_else(|| (to_model.w_axis.truncate(), to_model.transform_vector3(g.axis).normalize_or_zero()));
            Mat4::from_translation(pivot) * Mat4::from_quat(Quat::from_axis_angle(axis, g.angle * self.gear_up.clamp(0.0, 1.0))) * Mat4::from_translation(-pivot)
        };
        let start = js.iter().position(|j| j.name.eq_ignore_ascii_case(bone));
        let (mut k, mut depth) = (start, 0);
        while let Some(i) = k.filter(|_| depth < 64) {
            if let Some(g) = self.gear.iter().find(|g| g.joint == i && !g.door) {
                return turn(g);
            }
            k = js[i].parent.filter(|p| *p != i);
            depth += 1;
        }
        // a wheel bone outside the leg's bones: the leg whose mesh it sits in
        if let Some(i) = start {
            let p = Mat4::from_cols_array(&js[i].ibm).inverse().w_axis.truncate();
            let pad = Vec3::splat(0.25);
            if let Some(g) = self.gear.iter().find(|g| !g.door && p.cmpge(g.bbox[0] - pad).all() && p.cmple(g.bbox[1] + pad).all()) {
                return turn(g);
            }
        }
        Mat4::IDENTITY
    }

    fn mounts(&self) -> Vec<(String, Vec3)> {
        let Some(l) = &self.loaded else { return vec![] };
        l.info["wheel_mounts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        // the stored wheel disc's centre where there is one
                        let p: [f32; 3] = serde_json::from_value(m["centre"].clone())
                            .ok()
                            .or_else(|| serde_json::from_value(m["pivot"].clone()).ok())?;
                        let bone = m["bone"].as_str()?;
                        // the configuration's spacers move the wheel out
                        let x = p[0] + self.wheel_fit_cfg[0][is_rear(bone) as usize].copysign(p[0]);
                        Some((bone.to_string(), Vec3::new(x, p[2], -p[1])))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Brake discs and calipers. A configuration names a `brakedisc_*` and a
    /// `caliper_*` model; both are modelled around a disc of radius 0.5 and
    /// are scaled to the wheel's stored brake disc (the smaller collision
    /// disc on its axle line) and put on its centre. The disc turns with the
    /// wheel, the caliper does not.
    fn update_brakes(&mut self, rs: &egui_wgpu::RenderState, ctx: &egui::Context) {
        if let Some(ls) = self.brake_pending.lock().unwrap().take() {
            self.brake_loading = false;
            let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
            self.brakes = ls.iter().map(|(disc, on, l)| (*disc, *on, ren.upload(rs, &l.model, &[]))).collect();
        }
        let spots: Vec<(String, Vec3, f32)> = self
            .loaded
            .as_ref()
            .and_then(|l| l.info["wheel_mounts"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|m| {
                let mut c: [f32; 3] = serde_json::from_value(m["brake_centre"].clone()).ok()?;
                c[0] += self.wheel_fit_cfg[0][m["bone"].as_str().is_some_and(is_rear) as usize].copysign(c[0]);
                Some((m["bone"].as_str()?.to_string(), Vec3::new(c[0], c[2], -c[1]), m["brake_radius"].as_f64()? as f32))
            })
            .collect();
        let axles = if spots.is_empty() { Default::default() } else { self.veh_brake.clone() };
        let rings = if spots.is_empty() { Default::default() } else { self.veh_rim_light.clone() };
        let key = format!("{axles:?}{rings:?}");
        if key != self.brake_key {
            self.brake_key = key;
            self.brakes.clear();
            // each distinct model once, with the axles it is on
            let mut qs: Vec<(bool, [bool; 2], String)> = Vec::new();
            for (axle, a) in axles.iter().enumerate() {
                // (the rim light ring sits on the brake and does not turn)
                for (d, n) in [(true, &a.0), (false, &a.1), (false, &rings[axle])] {
                    let Some(n) = n else { continue };
                    let q = format!("^{n}_hi$");
                    match qs.iter_mut().find(|x| x.0 == d && x.2 == q) {
                        Some(x) => x.1[axle] = true,
                        None => qs.push((d, std::array::from_fn(|i| i == axle), q)),
                    }
                }
            }
            if !qs.is_empty() {
                self.brake_loading = true;
                let ws = Workspace::new(&self.game, &self.work);
                let cache = self.cache_dir();
                let slot = self.brake_pending.clone();
                let idx = self.indexes.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    // a part that does not load is left out
                    let r: Vec<(bool, [bool; 2], Loaded)> = qs.iter().filter_map(|(d, on, q)| load_query(&ws, &cache, q, 0, &idx).ok().map(|l| (*d, *on, l))).collect();
                    *slot.lock().unwrap() = Some(r);
                    ctx.request_repaint();
                });
            }
        }
        let steers: Vec<Mat4> = spots.iter().map(|(bone, _, _)| self.gear_at(bone) * self.steer_at(bone)).collect();
        let wheel_spin = self.wheel_spin;
        let brake_heat = self.brake_heat.clamp(0.0, 1.0);
        let sus_raise = self.suspension_raise;
        let camber = self.wheel_camber;
        if let Some(ren) = &self.renderer {
            for (is_disc, on, g) in self.brakes.iter_mut() {
                let inst: Vec<render3d::Instance> = spots
                    .iter()
                    .zip(&steers)
                    .filter(|((bone, _, _), _)| on[is_rear(bone) as usize])
                    .map(|((bone, p, r), steer)| {
                        let right = bone.strip_prefix("wheel_").map(|s| s.starts_with('r')).unwrap_or(false);
                        let mirror = if right { Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)) } else { Mat4::IDENTITY };
                        let camb = if camber != 0.0 { Mat4::from_quat(Quat::from_rotation_z(if right { -camber } else { camber })) } else { Mat4::IDENTITY };
                        let spin = if *is_disc { Mat4::from_quat(Quat::from_rotation_x(wheel_spin)) } else { Mat4::IDENTITY };
                        let pos = Vec3::new(p.x, p.y - sus_raise, p.z);
                        let mut inst = render3d::Instance::new(*steer * Mat4::from_translation(pos) * camb * spin * mirror * Mat4::from_scale(Vec3::splat(r / 0.5)), false);
                        if *is_disc {
                            // negative extra.z = brake heat (see the shader)
                            inst.extra[2] = -brake_heat;
                        }
                        inst
                    })
                    .collect();
                ren.set_instances(rs, g, &inst);
            }
        }
    }

    /// Stored wheel size per mount (tyre radius, half width in metres), from
    /// the fragment's collision discs.
    fn discs(&self) -> Vec<Option<[f32; 2]>> {
        let Some(l) = &self.loaded else { return vec![] };
        l.info["wheel_mounts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|m| m["bone"].is_string() && (m["pivot"].is_array() || m["centre"].is_array()))
                    .map(|m| Some([m["radius"].as_f64()? as f32, m["half_width"].as_f64()? as f32 + self.wheel_fit_cfg[1][m["bone"].as_str().is_some_and(is_rear) as usize] / 2.0]))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Recolour the vehicle's parts for the chosen configuration. An export
    /// lists the part colours of each distinct configuration result
    /// (model.json `part_colours.looks`); the vertices' part ids are in their
    /// raw vertex colour alpha.
    fn sync_part_look(&mut self, rs: &egui_wgpu::RenderState) {
        let Some(l) = self.loaded.as_mut() else {
            self.part_look_table = None;
            (self.look.coat, self.look.coat_base) = ([0.0; 4], None);
            return;
        };
        let pc = &l.info["part_colours"];
        let default = pc["default"].as_u64();
        let Some(idx) = self.part_look_want.as_ref().and_then(|k| pc["configs"][k.as_str()].as_u64()).or(default) else {
            self.part_look_table = None;
            (self.look.coat, self.look.coat_base) = ([0.0; 4], None);
            return;
        };
        let idx = idx as usize;
        // each part id's wear amount under this configuration
        let wear_key = self.part_look_want.clone().unwrap_or_default();
        let part_wears = part_wear(&pc["wear_records"], idx as usize, self.part_look_want.as_deref());
        self.look.wear_levels = part_wears.is_some();
        let primer_surface = primer_surface(&pc["wear_records"]["global"]);
        // the coat of this look's body paint (clear coat, flakes)
        let coat = &pc["coat"];
        let record = coat["paint_by_look"][idx].as_u64().map(|k| &coat["records"][k as usize]).filter(|r| r.is_object());
        (self.look.coat, self.look.coat_base) = record.map_or(([0.0; 4], None), paint_coat);
        // What the fitted parts change in the look (a body kit's part
        // rebinds the ids of its panels, mostly to the body paint): part id
        // and its new entry.
        let mut patched: Vec<(usize, [u8; 4])> = Vec::new();
        // and the surface (low and high metalness and roughness) of those ids
        let mut patched_surf: Vec<(usize, [u8; 4])> = Vec::new();
        for part in l.info["fitted_parts"].as_array().into_iter().flatten().filter_map(|p| p.as_str()) {
            let d = &pc["part_patches"][part];
            let rgba = d["rgba"].as_str().unwrap_or("");
            let surf = d["surfaces"].as_str().unwrap_or("");
            for (k, id) in d["ids"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).enumerate() {
                if let Some(h) = rgba.get(k * 8..k * 8 + 8) {
                    patched.push((id as usize & 255, std::array::from_fn(|c| u8::from_str_radix(&h[c * 2..c * 2 + 2], 16).unwrap_or(255))));
                }
                if let Some(s) = surf.get(k * 8..k * 8 + 8).and_then(hex4) {
                    patched_surf.push((id as usize & 255, s));
                }
            }
        }
        let patched = &patched;
        let decode = |hex: &str| -> Arc<Vec<[u8; 4]>> {
            let mut t: Vec<[u8; 4]> = (0..256).map(|i| std::array::from_fn(|k| u8::from_str_radix(&hex[i * 8 + k * 2..i * 8 + k * 2 + 2], 16).unwrap_or(255))).collect();
            for (id, e) in patched {
                t[*id] = *e;
            }
            Arc::new(t)
        };
        // a freshly loaded model shows the default look, but a fitted
        // library part (a truck bed or box) comes with the colours of
        // another vehicle and is coloured again
        let shown = match &self.part_look_done {
            Some((p, i)) if *p == l.model.path => Some(*i),
            _ if l.selected.is_empty() => default.map(|d| d as usize),
            _ => None,
        };
        let Some(hex) = pc["looks"][idx].as_str().filter(|h| h.len() == 2048) else {
            self.part_look_table = None;
            return;
        };
        // The palette rows of this look as an image for the part materials:
        // row = part id, 128 columns (a part with a colour of its own gets
        // that colour in every column).
        let ramp_key = (l.model.path.clone(), idx, wear_key, self.look.primer_set);
        let mut ramp_new = false;
        if self.part_ramp_done.as_ref() != Some(&ramp_key) {
            let file = l.model.path.parent().map(|d| d.join(pc["palette"].as_str().unwrap_or("vehicle_palette.png")));
            if let Some(f) = file.filter(|_| pc["rows"][idx].as_str().is_some_and(|r| r.len() == 1024)) {
                if self.part_palette.as_ref().is_none_or(|(p, _)| *p != f) {
                    self.part_palette = image::open(&f).ok().map(|i| i.to_rgba8()).filter(|i| i.width() == 128).map(|i| (f.clone(), Arc::new(i.into_raw())));
                }
                if let (Some((_, pal)), Some(rows)) = (&self.part_palette, pc["rows"][idx].as_str()) {
                    let look = decode(hex);
                    let srgb = |v: u8| {
                        let c = v as f32 / 255.0;
                        ((if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }) * 255.0 + 0.5) as u8
                    };
                    // rows 256..: the surface's second layer (colour, alpha =
                    // roughness); its metalness is the alpha of rows 0..256
                    let wear = pc["wear"][idx].as_str().filter(|w| w.len() == 2048);
                    // each part id's second-layer colour (sRGB), which the
                    // game's shader uses as the first wear layer's tint
                    let wear_tint = pc["wear_tint"][idx].as_str().filter(|w| w.len() == 256 * 6);
                    // each part id's colour step amounts (sun bleach screen,
                    // albedo multiply, albedo screen of both layers)
                    let tone = pc["surface_tone"][idx].as_str().filter(|w| w.len() == 256 * 12);
                    // rows 512..: the low and high of the first layer's
                    // metalness and roughness, which the shader blends by the
                    // material map at each pixel
                    let surfaces = pc["surfaces"][idx].as_str().filter(|s| s.len() == 2048);
                    // rows 1025..1281: each part id's primer palette row
                    let primer_rows = pc["primer"][idx].as_str().filter(|s| s.len() == 256 * 12);
                    let primer_sets = primer_set_masks(&pc["wear_records"], self.part_look_want.as_deref());
                    let mut px = vec![255u8; 128 * PART_RAMP_ROWS * 4];
                    // rows 768..: each part id's coat record, and in row
                    // 1024 the body paint's
                    let coat = &pc["coat"];
                    let coats = coat["by_look"][idx].as_str().filter(|s| s.len() == 512);
                    let record = |k: usize| Some(&coat["records"][k]).filter(|r| r.is_object());
                    let paint = coat["paint_by_look"][idx].as_u64().and_then(|k| record(k as usize));
                    px[1024 * 512..1025 * 512].copy_from_slice(&coat_row(paint));
                    for id in 0..256 {
                        let own = coats.and_then(|s| usize::from_str_radix(&s[id * 2..id * 2 + 2], 16).ok()).and_then(record);
                        px[(768 + id) * 512..(769 + id) * 512].copy_from_slice(&coat_row(own));
                        // column 11 of the coat row: the part id's wear amount
                        let pw = part_wears.as_ref().map_or(PartWear::default(), |w| w[id]);
                        px[(768 + id) * 512 + 11 * 4 + 3] = pw.amount;
                        // columns 16 to 24 (read by textureLoad, not
                        // repeated): per wear mask channel the scale, the
                        // window start and the window width
                        for (c, v) in pw.scale.iter().chain(&pw.start).chain(&pw.width).enumerate() {
                            px[(768 + id) * 512 + (16 + c) * 4 + 3] = *v;
                        }
                        // columns 25 to 33: the primer's scale per channel,
                        // cross byte, window start and width, mask switch,
                        // and the library's primer metalness low and high
                        // (roughness low and high in columns 48, 49)
                        let primer = [pw.primer[0], pw.primer[1], pw.primer[2], pw.primer_cross, pw.primer_start, pw.primer_width, if pw.primer_on_wear_mask { 255 } else { 0 }, primer_surface[0], primer_surface[1]];
                        px[(768 + id) * 512 + 48 * 4 + 3] = primer_surface[2];
                        px[(768 + id) * 512 + 49 * 4 + 3] = primer_surface[3];
                        for (c, v) in primer.iter().enumerate() {
                            px[(768 + id) * 512 + (25 + c) * 4 + 3] = *v;
                        }
                        // columns 34 to 45: the bias and gamma of the first
                        // layer, then of the primer, per channel
                        for (c, v) in pw.bias.iter().chain(&pw.gamma).chain(&pw.primer_bias).chain(&pw.primer_gamma).enumerate() {
                            px[(768 + id) * 512 + (34 + c) * 4 + 3] = *v;
                        }
                        // columns 46 and 47: the primer's palette column
                        // window (primerGradientStart, width)
                        px[(768 + id) * 512 + 46 * 4 + 3] = pw.primer_gradient_start;
                        px[(768 + id) * 512 + 47 * 4 + 3] = pw.primer_gradient_width;
                        // columns 50 to 64: W2's window starts, widths and
                        // divisors per channel R, G, B, D4, then the 4th
                        // channel's scale and its window in the first layer;
                        // 65 to 67: the first layer's tint (linear, from
                        // the second layer's colour record), 68: 255 when
                        // the part has that tint and a palette row (else
                        // W2 is 0)
                        let tint = wear_tint.and_then(|t| hex3(&t[id * 6..id * 6 + 6]));
                        let lin = |v: u8| {
                            let c = v as f32 / 255.0;
                            ((if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) * 255.0 + 0.5) as u8
                        };
                        let has_row = wear.and_then(|w| usize::from_str_radix(&w[id * 8..id * 8 + 4], 16).ok()).is_some_and(|r| r != 0xffff);
                        let t = tint.unwrap_or([0; 3]);
                        // 69 to 72: the edge record's intensity, start and
                        // end, and the clear-coat loss byte
                        let extra = pw.w2_start.iter().chain(&pw.w2_width).chain(&pw.w2_div).copied().chain([pw.d4_scale, pw.d4_start, pw.d4_width, lin(t[0]), lin(t[1]), lin(t[2]), if tint.is_some() && has_row { 255 } else { 0 }, pw.edge_intensity, pw.edge_start, pw.edge_end, pw.coat_loss]);
                        for (c, v) in extra.enumerate() {
                            px[(768 + id) * 512 + (50 + c) * 4 + 3] = v;
                        }
                        // columns 73 to 88: the dust and scratch mask's
                        // bytes (PartWear::dust)
                        for (c, v) in pw.dust.iter().enumerate() {
                            px[(768 + id) * 512 + (73 + c) * 4 + 3] = *v;
                        }
                        // columns 89 to 94: the colour step amounts of the
                        // surface's first layer, then of its second (sun
                        // bleach screen, albedo multiply, albedo screen);
                        // 95: 255 when the part's own colour is a palette row
                        let t6 = tone.and_then(|t| (0..6).map(|k| u8::from_str_radix(&t[id * 12 + k * 2..id * 12 + k * 2 + 2], 16).ok()).collect::<Option<Vec<u8>>>()).unwrap_or(vec![0; 6]);
                        let pal_row = rows.get(id * 4..id * 4 + 4).is_some_and(|r| r != "ffff");
                        for (c, v) in t6.iter().copied().chain([if pal_row { 255 } else { 0 }]).enumerate() {
                            px[(768 + id) * 512 + (89 + c) * 4 + 3] = v;
                        }
                        let set = primer_set(primer_sets.as_ref().map_or(1, |m| m[id]), self.look.primer_set);
                        let prow = primer_rows.and_then(|s| usize::from_str_radix(&s[id * 12 + set * 4..id * 12 + set * 4 + 4], 16).ok()).filter(|r| *r != 0xffff);
                        let out3 = &mut px[(1025 + id) * 512..(1026 + id) * 512];
                        match prow.and_then(|r| pal.get(r * 512..r * 512 + 512)) {
                            Some(src) => out3.copy_from_slice(src),
                            None => out3.chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&[PRIMER_GREY, PRIMER_GREY, PRIMER_GREY, 255])),
                        }
                        let stored = surfaces.and_then(|s| hex4(&s[id * 8..id * 8 + 8]));
                        let s = patched_surf.iter().rev().find(|p| p.0 == id).map(|p| p.1).or(stored).unwrap_or_else(|| surface_of_code(look[id][3]));
                        px[(512 + id) * 512..(513 + id) * 512].copy_from_slice(&part_surface_row(s));
                        let w = wear.map(|w| &w[id * 8..id * 8 + 8]);
                        let byte = |k: usize| w.and_then(|w| u8::from_str_radix(&w[k..k + 2], 16).ok());
                        let wrow = w.and_then(|w| usize::from_str_radix(&w[..4], 16).ok()).filter(|r| *r != 0xffff);
                        let (first, second) = px.split_at_mut(256 * 512);
                        let out2 = &mut second[id * 512..id * 512 + 512];
                        if let Some(src) = wrow.and_then(|r| pal.get(r * 512..r * 512 + 512)) {
                            out2.copy_from_slice(src);
                        } else {
                            out2.chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&[srgb(look[id][0]), srgb(look[id][1]), srgb(look[id][2]), 255]));
                        }
                        out2.chunks_exact_mut(4).for_each(|c| c[3] = byte(4).unwrap_or(128));
                        let metal1 = byte(6).unwrap_or(0);
                        let px = first;
                        // a part id a fitted part recolours has that colour, not its old row
                        let row = if patched.iter().any(|p| p.0 == id) { 0xffff } else { usize::from_str_radix(&rows[id * 4..id * 4 + 4], 16).unwrap_or(0xffff) };
                        let out = &mut px[id * 512..id * 512 + 512];
                        match pal.get(row * 512..row * 512 + 512).filter(|_| row != 0xffff) {
                            Some(src) => out.copy_from_slice(src),
                            None => out.chunks_exact_mut(4).for_each(|c| c.copy_from_slice(&[srgb(look[id][0]), srgb(look[id][1]), srgb(look[id][2]), 255])),
                        }
                        out.chunks_exact_mut(4).for_each(|c| c[3] = metal1);
                    }
                    let im = glb::Image { key: "part ramp".into(), mips: vec![(128, PART_RAMP_ROWS as u32, px)], srgb: true, bc: None };
                    let at = match l.model.images.iter().position(|i| i.key == "part ramp") {
                        Some(i) => {
                            l.model.images[i] = im;
                            i
                        }
                        None => {
                            l.model.images.push(im);
                            l.model.images.len() - 1
                        }
                    };
                    // every part material: one without a palette column map
                    // still reads its parts' surfaces from the image
                    for m in l.model.materials.iter_mut().filter(|m| m.parts) {
                        m.ramp = Some(at);
                    }
                    ramp_new = true;
                }
            }
            self.part_ramp_done = Some(ramp_key);
        }
        if shown == Some(idx) && !ramp_new {
            if self.part_look_done.as_ref() != Some(&(l.model.path.clone(), idx)) || self.part_look_table.is_none() {
                self.part_look_table = Some(decode(hex));
            }
            self.part_look_done = Some((l.model.path.clone(), idx));
            return;
        }
        let look = decode(hex);
        self.part_look_table = Some(look.clone());
        let parts: Vec<bool> = l.model.materials.iter().map(|m| m.parts).collect();
        for m in l.model.meshes.iter_mut().filter(|m| m.material.is_some_and(|k| parts.get(k).copied().unwrap_or(false))) {
            for v in m.verts.iter_mut() {
                v.tint = look[v.col[3] as usize];
            }
        }
        self.part_look_done = Some((l.model.path.clone(), idx));
        let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
        let mut g = ren.upload(rs, &l.model, &[]);
        ren.ensure_edges(rs, &mut g, &l.model);
        self.gpu = Some(g);
        self.plate_applied = None;
        self.window_tint_applied = None;
        self.apply_paint(rs);
    }

    /// Retail GTA VI window tints (`ef71c095`) fallback table used immediately
    /// before the async plate catalog finishes loading.
    const DEFAULT_WINDOW_TINTS: [(&'static str, [u8; 4]); 5] = [
        ("Stock / Clear", [255, 255, 255, 46]),
        ("Light Smoke", [0, 0, 0, 73]),
        ("Dark Smoke", [0, 0, 0, 150]),
        ("Limo", [0, 0, 0, 199]),
        ("Pure Black", [0, 0, 0, 255]),
    ];

    fn window_tint_rgba(&self, idx: usize) -> [u8; 4] {
        if let Some(cat) = &self.plate_catalog {
            if let Some(t) = cat.window_tints.get(idx) {
                return t.rgba;
            }
        }
        Self::DEFAULT_WINDOW_TINTS.get(idx).map(|x| x.1).unwrap_or([255, 255, 255, 46])
    }

    /// Keep retail vehicle Beer-Lambert window tint (`ef71c095`) and composited
    /// license plate textures (`af8b78f0` + `47cb0e95` + `085e175b`) synced on GPU.
    fn sync_plate_and_tint(&mut self, rs: &egui_wgpu::RenderState, ctx: &egui::Context) {
        if let Ok(mut slot) = self.plate_catalog_pending.try_lock() {
            if let Some(cat) = slot.take() {
                self.plate_catalog = Some(Arc::new(cat));
                self.plate_catalog_loading = false;
                self.plate_applied = None;
                self.window_tint_applied = None;
            }
        }
        let Some(l) = &self.loaded else { return };
        let has_tint = l.model.materials.iter().any(|m| glb::is_vehicle_window_shader(&m.shader_hash) && m.alpha_mode == "BLEND");
        let has_plate = l.model.materials.iter().any(|m| glb::is_vehicle_plate_shader(&m.shader_hash));
        if !has_tint && !has_plate {
            return;
        }
        if has_tint && self.window_tint_applied.as_ref() != Some(&(l.model.path.clone(), self.window_tint)) {
            let rgba = self.window_tint_rgba(self.window_tint);
            let u = glb::transmission_uniform(glb::vehicle_glass_transmission(true, Some(rgba)));
            let mats: Vec<usize> = l
                .model
                .materials
                .iter()
                .enumerate()
                .filter(|(_, m)| glb::is_vehicle_window_shader(&m.shader_hash) && m.alpha_mode == "BLEND")
                .map(|(k, _)| k)
                .collect();
            let path = l.model.path.clone();
            if let (Some(ren), Some(g)) = (&self.renderer, self.gpu.as_mut()) {
                for k in mats {
                    ren.set_material_glass(rs, g, k, u);
                }
                self.window_tint_applied = Some((path, self.window_tint));
            }
        }
        if !has_plate || self.game.is_empty() {
            return;
        }
        if self.plate_catalog.is_none() {
            if !self.plate_catalog_loading {
                self.plate_catalog_loading = true;
                let game = self.game.clone();
                let work = self.work.clone();
                let pending = self.plate_catalog_pending.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let ws = sixng_core::export::Workspace::new(&game, &work);
                    let cat = sixng_core::vehplates::load_catalog_cached(&ws).unwrap_or_default();
                    if let Ok(mut s) = pending.lock() {
                        *s = Some(cat);
                    }
                    ctx.request_repaint();
                });
            }
            return;
        }
        let Some(l) = &self.loaded else { return };
        let key = (l.model.path.clone(), self.plate_idx, self.plate_text.clone());
        if self.plate_applied.as_ref() == Some(&key) {
            return;
        }
        let plate_mats: Vec<usize> = l
            .model
            .materials
            .iter()
            .enumerate()
            .filter(|(_, m)| glb::is_vehicle_plate_shader(&m.shader_hash))
            .map(|(k, _)| k)
            .collect();
        if plate_mats.is_empty() {
            self.plate_applied = Some(key);
            return;
        }
        let seed = sixng_core::meta7a::joaat(&crate::vehicle_db::model_key(&l.source))
            ^ (self.veh_cfg.unwrap_or(0) as u32).wrapping_mul(0x9e37_79b9);
        let text_override = (!self.plate_text.trim().is_empty()).then_some(self.plate_text.as_str());
        let comp = if self.plate_idx == 0 {
            // Blank placeholder plate (clean light-grey metal + flat normal).
            Some(sixng_core::vehplates::CompositedPlate {
                width: 4,
                height: 4,
                albedo: vec![225, 228, 226, 255].repeat(16),
                normal: vec![128, 128, 255, 255].repeat(16),
                text: String::new(),
            })
        } else {
            self.plate_catalog
                .as_ref()
                .and_then(|c| c.plates.get(self.plate_idx - 1))
                .and_then(|pdef| sixng_core::vehplates::composite_plate(Path::new(&self.game), pdef, text_override, seed).ok())
        };
        if let (Some(cp), Some(ren), Some(g)) = (comp, &self.renderer, self.gpu.as_mut()) {
            for k in plate_mats {
                ren.set_material_plate_textures(
                    rs,
                    g,
                    k,
                    (cp.width, cp.height, cp.albedo.clone()),
                    (cp.width, cp.height, cp.normal.clone()),
                );
            }
        }
        self.plate_applied = Some(key);
    }

    /// A vehicle is loaded: it has wheels, or part colours (boats, aircraft).
    fn is_vehicle(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.info["part_colours"].is_object() || l.info["wheel_mounts"].as_array().is_some_and(|a| !a.is_empty()))
    }

    /// The pointer on the model while the Liveries panel has a tool on.
    /// True when the panel used it (the camera then leaves it alone).
    fn livery_pointer(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: egui::Rect) -> bool {
        if !self.is_vehicle() || self.gpu.is_none() {
            return false;
        }
        let cache = self.cache_dir();
        // (and once the wheels shown are in: a tyre takes stickers too)
        let want_wheels = self.wheels_on && !self.veh_no_wheels && !self.mounts().is_empty();
        let wheels_in = !want_wheels || (!self.wheel_loading && !self.wheel_src.is_empty() && self.wheels.len() == self.wheel_src.len() && self.wheel_key == format!("{}|{}", self.wheel_rim, self.wheel_tyre));
        self.livery.ed.ready = !self.loading && wheels_in && self.idle_for_model() && self.frames_since_load >= 3;
        // clicks land on the vehicle as it is drawn: doors open, a roof down
        let skin = if self.livery.ed.open { self.joint_mats().1 } else { Vec::new() };
        let export = self.vehicle_export_choice();
        let Some(l) = &self.loaded else { return false };
        let env = crate::livery_ui::Env { game: &self.game, work: &self.work, cache: &cache, config: self.veh_cfg, export, skin: &skin, wraps: &[] };
        self.livery.pointer(ui, resp, rect, &self.cam, &l.model, &env)
    }

    /// Keep the loaded vehicle's stickers (custom liveries) on the GPU.
    fn sync_livery(&mut self, rs: &egui_wgpu::RenderState) {
        let cache = self.cache_dir();
        if !self.is_vehicle() {
            return;
        }
        let (Some(l), Some(g)) = (&self.loaded, self.gpu.as_mut()) else { return };
        let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
        let parts: Vec<String> = l.info["assembled_from"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let key = crate::livery::vehicle_key(&crate::vehicle_db::model_key(&l.source));
        // the fitted rim and tyre, drawn apart from the vehicle: a tyre's
        // sidewall takes stickers too (the names in the order they load)
        let names: Vec<String> = self.wheel_key.split('|').filter(|n| !n.is_empty()).map(str::to_string).collect();
        let mut wheels: Vec<(&glb::Model, String, &mut GpuModel)> = if self.wheels.len() == self.wheel_src.len() && names.len() == self.wheel_src.len() && self.wheels_on && !self.veh_no_wheels {
            self.wheel_src.iter().zip(names).zip(self.wheels.iter_mut()).map(|((s, n), g)| (&s.model, n, g)).collect()
        } else {
            Vec::new()
        };
        self.livery.sync(rs, ren, g, &l.model, &key, &parts, &mut wheels, Path::new(&self.game), Path::new(&self.work), &cache);
        if !self.loading && self.parts_request.is_none() && self.livery.ed.auto_brand.is_none() {
            if let Some((title, wraps, preset)) = self.pending_preset_stickers.take() {
                let untouched = self.livery.saved.stickers.is_empty()
                    && (self.livery.livery.stickers.is_empty() || self.livery.livery.stickers == self.preset_stickers_applied);
                if untouched {
                    self.livery.apply_preset_livery(Path::new(&self.game), &cache, &title, &wraps, &preset);
                    self.preset_stickers_applied = self.livery.livery.stickers.clone();
                    self.livery.sync(rs, ren, g, &l.model, &key, &parts, &mut wheels, Path::new(&self.game), Path::new(&self.work), &cache);
                }
            }
        }
    }

    fn update_wheels(&mut self, rs: &egui_wgpu::RenderState, ctx: &egui::Context) {
        // --fit-parts: the given part choice, once the vehicle and its
        // configuration's parts are in
        if self.fit_parts_once.is_some() && !self.loading && self.parts_request.is_none() {
            if let Some(l) = &self.loaded {
                let list = self.fit_parts_once.take().unwrap_or_default();
                self.parts_request = Some(format!("{}#parts={list}", l.base.split("#parts=").next().unwrap_or(&l.base)));
            }
        }
        // --random-parts: one random choice of parts once the vehicle is in
        if self.random_parts_once && !self.loading && self.parts_request.is_none() {
            if let Some(l) = self.loaded.as_ref().filter(|l| !l.parts.is_empty()) {
                let mut groups: std::collections::BTreeMap<&str, Vec<&crate::assemble::PartOpt>> = Default::default();
                for o in &l.parts {
                    groups.entry(o.group.as_str()).or_default().push(o);
                }
                let mut seed = self.random_parts_seed | 1;
                let sel = random_parts(&groups, &mut |n| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 11) as usize % n.max(1)
                });
                self.parts_request = Some(format!("{}#parts={}", l.base.split("#parts=").next().unwrap_or(&l.base), sel.iter().map(|o| format!("{o:x}")).collect::<Vec<_>>().join(",")));
                self.random_parts_once = false;
            } else if self.loaded.is_some() {
                self.random_parts_once = false;
            }
        }
        self.sync_part_look(rs);
        // the roof clip of the loaded convertible, read once per model file
        if let Some(l) = &self.loaded {
            if self.roof_anim.0 != l.model.path {
                let any = l.info["roof_animation"]["animations"].as_array().is_some_and(|a| !a.is_empty()) || l.info["roof_animation"]["status"] == "ok";
                let mut all = if any { glb::load_anims(&l.model.path).unwrap_or_default() } else { Vec::new() };
                let roof = all.iter().position(|a| a.name.to_ascii_lowercase().ends_with("/roof")).map(|i| all.remove(i));
                self.roof_anim = (l.model.path.clone(), roof);
                self.clip_pos = vec![self.clip_pos_all; all.len()];
                self.clips = all;
                let sliding: Vec<String> = l.info["sliding_doors"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(|n| n.to_ascii_lowercase())).collect();
                self.hinges = find_hinges(&l.model, &sliding);
                self.aims = find_aims(&l.model);
                self.steer_wheel = find_steering_wheel(&l.model);
                self.window_movers = find_window_movers(&l.model);
                self.air = find_air_parts(&l.model);
                self.gear = find_gear(&l.model);
                if let Some(doors) = self.gear_door_angles {
                    apply_gear_door_angles(&mut self.gear, &l.model, doors);
                }
                self.spoiler_bones = if self.air.is_empty() { find_spoiler_bones(&l.model) } else { Vec::new() };
                self.wiper_bones = find_wiper_bones(&l.model);
                self.has_lamps = l.model.joints.iter().any(|j| self.lamps.kind(&j.name).is_some());
                self.siren_dirty = true;
            }
        }
        let arrived = {
            let mut q = self.wheel_pending.lock().unwrap();
            // results for wheels that are no longer wanted are dropped
            q.retain(|x| x.0 == self.wheel_key);
            q.pop().map(|x| x.1)
        };
        if let Some(r) = arrived {
            self.wheel_loading = false;
            match r {
                Ok(ls) => {
                    let c = self.rim_colour;
                    self.rim_applied = c;
                    self.wheel_boxes = ls.iter().map(|l| l.model.bbox).collect();
                    self.wheel_mats = ls.iter().map(|l| l.model.materials.iter().map(|m| m.name.clone()).collect()).collect();
                    self.wheel_orig = ls.iter().map(|l| l.model.meshes.iter().map(|m| m.verts.iter().map(|v| v.pos).collect()).collect()).collect();
                    self.wheel_src = ls;
                    self.rim_baked = -1.0;
                    let _ = c;
                }
                Err(e) => {
                    self.status = format!("{} · wheels: {e}", self.status);
                    self.wheels.clear();
                }
            }
        }
        // Shape rim and tyre to the rim size, then upload. All bones of a
        // shared wheel model sit on the hub, so the game can only shape the
        // wheel by scaling them: the rim and the tyre's bead (rim and
        // tyre_profile bones) to the rim radius, the tread (tread_profile
        // bones) to the tyre radius. The instances scale the whole wheel to
        // the tyre radius, so here everything but the tread is scaled by
        // rim ratio x tyre model radius / rim model radius.
        let look_changed = match (&self.wheel_look, &self.part_look_table) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let rim_ratio = self.rim_ratio_now();
        if !self.wheel_src.is_empty() && (self.rim_baked != rim_ratio || look_changed) {
            self.rim_baked = rim_ratio;
            self.wheel_look = self.part_look_table.clone();
            // Rim and tyre colours: their vertices carry part ids of the
            // vehicle they are fitted to (vertex colour alpha), coloured
            // from the vehicle's part colours like its own parts.
            for l in self.wheel_src.iter_mut() {
                let wheel: Vec<bool> = l.model.materials.iter().map(|m| m.name.ends_with(RIM_SHADER) || tyre_material(&m.name)).collect();
                for (k, m) in l.model.materials.iter_mut().enumerate() {
                    if wheel[k] {
                        m.parts = self.wheel_look.is_some();
                    }
                }
                for m in l.model.meshes.iter_mut().filter(|m| m.material.is_some_and(|k| wheel.get(k).copied().unwrap_or(false))) {
                    for v in m.verts.iter_mut() {
                        v.tint = self.wheel_look.as_ref().map_or([255; 4], |t| t[v.col[3] as usize]);
                    }
                }
            }
            let k = rim_factor(&self.wheel_boxes, rim_ratio);
            for (l, orig) in self.wheel_src.iter_mut().zip(&self.wheel_orig) {
                let tread: Vec<bool> = l.model.joints.iter().map(|j| j.name.to_ascii_lowercase().contains("tread_profile")).collect();
                for (m, o) in l.model.meshes.iter_mut().zip(orig) {
                    for (v, p) in m.verts.iter_mut().zip(o) {
                        let wt: f32 = (0..4).filter(|&i| tread.get(v.joints[i] as usize).copied().unwrap_or(false)).map(|i| v.weights[i] as f32 / 255.0).sum();
                        let f = k * (1.0 - wt) + wt;
                        v.pos = [p[0], p[1] * f, p[2] * f];
                    }
                }
            }
            let c = self.rim_colour;
            self.rim_applied = c;
            let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
            self.wheels = self
                .wheel_src
                .iter()
                .map(|l| {
                    let mut g = ren.upload(rs, &l.model, &[]);
                    // rims take the rim colour (the game sets it per
                    // vehicle; it is not in the files)
                    for (k, m) in l.model.materials.iter().enumerate() {
                        if m.name.ends_with(RIM_SHADER) || (m.parts && tyre_material(&m.name)) {
                            // with part colours the vertices carry the colour
                            let b = if m.parts { [1.0, 1.0, 1.0, 1.0] } else { [c[0], c[1], c[2], 1.0] };
                            ren.set_material_base(rs, &mut g, k, b);
                        }
                    }
                    g
                })
                .collect();
            // the instances are set again below
        }
        if self.rim_applied != self.rim_colour {
            self.rim_applied = self.rim_colour;
            let c = self.rim_colour;
            if let Some(ren) = &self.renderer {
                for (g, names) in self.wheels.iter_mut().zip(&self.wheel_mats) {
                    for (k, n) in names.iter().enumerate() {
                        if n.ends_with(RIM_SHADER) {
                            ren.set_material_base(rs, g, k, [c[0], c[1], c[2], 1.0]);
                        }
                    }
                }
            }
        }
        let mounts = self.mounts();
        self.wheel_floor = None;
        if !self.wheels_on || self.veh_no_wheels || mounts.is_empty() {
            return;
        }
        self.update_brakes(rs, ctx);
        let key = format!("{}|{}", self.wheel_rim, self.wheel_tyre);
        if key != self.wheel_key {
            self.wheel_key = key.clone();
            self.wheels.clear();
            self.wheel_loading = true;
            let qs = [
                format!("^{}$", self.wheel_rim),
                format!("^{}$", self.wheel_tyre),
            ];
            let ws = Workspace::new(&self.game, &self.work);
            let cache = self.cache_dir();
            let slot = self.wheel_pending.clone();
            let idx = self.indexes.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let r: Result<Vec<Loaded>, String> = qs
                    .iter()
                    .filter(|q| q.len() > 3)
                    .map(|q| load_query(&ws, &cache, q, 0, &idx).map_err(|e| format!("{e:#}")))
                    .collect();
                slot.lock().unwrap().push((key, r));
                ctx.request_repaint();
            });
        }
        // Two-wheelers: the stored data gives no wheel width, and at the rim's
        // scale a tyre is as wide as a car's. Narrow the wheel to fit between
        // the fork legs or the swingarm (an estimate).
        let xs_key = format!(
            "{:?}|{}|{:?}|{}|{}|{}|{}|{}",
            self.wheel_fit_cfg,
            self.wheel_auto,
            // the loaded wheel models' sizes: they arrive after the key's
            // names change, and the fit depends on them
            self.wheel_boxes,
            self.loaded.as_ref().map(|l| l.source.as_str()).unwrap_or(""),
            self.wheel_scale,
            self.wheel_scale_rear,
            self.wheel_key,
            self.wheel_loading
        );
        if self.wheel_xs.0 != xs_key {
            let discs = self.discs();
            let tyre = tyre_size(&self.wheel_boxes);
            let v = match &self.loaded {
                // The vehicle stores each wheel's radius and width (its
                // collision discs): size the wheel to them.
                Some(_) if self.wheel_auto && tyre.is_some() && discs.len() == mounts.len() && discs.iter().any(|d| d.is_some()) => {
                    let (tr, tw) = tyre.unwrap();
                    let any = discs.iter().flatten().next().copied().unwrap();
                    mounts
                        .iter()
                        .zip(&discs)
                        .map(|((bone, _), d)| {
                            // a wheel without a disc takes the size of one that has
                            let [r, hw] = d.unwrap_or(any);
                            let base = if is_rear(bone) { self.wheel_scale_rear } else { self.wheel_scale };
                            let sc = r / tr;
                            // a rail wheel has no tyre and comes with its axle: keep its width
                            let width = if self.wheel_tyre.is_empty() { 1.0 } else { (2.0 * hw / (tw * sc)).clamp(0.05, 2.0) };
                            [width, sc / base.max(1e-4)]
                        })
                        .collect()
                }
                Some(l) => {
                    let scale = |bone: &str| if is_rear(bone) { self.wheel_scale_rear } else { self.wheel_scale };
                    // Sized from wheelScale, a wheel is as big as its arch on
                    // about half the cars: shrink it to clear the arch (the
                    // same on both sides of an axle).
                    let mut fit: Vec<f32> = mounts
                        .iter()
                        .map(|(bone, p)| if self.wheel_auto { arch_fit(&l.model, *p, scale(bone), &self.wheel_boxes) } else { 1.0 })
                        .collect();
                    // one size per axle, and one for the car where front and
                    // rear wheelScale are the same: the tightest arch decides
                    let same = self.wheel_scale == self.wheel_scale_rear;
                    for rear in [false, true] {
                        let m = mounts.iter().zip(&fit).filter(|(b, _)| same || is_rear(&b.0) == rear).map(|(_, f)| *f).fold(f32::MAX, f32::min);
                        for (b, f) in mounts.iter().zip(fit.iter_mut()) {
                            if m < f32::MAX && (same || is_rear(&b.0) == rear) {
                                *f = m;
                            }
                        }
                    }
                    mounts
                        .iter()
                        .zip(&fit)
                        .map(|((bone, p), f)| [fork_fit(&l.model, *p, scale(bone) * f, &self.wheel_boxes), *f])
                        .collect()
                }
                None => vec![],
            };
            self.wheel_xs = (xs_key, v);
        }
        let xs = self.wheel_xs.1.clone();
        // where the tyres touch the ground
        let sus_raise = self.suspension_raise;
        let camber = self.wheel_camber;
        if let Some((tr, _)) = tyre_size(&self.wheel_boxes).filter(|_| !self.wheels.is_empty()) {
            self.wheel_floor = mounts
                .iter()
                .enumerate()
                .map(|(mi, (bone, p))| {
                    let sc = xs.get(mi).map_or(1.0, |x| x[1]) * if is_rear(bone) { self.wheel_scale_rear } else { self.wheel_scale };
                    let pos = Vec3::new(p.x, p.y - sus_raise, p.z);
                    (self.gear_at(bone) * self.steer_at(bone)).transform_point3(pos).y - tr * sc
                })
                .reduce(f32::min);
        }
        let inst: Vec<render3d::Instance> = mounts
            .iter()
            .enumerate()
            .map(|(mi, (bone, p))| {
                let right = bone
                    .strip_prefix("wheel_")
                    .map(|s| s.starts_with('r'))
                    .unwrap_or(false);
                // the inner wheel of a dual pair faces the other way
                let mirror = if right != bone.ends_with("_inr") {
                    Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0))
                } else {
                    Mat4::IDENTITY
                };
                let camb = if camber != 0.0 {
                    Mat4::from_quat(Quat::from_rotation_z(if right { -camber } else { camber }))
                } else {
                    Mat4::IDENTITY
                };
                let spin = Mat4::from_quat(Quat::from_rotation_x(self.wheel_spin));
                let rear = is_rear(bone);
                let [width, fit] = xs.get(mi).copied().unwrap_or([1.0, 1.0]);
                let sc = fit
                    * if rear {
                        self.wheel_scale_rear
                    } else {
                        self.wheel_scale
                    };
                let pos = Vec3::new(p.x, p.y - sus_raise, p.z);
                render3d::Instance::new(
                    self.gear_at(bone) * self.steer_at(bone)
                        * Mat4::from_translation(pos)
                        * camb
                        * spin
                        * mirror
                        * Mat4::from_scale(Vec3::new(sc * width, sc, sc)),
                    false,
                )
            })
            .collect();
        if let Some(ren) = &self.renderer {
            for g in self.wheels.iter_mut() {
                ren.set_instances(rs, g, &inst);
            }
        }
    }

    /// Joint matrices (global * inverse bind) with wheel / door animation.
    fn joint_mats(&self) -> (Vec<Mat4>, Vec<Mat4>) {
        let Some(l) = &self.loaded else {
            return (vec![], vec![]);
        };
        // the roof clip replaces the local transform of the joints it drives
        let posed: Vec<glb::Joint>;
        // clips being played: (clip, position 0..1)
        let mut playing: Vec<(&glb::Anim, f32)> = Vec::new();
        if self.roof_anim.0 == l.model.path {
            if let Some(a) = &self.roof_anim.1 {
                if self.roof_fold > 0.0 {
                    playing.push((a, self.roof_fold));
                }
            }
            playing.extend(self.clips.iter().zip(&self.clip_pos).filter(|(_, p)| **p > 0.0).map(|(a, p)| (a, *p)));
        }
        // a character's animation clip
        if let (true, Some(a)) = (l.takes_clips(), &self.ped_clip.anim) {
            playing.push((a, self.ped_clip.pos));
        }
        let js: &[glb::Joint] = match playing.is_empty() {
            false => {
                let mut v: Vec<glb::Joint> = l.model.joints.iter().map(|j| glb::Joint { name: j.name.clone(), parent: j.parent, local: j.local, ibm: j.ibm }).collect();
                let mut trs: Vec<Option<(Vec3, Quat, Vec3)>> = vec![None; v.len()];
                for (a, pos) in &playing {
                    let t = pos * a.duration;
                    for c in &a.channels {
                        let Some(j) = v.get(c.joint) else { continue };
                        let e = trs[c.joint].get_or_insert_with(|| {
                            let (s, r, t) = Mat4::from_cols_array(&j.local).to_scale_rotation_translation();
                            (t, r, s)
                        });
                        let x = c.sample(t);
                        match c.path {
                            0 => e.0 = Vec3::new(x[0], x[1], x[2]),
                            1 => e.1 = Quat::from_xyzw(x[0], x[1], x[2], x[3]).normalize(),
                            _ => e.2 = Vec3::new(x[0], x[1], x[2]),
                        }
                    }
                }
                for (j, e) in v.iter_mut().zip(trs) {
                    if let Some((t, r, s)) = e {
                        j.local = Mat4::from_scale_rotation_translation(s, r, t).to_cols_array();
                    }
                }
                // a character clip's movement over the ground, on the root joints
                if l.takes_clips() && self.ped_clip.root != Mat4::IDENTITY {
                    if std::env::var_os("SIXNG_DEBUG_RIG").is_some() {
                        eprintln!("[clip] joints {}: {:?}; animated joints {:?}", v.len(), v.iter().take(6).map(|j| (&j.name, j.parent)).collect::<Vec<_>>(), playing.iter().flat_map(|(a, _)| a.channels.iter().map(|c| c.joint)).filter(|j| *j < 4).collect::<std::collections::BTreeSet<_>>());
                    }
                    // a root has no parent, or names itself as its parent
                    for (i, j) in v.iter_mut().enumerate().filter(|(i, j)| j.parent.is_none_or(|p| p == *i)) {
                        let _ = i;
                        j.local = (self.ped_clip.root * Mat4::from_cols_array(&j.local)).to_cols_array();
                    }
                }
                posed = v;
                &posed
            }
            true => &l.model.joints,
        };
        // hinged panels: this frame's rotation per joint
        // (a sliding door has made its whole travel at 1 on the doors slider)
        let open = [self.door_open, self.bonnet_open, self.boot_open, self.door_open.min(1.0)];
        let swing: HashMap<usize, Mat4> = self
            .hinges
            .iter()
            .filter(|(i, h)| open[h.0 as usize] != 0.0 && !self.panel_off(&l.model.joints[**i].name))
            .map(|(i, h)| (*i, if h.0 == 3 { Mat4::from_translation(h.1 * open[3]) } else { Mat4::from_quat(Quat::from_axis_angle(h.1, h.2 * open[h.0 as usize])) }))
            .collect();
        // steering: the wheel_turn bones turn about the vertical, the
        // steering wheel about its own axis
        let mut swing = swing;
        // side windows: each mover slides its glass down into the door
        if self.windows_down > 0.0 {
            for (i, d, p) in self.window_movers.iter().filter(|w| !self.panel_off(&l.model.joints[w.0].name)) {
                // The glass is drawn down to its bottom edge instead of
                // being moved: x' = x - t d (d . (x - p)). A straight slide
                // along the glass's plane would leave the door (the glass
                // leans in at the top), and the path it takes inside the
                // door is not known.
                let t = self.windows_down.clamp(0.0, 0.985);
                let a = glam::Mat3::IDENTITY - glam::Mat3::from_cols(*d * d.x, *d * d.y, *d * d.z) * t;
                let slide = Mat4::from_translation(*d * (t * d.dot(*p))) * Mat4::from_mat3(a);
                let m = swing.get(i).map_or(slide, |m| *m * slide);
                swing.insert(*i, m);
            }
        }
        if self.steer != 0.0 {
            for (i, j) in js.iter().enumerate() {
                if is_steer_bone(&j.name) {
                    let (_, r, _) = Mat4::from_cols_array(&j.local).to_scale_rotation_translation();
                    let turn = Mat4::from_quat(r.inverse() * Quat::from_rotation_y(self.steer) * r);
                    let m = swing.get(&i).map_or(turn, |m| *m * turn);
                    swing.insert(i, m);
                }
            }
            if let Some((i, axis)) = self.steer_wheel {
                swing.insert(i, Mat4::from_quat(Quat::from_axis_angle(axis, self.steer * STEERING_RATIO * self.steer_mult)));
            }
        }
        // landing gear: the legs swing up over the whole travel, the doors
        // (modelled open) close over its last part
        if self.gear_up > 0.0 {
            let t = self.gear_up.clamp(0.0, 1.0);
            let late = ((t - 0.6) / 0.4).clamp(0.0, 1.0);
            for p in &self.gear {
                if p.hide {
                    if late > 0.0 {
                        let m = Mat4::from_scale(Vec3::splat(1e-5));
                        let m = swing.get(&p.joint).map_or(m, |s| *s * m);
                        swing.insert(p.joint, m);
                    }
                    continue;
                }
                let a = p.angle * if p.door { late * late * (3.0 - 2.0 * late) } else { t };
                if a != 0.0 {
                    let m = match p.follow {
                        // the leg's turn in model space, brought into this joint's own
                        Some((pivot, axis)) => {
                            let g = Mat4::from_cols_array(&js[p.joint].ibm).inverse();
                            g.inverse() * Mat4::from_translation(pivot) * Mat4::from_quat(Quat::from_axis_angle(axis, a)) * Mat4::from_translation(-pivot) * g
                        }
                        None => Mat4::from_quat(Quat::from_axis_angle(p.axis, a)),
                    };
                    let m = swing.get(&p.joint).map_or(m, |s| *s * m);
                    swing.insert(p.joint, m);
                }
            }
        }
        // aircraft: rotors and propellers turn, control surfaces swing
        // about their hinge, and of the still and the blurred blades only
        // the set for the speed is left at its size
        let fast = self.rotor_speed >= 0.5;
        for p in &self.air {
            let m = match p.kind {
                AirKind::Spin => (self.rotor_angle != 0.0).then(|| Mat4::from_quat(Quat::from_axis_angle(p.axis, self.rotor_angle * p.sign))),
                AirKind::Still => fast.then(|| Mat4::from_scale(Vec3::splat(1e-5))),
                AirKind::Blur => (!fast).then(|| Mat4::from_scale(Vec3::splat(1e-5))),
                AirKind::Flap | AirKind::Aileron | AirKind::Elevator | AirKind::Rudder | AirKind::Airbrake => {
                    let a = match p.kind {
                        AirKind::Flap => self.flaps,
                        AirKind::Aileron => self.ailerons,
                        AirKind::Elevator => self.elevators,
                        AirKind::Rudder => self.rudder,
                        _ => self.airbrakes,
                    };
                    (a != 0.0).then(|| Mat4::from_quat(Quat::from_axis_angle(p.axis, a * p.sign)))
                }
            };
            if let Some(m) = m {
                let m = swing.get(&p.joint).map_or(m, |s| *s * m);
                swing.insert(p.joint, m);
            }
        }
        // Active rear spoiler / deployable wing (`wing`, `spoiler`, `spoiler_1`).
        if self.spoiler_deploy > 0.0 && !self.spoiler_bones.is_empty() {
            let t = self.spoiler_deploy.clamp(0.0, 1.0);
            for &(i, up, pitch_axis) in &self.spoiler_bones {
                let lift = Mat4::from_translation(up * (0.12 * t));
                let tilt = if pitch_axis != Vec3::ZERO {
                    Mat4::from_quat(Quat::from_axis_angle(pitch_axis, (-14.0f32).to_radians() * t))
                } else {
                    Mat4::IDENTITY
                };
                let m = lift * tilt;
                let m = swing.get(&i).map_or(m, |s| *s * m);
                swing.insert(i, m);
            }
        }
        // Windshield wipers (`wiper_arm_lf*`, `wiper_arm_rf*`).
        if self.wiper_sweep > 0.0 && !self.wiper_bones.is_empty() {
            let t = self.wiper_sweep.clamp(0.0, 1.0);
            for &(i, axis, sign) in &self.wiper_bones {
                let m = Mat4::from_quat(Quat::from_axis_angle(axis, sign * 75.0f32.to_radians() * t));
                let m = swing.get(&i).map_or(m, |s| *s * m);
                swing.insert(i, m);
            }
        }
        // characters & standalone ped pieces: the pose turns its bones about the model's axes
        if (l.look.is_some() || l.is_ped_piece()) && self.ped_pose != PedPose::default() {
            for (name, deg) in self.ped_pose.bones() {
                let Some(i) = js.iter().position(|j| j.name == name) else { continue };
                // the bone's bind orientation in model space
                let (_, qw, _) = Mat4::from_cols_array(&js[i].ibm).inverse().to_scale_rotation_translation();
                let r = Quat::from_rotation_y(deg[1].to_radians()) * Quat::from_rotation_z(deg[2].to_radians()) * Quat::from_rotation_x(deg[0].to_radians());
                let turn = Mat4::from_quat(qw.inverse() * r * qw);
                let m = swing.get(&i).map_or(turn, |m| *m * turn);
                swing.insert(i, m);
            }
        }
        // Gas struts and stay rods of a bonnet, boot or door: each half is
        // a bone on one side (panel or body) with a target bone on the
        // other, and turns about its own mount to keep aiming at it. With
        // the panel swung, the half is turned from where its target was to
        // where it is now.
        if !self.aims.is_empty() && !swing.is_empty() {
            let pose = |i: usize, swing: &HashMap<usize, Mat4>| -> Mat4 {
                let mut chain = Vec::new();
                let mut k = Some(i);
                while let Some(j) = k.filter(|_| chain.len() < 64) {
                    chain.push(j);
                    k = js[j].parent.filter(|p| *p != j);
                }
                chain.iter().rev().fold(Mat4::IDENTITY, |m, j| m * Mat4::from_cols_array(&js[*j].local) * swing.get(j).copied().unwrap_or(Mat4::IDENTITY))
            };
            let none = HashMap::new();
            let turns: Vec<(usize, Mat4)> = self
                .aims
                .iter()
                .filter_map(|&(j, t)| {
                    let was = pose(j, &none).inverse().transform_point3(pose(t, &none).w_axis.truncate());
                    let now = pose(j, &swing).inverse().transform_point3(pose(t, &swing).w_axis.truncate());
                    (was.length() > 1e-4 && now.length() > 1e-4 && was.normalize().dot(now.normalize()) < 0.999_999).then(|| (j, Mat4::from_quat(Quat::from_rotation_arc(was.normalize(), now.normalize()))))
                })
                .collect();
            for (j, m) in turns {
                let m = swing.get(&j).map_or(m, |s| *s * m);
                swing.insert(j, m);
            }
        }
        let mut global: Vec<Option<Mat4>> = vec![None; js.len()];
        fn g(
            i: usize,
            js: &[glb::Joint],
            global: &mut Vec<Option<Mat4>>,
            spin: f32,
            swing: &HashMap<usize, Mat4>,
            roof_down: bool,
            depth: usize,
        ) -> Mat4 {
            if let Some(m) = global[i] {
                return m;
            }
            let j = &js[i];
            let mut local = Mat4::from_cols_array(&j.local);
            let n = j.name.to_lowercase();
            if spin != 0.0 && is_wheel_bone(&n) {
                local = local * Mat4::from_quat(Quat::from_rotation_x(spin));
            }
            if let Some(m) = swing.get(&i) {
                local = local * *m;
            }
            // roof down: collapse what hangs on convertible_roof, but not the
            // cover that closes over the stowed roof
            if roof_down && n != "roof_cover_ctrl" && j.parent.is_some_and(|p| js[p].name.eq_ignore_ascii_case("convertible_roof")) {
                local = local * Mat4::from_scale(Vec3::ZERO);
            }
            let m = match j.parent {
                Some(p) if p != i && depth < 64 => g(p, js, global, spin, swing, roof_down, depth + 1) * local,
                _ => local,
            };
            global[i] = Some(m);
            m
        }
        let gl: Vec<Mat4> = (0..js.len())
            .map(|i| g(i, js, &mut global, self.wheel_spin, &swing, self.roof_down && self.roof_anim.1.is_none(), 0))
            .collect();
        let skin: Vec<Mat4> = gl
            .iter()
            .zip(js)
            .map(|(m, j)| *m * Mat4::from_cols_array(&j.ibm))
            .collect();
        (gl, skin)
    }

    /// Height of the ground under a model whose own lowest point is at
    /// `floor`: fitted wheels reach lower than the body they are fitted to.
    fn ground_y(&self, floor: f32) -> f32 {
        let on_wheels = self.wheels_on && !self.veh_no_wheels;
        self.wheel_floor.filter(|_| on_wheels).map_or(floor, |w| w.min(floor))
    }

    fn lines(&self, globals: &[Mat4]) -> (Vec<LineV>, Vec<LineV>) {
        let mut under = Vec::new();
        let mut top = Vec::new();
        let Some(l) = &self.loaded else {
            return (under, top);
        };
        if self.show_skeleton {
            for (i, j) in l.model.joints.iter().enumerate() {
                let p = globals[i].w_axis.truncate();
                if let Some(pa) = j.parent {
                    let q = globals[pa].w_axis.truncate();
                    let a = if pa == 0 { 70 } else { 255 };
                    top.push(LineV {
                        pos: q.into(),
                        col: [255, 220, 40, a],
                    });
                    top.push(LineV {
                        pos: p.into(),
                        col: [255, 120, 40, a],
                    });
                }
                let s = (self.cam.dist * 0.01).max(0.01);
                for (ax, c) in [
                    (globals[i].x_axis, [255, 60, 60, 255]),
                    (globals[i].y_axis, [60, 255, 60, 255]),
                    (globals[i].z_axis, [80, 120, 255, 255]),
                ] {
                    top.push(LineV {
                        pos: p.into(),
                        col: c,
                    });
                    top.push(LineV {
                        pos: (p + ax.truncate().normalize_or_zero() * s).into(),
                        col: c,
                    });
                }
            }
        }
        if self.show_normals {
            let len = (self.cam.dist * 0.008).max(0.005);
            let mut budget = 120_000usize;
            for m in &l.model.meshes {
                let step = (m.verts.len() / budget.max(1)).max(1);
                for v in m.verts.iter().step_by(step) {
                    let p = Vec3::from(v.pos);
                    let n = Vec3::from(v.nrm);
                    under.push(LineV {
                        pos: p.into(),
                        col: [80, 160, 255, 255],
                    });
                    under.push(LineV {
                        pos: (p + n * len).into(),
                        col: [80, 255, 160, 255],
                    });
                }
                budget = budget.saturating_sub(m.verts.len() / step);
            }
        }
        // ground grid, under the tyres of a vehicle on its wheels
        let mut lo = Vec3::from(l.model.bbox[0]);
        let hi = Vec3::from(l.model.bbox[1]);
        lo.y = self.ground_y(lo.y);
        let ext = (hi - lo).max_element().max(1.0);
        let step = 10f32.powf((ext / 4.0).log10().floor()).max(0.1);
        let n = ((ext * 0.75) / step).ceil() as i32;
        // the grid stays put on the ground; its window goes with a walking
        // character, and then every tenth line is brighter so the ground
        // is seen to pass
        let walked = self.ped_clip.travel;
        let shift = ((walked.x / step).round() as i32, (walked.z / step).round() as i32);
        let c = (lo + hi) * 0.5 + Vec3::new(shift.0 as f32 * step, 0.0, shift.1 as f32 * step);
        let col = |world: i32| match (walked == Vec3::ZERO, world) {
            (true, 0) => [255, 255, 255, 90],
            (false, w) if w % 10 == 0 => [255, 255, 255, 90],
            _ => [255, 255, 255, 35],
        };
        for k in -n..=n {
            let x = c.x + k as f32 * step;
            let z = c.z + k as f32 * step;
            under.push(LineV { pos: [x, lo.y, c.z - n as f32 * step], col: col(k + shift.0) });
            under.push(LineV { pos: [x, lo.y, c.z + n as f32 * step], col: col(k + shift.0) });
            under.push(LineV { pos: [c.x - n as f32 * step, lo.y, z], col: col(k + shift.1) });
            under.push(LineV { pos: [c.x + n as f32 * step, lo.y, z], col: col(k + shift.1) });
        }
        (under, top)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, render_state: Option<&egui_wgpu::RenderState>) {
        if !self.weather.is_empty() && !self.daylight_applied {
            // the weather's table arrives in the background
            match daylight_table(&self.game, &self.work, true) {
                DaylightState::Ready(_) => self.apply_light(),
                DaylightState::Loading => ui.ctx().request_repaint_after(std::time::Duration::from_millis(200)),
                DaylightState::Failed(_) => {}
            }
        }
        let ctx = ui.ctx().clone();
        let Some(rs) = render_state else {
            ui.label("The model viewer needs the wgpu renderer.");
            return;
        };
        self.poll(rs);
        // Ensure the picker list is populated so Prev / Next / Random work even when the drawer is hidden.
        if !self.show_picker {
            let ws = Workspace::new(&self.game, &self.work);
            self.picker.ensure_loaded(ws, self.indexes.clone(), &ctx);
        }
        // Keyboard shortcuts (when no text field has focus and no modifier keys are held):
        //   ↑/↓ (with picker open) or [/]: previous / next model
        //   R (orbit mode): random model from the current picker list
        //   1..6 (orbit mode): Front / Back / Left / Right / Top / 3/4 camera presets
        //   0 / F (orbit mode): reset view (3/4 + fit) / fit model bounds
        if !ctx.egui_wants_keyboard_input() {
            let no_mods = ui.input(|i| !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command);
            if no_mods {
                if !self.loading {
                    let nav = ui.input(|i| {
                        if (self.show_picker && i.key_pressed(egui::Key::ArrowDown))
                            || i.key_pressed(egui::Key::CloseBracket)
                        {
                            1i8
                        } else if (self.show_picker && i.key_pressed(egui::Key::ArrowUp))
                            || i.key_pressed(egui::Key::OpenBracket)
                        {
                            -1i8
                        } else if !self.cam.fly && i.key_pressed(egui::Key::R) {
                            2i8
                        } else {
                            0i8
                        }
                    });
                    let pick = match nav {
                        -1 => self.picker.step(-1),
                        1 => self.picker.step(1),
                        2 => self.picker.random(),
                        _ => None,
                    };
                    if let Some(id) = pick {
                        self.open(&id, 0, &ctx);
                    }
                }
                if !self.cam.fly {
                    let cam_cmd = ui.input(|i| {
                        if i.key_pressed(egui::Key::Num1) {
                            Some(0u8)
                        } else if i.key_pressed(egui::Key::Num2) {
                            Some(1u8)
                        } else if i.key_pressed(egui::Key::Num3) {
                            Some(2u8)
                        } else if i.key_pressed(egui::Key::Num4) {
                            Some(3u8)
                        } else if i.key_pressed(egui::Key::Num5) {
                            Some(4u8)
                        } else if i.key_pressed(egui::Key::Num6) {
                            Some(5u8)
                        } else if i.key_pressed(egui::Key::Num0) {
                            Some(6u8)
                        } else if i.key_pressed(egui::Key::F) {
                            Some(7u8)
                        } else {
                            None
                        }
                    });
                    match cam_cmd {
                        Some(0) => self.cam.apply_preset(CameraPreset::Front),
                        Some(1) => self.cam.apply_preset(CameraPreset::Back),
                        Some(2) => self.cam.apply_preset(CameraPreset::Left),
                        Some(3) => self.cam.apply_preset(CameraPreset::Right),
                        Some(4) => self.cam.apply_preset(CameraPreset::Top),
                        Some(5) => self.cam.apply_preset(CameraPreset::ThreeQuarter),
                        Some(6) => {
                            let bbox = self.gpu.as_ref().map(|g| g.bbox);
                            self.cam.reset_view(bbox);
                            self.ped_clip.travel = Vec3::ZERO;
                        }
                        Some(7) => {
                            if let Some(g) = &self.gpu {
                                self.cam.fly = false;
                                self.cam.frame_bbox(g.bbox[0], g.bbox[1]);
                                self.ped_clip.travel = Vec3::ZERO;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // toolbar
        ui.horizontal(|ui| {
            ui.toggle_value(&mut self.show_picker, "☰ Models")
                .on_hover_text("Show / hide the model list");
            let can_nav = !self.loading && self.picker.has_filtered();
            if ui
                .add_enabled(can_nav, egui::Button::new("◀"))
                .on_hover_text("Previous model in list (↑ or [)")
                .clicked()
            {
                if let Some(id) = self.picker.step(-1) {
                    self.open(&id, 0, &ctx);
                }
            }
            if ui
                .add_enabled(can_nav, egui::Button::new("▶"))
                .on_hover_text("Next model in list (↓ or ])")
                .clicked()
            {
                if let Some(id) = self.picker.step(1) {
                    self.open(&id, 0, &ctx);
                }
            }
            if ui
                .add_enabled(can_nav, egui::Button::new("🎲"))
                .on_hover_text("Random model from the current list (R)")
                .clicked()
            {
                if let Some(id) = self.picker.random() {
                    self.open(&id, 0, &ctx);
                }
            }
            ui.separator();
            ui.label("Model:");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("levels.rpf@219c8b010 · ^phoenix · path.glb")
                    .desired_width(320.0),
            );
            if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui
                    .add_enabled(!self.loading, egui::Button::new("Open"))
                    .clicked()
            {
                let q = self.query.clone();
                self.open(&q, 0, &ctx);
            }
            if ui.button("Open .glb…").clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("glb", &["glb"])
                    .pick_file()
                {
                    self.open(&p.display().to_string(), 0, &ctx);
                }
            }
            if self.loading {
                ui.spinner();
            }
            if let Some(l) = &self.loaded {
                if l.lods.len() > 1 {
                    ui.separator();
                    ui.label("LOD");
                    let mut want = None;
                    let primary = primary_lod(&l.info);
                    for k in 0..l.lods.len() {
                        let level = lod_level(&l.lods[k]).unwrap_or(primary);
                        if ui
                            .selectable_label(l.lod == k, format!("{level}"))
                            .clicked()
                            && l.lod != k
                        {
                            want = Some(k);
                        }
                    }
                    if let Some(k) = want {
                        self.open_lod(k, &ctx);
                    }
                }
            }
            ui.separator();
            if ui.button("📷 Screenshot").clicked() {
                let name = self
                    .loaded
                    .as_ref()
                    .map(|l| sanitize(&l.source))
                    .unwrap_or_else(|| "empty".into());
                let p = Path::new(&self.work).join("screenshots").join(format!(
                    "{name}_{}.png",
                    MODES[self.look.mode as usize].replace(' ', "_")
                ));
                self.auto.screenshot = Some(p);
                self.auto.frames = 0;
            }
            if let Some(s) = &self.last_shot {
                ui.label(egui::RichText::new(s).small());
            }
            ui.separator();
            let mut fg_on = self.frame_gen.enabled();
            let fg_tip = if fg_on {
                let s = self
                    .renderer
                    .as_ref()
                    .map(|r| r.frame_gen_stats())
                    .unwrap_or_default();
                format!(
                    "Pure-WGSL 2× frame generation (Rg16Float motion vectors + depth-aware reprojection).\nReal: {} · Interpolated: {} · Fallback: {}",
                    s.real_presents, s.interpolated_presents, s.fallback_presents
                )
            } else {
                "Enable opt-in pure-WGSL 2× frame generation (motion vectors + depth-aware interpolation while moving camera)".into()
            };
            if ui
                .toggle_value(&mut fg_on, "⚡ FG 2×")
                .on_hover_text(fg_tip)
                .changed()
            {
                self.frame_gen = if fg_on {
                    crate::framegen::FrameGenMode::On
                } else {
                    crate::framegen::FrameGenMode::Off
                };
            }
        });
        // Dedicated export bar (wrapped so all outfit & texture export options stay visible on narrow windows).
        ui.horizontal_wrapped(|ui| {
            let out_root = if self.out.trim().is_empty() {
                Path::new(&self.work).join("out").display().to_string()
            } else {
                self.out.trim().to_string()
            };
            let can_export = !self.loading
                && self.loaded.as_ref().is_some_and(|l| {
                    l.is_outfit()
                        || l.source
                            .split_whitespace()
                            .next()
                            .is_some_and(|s| s.contains('@'))
                });
            if ui
                .add_enabled(can_export, egui::Button::new("⬇ Export"))
                .on_hover_text(format!(
                    "Queue export of the currently viewed model (at its active LOD with all viewer customizations) to {out_root}"
                ))
                .clicked()
            {
                if let Some((label, args)) = self.current_export(&out_root, self.export_obj) {
                    self.export_request = Some((format!("export {label}"), args));
                }
            }
            if !self.loading {
                if let Some((int_label, int_args)) = self.current_interior_export(&out_root, self.export_obj) {
                    if ui
                        .button("🏠 Assembled")
                        .on_hover_text(format!(
                            "Queue `sixng interior-export`: exports the full assembled MLO interior (shell + all placed props) to {out_root}/interiors/"
                        ))
                        .clicked()
                    {
                        self.export_request = Some((format!("export interior {int_label}"), int_args));
                    }
                }
            }
            ui.checkbox(&mut self.export_obj, "+OBJ")
                .on_hover_text("Also write Wavefront .obj + .mtl beside the exported .glb");
            ui.checkbox(&mut self.export_raw_textures, "+Raw tex")
                .on_hover_text("Export with `--raw-textures`: also save original unbaked mip-0 source textures (base maps, decals/tattoos, scalp/body hair under-layers, skin overlays, and fabric sources) into a `raw_textures/` subfolder beside the exported model");
            tex_format_combo_ui(ui, "mv_export_tex_fmt", &mut self.export_tex_png, &mut self.export_tex_dds);
            bake_res_combo_ui(ui, "mv_export_bake_res", &mut self.export_bake_res);
            if self.loaded.as_ref().is_some_and(Loaded::is_outfit) {
                outfit_export_options_ui(
                    ui,
                    "mv_export",
                    &mut self.export_rig_mode,
                    &mut self.export_cloth,
                    &mut self.export_hair_abc,
                );
            } else if self.loaded.as_ref().is_some_and(Loaded::is_ped_piece) {
                rig_mode_combo_ui(ui, "mv_standalone_rig_mode", &mut self.export_rig_mode);
                if self.loaded.as_ref().is_some_and(|l| !l.standalone_hair.is_empty()) {
                    ui.checkbox(&mut self.export_hair_abc, "+Hair .abc")
                        .on_hover_text("Export with `--hair-abc`: also write companion `.hair.abc` UE5 / MetaHuman Groom v1.5 Alembic alongside `.hair.glb` for this garment's fur.");
                }
            }
        });
        if self.status.starts_with("error:") {
            ui.colored_label(
                egui::Color32::from_rgb(245, 130, 110),
                egui::RichText::new(&self.status).small(),
            );
        } else {
            ui.label(egui::RichText::new(&self.status).small());
        }
        ui.separator();

        let panel_max = side_panel_max_width(ui.available_width());
        if self.show_picker {
            // the game's display names for the list, once the vehicle data is read
            if !self.picker.has_friendly() {
                if let Some(db) = self.vehicles.get(&self.game, &self.work, &ctx) {
                    self.picker.set_friendly(Arc::new(db.iter().filter_map(|(k, v)| v.display.clone().map(|d| (k.clone(), d))).collect()));
                }
            }
            let ws = Workspace::new(&self.game, &self.work);
            let idx = self.indexes.clone();
            let current = if self.query.contains('@') {
                Some(self.query.trim().to_string())
            } else {
                None
            };
            let mut want = None;
            egui::Panel::left("model_picker")
                .resizable(true)
                .default_size(300.0)
                .size_range(200.0..=panel_max)
                .show(ui, |ui| {
                    let w = ui.available_width();
                    ui.set_min_width(w);
                    ui.set_max_width(w);
                    want = self.picker.ui(ui, ws, idx, current.as_deref());
                });
            if let Some(id) = want {
                self.open(&id, 0, &ctx);
            }
        }
        egui::Panel::right("model_side")
            .resizable(true)
            .default_size(330.0)
            .size_range(200.0..=panel_max)
            .show(ui, |ui| {
                let w = ui.available_width();
                ui.set_min_width(w);
                ui.set_max_width(w);
                egui::ScrollArea::both()
                    .id_salt("model_side_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(w);
                        self.side_ui(ui, rs);
                    });
            });

        // viewport
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
        // the Liveries panel's tools take a click or drag on the model first
        if !self.livery_pointer(ui, &resp, rect) {
            self.cam.handle(ui, &resp);
        }
        if resp.double_clicked() {
            if let Some(g) = &self.gpu {
                self.cam.fly = false;
                self.cam.frame_bbox(g.bbox[0], g.bbox[1]);
                // framed on the stored pose: the walked distance is added again
                self.ped_clip.travel = Vec3::ZERO;
            }
        }
        let ppp = ctx.pixels_per_point();
        let px = [(rect.width() * ppp) as u32, (rect.height() * ppp) as u32];
        self.size = px;
        self.update_wheels(rs, &ctx);
        // the Liveries panel floats over the view
        if self.is_vehicle() {
            let cache = self.cache_dir();
            let export = self.vehicle_export_choice();
            let vwraps: Vec<sixng_core::vehstickers::WrapSpec> = self
                .vehicles
                .loaded()
                .and_then(|db| {
                    let key = self.loaded.as_ref().map(|l| crate::vehicle_db::model_key(&l.source))?;
                    crate::vehicle_db::find(&db, &key).map(|v| v.wraps.clone())
                })
                .unwrap_or_default();
            let env = crate::livery_ui::Env { game: &self.game, work: &self.work, cache: &cache, config: self.veh_cfg, export, skin: &[], wraps: &vwraps };
            self.livery.panel(&ctx, rect, &env);
        }
        self.sync_livery(rs);
        self.sync_plate_and_tint(rs, &ctx);
        if self.rotor_speed > 0.0 && self.air.iter().any(|p| p.kind == AirKind::Spin) {
            // slow enough to see the blades below half speed; the blurred
            // set turns slowly, as a blur does
            let rate = if self.rotor_speed < 0.5 { 2.0 + self.rotor_speed * 20.0 } else { 3.0 + self.rotor_speed * 4.0 };
            self.rotor_angle = (self.rotor_angle + ctx.input(|i| i.stable_dt).min(0.1) * rate) % std::f32::consts::TAU;
            ctx.request_repaint();
        }
        self.update_ped_clip(&ctx);
        let (globals, mut skin) = self.joint_mats();
        // Lit lamps: the light of each lamp bone rides in the bottom row of
        // its joint matrix (see the shader). Not in a Metal 4 build.
        if self.siren_dirty {
            self.siren_dirty = false;
            self.sirens = match (&self.loaded, &self.veh_lights) {
                (Some(l), Some(v)) => find_sirens(&l.model, v, &self.cfg_patterns),
                _ => Vec::new(),
            };
            self.lamp_rgb = match (&self.loaded, &self.veh_lights) {
                (Some(l), Some(v)) => l.model.joints.iter().map(|j| lamp_colour(v, &j.name)).collect(),
                _ => Vec::new(),
            };
            if self.sirens.is_empty() {
                self.siren_sound.want = 0;
            }
            let veh_key = self.loaded.as_ref().map(|l| crate::vehicle_db::model_key(&l.source)).unwrap_or_default();
            self.horn_sound.set_model(&veh_key);
            // kept while nothing is known yet (a pattern asked for on the command line)
            if !self.sirens.is_empty() {
                self.siren = self.siren.min(self.sirens.len());
            }
        }
        let mut lamp_emitters: Vec<ActiveLampEmitter> = Vec::new();
        if (self.has_lamps || !self.sirens.is_empty()) && !crate::METAL4_BUILD {
            let t = ctx.input(|i| i.time);
            if let Some(l) = &self.loaded {
                for (i, (j, m)) in l.model.joints.iter().zip(skin.iter_mut()).enumerate() {
                    if let Some(mut c) = self.lamps.light(&j.name, t) {
                        // the lamp's own colour from the vehicle data, at
                        // the brightness of its kind
                        if let Some(rgb) = self.lamp_rgb.get(i).copied().flatten() {
                            let k = c[0].max(c[1]).max(c[2]);
                            c = [rgb[0] * k, rgb[1] * k, rgb[2] * k];
                        }
                        m.x_axis.w = c[0];
                        m.y_axis.w = c[1];
                        m.z_axis.w = c[2];
                        if let (Some(kind), Some(g)) = (self.lamps.kind(&j.name), globals.get(i)) {
                            lamp_emitters.push(ActiveLampEmitter {
                                kind,
                                name: j.name.to_ascii_lowercase(),
                                pos: g.w_axis.truncate(),
                                rgb: c,
                            });
                        }
                    }
                }
            }
            let siren = self.siren.checked_sub(1).and_then(|i| self.sirens.get(i));
            if let Some(s) = siren {
                let anim = s.texture.and_then(|id| {
                    let cached = self.light_anims.lock().unwrap().get(&id).cloned();
                    match cached {
                        Some(entry) => {
                            self.light_anims_loading.remove(&id);
                            entry
                        }
                        None => {
                            if !self.game.is_empty() && self.light_anims_loading.insert(id) {
                                let game = PathBuf::from(&self.game);
                                let cache = self.light_anims.clone();
                                let ctx = ctx.clone();
                                std::thread::spawn(move || {
                                    let tex = sixng_core::vehlights::load_anim_tex(&game, id).map(Arc::new);
                                    cache.lock().unwrap().insert(id, tex);
                                    ctx.request_repaint();
                                });
                            }
                            None
                        }
                    }
                });
                for (ji, steps, col) in &s.lamps {
                    let rgb = match &anim {
                        Some(tex) => tex.sample_steps(steps, t, s.speed),
                        None => {
                            let k = steps.iter().map(|(o, ty)| flash(*ty, t * s.speed as f64 - *o as f64)).fold(0.0, f32::max);
                            [k, k, k]
                        }
                    };
                    if let (true, Some(m)) = (rgb[0].max(rgb[1]).max(rgb[2]) > 0.0, skin.get_mut(*ji)) {
                        let out_rgb = [col[0] * rgb[0], col[1] * rgb[1], col[2] * rgb[2]];
                        m.x_axis.w = out_rgb[0];
                        m.y_axis.w = out_rgb[1];
                        m.z_axis.w = out_rgb[2];
                        if let Some(g) = globals.get(*ji) {
                            let name = self
                                .loaded
                                .as_ref()
                                .and_then(|l| l.model.joints.get(*ji))
                                .map(|j| j.name.to_ascii_lowercase())
                                .unwrap_or_default();
                            lamp_emitters.push(ActiveLampEmitter {
                                kind: u8::MAX,
                                name,
                                pos: g.w_axis.truncate(),
                                rgb: out_rgb,
                            });
                        }
                    }
                }
            }
            if self.lamps.left || self.lamps.right || self.lamps.hazard {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
            if siren.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
        }
        let show_wheels = self.wheels_on && !self.veh_no_wheels && !self.mounts().is_empty();
        // a soft shadow on the ground the grid lies on, under the model
        // (not under big pieces of scenery, which bring their own ground)
        let ground = self.loaded.as_ref().and_then(|l| {
            let mut lo = Vec3::from(l.model.bbox[0]);
            let hi = Vec3::from(l.model.bbox[1]);
            lo.y = self.ground_y(lo.y);
            let size = hi - lo;
            (size.x.max(size.z) <= 40.0 && size.min_element() > 0.0).then(|| crate::render3d::GroundShadow {
                centre: Vec3::new((lo.x + hi.x) * 0.5, lo.y, (lo.z + hi.z) * 0.5) + Vec3::new(self.ped_clip.travel.x, 0.0, self.ped_clip.travel.z),
                half: [size.x * 0.5, size.z * 0.5],
                height: size.y,
            })
        });
        let (under, top) = self.lines(&globals);
        let settled = self.idle_for_shot();
        let veh_light_ref = (!lamp_emitters.is_empty()).then(|| {
            let veh_ctr = self
                .loaded
                .as_ref()
                .map(|l| (Vec3::from(l.model.bbox[0]) + Vec3::from(l.model.bbox[1])) * 0.5)
                .unwrap_or(Vec3::ZERO);
            let ground_y = ground.map_or(
                self.loaded.as_ref().map_or(0.0, |l| self.ground_y(l.model.bbox[0][1])),
                |g| g.centre.y,
            );
            (veh_ctr, ground_y)
        });
        let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
        if let Some(g) = &self.gpu {
            if !skin.is_empty() {
                ren.set_joints(rs, g, &skin);
            }
        }
        if let Some((veh_ctr, ground_y)) = veh_light_ref {
            let (gpu_lights, glows) = build_vehicle_lights(&lamp_emitters, veh_ctr, ground_y);
            if !gpu_lights.is_empty() {
                let (packed, grid) = crate::lights::pack(veh_ctr, &gpu_lights);
                ren.set_lights(&rs.queue, &packed, &grid);
            } else {
                ren.set_lights(&rs.queue, &[], &[]);
            }
            ren.glows = glows;
            self.veh_lights_active = true;
        } else if self.veh_lights_active {
            ren.set_lights(&rs.queue, &[], &[]);
            ren.glows.clear();
            self.veh_lights_active = false;
        }
        // face expression: combine manual Face panel weights with any active
        // clip's morph-weight animation (e.g. facial clips solved via FaceSolver
        // or exported GLBs with morph weight tracks) and rebuild when changed
        let mut effective_expr: Vec<(String, f32)> = self.expr.clone();
        if let Some(l) = &self.loaded {
            let mut clip_morphs: Vec<(String, f32)> = Vec::new();
            if self.roof_anim.0 == l.model.path {
                for (a, &pos) in self.clips.iter().zip(&self.clip_pos).filter(|(_, p)| **p > 0.0) {
                    let t = pos * a.duration;
                    for ma in &a.morphs {
                        ma.sample(t, &mut clip_morphs);
                        if !clip_morphs.is_empty() {
                            let by_name: std::collections::HashMap<&str, f32> = clip_morphs.iter().map(|(n, w)| (n.as_str(), *w)).collect();
                            let by_idx: std::collections::HashMap<usize, f32> = clip_morphs
                                .iter()
                                .filter_map(|(n, w)| sixng_core::facegraph::morph_index(n).map(|i| (i, *w)))
                                .collect();
                            for (name, w) in &mut effective_expr {
                                if let Some(&cw) = by_name
                                    .get(name.as_str())
                                    .or_else(|| sixng_core::facegraph::morph_index(name).and_then(|i| by_idx.get(&i)))
                                {
                                    *w += cw;
                                }
                            }
                        }
                    }
                }
            }
            if let (true, Some(a)) = (l.takes_clips(), &self.ped_clip.anim) {
                let t = self.ped_clip.pos * a.duration;
                for ma in &a.morphs {
                    ma.sample(t, &mut clip_morphs);
                    if !clip_morphs.is_empty() {
                        let by_name: std::collections::HashMap<&str, f32> = clip_morphs.iter().map(|(n, w)| (n.as_str(), *w)).collect();
                        let by_idx: std::collections::HashMap<usize, f32> = clip_morphs
                            .iter()
                            .filter_map(|(n, w)| sixng_core::facegraph::morph_index(n).map(|i| (i, *w)))
                            .collect();
                        for (name, w) in &mut effective_expr {
                            if let Some(&cw) = by_name
                                .get(name.as_str())
                                .or_else(|| sixng_core::facegraph::morph_index(name).and_then(|i| by_idx.get(&i)))
                            {
                                *w += cw;
                            }
                        }
                    }
                }
            }
        }
        let weights: Vec<f32> = effective_expr.iter().map(|e| e.1).collect();
        let expr_changed = weights != self.expr_shown;
        if expr_changed {
            if let (Some(l), Some(g)) = (&self.loaded, &self.gpu) {
                for (k, me) in l.model.meshes.iter().enumerate().filter(|m| !m.1.morphs.is_empty()) {
                    ren.write_vertices(rs, g, k, &morph_vertices(me, &effective_expr));
                }
            }
            self.expr_shown = weights;
        }
        self.update_hair(rs, &ctx);
        let viewer_sky = self.viewer_sky();
        let ren = self.renderer.get_or_insert_with(|| Renderer3D::new_viewer(rs));
        let is_char = self.loaded.as_ref().is_some_and(|l| l.look.is_some());
        let char_head = self.loaded.as_ref().filter(|l| l.look.is_some()).map(|l| {
            let head_idx = l.model.joints.iter().position(|j| j.name == "SKEL_Head");
            let head = head_idx.and_then(|i| skin.get(i)).copied().unwrap_or(Mat4::IDENTITY);
            let shaped = l.model.extras["head_shape"].as_array().filter(|a| a.len() == 16).map(|a| {
                let mut c = [0f32; 16];
                c.iter_mut().zip(a).for_each(|(c, v)| *c = v.as_f64().unwrap_or(0.0) as f32);
                Mat4::from_cols_array(&c)
            });
            (head_idx, shaped.map_or(head, |s| head * s))
        });
        let has_live_sims = self.hair.physics_on
            && self.hair.show
            && !self.hair.gpu.is_empty()
            && self.hair.sims.iter().any(|s| s.is_some());
        if (expr_changed || self.hair.facial_expr_dirty) && !self.hair.facial_binds.is_empty() {
            let any_nonzero = effective_expr.iter().any(|(_, w)| w.abs() > 1e-6);
            if !any_nonzero {
                for (i, bind_opt) in self.hair.facial_binds.iter_mut().enumerate() {
                    if let (Some(bind), Some(g)) = (bind_opt.as_mut(), self.hair.gpu.get(i)) {
                        if bind.dirty && !(has_live_sims && self.hair.sims.get(i).is_some_and(|s| s.is_some())) {
                            ren.write_vertices(rs, g, 0, &bind.base_verts);
                            bind.dirty = false;
                        }
                    }
                }
            } else if let Some(l) = &self.loaded {
                let mut morphed_cache: HashMap<usize, Vec<glb::Vertex>> = HashMap::new();
                for (i, bind_opt) in self.hair.facial_binds.iter_mut().enumerate() {
                    if has_live_sims && self.hair.sims.get(i).is_some_and(|s| s.is_some()) {
                        continue;
                    }
                    let (Some(bind), Some(g)) = (bind_opt.as_mut(), self.hair.gpu.get(i)) else { continue };
                    let Some(head_me) = l.model.meshes.get(bind.head_mesh) else { continue };
                    let morphed = morphed_cache
                        .entry(bind.head_mesh)
                        .or_insert_with(|| morph_vertices(head_me, &effective_expr));
                    let verts = bind.apply(morphed);
                    ren.write_vertices(rs, g, 0, verts);
                    bind.dirty = true;
                }
            }
            self.hair.facial_expr_dirty = false;
        }
        if has_live_sims {
            let n_joints = self.loaded.as_ref().map_or(skin.len(), |l| l.model.joints.len()).max(skin.len()).max(1);
            let mut skin_for_hair: Vec<Mat4> = if skin.is_empty() {
                vec![Mat4::IDENTITY; n_joints]
            } else {
                let mut v = skin.clone();
                if v.len() < n_joints {
                    v.resize(n_joints, Mat4::IDENTITY);
                }
                v
            };
            if let Some((Some(hi), head)) = char_head {
                if hi < skin_for_hair.len() {
                    skin_for_hair[hi] = head;
                }
            }
            let skin_rage = sixng_core::hairsim::yup_skins_to_rage(&skin_for_hair);
            let bound_mod = self.hair.tables.as_deref().and_then(|t| {
                self.loaded
                    .as_ref()
                    .and_then(|l| l.hair_picks().iter().find_map(|h| sixng_core::hairtables::resolve_bound_modifier(t, &h.placeholder)))
            });
            let at_bind = skin_rage.iter().all(|m| m.abs_diff_eq(Mat4::IDENTITY, 1e-4));
            let live_col = if at_bind && bound_mod.is_none() && self.hair.collide.is_some() {
                None
            } else {
                self.hair.bounds.as_ref().map(|b| b.evaluate_with_modifier(&skin_rage, bound_mod))
            };
            let col_ref = live_col.as_ref().or(self.hair.collide.as_deref());
            let base_cfg = sixng_core::hairsim::HairSimConfig {
                context: self.hair.physics_context,
                wind_speed: self.hair.wind_speed,
                wind_yaw_deg: self.hair.wind_yaw_deg,
                turbulence: self.hair.turbulence,
                turntable_yaw_rate: self.hair.turntable_spin,
                ..Default::default()
            };

            // Deterministic CLI mode (`--hair-sim-steps N`): advance in fixed 1/60s steps
            // up to N total, then hold so screenshot accumulation settles cleanly.
            let (step_count, step_dt) = if self.hair.sim_steps_target > 0 {
                let rem = self.hair.sim_steps_target.saturating_sub(self.hair.sim_steps_done);
                let batch = rem.min(10);
                self.hair.sim_steps_done += batch;
                (batch, 1.0 / 60.0)
            } else {
                let dt = self.hair.last_step.map_or(1.0 / 60.0, |t| t.elapsed().as_secs_f32()).clamp(1.0 / 240.0, 1.0 / 20.0);
                self.hair.last_step = Some(std::time::Instant::now());
                (1, dt)
            };
            let do_reset = std::mem::take(&mut self.hair.physics_reset);
            let id_skin: Vec<Mat4> = if self.hair.rig.is_some() && !skin.is_empty() {
                vec![Mat4::IDENTITY; skin.len()]
            } else {
                Vec::new()
            };
            let mut any_awake = false;
            for (gi, (g, piece_opt)) in self.hair.gpu.iter_mut().zip(self.hair.sims.iter_mut()).enumerate() {
                let skinned_rig = self.hair.gpu_skinned.get(gi).copied().unwrap_or(false);
                if let Some(p) = piece_opt {
                    let cfg = base_cfg.for_groom(self.hair.tables.as_deref(), p.sim.context_preset, p.sim.is_animal);
                    if do_reset {
                        p.sim.reset(&skin_rage);
                    }
                    let mut changed = do_reset || !p.dirty_gpu;
                    for _ in 0..step_count {
                        changed |= p.sim.step(step_dt, &skin_rage, col_ref, &cfg);
                    }
                    if changed {
                        let wetness = match cfg.context {
                            sixng_core::hairsim::HairContextKind::Wet => 1.0,
                            sixng_core::hairsim::HairContextKind::UnderWater => 0.85,
                            _ => 0.0,
                        };
                        p.sim.deform_coat_centrelines_styled(&p.deform, &cfg.setup, &mut p.centrelines);
                        p.apply_centrelines(wetness);
                        ren.write_vertices(rs, g, 0, &p.out_verts);
                        p.dirty_gpu = true;
                    }
                    if is_char && !skinned_rig {
                        ren.set_instances(rs, g, &[crate::render3d::Instance::new(Mat4::IDENTITY, false)]);
                    } else if !id_skin.is_empty() && crate::render3d::joints_fit(g.joints_buf.size(), id_skin.len()) {
                        ren.set_joints(rs, g, &id_skin);
                    }
                    if !p.sim.sleeping && (self.hair.sim_steps_target == 0 || self.hair.sim_steps_done < self.hair.sim_steps_target) {
                        any_awake = true;
                    }
                } else if skinned_rig && self.hair.rig.is_some() && !skin.is_empty() && crate::render3d::joints_fit(g.joints_buf.size(), skin.len()) {
                    ren.set_joints(rs, g, &skin);
                } else if !skinned_rig {
                    if let Some((_, head)) = char_head {
                        ren.set_instances(rs, g, &[crate::render3d::Instance::new(head, false)]);
                    }
                }
            }
            self.hair.physics_was_on = true;
            self.hair_head.invalidate();
            if any_awake {
                ctx.request_repaint();
            }
        } else {
            if self.hair.physics_was_on {
                for (g, piece_opt) in self.hair.gpu.iter_mut().zip(self.hair.sims.iter_mut()) {
                    if let Some(p) = piece_opt {
                        if p.dirty_gpu {
                            ren.write_vertices(rs, g, 0, &p.base_verts);
                            p.dirty_gpu = false;
                        }
                    }
                }
                self.hair.physics_was_on = false;
                self.hair.last_step = None;
                self.hair.facial_expr_dirty = true;
                self.hair_head.invalidate();
            }
            // animal fur and clothing-with-fur grooms are bound to the full skeleton
            // and take the same joint matrices; right after a switch from a character,
            // `hair.gpu` may still hold one-matrix buffers until reloaded, so check `joints_fit`.
            if self.hair.rig.is_some() && !skin.is_empty() {
                for (gi, g) in self.hair.gpu.iter().enumerate() {
                    if self.hair.gpu_skinned.get(gi).copied().unwrap_or(false)
                        && crate::render3d::joints_fit(g.joints_buf.size(), skin.len())
                    {
                        ren.set_joints(rs, g, &skin);
                    }
                }
            }
            // a character's head/facial hair (brows, lashes, beard, scalp) rides on
            // the head bone, scaled by `head_shape`; full-rig garment fur stays at IDENTITY.
            if let Some((_, head)) = char_head {
                if self.hair_head.needs_apply(head, self.hair.gpu.len()) {
                    for (gi, g) in self.hair.gpu.iter_mut().enumerate() {
                        if !self.hair.gpu_skinned.get(gi).copied().unwrap_or(false) {
                            ren.set_instances(rs, g, &[crate::render3d::Instance::new(head, false)]);
                        }
                    }
                    self.hair_head.mark_applied(head, self.hair.gpu.len());
                }
            }
        }
        let mut models: Vec<&GpuModel> = self.gpu.iter().collect();
        if show_wheels {
            models.extend(self.wheels.iter());
            models.extend(self.brakes.iter().map(|b| &b.2));
        }
        if self.hair.show {
            models.extend(self.hair.gpu.iter());
        }
        ren.decal_bias = self.decal_bias;
        ren.ground = ground;
        // a still view settles into the mean of many dither patterns (SIXNG_ACCUM=0: each frame on its own)
        ren.accumulate = std::env::var("SIXNG_ACCUM").map_or(true, |v| v != "0");
        ren.rt_shadows = self.rt_lighting;
        ren.sky = viewer_sky;
        ren.set_frame_gen_mode(self.frame_gen);
        let tid = ren.render(rs, px, &self.cam, &self.look, &models, &under, &top);
        if ren.accumulating() || ren.frame_gen_needs_present() {
            ctx.request_repaint();
        }
        ui.painter().image(
            tid,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        // Never leave the 3D viewport silently blank when loading, failed, or empty.
        if self.gpu.is_none() && rect.width() > 140.0 && rect.height() > 80.0 {
            let (title, detail, accent) = if self.loading {
                let q = self.query.trim();
                (
                    "Loading model…".to_string(),
                    if q.is_empty() {
                        String::new()
                    } else {
                        q.to_string()
                    },
                    egui::Color32::from_gray(230),
                )
            } else if self.status.starts_with("error:") {
                (
                    "Could not load model".to_string(),
                    format!(
                        "{}\n\nCheck Settings → Game folder / Work folder and ensure the archives are indexed.",
                        self.status
                    ),
                    egui::Color32::from_rgb(245, 130, 110),
                )
            } else if self.loaded.is_none() {
                (
                    "No model loaded".to_string(),
                    "Pick a model from the list on the left, or drop a .glb file here.".to_string(),
                    egui::Color32::from_gray(215),
                )
            } else {
                (String::new(), String::new(), egui::Color32::TRANSPARENT)
            };
            if !title.is_empty() {
                let max_w = (rect.width() - 48.0).clamp(160.0, 560.0);
                let title_galley = ui.painter().layout(
                    title,
                    egui::FontId::proportional(16.0),
                    accent,
                    max_w,
                );
                let detail_galley = if detail.is_empty() {
                    None
                } else {
                    Some(ui.painter().layout(
                        detail,
                        egui::FontId::proportional(12.5),
                        egui::Color32::from_gray(210),
                        max_w,
                    ))
                };
                let pad = egui::vec2(18.0, 14.0);
                let gap = if detail_galley.is_some() { 6.0 } else { 0.0 };
                let box_w = title_galley
                    .size()
                    .x
                    .max(detail_galley.as_ref().map_or(0.0, |g| g.size().x))
                    + pad.x * 2.0;
                let box_h = title_galley.size().y
                    + gap
                    + detail_galley.as_ref().map_or(0.0, |g| g.size().y)
                    + pad.y * 2.0;
                let card = egui::Rect::from_center_size(rect.center(), egui::vec2(box_w, box_h));
                ui.painter()
                    .rect_filled(card, 8.0, egui::Color32::from_black_alpha(175));
                ui.painter().rect_stroke(
                    card,
                    8.0,
                    egui::Stroke::new(1.0, egui::Color32::from_white_alpha(40)),
                    egui::StrokeKind::Inside,
                );
                let mut y = card.min.y + pad.y;
                ui.painter().galley(
                    egui::pos2(card.center().x - title_galley.size().x * 0.5, y),
                    title_galley.clone(),
                    accent,
                );
                if let Some(dg) = detail_galley {
                    y += title_galley.size().y + gap;
                    ui.painter().galley(
                        egui::pos2(card.center().x - dg.size().x * 0.5, y),
                        dg,
                        egui::Color32::from_gray(210),
                    );
                }
            }
        }
        // joint labels
        if self.show_skeleton && self.joint_labels {
            if let Some(l) = &self.loaded {
                for (i, j) in l.model.joints.iter().enumerate() {
                    let n = j.name.to_lowercase();
                    let important = n.starts_with("wheel")
                        || n.starts_with("door")
                        || n.starts_with("bonnet")
                        || n.starts_with("boot")
                        || n == "chassis"
                        || l.model.joints.len() < 40;
                    if !important {
                        continue;
                    }
                    if let Some(p) =
                        Renderer3D::project(&self.cam, rect.size(), globals[i].w_axis.truncate())
                    {
                        ui.painter().text(
                            rect.min + p.to_vec2(),
                            egui::Align2::LEFT_BOTTOM,
                            &j.name,
                            egui::FontId::proportional(11.0),
                            egui::Color32::from_rgb(255, 230, 120),
                        );
                    }
                }
            }
        }
        // legend for the gap view
        if self.look.mode == 5 {
            let p = rect.left_bottom() + egui::vec2(10.0, -70.0);
            for (k, (c, t)) in [
                (egui::Color32::from_rgb(60, 200, 90), "ok (full mip chain)"),
                (
                    egui::Color32::from_rgb(240, 190, 40),
                    "lowmip (top mips in BCPack)",
                ),
                (
                    egui::Color32::from_rgb(230, 50, 50),
                    "flat (no decodable mip)",
                ),
            ]
            .iter()
            .enumerate()
            {
                let y = p.y + k as f32 * 18.0;
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(egui::pos2(p.x, y), egui::vec2(12.0, 12.0)),
                    2.0,
                    *c,
                );
                ui.painter().text(
                    egui::pos2(p.x + 18.0, y),
                    egui::Align2::LEFT_TOP,
                    *t,
                    egui::FontId::proportional(12.0),
                    egui::Color32::WHITE,
                );
            }
        }
        ui.painter().text(
            rect.right_bottom() + egui::vec2(-8.0, -6.0),
            egui::Align2::RIGHT_BOTTOM,
            if self.cam.fly {
                "fly: WASD/QE, Shift fast, drag look"
            } else {
                "orbit: drag · pan: right drag · zoom: wheel · 1–6/F/0: camera · [/]/R: browse · drop .glb"
            },
            egui::FontId::proportional(11.0),
            egui::Color32::from_white_alpha(160),
        );

        // screenshots (UI button and --screenshot automation)
        if self.gpu.is_some()
            || self.loaded.is_none()
                && !self.loading
                && self.auto.screenshot.is_some()
                && self.auto.frames > 30
        {
            self.frames_since_load += 1;
        }
        if let Some(path) = self.auto.screenshot.clone() {
            self.auto.frames += 1;
            // The fallback after 600 frames must not fire while a vehicle's
            // data, wheels or brakes are still loading (a first export of
            // the wheel models takes longer than 600 frames, and the shot
            // then showed the car without wheels); 180 s is the last resort.
            let busy = self.wheel_loading || self.brake_loading || matches!(&*self.vehicles.state.lock().unwrap(), crate::vehicle_db::State::Loading(_));
            let ready = (self.gpu.is_some() && !self.loading && self.frames_since_load >= 3 && settled)
                || (!self.loading && !self.hair.fitting && !self.auto.find_hair && !self.auto.export_hair && self.hair.settled() && self.auto.frames > 600 && !self.livery.ed.busy() && (!busy || ctx.input(|i| i.time) > 180.0));
            // SIXNG_SHOT_FRAMES=<n> (up to 64): the screenshot is the mean of n frames, each with another strand
            // dither pattern (the game averages its per-frame dither over time)
            let frames = std::env::var("SIXNG_SHOT_FRAMES").ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(1).clamp(1, 64);
            let mut averaged = None;
            // a plain shot waits for the still-camera mean and any pending real
            // frame-gen follow-up to settle
            let ready = ready && (frames > 1 || !ren.accumulating()) && !ren.frame_gen_needs_present();
            let ready = ready && (frames == 1 || match ren.read_back(rs) {
                Some((w, h, px)) => {
                    if self.shot_acc.1.len() != px.len() {
                        self.shot_acc = (0, vec![0.0; px.len()]);
                    }
                    for (i, (a, p)) in self.shot_acc.1.iter_mut().zip(&px).enumerate() {
                        let x = *p as f32 / 255.0;
                        *a += if i % 4 == 3 { x } else { x.powf(2.2) };
                    }
                    self.shot_acc.0 += 1;
                    ren.dither_frame = self.shot_acc.0 as f32;
                    if self.shot_acc.0 >= frames {
                        let n = self.shot_acc.0 as f32;
                        averaged = Some((w, h, self.shot_acc.1.iter().enumerate().map(|(i, a)| { let x = a / n; ((if i % 4 == 3 { x } else { x.powf(1.0 / 2.2) }) * 255.0 + 0.5) as u8 }).collect::<Vec<u8>>()));
                        self.shot_acc = (0, Vec::new());
                        ren.dither_frame = 0.0;
                        true
                    } else {
                        ctx.request_repaint();
                        false
                    }
                }
                None => true,
            });
            if ready {
                if let Some((w, h, px)) = averaged.or_else(|| ren.read_back(rs)) {
                    match render3d::save_png(&path, w, h, &px) {
                        Ok(()) => self.last_shot = Some(format!("saved {}", path.display())),
                        Err(e) => self.last_shot = Some(format!("screenshot failed: {e}")),
                    }
                }
                self.auto.screenshot = None;
                // full window (UI included) next to it
                let ui_path = path.with_file_name(format!(
                    "{}_ui.png",
                    path.file_stem().unwrap_or_default().to_string_lossy()
                ));
                self.auto.ui_shot = Some(ui_path);
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            ctx.request_repaint();
        }
        if let Some(p) = self.auto.ui_shot.clone() {
            let shot = ctx.input(|i| {
                i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(img) = shot {
                let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                let _ = render3d::save_png(&p, img.size[0] as u32, img.size[1] as u32, &rgba);
                self.auto.ui_shot = None;
                if self.auto.exit {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            ctx.request_repaint();
        }
        if self.auto.then.is_some() && self.gpu.is_some() && !self.loading && self.frames_since_load >= 3 {
            let q = self.auto.then.take().unwrap();
            self.open(&q, 0, &ctx);
        }
        if self.loading || resp.dragged() || self.cam.fly || self.auto.then.is_some() {
            ctx.request_repaint();
        }
    }

    /// Controls that apply to the loaded model (none when nothing is loaded).
    fn caps(&mut self) -> Caps {
        let Some(l) = &self.loaded else {
            return Caps::default();
        };
        if !matches!(&self.caps, Some((p, t, _)) if *p == l.model.path && *t == l.model.triangles) {
            self.caps = Some((l.model.path.clone(), l.model.triangles, Caps::of(l)));
        }
        self.caps.as_ref().unwrap().2
    }

    /// Weather choice for the game's time-of-day lighting. Returns true when
    /// the light should be set again (weather picked, or the table arrived).
    fn weather_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let state = daylight_table(&self.game, &self.work, !self.weather.is_empty());
        let label = |id: &str| {
            sixng_core::daylight::WEATHERS.iter().find(|w| w.0 == id).map(|w| w.2).unwrap_or("viewer default")
        };
        let mut changed = false;
        egui::ComboBox::from_label("weather")
            .selected_text(label(&self.weather))
            .show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut self.weather, String::new(), "viewer default").on_hover_text("The viewer's own fixed light set-up").changed();
                for (id, _, l) in sixng_core::daylight::WEATHERS {
                    changed |= ui.selectable_value(&mut self.weather, id.to_string(), l).changed();
                }
            })
            .response
            .on_hover_text("Light the model as the game does for this weather at the chosen hour: sun or moon direction, sun colour and strength, sky tint and ambient from the game's timecycle (needs common.rpf indexed)");
        if self.weather.is_empty() {
            return changed;
        }
        match state {
            DaylightState::Loading => {
                ui.label("reading the game's timecycle…");
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                self.daylight_applied = false;
            }
            DaylightState::Failed(e) => {
                ui.colored_label(egui::Color32::from_rgb(220, 140, 60), format!("no timecycle data, viewer light kept: {e}"));
            }
            DaylightState::Ready(t) => {
                if let Some(w) = t.weather(&self.weather) {
                    let l = sixng_core::daylight::light(&t, w, self.tod);
                    ui.label(format!(
                        "{} {:.0}°, light ×{:.2} (cycle ×{:.2}), ambient ×{:.2} (cycle ×{:.2}), clouds {:.0}%",
                        if l.moon { "moon" } else { "sun" },
                        if l.moon { l.dir[1].asin().to_degrees() } else { l.sun_elev },
                        l.dir_strength,
                        l.light_dir_mult,
                        l.ambient,
                        l.ambient_sky_intensity,
                        l.cloud_cover * 100.0
                    ));
                }
                if !self.daylight_applied {
                    changed = true;
                }
            }
        }
        changed
    }

    /// Set the light from the hour and weather (the game's lighting when a
    /// weather is picked and its table is loaded, else the viewer's own).
    pub fn apply_light(&mut self) {
        if !self.weather.is_empty() {
            if let DaylightState::Ready(t) = daylight_table(&self.game, &self.work, true) {
                if let Some(w) = t.weather(&self.weather) {
                    self.look.set_game_light(&sixng_core::daylight::light(&t, w, self.tod));
                    self.daylight_applied = true;
                    return;
                }
            }
            self.daylight_applied = false;
        }
        self.look.set_time_of_day(self.tod);
    }

    /// Build the real GTA VI procedural sky & 6-face IBL probe for Model Viewer
    /// when `game_sky` is active (or a game weather is selected).
    fn viewer_sky(&self) -> Option<crate::atmo::Sky> {
        if !self.game_sky && self.weather.is_empty() {
            return None;
        }
        let base = if !self.weather.is_empty() {
            match daylight_table(&self.game, &self.work, true) {
                DaylightState::Ready(t) => t
                    .weather(&self.weather)
                    .map(|w| crate::atmo::Sky::from_timecycle(&t, w, self.tod))
                    .unwrap_or_else(|| crate::atmo::Sky::fallback(self.tod)),
                _ => crate::atmo::Sky::fallback(self.tod),
            }
        } else {
            crate::atmo::Sky::fallback(self.tod)
        };
        let turned = base.with_turn(self.look.sun_turn);
        let target_amb = if turned.key_is_moon {
            // Night scenes already carry higher viewer ambient (~1.5-2.0) and
            // exposure (~2.5-4.0), so keep sky-dome IBL scale moody rather than
            // blowing out chrome/glass reflections at midnight.
            0.028
        } else {
            (0.22 + 0.45 * turned.key_dir.y.max(0.0).sqrt()).clamp(0.16, 0.68)
        };
        Some(turned.for_viewer(target_amb))
    }

    /// Apply one of the built-in Studio / retail timecycle lighting presets.
    pub fn apply_lighting_preset(&mut self, preset: &LightingPreset) {
        self.weather = preset.weather.to_string();
        self.tod = preset.tod;
        self.game_sky = preset.game_sky;
        self.look.wet = preset.wet;
        self.look.bloom = preset.bloom;
        self.daylight_applied = false;
        self.apply_light();
        self.look.turn_sun(preset.sun_turn);
    }

    fn side_ui(&mut self, ui: &mut egui::Ui, rs: &egui_wgpu::RenderState) {
        let caps = self.caps();
        let seen = HEAD_SKIN_SEEN.lock().unwrap().clone();
        if let Some((i, n, src)) = seen.filter(|_| !self.loading) {
            ui.heading("Head skin");
            let mut step = None;
            ui.horizontal(|ui| {
                if ui.button("◀").on_hover_text("Previous face").clicked() {
                    step = Some((i + n - 1) % n);
                }
                ui.label(format!("{} / {n}", i + 1));
                if ui.button("▶").on_hover_text("Next face").clicked() {
                    step = Some((i + 1) % n);
                }
            });
            ui.label(if src == "linked" {
                "faces the game links to this head"
            } else if src == "character" {
                "the face of this character's other head"
            } else {
                "automatic: faces of the same sex, body type and ethnicity"
            });
            if let Some(k) = step {
                HEAD_SKIN.store(k, std::sync::atomic::Ordering::Relaxed);
                let lod = self
                    .loaded
                    .as_ref()
                    .and_then(|l| lod_level(&l.lods[l.lod]))
                    .unwrap_or(0);
                let q = self.query.clone();
                self.keep_cam_once = true;
                self.open(&q, lod, ui.ctx());
            }
            ui.separator();
        }
        let coat_seen = ANIMAL_COAT_SEEN.lock().unwrap().clone();
        if let Some((_, i, n)) = coat_seen.filter(|(_, _, n)| *n > 1 && !self.loading) {
            ui.heading("Coat");
            let mut step = None;
            ui.horizontal(|ui| {
                if ui.button("◀").on_hover_text("Previous coat variation").clicked() {
                    step = Some((i + n - 1) % n);
                }
                ui.label(format!("{} / {n}", i + 1));
                if ui.button("▶").on_hover_text("Next coat variation").clicked() {
                    step = Some((i + 1) % n);
                }
                if i > 0 && ui.button("Reset").on_hover_text("Back to default coat").clicked() {
                    step = Some(0);
                }
            });
            ui.label(egui::RichText::new("material preset coat variations (body, head and fur tint)").weak().small());
            if let Some(k) = step {
                ANIMAL_COAT.store(k, std::sync::atomic::Ordering::Relaxed);
                let lod = self
                    .loaded
                    .as_ref()
                    .and_then(|l| lod_level(&l.lods[l.lod]))
                    .unwrap_or(0);
                let q = self.query.clone();
                self.keep_cam_once = true;
                self.open(&q, lod, ui.ctx());
            }
            ui.separator();
        }
        if !self.expr.is_empty() {
            egui::CollapsingHeader::new("Expression").id_salt("face_expr").show(ui, |ui| {
                ui.label(egui::RichText::new("Shape keys (exported as glTF morph targets): face_* are the face network's expression controls, pose_* the pose correctives garments take from the character's body network (driven by the pose in the game; what drives each one is not decoded).").weak().small());
                ui.horizontal(|ui| {
                    ui.label("filter");
                    ui.text_edit_singleline(&mut self.expr_filter);
                    if ui.button("Reset").on_hover_text("Every control back to 0 (the neutral face).").clicked() {
                        self.expr.iter_mut().for_each(|e| e.1 = 0.0);
                    }
                });
                let f = self.expr_filter.to_ascii_lowercase();
                egui::ScrollArea::vertical().max_height(320.0).id_salt("face_expr_list").show(ui, |ui| {
                    for e in self.expr.iter_mut().filter(|e| e.0.to_ascii_lowercase().contains(&f)) {
                        // pose inputs come from joint rotations and go both ways
                        let lo = if e.0.starts_with("pose_") { -1.0 } else { 0.0 };
                        ui.add(egui::Slider::new(&mut e.1, lo..=1.0).text(e.0.as_str()));
                    }
                });
            });
            ui.separator();
        }
        ui.heading("View");
        egui::ComboBox::from_label("mode")
            .selected_text(MODES[self.look.mode as usize])
            .show_ui(ui, |ui| {
                for (k, m) in MODES.iter().enumerate() {
                    ui.selectable_value(&mut self.look.mode, k as u32, *m);
                }
            });
        if self.look.mode == 4 {
            egui::ComboBox::from_label("slot")
                .selected_text(SLOTS[self.look.slot as usize])
                .show_ui(ui, |ui| {
                    for (k, m) in SLOTS.iter().enumerate() {
                        ui.selectable_value(&mut self.look.slot, k as u32, *m);
                    }
                });
        }
        egui::ComboBox::from_label("packed RMA order")
            .selected_text(RMA_ORDERS[self.look.rma_order as usize])
            .show_ui(ui, |ui| {
                for (k, m) in RMA_ORDERS.iter().enumerate() {
                    ui.selectable_value(&mut self.look.rma_order, k as u32, *m);
                }
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.look.wire, "wireframe");
            if caps.tint {
                ui.checkbox(&mut self.look.tint, "tint").on_hover_text("Multiply the model's tint palette colour into the base colour (the game's per-model colour variation; GLB COLOR_0)");
            }
            ui.checkbox(&mut self.show_normals, "normals");
            if caps.decals {
                ui.checkbox(&mut self.decal_bias, "decal bias").on_hover_text("Draw decal-bucket materials (markings, grime, signage, terrain blend layers) after opaque surfaces with a depth bias, by layer order");
            }
        });
        ui.horizontal(|ui| {
            if caps.joints {
                ui.checkbox(&mut self.show_skeleton, "skeleton");
                ui.checkbox(&mut self.joint_labels, "labels");
            }
            ui.checkbox(&mut self.cam.fly, "fly camera");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Camera:");
            for preset in CameraPreset::ALL {
                if ui
                    .small_button(preset.label())
                    .on_hover_text(format!("{} view (key {})", preset.label(), preset.hotkey_hint()))
                    .clicked()
                {
                    self.cam.apply_preset(preset);
                }
            }
            if ui
                .small_button("Fit")
                .on_hover_text("Frame the model bounds (key F or double-click)")
                .clicked()
            {
                if let Some(g) = &self.gpu {
                    self.cam.fly = false;
                    self.cam.frame_bbox(g.bbox[0], g.bbox[1]);
                    self.ped_clip.travel = Vec3::ZERO;
                }
            }
            if ui
                .small_button("Reset")
                .on_hover_text("Reset to 3/4 view and frame the model (key 0)")
                .clicked()
            {
                let bbox = self.gpu.as_ref().map(|g| g.bbox);
                self.cam.reset_view(bbox);
                self.ped_clip.travel = Vec3::ZERO;
            }
        });
        ui.separator();
        ui.heading("Light");
        ui.horizontal_wrapped(|ui| {
            for preset in LIGHTING_PRESETS {
                let active = self.weather == preset.weather
                    && self.game_sky == preset.game_sky
                    && (self.tod - preset.tod).abs() < 0.25;
                if ui
                    .selectable_label(active, preset.label)
                    .on_hover_text(preset.tip)
                    .clicked()
                {
                    self.apply_lighting_preset(preset);
                }
            }
        });
        let mut relight = ui
            .add(egui::Slider::new(&mut self.tod, 0.0..=24.0).text("time of day (h)"))
            .changed();
        let prev_weather = self.weather.clone();
        relight |= self.weather_ui(ui);
        if self.weather != prev_weather {
            self.game_sky = !self.weather.is_empty();
        }
        if relight {
            self.apply_light();
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.game_sky, "in-game sky & IBL")
                .on_hover_text("Render the game's physical atmosphere sky dome, volumetric clouds, sun/moon discs, and 6-face sky/ground IBL reflections (atmo.rs).");
            if let Some(ren) = &self.renderer {
                if ren.rt_supported() {
                    let (blases, insts, _) = ren.rt_stats();
                    ui.checkbox(&mut self.rt_lighting, "RT shadows & reflections")
                        .on_hover_text(format!(
                            "Hardware ray-traced soft sun shadows, real ground shadows, 3D self-reflection occlusion, and hemisphere AO ({blases} BLAS · {insts} inst)."
                        ));
                }
            }
        });
        let mut turn = self.look.sun_turn;
        if ui
            .add(egui::Slider::new(&mut turn, -180.0..=180.0).suffix("°").text("sun direction"))
            .on_hover_text("Turns the sun (or moon) around the model, at the height the time of day gives it.")
            .changed()
        {
            self.look.turn_sun(turn);
        }
        ui.add(
            egui::Slider::new(&mut self.look.exposure, 0.2..=4.0)
                .logarithmic(true)
                .text("exposure"),
        );
        ui.add(egui::Slider::new(&mut self.look.ambient, 0.0..=2.0).text("sky / ambient"));
        ui.add(egui::Slider::new(&mut self.look.emissive, 0.0..=12.0).text("emissive"));
        ui.add(egui::Slider::new(&mut self.look.bloom, 0.0..=1.5).text("bloom"))
            .on_hover_text("HDR emissive glare & highlight bloom (ACES 1.3 RGC) on vehicle lamps, sirens, neons and interior lights.");
        ui.add(egui::Slider::new(&mut self.look.wet, 0.0..=1.0).text("wet"));
        ui.separator();
        if self.is_vehicle() {
            ui.toggle_value(&mut self.livery.ed.open, "🎨 Liveries")
                .on_hover_text("Place stickers (logos, lettering) on this vehicle by hand: pictures from the game's sticker textures or your own PNG files, on the panels you choose. Saved per vehicle.");
        }
        self.vehicle_ui(ui);
        if self.part_ramp_done.is_some() && self.loaded.as_ref().is_some_and(|l| l.model.materials.iter().any(|m| m.ramp.is_some() && m.ramp_u.is_some())) {
            if self.look.wear_levels {
                ui.checkbox(&mut self.look.wear_from_config, "wear from the configuration")
                    .on_hover_text("Each part shows wear as the game works it out: the vehicle's configuration gives the part a wear level (0 new to 5 worn out), which picks a wear preset. Its age record sets the wear amount, and the preset's control intensities and rust windows say how much of each channel of the game's tiling wear mask turns to the worn layer (the game's packing of these values is read from its code). Not read: a per-part random sample and the vertex colours the game also multiplies in, and the per-vehicle pick within the age record's range (the middle is taken).");
            }
            if self.look.wear_levels && self.look.wear_from_config {
                ui.add(egui::Slider::new(&mut self.look.primer_amount, 0.0..=1.0).text("primer amount"))
                    .on_hover_text("The game's second wear layer, the primer, drawn by its rules: its mask texture scaled per channel by the wear preset's primer intensities, summed, times this amount, and windowed by primerStart / primerEnd, where the first layer is not. The game takes the amount per vehicle while it runs (from the spawn data, or from a file that is not shipped), so it is yours to set; 0 (the default) turns the layer off. Its colour is the part's primer palette row, read at the column the summed mask gives through the preset's primerGradientStart / primerGradientEnd.");
                ui.add(egui::Slider::new(&mut self.look.primer_set, 0..=2).text("primer set"))
                    .on_hover_text("Which of the three primer colours a part takes when its configuration allows several (primerSets): the game picks one per vehicle at random. Parts allowed only one keep it.");
            }
            if !(self.look.wear_levels && self.look.wear_from_config) {
                ui.add(egui::Slider::new(&mut self.look.wear, 0.0..=1.0).text("wear"))
                    .on_hover_text("Shows the second layer of the vehicle's surfaces (rust under paint, grey under bare metal), which the game's files give for every surface. Where it shows is taken from the blue channel of the parts' detail texture; how much the game shows is not known, so the amount is yours to set.");
            }
        }
        if self.loaded.as_ref().is_some_and(|l| l.model.materials.iter().any(|m| m.glass.is_some() && (m.primer_mask.is_some() || m.dust_mask.is_some()))) {
            ui.add(egui::Slider::new(&mut self.look.glass_dirt, 0.0..=1.0).text("glass dirt (wiper arc)"))
                .on_hover_text("Retail windshield wiper-arc mud/dirt/splatter map (f151c063): heavy road mud cleared inside the twin wiper sweep fans, residual wiper streaks, and outer mud ridges.");
            ui.add(egui::Slider::new(&mut self.look.glass_scratch, 0.0..=1.0).text("glass scratches / haze"))
                .on_hover_text("Retail vehicle glass micro-scratch and dust haze map (815bad47 / 84d22f74): coarse and fine hairline scratches plus uniform dust haze.");
        }
        if caps.paint {
            ui.heading("Car paint");
            ui.horizontal(|ui| {
                ui.label("primary");
                ui.color_edit_button_rgb(&mut self.look.paint);
                ui.label("secondary");
                ui.color_edit_button_rgb(&mut self.look.paint2nd);
                ui.label("pearl");
                ui.color_edit_button_rgb(&mut self.look.pearl);
            });
            ui.add(egui::Slider::new(&mut self.look.pearl_amount, 0.0..=1.0).text("pearl amount"));
            egui::ComboBox::from_label("finish")
                .selected_text(FINISHES.get(self.look.finish as usize).copied().unwrap_or(FINISHES[0]))
                .show_ui(ui, |ui| {
                    for (k, m) in FINISHES.iter().enumerate() {
                        if ui.selectable_value(&mut self.look.finish, k as u32, *m).clicked() {
                            self.finish_auto = false;
                        }
                    }
                });
        }
        if self.loaded.is_some() {
            if caps.wheels || caps.doors || caps.mounts {
                ui.separator();
                ui.heading("Rig");
                if caps.wheels {
                    ui.add(egui::Slider::new(&mut self.wheel_spin, -3.14..=3.14).text("wheel spin"));
                    ui.add(egui::Slider::new(&mut self.suspension_raise, -0.12..=0.15).suffix(" m").text("ride height"))
                        .on_hover_text("Suspension ride-height offset relative to the wheels (initialized from fSuspensionRaise in data.rpf handling). Negative lowers the chassis; positive lifts it.");
                    let mut camb_deg = self.wheel_camber.to_degrees();
                    ui.add(egui::Slider::new(&mut camb_deg, -10.0..=4.0).suffix("°").text("camber"))
                        .on_hover_text("Wheel & brake camber angle (negative tilts the top of the wheels inward for lowered stance).");
                    self.wheel_camber = camb_deg.to_radians();
                }
                if !self.spoiler_bones.is_empty() {
                    ui.add(egui::Slider::new(&mut self.spoiler_deploy, 0.0..=1.0).text("active spoiler"))
                        .on_hover_text("Deploys active rear aero wings/spoilers (wing / spoiler bones).");
                }
                if !self.wiper_bones.is_empty() {
                    ui.add(egui::Slider::new(&mut self.wiper_sweep, 0.0..=1.0).text("wipers"))
                        .on_hover_text("Sweeps windshield wiper arms (wiper_arm_lf / wiper_arm_rf).");
                }
                if caps.doors {
                    ui.add(egui::Slider::new(&mut self.door_open, 0.0..=1.3).text("doors open"));
                    let doors: Vec<usize> = self.hinges.iter().filter(|(_, h)| matches!(h.0, 0 | 3)).map(|(i, _)| *i).collect();
                    self.panel_boxes(ui, doors);
                }
                if self.hinges.values().any(|h| h.0 == 1) {
                    ui.add(egui::Slider::new(&mut self.bonnet_open, 0.0..=1.1).text("bonnet open"));
                    let bonnet: Vec<usize> = self.hinges.iter().filter(|(_, h)| h.0 == 1).map(|(i, _)| *i).collect();
                    self.panel_boxes(ui, bonnet);
                }
                if let Some(l) = self.loaded.as_ref().filter(|l| l.model.joints.iter().any(|j| is_steer_bone(&j.name))) {
                    let _ = l;
                    let mut deg = self.steer.to_degrees();
                    let lock = self.steer_lock.to_degrees();
                    ui.add(egui::Slider::new(&mut deg, -lock..=lock).text("steering (degrees)")).on_hover_text(format!(
                        "Turns the wheel_turn bones (front wheels, a motorcycle's fork) about the vertical and what is fitted to them, up to the vehicle's steering lock: {}. The steering wheel turns {STEERING_RATIO:.0} x steerWheelMult ({:.2}) as far (an estimate). Both wheels take the same angle; a fork turns about the vertical, not its own rake.",
                        if self.steer_lock_known { format!("{lock:.1} degrees (fSteeringLock of its handling record)") } else { format!("{lock:.0} degrees (a default: no handling record was found for this model)") },
                        self.steer_mult
                    ));
                    self.steer = deg.to_radians();
                }
                if !self.gear.is_empty() {
                    ui.add(egui::Slider::new(&mut self.gear_up, 0.0..=1.0).text("landing gear up")).on_hover_text("Folds the landing gear of aircraft that have gear doors. The game's files hold no clip or angles for it, so the fold is worked out from the model: each leg (gear_f, gear_rl, gear_rr ...) swings a quarter turn up about its bone towards the bay its doors mark (the nose leg forwards and the main legs inwards where the doors do not say), and the doors, which are modelled open, close over the last part of the travel. Struts do not compress and a leg may not sit exactly in its bay.");
                }
                if !self.air.is_empty() {
                    let has = |k: AirKind| self.air.iter().any(|p| p.kind == k);
                    let note = "Aircraft parts are found by their bones. The axis of each is taken from the shape of its mesh (a rotor turns about its thin direction, a control surface about its long one) and the direction from where the mesh lies; the angles are the sliders', not limits read from the files.";
                    if has(AirKind::Spin) {
                        ui.add(egui::Slider::new(&mut self.rotor_speed, 0.0..=1.0).text("rotor / propeller speed")).on_hover_text(format!("Turns the rotor_main, rotor_rear and prop_N bones. Below half speed the still blades are shown, from half speed the game's blurred blades (the _fast meshes). {note}"));
                    }
                    let deg = |ui: &mut egui::Ui, v: &mut f32, lo: f32, hi: f32, text: &str| {
                        let mut d = v.to_degrees();
                        ui.add(egui::Slider::new(&mut d, lo..=hi).text(text)).on_hover_text(note);
                        *v = d.to_radians();
                    };
                    if has(AirKind::Flap) {
                        deg(ui, &mut self.flaps, 0.0, 40.0, "flaps (degrees down)");
                    }
                    if has(AirKind::Aileron) {
                        deg(ui, &mut self.ailerons, -25.0, 25.0, "ailerons (left down, right up)");
                    }
                    if has(AirKind::Elevator) {
                        deg(ui, &mut self.elevators, -25.0, 25.0, "elevators (degrees down)");
                    }
                    if has(AirKind::Rudder) {
                        deg(ui, &mut self.rudder, -30.0, 30.0, "rudder (degrees)");
                    }
                    if has(AirKind::Airbrake) {
                        deg(ui, &mut self.airbrakes, 0.0, 60.0, "air brakes (degrees up)");
                    }
                }
                if !self.window_movers.is_empty() {
                    ui.add(egui::Slider::new(&mut self.windows_down, 0.0..=1.0).text("windows down")).on_hover_text("Lowers each side window by its mover bone (window_lf_mover ...): the glass is drawn down to its bottom edge, so its top edge drops to the sill. The bones are the game's; the path the game moves the glass along inside the door is not read from the files, so the glass is shortened instead of slid.");
                    let windows: Vec<usize> = self.window_movers.iter().map(|w| w.0).collect();
                    self.panel_boxes(ui, windows);
                }
                if self.loaded.as_ref().is_some_and(|l| l.model.materials.iter().any(|m| glb::is_vehicle_window_shader(&m.shader_hash) && m.alpha_mode == "BLEND")) {
                    let count = self.plate_catalog.as_ref().map(|c| c.window_tints.len()).filter(|&n| n > 0).unwrap_or(Self::DEFAULT_WINDOW_TINTS.len());
                    let cur_label = self
                        .plate_catalog
                        .as_ref()
                        .and_then(|c| c.window_tints.get(self.window_tint))
                        .map(|t| t.label.as_str())
                        .or_else(|| Self::DEFAULT_WINDOW_TINTS.get(self.window_tint).map(|x| x.0))
                        .unwrap_or("Stock / Clear");
                    egui::ComboBox::from_label("window tint")
                        .selected_text(cur_label)
                        .show_ui(ui, |ui| {
                            for i in 0..count {
                                let lbl = self
                                    .plate_catalog
                                    .as_ref()
                                    .and_then(|c| c.window_tints.get(i))
                                    .map(|t| t.label.as_str())
                                    .or_else(|| Self::DEFAULT_WINDOW_TINTS.get(i).map(|x| x.0))
                                    .unwrap_or("Tint");
                                ui.selectable_value(&mut self.window_tint, i, lbl);
                            }
                        })
                        .response
                        .on_hover_text("Retail GTA VI vehicle window tints (ef71c095 in data.rpf), rendered via analytical Beer-Lambert dual-source absorption while preserving opaque ceramic frit borders.");
                }
                if self.loaded.as_ref().is_some_and(|l| l.model.materials.iter().any(|m| glb::is_vehicle_plate_shader(&m.shader_hash))) {
                    let selected_label = if self.plate_idx == 0 {
                        "Blank".to_string()
                    } else if let Some(cat) = &self.plate_catalog {
                        cat.plates.get(self.plate_idx - 1).map(|p| p.label.clone()).unwrap_or_else(|| "Leonida".into())
                    } else {
                        "Loading plates...".to_string()
                    };
                    egui::ComboBox::from_label("license plate")
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.plate_idx, 0, "Blank");
                            if let Some(cat) = &self.plate_catalog {
                                for (i, p) in cat.plates.iter().enumerate() {
                                    ui.selectable_value(&mut self.plate_idx, i + 1, &p.label);
                                }
                            }
                        })
                        .response
                        .on_hover_text("Retail GTA VI license plates (95 af8b78f0 designs + 14 47cb0e95 SDF text layouts + 7 085e175b format masks). Also preserved when exporting the vehicle to GLB/OBJ.");
                    if self.plate_idx > 0 {
                        ui.horizontal(|ui| {
                            ui.label("plate text");
                            ui.add(egui::TextEdit::singleline(&mut self.plate_text).char_limit(8).desired_width(96.0).hint_text("auto"));
                        });
                    }
                }
                if !self.brakes.is_empty() {
                    ui.add(egui::Slider::new(&mut self.brake_heat, 0.0..=1.0).text("brake glow")).on_hover_text("Makes the brake discs glow as if hot, from dull red to orange. A viewer effect on the fitted disc models: how the game heats and lights its discs is not read from the files.");
                }
                if self.has_lamps {
                    let l = &mut self.lamps;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("lights");
                        ui.checkbox(&mut l.head, "head");
                        ui.checkbox(&mut l.high, "high beam");
                        ui.checkbox(&mut l.day, "daytime");
                        ui.checkbox(&mut l.fog, "fog / aux");
                        ui.checkbox(&mut l.tail, "tail");
                        ui.checkbox(&mut l.brake, "brake");
                        ui.checkbox(&mut l.reverse, "reversing");
                        ui.checkbox(&mut l.left, "indicator left");
                        ui.checkbox(&mut l.right, "indicator right");
                        ui.checkbox(&mut l.hazard, "hazards");
                        ui.checkbox(&mut l.interior, "interior / dash");
                        ui.checkbox(&mut l.nav, "nav / taxi");
                    })
                    .response
                    .on_hover_text("Lamps are found by their retail bones (headlight_*, foglight_*, auxlight_*, taillight*, platelight*, brakelight*/breaklight*, reversinglight*/reverselight*, indicator*/mirrorindicator*, dashglow*/dials/interiorlight*/doorlight*/bootlight*, navlight*/taxi*/neon*, plus *_glass lenses). A lit lamp glows in its retail light-set colour (or kind default), and LED meshes (standard_vehicle_emissive_animated_bones) light up their colour map.");
                }
                if !self.sirens.is_empty() {
                    let label = |i: usize, s: &[Siren]| if i == 0 { "off".to_string() } else { s[i - 1].label.clone() };
                    egui::ComboBox::from_label("siren lights")
                        .selected_text(label(self.siren, &self.sirens))
                        .show_ui(ui, |ui| {
                            for i in 0..=self.sirens.len() {
                                ui.selectable_value(&mut self.siren, i, label(i, &self.sirens));
                            }
                        })
                        .response
                        .on_hover_text("The vehicle's light patterns that reach its siren and strobe bones. Read from the game's files: which lamps a pattern uses, each lamp's phase offset (texture-time seconds) and track number, the pattern's speed, the lamp's light-set colour, and the pattern's light-animation waveform-and-colour atlas (texture64, 12 px per track from the bottom, 30 px/s at speed 1.0, multiplying the lamp's colour). Patterns marked 'pack' are in the vehicle's light pack without a part of this configuration linking them.");
                }
                if !self.sirens.is_empty() {
                    let s = &mut self.siren_sound;
                    let label = |i: usize| if i == 0 { "off" } else { crate::siren_sound::SOUNDS[i - 1].0 };
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_label("siren sound")
                            .selected_text(label(s.want))
                            .show_ui(ui, |ui| {
                                for i in 0..=crate::siren_sound::SOUNDS.len() {
                                    ui.selectable_value(&mut s.want, i, label(i));
                                }
                            })
                            .response
                            .on_hover_text("Loops one of the game's resident siren waves from audio.rpf (RESIDENT_VEHICLES_SIREN_WAIL_01 ..., _QUICK_01 ..., _FIRETRUCK_WAIL_01). Per-vehicle chassis sirens (cls=112) synthesize their primary tones in real time via ModularSynth, so the wave choice is yours. Needs audio.rpf's banks scanned (open the Audio page once).");
                        if s.update(&self.game, &self.work) {
                            ui.spinner();
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                        }
                    });
                    if let Some(e) = &s.error {
                        ui.colored_label(egui::Color32::from_rgb(230, 120, 90), e);
                    }
                }
                if (self.has_lamps || !self.sirens.is_empty() || caps.mounts) && !self.game.is_empty() {
                    let h = &mut self.horn_sound;
                    let n = h.variant_count();
                    ui.horizontal(|ui| {
                        let btn = if h.playing { "stop horn" } else { "horn" };
                        if ui.button(btn).on_hover_text("Plays this vehicle's own horn sound from audio.rpf (GameObjects cls=168['horn'] -> cls=113 -> Sounds wave). Needs audio.rpf's banks scanned (open the Audio page once).").clicked() {
                            if h.playing {
                                h.stop();
                            } else {
                                h.trigger(&self.game, &self.work);
                            }
                        }
                        if n > 1 && ui.button(format!("variant {}/{}", (h.variant % n) + 1, n)).clicked() {
                            h.variant = (h.variant + 1) % n;
                            h.trigger(&self.game, &self.work);
                        }
                        if h.update() {
                            ui.spinner();
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                        }
                    });
                    if let Some(e) = &h.error {
                        ui.colored_label(egui::Color32::from_rgb(230, 120, 90), e);
                    }
                }
                if self.hinges.values().any(|h| h.0 == 2) {
                    ui.add(egui::Slider::new(&mut self.boot_open, 0.0..=1.1).text("boot open"));
                    let boot: Vec<usize> = self.hinges.iter().filter(|(_, h)| h.0 == 2).map(|(i, _)| *i).collect();
                    self.panel_boxes(ui, boot);
                }
                for (a, p) in self.clips.iter().zip(self.clip_pos.iter_mut()) {
                    let n = a.name.rsplit('/').next().unwrap_or(&a.name).trim_end_matches("_anim").replace('_', " ");
                    ui.add(egui::Slider::new(p, 0.0..=1.0).text(n)).on_hover_text(format!("plays the vehicle's clip {} ({:.1} s)", a.name, a.duration));
                }
                if caps.roof || self.roof_anim.1.is_some() {
                    match &self.roof_anim.1 {
                        Some(a) => {
                            ui.add(egui::Slider::new(&mut self.roof_fold, 0.0..=1.0).text("roof fold")).on_hover_text(format!("plays the car's own roof clip ({}, {:.1} s): 0 = roof up, 1 = stowed", a.name, a.duration));
                        }
                        None => {
                            ui.checkbox(&mut self.roof_down, "roof down").on_hover_text("no roof clip was found for this car: hides the soft top and its frame (everything under the convertible_roof bone except the roof cover)");
                        }
                    }
                }
                if caps.mounts {
                    ui.checkbox(&mut self.wheels_on, "fit shared wheels at the wheel mounts");
                    ui.horizontal(|ui| {
                        ui.label("rim");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.wheel_rim).desired_width(140.0),
                        );
                        ui.color_edit_button_rgb(&mut self.rim_colour)
                            .on_hover_text("rim colour. The game sets it per vehicle while it runs and it is not in the decoded vehicle data, so every car opens with a plain alloy");
                        if ui.small_button("alloy").on_hover_text("back to the plain alloy").clicked() {
                            self.rim_colour = RIM_ALLOY;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("tyre");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.wheel_tyre).desired_width(140.0),
                        );
                    });
                    ui.checkbox(&mut self.rim_auto, "rim size from the configuration").on_hover_text("The configuration's wheel fitment record stores rim radius / tyre radius (0.82 on a sports car, 0.65 on a truck). Two-wheelers have no such record: there wheelScale is the rim radius and is used instead. The tyre's outer radius comes from the wheel's collision disc. Offsets that other parts add to the fitment are not applied.");
                    ui.add_enabled_ui(!self.rim_auto, |ui| {
                        ui.add(egui::Slider::new(&mut self.rim_ratio, 0.0..=0.95).text("rim / tyre radius")).on_hover_text("0 = the proportions of the tyre model");
                    });
                    ui.checkbox(&mut self.wheel_auto, "size the wheels from the vehicle's data").on_hover_text(format!("scale = {WHEEL_FACTOR:.0} x wheelScale (front / rear): wheelScale is the rim radius in metres and the shared rims have radius 0.5. The tyre is scaled with the rim; used only where the vehicle stores no wheel size. Most do: each wheel has a collision disc with the tyre's radius and width, and the wheel is sized and placed to it. Without one, the wheel is sized to fill its arch and narrowed to fit the fork (estimates)."));
                    ui.add_enabled_ui(!self.wheel_auto, |ui| {
                        ui.add(
                            egui::Slider::new(&mut self.wheel_scale, 0.1..=1.2)
                                .text("front wheel scale"),
                        );
                        ui.add(
                            egui::Slider::new(&mut self.wheel_scale_rear, 0.1..=1.2)
                                .text("rear wheel scale"),
                        );
                    });
                }
            }
        }
        ui.separator();
        // Grooms go on characters: rigged models that are not vehicles (or
        // nothing loaded), and wherever some are already picked.
        if (caps.joints && !caps.mounts) || self.loaded.is_none() || !self.hair.selected.is_empty() || self.auto.find_hair {
            // on the panel itself, not inside the collapsed section
            if !self.hair.selected.is_empty() {
                let label = if self.hair.fur.is_some() { "fur guide strands" } else { "hair guide strands" };
                ui.checkbox(&mut self.hair.show, label).on_hover_text("Show the strand grooms. These are the guide strands the game grows its hair and fur from, drawn as ribbons; the full coat is not decoded.");
            }
            if self.hair.loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(egui::RichText::new("Loading hair / fur grooms …").weak().small());
                });
            }
            if let Some(ped) = self.hair_ui(ui) {
                let ctx = ui.ctx().clone();
                self.open(&ped, 0, &ctx);
                return;
            }
            ui.separator();
        }
        self.animal_clip_ui(ui);
        if let Some(q) = self
            .look_ui(ui)
            .or_else(|| self.standalone_ped_ui(ui))
            .or_else(|| self.parts_ui(ui))
            .or_else(|| self.parts_request.take())
        {
            self.keep_cam_once = true;
            let ctx = ui.ctx().clone();
            self.open(&q, 0, &ctx);
            return;
        }
        if let Some(ped) = self.drawable_ped_users_ui(ui) {
            let ctx = ui.ctx().clone();
            self.open(&ped, 0, &ctx);
            return;
        }
        let Some(l) = &self.loaded else { return };
        ui.heading(format!("Materials ({})", l.model.materials.len()));
        let mut toggle: Option<(usize, bool)> = None;
        let mut second: Option<(usize, bool)> = None;
        let mut solo: Option<Option<usize>> = None;
        let mut view_tex: Option<u64> = None;
        for (k, m) in l.model.materials.iter().enumerate() {
            let col = match m.gap.as_str() {
                "flat" => egui::Color32::from_rgb(230, 70, 70),
                "lowmip" => egui::Color32::from_rgb(240, 190, 40),
                "no colour texture" => egui::Color32::from_rgb(170, 170, 170),
                _ => egui::Color32::from_rgb(90, 200, 110),
            };
            let visible = self
                .gpu
                .as_ref()
                .map(|g| {
                    g.meshes
                        .iter()
                        .filter(|me| me.material == k)
                        .all(|me| me.visible)
                })
                .unwrap_or(true);
            ui.horizontal(|ui| {
                let mut v = visible;
                if ui.checkbox(&mut v, "").changed() {
                    toggle = Some((k, v));
                }
                if m.class == "car_paint" {
                    let mut sec = self
                        .gpu
                        .as_ref()
                        .map(|g| Renderer3D::is_secondary(g, k))
                        .unwrap_or(false);
                    if ui
                        .checkbox(&mut sec, "2nd")
                        .on_hover_text("use the secondary paint colour")
                        .changed()
                    {
                        second = Some((k, sec));
                    }
                }
                let sel = self.material_sel == Some(k);
                // "shader07_<hash>" -> "shader07 standard_vehicle" when the name is known
                let shown = match sixng_core::names::shader(&m.shader_hash) {
                    Some(n) => format!("{} {n}", m.name.split('_').next().unwrap_or("")),
                    None => m.name.clone(),
                };
                if ui
                    .selectable_label(
                        sel,
                        egui::RichText::new(format!(
                            "{} · {} · {}{}",
                            shown,
                            m.class,
                            m.alpha_mode,
                            if m.gap == "no colour texture" {
                                " · no colour texture (shown white)"
                            } else {
                                ""
                            }
                        ))
                        .color(col),
                    )
                    .clicked()
                {
                    self.material_sel = if sel { None } else { Some(k) };
                }
            });
            if self.material_sel == Some(k) {
                ui.indent(k, |ui| {
                    ui.label(format!(
                        "shader {} ({}) · gaps: {}",
                        sixng_core::names::shader(&m.shader_hash)
                            .unwrap_or_else(|| "name unknown".into()),
                        m.shader_hash,
                        m.gap
                    ));
                    for s in &m.slots {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} {} {}x{} {} — {}{}",
                                    s.role,
                                    sixng_core::names::param(&s.param_hash)
                                        .unwrap_or_else(|| s.param_hash.clone()),
                                    s.size[0],
                                    s.size[1],
                                    s.format,
                                    s.status,
                                    if s.mip > 0 {
                                        format!(" (mip {})", s.mip)
                                    } else {
                                        String::new()
                                    }
                                ))
                                .small(),
                            )
                            .on_hover_text(format!("parameter hash {}", s.param_hash));
                            if let Ok(h) = u64::from_str_radix(&s.hash, 16) {
                                if ui
                                    .small_button("view")
                                    .on_hover_text(format!(
                                        "open texture {} in the Textures tab",
                                        s.hash
                                    ))
                                    .clicked()
                                {
                                    view_tex = Some(h);
                                }
                            }
                        });
                    }
                    if ui.small_button("solo").clicked() {
                        solo = Some(Some(k));
                    }
                });
            }
        }
        if ui.small_button("show all").clicked() {
            solo = Some(None);
        }
        if view_tex.is_some() {
            self.view_texture = view_tex;
        }
        if let Some(g) = &mut self.gpu {
            if let Some((k, v)) = toggle {
                for me in g.meshes.iter_mut().filter(|me| me.material == k) {
                    me.visible = v;
                }
            }
            if let (Some((k, on)), Some(ren)) = (second, &self.renderer) {
                ren.set_material_secondary(rs, g, k, on);
            }
            if let Some(s) = solo {
                for me in g.meshes.iter_mut() {
                    me.visible = s.map(|k| me.material == k).unwrap_or(true);
                }
            }
        }
        if !l.model.joints.is_empty() {
            ui.collapsing(format!("Joints ({})", l.model.joints.len()), |ui| {
                for j in &l.model.joints {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  ← {}",
                            j.name,
                            j.parent
                                .map(|p| l.model.joints[p].name.as_str())
                                .unwrap_or("-")
                        ))
                        .small(),
                    );
                }
            });
        }
        ui.collapsing("model.json", |ui| {
            let mut cache = self.model_json_cache.borrow_mut();
            let need_rebuild = cache.as_ref().is_none_or(|(k, _)| k != &l.source);
            if need_rebuild {
                *cache = Some((l.source.clone(), format_model_json_preview(&l.info)));
            }
            if let Some((_, pretty)) = cache.as_ref() {
                model_json_viewer_ui(ui, pretty);
            }
        });
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Export root of a GLB under `<root>/models/<archive>/<name>/model.glb`.
pub(crate) fn out_root_of(p: &Path) -> PathBuf {
    let mut cur = p.parent();
    while let Some(d) = cur {
        if d.file_name().map(|n| n == "models").unwrap_or(false) {
            return d.parent().unwrap_or(d).to_path_buf();
        }
        cur = d.parent();
    }
    p.parent().unwrap_or(Path::new(".")).to_path_buf()
}

/// Physical LOD of the primary model (model.glb): the lowest populated slot.
fn primary_lod(info: &serde_json::Value) -> usize {
    info["meshes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["lod"].as_u64())
        .min()
        .unwrap_or(0) as usize
}

/// Physical LOD number of the loaded file at `index`.
fn shown_lod(lods: &[PathBuf], index: usize, info: &serde_json::Value) -> usize {
    lods.get(index)
        .and_then(|p| lod_level(p))
        .unwrap_or_else(|| primary_lod(info))
}

fn lod_level(path: &Path) -> Option<usize> {
    path.file_stem()?
        .to_str()?
        .strip_prefix("model_lod")?
        .parse()
        .ok()
}

/// Choose by physical slot, falling back to the preceding populated LOD.
/// model.glb is the primary fallback, even when its physical slot is not zero.
pub(crate) fn lod_index(lods: &[PathBuf], lod: usize) -> usize {
    lods.iter()
        .rposition(|p| lod_level(p).unwrap_or(0) <= lod)
        .unwrap_or(0)
}

pub(crate) fn lods_in(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    if dir.join("model.glb").exists() {
        v.push(dir.join("model.glb"));
        for k in 1..8 {
            let p = dir.join(format!("model_lod{k}.glb"));
            if p.exists() {
                v.push(p);
            }
        }
    }
    v
}

pub fn index_for(
    ws: &Workspace,
    archive: &str,
    cache: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
) -> anyhow::Result<(sixng_core::game::ArchiveInfo, Arc<ArchiveIndex>)> {
    let a = ws.resolve(archive)?;
    if let Some(ix) = cache.lock().unwrap().get(&a.id) {
        return Ok((a, ix.clone()));
    }
    let ix = Arc::new(ws.load_index(&a)?);
    cache.lock().unwrap().insert(a.id.clone(), ix.clone());
    Ok((a, ix))
}

/// Split an optional `#variant=<1-based N>` suffix from a standalone model query.
fn split_variant(q: &str) -> (&str, Option<usize>) {
    if let Some((head, tail)) = q.rsplit_once("#variant=") {
        if let Ok(n) = tail.trim().parse::<usize>() {
            if n >= 1 {
                return (head, Some(n - 1));
            }
        }
    }
    (q, None)
}

/// Build a [`PartFx`] carrying all 6 wardrobe styling channels (`skins`,
/// `decorations`, `tint`, `preset` + `preset_colours`, `colour`, `tex_remap`)
/// for previewing a standalone clothing or accessory variation.
fn part_fx_from_look_part(p: &sixng_core::pedlook::LookPart) -> PartFx {
    let skins: Vec<(u64, u64)> = p
        .skins
        .iter()
        .filter_map(|(a, n)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(n, 16).unwrap_or(0))))
        .collect();
    let tex_remap: Vec<(u64, u64)> = p
        .tex_remap
        .iter()
        .filter_map(|(a, b)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?)))
        .collect();
    PartFx {
        tint: p
            .tint
            .as_ref()
            .and_then(|t| Some((u32::from_str_radix(&t.palette, 16).ok()?, t.rows)))
            .filter(|t| t.1[0] != 255),
        tex_remap,
        colour: p.colour.map(|c| [c[1], c[2], c[3]]),
        tag: p.colour_tag,
        subs: p.preset_colours.clone(),
        preset: p.preset.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()),
        decorations: p.decorations.iter().filter_map(|n| u32::from_str_radix(n, 16).ok()).collect(),
        skin_tone: p.skin_tone.as_deref().and_then(|t| u32::from_str_radix(t, 16).ok()).unwrap_or(0),
        skins,
        ..Default::default()
    }
}

/// Compact `<` / `>` stepper + dropdown for previewing wardrobe variations on a
/// standalone clothing or accessory drawable right above `"Used by …"`.
/// Returns `Some(new_pick)` when the user selects a different variation (`None` = Default).
pub(crate) fn standalone_variant_stepper_ui(
    ui: &mut egui::Ui,
    drawable_name: &str,
    vset: &sixng_core::pedlook::DrawableVariantSet,
    current: Option<usize>,
) -> Option<Option<usize>> {
    let n = vset.variants.len();
    if n == 0 {
        return None;
    }
    let current = current.filter(|&i| i < n);
    let mut changed: Option<Option<usize>> = None;
    let total_slots = n + 1; // 0 = Default, 1..=n = variants[i-1]
    let cur_slot = current.map_or(0, |i| i + 1);
    let selected_text = match current {
        None => format!("Default ({n} outfit variation{})", if n == 1 { "" } else { "s" }),
        Some(i) => format!("#{}/{n} · {}", i + 1, vset.variants[i].label),
    };
    ui.horizontal_wrapped(|ui| {
        ui.label("Variation");
        if ui
            .small_button("<")
            .on_hover_text("Previous ped/outfit variation")
            .clicked()
        {
            let prev = if cur_slot == 0 { total_slots - 1 } else { cur_slot - 1 };
            changed = Some(prev.checked_sub(1));
        }
        let combo_w = (ui.available_width() - 56.0).clamp(110.0, 220.0);
        egui::ComboBox::from_id_salt(("mv_standalone_variant", drawable_name))
            .width(combo_w)
            .truncate()
            .selected_text(&selected_text)
            .show_ui(ui, |ui| {
                if ui.selectable_label(current.is_none(), "Default (standalone drawable)").clicked() && current.is_some() {
                    changed = Some(None);
                }
                for (i, v) in vset.variants.iter().enumerate() {
                    let lbl = format!("#{} · {}", i + 1, v.label);
                    if ui.selectable_label(current == Some(i), lbl).clicked() && current != Some(i) {
                        changed = Some(Some(i));
                    }
                }
            })
            .response
            .on_hover_text(&selected_text);
        if ui
            .small_button(">")
            .on_hover_text("Next ped/outfit variation")
            .clicked()
        {
            let next = (cur_slot + 1) % total_slots;
            changed = Some(next.checked_sub(1));
        }
        if current.is_some()
            && ui
                .small_button("Reset")
                .on_hover_text("Return to default standalone drawable")
                .clicked()
        {
            changed = Some(None);
        }
    });
    if let Some(i) = current {
        let v = &vset.variants[i];
        ui.add(egui::Label::new(egui::RichText::new(format!("Active: {}", v.summary)).weak()).wrap());
    } else if vset.total_resources > vset.scanned_resources {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "Showing {n} unique variations from top {} of {} wardrobes.",
                    vset.scanned_resources, vset.total_resources
                ))
                .weak(),
            )
            .wrap(),
        );
    }
    changed
}

/// Maximum width for either resizable Model Viewer side panel (`model_picker`
/// or `model_side`) so long content or user drags can never starve the 3D viewport.
pub(crate) fn side_panel_max_width(avail_w: f32) -> f32 {
    (avail_w * 0.45).clamp(240.0, 560.0)
}

/// Format `model.json` once for the collapsible preview, capping ultra-large
/// metadata payloads so egui layout stays responsive.
pub(crate) fn format_model_json_preview(info: &serde_json::Value) -> String {
    const MAX_BYTES: usize = 256 * 1024;
    let mut s = serde_json::to_string_pretty(info).unwrap_or_default();
    if s.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n… (truncated; open model.json on disk for full output)");
    }
    s
}

/// Bounded 2D scrollable container for `model.json` inside `model_side` so
/// long single-line JSON entries scroll horizontally without blowing up the panel.
pub(crate) fn model_json_viewer_ui(ui: &mut egui::Ui, pretty_json: &str) {
    egui::ScrollArea::both()
        .id_salt("mv_model_json_scroll")
        .max_height(320.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(pretty_json).monospace().small()).extend(),
            );
        });
}

pub(crate) fn load_query(
    ws: &Workspace,
    cache: &Path,
    q: &str,
    lod: usize,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
) -> anyhow::Result<Loaded> {
    load_query_with_standalone_fx(ws, cache, q, lod, idx, None)
}

fn load_query_with_standalone_fx(
    ws: &Workspace,
    cache: &Path,
    q: &str,
    lod: usize,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    standalone_fx: Option<(&str, &PartFx)>,
) -> anyhow::Result<Loaded> {
    let (q_clean, want_variant) = split_variant(q);
    let (q_clean, sel) = split_parts(q_clean);
    let mut l = load_query_sel(ws, cache, q_clean, sel, lod, idx, want_variant, standalone_fx)?;
    l.base = q_clean.to_string();
    Ok(l)
}

/// A random choice of parts: one option of every group. A group with a
/// default option always gets one of its options; a group without (an
/// accessory that starts off) may also get none. Pre-damaged beater variants
/// (`*_dmg_*`) are skipped unless a group's default is already one.
/// `next(n)` gives a number below `n`.
fn random_parts(groups: &std::collections::BTreeMap<&str, Vec<&crate::assemble::PartOpt>>, next: &mut impl FnMut(usize) -> usize) -> Vec<u64> {
    let mut out = Vec::new();
    for opts in groups.values() {
        let has_dmg_default = opts.iter().any(|o| o.default && o.name.contains("_dmg_"));
        let pool: Vec<&crate::assemble::PartOpt> = if has_dmg_default {
            opts.clone()
        } else {
            opts.iter().copied().filter(|o| !o.name.contains("_dmg_")).collect()
        };
        if pool.is_empty() {
            continue;
        }
        let none = if pool.iter().any(|o| o.default) { 0 } else { 1 };
        if let Some(o) = pool.get(next(pool.len() + none)) {
            out.push(o.off);
        }
    }
    out
}

/// `"<query>#parts=<hex>,<hex>"` → the query and the chosen part offsets.
fn split_parts(q: &str) -> (&str, Option<Vec<u64>>) {
    match q.trim().split_once("#parts=") {
        Some((b, l)) => (
            b.trim(),
            Some(
                l.split(',')
                    .filter_map(|x| u64::from_str_radix(x.trim(), 16).ok())
                    .collect(),
            ),
        ),
        None => (q.trim(), None),
    }
}

/// Export and merge a set of parts; returns the model (None if none loaded),
/// the first part's LOD files, the loaded names and the errors. A model
/// passed in (an animal root) has its placeholder geometry replaced.
/// The round pieces of a character's body bound (`fragphys::body_pieces`)
/// placed on the model's bind pose, in RAGE model space (Z-up). The joints
/// are the game's bone frames turned to Y-up (C M C^T), so the game frame
/// is C^T W C.
fn body_bound_pieces(a: &sixng_core::game::ArchiveInfo, entries: &[sixng_core::scan::Entry], name: &str, joints: &[glb::Joint]) -> Vec<sixng_core::hairexport::BoneBoundPiece> {
    let joints: Vec<(String, [f32; 16])> = joints.iter().map(|j| (j.name.clone(), j.ibm)).collect();
    sixng_core::hairexport::body_bound_pieces(a, entries, name, &joints)
}

/// Non-preset palette tint to forward to `ExportOptions::ped_tints` during
/// viewer part export (preset/flat-colour garments keep untinted shade maps
/// so `colour_part` can bake their fabric presets in-memory).
fn fx_export_tint(f: &PartFx) -> Option<(u32, [u8; 3])> {
    let has_preset = f.preset.is_some() || f.subs.iter().any(|c| c.is_some());
    (!has_preset && f.colour.is_none()).then_some(f.tint).flatten()
}

/// Garment preset hash to pass to `ExportOptions::part_presets` so standalone
/// `cloth_skins` fallback never hijacks an outfit part that `colour_part` will
/// fabric-bake in-memory (returns `Some(0)` when the part has flat/sub colours
/// without a preset hash).
fn fx_export_preset(f: &PartFx) -> Option<u32> {
    f.preset.or_else(|| (f.subs.iter().any(|c| c.is_some()) || f.colour.is_some()).then_some(0))
}

#[allow(clippy::type_complexity)]
fn load_parts(
    a: &sixng_core::game::ArchiveInfo,
    parts: &[&sixng_core::scan::Entry],
    cache: &Path,
    lod: usize,
    mut model: Option<glb::Model>,
    fx: &HashMap<u64, PartFx>,
    game: &Path,
    hats: &[String],
) -> (Option<glb::Model>, Vec<PathBuf>, Vec<String>, Vec<String>, Vec<(String, Vec<[f32; 3]>)>, Vec<([f32; 3], [u8; 3])>, Vec<bool>, Vec<String>, Vec<[[f32; 3]; 3]>, HashMap<String, GarmentSurface>) {
    let mut first = Vec::new();
    // the triangles of the parts named in `hats` (RAGE model space), for pressing hair under them
    let mut hat_tris = Vec::new();
    let mut names = Vec::new();
    let mut errs = Vec::new();
    let mut skin = Vec::new();
    let mut colours = Vec::new();
    let mut garment_skins: HashMap<String, GarmentSurface> = HashMap::new();
    let mut mask = Vec::new();
    let mut notes = Vec::new();
    let mut fresh = true;
    // outfits: the head's neck tone and the material ranges of the skin meshes
    let mut tone: Option<[f32; 3]> = None;
    let mut body_mats: Vec<std::ops::Range<usize>> = Vec::new();
    let mut coloured = 0;
    // mesh ranges of the skin meshes and of the garments that cover skin
    let mut skin_meshes: Vec<std::ops::Range<usize>> = Vec::new();
    // parts whose item names a region layer: meshes, layer, archive offset
    let mut region_parts: Vec<(std::ops::Range<usize>, u32, u64)> = Vec::new();
    let mut cover_meshes: Vec<std::ops::Range<usize>> = Vec::new();
    let mut heel_meshes: Vec<std::ops::Range<usize>> = Vec::new();
    // per outfit part: its meshes, its joint list and the joint an attached
    // accessory was moved onto
    let mut rig_parts: Vec<(std::ops::Range<usize>, Vec<glb::Joint>, Option<usize>)> = Vec::new();
    let mut rig_skin2: Vec<Vec<glb::ExtraSkin>> = Vec::new();
    let mut named_parts: Vec<(std::ops::Range<usize>, Vec<glb::Joint>)> = Vec::new();
    // per garment: its meshes and how far out it is worn (`levels`)
    let mut layered: Vec<(std::ops::Range<usize>, u8)> = Vec::new();
    // per merged mesh of a garment: its vertex positions before it followed
    // the shaped skin (`keep_layer_order`)
    let mut unshaped: HashMap<usize, Vec<[f32; 3]>> = HashMap::new();
    let levels = garment_levels(parts.iter().map(|e| e.off), fx);
    // Body shape: the skin, head and clothes are posed by the game's
    // body-shape and garment rigs (`rig_sets.zmt` + `anim.rigdict`);
    // unskinned accessories fall back to following the skin under them (`Wrap`).
    let shape = if fx.is_empty() { NEUTRAL_BODY } else { *BODY_SHAPE.lock().unwrap() };
    let extra_controls = if fx.is_empty() {
        Vec::new()
    } else {
        let game_root = sixng_core::export::game_root(a);
        let names: Vec<&str> = parts.iter().filter_map(|e| e.name.as_deref()).collect();
        let mut ctrl = sixng_core::bodyshape::head_mouth_teeth_controls(&game_root, &names);
        let state_presets: Vec<u32> = parts.iter().filter_map(|e| fx.get(&e.off)).flat_map(|f| f.rig_presets.iter().copied()).collect();
        let state_guids: Vec<u64> = parts.iter().filter_map(|e| fx.get(&e.off)).flat_map(|f| f.rig_asset_guids.iter().copied()).collect();
        for (k, v) in sixng_core::bodyshape::outfit_accessory_controls(&game_root, &names, &state_presets, &state_guids) {
            if !ctrl.iter().any(|(ek, _)| ek == &k) {
                ctrl.push((k, v));
            }
        }
        ctrl
    };
    let outfit_layer_rigs: (Option<String>, Option<String>) = {
        let slot_names: Vec<(String, &str)> = parts
            .iter()
            .filter_map(|e| e.name.as_deref())
            .map(|n| (sixng_core::pedlook::slot_of(&n.to_ascii_lowercase()), n))
            .collect();
        let slot_pairs: Vec<(&str, &str)> = slot_names.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        sixng_core::bodyshape::outfit_layer_rig_sources(&slot_pairs)
    };
    let outfit_layer_rigs_ref = (outfit_layer_rigs.0.as_deref(), outfit_layer_rigs.1.as_deref());
    let mut posed: HashMap<u64, anyhow::Result<(glb::Model, Vec<glb::ExtraSkin>, Vec<PathBuf>, serde_json::Value)>> = HashMap::new();
    let mut skeletal_fur_skins: HashMap<u64, HashMap<u32, glam::Mat4>> = HashMap::new();
    let mut skeletal_fur_deforms: HashMap<u64, Arc<sixng_core::hairexport::SurfaceDeform>> = HashMap::new();
    let build_surface_deform = |pre_yup: &[Vec<[f32; 3]>], post: &glb::Model| -> Option<Arc<sixng_core::hairexport::SurfaceDeform>> {
        if pre_yup.len() != post.meshes.len() {
            return None;
        }
        let to_rage = |p: [f32; 3]| [p[0], -p[2], p[1]];
        let owned: Vec<(Vec<[f32; 3]>, Vec<[f32; 3]>, &[u32])> = pre_yup
            .iter()
            .zip(post.meshes.iter())
            .filter(|(bp, me)| bp.len() == me.verts.len() && me.indices.len() >= 3)
            .map(|(bp, me)| {
                let b: Vec<[f32; 3]> = bp.iter().copied().map(to_rage).collect();
                let t: Vec<[f32; 3]> = me.verts.iter().map(|v| to_rage(v.pos)).collect();
                (b, t, me.indices.as_slice())
            })
            .collect();
        let refs: Vec<(&[[f32; 3]], &[[f32; 3]], &[u32])> = owned
            .iter()
            .map(|(b, t, idx)| (b.as_slice(), t.as_slice(), *idx))
            .collect();
        sixng_core::hairexport::SurfaceDeform::from_matched_meshes(&refs).map(Arc::new)
    };
    let mut field: Vec<([f32; 3], [f32; 3])> = Vec::new();
    // how the shape moves BM_Head (head scale): head accessories without
    // their own head-scale rig and the strand hair follow it
    let mut head_shape: Option<glam::Mat4> = None;
    if shape != NEUTRAL_BODY {
        for e in parts {
            let Some(f) = fx.get(&e.off) else { continue };
            let skin_deco = if f.head || f.body { (f.decorations.as_slice(), f.skin_tone) } else { (&[][..], 0) };
            let mut r = export_load_shaped(a, e, cache, lod, &f.skins, skin_deco, shape, &extra_controls, &f.tex_remap, fx_export_tint(f), fx_export_preset(f), outfit_layer_rigs_ref);
            if f.skeletal {
                if let Ok((m, skin2, _, _)) = &mut r {
                    if f.head || head_shape.is_none() {
                        if let Some(s) = joint_skin(m, "BM_Head").filter(|s| !s.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5)) {
                            head_shape = Some(s);
                        }
                    }
                    let pre_fur = f.has_fur.then(|| m.meshes.iter().map(|me| me.verts.iter().map(|v| v.pos).collect::<Vec<_>>()).collect::<Vec<_>>());
                    if f.has_fur {
                        skeletal_fur_skins.insert(e.off, joint_skins_hash_rage(m));
                    }
                    let before: Vec<[f32; 3]> = m.meshes.iter().flat_map(|me| me.verts.iter().map(|v| v.pos)).collect();
                    apply_pose(m, skin2);
                    if let Some(pf) = pre_fur {
                        if let Some(sd) = build_surface_deform(&pf, m) {
                            skeletal_fur_deforms.insert(e.off, sd);
                        }
                    }
                    if f.body || f.head {
                        field.extend(before.iter().zip(m.meshes.iter().flat_map(|me| me.verts.iter())).map(|(b, v)| (*b, [v.pos[0] - b[0], v.pos[1] - b[1], v.pos[2] - b[2]])));
                    }
                }
            }
            posed.insert(e.off, r);
        }
        if field.is_empty() {
            notes.push("Body shape: no skin mesh to shape in this outfit, so it is shown neutral.".to_string());
        } else {
            notes.push("Body shape: the skin, head and clothes follow the game's body-shape and garment rigs (rig_sets.zmt + anim.rigdict). Unskinned accessories fall back to following the nearest skin.".to_string());
        }
    } else if !extra_controls.is_empty() {
        // Neutral body shape, but the outfit carries per-head Mouth_Shapes_* /
        // Teeth_Shapes_Male presets or cross-layer accessory presets (e.g.
        // Layer1_Neckwear over closed-collar tops): pose only the affected parts
        // without forcing a full body/garment re-export.
        let game_root = sixng_core::export::game_root(a);
        for e in parts {
            let dname = e.name.as_deref().unwrap_or("");
            let l = dname.to_ascii_lowercase();
            let is_teeth = l.contains("teeth") || l.contains("mouth") || l.contains("tongue");
            let uses_acc = !is_teeth && sixng_core::bodyshape::drawable_uses_extra_controls(&game_root, dname, &extra_controls);
            if !is_teeth && !uses_acc {
                continue;
            }
            let Some(f) = fx.get(&e.off) else { continue };
            let mut r = export_load_shaped(a, e, cache, lod, &f.skins, (&[][..], 0), NEUTRAL_BODY, &extra_controls, &f.tex_remap, fx_export_tint(f), fx_export_preset(f), outfit_layer_rigs_ref);
            if let Ok((m, skin2, _, _)) = &mut r {
                if f.skeletal || (m.meshes.iter().any(|me| me.skinned) && !m.joints.is_empty()) {
                    let pre_fur = f.has_fur.then(|| m.meshes.iter().map(|me| me.verts.iter().map(|v| v.pos).collect::<Vec<_>>()).collect::<Vec<_>>());
                    apply_pose(m, skin2);
                    if let Some(pf) = pre_fur {
                        if let Some(sd) = build_surface_deform(&pf, m) {
                            skeletal_fur_deforms.insert(e.off, sd);
                        }
                    }
                }
            }
            posed.insert(e.off, r);
        }
    }
    let mut footwear_top_y: Option<f32> = None;
    let wrap = (!field.is_empty()).then(|| Wrap::new(field));
    for e in parts {
        let f = fx.get(&e.off);
        let r = match posed.remove(&e.off) {
            Some(r) => r,
            None => export_load_shaped(
                a,
                e,
                cache,
                lod,
                f.map_or(&[], |f| &f.skins),
                f.filter(|f| f.head || f.body).map_or((&[][..], 0), |f| (f.decorations.as_slice(), f.skin_tone)),
                NEUTRAL_BODY,
                &[],
                f.map_or(&[], |f| &f.tex_remap),
                f.and_then(fx_export_tint),
                f.and_then(fx_export_preset),
                (None, None),
            ),
        };
        match r {
            Ok((mut m, skin2, lods, _)) => {
                if first.is_empty() {
                    first = lods;
                }
                let mut attached = None;
                let mut pre: Option<Vec<Vec<[f32; 3]>>> = None;
                let mut part_skins_rage: HashMap<u32, glam::Mat4> = skeletal_fur_skins.remove(&e.off).unwrap_or_default();
                let mut part_surface_deform: Option<Arc<sixng_core::hairexport::SurfaceDeform>> = skeletal_fur_deforms.remove(&e.off);
                let mut part_rigid_rage: Option<glam::Mat4> = None;
                let mut part_wrap_deltas_rage: Vec<([f32; 3], [f32; 3])> = Vec::new();
                if let Some(f) = f {
                    if !f.skeletal {
                        let pre_attached = f.has_fur.then(|| m.meshes.iter().map(|me| me.verts.iter().map(|v| v.pos).collect::<Vec<_>>()).collect::<Vec<_>>());
                        attached = place_attached(&mut m, &skin2);
                        if shape != NEUTRAL_BODY {
                            let c_mat = sixng_core::hairsim::rage_to_yup_mat();
                            let ct_mat = c_mat.transpose();
                            if let Some(at) = attached {
                                let s = joint_skin_at(&m, at);
                                if !s.abs_diff_eq(glam::Mat4::IDENTITY, 1e-5) {
                                    transform_part(&mut m, s);
                                    if f.has_fur {
                                        part_rigid_rage = Some(ct_mat * s * c_mat);
                                    }
                                } else if let Some(hs) = head_shape.filter(|_| under_head(&m, at)) {
                                    transform_part(&mut m, hs);
                                    if f.has_fur {
                                        part_rigid_rage = Some(ct_mat * hs * c_mat);
                                    }
                                }
                                if let Some(pa) = pre_attached.as_deref() {
                                    part_surface_deform = build_surface_deform(pa, &m);
                                }
                            } else if m.meshes.iter().any(|me| me.skinned) && !m.joints.is_empty() {
                                pre = Some(m.meshes.iter().map(|me| me.verts.iter().map(|v| v.pos).collect()).collect());
                                let head_only = on_head(&m, &skin2);
                                if f.has_fur {
                                    part_skins_rage = joint_skins_hash_rage(&m);
                                }
                                let moved = apply_pose(&mut m, &skin2);
                                if !moved {
                                    part_skins_rage.clear();
                                    if let Some(hs) = head_shape.filter(|_| head_only) {
                                        transform_part(&mut m, hs);
                                        if f.has_fur {
                                            part_rigid_rage = Some(ct_mat * hs * c_mat);
                                        }
                                    }
                                }
                            } else if let Some(w) = &wrap {
                                pre = Some(m.meshes.iter().map(|me| me.verts.iter().map(|v| v.pos).collect()).collect());
                                w.apply(&mut m);
                                if f.has_fur {
                                    if let Some(pre_meshes) = pre.as_ref() {
                                        for (pm, me) in pre_meshes.iter().zip(m.meshes.iter()) {
                                            for (bp, v) in pm.iter().zip(me.verts.iter()) {
                                                let br = [bp[0], -bp[2], bp[1]];
                                                let sr = [v.pos[0], -v.pos[2], v.pos[1]];
                                                part_wrap_deltas_rage.push((br, [sr[0] - br[0], sr[1] - br[1], sr[2] - br[2]]));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if colour_part(&mut m, f, game, cache) {
                        coloured += 1;
                    }
                    if !f.skin_overlays.is_empty() {
                        bake_skin_overlays(&mut m, &f.skin_overlays, f.skin_tone, game);
                    }
                    if f.head {
                        tone = neck_tone(&m);
                    }
                    if !f.under.is_empty() {
                        bake_under(&mut m, &f.under, game);
                    }
                    if !f.head && !f.body && !f.decorations.is_empty() {
                        bake_garment_decorations(&mut m, &f.decorations, game);
                    }
                    // The vertices are final (posed here, or following the
                    // skin): the renderer must not skin the part that
                    // happens to come first again.
                    m.meshes.iter_mut().for_each(|me| me.skinned = false);
                }
                // skin points per part, in RAGE model space (glTF is Y-up)
                let pts: Vec<[f32; 3]> = m
                    .meshes
                    .iter()
                    .flat_map(|me| {
                        let v: Vec<[f32; 3]> = me.verts.iter().map(|v| [v.pos[0], -v.pos[2], v.pos[1]]).collect();
                        sixng_core::furlink::skin_points(&v, &me.indices)
                    })
                    .collect();
                let step = (pts.len() / 60_000).max(1);
                if hats.contains(&e.name.clone().unwrap_or_default().to_ascii_lowercase()) {
                    for me in &m.meshes {
                        let v = |i: u32| me.verts.get(i as usize).map(|v| [v.pos[0], -v.pos[2], v.pos[1]]);
                        hat_tris.extend(me.indices.chunks_exact(3).filter_map(|t| Some([v(t[0])?, v(t[1])?, v(t[2])?])));
                    }
                }
                skin.push((e.name.clone().unwrap_or_default(), pts.into_iter().step_by(step).collect()));
                // skin colour at the vertices of the body and head (not eyes or teeth)
                if e.name.as_deref().is_some_and(|n| n.contains("_body_") || n.contains("_head_")) {
                    colours.extend(skin_colours(&m, &mut mask));
                }
                // (an animal root's placeholder meshes are cleared before the first merge)
                let mesh0 = if fresh { 0 } else { model.as_ref().map_or(0, |into| into.meshes.len()) };
                if f.is_some_and(|f| f.has_fur) {
                    if let Some(n) = e.name.as_deref() {
                        let mut gs = GarmentSurface::from_model(&m);
                        gs.skin_by_hash_rage = part_skins_rage;
                        gs.rigid_xform_rage = part_rigid_rage;
                        gs.wrap_deltas_rage = part_wrap_deltas_rage;
                        gs.surface_deform = part_surface_deform.or_else(|| pre.as_deref().and_then(|p| build_surface_deform(p, &m)));
                        gs.mesh_range = Some(mesh0..mesh0 + m.meshes.len());
                        garment_skins.insert(n.to_ascii_lowercase(), gs);
                    }
                }
                let mat0 = model.as_ref().map_or(0, |into| into.materials.len());
                if f.is_some_and(|f| f.body) {
                    body_mats.push(mat0..mat0 + m.materials.len());
                }
                if f.is_some_and(|f| f.body) {
                    skin_meshes.push(mesh0..mesh0 + m.meshes.len());
                }
                if let Some(f) = f.filter(|f| f.region_layer != 0 || f.hides.iter().any(|h| h.0 == SELF_HIDE_LAYER)) {
                    region_parts.push((mesh0..mesh0 + m.meshes.len(), f.region_layer, e.off));
                }
                if f.is_some_and(|f| f.covers) {
                    cover_meshes.push(mesh0..mesh0 + m.meshes.len());
                }
                if f.is_some() {
                    rig_parts.push((mesh0..mesh0 + m.meshes.len(), m.joints.iter().map(|j| glb::Joint { name: j.name.clone(), parent: j.parent, local: j.local, ibm: j.ibm }).collect(), attached));
                    rig_skin2.push(skin2);
                } else {
                    // an animal's part: its own joint list, to bind and merge
                    // extra head/facial bones onto the root's skeleton by name
                    // (empty for a part without bones, which then rides on the bone nearest to it)
                    named_parts.push((mesh0..mesh0 + m.meshes.len(), m.joints.iter().map(|j| glb::Joint { name: j.name.clone(), parent: j.parent, local: j.local, ibm: j.ibm }).collect()));
                }
                if let Some(&l) = levels.get(&e.off) {
                    layered.push((mesh0..mesh0 + m.meshes.len(), l));
                    for (i, v) in pre.take().into_iter().flatten().enumerate() {
                        unshaped.insert(mesh0 + i, v);
                    }
                }
                if f.is_some_and(|f| f.feet) {
                    if let Some(top) = m.meshes.iter().flat_map(|me| &me.verts).map(|v| v.pos[1]).filter(|y| y.is_finite()).reduce(f32::max) {
                        footwear_top_y = Some(footwear_top_y.map_or(top, |cur| cur.max(top)));
                    }
                }
                if f.is_some_and(|f| f.heel) {
                    heel_meshes.push(mesh0..mesh0 + m.meshes.len());
                }
                match &mut model {
                    Some(into) if fresh => {
                        into.meshes.clear();
                        into.triangles = 0;
                        into.vertices = 0;
                        glb::merge(into, m);
                    }
                    Some(into) => glb::merge(into, m),
                    None => model = Some(m),
                }
                fresh = false;
                names.push(e.name.clone().unwrap_or_default());
            }
            Err(err) => errs.push(format!("{}: {err:#}", e.id)),
        }
    }
    // body materials without a colour texture (a body item that names a
    // stored skin texture has one: `PartFx::skins`)
    let bare_body: Vec<usize> = model.as_ref().map(|m| body_mats.into_iter().flatten().filter(|&i| m.materials.get(i).is_some_and(|x| x.base.is_none())).collect()).unwrap_or_default();
    if let (Some(m), false) = (&mut model, bare_body.is_empty()) {
        match tone {
            Some(t) => {
                for i in bare_body {
                    let mat = &mut m.materials[i];
                    mat.base_factor = [t[0], t[1], t[2], mat.base_factor[3]];
                    mat.gap = "skin tone taken from the face texture at the neck".into();
                }
                notes.push("Body skin: the outfit item names no body texture that is in the install, so the body takes the skin tone of the face texture at the neck.".to_string());
            }
            None => notes.push("Body skin: no face texture to take a skin tone from, so the body is shown white.".to_string()),
        }
    }
    if let (Some(m), false, false) = (&mut model, skin_meshes.is_empty(), heel_meshes.is_empty()) {
        if let Some(deg) = pose_feet_for_heels(m, &skin_meshes, &heel_meshes, &rig_parts) {
            notes.push(format!("Heeled shoes: the feet are tilted {deg:.0} degrees at the ankle with the toes bent back level, the angle that puts most of the foot's skin on the shoe. (The game poses the foot for the shoe's heel class; that pose is not decoded.)"));
        }
    }
    // Hiding what is worn under something, the game's way: every vertex of
    // a part carries a region of the part's layer, and every worn item
    // lists per layer the regions it hides. A triangle goes when all its
    // vertices are in hidden regions. Skin meshes without regions fall back
    // to hiding what lies right under a garment.
    // Body shape: each garment follows the skin on its own, so on a heavy or
    // muscled body a garment worn under another can come out in front of it
    // (a t-shirt through an open shirt's pocket). Put it back behind.
    if let (Some(m), false) = (&mut model, unshaped.is_empty()) {
        let mut ls: Vec<u8> = layered.iter().map(|x| x.1).collect();
        ls.sort();
        ls.dedup();
        let mut moved = 0;
        for &l in ls.iter().rev().skip(1) {
            let pick = |f: &dyn Fn(u8) -> bool| layered.iter().filter(|x| f(x.1)).map(|x| x.0.clone()).collect::<Vec<_>>();
            moved += keep_layer_order(m, &pick(&|x| x == l), &pick(&|x| x > l), &unshaped);
        }
        if moved > 0 {
            notes.push(format!("Body shape and layers: {moved} vertices of clothes worn under other clothes are kept behind the clothes over them, as far behind as on the neutral body."));
        }
    }
    let mut by_distance: Vec<std::ops::Range<usize>> = skin_meshes.clone();
    if let Some(m) = &mut model {
        let inherited = inherit_skin_regions(m, &region_parts, &skin_meshes);
        if inherited > 0 {
            notes.push(format!("Skin inserts: {inherited} vertices of a skin mesh without regions (the genitals, the nipples) take the region of the nearest body skin vertex of their layer, so the clothes that hide that skin hide them too (by nearness, not the game's own data)."));
        }
        let (mut skin_hidden, mut cloth_hidden) = (0, 0);
        for (range, layer, off) in &region_parts {
            let has_r0 = range.clone().filter_map(|i| m.meshes.get(i)).any(|me| me.verts.iter().any(|v| v.zone[3] != 0));
            let has_r1 = range.clone().filter_map(|i| m.meshes.get(i)).any(|me| me.region2.iter().any(|&r| r != 0));
            if !has_r0 && !has_r1 {
                continue;
            }
            // Clothes: the `_full` garment meshes carry no cross-layer regions
            // in byte 0 (so only a `_cull_00` twin is cut by other items), but
            // `_full` meshes DO carry self-cull regions in byte 1 (`region2`)
            // for `0x275822c4` (`joaat("self")`): multi-piece piercings, rings,
            // necklaces, shoes, shorts, and the body-upper waist overlap strip.
            // Every garment under another still goes through the distance test
            // below as well: the masks leave some of an under-layer that pokes
            // through (Pretzel's tank top under his open shirt).
            let is_skin = skin_meshes.contains(range);
            if has_r0 {
                by_distance.retain(|r| r != range);
            }
            // Cross-layer hide masks (stream 13 byte 0): only the items shown
            // hide anything; `hides_sub` (3b7601de, keys 1..=3) holds LOD 1..=3
            // overrides while the viewer displays LOD 0, so `hides` applies.
            // For non-skin garments (`!is_skin`), gate footwear-sourced masks
            // (`other.feet`) to vertices at or below `footwear_top_y` so
            // alternate-cut trousers whose boot-cull region extends above the
            // boot shaft do not leave a floating knee-to-boot gap.
            let mut masks_unclamped: Vec<&str> = Vec::new();
            let mut masks_feet: Vec<&str> = Vec::new();
            if *layer != 0 && *layer != SELF_HIDE_LAYER {
                for (_o, f) in fx.iter().filter(|(o, _)| *o != off && parts.iter().any(|e| e.off == **o)) {
                    let dst = if !is_skin && f.feet { &mut masks_feet } else { &mut masks_unclamped };
                    dst.extend(f.hides.iter().filter(|h| h.0 == *layer).map(|h| h.1.as_str()));
                }
            }
            let hide: Vec<bool> = (0..256u32).map(|n| n != 0 && masks_unclamped.iter().any(|k| sixng_core::wardrobe::mask_has(k, n))).collect();
            let hide_feet: Vec<bool> = (0..256u32).map(|n| n != 0 && masks_feet.iter().any(|k| sixng_core::wardrobe::mask_has(k, n))).collect();
            // Self-cull mask (stream 13 byte 1 / `region2`): key `0x275822c4`
            // (`joaat("self")`) from this part's OWN `hides` list only.
            let masks2: Vec<&str> = fx
                .get(off)
                .into_iter()
                .flat_map(|f| f.hides.iter())
                .filter(|h| h.0 == SELF_HIDE_LAYER)
                .map(|h| h.1.as_str())
                .collect();
            let hide2: Vec<bool> = (0..256u32).map(|n| n != 0 && masks2.iter().any(|k| sixng_core::wardrobe::mask_has(k, n))).collect();
            for i in range.clone() {
                let Some(me) = m.meshes.get_mut(i) else { continue };
                let before = me.indices.len() / 3;
                let r2 = std::mem::take(&mut me.region2);
                let gone = |i: u32| {
                    let v = &me.verts[i as usize];
                    let reg = v.zone[3] as usize;
                    hide[reg]
                        || (hide_feet[reg] && footwear_top_y.is_none_or(|top| v.pos[1] <= top))
                        || r2.get(i as usize).is_some_and(|&r| hide2[r as usize])
                };
                me.indices = me.indices.chunks_exact(3).filter(|t| !t.iter().all(|&i| gone(i))).flatten().copied().collect();
                me.region2 = r2;
                *(if is_skin { &mut skin_hidden } else { &mut cloth_hidden }) += before - me.indices.len() / 3;
            }
        }
        m.triangles = m.triangles.saturating_sub(skin_hidden + cloth_hidden);
        if skin_hidden + cloth_hidden > 0 {
            notes.push(format!("Worn under something: {skin_hidden} skin triangles and {cloth_hidden} triangles of clothes are hidden by the hide masks of the worn items (each item lists per layer the regions it covers; every vertex carries its region)."));
        }
    }
    if let Some(m) = &mut model {
        let inserts: Vec<(std::ops::Range<usize>, u32)> = region_parts.iter().filter(|p| p.1 != 0 && fx.get(&p.2).is_some_and(|f| f.insert)).map(|p| (p.0.clone(), p.1)).collect();
        if !inserts.is_empty() {
            let garments: Vec<(std::ops::Range<usize>, Vec<u32>)> = region_parts
                .iter()
                .filter_map(|p| fx.get(&p.2).filter(|f| !f.body && !f.head).map(|f| (p.0.clone(), f.hides.iter().filter(|h| h.0 != SELF_HIDE_LAYER).map(|h| h.0).collect())))
                .collect();
            let hidden = hide_covered_inserts(m, &inserts, &garments);
            if hidden > 0 {
                notes.push(format!("Skin inserts under clothes: {hidden} triangles of an insert (the genitals, the nipples) over which a garment of its layer lies are hidden, so it does not come through a loose garment (by distance, not the game's own rule)."));
            }
        }
    }
    if let (Some(m), false, false) = (&mut model, by_distance.is_empty(), cover_meshes.is_empty()) {
        let hidden = hide_covered_skin(m, &by_distance, &cover_meshes, 0.015);
        if hidden > 0 {
            notes.push(format!("Skin under clothes: {hidden} triangles of a skin mesh without regions that lie right under a garment are hidden, so skin does not show through it (by distance, not the game's masks)."));
        }
    }
    if let Some(m) = &mut model {
        // each level of clothes, inside out, hidden where the levels over it cover it
        let mut ls: Vec<u8> = layered.iter().map(|x| x.1).collect();
        ls.sort();
        ls.dedup();
        let mut hidden = 0;
        for &l in ls.iter().rev().skip(1).rev() {
            let pick = |f: &dyn Fn(u8) -> bool| layered.iter().filter(|x| f(x.1)).map(|x| x.0.clone()).collect::<Vec<_>>();
            hidden += hide_covered_skin(m, &pick(&|x| x == l), &pick(&|x| x > l), 0.03);
        }
        if hidden > 0 {
            notes.push(format!("Layers: {hidden} triangles of clothes worn under other clothes (under a jacket, or a t-shirt under an open shirt) are hidden where the clothes over them cover them, so they do not show through. Which is worn over which: a jacket over the rest, and an item whose hide masks name another item's layer over that item."));
        }
    }
    if let (Some(m), true, false) = (&mut model, rig_parts.is_empty(), named_parts.is_empty()) {
        let bound = rig_by_name(m, &named_parts);
        if bound > 0 {
            notes.push(format!("Rig: {bound} mesh(es) are bound to the skeleton by bone name, so a clip moves the animal."));
        }
    }
    if let (Some(m), false) = (&mut model, rig_parts.is_empty()) {
        if rig_character(m, &rig_parts, &rig_skin2, &skin_meshes) {
            notes.push("Rig: every part is bound to the shared skeleton, so the Pose controls move the body with its clothes. A part's own helper bones follow the body bone they hang from (the game drives them with data that is not decoded), and the first four of a vertex's eight bone weights are used, so joints bend more simply than in the game.".to_string());
            if let Some(n) = teeth_follow_jaw(m).filter(|&n| n > 0) {
                notes.push(format!("Jaw: the teeth, tongue and inner mouth take {n} of the head's shape keys that move the jaw (open, forward, back, sideways), fitted on the chin as a turn about the jaw bone or a shift, so they open with the mouth in the Expression panel. The game turns the jaw in code; the angle here is fitted from the skin."));
            }
        }
    }
    if let (Some(m), Some(s)) = (&mut model, head_shape) {
        m.extras["head_shape"] = serde_json::json!(s.to_cols_array());
    }
    if coloured > 0 {
        notes.push(format!("Clothing colours: {coloured} part(s) coloured from the outfit data: the item's garment preset with its fabric (weave under the colour gradient, then the trim and wash layers, baked into the garment's texture; one per sub-material, picked by the garment's materialid texture, or by the part number in its vertex colour where it has none), else the item's stored colour, else row tint 0 of its tint palette (for the generic palette only when it agrees with the item's colour tag), else the colour tag itself (one of 18 words such as navy or khaki, shown in a plain shade of ours). Second and third tints are not applied."));
    }
    (model, first, names, errs, skin, colours, mask, notes, hat_tris, garment_skins)
}

/// Colour a ped clothing part of an outfit: its grey shade maps become the
/// item's stored colour times the shade, or the tint palette row at the
/// shade. Returns whether anything was coloured.
/// Sub-material per texel of a material's base texture: its `materialid`
/// texture (red x 63, as the clothing shader reads it), resampled to `w` x
/// `h`. None when the material binds none or the file is not there.
/// Rows of the part ramp image (128 wide): 256 of the first layer's palette
/// rows, 256 of the second layer's, 256 of surfaces (`part_surface_row`),
/// 256 of the parts' coats and one of the body paint's coat (`coat_row`).
const PART_RAMP_ROWS: usize = 1281;
/// The primer's colour where a part has no primer palette row: a grey
/// (sRGB byte of linear 0.2).
const PRIMER_GREY: u8 = 124;

/// One row of the part ramp image for a coat record (model.json
/// `part_colours.coat.records`), all zero without one: the values in the
/// alpha of the columns 0 to 10 (repeated every 16 columns), as the shader
/// reads them. 0 clear coat intensity, 1 clear coat roughness, 2 flake
/// orientation x 4 (0 = no flakes), 3 flake size x 4, 4 the base coat
/// roughness when the record overrides it (0 = not), 5 anisotropy, 6 sheen
/// intensity, 7 sheen fade, 8 sheen reflectance x 4, 9 film IOR / 4,
/// 10 film thickness.
fn coat_row(r: Option<&serde_json::Value>) -> Vec<u8> {
    let mut v = [0u8; 16];
    if let Some(r) = r.filter(|r| r.is_object()) {
        let f = |k: &str| r[k].as_f64().unwrap_or(0.0) as f32;
        let on = |k: &str| r[k].as_bool().unwrap_or(false);
        let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let ([clear, clear_rough, flakes, size], base) = paint_coat(r);
        let sheen = f("sheen_intensity");
        let film = f("film_thickness");
        v[..11].copy_from_slice(&[
            q(clear),
            q(clear_rough),
            if flakes > 0.0 { q(flakes * 4.0).max(1) } else { 0 },
            q(size * 4.0),
            base.map_or(0, |b| q(b).max(1)),
            if on("use_anisotropy") { q(f("anisotropy_intensity")) } else { 0 },
            q(sheen),
            if sheen > 0.0 { q(f("sheen_fade")) } else { 0 },
            if sheen > 0.0 { q(f("sheen_reflectance") * 4.0) } else { 0 },
            if film > 0.0 { q(f("film_ior") / 4.0) } else { 0 },
            q(film),
        ]);
    }
    (0..128).flat_map(|x| [0, 0, 0, v[x & 15]]).collect()
}

/// Average wear amount (0 to 255) of the wear presets of each level whose
/// age is a range: the middle of their `minWear` and `maxWear`, averaged
/// over the library's ladders. A preset whose age record is not a range
/// takes its level's value.
const LEVEL_WEAR: [f32; 6] = [15.0, 150.0, 197.0, 211.0, 239.0, 239.0];

/// The wear preset bytes (`cc518af0`) the game packs into a part's shader
/// record for the first wear layer (packer at rva 0x37766a0): per mask
/// channel A, B, C the control intensity, its activation start and end
/// (`controlIntensityA`, b18a6db5, 1b6a3e09 / `controlIntensityB`,
/// 1e688003, 1c58826f / `controlIntensityC`, f97f84c3, 4d46aee9) and the
/// window on the scaled mask (`rustStart` / `rustEnd`, `B`, `C`).
const WEAR_CONTROL: [[u32; 3]; 3] = [[0x262c_839d, 0xb18a_6db5, 0x1b6a_3e09], [0x9b82_6e47, 0x1e68_8003, 0x1c58_826f], [0xb770_a627, 0xf97f_84c3, 0x4d46_aee9]];
const WEAR_WINDOW: [[u32; 2]; 3] = [[0x8f02_219f, 0x7a2d_3f04], [0x9d7c_73e7, 0x1170_352b], [0x39ab_ac47, 0x9970_c52a]];
/// The wear preset bytes of the first wear layer's palette weight W2 (the
/// game's shader blends the layer's tint into its palette colour by it):
/// per channel R, G, B and the 4th channel D4 the window start and end
/// (preset +0x38/39, +0x3c/3d, +0x40/41, +0x4f/50), their activation start
/// and end on the wear amount (+0x46/47, +0x48/49, +0x4a/4b, +0x51/52) and
/// the divisor byte (+0x4c, +0x4d, +0x4e, +0x53; the shader multiplies each
/// window by 255 / byte). Packer at rva 0x37766a0 (part record +80, +84,
/// +88).
const W2_WINDOW: [[u32; 2]; 4] = [[0x951a_7677, 0xb588_96f4], [0x87df_7517, 0x7c99_9233], [0x4549_efed, 0x8c27_314e], [0xbe3b_1bd2, 0x0ee0_92f0]];
const W2_ACTIVATION: [[u32; 2]; 4] = [[0x8482_c039, 0x4cac_ba9c], [0x851c_6b0b, 0xac8e_3a46], [0x91c6_845f, 0x9ae0_16ea], [0x80c7_dae3, 0x356e_05be]];
const W2_DIVISOR: [u32; 4] = [0xfcf8_c89c, 0xeeee_2c87, 0xd948_013b, 0xa21f_3ea9];
/// The 4th wear channel D4: the preset byte that scales it (f86ce666,
/// +0x21; the game packs f16(v0 x byte / 255) at part record +52 and the
/// shader multiplies it by the layer detail texture's blue), and its window
/// in the first layer's weight (eb7223d6, d54c040a, +0x22 / +0x23; record
/// +64 bytes 2 and 3).
const D4_SCALE: u32 = 0xf86c_e666;
/// The wear preset's link to its edge record (`487f0f4c`: edgeIntensity,
/// edgeStart, edgeEnd), which the game packs into part record +40 (rva
/// 0x1a0d7a0: f16 of the intensity, start and end x 255 truncated).
const PRESET_EDGE: u32 = 0x7f1f_e0a2;
/// The age record's clear-coat loss (aa7d4fbd, +0xf0): the game packs
/// trunc(25.5 x value) into part record +56 byte 3, and its shader takes
/// 10 x byte / 255 of the clear coat per unit of each wear layer's weight.
const AGE_COAT_LOSS: u32 = 0xaa7d_4fbd;
/// The age record's curves (`fe5d32e7`) the game packs for the dust and
/// scratch mask (rva 0x37766a0; age floats at +k .. +k+16): per curve its
/// min, max, start, end and exponent. The value at wear amount v0 is
/// lerp(min, max, sat((v0^exp - start) / max(1e-5, end - start))).
/// sunBleach (+0x30), baseBleach (+0x58), +0x44, +0x6c, redScratch (+0x8c),
/// blueScratch (+0xa4), +0xc8, +0xdc.
const AGE_CURVES: [[&str; 5]; 8] = [
    ["c8482ad4", "e50025b1", "sunBleachStart", "sunBleachEnd", "3ef91ac2"],
    ["baseBleachMin", "baseBleachMax", "baseBleachStart", "baseBleachEnd", "63ab1a06"],
    ["db62bdc3", "a53b57b9", "6a4efd46", "ded82b1b", "a1a33c04"],
    ["90294599", "38c12016", "cec65eaa", "16356415", "e921e50c"],
    ["1da6a331", "5b934fe3", "redScratchStart", "redScratchEnd", "d1f62b9a"],
    ["a1e80b6a", "46123d7b", "blueScratchStart", "blueScratchEnd", "79d86748"],
    ["0c9cba21", "8c08b137", "1978a268", "1dce80e3", "aac54cc0"],
    ["5ccb8f95", "7a78f02e", "8ed733ec", "90baf5cf", "8243d8af"],
];
/// The age record's bools the game packs as part flag bits 18 to 23 and
/// 24 to 26 (age +0xbf..+0xc4, +0xbc..+0xbe): which mask channel (red,
/// blue, the dust green) drives the clear-coat loss, a third G-buffer value
/// and the added roughness.
const AGE_DUST_BITS: [&str; 9] = ["6d9d81b3", "f4c2b82b", "32e128c3", "0e6ac3da", "6a2b9ab4", "11379ec6", "3ca53c6d", "2d6ae1aa", "a06d3fe0"];
const D4_WINDOW: [u32; 2] = [0xeb72_23d6, 0xd54c_040a];
/// The age record's wear amount range (`fe5d32e7` +0x0c, +0x10): the game
/// takes a per-vehicle value between them.
const AGE_WEAR: [u32; 2] = [0x4e71_efc8, 0xb5fc_dec9];
/// The wear preset bytes the game packs for the second wear layer (the
/// primer, layer B): per mask channel the primer intensity and its
/// activation start and end (`primerIntensityA`, 90824e97, df7be5cf /
/// `primerIntensityB`, 4eb87881, 26007b2d / `primerIntensityC`, 601bdcc6,
/// ad2cb19a), and the window on the summed mask (`primerStart`,
/// `primerEnd`).
const PRIMER_CONTROL: [[u32; 3]; 3] = [[0x9ed9_875c, 0x9082_4e97, 0xdf7b_e5cf], [0xc74b_d840, 0x4eb8_7881, 0x2600_7b2d], [0x4a7f_5ea9, 0x601b_dcc6, 0xad2c_b19a]];
const PRIMER_WINDOW: [u32; 2] = [0x70b0_608e, 0xf47f_68a1];
/// The preset byte by which the game takes the second and third mask
/// channels off the first before the primer's first channel (8ed71149).
const PRIMER_CROSS: u32 = 0x8ed7_1149;
/// The preset bool that makes the primer read the wear mask instead of its
/// own mask texture (eff390bd).
const PRIMER_ON_WEAR_MASK: u32 = 0xeff3_90bd;
/// The wear preset's links to its two colour range records (`3539c333`):
/// the first feeds the first wear layer, the second the primer (by link
/// order; the game holds them at wear preset object +0x38 and +0x40).
const RANGE_LINKS: [u32; 2] = [0x02a2_7216, 0x8797_74bd];
/// A colour range record's low and high bytes per mask channel R, G, B of
/// the scale (`minRed` .. `maxBlue`), the bias and the gamma: the game draws
/// 50 samples per record at load (rva 0xc7b660), each value
/// lo + rand x (hi - lo), and each vehicle part picks one of them.
const RANGE_SCALE: [[u32; 3]; 2] = [[0x0904_e7f5, 0xa3f6_55bd, 0x17fe_6786], [0x30a6_2d96, 0x7cdc_2a90, 0x0d16_6a4e]];
const RANGE_BIAS: [[u32; 3]; 2] = [[0x9d9e_c6c9, 0xfb2b_7f54, 0xf0fb_4e0e], [0x1900_6c48, 0xc580_1a83, 0x77d2_db40]];
const RANGE_GAMMA: [[u32; 3]; 2] = [[0x9543_82a0, 0x7e3d_ffd5, 0xaa03_fd91], [0x87f8_9264, 0xc82d_2173, 0x483f_35b8]];

/// The middle of a colour range record's samples (scale, bias, gamma per
/// channel, 0 to 1): what a part shows on average, as the part's own pick
/// depends on a per-vehicle seed. Without a record: scale 1, bias 0,
/// gamma 1.
fn range_mid(r: &serde_json::Value) -> [[f32; 3]; 3] {
    if !r.is_object() {
        return [[1.0; 3], [0.0; 3], [1.0; 3]];
    }
    let f = |h: u32| r[sixng_core::meta7a::field_name(h)].as_f64().unwrap_or(0.0) as f32 / 255.0;
    let mid = |t: &[[u32; 3]; 2]| std::array::from_fn(|c| (f(t[0][c]) + f(t[1][c])) * 0.5);
    [mid(&RANGE_SCALE), mid(&RANGE_BIAS), mid(&RANGE_GAMMA)]
}

/// What the viewer draws of a part id's wear: the amount (0 to 255) and,
/// per channel of the game's wear mask, the scale, window start and window
/// width (0 to 255 each); for the primer (layer B) the scale per channel of
/// its mask, the cross byte, the window start and width on the summed mask,
/// and whether its mask is the wear mask.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PartWear {
    amount: u8,
    scale: [u8; 3],
    /// the bias added to the scaled mask, and the gamma (0 to 255 each)
    bias: [u8; 3],
    gamma: [u8; 3],
    start: [u8; 3],
    width: [u8; 3],
    primer: [u8; 3],
    primer_bias: [u8; 3],
    primer_gamma: [u8; 3],
    primer_cross: u8,
    primer_start: u8,
    primer_width: u8,
    primer_on_wear_mask: bool,
    /// the window on the primer's summed mask that gives its palette
    /// column (`primerGradientStart`, `primerGradientEnd` - start)
    primer_gradient_start: u8,
    primer_gradient_width: u8,
    /// the 4th channel's scale (0 to 255 for 0 to 1) and its window in the
    /// first layer's weight
    d4_scale: u8,
    d4_start: u8,
    d4_width: u8,
    /// W2's window start and width and divisor byte per channel R, G, B, D4
    w2_start: [u8; 4],
    w2_width: [u8; 4],
    w2_div: [u8; 4],
    /// the edge record's intensity (0 to 255 for 0 to 1), start and end
    edge_intensity: u8,
    edge_start: u8,
    edge_end: u8,
    /// the clear coat lost per unit of wear weight, x 10 / 255
    coat_loss: u8,
    /// the dust and scratch mask, as the game packs it: part record +92
    /// bytes 3, 1, 2 (tiling x 255 / 50, red and blue intensities), +0
    /// bytes 0, 1, +4 bytes 0, 1 (dust scale and bias), +56 bytes 0 to 2
    /// (gains per layer: base, primer, first), +60 bytes 0 to 3, and the
    /// flag bits 18 to 23 and 24 to 26
    dust: [u8; 16],
}

/// Each part id's wear under a configuration, from model.json
/// `part_colours.wear_records`: the part's wear level (`levels_by_config`,
/// or `levels_default` without a configuration) picks an entry of its
/// ladder (`ladder_by_look` of this look) and so a wear preset.
/// - The amount v0: the middle of the preset's age record's wear range
///   (`AGE_WEAR`; the game takes a per-vehicle value in it); for an age
///   range record the middle of `minWear` and `maxWear`; else
///   `LEVEL_WEAR` of the level.
/// - Per mask channel, as the game packs it: scale = v0 x intensity x
///   sat((v0 - start) / (end - start)) of `WEAR_CONTROL`, and the window
///   start and width of `WEAR_WINDOW`; the scale and the bias times the
///   middle of the first colour range's samples (`range_mid`), and its
///   gamma. The game takes one random sample per part, and multiplies by
///   the vertex colours, which are not read.
/// - The primer the same way from `PRIMER_CONTROL`, its window from
///   `PRIMER_WINDOW` (no width floor), `PRIMER_CROSS` and
///   `PRIMER_ON_WEAR_MASK`, with the second colour range.
/// - Both layers only when v0 is above 0.1 (the game's flag bit 0).
/// None when the model has no wear levels; all zero for a part id without
/// a level.
fn part_wear(w: &serde_json::Value, look: usize, config: Option<&str>) -> Option<Vec<PartWear>> {
    let levels = match config {
        Some(k) => w["levels_by_config"][k].as_str(),
        None => w["levels_default"].as_str(),
    };
    if w["levels_by_config"].as_object().is_none_or(|m| m.is_empty()) {
        return None;
    }
    let mut out = vec![PartWear::default(); 256];
    let Some(levels) = levels.filter(|s| s.len() == 1024) else { return Some(out) };
    let ladders = w["ladder_by_look"][look].as_str().filter(|s| s.len() == 512);
    let field = |v: &serde_json::Value, h: u32| v[sixng_core::meta7a::field_name(h)].as_f64();
    for (id, o) in out.iter_mut().enumerate() {
        let Ok(level) = u8::from_str_radix(&levels[id * 4..id * 4 + 2], 16) else { continue };
        if level == 255 {
            continue;
        }
        let level = level.min(5) as usize;
        let ladder = ladders.and_then(|s| usize::from_str_radix(&s[id * 2..id * 2 + 2], 16).ok()).filter(|l| *l != 255);
        let preset = ladder.and_then(|l| w["ladders"][l]["wearPresets"][level].as_str()).map(|p| &w["presets"][p]).filter(|p| p.is_object());
        let age = preset.and_then(|p| p["ageWearHash"].as_str());
        let from_age = age.map(|a| &w["ages"][a]).and_then(|r| Some(((field(r, AGE_WEAR[0])? + field(r, AGE_WEAR[1])?) * 0.5) as f32));
        let from_range = age.map(|a| &w["age_ranges"][a]).and_then(|r| Some(((r["minWear"].as_f64()? + r["maxWear"].as_f64()?) * 0.5 / 255.0) as f32));
        let v0 = from_age.or(from_range).unwrap_or(LEVEL_WEAR[level] / 255.0).clamp(0.0, 1.0);
        o.amount = (v0 * 255.0 + 0.5) as u8;
        let Some(p) = preset else { continue };
        if v0 <= 0.1 {
            continue;
        }
        // a preset byte as the game reads it: times the float nearest 1 / 255
        let b = |h: u32| field(p, h).unwrap_or(0.0) as f32 * f32::from_bits(0x3b80_8081);
        // the game's B(): truncated
        let trunc = |x: f32| (x.clamp(0.0, 1.0) * 255.0) as u8;
        // a window width without a floor: truncated, a negative one wrapping
        // round as the game's low byte of the integer does
        let wrap = |x: f32| (x * 255.0) as i32 as u8;
        let [ra, rb] = RANGE_LINKS.map(|l| range_mid(p[sixng_core::meta7a::field_name(l)].as_str().map_or(&serde_json::Value::Null, |k| &w["colour_ranges"][k])));
        for c in 0..3 {
            let [i, s, e] = PRIMER_CONTROL[c].map(b);
            let act = ((v0 - s) / (e - s).max(1.0e-4)).clamp(0.0, 1.0);
            let k = v0 * i * act;
            o.primer[c] = trunc(rb[0][c] * k);
            o.primer_bias[c] = trunc(rb[1][c] * k);
            o.primer_gamma[c] = trunc(rb[2][c]);
        }
        let [ps, pe] = PRIMER_WINDOW.map(b);
        (o.primer_start, o.primer_width) = (trunc(ps), wrap(pe - ps));
        o.primer_cross = trunc(b(PRIMER_CROSS));
        o.primer_on_wear_mask = p[sixng_core::meta7a::field_name(PRIMER_ON_WEAR_MASK)].as_bool() == Some(true);
        let g = |k: &str| p[k].as_f64().unwrap_or(0.0) as f32 * f32::from_bits(0x3b80_8081);
        (o.primer_gradient_start, o.primer_gradient_width) = (trunc(g("primerGradientStart")), wrap(g("primerGradientEnd") - g("primerGradientStart")));
        for c in 0..3 {
            let [i, s, e] = WEAR_CONTROL[c].map(b);
            let act = ((v0 - s) / (e - s).max(1.0e-4)).clamp(0.0, 1.0);
            let k = v0 * i * act;
            o.scale[c] = trunc(ra[0][c] * k);
            o.bias[c] = trunc(ra[1][c] * k);
            o.gamma[c] = trunc(ra[2][c]);
            let [ws, we] = WEAR_WINDOW[c].map(b);
            // the game's width (rva 0x173f430, in f32): 255 x max(1e-4,
            // end - start), truncated, so often one less than the bytes'
            // difference
            o.start[c] = trunc(ws);
            o.width[c] = trunc((we - ws).max(1.0e-4));
        }
        // the 4th channel: its scale (the game's f16 of v0 x byte, here a
        // byte) and its window, packed like the rust windows
        o.d4_scale = (v0 * b(D4_SCALE) * 255.0 + 0.5) as u8;
        let [ds, de] = D4_WINDOW.map(b);
        (o.d4_start, o.d4_width) = (trunc(ds), trunc((de - ds).max(1.0e-4)));
        // W2 (rva 0x37766a0, part record +80, +84): per channel the
        // activation a = sat((v0 - start) / max(1e-4, end - start)), then
        // the window start a x s and width a x e - a x s (one fused
        // multiply-subtract, no floor), each x 255 truncated to its low byte
        for c in 0..4 {
            let [s, e] = W2_ACTIVATION[c].map(b);
            let a = ((v0 - s) / (e - s).max(1.0e-4)).clamp(0.0, 1.0);
            let [ws, we] = W2_WINDOW[c].map(b);
            let lo = a * ws;
            o.w2_start[c] = wrap(lo);
            o.w2_width[c] = wrap(a.mul_add(we, -lo));
            o.w2_div[c] = field(p, W2_DIVISOR[c]).unwrap_or(0.0) as u8;
        }
        // the edge record (none in the export: no edge term)
        if let Some(e) = p[sixng_core::meta7a::field_name(PRESET_EDGE)].as_str().map(|k| &w["edges"][k]).filter(|e| e.is_object()) {
            let f = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
            o.edge_intensity = (f("edgeIntensity").clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            o.edge_start = wrap(f("edgeStart"));
            o.edge_end = wrap(f("edgeEnd"));
        }
        let loss = age.map(|a| &w["ages"][a]).and_then(|r| field(r, AGE_COAT_LOSS)).unwrap_or(0.0) as f32;
        o.coat_loss = (loss * 25.5) as i32 as u8;
        // the dust and scratch mask, from the age record (none for an age
        // range record): the game's packing of part record +0, +4, +56,
        // +60, +92 and the flag bits
        if let Some(r) = age.map(|a| &w["ages"][a]).filter(|r| r.is_object()) {
            let af = |k: &str| r[k].as_f64().unwrap_or(0.0) as f32;
            let crv = |k: usize| {
                let [lo, hi, s, e, x] = AGE_CURVES[k].map(af);
                lo + (hi - lo) * ((v0.powf(x) - s) / (e - s).max(1.0e-5)).clamp(0.0, 1.0)
            };
            let bb = |x: f32| (x * 255.0) as i32 as u8;
            let tenth = |x: f32| (x * 25.5) as i32 as u8;
            let signed = |x: f32| (127.5 + 127.5 * x) as i32 as u8;
            // the tiling: the middle of minTiling .. maxTiling (the game
            // picks a per-vehicle point), x 5.1 truncated
            let tiling = ((af("minTiling") + af("maxTiling")) * 0.5 * 5.1) as i32 as u8;
            let bit = |k: &str, b: u32| if r[k].as_bool() == Some(true) { 1u8 << b } else { 0 };
            let lo_bits = (0..6).fold(0, |m, i| m | bit(AGE_DUST_BITS[i], i as u32));
            let hi_bits = (0..3).fold(0, |m, i| m | bit(AGE_DUST_BITS[6 + i], i as u32));
            o.dust = [
                tiling,
                bb(crv(4)),
                bb(crv(5)),
                bb(crv(0)),
                bb(crv(1)),
                bb(crv(2)),
                bb(crv(3)),
                bb(af("91b26647")),
                bb(af("cf9f9929")),
                bb(af("inclineComponentsScale")),
                tenth(crv(6)),
                signed(crv(4) * af("193c7eb1")),
                tenth(crv(7)),
                signed(crv(5) * af("2c04933e")),
                lo_bits,
                hi_bits,
            ];
        }
    }
    Some(out)
}

/// Each part id's `primerSets` mask under a configuration (the low byte
/// of its `levels_by_config` entry, or of `levels_default`); None when the
/// model has no wear levels.
fn primer_set_masks(w: &serde_json::Value, config: Option<&str>) -> Option<Vec<u8>> {
    let levels = config.and_then(|k| w["levels_by_config"][k].as_str()).or_else(|| w["levels_default"].as_str()).filter(|s| s.len() == 1024)?;
    Some((0..256).map(|id| u8::from_str_radix(&levels[id * 4 + 2..id * 4 + 4], 16).unwrap_or(1)).collect())
}

/// The primer set a part takes (rva 0x55bd870): the first of an order of
/// the sets 0, 1, 2 that its `primerSets` mask allows, else 0. The game's
/// order is a per-vehicle random one (rva 0x9aea00); here it starts at
/// `first` and goes on in turn.
fn primer_set(mask: u8, first: u8) -> usize {
    (0..3).map(|k| (first as usize + k) % 3).find(|s| mask & (1 << s) != 0).unwrap_or(0)
}

/// The primer's metalness and roughness, low and high (0 to 255 each:
/// metalness low, high, roughness low, high): the library's `primerPalette`
/// (global record), which the game packs once into its global object
/// (rva 0x5b4cce0, each value x 255 truncated) and copies into every
/// part's primer surface record; its paint shader blends each pair by the
/// material map's red (metalness) and green (roughness), as for the first
/// layer. Without the record: roughness 0.6, metalness 0.
fn primer_surface(global: &serde_json::Value) -> [u8; 4] {
    let p = &global["primerPalette"];
    let byte = |k: &str, d: f64| (p[k].as_f64().unwrap_or(d).clamp(0.0, 1.0) * 255.0) as u8;
    [byte("metallicLow", 0.0), byte("metallicHigh", 0.0), byte("roughnessLow", 0.6), byte("roughnessHigh", 0.6)]
}

/// Four bytes from 8 hex digits.
/// Three bytes from 6 hex digits.
fn hex3(h: &str) -> Option<[u8; 3]> {
    let b = h.as_bytes();
    if b.len() != 6 || !b.iter().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(std::array::from_fn(|k| u8::from_str_radix(&h[k * 2..k * 2 + 2], 16).unwrap_or(0)))
}

fn hex4(h: &str) -> Option<[u8; 4]> {
    let b = h.as_bytes();
    if b.len() != 8 || !b.iter().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(std::array::from_fn(|k| u8::from_str_radix(&h[k * 2..k * 2 + 2], 16).unwrap_or(0)))
}

/// One row of the part ramp image for a part id's surface (metalness low
/// and high, roughness low and high): the four values in the alpha of the
/// columns 0 to 3 (repeated along the row). Alpha is not sRGB-decoded, so
/// the shader reads the bytes as stored.
fn part_surface_row(s: [u8; 4]) -> Vec<u8> {
    (0..128).flat_map(|x| [0, 0, 0, s[x & 3]]).collect()
}

/// The surface a look entry's alpha stands for when an export has no
/// `surfaces` (see `vehcolour::surface_code`: metalness in four steps x 50 +
/// roughness in 50 steps): low = high. The body paint (254) and ids without
/// a part read as a plain non-metal.
fn surface_of_code(code: u8) -> [u8; 4] {
    if code >= 200 {
        return [0, 0, 192, 192];
    }
    let (m, r) = ((code / 50) as f32 / 3.0, (code % 50) as f32 / 49.0);
    let q = |v: f32| (v * 255.0 + 0.5) as u8;
    [q(m), q(m), q(r), q(r)]
}

fn sub_material_map(mat: &glb::Material, roots: &[&Path], w: u32, h: u32) -> Option<Vec<u8>> {
    let want = format!("{:08x}", sixng_core::meta7a::joaat("materialid"));
    let png = mat.slots.iter().find(|s| s.param_hash == want).and_then(|s| s.png.as_ref())?;
    let img = roots.iter().find_map(|r| image::open(r.join(png)).ok())?.to_rgba8();
    let (iw, ih) = img.dimensions();
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let p = img.get_pixel((x * iw / w.max(1)).min(iw - 1), (y * ih / h.max(1)).min(ih - 1)).0[0];
            out.push(((p as u32 * 63 + 127) / 255).min(7) as u8);
        }
    }
    Some(out)
}

/// Raw RGBA `speculartex` (`c6f46e79`) of a garment material from cache, so
/// `fabric::bake` in the viewer sees intact R (wear), G (curvature), and
/// B (linear-light detail) channels rather than the greyscale `_shade.png`.
fn slot_rgba_map(mat: &glb::Material, roots: &[&Path], param_hash: &str) -> Option<(u32, u32, Vec<u8>)> {
    let png = mat.slots.iter().find(|s| s.param_hash == param_hash).and_then(|s| s.png.as_ref())?;
    let img = roots.iter().find_map(|r| image::open(r.join(png)).ok())?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}

pub(crate) enum DaylightState {
    Loading,
    Failed(String),
    Ready(Arc<sixng_core::daylight::Table>),
}

/// The game's time-of-day table (`sixng_core::daylight`), loaded or
/// decoded once in the background when first wanted (`start`).
pub(crate) fn daylight_table(game: &str, work: &str, start: bool) -> DaylightState {
    type Slot = Mutex<Option<Result<Arc<sixng_core::daylight::Table>, String>>>;
    static TABLE: std::sync::OnceLock<Arc<Slot>> = std::sync::OnceLock::new();
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let slot = TABLE.get_or_init(|| Arc::new(Mutex::new(None))).clone();
    if let Some(r) = slot.lock().unwrap().as_ref() {
        return match r {
            Ok(t) => DaylightState::Ready(t.clone()),
            Err(e) => DaylightState::Failed(e.clone()),
        };
    }
    if start && !STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let ws = Workspace::new(game, work);
        std::thread::spawn(move || {
            let r = sixng_core::daylight::load_or_build(&ws).map(Arc::new).map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some(r);
        });
    }
    DaylightState::Loading
}

/// The layered-material index (`sixng materials`), loaded or built once.
fn material_presets(ws: &Workspace) -> Option<&'static sixng_core::matlib::Index> {
    static PRESETS: std::sync::OnceLock<Option<sixng_core::matlib::Index>> = std::sync::OnceLock::new();
    PRESETS.get_or_init(|| sixng_core::matlib::Index::load_or_build(ws).ok()).as_ref()
}

/// The modular weapon part-set and `8d690ccf` preset catalog, loaded or built once.
fn weapon_catalog(ws: &Workspace) -> Option<&'static sixng_core::weapon::WeaponCatalog> {
    static CATALOG: std::sync::OnceLock<Option<sixng_core::weapon::WeaponCatalog>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| sixng_core::weapon::WeaponCatalog::load_or_build(ws)).as_ref()
}

/// Colour the `weapon` materials of a weapon model from its layered-material
/// preset (the weapon library names one per model): each sub-material's base
/// colour, the sub-material of a texel from the material's `materialid`
/// texture, else of a vertex from the green byte of its raw colour stream
/// (as a vertex tint). Returns the preset used when anything was coloured.
fn colour_weapon(m: &mut glb::Model, name: &str, presets: &sixng_core::matlib::Index, cache: &Path, finish: Option<&str>) -> Option<String> {
    let preset = finish.map(str::to_string).or_else(|| presets.weapon_presets(name).first().cloned())?;
    let subs: Vec<Option<[u8; 3]>> = presets.colours(&preset)?.iter().map(|c| c.map(|c| [c[0], c[1], c[2]])).collect();
    let first = subs.iter().flatten().next().copied()?;
    // metalness and roughness per sub-material, in the tint's alpha
    let surf = presets.surface(&preset).unwrap_or(&[]);
    let code = |s: usize| surf.get(s).map_or(255, |&x| sixng_core::export::surface_code(x));
    let want = format!("{:08x}", sixng_core::meta7a::joaat("materialid"));
    let lin = |c: u8| {
        let x = c as f32 / 255.0;
        if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
    };
    let mut done = false;
    for mi in 0..m.materials.len() {
        if m.materials[mi].shader_hash != "e68a4a98" {
            continue;
        }
        done = true;
        let ids = m.materials[mi].slots.iter().find(|s| s.param_hash == want).and_then(|s| s.png.as_ref()).and_then(|png| Some((image::open(cache.join(png)).ok()?.to_rgba8(), png.clone())));
        match ids {
            Some((img, png)) => {
                let (w, h) = img.dimensions();
                let mut px = Vec::with_capacity((w * h * 4) as usize);
                for p in img.pixels() {
                    let s = ((p.0[0] as u32 * 63 + 127) / 255).min(7) as usize;
                    let c = subs.get(s).copied().flatten().unwrap_or(first);
                    px.extend_from_slice(&[c[0], c[1], c[2], 255]);
                }
                m.images.push(glb::Image { key: format!("{png}#weaponpreset{preset}"), mips: glb::mip_chain(w, h, px), srgb: true, bc: None });
                m.materials[mi].base = Some(m.images.len() - 1);
                m.materials[mi].base_factor = [1.0, 1.0, 1.0, m.materials[mi].base_factor[3]];
            }
            None => {
                // no `materialid` texture: the sub-material is per vertex, in
                // the green byte of the raw colour stream (values 4k + 2 on
                // every weapon part looked at: k = sub-material)
                m.materials[mi].base_factor = [1.0, 1.0, 1.0, m.materials[mi].base_factor[3]];
                let b = |c: u8| (lin(c) * 255.0 + 0.5) as u8;
                for mesh in m.meshes.iter_mut().filter(|x| x.material == Some(mi)) {
                    for v in &mut mesh.verts {
                        let s = (v.col[1] >> 2).min(7) as usize;
                        let c = subs.get(s).copied().flatten().unwrap_or(first);
                        v.tint = [b(c[0]), b(c[1]), b(c[2]), code(s)];
                    }
                }
            }
        }
    }
    done.then_some(preset)
}

/// Pick the `Transmission` record for a blended `ped_standard_muv_alpha` lens
/// material whose sub-materials are marked per vertex (`(col[1] >> 2) & 7`).
/// Uses 3D triangle surface area (preferring sub-materials with an explicit
/// transmission profile / non-zero absorption or scattering) rather than raw
/// vertex count so dense curved nose pads cannot beat flat tinted lenses.
fn pick_lens_transmission_sub(
    meshes: &[glb::Mesh],
    mat_idx: usize,
    mut get_tx: impl FnMut(usize) -> Option<sixng_core::matlib::Transmission>,
) -> Option<(usize, sixng_core::matlib::Transmission)> {
    let mut area = [0.0f64; 8];
    let mut vcount = [0usize; 8];
    for me in meshes.iter().filter(|me| me.material == Some(mat_idx)) {
        for v in &me.verts {
            vcount[((v.col[1] >> 2) & 7) as usize] += 1;
        }
        for tri in me.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(v0), Some(v1), Some(v2)) = (me.verts.get(i0), me.verts.get(i1), me.verts.get(i2)) else {
                continue;
            };
            let e1 = [
                (v1.pos[0] - v0.pos[0]) as f64,
                (v1.pos[1] - v0.pos[1]) as f64,
                (v1.pos[2] - v0.pos[2]) as f64,
            ];
            let e2 = [
                (v2.pos[0] - v0.pos[0]) as f64,
                (v2.pos[1] - v0.pos[1]) as f64,
                (v2.pos[2] - v0.pos[2]) as f64,
            ];
            let cx = e1[1] * e2[2] - e1[2] * e2[1];
            let cy = e1[2] * e2[0] - e1[0] * e2[2];
            let cz = e1[0] * e2[1] - e1[1] * e2[0];
            let tri_area = 0.5 * (cx * cx + cy * cy + cz * cz).sqrt();
            if tri_area.is_finite() && tri_area > 0.0 {
                let share = tri_area / 3.0;
                for v in [v0, v1, v2] {
                    area[((v.col[1] >> 2) & 7) as usize] += share;
                }
            }
        }
    }
    let mut best: Option<(usize, sixng_core::matlib::Transmission, bool, f64, usize)> = None;
    for s in 0..8 {
        if area[s] <= 0.0 && vcount[s] == 0 {
            continue;
        }
        let Some(rec) = get_tx(s) else { continue };
        let active = rec.profile != 0
            || rec.absorption.iter().any(|&x| x > 0.0)
            || rec.scattering.iter().any(|&x| x > 0.0);
        let better = match best {
            None => true,
            Some((bs, _, ba, b_area, b_vc)) => {
                (active, area[s] > 0.0)
                    .cmp(&(ba, b_area > 0.0))
                    .then_with(|| area[s].total_cmp(&b_area))
                    .then_with(|| vcount[s].cmp(&b_vc))
                    .then_with(|| (8 - s).cmp(&(8 - bs)))
                    .is_gt()
            }
        };
        if better {
            best = Some((s, rec, active, area[s], vcount[s]));
        }
    }
    best.map(|(s, rec, _, _, _)| (s, rec))
}

fn colour_part(m: &mut glb::Model, f: &PartFx, game: &Path, cache: &Path) -> bool {
    // Garment preset colours win over the stored swatch/average flat colour
    // (`46d26d93`): one base colour per sub-material. The sub-material of a
    // texel comes from the material's `materialid` texture; a material without
    // one marks it per vertex, in the green byte of the raw vertex colour
    // (values 2, 6, 10 … 30 = 4 x id + 2 on every garment looked at), and takes
    // the colour as its vertex tint.
    if f.subs.iter().any(|c| c.is_some()) {
        let first = f.subs.iter().flatten().next().copied().unwrap_or([128; 3]);
        let shaped = cache.join("shaped");
        let mut done = std::collections::HashSet::new();
        // clothing whose textures are not in the install: the preset colour
        // per vertex (part number in the vertex colour's green, as below)
        if bare_tint(m, |col| f.subs.get(((col[1] >> 2) & 7) as usize).copied().flatten().or(f.subs[0]).unwrap_or(first)) {
            done.insert(usize::MAX);
        }
        for mi in 0..m.materials.len() {
            if !m.materials[mi].ped_shade {
                // `srgb_painted` MUV wearable with a `GarmentPreset` and NO
                // authored `metallicRoughnessTexture` (`verified_rg_pbr == false`):
                // bake only the preset's MR map without touching its painted base.
                if !m.materials[mi].verified_rg_pbr
                    && sixng_core::fabric::is_muv_shader(&m.materials[mi].shader_hash)
                {
                    if let (Some(i), Some(preset_id)) = (m.materials[mi].base, f.preset) {
                        if m.images.get(i).is_some_and(|im| im.bc.is_none() && !im.mips.is_empty())
                            && done.insert(i)
                        {
                            if let Some(fab) = crate::fabric::fabric(game, preset_id) {
                                let mats: Vec<usize> = (0..m.materials.len())
                                    .filter(|&k| m.materials[k].base == Some(i) && !m.materials[k].ped_shade && !m.materials[k].verified_rg_pbr)
                                    .collect();
                                let mat = m.materials[mi].clone();
                                let by_vertex: Vec<usize> = mats
                                    .iter()
                                    .copied()
                                    .filter(|&k| sub_material_map(&m.materials[k], &[cache, shaped.as_path()], 1, 1).is_none())
                                    .collect();
                                let spec = slot_rgba_map(&mat, &[cache, shaped.as_path()], sixng_core::fabric::SPECULAR_PARAM);
                                let spec_arg = spec.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice()));
                                let spec2 = slot_rgba_map(&mat, &[cache, shaped.as_path()], sixng_core::fabric::SPECULAR2_PARAM);
                                let spec2_arg = spec2.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice()));
                                crate::fabric::bake_mr_only(
                                    m,
                                    &mats,
                                    &by_vertex,
                                    i,
                                    spec_arg,
                                    spec2_arg,
                                    &fab,
                                    preset_id,
                                    &|w, h| sub_material_map(&mat, &[cache, shaped.as_path()], w, h),
                                );
                            }
                        }
                    }
                }
                continue;
            }
            let Some(i) = m.materials[mi].base else { continue };
            if !done.insert(i) {
                continue;
            }
            let dims: Vec<(u32, u32)> = match m.images.get(i).filter(|im| im.bc.is_none()) {
                Some(im) => im.mips.iter().map(|l| (l.0, l.1)).collect(),
                None => continue,
            };
            // the fabric itself where the preset's library is at hand:
            // weave under the colour gradient, then the tint-mask layers
            if let Some(fab) = f.preset.and_then(|p| crate::fabric::fabric(game, p)) {
                let mats: Vec<usize> = (0..m.materials.len()).filter(|&k| m.materials[k].base == Some(i)).collect();
                let mat = m.materials[mi].clone();
                // The wgpu shader draws the main sub-material's weave per
                // pixel on opaque garments (alpha carries its texels); the
                // Metal 4 renderer has no such path and keeps the baked weave.
                let detail = !crate::METAL4_BUILD && std::env::var_os("SIXNG_NO_FABRIC_DETAIL").is_none() && mats.iter().all(|&k| m.materials[k].alpha_mode == "OPAQUE");
                // materials sharing the texture that mark their sub-material per
                // vertex (a lens on a frame that has a `materialid` texture)
                let by_vertex: Vec<usize> = mats.iter().copied().filter(|&k| sub_material_map(&m.materials[k], &[cache, shaped.as_path()], 1, 1).is_none()).collect();
                // ped glass (`ped_standard_muv_alpha` drawn blended, its
                // sub-material per vertex): the transmission record of the
                // sub-material covering the largest 3D triangle area (preferring
                // active profiles), for the viewer's tinted-glass blend; its
                // texels' alpha becomes the glass opacity in the bake
                let mut glass = Vec::new();
                let lenses: Vec<usize> = by_vertex
                    .iter()
                    .copied()
                    .filter(|&k| sixng_core::fabric::is_muv_alpha(&m.materials[k].shader_hash) && m.materials[k].alpha_mode == "BLEND")
                    .collect();
                for k in lenses {
                    if let Some((_, rec)) = pick_lens_transmission_sub(&m.meshes, k, |s| {
                        f.preset.and_then(|p| crate::fabric::transmission(game, p, s))
                    }) {
                        m.materials[k].glass = Some(rec);
                        glass.push(k);
                    }
                }
                // `ped_standard_muv_cutout*` (MASK) takes `min(speculartex.A, tilematerialmap.A)`;
                // any remaining `ped_standard_muv_alpha*` (BLEND) takes `speculartex.A * tilematerialmap.A`.
                let cutout: Vec<usize> = mats
                    .iter()
                    .copied()
                    .filter(|&k| sixng_core::fabric::is_muv_cutout(&m.materials[k].shader_hash) || m.materials[k].alpha_mode == "MASK")
                    .collect();
                for &k in &mats {
                    if !cutout.contains(&k)
                        && !glass.contains(&k)
                        && (sixng_core::fabric::is_muv_alpha(&m.materials[k].shader_hash) || m.materials[k].alpha_mode == "BLEND")
                    {
                        glass.push(k);
                    }
                }
                let spec = slot_rgba_map(&mat, &[cache, shaped.as_path()], sixng_core::fabric::SPECULAR_PARAM);
                let spec_arg = spec.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice()));
                let spec2 = slot_rgba_map(&mat, &[cache, shaped.as_path()], sixng_core::fabric::SPECULAR2_PARAM);
                let spec2_arg = spec2.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice()));
                let stitch_atlas = (fab.stitches.blend > 0.0).then(|| crate::fabric::stitch_atlas(game).ok()).flatten();
                let normal = stitch_atlas.as_ref().and_then(|_| {
                    m.materials[mi]
                        .normal
                        .and_then(|ni| m.images.get(ni))
                        .and_then(|im| {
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
                        .or_else(|| {
                            let png = mat.slots.iter().find(|s| s.role == "normal").and_then(|s| s.png.as_ref())?;
                            let img = [cache, shaped.as_path()].iter().find_map(|r| image::open(r.join(png)).ok())?.to_rgba8();
                            let (nw, nh) = img.dimensions();
                            Some((nw, nh, img.into_raw()))
                        })
                });
                let preset_id = f.preset.unwrap_or(0);
                if let Some(main) = crate::fabric::bake(
                    m,
                    &mats,
                    &by_vertex,
                    &glass,
                    &cutout,
                    i,
                    spec_arg,
                    spec2_arg,
                    normal,
                    &fab,
                    stitch_atlas,
                    preset_id,
                    &|w, h| sub_material_map(&mat, &[cache, shaped.as_path()], w, h),
                    detail,
                ) {
                    m.images[i].key = format!("{}#fabric4_{:08x}{}", m.images[i].key, preset_id, if main.is_some() { "d" } else { "" });
                    if let Some((tile, scale, rot)) = main.and_then(|s| fab.detail(s)) {
                        let (w, h, px) = tile.rgba();
                        m.images.push(glb::Image { key: format!("{}#tile", m.images[i].key), mips: glb::mip_chain(w, h, px), srgb: false, bc: None });
                        let d = glb::Detail { image: m.images.len() - 1, scale, rot, mean: tile.mean() };
                        for &k in &mats {
                            m.materials[k].detail = Some(d);
                        }
                    }
                    continue;
                }
            }
            let by_texture = sub_material_map(&m.materials[mi], &[cache, shaped.as_path()], 1, 1).is_some();
            for (level, (w, h)) in dims.into_iter().enumerate() {
                let ids = if by_texture { sub_material_map(&m.materials[mi], &[cache, shaped.as_path()], w, h) } else { None };
                let px = &mut m.images[i].mips[level].2;
                for (k, t) in px.chunks_exact_mut(4).enumerate() {
                    // the fabric shade is mid grey (about 125) on plain cloth
                    let g = t[1] as f32 / 125.0;
                    // by vertex: the texture keeps the shade alone, the colour is the vertex tint
                    let c = match &ids {
                        Some(v) => f.subs.get(v[k] as usize).copied().flatten().or(f.subs[0]).unwrap_or(first),
                        None => [255; 3],
                    };
                    for ch in 0..3 {
                        t[ch] = (c[ch] as f32 * g).min(255.0) as u8;
                    }
                }
            }
            if !by_texture {
                let lin = |v: u8| {
                    let x = v as f32 / 255.0;
                    ((if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }) * 255.0 + 0.5) as u8
                };
                // every material that shares this base texture
                let mats: Vec<usize> = (0..m.materials.len()).filter(|&k| m.materials[k].base == Some(i)).collect();
                for me in m.meshes.iter_mut().filter(|me| me.material.is_some_and(|k| mats.contains(&k))) {
                    for v in &mut me.verts {
                        let s = ((v.col[1] >> 2) & 7) as usize;
                        let c = f.subs.get(s).copied().flatten().or(f.subs[0]).unwrap_or(first);
                        v.tint = [lin(c[0]), lin(c[1]), lin(c[2]), 255];
                    }
                }
            }
            m.images[i].key = format!("{}#preset{:?}", m.images[i].key, f.subs);
        }
        if !done.is_empty() {
            return true;
        }
    }
    let pal = f.tint.and_then(|(h, rows)| sixng_core::pedtint::palettes(game).ok()?.get(&h).map(|p| (p, rows)));
    // `ped_tint_generic_clean` rows are often placeholders the game fills at
    // run time: such a row counts only when it is the colour the item's
    // colour tag names.
    let generic = f.tint.is_some_and(|t| t.0 == 0xa7c8_d8e0);
    let pal = pal.filter(|(p, rows)| !generic || f.tag.is_none_or(|t| sixng_core::pedtint::nearest_word(p.sample(rows[0], 128)) == t));
    let word = f.tag.and_then(|t| sixng_core::pedtint::COLOUR_WORDS.iter().find(|w| w.0 == t)).map(|w| w.1);
    // the fabric shade is mid grey (about 125) on plain cloth: the colour is kept there
    let flat = |c: [u8; 3]| -> [[u8; 3]; 256] { std::array::from_fn(|v| c.map(|x| ((x as f32) * (v as f32 / 125.0)).min(255.0) as u8)) };
    let lut: [[u8; 3]; 256] = match (f.colour, pal, word) {
        (Some(c), _, _) => flat(c),
        (None, Some((p, rows)), _) => std::array::from_fn(|v| p.sample(rows[0], v as u8)),
        (None, None, Some(c)) => flat(c),
        (None, None, None) => {
            // Nothing in the install gives this item a colour: its own
            // textures are missing and it stores no preset, tint row, flat
            // colour or colour tag (19 items in the 292 named characters'
            // default looks, mostly watches). A neutral dark grey instead of
            // white; not the game's colour. Not skin: the body takes the
            // face's skin tone later, and a grey tint would darken it.
            if !f.body && !f.head {
                bare_tint(m, |_| BARE_FALLBACK);
            }
            return false;
        }
    };
    let mut done = std::collections::HashSet::new();
    // clothing whose textures are not in the install: the colour of plain
    // cloth (shade 125) per vertex
    if bare_tint(m, |_| lut[125]) {
        done.insert(usize::MAX);
    }
    // and materials whose colour slot binds a tint data map rather than a
    // colour (`packed_tint_map`: the shared jewellery map of about 300
    // materials), or a non-MUV neutral-greyscale sRGB diffuse with a real
    // non-placeholder wardrobe tint (e.g. `ped_standard_cutout_secmo` chains).
    let packed: Vec<usize> = m
        .materials
        .iter()
        .filter(|x| !x.ped_shade)
        .filter_map(|x| x.base)
        .filter(|&i| m.images.get(i).is_some_and(|im| im.bc.is_none() && im.mips.first().is_some_and(|l| packed_tint_map(&l.2))))
        .collect();
    let srgb_grey: Vec<usize> = if !generic && f.colour.is_none() && pal.is_some() {
        m.materials
            .iter()
            .filter(|x| {
                !x.ped_shade
                    && !sixng_core::fabric::is_muv_shader(&x.shader_hash)
                    && !sixng_core::skinspec::is_skin_shader(&x.shader_hash)
                    && !sixng_core::skinspec::is_eye_or_cap_shader(&x.shader_hash)
            })
            .filter_map(|x| x.base)
            .filter(|&i| {
                m.images.get(i).is_some_and(|im| {
                    im.bc.is_none()
                        && !im.key.contains("_tint_")
                        && !im.key.contains("_atint_")
                        && im.mips.first().is_some_and(|l| sixng_core::pedtint::is_neutral_greyscale_mask(&l.2))
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let bases: Vec<usize> = m.materials.iter().filter(|x| x.ped_shade).filter_map(|x| x.base).chain(packed).chain(srgb_grey.iter().copied()).collect();
    for i in bases {
        if !done.insert(i) {
            continue;
        }
        let Some(im) = m.images.get_mut(i).filter(|im| im.bc.is_none()) else { continue };
        // Already palette-baked by `export.rs` (`ExportOptions::ped_tints`): never re-tint.
        if im.key.contains("_tint_") || im.key.contains("_atint_") {
            continue;
        }
        if srgb_grey.contains(&i) {
            if let Some((p, rows)) = pal {
                for (_, _, px) in im.mips.iter_mut() {
                    *px = sixng_core::pedtint::bake_tint_3row_srgb(px, p, rows, true);
                }
                im.key = format!("{}#srgb_tint_{:?}", im.key, f.tint);
                continue;
            }
        }
        let three_row = f.colour.is_none()
            && pal.is_some_and(|(_, rows)| rows[1] != 255 || rows[2] != 255)
            && im.mips.first().is_some_and(|l| {
                l.2.chunks_exact(4).step_by(7).any(|t| t[0].abs_diff(t[1]) > 8 || t[2].abs_diff(t[1]) > 8)
            });
        if let (true, Some((p, rows))) = (three_row, pal) {
            for (_, _, px) in im.mips.iter_mut() {
                *px = sixng_core::pedtint::bake_animal_tint(px, p, rows);
            }
        } else {
            for (_, _, px) in im.mips.iter_mut() {
                for t in px.chunks_exact_mut(4) {
                    let c = lut[t[1] as usize];
                    t[0] = c[0];
                    t[1] = c[1];
                    t[2] = c[2];
                }
            }
        }
        im.key = format!("{}#{:?}{:?}", im.key, f.colour, f.tint);
    }
    !done.is_empty()
}

/// Whether RGBA8 texels are a tint data map in the layout of the clothing
/// shade map (`sixng_core::pedtint`): R and B are each off or full (they
/// pick the region), G is the shade. The jewellery map (texture
/// d01c36ca7ea7eef4, bound as `diffusetex`) is one: orange (255, 110, 0),
/// blue (0, 110, 255) and green (0, 110, 0) regions. Needs most texels to
/// have R or B full, so a black colour map does not count. Which of the
/// three tint rows each region takes is not decoded (as for the clothing
/// shade map): the map is coloured with tint 0.
fn packed_tint_map(px: &[u8]) -> bool {
    let edge = |v: u8| v <= 12 || v >= 243;
    let (mut n, mut ok, mut lit) = (0usize, 0usize, 0usize);
    for t in px.chunks_exact(4).filter(|t| t[3] > 0) {
        n += 1;
        ok += usize::from(edge(t[0]) && edge(t[2]));
        lit += usize::from(t[0] >= 243 || t[2] >= 243);
    }
    // (98 % on the jewellery map: block compression blends region edges)
    n > 0 && ok * 100 >= n * 95 && lit * 2 >= n
}

/// sRGB colour of clothing that has no texture in the install and no colour
/// in its item either (see `colour_part`).
const BARE_FALLBACK: [u8; 3] = [88, 88, 88];

/// Colour the ped clothing materials that have no base texture (their
/// textures are not in the install; `glb` marks them `ped_shade`) with a
/// vertex tint, `colour(raw vertex colour)` in sRGB. Returns whether any
/// was coloured.
fn bare_tint(m: &mut glb::Model, colour: impl Fn([u8; 4]) -> [u8; 3]) -> bool {
    let lin = |v: u8| {
        let x = v as f32 / 255.0;
        ((if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }) * 255.0 + 0.5) as u8
    };
    let bare: Vec<usize> = (0..m.materials.len()).filter(|&k| m.materials[k].ped_shade && m.materials[k].base.is_none()).collect();
    for &k in &bare {
        let a = m.materials[k].base_factor[3];
        m.materials[k].base_factor = [1.0, 1.0, 1.0, a];
    }
    for me in m.meshes.iter_mut().filter(|me| me.material.is_some_and(|k| bare.contains(&k))) {
        for v in &mut me.verts {
            let c = colour(v.col);
            v.tint = [lin(c[0]), lin(c[1]), lin(c[2]), 255];
        }
    }
    !bare.is_empty()
}

/// Attached accessories (a watch, a ring) are modelled at their own root
/// bone (`Watch_Root`, at the authoring origin under the feet) and carry
/// attach bones under the body's bones (`Watch_L_Wrist` under the wrist)
/// that no vertex uses (`sixng_core::outfit::accessory_attach`). The game
/// moves the root onto an attach bone; do the same in the bind pose, so the
/// part sits on the body in the merged model. Parts modelled in place
/// (their vertices are near the bones that move them) are left alone.
fn place_attached(m: &mut glb::Model, skin2: &[glb::ExtraSkin]) -> Option<usize> {
    use glam::{Mat4, Vec3};
    if m.joints.is_empty() || m.meshes.iter().any(|me| !me.skinned) {
        return None;
    }
    let mut used = vec![false; m.joints.len()];
    for (mi, me) in m.meshes.iter().enumerate() {
        let ex = skin2.get(mi);
        for (vi, v) in me.verts.iter().enumerate() {
            for k in 0..4 {
                if v.weights[k] > 0 {
                    if let Some(u) = used.get_mut(v.joints[k] as usize) {
                        *u = true;
                    }
                }
            }
            if let Some((j1, w1)) = ex.and_then(|e| e.for_vert(vi)) {
                for k in 0..4 {
                    if w1[k] > 0 {
                        if let Some(u) = used.get_mut(j1[k] as usize) {
                            *u = true;
                        }
                    }
                }
            }
        }
    }
    let bind = |i: usize| Mat4::from_cols_array(&m.joints[i].ibm).inverse();
    let names: Vec<&str> = m.joints.iter().map(|j| j.name.as_str()).collect();
    let parents: Vec<Option<usize>> = m.joints.iter().map(|j| j.parent).collect();
    let pos: Vec<[f32; 3]> = (0..m.joints.len()).map(|i| bind(i).transform_point3(Vec3::ZERO).to_array()).collect();
    let c = (Vec3::from(m.bbox[0]) + Vec3::from(m.bbox[1])) * 0.5;
    let (root, at) = sixng_core::outfit::accessory_attach(&names, &parents, &pos, &used, c.to_array())?;
    let t = bind(at) * bind(root).inverse();
    if !t.is_finite() {
        return None;
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for me in &mut m.meshes {
        let mut sum = Vec3::ZERO;
        for v in &mut me.verts {
            let p = t.transform_point3(Vec3::from(v.pos));
            v.pos = p.to_array();
            v.nrm = t.transform_vector3(Vec3::from(v.nrm)).normalize_or_zero().to_array();
            let tn = t.transform_vector3(Vec3::new(v.tan[0], v.tan[1], v.tan[2])).normalize_or_zero();
            v.tan = [tn.x, tn.y, tn.z, v.tan[3]];
            sum += p;
            lo = lo.min(p);
            hi = hi.max(p);
        }
        me.centre = (sum / me.verts.len().max(1) as f32).to_array();
    }
    if lo.x <= hi.x {
        m.bbox = [lo.to_array(), hi.to_array()];
    }
    Some(at)
}

/// Bind every part of an outfit to one skeleton, so the renderer can pose
/// the whole character. The parts' joint lists all start with the shared
/// ped skeleton; that prefix becomes the model's skeleton, in its bind pose
/// (the vertices already hold the body shape). A vertex on a part's own
/// helper bone goes to the nearest ancestor in the shared skeleton, and an
/// attached accessory to the bone it was moved onto. Returns whether a
/// skeleton was found.
/// Rebind an animal's parts onto the root's skeleton by bone name, appending
/// any extra bones from the parts (such as a head drawable's `FACIAL_*` and
/// `CTRL_analog_*` facial-expression bones) under their matched parent bone.
/// Weights are scaled to sum to 255. Returns the meshes bound.
fn rig_by_name(m: &mut glb::Model, parts: &[(std::ops::Range<usize>, Vec<glb::Joint>)]) -> usize {
    if m.joints.is_empty() {
        return 0;
    }
    let mut by_name: HashMap<String, usize> = m.joints.iter().enumerate().map(|(i, j)| (j.name.clone(), i)).rev().collect();
    let mut bound = 0;
    for (range, pj) in parts.iter().filter(|p| !p.1.is_empty()) {
        let mut map: Vec<u16> = vec![0; pj.len()];
        for j in 0..pj.len() {
            if let Some(&idx) = by_name.get(&pj[j].name) {
                map[j] = idx as u16;
            } else if let Some(p) = pj[j].parent.filter(|&p| p < j) {
                let mp = map[p] as usize;
                let idx = m.joints.len();
                m.joints.push(glb::Joint {
                    name: pj[j].name.clone(),
                    parent: Some(mp),
                    local: pj[j].local,
                    ibm: pj[j].ibm,
                });
                by_name.insert(pj[j].name.clone(), idx);
                map[j] = idx as u16;
            } else {
                map[j] = std::iter::successors(Some(j), |&x| pj[x].parent.filter(|&p| p != x && p < pj.len()))
                    .take(64)
                    .find_map(|x| by_name.get(&pj[x].name).copied())
                    .unwrap_or(0) as u16;
            }
        }
        let maps: Vec<u16> = map;
        for mi in range.clone() {
            let Some(me) = m.meshes.get_mut(mi) else { continue };
            for v in &mut me.verts {
                let tot: u32 = v.weights.iter().map(|w| *w as u32).sum();
                if tot == 0 {
                    v.joints = [0; 4];
                    v.weights = [255, 0, 0, 0];
                    continue;
                }
                let mut w: [u32; 4] = std::array::from_fn(|k| v.weights[k] as u32 * 255 / tot);
                w[0] += 255 - w.iter().sum::<u32>();
                for k in 0..4 {
                    v.joints[k] = if w[k] > 0 { maps.get(v.joints[k] as usize).copied().unwrap_or(0) } else { 0 };
                    v.weights[k] = w[k] as u8;
                }
            }
            me.skinned = true;
            bound += 1;
        }
    }
    // Parts without bones (eyes, teeth, tongue): each vertex rides on the
    // strongest bone of the bound vertex nearest to its mesh's middle.
    let skinned: Vec<([f32; 3], u16)> = m
        .meshes
        .iter()
        .filter(|me| me.skinned)
        .flat_map(|me| me.verts.iter().map(|v| (v.pos, v.joints[(0..4).max_by_key(|&k| v.weights[k]).unwrap_or(0)])))
        .collect();
    if skinned.is_empty() {
        return bound;
    }
    for (range, _) in parts.iter().filter(|p| p.1.is_empty()) {
        for mi in range.clone() {
            let Some(me) = m.meshes.get_mut(mi).filter(|me| !me.verts.is_empty()) else { continue };
            let n = me.verts.len() as f32;
            let c = me.verts.iter().fold([0.0f32; 3], |a, v| [a[0] + v.pos[0] / n, a[1] + v.pos[1] / n, a[2] + v.pos[2] / n]);
            let d = |p: &[f32; 3]| (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2);
            let Some(j) = skinned.iter().min_by(|a, b| d(&a.0).total_cmp(&d(&b.0))).map(|x| x.1) else { continue };
            for v in &mut me.verts {
                v.joints = [j, 0, 0, 0];
                v.weights = [255, 0, 0, 0];
            }
            me.skinned = true;
            bound += 1;
        }
    }
    bound
}

fn rig_character(
    m: &mut glb::Model,
    parts: &[(std::ops::Range<usize>, Vec<glb::Joint>, Option<usize>)],
    parts_skin2: &[Vec<glb::ExtraSkin>],
    skin: &[std::ops::Range<usize>],
) -> bool {
    use glam::Mat4;
    // the shared skeleton: the shortest full-size joint list, where the
    // other parts' lists begin with the same names
    let Some(n) = parts.iter().map(|p| p.1.len()).filter(|&n| n >= 400).min() else { return false };
    let Some(canon) = parts.iter().find(|p| p.1.len() == n).map(|p| &p.1) else { return false };
    let mut joints: Vec<glb::Joint> = canon.iter().map(|j| glb::Joint { name: j.name.clone(), parent: j.parent.filter(|&p| p < n), local: j.local, ibm: j.ibm }).collect();
    // bind pose: local = inverse(parent bind) * bind
    let bind: Vec<Mat4> = joints.iter().map(|j| Mat4::from_cols_array(&j.ibm).inverse()).collect();
    for i in 0..n {
        let local = match joints[i].parent {
            Some(p) => bind[p].inverse() * bind[i],
            None => bind[i],
        };
        if local.is_finite() {
            joints[i].local = local.to_cols_array();
        }
    }
    // vertices that hang mostly on a part's own helper bones: (mesh, vertex)
    let mut helper: Vec<(usize, usize)> = Vec::new();
    for (pi, (range, pj, attached)) in parts.iter().enumerate() {
        let part_s2 = parts_skin2.get(pi);
        let same = pj.len() >= n && (0..n).all(|i| pj[i].name == joints[i].name);
        if std::env::var_os("SIXNG_DEBUG_RIG").is_some() {
            let first = (0..n.min(pj.len())).find(|&i| pj[i].name != joints[i].name);
            eprintln!("[rig] meshes {range:?}: {} joints (shared {n}), same {same}, first difference {:?}, attached {attached:?}, mesh {:?}", pj.len(), first.map(|i| (i, &pj[i].name, &joints[i].name)), m.meshes.get(range.start).map(|x| (&x.name, x.skinned, x.verts.len())));
        }
        if !same {
            continue;
        }
        // joint of this part -> joint of the shared skeleton
        let up = |mut j: usize| -> u16 {
            let mut guard = 0;
            while j >= n && guard < 64 {
                match pj.get(j).and_then(|x| x.parent) {
                    Some(p) if p != j => j = p,
                    _ => return 0,
                }
                guard += 1;
            }
            j.min(n - 1) as u16
        };
        if std::env::var_os("SIXNG_DEBUG_RIG").is_some() {
            let mut seen = std::collections::BTreeSet::new();
            for me in range.clone().filter_map(|mi| m.meshes.get(mi)) {
                for v in &me.verts {
                    for k in 0..4 {
                        if v.weights[k] > 0 && v.joints[k] as usize >= n {
                            seen.insert(v.joints[k] as usize);
                        }
                    }
                }
            }
            for j in seen.iter().take(12) {
                let chain: Vec<String> = std::iter::successors(Some(*j), |&x| pj.get(x).and_then(|q| q.parent).filter(|&p| p != x)).take(6).map(|x| format!("{}#{x}", pj[x].name)).collect();
                eprintln!("[rig]   own joint {} -> {} | chain {chain:?}", pj[*j].name, joints[up(*j) as usize].name);
            }
        }
        // The face rig's own bones (eyeballs, irises, tongue: `FB_...`,
        // `FACIAL_...`) hang from the head, and their parts must stay with
        // it; the nearest body skin under an eye is the neck.
        let face = |j: usize| std::iter::successors(Some(j), |&x| pj.get(x).and_then(|q| q.parent).filter(|&p| p != x && x >= n)).take(64).any(|x| pj.get(x).is_some_and(|q| q.name.starts_with("FB_") || q.name.starts_with("FACIAL_")));
        // The eyeball bones (`FB_L_Eyeball`, its roll, iris and pupil, and
        // the right side's) join the shared skeleton under the head, so
        // the Pose controls can turn the eyes. Parents come first in a
        // joint list, so one pass in order places each under its own.
        let mut eye: HashMap<usize, u16> = HashMap::new();
        for j in n..pj.len() {
            if !pj[j].name.starts_with("FB_") {
                continue;
            }
            let at = match joints.iter().position(|q| q.name == pj[j].name) {
                Some(i) => i,
                None => {
                    let parent = pj[j].parent.filter(|&p| p != j).map_or(0, |p| eye.get(&p).copied().unwrap_or_else(|| up(p))) as usize;
                    let local = Mat4::from_cols_array(&joints[parent].ibm) * Mat4::from_cols_array(&pj[j].ibm).inverse();
                    joints.push(glb::Joint { name: pj[j].name.clone(), parent: Some(parent), local: if local.is_finite() { local.to_cols_array() } else { pj[j].local }, ibm: pj[j].ibm });
                    joints.len() - 1
                }
            };
            eye.insert(j, at as u16);
        }
        let to_shared = |j: usize| eye.get(&j).copied().unwrap_or_else(|| up(j));
        let fixed = attached.map(|a| up(a));
        for mi in range.clone() {
            let Some(me) = m.meshes.get_mut(mi) else { continue };
            let ex = part_s2.and_then(|s| s.get(mi - range.start));
            for (vi, v) in me.verts.iter_mut().enumerate() {
                if let Some(a) = fixed {
                    v.joints = [a, 0, 0, 0];
                    v.weights = [255, 0, 0, 0];
                    continue;
                }
                let (j1, w1) = ex.and_then(|e| e.for_vert(vi)).unwrap_or(([0; 4], [0; 4]));
                let mut tot: u32 = 0;
                let mut orphan_own: u32 = 0;
                // Remap all 8 influences onto the shared skeleton, combining
                // duplicate shared bones before keeping the top 4 for GPU skinning.
                let mut merged: [(u16, u32); 8] = [(0, 0); 8];
                let mut mlen: usize = 0;
                for (j, w) in v.joints.into_iter().zip(v.weights).chain(j1.into_iter().zip(w1)) {
                    if w == 0 {
                        continue;
                    }
                    let wu = w as u32;
                    tot += wu;
                    let ji = j as usize;
                    let sj = to_shared(ji);
                    // Only genuinely root-orphaned part-own bones (whose parent
                    // chain resolves to root `0` rather than an anatomical shared
                    // bone) need nearest-skin fallback; properly parented helpers
                    // (`PH_*`, `GM_*`, `SEC_*`, `EarRig_*`) keep `to_shared(ji)`.
                    if ji >= n && sj == 0 && !face(ji) {
                        orphan_own += wu;
                    }
                    if let Some(slot) = merged[..mlen].iter_mut().find(|x| x.0 == sj) {
                        slot.1 += wu;
                    } else if mlen < merged.len() {
                        merged[mlen] = (sj, wu);
                        mlen += 1;
                    }
                }
                if tot == 0 {
                    // an unskinned vertex stays with the root
                    v.joints = [0; 4];
                    v.weights = [255, 0, 0, 0];
                    continue;
                }
                if orphan_own * 2 >= tot {
                    helper.push((mi, vi));
                }
                merged[..mlen].sort_by(|a, b| b.1.cmp(&a.1));
                let keep = mlen.min(4);
                let kept_tot: u32 = merged[..keep].iter().map(|x| x.1).sum::<u32>().max(1);
                let mut w: [u32; 4] = [0; 4];
                let mut js: [u16; 4] = [0; 4];
                for k in 0..keep {
                    js[k] = merged[k].0;
                    w[k] = merged[k].1 * 255 / kept_tot;
                }
                let rest = 255 - w.iter().sum::<u32>();
                w[0] += rest;
                for k in 0..4 {
                    v.joints[k] = if w[k] > 0 { js[k] } else { 0 };
                    v.weights[k] = w[k] as u8;
                }
            }
            me.skinned = true;
        }
    }
    // Fallback strictly for vertices skinned to genuinely root-orphaned part
    // helper bones (`to_shared(j) == 0`): copy weights from the nearest body
    // skin vertex so they do not stay frozen at root. Properly parented garment
    // and accessory helper bones (`PH_*`, `GM_*`, `SEC_*`, `EarRig_*`) already
    // resolve via `to_shared(j)` and must NOT be clobbered by nearby unrelated
    // body skin (e.g., eyewear temples near neck or pelvis/tail near thighs).
    if !helper.is_empty() {
        const CELL: f32 = 0.03;
        let key = |p: [f32; 3]| ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32, (p[2] / CELL).floor() as i32);
        let mut grid: HashMap<(i32, i32, i32), Vec<([f32; 3], [u16; 4], [u8; 4])>> = HashMap::new();
        let in_skin = |mi: usize| skin.iter().any(|r| r.contains(&mi));
        for mi in skin.iter().cloned().flatten() {
            let Some(me) = m.meshes.get(mi).filter(|me| me.skinned) else { continue };
            for v in &me.verts {
                grid.entry(key(v.pos)).or_default().push((v.pos, v.joints, v.weights));
            }
        }
        if !grid.is_empty() {
            for (mi, vi) in helper {
                if in_skin(mi) {
                    continue;
                }
                let Some(v) = m.meshes.get_mut(mi).and_then(|me| me.verts.get_mut(vi)) else { continue };
                let k = key(v.pos);
                let mut best: Option<(f32, [u16; 4], [u8; 4])> = None;
                for r in 1..=5i32 {
                    for x in -r..=r {
                        for y in -r..=r {
                            for z in -r..=r {
                                // only the new shell of cells
                                if x.abs().max(y.abs()).max(z.abs()) != r && r > 1 {
                                    continue;
                                }
                                for (p, j, w) in grid.get(&(k.0 + x, k.1 + y, k.2 + z)).into_iter().flatten() {
                                    let d = (p[0] - v.pos[0]).powi(2) + (p[1] - v.pos[1]).powi(2) + (p[2] - v.pos[2]).powi(2);
                                    if best.is_none_or(|b| d < b.0) {
                                        best = Some((d, *j, *w));
                                    }
                                }
                            }
                        }
                    }
                    // a hit within the shells searched so far is the nearest
                    if best.is_some_and(|b| b.0.sqrt() <= (r - 1).max(1) as f32 * CELL) {
                        break;
                    }
                }
                if let Some((_, j, w)) = best {
                    v.joints = j;
                    v.weights = w;
                }
            }
        }
    }
    m.joints = joints;
    true
}

/// The head's jaw shape keys on the teeth, tongue and inner mouth (see
/// `sixng_core::jawkeys`): the vertices skinned under `FB_Jaw` get a key of
/// the same name that moves them with the chin. The model is Y up, Z forward;
/// the fit works Z up, -Y forward. Returns the number of keys, or `None`
/// when the model has no jaw bone, head keys or teeth.
fn teeth_follow_jaw(m: &mut glb::Model) -> Option<usize> {
    use sixng_core::jawkeys;
    let jaw = m.joints.iter().position(|j| j.name.eq_ignore_ascii_case("FB_Jaw"))?;
    let under: Vec<bool> = (0..m.joints.len())
        .map(|i| std::iter::successors(Some(i), |&x| m.joints[x].parent.filter(|&p| p != x)).take(256).any(|x| x == jaw))
        .collect();
    let zup = |p: [f32; 3]| [p[0], -p[2], p[1]];
    let yup = |p: [f32; 3]| [p[0], p[2], -p[1]];
    let pivot = zup(glam::Mat4::from_cols_array(&m.joints[jaw].ibm).inverse().w_axis.truncate().to_array());
    let weight = |v: &glb::Vertex| -> f32 {
        let all: u32 = v.weights.iter().map(|&w| w as u32).sum();
        let on: u32 = (0..4).filter(|&k| under.get(v.joints[k] as usize).copied().unwrap_or(false)).map(|k| v.weights[k] as u32).sum();
        if all > 0 { on as f32 / all as f32 } else { 0.0 }
    };
    let jaw_w: Vec<Option<Vec<f32>>> = m.meshes.iter().map(|me| me.skinned.then(|| me.verts.iter().map(weight).collect::<Vec<f32>>()).filter(|w| w.iter().any(|&x| x > 0.0))).collect();
    let head = m.meshes.iter().position(|me| me.morphs.iter().any(|x| x.0.starts_with("face_")))?;
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for (mi, me) in m.meshes.iter().enumerate().filter(|x| x.0 != head) {
        let Some(w) = &jaw_w[mi] else { continue };
        for (v, &x) in me.verts.iter().zip(w) {
            if x > 0.5 {
                let p = zup(v.pos);
                for a in 0..3 {
                    lo[a] = lo[a].min(p[a]);
                    hi[a] = hi[a].max(p[a]);
                }
            }
        }
    }
    if lo[0] > hi[0] {
        return None;
    }
    let hm = &m.meshes[head];
    let hpos: Vec<[f32; 3]> = hm.verts.iter().map(|v| zup(v.pos)).collect();
    let hmorphs: Vec<(String, Vec<[f32; 3]>)> = hm.morphs.iter().map(|(n, d)| (n.clone(), d.iter().map(|&x| zup(x)).collect())).collect();
    let hw = jaw_w[head].clone().unwrap_or_else(|| vec![0.0; hpos.len()]);
    let (_, keys) = jawkeys::fit_keys(pivot, &hpos, &hw, &hmorphs, lo, hi).ok()?;
    if keys.is_empty() {
        return Some(0);
    }
    for (mi, me) in m.meshes.iter_mut().enumerate() {
        let Some(w) = &jaw_w[mi] else { continue };
        let pos: Vec<[f32; 3]> = me.verts.iter().map(|v| zup(v.pos)).collect();
        let mut morphs: Vec<(String, Vec<[f32; 3]>)> = me.morphs.iter().map(|(n, d)| (n.clone(), d.iter().map(|&x| zup(x)).collect())).collect();
        jawkeys::add_keys(&mut morphs, &keys, pivot, &pos, w);
        me.morphs = morphs.into_iter().map(|(n, d)| (n, d.into_iter().map(yup).collect())).collect();
    }
    Some(keys.len())
}

/// How far out each shown garment is worn, for hiding what is under it:
/// tops, bottoms and one-pieces start at 1 and jackets at 8; an item whose
/// hide masks name the region layer of another shown garment (an open
/// shirt naming the t-shirt under it) is put one level over that one.
fn garment_levels(shown: impl Iterator<Item = u64>, fx: &HashMap<u64, PartFx>) -> HashMap<u64, u8> {
    let shown: Vec<u64> = shown.filter(|o| fx.get(o).is_some_and(|f| f.layer > 0)).collect();
    let mut level: HashMap<u64, u8> = shown.iter().map(|o| (*o, if fx[o].layer == 2 { 8 } else { 1 })).collect();
    // a few rounds settle chains (jacket over shirt over t-shirt); two items
    // that name each other's layer say nothing about which is over
    for _ in 0..shown.len() {
        let mut changed = false;
        for &x in &shown {
            for &y in &shown {
                let (fx_x, fx_y) = (&fx[&x], &fx[&y]);
                if x != y && fx_y.region_layer != 0 && fx_x.hides.iter().any(|h| h.0 == fx_y.region_layer)
                    && !(fx_x.region_layer != 0 && fx_y.hides.iter().any(|h| h.0 == fx_x.region_layer))
                    && level[&x] <= level[&y]
                {
                    level.insert(x, level[&y] + 1);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    level
}

/// A skin mesh that carries no regions (an anatomical insert: the genitals,
/// the nipples) takes, per vertex, the region of the nearest vertex of a body
/// skin mesh of the same layer that does, so the hide masks that cover that
/// skin cover the insert too. Returns how many vertices took a region.
fn inherit_skin_regions(m: &mut glb::Model, region_parts: &[(std::ops::Range<usize>, u32, u64)], skin: &[std::ops::Range<usize>]) -> usize {
    let has = |m: &glb::Model, r: &std::ops::Range<usize>| r.clone().filter_map(|i| m.meshes.get(i)).any(|me| me.verts.iter().any(|v| v.zone[3] != 0));
    let mut n = 0;
    for (range, layer, _) in region_parts.iter().filter(|p| p.1 != 0 && skin.contains(&p.0)) {
        if has(m, range) {
            continue;
        }
        let donors: Vec<([f32; 3], u8)> = region_parts
            .iter()
            .filter(|p| p.1 == *layer && p.0 != *range && skin.contains(&p.0))
            .flat_map(|p| p.0.clone())
            .filter_map(|i| m.meshes.get(i))
            .flat_map(|me| me.verts.iter().filter(|v| v.zone[3] != 0).map(|v| (v.pos, v.zone[3])))
            .collect();
        if donors.is_empty() {
            continue;
        }
        for i in range.clone() {
            let Some(me) = m.meshes.get_mut(i) else { continue };
            for v in &mut me.verts {
                let d = |q: [f32; 3]| (q[0] - v.pos[0]).powi(2) + (q[1] - v.pos[1]).powi(2) + (q[2] - v.pos[2]).powi(2);
                if let Some(z) = donors.iter().min_by(|a, b| d(a.0).total_cmp(&d(b.0))).map(|x| x.1) {
                    v.zone[3] = z;
                    n += 1;
                }
            }
        }
    }
    n
}

/// Keeps the `inner` meshes behind the `outer` ones after both followed the
/// shaped skin. An inner vertex that lay behind an outer garment's surface on
/// the neutral body (an outer vertex within 6 cm, at most 2 cm to the side
/// along that vertex's normal, turned to face the way the inner vertex does)
/// is put back as far behind it; with several outer surfaces there (a
/// jacket's shell over its pocket bag), the one that asks most; the nearest
/// outer vertex counts however far to the side it is. Vertices only
/// move inward. `unshaped` holds each mesh's positions before shaping.
/// Returns how many vertices moved.
fn keep_layer_order(m: &mut glb::Model, inner: &[std::ops::Range<usize>], outer: &[std::ops::Range<usize>], unshaped: &HashMap<usize, Vec<[f32; 3]>>) -> usize {
    use glam::Vec3;
    const REACH: f32 = 0.06;
    const SIDE: f32 = 0.02;
    let key = |p: Vec3| ((p.x / REACH).floor() as i32, (p.y / REACH).floor() as i32, (p.z / REACH).floor() as i32);
    // outer vertices: neutral position, shaped position, normal
    let mut grid: HashMap<(i32, i32, i32), Vec<(Vec3, Vec3, Vec3)>> = HashMap::new();
    for i in outer.iter().cloned().flatten() {
        let (Some(me), Some(pre)) = (m.meshes.get(i), unshaped.get(&i)) else { continue };
        for (v, q) in me.verts.iter().zip(pre) {
            let n = Vec3::from(v.nrm);
            if (n.length() - 1.0).abs() < 0.1 {
                grid.entry(key(Vec3::from(*q))).or_default().push((Vec3::from(*q), Vec3::from(v.pos), n));
            }
        }
    }
    if grid.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in inner.iter().cloned().flatten() {
        let (Some(me), Some(pre)) = (m.meshes.get_mut(i), unshaped.get(&i)) else { continue };
        for (v, p) in me.verts.iter_mut().zip(pre) {
            let (p, p2, vn) = (Vec3::from(*p), Vec3::from(v.pos), Vec3::from(v.nrm));
            let k = key(p);
            let mut push: Option<(f32, Vec3)> = None;
            let mut nearest: Option<(f32, (Vec3, Vec3, Vec3))> = None;
            // a two-sided garment's inner face points at the body: take the
            // side facing the way the inner garment does (outward). Returns
            // how far the vertex is to move back behind that surface.
            let need = |(q, q2, n): (Vec3, Vec3, Vec3), side: f32| -> Option<(f32, Vec3)> {
                let n = if n.dot(vn) < 0.0 { -n } else { n };
                let d = p - q;
                let s = d.dot(n);
                if s >= 0.0 || (d - n * s).length() > side {
                    return None;
                }
                Some(((p2 - q2).dot(n) - s, n)).filter(|x| x.0 > 0.0)
            };
            for x in -1..=1 {
                for y in -1..=1 {
                    for z in -1..=1 {
                        for &o in grid.get(&(k.0 + x, k.1 + y, k.2 + z)).into_iter().flatten() {
                            let d2 = (p - o.0).length_squared();
                            if d2 >= REACH * REACH {
                                continue;
                            }
                            if nearest.is_none_or(|b| d2 < b.0) {
                                nearest = Some((d2, o));
                            }
                            if let Some(w) = need(o, SIDE).filter(|w| push.is_none_or(|b| w.0 > b.0)) {
                                push = Some(w);
                            }
                        }
                    }
                }
            }
            // the nearest outer vertex counts however far to the side it is
            if let Some(w) = nearest.and_then(|(_, o)| need(o, f32::MAX)).filter(|w| push.is_none_or(|b| w.0 > b.0)) {
                push = Some(w);
            }
            if let Some((need, n)) = push {
                v.pos = (p2 - n * need).to_array();
                moved += 1;
            }
        }
    }
    moved
}

/// Hide the skin triangles that lie right under a garment: a skin vertex is
/// covered when a point of a garment surface is within 9 mm of the line
/// through the vertex along its normal, between `inside` (15 mm for skin;
/// 30 mm for clothes under clothes, which poke further through at the
/// armpits) inside and 50 mm outside the skin; a triangle goes when all
/// three vertices are covered. Returns the number of triangles hidden.
fn hide_covered_skin(m: &mut glb::Model, skin: &[std::ops::Range<usize>], cover: &[std::ops::Range<usize>], inside: f32) -> usize {
    use glam::Vec3;
    let Some(grid) = CoverGrid::new(m, cover) else { return 0 };
    let covered = |p: Vec3, n: Vec3| grid.covered(p, n, inside);
    let mut hidden = 0;
    for i in skin.iter().cloned().flatten() {
        let Some(me) = m.meshes.get_mut(i) else { continue };
        let mut cov: Vec<bool> = me.verts.iter().map(|v| covered(Vec3::from(v.pos), Vec3::from(v.nrm).normalize_or_zero())).collect();
        // Keep the skin for two rings of vertices in from every edge of the
        // covered area, so the skin runs on under the hem (no gap between a
        // shirt and the body). Vertices doubled at texture seams count as
        // one place.
        let place = |p: [f32; 3]| ((p[0] * 2000.0).round() as i32, (p[1] * 2000.0).round() as i32, (p[2] * 2000.0).round() as i32);
        for _ in 0..2 {
            let open: std::collections::HashSet<(i32, i32, i32)> = me.verts.iter().zip(&cov).filter(|(_, c)| !**c).map(|(v, _)| place(v.pos)).collect();
            let mut next = cov.clone();
            for t in me.indices.chunks_exact(3) {
                if t.iter().any(|&i| !cov[i as usize] || open.contains(&place(me.verts[i as usize].pos))) {
                    t.iter().for_each(|&i| next[i as usize] = false);
                }
            }
            cov = next;
        }
        let before = me.indices.len() / 3;
        me.indices = me.indices.chunks_exact(3).filter(|t| !t.iter().all(|&i| cov[i as usize])).flatten().copied().collect();
        hidden += before - me.indices.len() / 3;
    }
    m.triangles = m.triangles.saturating_sub(hidden);
    hidden
}

/// Points on garment surfaces, about 8 mm apart, in 2 cm cells.
struct CoverGrid {
    grid: HashMap<(i32, i32, i32), Vec<glam::Vec3>>,
}

impl CoverGrid {
    const CELL: f32 = 0.02;
    const STEP: f32 = 0.008;

    fn key(p: glam::Vec3) -> (i32, i32, i32) {
        ((p.x / Self::CELL).floor() as i32, (p.y / Self::CELL).floor() as i32, (p.z / Self::CELL).floor() as i32)
    }

    /// None when the meshes have no triangles.
    fn new(m: &glb::Model, cover: &[std::ops::Range<usize>]) -> Option<CoverGrid> {
        use glam::Vec3;
        let mut grid: HashMap<(i32, i32, i32), Vec<Vec3>> = HashMap::new();
        for me in cover.iter().cloned().flatten().filter_map(|i| m.meshes.get(i)) {
            for t in me.indices.chunks_exact(3) {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(me.verts[i as usize].pos));
                let n = (((b - a).length().max((c - a).length()).max((c - b).length()) / Self::STEP).ceil() as usize).clamp(1, 40);
                for i in 0..=n {
                    for j in 0..=(n - i) {
                        let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
                        let p = a + (b - a) * u + (c - a) * v;
                        grid.entry(Self::key(p)).or_default().push(p);
                    }
                }
            }
        }
        (!grid.is_empty()).then_some(CoverGrid { grid })
    }

    /// A garment surface point within 9 mm of the line through `p` along
    /// `n`, between `inside` inside and 50 mm outside.
    fn covered(&self, p: glam::Vec3, n: glam::Vec3, inside: f32) -> bool {
        let k = Self::key(p);
        // cells within 50 mm
        for x in -3..=3 {
            for y in -3..=3 {
                for z in -3..=3 {
                    let Some(v) = self.grid.get(&(k.0 + x, k.1 + y, k.2 + z)) else { continue };
                    for g in v {
                        let d = *g - p;
                        let along = d.dot(n);
                        if (-inside..=0.05).contains(&along) && (d - n * along).length_squared() < 0.009 * 0.009 {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// Hide an anatomical insert (`PartFx::insert`) whole where a garment whose
/// hide masks name the insert's layer lies over most of it (half or more of
/// its vertices, `CoverGrid::covered` from 30 mm inside): the insert stands
/// out of the body and comes through a loose garment (a towel) whose masks
/// leave the skin under it. Returns the number of triangles hidden.
fn hide_covered_inserts(m: &mut glb::Model, inserts: &[(std::ops::Range<usize>, u32)], garments: &[(std::ops::Range<usize>, Vec<u32>)]) -> usize {
    use glam::Vec3;
    let mut hidden = 0;
    for (range, layer) in inserts {
        let cover: Vec<std::ops::Range<usize>> = garments.iter().filter(|g| g.1.contains(layer) && g.0 != *range).map(|g| g.0.clone()).collect();
        let Some(grid) = CoverGrid::new(m, &cover) else { continue };
        let (mut n, mut hit) = (0usize, 0usize);
        for me in range.clone().filter_map(|i| m.meshes.get(i)) {
            for v in &me.verts {
                n += 1;
                hit += grid.covered(Vec3::from(v.pos), Vec3::from(v.nrm).normalize_or_zero(), 0.03) as usize;
            }
        }
        if n > 0 && hit * 2 >= n {
            for i in range.clone() {
                if let Some(me) = m.meshes.get_mut(i) {
                    hidden += me.indices.len() / 3;
                    me.indices.clear();
                }
            }
        }
    }
    m.triangles = m.triangles.saturating_sub(hidden);
    hidden
}

/// Pose the feet for heeled shoes: rotate each foot about its ankle (toes
/// down) and the toes back about the toe joint, by the angle (0 to 44
/// degrees) that puts the most foot-skin vertices within 10 mm of the shoe
/// surface and the fewest below the shoe. Classifies each mesh's joint
/// indices against its own part skeleton (`rig_parts`, before `rig_character`
/// unifies part-own helper bones onto the shared skeleton), so part-own bones
/// at indices `>= shared` (eyes `FB_*`, garment `GM_*`, etc.) never collide
/// with a shoe part's `MH_*_Foot` helper bones on `m.joints`. Returns the
/// angle when one was applied.
fn pose_feet_for_heels(
    m: &mut glb::Model,
    skin: &[std::ops::Range<usize>],
    shoes: &[std::ops::Range<usize>],
    rig_parts: &[(std::ops::Range<usize>, Vec<glb::Joint>, Option<usize>)],
) -> Option<f32> {
    use glam::{Mat4, Vec3};
    let classify = |js: &[glb::Joint], s: &str| -> Option<(Vec3, Vec3, Vec<u8>)> {
        let find = |n: &str| js.iter().position(|j| j.name == n);
        let pos = |i: usize| Mat4::from_cols_array(&js[i].ibm).inverse().transform_point3(Vec3::ZERO);
        let under = |mut i: usize, root: usize| {
            for _ in 0..64 {
                if i == root {
                    return true;
                }
                match js.get(i).and_then(|j| j.parent).filter(|&p| p != i && p < js.len()) {
                    Some(p) => i = p,
                    None => return false,
                }
            }
            false
        };
        let (foot, toe) = (find(&format!("SKEL_{s}_Foot"))?, find(&format!("SKEL_{s}_Toe0"))?);
        let bm_toe = find(&format!("BM_{s}_Toe"));
        let kind: Vec<u8> = (0..js.len())
            .map(|i| {
                if under(i, toe) || bm_toe.is_some_and(|b| under(i, b)) {
                    2
                } else if under(i, foot) {
                    1
                } else {
                    0
                }
            })
            .collect();
        Some((pos(foot), pos(toe), kind))
    };
    let part_for = |mi: usize| -> (&[glb::Joint], Option<usize>) {
        rig_parts
            .iter()
            .find(|(r, _, _)| r.contains(&mi))
            .map(|(_, pj, at)| (pj.as_slice(), *at))
            .unwrap_or((m.joints.as_slice(), None))
    };
    // Pivot positions (ankle, toe) from the first skin mesh's skeleton (or m.joints).
    let pivot_js = skin.iter().cloned().flatten().next().map(|mi| part_for(mi).0).unwrap_or(m.joints.as_slice());
    // per side: ankle, toe joint, and per-mesh joint classification (0 = other, 1 = foot, 2 = toes)
    let mut sides = Vec::new();
    for s in ["L", "R"] {
        let (ankle, toe, _) = classify(pivot_js, s)?;
        let mesh_kinds: Vec<(Vec<u8>, Option<usize>)> = (0..m.meshes.len())
            .map(|mi| {
                let (js, attached) = part_for(mi);
                let kind = classify(js, s).map(|x| x.2).unwrap_or_default();
                (kind, attached)
            })
            .collect();
        sides.push((ankle, toe, mesh_kinds));
    }
    // shoe surface points and the shoes' lowest point
    const CELL: f32 = 0.01;
    let key = |p: Vec3| ((p.x / CELL).floor() as i32, (p.y / CELL).floor() as i32, (p.z / CELL).floor() as i32);
    let mut grid: std::collections::HashSet<(i32, i32, i32)> = Default::default();
    let mut floor = f32::MAX;
    // heights of the shoe surface per 5 mm column (x, z), for the sole's top
    let col = |p: Vec3| ((p.x / 0.005).floor() as i32, (p.z / 0.005).floor() as i32);
    let mut cols: HashMap<(i32, i32), Vec<f32>> = HashMap::new();
    for me in shoes.iter().cloned().flatten().filter_map(|i| m.meshes.get(i)) {
        for t in me.indices.chunks_exact(3) {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(me.verts[i as usize].pos));
            let n = (((b - a).length().max((c - a).length()).max((c - b).length()) / 0.005).ceil() as usize).clamp(1, 40);
            for i in 0..=n {
                for j in 0..=(n - i) {
                    let p = a + (b - a) * (i as f32 / n as f32) + (c - a) * (j as f32 / n as f32);
                    grid.insert(key(p));
                    floor = floor.min(p.y);
                    cols.entry(col(p)).or_default().push(p.y);
                }
            }
        }
    }
    if grid.is_empty() {
        return None;
    }
    // The top of the sole in each column: the top of the lowest slab of
    // surface (walking up from the bottom until a gap of 8 mm). Straps
    // higher up do not count.
    let sole: HashMap<(i32, i32), f32> = cols
        .into_iter()
        .map(|(k, mut ys)| {
            ys.sort_by(|a, b| a.total_cmp(b));
            let mut top = ys[0];
            for y in &ys[1..] {
                if *y - top > 0.008 {
                    break;
                }
                top = *y;
            }
            (k, top)
        })
        .collect();
    // the two transforms of a side: the foot turned `deg` about the ankle,
    // and the toes turned back `toes` about the toe joint
    let mats = |ankle: Vec3, toe: Vec3, deg: f32, toes: f32| -> (Mat4, Mat4) {
        let about = |c: Vec3, a: f32| Mat4::from_translation(c) * Mat4::from_rotation_x(a) * Mat4::from_translation(-c);
        // front is +z and up is +y: a positive turn about x takes +z towards -y (toes down)
        let r1 = about(ankle, deg.to_radians());
        let r2 = about(r1.transform_point3(toe), -toes.to_radians()) * r1;
        (r1, r2)
    };
    let moved = |v: &glb::Vertex, kind: &[u8], attached: Option<usize>, mt: &(Mat4, Mat4)| -> Option<(Vec3, u8)> {
        let p0 = Vec3::from(v.pos);
        if let Some(at) = attached {
            return match kind.get(at) {
                Some(1) => Some((mt.0.transform_point3(p0), 1)),
                Some(2) => Some((mt.1.transform_point3(p0), 2)),
                _ => None,
            };
        }
        let tot: f32 = v.weights.iter().map(|x| *x as f32).sum();
        let (mut p, mut on) = (Vec3::ZERO, 0.0);
        let (mut toes_w, mut foot_w) = (0u32, 0u32);
        for k in 0..4 {
            if v.weights[k] == 0 {
                continue;
            }
            let w = v.weights[k] as f32 / tot.max(1.0);
            p += w * match kind.get(v.joints[k] as usize) {
                Some(1) => {
                    on += w;
                    foot_w += v.weights[k] as u32;
                    mt.0.transform_point3(p0)
                }
                Some(2) => {
                    on += w;
                    toes_w += v.weights[k] as u32;
                    mt.1.transform_point3(p0)
                }
                _ => p0,
            };
        }
        (on > 0.0).then_some((p, if toes_w > foot_w { 2 } else { 1 }))
    };
    // Fit on both feet: skin that sinks into the sole counts against an
    // angle (three times), skin resting on the sole (within 8 mm above it)
    // or touching any shoe surface counts for it.
    let mut best = (0.0f32, 0.0f32, i64::MIN);
    for step in 0..=25 {
        let deg = step as f32 * 2.0;
        for tstep in 0..=((deg / 4.0) as i32 + 3) {
            let toes = tstep as f32 * 4.0;
            let mut score = 0i64;
            for side in &sides {
                let mt = mats(side.0, side.1, deg, toes);
                for mi in skin.iter().cloned().flatten() {
                    let Some(me) = m.meshes.get(mi) else { continue };
                    let (ref kind, attached) = side.2[mi];
                    for v in &me.verts {
                        let Some((p, _)) = moved(v, kind, attached, &mt) else { continue };
                        if p.y < floor - 0.002 {
                            score -= 3;
                            continue;
                        }
                        match sole.get(&col(p)) {
                            Some(top) if p.y < *top - 0.003 => score -= 3,
                            Some(top) if p.y < *top + 0.008 => score += 2,
                            _ => {
                                let k = key(p);
                                if (-1..=1).any(|x| (-1..=1).any(|y| (-1..=1).any(|z| grid.contains(&(k.0 + x, k.1 + y, k.2 + z))))) {
                                    score += 1;
                                }
                            }
                        }
                    }
                }
            }
            if score > best.2 {
                best = (deg, toes, score);
            }
        }
    }
    if best.0 < 4.0 {
        return None;
    }
    for side in &sides {
        let mt = mats(side.0, side.1, best.0, best.1);
        for i in 0..m.meshes.len() {
            if shoes.iter().any(|r| r.contains(&i)) {
                continue;
            }
            let (ref kind, attached) = side.2[i];
            if kind.is_empty() {
                continue;
            }
            let Some(me) = m.meshes.get_mut(i) else { continue };
            for v in &mut me.verts {
                if let Some((p, dominant)) = moved(v, kind, attached, &mt) {
                    // the normal turns with the stronger of the two parts
                    let r = if dominant == 2 { mt.1 } else { mt.0 };
                    v.nrm = r.transform_vector3(Vec3::from(v.nrm)).normalize_or_zero().to_array();
                    v.pos = p.to_array();
                }
            }
        }
    }
    Some(best.0)
}

/// Displacement field of the shaped skin: (neutral position, offset) per
/// skin vertex, in a grid for nearest-point lookups.
struct Wrap {
    pts: Vec<([f32; 3], [f32; 3])>,
    grid: HashMap<(i32, i32, i32), Vec<u32>>,
}

impl Wrap {
    const CELL: f32 = 0.04;
    /// Skin vertices an offset is taken from.
    const NEAR: usize = 16;
    /// Distance (m) below which nearer skin vertices weigh no more.
    const SOFT: f32 = 0.02;

    fn key(p: [f32; 3]) -> (i32, i32, i32) {
        ((p[0] / Self::CELL).floor() as i32, (p[1] / Self::CELL).floor() as i32, (p[2] / Self::CELL).floor() as i32)
    }

    fn new(pts: Vec<([f32; 3], [f32; 3])>) -> Wrap {
        let mut grid: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        for (i, (p, _)) in pts.iter().enumerate() {
            grid.entry(Self::key(*p)).or_default().push(i as u32);
        }
        Wrap { pts, grid }
    }

    /// Offset at a point: the mean of the `NEAR` nearest skin vertices
    /// (searched up to about 30 cm away), weighted 1 / (d² + `SOFT`²). The
    /// softening keeps neighbouring garment points from each taking the
    /// offset of a different single skin vertex, which on a heavy body
    /// left hems jagged. With the point's normal, the offset along it is at
    /// least the largest of those vertices', so where the skin swells
    /// unevenly (a belly at full weight) a garment is not left inside it.
    fn at(&self, p: [f32; 3], n: Option<[f32; 3]>) -> [f32; 3] {
        let best = self.nearest(p);
        if best.is_empty() {
            return [0.0; 3];
        }
        let (mut o, mut wsum) = ([0f32; 3], 0f32);
        for (d2, i) in &best {
            let w = 1.0 / (d2 + Self::SOFT * Self::SOFT);
            let d = self.pts[*i as usize].1;
            for c in 0..3 {
                o[c] += d[c] * w;
            }
            wsum += w;
        }
        let mut o = o.map(|x| x / wsum);
        if let Some(n) = n.filter(|n| (n[0] * n[0] + n[1] * n[1] + n[2] * n[2] - 1.0).abs() < 0.1) {
            let dot = |d: [f32; 3]| d[0] * n[0] + d[1] * n[1] + d[2] * n[2];
            let out = best.iter().map(|(_, i)| dot(self.pts[*i as usize].1)).fold(f32::MIN, f32::max);
            let gap = out - dot(o);
            if out > 0.0 && gap > 0.0 {
                for c in 0..3 {
                    o[c] += n[c] * gap;
                }
            }
        }
        o
    }

    /// The `NEAR` nearest skin vertices (squared distance, index), nearest
    /// first; searched up to about 30 cm away.
    fn nearest(&self, p: [f32; 3]) -> Vec<(f32, u32)> {
        let k = Self::key(p);
        let mut best: Vec<(f32, u32)> = Vec::new();
        let mut r = 1;
        loop {
            best.clear();
            for x in -r..=r {
                for y in -r..=r {
                    for z in -r..=r {
                        if let Some(v) = self.grid.get(&(k.0 + x, k.1 + y, k.2 + z)) {
                            for &i in v {
                                let q = self.pts[i as usize].0;
                                best.push(((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2), i));
                            }
                        }
                    }
                }
            }
            // points found within (r - 1) cells are certainly the nearest
            let sure = ((r - 1) as f32 * Self::CELL).powi(2);
            if best.iter().filter(|b| b.0 <= sure).count() >= Self::NEAR || r >= 8 {
                break;
            }
            r += if best.is_empty() { 2 } else { 1 };
        }
        best.sort_by(|a, b| a.0.total_cmp(&b.0));
        best.truncate(Self::NEAR);
        best
    }

    /// For a part moved as one piece: how much further out than `rigid` the
    /// skin under `p` swelled, along the way from the nearest skin vertex to
    /// `p`; zero where it did not. A necklace on a neck thicker than the
    /// neutral one is opened up by it, so it stays on the skin.
    fn swell(&self, p: [f32; 3], rigid: [f32; 3]) -> [f32; 3] {
        use glam::Vec3;
        let Some(&(_, i)) = self.nearest(p).first() else { return [0.0; 3] };
        let u = (Vec3::from(p) - Vec3::from(self.pts[i as usize].0)).normalize_or_zero();
        if u == Vec3::ZERO {
            return [0.0; 3];
        }
        let more = (Vec3::from(self.at(p, Some(u.to_array()))) - Vec3::from(rigid)).dot(u);
        if more > 0.0 { (u * more).to_array() } else { [0.0; 3] }
    }

    /// Move a part with the skin. Small parts (a watch, glasses, a ring)
    /// move as one piece by the offset at their centre, so they keep their
    /// shape, and only go further out where the skin under them swelled
    /// more (`swell`); larger ones move point by point.
    fn apply(&self, m: &mut glb::Model) {
        use glam::Vec3;
        let size = (Vec3::from(m.bbox[1]) - Vec3::from(m.bbox[0])).length();
        let rigid = (size < 0.3).then(|| self.at(((Vec3::from(m.bbox[0]) + Vec3::from(m.bbox[1])) * 0.5).to_array(), None));
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for me in &mut m.meshes {
            let mut sum = Vec3::ZERO;
            for v in &mut me.verts {
                let o = match rigid {
                    Some(r) => {
                        let s = self.swell(v.pos, r);
                        [r[0] + s[0], r[1] + s[1], r[2] + s[2]]
                    }
                    None => self.at(v.pos, Some(v.nrm)),
                };
                for c in 0..3 {
                    v.pos[c] += o[c];
                }
                let p = Vec3::from(v.pos);
                sum += p;
                lo = lo.min(p);
                hi = hi.max(p);
            }
            me.centre = (sum / me.verts.len().max(1) as f32).to_array();
        }
        if lo.x <= hi.x {
            m.bbox = [lo.to_array(), hi.to_array()];
        }
        if std::env::var("SIXNG_DEBUG_WRAP").is_ok() {
            let far = self.pts.iter().map(|p| Vec3::from(p.1).length()).fold(0f32, f32::max);
            eprintln!("[wrap] {} verts, size {size:.2}, rigid {:?}, field {} pts max offset {far:.3}, bbox {:?}", m.vertices, rigid, self.pts.len(), m.bbox);
        }
    }
}

/// Skin a part's vertices to the pose its GLB stores (the body shape: the
/// joints' node transforms against their inverse bind matrices), so the
/// merged, unskinned model shows it. Evaluates all 8 influences when `skin2`
/// carries `JOINTS_1` / `WEIGHTS_1`.
/// Returns true if any vertex used a joint with a non-identity skin matrix.
fn apply_pose(m: &mut glb::Model, skin2: &[glb::ExtraSkin]) -> bool {
    use glam::{Mat4, Vec3};
    let n = m.joints.len();
    if n == 0 {
        return false;
    }
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    fn w(i: usize, js: &[glb::Joint], out: &mut Vec<Option<glam::Mat4>>, depth: usize) -> glam::Mat4 {
        if let Some(x) = out[i] {
            return x;
        }
        let l = glam::Mat4::from_cols_array(&js[i].local);
        let x = match js[i].parent.filter(|&p| p < js.len() && p != i && depth < 256) {
            Some(p) => w(p, js, out, depth + 1) * l,
            None => l,
        };
        out[i] = Some(x);
        x
    }
    let skin: Vec<Mat4> = (0..n).map(|i| w(i, &m.joints, &mut world, 0) * Mat4::from_cols_array(&m.joints[i].ibm)).collect();
    if skin.iter().all(|s| s.abs_diff_eq(Mat4::IDENTITY, 1e-5)) {
        return false;
    }
    let non_id: Vec<bool> = skin.iter().map(|s| !s.abs_diff_eq(Mat4::IDENTITY, 1e-5)).collect();
    let mut moved = false;
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for (mi, me) in m.meshes.iter_mut().enumerate() {
        if !me.skinned {
            continue;
        }
        let ex = skin2.get(mi);
        let mut sum = Vec3::ZERO;
        for (vi, v) in me.verts.iter_mut().enumerate() {
            let (j1, w1) = ex.and_then(|e| e.for_vert(vi)).unwrap_or(([0; 4], [0; 4]));
            let tot: f32 = v.weights.iter().chain(w1.iter()).map(|x| *x as f32).sum();
            if tot <= 0.0 {
                continue;
            }
            let (p0, n0) = (Vec3::from(v.pos), Vec3::from(v.nrm));
            let (mut p, mut nr) = (Vec3::ZERO, Vec3::ZERO);
            for (j, wv) in v.joints.into_iter().zip(v.weights).chain(j1.into_iter().zip(w1)) {
                let idx = j as usize;
                let Some(s) = skin.get(idx).filter(|_| wv > 0) else { continue };
                moved |= non_id[idx];
                let wt = wv as f32 / tot;
                p += s.transform_point3(p0) * wt;
                nr += s.transform_vector3(n0) * wt;
            }
            if p.is_finite() {
                v.pos = p.to_array();
                v.nrm = nr.normalize_or_zero().to_array();
            }
            sum += Vec3::from(v.pos);
            lo = lo.min(Vec3::from(v.pos));
            hi = hi.max(Vec3::from(v.pos));
        }
        me.centre = (sum / me.verts.len().max(1) as f32).to_array();
    }
    if lo.x <= hi.x {
        m.bbox = [lo.to_array(), hi.to_array()];
    }
    moved
}

/// Skin matrix (posed world * inverse bind) of joint `i`.
fn joint_skin_at(m: &glb::Model, i: usize) -> glam::Mat4 {
    use glam::Mat4;
    let Some(j) = m.joints.get(i) else { return Mat4::IDENTITY };
    let mut w = Mat4::from_cols_array(&j.local);
    let (mut k, mut depth) = (i, 0);
    while let Some(p) = m.joints[k].parent.filter(|&p| p < m.joints.len() && p != k && depth < 256) {
        w = Mat4::from_cols_array(&m.joints[p].local) * w;
        k = p;
        depth += 1;
    }
    w * Mat4::from_cols_array(&m.joints[i].ibm)
}

/// Skin matrix (posed world * inverse bind) of a joint by name: how the
/// pose a part's GLB stores moves that bone. `None` without that joint.
fn joint_skin(m: &glb::Model, name: &str) -> Option<glam::Mat4> {
    let i = m.joints.iter().position(|j| j.name == name)?;
    Some(joint_skin_at(m, i))
}

/// Whether joint `i` is SKEL_Head or hangs under it.
fn under_head(m: &glb::Model, mut i: usize) -> bool {
    for _ in 0..256 {
        if m.joints.get(i).is_none() {
            return false;
        }
        if m.joints[i].name == "SKEL_Head" {
            return true;
        }
        match m.joints[i].parent.filter(|&p| p < m.joints.len() && p != i) {
            Some(p) => i = p,
            None => return false,
        }
    }
    false
}

/// Whether every bone a part's vertices use hangs under `SKEL_Head` (an
/// earring, glasses): such a part follows the head's own shaping.
fn on_head(m: &glb::Model, skin2: &[glb::ExtraSkin]) -> bool {
    let under = |i: usize| under_head(m, i);
    let mut any = false;
    for (mi, me) in m.meshes.iter().enumerate() {
        if !me.skinned {
            continue;
        }
        let ex = skin2.get(mi);
        for (vi, v) in me.verts.iter().enumerate() {
            let (j1, w1) = ex.and_then(|e| e.for_vert(vi)).unwrap_or(([0; 4], [0; 4]));
            for (j, w) in v.joints.into_iter().zip(v.weights).chain(j1.into_iter().zip(w1)) {
                if w > 0 {
                    let ji = j as usize;
                    if ji >= m.joints.len() || !under(ji) {
                        return false;
                    }
                    any = true;
                }
            }
        }
    }
    any
}

/// Move a part rigidly by a matrix (positions, normals, centres, bounds).
fn transform_part(m: &mut glb::Model, s: glam::Mat4) {
    use glam::Vec3;
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for me in &mut m.meshes {
        let mut sum = Vec3::ZERO;
        for v in &mut me.verts {
            let p = s.transform_point3(Vec3::from(v.pos));
            v.pos = p.to_array();
            v.nrm = s.transform_vector3(Vec3::from(v.nrm)).normalize_or_zero().to_array();
            sum += p;
            lo = lo.min(p);
            hi = hi.max(p);
        }
        me.centre = (sum / me.verts.len().max(1) as f32).to_array();
    }
    if lo.x <= hi.x {
        m.bbox = [lo.to_array(), hi.to_array()];
    }
}

/// Skin tone (linear RGB) of a head at the base of its neck: the mean of the
/// face texture at the lowest vertices.
fn neck_tone(head: &glb::Model) -> Option<[f32; 3]> {
    let mut mask = Vec::new();
    let s = skin_colours(head, &mut mask);
    if s.len() < 50 || !head.materials.iter().any(|m| m.base.is_some()) {
        return None;
    }
    let mut z: Vec<f32> = s.iter().map(|x| x.0[2]).collect();
    z.sort_by(|a, b| a.total_cmp(b));
    let cut = z[z.len() * 8 / 100];
    let low: Vec<_> = s.iter().filter(|x| x.0[2] <= cut).collect();
    let mut c = [0f32; 3];
    for x in &low {
        for k in 0..3 {
            c[k] += x.1[k] as f32 / 255.0;
        }
    }
    Some(c.map(|v| v / low.len() as f32))
}

/// Tint-mask coats (grey: only the mask's shading is known) next to
/// painted parts of the same animal: colour them with the painted parts'
/// mean colour, so a deer's body matches its head. A stand-in, not the
/// game's tint. Returns whether it was applied.
fn tint_masks_from_painted(model: &mut glb::Model, colours: &mut [([f32; 3], [u8; 3])], mask: &[bool]) -> bool {
    let mean = |want: bool| {
        let (mut s, mut n) = ([0f64; 3], 0usize);
        for (c, m) in colours.iter().zip(mask) {
            if *m == want {
                for k in 0..3 {
                    s[k] += c.1[k] as f64;
                }
                n += 1;
            }
        }
        (n >= 200).then(|| s.map(|x| (x / n as f64 / 255.0) as f32))
    };
    let (Some(painted), Some(grey)) = (mean(false), mean(true)) else { return false };
    let f: [f32; 3] = std::array::from_fn(|k| (painted[k] / grey[k].max(1e-3)).clamp(0.05, 6.0));
    for m in model.materials.iter_mut().filter(|m| m.tint_mask) {
        for k in 0..3 {
            m.base_factor[k] *= f[k];
        }
    }
    for (c, m) in colours.iter_mut().zip(mask) {
        if *m {
            for k in 0..3 {
                c.1[k] = (c.1[k] as f32 * f[k]).min(255.0) as u8;
            }
        }
    }
    true
}

/// Linear colour of the base texture at each vertex of a part (every
/// vertex up to 20,000, then every n-th), with its RAGE-space position.
fn skin_colours(m: &glb::Model, mask: &mut Vec<bool>) -> Vec<([f32; 3], [u8; 3])> {
    let lin = |v: u8| {
        let c = v as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let total: usize = m.meshes.iter().map(|me| me.verts.len()).sum();
    let step = (total / 20_000).max(1);
    let mut out = Vec::new();
    for me in &m.meshes {
        let Some(mat) = me.material.and_then(|i| m.materials.get(i)) else { continue };
        let img = mat.base.and_then(|i| m.images.get(i)).and_then(|im| im.mips.first().filter(|l| l.2.len() >= (l.0 * l.1 * 4) as usize).map(|l| (l, im.srgb)));
        for v in me.verts.iter().step_by(step) {
            let mut c = [mat.base_factor[0], mat.base_factor[1], mat.base_factor[2]];
            if let Some(((w, h, px), srgb)) = img {
                let x = ((v.uv0[0].rem_euclid(1.0)) * *w as f32) as usize % *w as usize;
                let y = ((v.uv0[1].rem_euclid(1.0)) * *h as f32) as usize % *h as usize;
                let o = (y * *w as usize + x) * 4;
                let t = if mat.tint_mask { [px[o + 1]; 3] } else { [px[o], px[o + 1], px[o + 2]] };
                for k in 0..3 {
                    c[k] *= if srgb { lin(t[k]) } else { t[k] as f32 / 255.0 };
                }
            }
            out.push(([v.pos[0], -v.pos[2], v.pos[1]], c.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)));
            mask.push(mat.tint_mask);
        }
    }
    out
}

/// The chosen parts: the selection when given, else the defaults.
fn pick<'a>(
    ix: &'a ArchiveIndex,
    opts: &[crate::assemble::PartOpt],
    sel: &Option<Vec<u64>>,
) -> (Vec<u64>, Vec<&'a sixng_core::scan::Entry>) {
    let chosen: Vec<u64> = match sel {
        Some(s) => opts
            .iter()
            .filter(|o| s.contains(&o.off))
            .map(|o| o.off)
            .collect(),
        None => opts.iter().filter(|o| o.default).map(|o| o.off).collect(),
    };
    let parts = chosen
        .iter()
        .filter_map(|off| match sixng_core::packparts::is_pack_key(*off) {
            // a content-pack part (see `packparts`)
            true => sixng_core::packparts::loaded().and_then(|t| t.entries.iter().find(|e| e.off == *off)),
            false => ix.entries.iter().find(|e| e.off == *off),
        })
        .collect();
    (chosen, parts)
}

/// `"<query>#finish=<part type>:<preset>,…"` (hex pairs) → the query and the
/// chosen weapon finishes by part type.
fn split_finish(q: &str) -> (&str, HashMap<String, String>) {
    match q.split_once("#finish=") {
        Some((b, l)) => (b.trim(), l.split(',').filter_map(|x| x.trim().split_once(':')).map(|(a, b)| (a.to_string(), b.to_string())).collect()),
        None => (q, HashMap::new()),
    }
}

fn load_query_sel(
    ws: &Workspace,
    cache: &Path,
    q: &str,
    sel: Option<Vec<u64>>,
    lod: usize,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    want_variant: Option<usize>,
    standalone_fx: Option<(&str, &PartFx)>,
) -> anyhow::Result<Loaded> {
    let (q, finish) = split_finish(q);
    if q.to_lowercase().ends_with(".glb") {
        let p = PathBuf::from(q);
        let dir = p.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut lods = lods_in(&dir);
        if !lods.contains(&p) {
            lods = vec![p.clone()];
        }
        let lod = lods.iter().position(|x| x == &p).unwrap_or(0);
        let root = out_root_of(&p);
        let info = std::fs::read(dir.join("model.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let model = glb::load(&p, &root)?;
        return Ok(Loaded {
            model,
            lods,
            lod,
            out_root: root,
            source: dir
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            info,
            parts: Vec::new(),
            selected: Vec::new(),
            base: String::new(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: None,
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });
    }
    // character outfit: "<archive>#outfit:<prefix>[#look=<n>]"
    if let Some((archive, prefix)) = q.split_once("#outfit:") {
        let (prefix, want_look) = match prefix.split_once("#look=") {
            Some((p, n)) => (p, n.trim().parse::<usize>().ok()),
            None => (prefix, None),
        };
        let (a, ix) = index_for(ws, archive, idx)?;
        let mut opts = crate::assemble::outfit_options(&ix, prefix);
        // The game's outfit list: the character's own outfits (clothes, body,
        // hair) instead of one own part per slot.
        let mut fx: HashMap<u64, PartFx> = HashMap::new();
        let mut look_info = None;
        let mut look_err = None;
        match sixng_core::pedlook::look(&ws.game, &a, &ix, prefix) {
            Ok(look) => {
                let k = want_look.unwrap_or(0).min(look.outfits.len().saturating_sub(1));
                let by_name = sixng_core::outfit::dedupe_lod0(&a, ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| {
                    let n = e.name.as_ref()?.to_ascii_lowercase();
                    let in_outfits = look.outfits.iter().any(|o| o.parts.iter().any(|p| p.drawable == n));
                    let in_alt_head = look.other_variations.iter().any(|o| {
                        o.parts.iter().any(|p| !p.strands && matches!(p.slot.as_str(), "head" | "eyes") && p.drawable == n)
                    });
                    (in_outfits || in_alt_head).then_some((n, e))
                }));
                // A garment another shown item hides regions of (a t-shirt under an open shirt) is drawn
                // as its `_cull_00` twin: the same garment cut a little closer to the body, whose vertices
                // carry the regions the hide masks name (the `_full` meshes carry none).
                let swap: HashMap<String, String> = if std::env::var("SIXNG_NO_CULL").is_err() {
                    let names: std::collections::HashSet<String> = ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase())).collect();
                    sixng_core::pedlook::cull_twins(&look.outfits[k].parts, |n| names.contains(n))
                } else {
                    HashMap::new()
                };
                let by_name = {
                    let mut b = by_name;
                    if !swap.is_empty() {
                        b.extend(sixng_core::outfit::dedupe_lod0(&a, ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| {
                            let n = e.name.as_ref()?.to_ascii_lowercase();
                            swap.values().any(|t| *t == n).then_some((n, e))
                        })));
                    }
                    // the parts that are in a content pack (the anatomical inserts): their entries carry a
                    // part key (`packparts::KEY_BIT`) and are loaded from their own archive
                    let packs = sixng_core::packparts::get(&ws.game);
                    for o in &look.outfits {
                        for p in &o.parts {
                            if !b.contains_key(&p.drawable) {
                                if let Some(e) = packs.by_name(&p.drawable) {
                                    b.insert(p.drawable.clone(), e);
                                }
                            }
                        }
                    }
                    b
                };
                opts.iter_mut().for_each(|o| o.default = false);
                let mut info = LookInfo { model: look.model.clone(), labels: look.outfits.iter().map(|o| o.label.clone()).collect(), current: k, ..Default::default() };
                info.notes.extend(look.note.clone());
                let display = sixng_core::pedlook::model_names(&ws.game).ok().and_then(|n| n.display.get(&sixng_core::pedlook::model_hash(&look.model)).cloned());
                info.parts = Some(Arc::new(sixng_core::pedset::part_set(&look, display)));
                info.hats = look.outfits[k].parts.iter().filter(|p| p.slot == "hat").map(|p| p.drawable.to_ascii_lowercase()).collect();
                let mut garment_parts: Vec<(String, String, String, u64)> = Vec::new();
                for (oi, o) in look.outfits.iter().enumerate() {
                    for p in &o.parts {
                        if p.strands {
                            if oi == k {
                                info.strands.push((p.slot.clone(), p.drawable.clone(), p.guid.clone().unwrap_or_default()));
                                if let Some((pal, t)) = p.tint.as_ref().and_then(|t| Some((u32::from_str_radix(&t.palette, 16).ok()?, t))) {
                                    info.strand_tints.push((p.slot.clone(), pal, t.rows[0]));
                                }
                                if let Some(h) = p.hair_preset.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()) {
                                    info.strand_presets.push((p.slot.clone(), h));
                                }
                                if let Some(h) = p.hair_colour_set.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()) {
                                    info.strand_colour_sets.push((p.slot.clone(), h));
                                }
                                if let Some(h) = p.material_map_preset.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()) {
                                    info.strand_mat_maps.push((p.slot.clone(), h));
                                }
                                if let Some(h) = p.layer_set.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()) {
                                    info.strand_layer_sets.push((p.slot.clone(), h));
                                }
                            }
                            continue;
                        }
                        let drawable = if oi == k { swap.get(&p.drawable).unwrap_or(&p.drawable) } else { &p.drawable };
                        let Some(e) = by_name.get(drawable) else { continue };
                        match opts.iter_mut().find(|x| x.off == e.off || x.name.eq_ignore_ascii_case(drawable)) {
                            Some(x) => {
                                x.off = e.off;
                                x.id = e.id.clone();
                                x.group = p.slot.clone();
                                x.default |= oi == k;
                            }
                            None => opts.push(crate::assemble::PartOpt { off: e.off, id: e.id.clone(), name: drawable.clone(), group: p.slot.clone(), label: drawable.trim_start_matches(&format!("{prefix}_")).to_string(), default: oi == k }),
                        }
                        if oi == k {
                            garment_parts.push((p.slot.clone(), p.drawable.clone(), p.guid.clone().unwrap_or_default(), e.off));
                            // the anatomical inserts are skin too: the body's skin tone, under the clothes
                            let body = p.slot == "body upper" || p.slot == "body lower" || sixng_core::pedlook::is_skin_insert(&p.slot);
                            if let Some(how) = p.skin_from.filter(|_| body) {
                                let why = match how {
                                    "paired" => "the one other characters wear with this outfit's other body skin",
                                    "tone" => "the one of other characters' body sets whose colour is nearest the face",
                                    _ => "the one other characters' body sets wear most",
                                };
                                info.notes.push(format!("Body skin ({}): approximate. The outfit data read here names no body set for this character, so the skin is {why}.", p.slot));
                            }
                            let skin_zone = sixng_core::hairtone::part_skin_zone(&p.drawable, &p.slot);
                            let skin_overlays = if std::env::var("SIXNG_NO_SKIN_OVERLAYS").is_err() && !p.skin_overlays.is_empty() {
                                sixng_core::skinoverlay::get(&ws.game)
                                    .map(|ov_tab| sixng_core::skinoverlay::layers_for_presets(ov_tab, &p.skin_overlays, skin_zone))
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            let skin_part = p.slot == "head" || body;
                            let part_skins: Vec<(u64, u64)> = if !p.skins.is_empty() {
                                let src: &[(String, String)] = if skin_part || p.preset.is_none() { &p.skins } else { &p.skins[..1] };
                                src.iter()
                                    .filter_map(|(a, n)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(n, 16).unwrap_or(0))))
                                    .filter(|&(a, _)| {
                                        if skin_part {
                                            true
                                        } else if matches!(a, 0x2e67_9672_2388_9f9d | 0xd228_8f45_8ac8_c7e2) {
                                            false
                                        } else if p.preset.is_some() {
                                            sixng_core::ttpf::global(&ws.game)
                                                .get(a)
                                                .is_some_and(|(_, t)| sixng_core::clothskin::is_srgb_format(t.dxgi_format) && t.width > 8 && t.height > 8)
                                        } else {
                                            true
                                        }
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            let tex_remap: Vec<(u64, u64)> = p
                                .tex_remap
                                .iter()
                                .filter_map(|(a, b)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?)))
                                .collect();
                            fx.insert(e.off, PartFx { tint: p.tint.as_ref().and_then(|t| Some((u32::from_str_radix(&t.palette, 16).ok()?, t.rows))).filter(|t| t.1[0] != 255), tex_remap, has_fur: false, colour: p.colour.map(|c| [c[1], c[2], c[3]]), tag: p.colour_tag, subs: p.preset_colours.clone(), preset: p.preset.as_deref().and_then(|h| u32::from_str_radix(h, 16).ok()), head: p.slot == "head", body, insert: sixng_core::pedlook::is_skin_insert(&p.slot), skeletal: body || matches!(p.slot.as_str(), "head" | "eyes" | "teeth" | "teeth accessory"), covers: matches!(p.slot.as_str(), "top" | "outer" | "bottom" | "full" | "feet" | "gloves"), layer: match p.slot.as_str() { "outer" => 2, "top" | "bottom" | "full" => 1, _ => 0 }, heel: p.slot == "feet" && p.drawable.split('_').any(|t| matches!(t, "sh" | "mh" | "hh")), feet: p.slot == "feet", rig_presets: p.rig_presets.iter().filter_map(|s| u32::from_str_radix(s, 16).ok()).collect(), rig_asset_guids: p.rig_asset_guids.iter().filter_map(|s| u64::from_str_radix(s, 16).ok()).collect(), region_layer: p.layer.as_deref().and_then(|l| u32::from_str_radix(l, 16).ok()).unwrap_or(match p.slot.as_str() { "body upper" => 0xb4d9_d470, "body lower" => 0xe062_2b84, _ => 0 }), hides: p.hides.iter().filter_map(|(l, m)| Some((u32::from_str_radix(l, 16).ok()?, m.clone()))).collect(), hides_sub: p.hides_sub.iter().filter_map(|(l, k, m)| Some((u32::from_str_radix(l, 16).ok()?, *k, m.clone()))).collect(), under: Vec::new(), decorations: p.decorations.iter().filter_map(|n| u32::from_str_radix(n, 16).ok()).collect(), skin_tone: p.skin_tone.as_deref().and_then(|t| u32::from_str_radix(t, 16).ok()).unwrap_or(0), skin_zone, skin_overlays, skins: part_skins });
                        }
                    }
                }
                // Alternate head / eyes variants from `other_variations` (e.g.
                // alias cutscene heads alongside a protagonist's default hero
                // head): expose as non-default options in Parts -> head / eyes.
                for o in &look.other_variations {
                    for p in o.parts.iter().filter(|p| !p.strands && matches!(p.slot.as_str(), "head" | "eyes")) {
                        let Some(e) = by_name.get(&p.drawable) else { continue };
                        if !opts.iter().any(|x| x.off == e.off) {
                            opts.push(crate::assemble::PartOpt {
                                off: e.off,
                                id: e.id.clone(),
                                name: p.drawable.clone(),
                                group: p.slot.clone(),
                                label: p.drawable.trim_start_matches(&format!("{prefix}_")).to_string(),
                                default: false,
                            });
                        }
                        fx.entry(e.off).or_insert_with(|| PartFx {
                            head: p.slot == "head",
                            skin_zone: (p.slot == "head").then_some(0),
                            skeletal: true,
                            skins: if p.slot == "head" {
                                p.skins.iter().filter_map(|(a, n)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(n, 16).unwrap_or(0)))).collect()
                            } else {
                                Vec::new()
                            },
                            ..Default::default()
                        });
                    }
                }
                // The painted hair of the skin (zone 0 head scalp/brows/beard,
                // zone 1 upper body hair, zone 2 lower body/genital hair):
                // SIXNG_NO_UNDER=1 leaves the layers out.
                if std::env::var("SIXNG_NO_UNDER").is_err() {
                    if let Ok(t) = sixng_core::hairtone::Table::load_or_build(&ws) {
                        let strand_data = sixng_core::hairtables::load_or_build(&ws, &a)
                            .ok()
                            .map(|v| sixng_core::hairtone::StrandData::from_json(&v));
                        let all_under = sixng_core::hairtone::under_paints_for_outfit(
                            &look.outfits[k].parts,
                            &look.outfits[k].strand_colours,
                            &look.outfits[k].strand_colour_families,
                            &t,
                            strand_data.as_ref(),
                        );
                        if !all_under.is_empty() {
                            let head_n = all_under.iter().filter(|u| u.layer.zone == 0).count();
                            let body_n = all_under.len() - head_n;
                            info.notes.push(format!("Painted hair on skin: {} head layer(s), {} body layer(s), drawn as the game's skin shader does (density from the mask, colour from the item's two-colour preset).", head_n, body_n));
                            for f in fx.values_mut() {
                                if let Some(z) = f.skin_zone {
                                    f.under = all_under.iter().filter(|u| u.layer.zone == z).cloned().collect();
                                }
                            }
                        }
                    }
                }
                if let Some(p) = sixng_core::pedtint::palettes(&ws.game).ok().and_then(|ps| ps.get(&0x1e64_f584)) {
                    for row in 0..p.h.min(256) {
                        let c = p.sample(row as u8, 128);
                        // rows repeat and the unused ones are black or white
                        let dull = c.iter().all(|x| *x < 6) || c.iter().all(|x| *x > 250);
                        if !dull && !info.hair_swatches.iter().any(|s| (0..3).all(|k| (s[k] as i32 - c[k] as i32).abs() < 6)) {
                            info.hair_swatches.push(c);
                        }
                    }
                }
                // strand hair: the grooms placed for each hair asset
                match sixng_core::hairlink::get(&ws.work, &a, &ix.entries) {
                    Ok(t) => {
                        // the hair colour preset of each strand part, with its noise texture
                        let presets = if info.strand_presets.is_empty() && look.outfits[k].strand_colours.is_empty() {
                            None
                        } else {
                            sixng_core::hairtone::Table::load_or_build(&ws).map_err(|e| info.notes.push(format!("Hair colours: {e}"))).ok()
                        };
                        let asset_sets = sixng_core::hairsets::get(&ws.work, &a, &ix.entries);
                        for (slot, placeholder, guid) in &info.strands {
                            // by the item's hair asset, else by the character's own placeholder
                            // research: SIXNG_STRANDS_BY_NAME=1 takes the placement under the item's own placeholder name before the asset's best one
                            let by_name = std::env::var("SIXNG_STRANDS_BY_NAME").is_ok().then(|| t.by_placeholder(placeholder)).flatten();
                            let Some(l) = by_name.or_else(|| u64::from_str_radix(guid, 16).ok().and_then(|g| t.resolve(g, look.fit.as_deref()))).or_else(|| guid.is_empty().then(|| t.by_placeholder(placeholder)).flatten()) else { continue };
                            let colour = info.strand_tints.iter().find(|t| t.0 == *slot && t.1 == 0x1e64_f584).and_then(|t| Some(sixng_core::pedtint::palettes(&ws.game).ok()?.get(&t.1)?.sample(t.2, 128)));
                            // presets whose colours are white are not hair colours (their flag is set)
                            let cat = sixng_core::hairtone::slot_category_hex(slot).unwrap_or("");
                            let outfit_set = look.outfits[k].strand_colours.iter().find(|c| c.0 == cat).and_then(|c| u32::from_str_radix(&c.1, 16).ok());
                            let outfit_family = look.outfits[k].strand_colour_families.iter().find(|c| c.0 == cat).and_then(|c| u32::from_str_radix(&c.1, 16).ok());
                            let item_set = info.strand_colour_sets.iter().find(|p| p.0 == *slot).map(|p| p.1);
                            let override_set = outfit_set.or(item_set);
                            // When `hair_tables.json` is unavailable (non-TOC installs), honor the
                            // outfit/item colour set override (direct match in `hair_presets.json`
                            // or broad colour-family fallback from tag `0x7b0e292d`) instead of
                            // falling back to the template item's base `hair_preset`.
                            let override_variants = presets.as_ref().and_then(|pr| {
                                let set = override_set?;
                                pr.variants(set).filter(|v| !v[0].flag).or_else(|| {
                                    outfit_family
                                        .and_then(sixng_core::hairtone::family_fallback_preset)
                                        .and_then(|fh| pr.variants(fh))
                                        .filter(|v| !v[0].flag)
                                })
                            });
                            let tone = if let (Some(set), Some(variants)) = (override_set, override_variants) {
                                Some(HairTone { name: set, set, slot: slot.clone(), param: 0, variants })
                            } else {
                                info.strand_presets
                                    .iter()
                                    .find(|p| p.0 == *slot)
                                    .and_then(|p| Some((p.1, presets.as_ref()?.variants(p.1)?)))
                                    .filter(|(_, v)| !v[0].flag)
                                    .map(|(name, variants)| HairTone { name, set: override_set.unwrap_or(name), slot: slot.clone(), param: 0, variants })
                            };
                            // a piece whose item names no colour preset (lashes) or overrides colour set directly (`0x3938f375`):
                            // use the outfit's colour item or the item's direct colour set; the stand-in colours here are only used without the strand tables
                            let tone = tone.or_else(|| {
                                let set = outfit_set.or(item_set)?;
                                let dark = sixng_core::hairtone::Preset { a: [20, 14, 10], b: [20, 14, 10], texture: 0, flag: false, values: Default::default() };
                                Some(HairTone { name: set, set, slot: slot.clone(), param: 0, variants: [dark.clone(), dark.clone(), dark.clone(), dark] })
                            });
                            // the strand sets the hair asset itself names: its parameter set, and its colour set for a
                            // piece whose item and outfit name none
                            let asset = u64::from_str_radix(guid, 16).ok().and_then(|g| asset_sets.of(g));
                            let tone = tone.or_else(|| {
                                let set = asset.map(|s| s.colour).filter(|&c| c != 0)?;
                                let dark = sixng_core::hairtone::Preset { a: [20, 14, 10], b: [20, 14, 10], texture: 0, flag: false, values: Default::default() };
                                Some(HairTone { name: set, set, slot: slot.clone(), param: 0, variants: [dark.clone(), dark.clone(), dark.clone(), dark] })
                            });
                            let tone = tone.map(|mut t| {
                                t.param = asset.map_or(0, |s| s.param);
                                t
                            });
                            let colour = colour.or(tone.as_ref().map(|t| sixng_core::hairtone::display(t.variants[0].a)));
                            let mat_map_preset = info.strand_mat_maps.iter().find(|p| p.0 == *slot).map(|p| p.1);
                            info.hair.push(HairPick { slot: slot.clone(), placeholder: l.placeholder.clone(), confidence: l.confidence, exact: t.exact, grooms: t.uncontested(l), off_head: 0, shown: l.confidence >= 0.5 && slot != "body hair" && l.part != "body", colour, tone, mat_map_preset, garment_fur: false });
                            // research: SIXNG_HAIR_GROOMS=hair:10c5cc010+10c605010+... draws those pieces (first LOD offsets) for the slot
                            if let Ok(v) = std::env::var("SIXNG_HAIR_GROOMS") {
                                for part in v.split(',') {
                                    if let Some((sl, list)) = part.split_once(':') {
                                        if sl == slot.as_str() {
                                            if let Some(h) = info.hair.last_mut() {
                                                h.grooms = list.split('+').filter_map(|x| u64::from_str_radix(x, 16).ok()).collect();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // Clothing-with-fur drawables (`!p.strands`): real skinned garments (animal
                        // costumes, novelty masks/gloves/shoes/tails, fuzzy sliders) that also own
                        // exact strand grooms in `hair_links` (`part == "other"`).
                        for (slot, drawable, guid, part_off) in &garment_parts {
                            let Some(l) = u64::from_str_radix(guid, 16)
                                .ok()
                                .and_then(|g| t.resolve(g, look.fit.as_deref()))
                                .or_else(|| t.by_placeholder(drawable))
                                .filter(|l| l.confidence >= 0.5 && !l.grooms.is_empty())
                            else {
                                continue;
                            };
                            let grooms = t.uncontested(l);
                            if grooms.is_empty() || info.hair.iter().any(|h| h.placeholder == l.placeholder) {
                                continue;
                            }
                            if let Some(f) = fx.get_mut(part_off) {
                                f.has_fur = true;
                            }
                            let asset = u64::from_str_radix(guid, 16)
                                .ok()
                                .and_then(|g| asset_sets.of(g))
                                .or_else(|| asset_sets.of(sixng_core::meta7a::asset_id(&l.placeholder)));
                            let tone = asset.filter(|s| s.colour != 0 || s.param != 0).map(|s| {
                                let white = sixng_core::hairtone::Preset { a: [255, 255, 255], b: [255, 255, 255], texture: 0, flag: false, values: Default::default() };
                                HairTone { name: s.colour, set: s.colour, slot: slot.clone(), param: s.param, variants: [white.clone(), white.clone(), white.clone(), white] }
                            });
                            info.hair.push(HairPick {
                                slot: slot.clone(),
                                placeholder: l.placeholder.clone(),
                                confidence: l.confidence,
                                exact: t.exact,
                                grooms,
                                off_head: 0,
                                shown: true,
                                colour: None,
                                tone,
                                mat_map_preset: None,
                                garment_fur: true,
                            });
                        }
                    }
                    Err(e) => info.notes.push(format!("Strand hair: {e}")),
                }
                // the character's other hair styles (its own placeholders
                // that have grooms placed), to tick instead
                if let Ok(t) = sixng_core::hairlink::get(&ws.work, &a, &ix.entries) {
                    let mut owners: Vec<String> = vec![format!("{}_", look.model)];
                    owners.extend(info.strands.iter().filter_map(|s| sixng_core::outfit::outfit_prefix(&s.1)).map(|p| format!("{p}_")));
                    let mut extra: Vec<&sixng_core::hairlink::Link> = t.links.values().flatten().filter(|l| !l.grooms.is_empty() && owners.iter().any(|o| l.placeholder.starts_with(o.as_str())) && !info.hair.iter().any(|h| h.placeholder == l.placeholder)).collect();
                    extra.sort_by(|x, y| x.placeholder.cmp(&y.placeholder).then(y.confidence.total_cmp(&x.confidence)));
                    extra.dedup_by(|x, y| x.placeholder == y.placeholder);
                    for l in extra {
                        let slot = sixng_core::pedlook::slot_of(&l.placeholder);
                        if slot == "hair" || slot == "beard" {
                            info.hair.push(HairPick { slot: format!("other {slot}"), placeholder: l.placeholder.clone(), confidence: l.confidence, exact: t.exact, grooms: t.uncontested(l), off_head: 0, shown: false, colour: None, tone: None, mat_map_preset: None, garment_fur: false });
                        }
                    }
                }
                let o = &look.outfits[k];
                info.body_shape = match (&o.body_shape, o.body_preset_items.len()) {
                    (Some(w), 0) => Some(w.clone()),
                    (Some(w), n) => Some(format!("{w}, {n} preset item(s) from anim.rpf")),
                    (None, 0) => None,
                    (None, n) => Some(format!("{n} preset item(s) from anim.rpf")),
                };
                // the outfit's own body shape, when it is opened (a reload of
                // the same outfit keeps the sliders; `--body` keeps its shape)
                info.body_preset = preset_shape(&ws.game, o.body_shape.as_deref(), &o.body_preset_items);
                info.body_presets = retail_body_presets(&ws.game);
                let key = format!("{archive}#outfit:{prefix}#look={k}");
                let has_preset = info.body_preset.is_some();
                let mut last = BODY_PRESET_FOR.lock().unwrap();
                if last.0 != key || (!last.1 && has_preset) {
                    *last = (key, has_preset);
                    if !BODY_PINNED.load(std::sync::atomic::Ordering::Relaxed) {
                        *BODY_SHAPE.lock().unwrap() = info.body_preset.unwrap_or(NEUTRAL_BODY);
                    }
                }
                drop(last);
                info.body_used = Some(*BODY_SHAPE.lock().unwrap());
                if !o.unresolved.is_empty() {
                    info.notes.push(format!("{} item(s) of this outfit have no model: {}", o.unresolved.len(), o.unresolved.join(", ")));
                }
                look_info = Some(info);
            }
            Err(e) => {
                // Not in the game's outfit list (cutscene heads and the like):
                // its own parts are drawn. Its hair parts are strand-hair
                // placeholders, and their grooms are linked by the
                // placeholder's name, so they are drawn the same way.
                if let Ok(t) = sixng_core::hairlink::get(&ws.work, &a, &ix.entries) {
                    let missing_tu = e.contains("texture-users") || e.contains("texture_users");
                    let label = if missing_tu { "own parts (build texture-users index for full outfits)" } else { "own parts (not in the game's outfit list)" };
                    let mut info = LookInfo { model: prefix.to_string(), labels: vec![label.into()], body_presets: retail_body_presets(&ws.game), ..Default::default() };
                    for o in opts.iter().filter(|o| o.default) {
                        let Some(l) = t.by_placeholder(&o.name.to_ascii_lowercase()) else { continue };
                        let slot = sixng_core::pedlook::slot_of(&l.placeholder);
                        let shown = l.confidence >= 0.5 && slot != "body hair" && l.part != "body";
                        info.hair.push(HairPick { slot, placeholder: l.placeholder.clone(), confidence: l.confidence, exact: t.exact, grooms: t.uncontested(l), off_head: 0, shown, colour: None, tone: None, mat_map_preset: None, garment_fur: false });
                    }
                    if !info.hair.is_empty() {
                        if missing_tu {
                            info.notes.push(outfit_fallback_hint(&e));
                        } else {
                            info.notes.push("Not in the game's outfit list: its own parts, with the strand hair linked to its hair parts by name. No hair colour is stored for it here: the hair takes the picker's colour.".into());
                        }
                        look_info = Some(info);
                    }
                }
                look_err = Some(e);
            }
        }
        if opts.is_empty() {
            return Err(anyhow::anyhow!("no parts found for {prefix}"));
        }
        let (selected, parts) = pick(&ix, &opts, &sel);
        if parts.is_empty() {
            return Err(anyhow::anyhow!("no parts of {prefix} selected"));
        }
        let hats = look_info.as_ref().map(|l| l.hats.clone()).unwrap_or_default();
        let (model, first, names, errs, skin, _, _, notes, hat_tris, garment_skins) = load_parts(&a, &parts, cache, lod, None, &fx, &ws.game, &hats);
        let model = model
            .ok_or_else(|| anyhow::anyhow!("no part of {prefix} loaded: {}", errs.join("; ")))?;
        let mut char_hair_bounds: Option<Arc<sixng_core::hairsim::LiveBoundRig>> = None;
        if let Some(l) = &mut look_info {
            l.notes.extend(notes);
            // The hat as seen from inside the head: its centre is 10 cm
            // under the crown, in the middle of the top of the head.
            let is_head = |n: &str| n.contains("_head_") || n.starts_with("head_");
            // the head and hat come scaled by the body shape's head scale, the hair
            // is scaled with BM_Head only when drawn: back to the hair's space
            let unshape = model.extras["head_shape"].as_array().filter(|a| a.len() == 16).map(|a| {
                let mut c = [0f32; 16];
                c.iter_mut().zip(a).for_each(|(c, v)| *c = v.as_f64().unwrap_or(0.0) as f32);
                glam::Mat4::from_cols_array(&c).inverse()
            }).filter(|m| m.is_finite());
            let back = |p: [f32; 3]| unshape.map_or(p, |m| m.transform_point3(glam::Vec3::from(p)).to_array());
            let hskin: Vec<(String, Vec<[f32; 3]>)> = skin.iter().map(|(n, p)| (n.clone(), p.iter().map(|q| back(*q)).collect())).collect();
            let hat_tris: Vec<[[f32; 3]; 3]> = hat_tris.iter().map(|t| t.map(back)).collect();
            let hat: Vec<[f32; 3]> = hskin.iter().filter(|(n, _)| l.hats.contains(&n.to_ascii_lowercase())).flat_map(|(_, p)| p.iter().copied()).collect();
            let top = hskin.iter().filter(|(n, _)| is_head(n)).flat_map(|(_, p)| p.iter()).map(|p| p[2]).fold(f32::MIN, f32::max);
            if !hat.is_empty() && top > f32::MIN && !l.hair.is_empty() {
                let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                for p in hskin.iter().filter(|(n, _)| is_head(n)).flat_map(|(_, p)| p.iter()).filter(|p| p[2] > top - 0.12) {
                    for a in 0..2 {
                        lo[a] = lo[a].min(p[a]);
                        hi[a] = hi[a].max(p[a]);
                    }
                }
                let head: Vec<[f32; 3]> = hskin.iter().filter(|(n, _)| is_head(n)).flat_map(|(_, p)| p.iter().copied()).collect();
                l.hat = Some(Arc::new(sixng_core::groom::Shell::new([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, top - 0.10], &hat, &head).with_lining(hat_tris).with_crown(&hat)));
                l.notes.push("Hat: the scalp hair is kept inside the hat's crown while it settles, then pressed under the hat's lining (strand points beyond it are pulled in to 3 mm under it), so the hair does not come through the hat; an opening the hat encloses (over a cap's strap) counts as closed. A stand-in, not the game's method: the outfit asks for the plain hair, and no stored rule says how the game keeps it under the hat.".to_string());
            }
            // The style pass is damped near the body bound's pieces (head,
            // neck, shoulders, chest), as the game does; without one, near
            // the head, body and garments (hats press the hair on their
            // own; strand and card hair are not colliders).
            if !l.hair.is_empty() {
                let rig = |k: &str| parts.iter().any(|p| p.name.as_deref().is_some_and(|n| n.contains(k)));
                let bound = if rig("_fr1_") { Some(("defaultfemale_fr1_000_bounds", "female")) } else if rig("_mr1_") { Some(("defaultmale_mr1_000_bounds", "male")) } else { None };
                let mut pieces = bound.map(|(b, _)| body_bound_pieces(&a, &ix.entries, b, &model.joints)).unwrap_or_default();
                // A garment's own bound is named after its drawable:
                // `char_bipedbounds_<sex>_<drawable>`. Its pieces are added
                // to the body's (they enclose it where the garment is).
                let mut worn = 0;
                if let (Some((_, sex)), false) = (bound, pieces.is_empty()) {
                    for n in parts.iter().filter_map(|p| p.name.as_deref()) {
                        let gp = body_bound_pieces(&a, &ix.entries, &format!("char_bipedbounds_{sex}_{}", n.to_ascii_lowercase()), &model.joints);
                        worn += usize::from(!gp.is_empty());
                        pieces.extend(gp);
                    }
                }
                let live_rig = sixng_core::hairsim::LiveBoundRig { pieces };
                let bind_col = live_rig.evaluate(&[]);
                if !live_rig.is_empty() {
                    let shapes_n = live_rig.pieces.iter().filter(|p| matches!(p.kind, 1 | 2 | 10)).count();
                    let boxes_n = live_rig.pieces.iter().filter(|p| p.kind == 3).count();
                    l.notes.push(format!("Hair styling is damped near the {shapes_n} round pieces and {boxes_n} boxes of the body bound ({}) and of {worn} garment bounds, as the game does. A garment's bound is found by its name (`char_bipedbounds_<sex>_<garment>`); that the game damps hair against it is inferred, and the 3 cm falloff is a guess.", bound.map(|b| b.0).unwrap_or_default()));
                    l.collide = Some(Arc::new(bind_col));
                    char_hair_bounds = Some(Arc::new(live_rig));
                } else {
                    let hairy = ["hair", "brows", "beard", "lashes", "body hair", "eyes", "eyecaps", "teeth", "teeth accessory"];
                    let pts: Vec<[f32; 3]> = skin.iter().filter(|(n, _)| !l.hats.contains(&n.to_ascii_lowercase()) && !hairy.contains(&sixng_core::pedlook::slot_of(&n.to_ascii_lowercase()).as_str())).flat_map(|(_, p)| p.iter().copied()).collect();
                    if !pts.is_empty() {
                        l.collide = Some(Arc::new(sixng_core::groom::Colliders::new(&pts)));
                    }
                }
            }
            // Strand roots of an inferred link must lie on this character:
            // pieces that do not (another head shape, a neighbour's piece)
            // are left out. Only in the neutral body shape, where the skin is
            // where the grooms expect it. A link read from the game is kept whole.
            if *BODY_SHAPE.lock().unwrap() == NEUTRAL_BODY && !l.hair.is_empty() {
                const CELL: f32 = 0.012;
                let key = |p: &[f32; 3]| ((p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32, (p[2] / CELL).floor() as i32);
                // hair, brows, beards and lashes must root on the head; body
                // hair on the head or the body
                let is_head = |n: &str| n.contains("_head_") || n.starts_with("head_");
                let head_cells: std::collections::HashSet<(i32, i32, i32)> = skin.iter().filter(|(n, _)| is_head(n)).flat_map(|(_, pts)| pts.iter().map(key)).collect();
                let all_cells: std::collections::HashSet<(i32, i32, i32)> = skin.iter().filter(|(n, _)| is_head(n) || n.starts_with("hand_") || n.starts_with("feet_")).flat_map(|(_, pts)| pts.iter().map(key)).collect();
                if !head_cells.is_empty() {
                    for h in l.hair.iter_mut().filter(|h| !h.exact && !h.garment_fur) {
                        let cells = if h.slot == "body hair" { &all_cells } else { &head_cells };
                        let all = h.grooms.len();
                        h.grooms.retain(|&off| {
                            let Ok(g) = sixng_core::groom::load(&a, &ix.entries, off) else { return true };
                            let k = g.points_per_strand.max(1);
                            let n = g.strands.max(1);
                            let on = (0..g.strands).filter(|&s| g.points.get(s * k).is_some_and(|r| {
                                let c = key(r);
                                (-1..=1).any(|x| (-1..=1).any(|y| (-1..=1).any(|z| cells.contains(&(c.0 + x, c.1 + y, c.2 + z)))))
                            })).count();
                            on * 10 >= n * 8
                        });
                        h.off_head = all - h.grooms.len();
                        // body hair is fine fuzz in the game; drawn at hair
                        // width it reads as fur, so it is offered but starts off.
                        // Facial slots (`lashes`, `brows`, `beard`) share dense blocks of
                        // near-identical grooms under non-TOC inferred linking, splitting
                        // HMM posterior below 0.2; when `off_head == 0` verifies the roots
                        // sit on this character's head, allow `confidence >= 0.05`.
                        let min_conf = if matches!(h.slot.as_str(), "lashes" | "brows" | "beard") { 0.05 } else { 0.2 };
                        h.shown = h.slot != "body hair" && !h.slot.starts_with("other ") && !h.grooms.is_empty() && (h.confidence >= 0.5 || (h.confidence >= min_conf && h.off_head == 0));
                        // research: SIXNG_SHOW_STRANDS=lashes,... shows those slots' picks whatever their confidence
                        if std::env::var("SIXNG_SHOW_STRANDS").is_ok_and(|v| v.split(',').any(|x| x == h.slot)) && !h.grooms.is_empty() {
                            h.shown = true;
                        }
                    }
                }
            }
        }
        let info = serde_json::json!({ "assembled_from": names, "ids": parts.iter().map(|e| e.id.clone()).collect::<Vec<_>>(), "errors": errs, "outfit_list": look_err.map(|e| format!("not used: {e}")) });
        return Ok(Loaded {
            model,
            lods: first.into_iter().take(1).collect(),
            lod: 0,
            out_root: cache.to_path_buf(),
            source: format!("{} (outfit, {} parts)", prefix, names.len()),
            info,
            parts: opts,
            selected,
            base: String::new(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Arc::new(garment_skins),
            look: look_info,
            standalone_hair: Vec::new(),
            hair_bounds: char_hair_bounds,
        });
    }
    let (q, member) = q
        .split_once('#')
        .map_or((q, None), |(id, member)| (id, Some(member)));
    // entry: "<archive>@<hex>" or a name regex (in levels unless "archive:regex")
    let (archive, rest) = match q.split_once('@') {
        Some((a, o)) => (a.to_string(), Some(o.to_string())),
        None => match q.split_once(':') {
            Some((a, r)) if !a.is_empty() && !a.contains('^') => {
                (a.to_string(), None).clone_with(r)
            }
            _ => ("levels".to_string(), None).clone_with(q),
        },
    };
    let (a, ix) = index_for(ws, &archive, idx)?;
    let e = match rest {
        Some(o) if !o.starts_with('~') => {
            let id = format!("{o}{}", member.map_or(String::new(), |m| format!("#{m}")));
            export::ModelResolver::new(&ix.entries)
                .resolve(&ix.entries, &id)?
                .0
        }
        Some(re) => find_name(&ix, re.trim_start_matches('~'))?,
        None => unreachable!(),
    };
    let selected = member
        .map(|name| export::member_entry(e, name))
        .transpose()?;
    let e = selected.as_ref().unwrap_or(e);
    let resolved_fx: Option<(String, PartFx)> = if let Some((lbl, f)) = standalone_fx {
        Some((lbl.to_string(), f.clone()))
    } else if let Some(vi) = want_variant {
        e.name.as_deref().and_then(|dname| {
            let vset = sixng_core::pedlook::drawable_variants(&ws.game, &a, &ix, dname).ok()?;
            let v = vset.variants.get(vi)?;
            Some((v.label.clone(), part_fx_from_look_part(&v.part)))
        })
    } else {
        None
    };
    let is_animal_entry = e.name.as_deref().is_some_and(|n| {
        crate::assemble::is_animal(n) || sixng_core::partskin::animal_root(n).is_some()
    });
    let standalone_shape = if is_animal_entry { NEUTRAL_BODY } else { *BODY_SHAPE.lock().unwrap() };
    let (model, lods, mut info) = if let Some((lbl, f)) = &resolved_fx {
        let (mut m, _, lods, mut info) = export_load_shaped(
            &a,
            e,
            cache,
            lod,
            &f.skins,
            (&[], 0),
            standalone_shape,
            &[],
            &f.tex_remap,
            fx_export_tint(f),
            fx_export_preset(f),
            (None, None),
        )?;
        let _ = colour_part(&mut m, f, &ws.game, cache);
        if !f.decorations.is_empty() {
            let _ = bake_garment_decorations(&mut m, &f.decorations, &ws.game);
        }
        if let Some(o) = info.as_object_mut() {
            o.insert("standalone_variant".into(), serde_json::json!(lbl));
        }
        (m, lods, info)
    } else if standalone_shape != NEUTRAL_BODY {
        export_load_shaped(
            &a,
            e,
            cache,
            lod,
            &[],
            (&[], 0),
            standalone_shape,
            &[],
            &[],
            None,
            None,
            (None, None),
        )
        .map(|(m, _, lods, info)| (m, lods, info))?
    } else {
        export_load(&a, e, cache, lod)?
    };
    let level = lod;
    let lod = lod_index(&lods, level);
    // animals: the fragment is a skeleton with a placeholder plane; add the textured parts
    let name = e.name.as_deref().unwrap_or("");
    if crate::assemble::is_animal(name) && e.rtype.as_deref() == Some("ft") {
        // Switching to a different animal resets the coat variation back to default (0).
        {
            let mut cur_root = ANIMAL_COAT_ROOT.lock().unwrap();
            if !cur_root.eq_ignore_ascii_case(name) {
                *cur_root = name.to_string();
                ANIMAL_COAT.store(0, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let coat_idx = ANIMAL_COAT.load(std::sync::atomic::Ordering::Relaxed);
        if let Ok(ps) = sixng_core::partskin::get(&ws.game) {
            let ttpf = sixng_core::ttpf::global(&ws.game);
            let pals = sixng_core::pedtint::palettes(&ws.game).ok();
            let painted = |h: u64| ttpf.get(h).is_some_and(|(_, t)| matches!(t.dxgi_format, 29 | 72 | 75 | 78 | 91 | 99));
            let tintable = |p: &sixng_core::partskin::Preset| {
                !p.untinted() && p.tint[0] != 255 && ttpf.get(p.albedo).is_some() && pals.as_ref().is_some_and(|ps| ps.contains_key(&p.palette))
            };
            let n = ps.coat_count(name, painted, tintable);
            if n > 1 {
                *ANIMAL_COAT_SEEN.lock().unwrap() = Some((name.to_string(), coat_idx % n, n));
            }
        }
        let opts = crate::assemble::animal_options(&ix, name);
        let (selected, parts) = pick(&ix, &opts, &sel);
        let (m, _, names, _, skin, mut colours, mask, _, _, _) = load_parts(&a, &parts, cache, level, Some(model), &HashMap::new(), &ws.game, &[]);
        let mut model = m.expect("root model passed in");
        let borrowed = tint_masks_from_painted(&mut model, &mut colours, &mask);
        // fur: the grooms of this animal's fur variants (cached per animal)
        let fur = match sixng_core::names::work_dir() {
            Some(work) if !skin.is_empty() => Some(sixng_core::furlink::for_animal(&work, &a, &ix.entries, name, &skin).map_err(|e| {
                eprintln!("[fur] {name}: {e:#}");
                format!("{e:#}")
            })),
            _ => None,
        };
        let mut info = info;
        if let Some(o) = info.as_object_mut() {
            o.insert("assembled_from".into(), serde_json::json!(names));
            if borrowed {
                o.insert("tint_mask_colour".into(), "tint-mask coats take the mean colour of this animal's painted parts (a stand-in: the game's tint palette is not decoded)".into());
            }
        }
        let source = if names.is_empty() {
            format!("{} {}", e.id, name)
        } else {
            format!("{} {} (+{} parts)", e.id, name, names.len())
        };
        let lods = if opts.is_empty() {
            lods
        } else {
            lods.into_iter().skip(lod).take(1).collect()
        };
        let lod = if opts.is_empty() { lod } else { 0 };
        let hair_bounds = {
            let pieces = body_bound_pieces(&a, &ix.entries, name, &model.joints);
            (!pieces.is_empty()).then(|| Arc::new(sixng_core::hairsim::LiveBoundRig { pieces }))
        };
        return Ok(Loaded {
            model,
            lods,
            lod,
            out_root: cache.to_path_buf(),
            source,
            info,
            parts: opts,
            selected,
            base: String::new(),
            fur,
            fur_skin: Arc::new(colours),
            garment_skins: Default::default(),
            look: None,
            standalone_hair: Vec::new(),
            hair_bounds,
        });
    }
    // weapons: the model is a skeleton with a placeholder shell; the parts
    // (receiver, barrel, stock, magazine ...) are separate models that mount
    // on its attach-point bones
    if sixng_core::weapon::is_weapon(name) {
        let wcat = weapon_catalog(ws);
        let opts = sixng_core::weapon::weapon_options_for(&ix.entries, name, wcat);
        if !opts.is_empty() {
            let fam = wcat.and_then(|c| c.family(name));
            let mut model_slot_hex: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
            if let Some(f) = fam {
                for (sh, mhs) in &f.slots {
                    for mh in mhs {
                        model_slot_hex.entry(mh.as_str()).or_insert(sh.as_str());
                    }
                }
            }
            let (selected, parts) = pick(&ix, &opts, &sel);
            let bones = |info: &serde_json::Value| -> Vec<(String, sixng_core::weapon::Mat)> {
                info["drawable"]["skeleton"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|b| Some((b["name"].as_str()?.to_string(), serde_json::from_value(b["bind_matrix"].clone()).ok()?)))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let mut got = Vec::new();
            let mut errs = Vec::new();
            let presets = material_presets(ws);
            let mut coloured = Vec::new();
            // the finishes the weapon's family offers for each shown part's type
            let mut finishes: Vec<serde_json::Value> = Vec::new();
            for p in &parts {
                let pn = p.name.clone().unwrap_or_default();
                let pmh = sixng_core::weapon::model_hash(&pn);
                let cat_slot = model_slot_hex.get(pmh.as_str()).copied();
                match export_load(&a, p, cache, level) {
                    Ok((mut m, _, pi)) => {
                        let offered = presets.and_then(|ix| Some((ix, ix.weapon_finishes(&pn)?)));
                        let chosen = offered
                            .and_then(|(ix, (slot, _))| finish.get(slot).filter(|pr| ix.colours(pr).is_some()).map(String::as_str))
                            .or_else(|| {
                                let ix = presets?;
                                let sh = cat_slot?;
                                finish.get(sh).filter(|pr| ix.colours(pr).is_some()).map(String::as_str)
                            });
                        if let Some((ix, (slot, list))) = offered {
                            if !finishes.iter().any(|f| f["slot"] == slot) {
                                let swatch = |pr: &str| -> Vec<String> {
                                    let mut c: Vec<String> = ix.colours(pr).into_iter().flatten().flatten().map(|c| format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2])).collect();
                                    c.dedup();
                                    c.truncate(3);
                                    c
                                };
                                // a finish has no recovered name: label it by its colours (nearest colour words)
                                let label = |pr: &str| -> String {
                                    let mut w: Vec<&str> = ix.colours(pr).into_iter().flatten().flatten().map(|c| sixng_core::pedtint::nearest_word([c[0], c[1], c[2]])).collect();
                                    w.dedup();
                                    let mut seen = std::collections::HashSet::new();
                                    w.retain(|x| seen.insert(*x));
                                    w.truncate(3);
                                    w.join(" / ")
                                };
                                let group = sixng_core::matlib::part_type_name(slot).map(str::to_string).unwrap_or_else(|| sixng_core::weapon::part_slot_any(name, &pn).unwrap_or_default());
                                finishes.push(serde_json::json!({"slot": slot, "group": group, "part": pn, "selected": chosen,
                                    "options": list.iter().map(|(v, pr)| serde_json::json!({"variant": v, "preset": pr, "colours": swatch(pr), "label": label(pr)})).collect::<Vec<_>>()}));
                            }
                        }
                        if let Some(pr) = presets.and_then(|ix| colour_weapon(&mut m, &pn, ix, cache, chosen)) {
                            coloured.push(format!("{pn}={pr}"));
                        }
                        got.push((sixng_core::weapon::part_slot_any(name, &pn).unwrap_or_default(), bones(&pi), m, pn))
                    }
                    Err(err) => errs.push(format!("{pn}: {err:#}")),
                }
            }
            let placed = sixng_core::weapon::place(&bones(&info), &got.iter().map(|g| (g.0.clone(), g.1.clone())).collect::<Vec<_>>());
            let mut model = model;
            let (mut names, mut loose) = (Vec::new(), Vec::new());
            if placed.iter().any(|t| t.is_some()) {
                // the shell stands in for the parts
                model.meshes.clear();
                model.triangles = 0;
                model.vertices = 0;
            }
            for ((_, _, mut m, pn), t) in got.into_iter().zip(placed) {
                match t {
                    Some(t) => {
                        // RAGE model space (Z-up) to glTF (Y-up): (x, y, z) -> (x, z, -y)
                        let c = Mat4::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
                        transform_model(&mut m, c * Mat4::from_cols_array(&t) * c.inverse());
                        glb::merge(&mut model, m);
                        names.push(pn);
                    }
                    None => loose.push(pn),
                }
            }
            let opt_by_hash: std::collections::HashMap<String, u64> = opts.iter().map(|o| (sixng_core::weapon::model_hash(&o.name), o.off)).collect();
            let weapon_builds: Vec<serde_json::Value> = fam
                .map(|f| {
                    f.builds
                        .iter()
                        .filter_map(|b| {
                            let mut part_offs: Vec<u64> = Vec::new();
                            let mut build_finishes: Vec<[&str; 2]> = Vec::new();
                            for (slot, mh, fin) in &b.parts {
                                if let Some(&off) = opt_by_hash.get(mh) {
                                    if !part_offs.contains(&off) {
                                        part_offs.push(off);
                                    }
                                }
                                if let Some(pr) = fin {
                                    build_finishes.push([slot.as_str(), pr.as_str()]);
                                }
                            }
                            (!part_offs.is_empty()).then(|| {
                                serde_json::json!({
                                    "preset": b.preset,
                                    "spec": b.spec,
                                    "weathering": b.weathering,
                                    "pickup": b.pickup,
                                    "parts": part_offs,
                                    "finishes": build_finishes,
                                })
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut info = info;
            if let Some(o) = info.as_object_mut() {
                o.insert("assembled_from".into(), serde_json::json!(names));
                o.insert("parts_without_mount".into(), serde_json::json!(loose));
                if !weapon_builds.is_empty() {
                    o.insert("weapon_builds".into(), serde_json::json!(weapon_builds));
                }
                if !finishes.is_empty() {
                    o.insert("weapon_finishes".into(), serde_json::json!(finishes));
                    o.insert("weapon_finishes_note".into(), "finishes are the variant presets that the finish mods of a weapon list for the part type of this component (frame, slide, grip, barrel …). No finish mod is a weapon's default mod, so the default is the part's own preset. Variant names are not recovered.".into());
                }
                if !coloured.is_empty() {
                    o.insert("weapon_presets".into(), serde_json::json!(coloured));
                    o.insert("weapon_colour_note".into(), "weapon parts take the base colours of their layered-material preset (weapon library of data.rpf), one per sub-material, picked by the part's materialid texture or, without one, per vertex (green byte of the colour stream / 4). The tile texture, the gradient and the tint-mask, dirt and wear layers are not applied.".into());
                }
                o.insert("assembly_note".into(), "weapon parts mount on attach-point bones (a part's AAP_<slot> root on the WAP_<slot> bone of the base or of another part). Shared attachments (w_at_*) and cross-family parts come from the weapon's 5ad6772f part set; named presets (8d690ccf) evaluate mod-swap conditions (including 349a32ad bundles) and finish overrides. Parts listed in parts_without_mount found no attach point on this build and are left out.".into());
                if !errs.is_empty() {
                    o.insert("part_errors".into(), serde_json::json!(errs));
                }
            }
            return Ok(Loaded {
                model,
                lods: lods.into_iter().skip(lod).take(1).collect(),
                lod: 0,
                out_root: cache.to_path_buf(),
                source: format!("{} {} (+{} parts)", e.id, name, names.len()),
                info,
                parts: opts,
                selected,
                base: String::new(),
                fur: None,
                fur_skin: Arc::new(Vec::new()),
                garment_skins: Default::default(),
                look: None,
                standalone_hair: Vec::new(),
                hair_bounds: None,
            });
        }
    }
    // vehicles: mod parts (bonnets, bumpers, spoilers, exhausts, truck beds
    // ...) are separate models; the vehicle data says which bone each is
    // modelled around and which stock bones it replaces. The parts of the
    // first configuration are on by default. Boats have no wheel mounts
    // but fit parts the same way (the Rhode's outboard engine): a fragment
    // with a chassis bone counts as a vehicle too.
    let mut veh_opts = Vec::new();
    let has_chassis = info["drawable"]["skeleton"].as_array().is_some_and(|b| b.iter().any(|b| b["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("chassis"))));
    if e.rtype.as_deref() == Some("ft") && (has_chassis || info["wheel_mounts"].as_array().is_some_and(|w| !w.is_empty())) {
        let db = sixng_core::names::work_dir().and_then(|w| crate::vehicle_db::shared(&export::game_root(&a).to_string_lossy(), &w.to_string_lossy()).ok());
        if let Some(v) = db.as_ref().and_then(|db| crate::vehicle_db::find(db, &crate::vehicle_db::model_key(name))) {
            let (opts, mut kits, part_names, assets, chassis_fixed) = vehicle_part_options(&ix, name, v);
            // no choice made yet: the parts of the first configuration
            let chosen: Vec<u64> = sel
                .clone()
                .unwrap_or_else(|| {
                    // one per group (a part list also holds the choices of its option lists)
                    let mut groups = std::collections::HashSet::new();
                    opts.iter().filter(|o| o.default && groups.insert(o.group.clone())).map(|o| o.off).collect()
                })
                .into_iter()
                .filter(|o| kits.contains_key(o))
                .collect();
            // The stock alternatives of the fitted parts (bonnet variants,
            // aerial, light bar and plate mounts, engine pieces): a fitted
            // part sets keys, and each switch of a fitted part shows the
            // element its options give for them, else its default.
            const STOCK: u64 = u64::MAX;
            let mut chosen = chosen;
            let fitted: std::collections::HashSet<u32> = chosen.iter().flat_map(|o| part_names.get(o).into_iter().flatten().copied()).collect();
            let keys: std::collections::HashSet<u32> = fitted.iter().flat_map(|p| v.part_keys.get(p).into_iter().flatten().copied()).collect();
            // A fitted part can change the wheels (a widebody kit, spacers):
            // each wheel moves out from the centre line by the offsets and
            // spacings for its axle, and its tyre widens. Applied to the
            // stored wheel mounts, which place wheels and brakes.
            let (mut out, mut wide) = ([0.0f32; 2], [0.0f32; 2]);
            for f in fitted.iter().flat_map(|p| v.wheel_fits.get(p).into_iter().flatten()) {
                for axle in 0..2 {
                    if crate::vehicle_db::fit_on_axle(f.axles, axle) {
                        out[axle] += f.offset + f.spacing;
                        wide[axle] += f.width;
                    }
                }
            }
            if out != [0.0; 2] || wide != [0.0; 2] {
                for m in info["wheel_mounts"].as_array_mut().into_iter().flatten() {
                    let axle = m["bone"].as_str().is_some_and(is_rear) as usize;
                    for k in ["centre", "pivot", "brake_centre"] {
                        if let Some(x) = m[k][0].as_f64() {
                            m[k][0] = (x + (out[axle] as f64).copysign(x)).into();
                        }
                    }
                    if let Some(w) = m["half_width"].as_f64() {
                        m["half_width"] = (w + wide[axle] as f64 / 2.0).into();
                    }
                }
                info["wheel_fit_applied"] = serde_json::json!({"out": out, "width": wide});
            }
            // the part names fitted: their colour changes are applied with the look
            info["fitted_parts"] = serde_json::json!(fitted.iter().map(|p| format!("{p:08x}")).collect::<Vec<_>>());
            let mut stock: Vec<(u64, u32, Vec<u32>)> = chassis_fixed;
            stock.extend(
                v.switches
                    .iter()
                    .filter(|s| s.part.is_none_or(|p| fitted.contains(&p)))
                    .filter_map(|s| s.pick(&keys))
                    .filter_map(|e| Some((*assets.get(&e.asset)?, e.bone, e.hides.clone()))),
            );
            if !stock.is_empty() {
                kits.insert(STOCK, stock);
                chosen.push(STOCK);
            }
            if !chosen.is_empty() {
                let joaat = |s: &str| sixng_core::meta7a::joaat(&s.to_ascii_lowercase());
                let mut model = model;
                // stock pieces the chosen parts replace
                let hidden: std::collections::HashSet<u32> = chosen.iter().flat_map(|o| kits[o].iter().flat_map(|k| k.2.iter().copied())).collect();
                let gone: Vec<bool> = model.joints.iter().map(|j| hidden.contains(&joaat(&j.name))).collect();
                if gone.iter().any(|g| *g) {
                    for me in model.meshes.iter_mut().filter(|m| m.skinned) {
                        let keep: Vec<u32> = me.indices.chunks_exact(3).filter(|t| !t.iter().all(|&i| gone.get(me.verts[i as usize].joints[0] as usize).copied().unwrap_or(false))).flatten().copied().collect();
                        me.indices = keep;
                    }
                }
                let binds = |info: &serde_json::Value| -> HashMap<u32, sixng_core::weapon::Mat> {
                    info["drawable"]["skeleton"]
                        .as_array()
                        .map(|b| b.iter().filter_map(|b| Some((joaat(b["name"].as_str()?), serde_json::from_value(b["bind_matrix"].clone()).ok()?))).collect())
                        .unwrap_or_default()
                };
                let mut bind = binds(&info);
                let mut joint_of: HashMap<u32, usize> = model.joints.iter().enumerate().map(|(i, j)| (joaat(&j.name), i)).collect();
                let (mut names, mut errs) = (Vec::new(), Vec::new());
                // bodies first: the parts that mount on a bed's bones (its
                // rear bumper, its tailgate) need the bed in place
                let is_body = |o: &u64| opts.iter().any(|x| x.off == *o && x.group.starts_with("body"));
                let mut order: Vec<&u64> = chosen.iter().filter(|o| is_body(o)).collect();
                order.extend(chosen.iter().filter(|o| !is_body(o)));
                // a model two chosen parts fit on the same bone goes on once
                // (a pickup's rear bumper: of its bed part and of the part
                // in the rear bumper slot). Fixed-point multi-pass mounting
                // lets sub-parts mount on bones introduced by another fitted
                // part (e.g. a boat mast's frame/ladder on `fortune_mast2`).
                let mut once: std::collections::HashSet<(u64, u32)> = std::collections::HashSet::new();
                let mut pending: Vec<(u64, u32, bool)> = Vec::new();
                for o in order {
                    let by_name = is_body(o);
                    for (off, bone, _) in &kits[o] {
                        if once.insert((*off, *bone)) {
                            pending.push((*off, *bone, by_name));
                        }
                    }
                }
                for _ in 0..4 {
                    let mut mounted_any = false;
                    let mut next_pending = Vec::new();
                    for (off, bone, by_name) in pending {
                        // A part lists a model per mounting bone (side
                        // guards in short, mid and long for the chassis
                        // lengths): only the ones whose bone this vehicle
                        // (or a fitted part) has are fitted. Bone 0 is the
                        // vehicle itself.
                        if bone != 0 && !bind.contains_key(&bone) && !by_name {
                            next_pending.push((off, bone, by_name));
                            continue;
                        }
                        let Some(pe) = ix.entries.iter().find(|x| x.off == off) else { continue };
                        let pn = pe.name.clone().unwrap_or_default();
                        match export_load(&a, pe, cache, level) {
                            Ok((mut m, _, part_info)) => {
                                // the part is modelled around its bone: put it at the bone's bind pose
                                let t = bind.get(&bone).copied().unwrap_or(sixng_core::weapon::IDENTITY);
                                let parent_joint = joint_of.get(&bone).copied();
                                // A body overrides chassis bones of the same
                                // name (a bed's bumper_r, boot ...); other
                                // fitted parts only add bones not already on
                                // the vehicle so child sub-parts can mount on
                                // them and follow the parent joint.
                                let t_mat = Mat4::from_cols_array(&t);
                                for (h, b) in binds(&part_info) {
                                    let world = (t_mat * Mat4::from_cols_array(&b)).to_cols_array();
                                    if by_name {
                                        bind.insert(h, world);
                                    } else {
                                        bind.entry(h).or_insert(world);
                                    }
                                    if let Some(pj) = parent_joint {
                                        joint_of.entry(h).or_insert(pj);
                                    }
                                }
                                let c = Mat4::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
                                transform_model(&mut m, c * t_mat * c.inverse());
                                let first = model.meshes.len();
                                glb::merge(&mut model, m);
                                // sticker zones are numbered per model: mark
                                // which fitted part a vertex came from (the
                                // part's place in `assembled_from`, from 1)
                                let slot = (names.iter().position(|n| *n == pn).unwrap_or(names.len()) + 1).min(255) as u8;
                                for v in model.meshes[first..].iter_mut().flat_map(|me| me.verts.iter_mut()) {
                                    v.zone[1] = slot;
                                }
                                // and follows that bone (an opened bonnet takes its replacement with it)
                                if let Some(j) = parent_joint {
                                    for me in &mut model.meshes[first..] {
                                        me.skinned = true;
                                        for v in &mut me.verts {
                                            v.joints = [j as u16, 0, 0, 0];
                                            v.weights = [255, 0, 0, 0];
                                        }
                                    }
                                }
                                names.push(pn);
                                mounted_any = true;
                            }
                            Err(err) => errs.push(format!("{pn}: {err:#}")),
                        }
                    }
                    pending = next_pending;
                    if pending.is_empty() || !mounted_any {
                        break;
                    }
                }
                let mut info = info;
                if let Some(o) = info.as_object_mut() {
                    o.insert("assembled_from".into(), serde_json::json!(names));
                    o.insert("assembly_note".into(), "mod parts are placed at the bind pose of the bone the vehicle data names for them, and the stock pieces on the bones they replace are left out".into());
                    if !errs.is_empty() {
                        o.insert("part_errors".into(), serde_json::json!(errs));
                    }
                }
                return Ok(Loaded {
                    model,
                    lods: lods.into_iter().skip(lod).take(1).collect(),
                    lod: 0,
                    out_root: cache.to_path_buf(),
                    source: format!("{} {} (+{} parts)", e.id, name, names.len()),
                    info,
                    parts: opts,
                    selected: chosen.into_iter().filter(|o| *o != STOCK).collect(),
                    base: String::new(),
                    fur: None,
                    fur_skin: Default::default(),
                    garment_skins: Default::default(),
                    look: None,
                    standalone_hair: Vec::new(),
                    hair_bounds: None,
                });
            }
            veh_opts = opts;
        }
    }
    // Standalone clothing-with-fur drawables (e.g. animal costumes, novelty
    // tails/masks/gloves/shoes, fuzzy sliders): resolve attached `hairlink`
    // grooms (`part == "other"`) and capture `GarmentSurface::from_model(&model)`
    // so both default and outfit-Variation previews render live-colored fur that
    // tracks body-shape, pose, and animation skinning via `FurRig`.
    let mut garment_skins: HashMap<String, GarmentSurface> = HashMap::new();
    let mut standalone_hair: Vec<HairPick> = Vec::new();
    let mut standalone_hair_bounds: Option<Arc<sixng_core::hairsim::LiveBoundRig>> = None;
    if !name.is_empty() && !is_animal_entry && veh_opts.is_empty() {
        let name_lo = name.to_ascii_lowercase();
        if let Ok((pa, pix)) = index_for(ws, "packs", idx) {
            if let Ok(t) = sixng_core::hairlink::get(&ws.work, &pa, &pix.entries) {
                if let Some(l) = t
                    .by_placeholder(&name_lo)
                    .filter(|l| l.part == "other" && l.confidence >= 0.5 && !l.grooms.is_empty())
                {
                    let grooms = t.uncontested(l);
                    if !grooms.is_empty() {
                        let mut gs = GarmentSurface::from_model(&model);
                        gs.mesh_range = Some(0..model.meshes.len());
                        garment_skins.insert(l.placeholder.to_ascii_lowercase(), gs);
                        let asset_sets = sixng_core::hairsets::get(&ws.work, &pa, &pix.entries);
                        let slot = sixng_core::pedlook::slot_of(&l.placeholder);
                        let asset = asset_sets.of(sixng_core::meta7a::asset_id(&l.placeholder));
                        let tone = asset.filter(|s| s.colour != 0 || s.param != 0).map(|s| {
                            let white = sixng_core::hairtone::Preset {
                                a: [255, 255, 255],
                                b: [255, 255, 255],
                                texture: 0,
                                flag: false,
                                values: Default::default(),
                            };
                            HairTone {
                                name: s.colour,
                                set: s.colour,
                                slot: slot.clone(),
                                param: s.param,
                                variants: [white.clone(), white.clone(), white.clone(), white],
                            }
                        });
                        standalone_hair.push(HairPick {
                            slot,
                            placeholder: l.placeholder.clone(),
                            confidence: l.confidence,
                            exact: t.exact,
                            grooms,
                            off_head: 0,
                            shown: true,
                            colour: None,
                            tone,
                            mat_map_preset: None,
                            garment_fur: true,
                        });
                        if !model.joints.is_empty() {
                            let sex = if sixng_core::pedskel::is_female_name(&name_lo) { "female" } else { "male" };
                            let pieces = body_bound_pieces(
                                &pa,
                                &pix.entries,
                                &format!("char_bipedbounds_{sex}_{name_lo}"),
                                &model.joints,
                            );
                            if !pieces.is_empty() {
                                standalone_hair_bounds = Some(Arc::new(sixng_core::hairsim::LiveBoundRig { pieces }));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(Loaded {
        model,
        lods,
        lod,
        out_root: cache.to_path_buf(),
        source: format!("{} {}", e.id, name).trim().to_string(),
        info,
        parts: veh_opts,
        selected: Vec::new(),
        base: String::new(),
        fur: None,
        fur_skin: Default::default(),
        garment_skins: Arc::new(garment_skins),
        look: None,
        standalone_hair,
        hair_bounds: standalone_hair_bounds,
    })
}

impl ModelView {
    /// Whether the panel on this bone is to stay shut (its box is unticked).
    fn panel_off(&self, bone: &str) -> bool {
        !self.panels_off.is_empty() && self.panels_off.contains(&bone.to_ascii_lowercase())
    }

    /// A row of tick boxes, one per panel bone: an unticked panel stays shut
    /// while its slider moves the others.
    fn panel_boxes(&mut self, ui: &mut egui::Ui, joints: Vec<usize>) {
        let Some(l) = self.loaded.as_ref() else { return };
        let mut names: Vec<String> = joints.iter().filter_map(|i| l.model.joints.get(*i)).map(|j| j.name.to_ascii_lowercase()).collect();
        names.sort();
        ui.horizontal_wrapped(|ui| {
            for n in names {
                let mut on = !self.panels_off.contains(&n);
                if ui.checkbox(&mut on, panel_label(&n)).on_hover_text(format!("Unticked, this one stays shut while the slider moves the others ({n}).")).changed() {
                    if on {
                        self.panels_off.remove(&n);
                    } else {
                        self.panels_off.insert(n);
                    }
                }
            }
        });
    }
}

/// What a panel's tick box says, from its bone name: `door_dside_f` is the
/// driver's front door, `window_lr_mover` the left rear window.
fn panel_label(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    let end = |c: &str| match c {
        "f" => "front",
        "r" => "rear",
        "m" => "middle",
        _ => "",
    };
    if let Some(r) = n.strip_prefix("door_") {
        let (side, at) = r.split_once('_').unwrap_or((r, ""));
        let side = match side {
            "dside" => "driver",
            "pside" => "passenger",
            o => o,
        };
        return format!("{side} {}", end(at)).trim().to_string();
    }
    if let Some(r) = n.strip_prefix("window_").map(|r| r.trim_end_matches("_mover")) {
        if r.len() == 2 {
            let side = if r.starts_with('l') { "left" } else { "right" };
            return format!("{side} {}", end(&r[1..])).trim().to_string();
        }
        return r.to_string();
    }
    n
}

/// The hinged panels of a vehicle: door, bonnet and boot bones, with the
/// axis and the direction that opens them. Doors turn about the vertical
/// through their bone, away from the car's centre line; bonnet and boot turn
/// about the lateral axis so that the panel rises. The direction comes from
/// where the panel's vertices lie relative to its bone (a front-hinged
/// bonnet and a rear-hinged door open the right way); the opening angle is
/// the slider's, not a stored limit.
///
/// A door bone named in `sliding` (model.json `sliding_doors`, from the bone
/// flags) slides along its bone's track instead: the bone's own forward
/// axis, which the model turns a little about the vertical so that the door
/// moves out of its opening as it moves back. It always moves towards the
/// rear. How far is not stored: the door's front edge stops 5 cm short of
/// the rear end of its opening at sill height (where a wheel arch cuts into
/// the door the opening is shorter there), so that a roller bracket at the
/// door's bottom front edge stays in the opening instead of running into
/// the panel behind it; and never more than 0.9 of the door's length.
fn find_hinges(model: &glb::Model, sliding: &[String]) -> HashMap<usize, (u8, Vec3, f32)> {
    let kind = |n: &str| match n.to_ascii_lowercase().as_str() {
        "door_dside_f" | "door_dside_r" | "door_pside_f" | "door_pside_r" | "door_dside_m" | "door_pside_m" => Some(0u8),
        "bonnet" => Some(1),
        "boot" => Some(2),
        _ => None,
    };
    // hinge bone of each joint (itself or its nearest hinge ancestor)
    let mut owner: Vec<Option<usize>> = vec![None; model.joints.len()];
    for i in 0..model.joints.len() {
        let (mut k, mut depth) = (Some(i), 0);
        while let Some(j) = k {
            if kind(&model.joints[j].name).is_some() {
                owner[i] = Some(j);
                break;
            }
            depth += 1;
            k = model.joints[j].parent.filter(|p| *p != j && depth < 64);
        }
    }
    // a sliding door's track in model space, pointing to the rear (+Z here;
    // the bone's forward axis is its local Z after the change to Y-up)
    let track = |h: usize| -> Option<Vec3> {
        sliding.contains(&model.joints[h].name.to_ascii_lowercase()).then(|| {
            let z = Mat4::from_cols_array(&model.joints[h].ibm).inverse().z_axis.truncate().normalize_or_zero();
            if z.z < 0.0 { -z } else { z }
        })
    };
    let mut sum: HashMap<usize, (Vec3, f32)> = HashMap::new();
    // a sliding door's own vertices: place along its track, height
    let mut span: HashMap<usize, Vec<(f32, f32)>> = HashMap::new();
    for me in model.meshes.iter().filter(|m| m.skinned) {
        for v in &me.verts {
            if let Some(h) = owner.get(v.joints[0] as usize).copied().flatten() {
                let e = sum.entry(h).or_insert((Vec3::ZERO, 0.0));
                e.0 += Vec3::from(v.pos);
                e.1 += 1.0;
                if let Some(t) = track(h).filter(|_| v.joints[0] as usize == h) {
                    span.entry(h).or_default().push((t.dot(Vec3::from(v.pos)), v.pos[1]));
                }
            }
        }
    }
    sum.into_iter()
        .filter_map(|(h, (s, n))| {
            let centre = s / n.max(1.0);
            let pivot = Mat4::from_cols_array(&model.joints[h].ibm).inverse().w_axis.truncate();
            let d = centre - pivot;
            let k = kind(&model.joints[h].name)?;
            if let (Some(t), Some(s)) = (track(h), span.get(&h).filter(|s| s.len() >= 8)) {
                let mut along: Vec<f32> = s.iter().map(|p| p.0).collect();
                along.sort_by(|a, b| a.total_cmp(b));
                // the panel's front edge: a bracket that reaches forward of
                // it is a few vertices only (32 of 3,564 on the minivan)
                let (front, rear) = (along[along.len() * 3 / 100], along[along.len() - 1]);
                let (low, high) = s.iter().fold((f32::MAX, f32::MIN), |m, p| (m.0.min(p.1), m.1.max(p.1)));
                // the rear end of the opening at sill height
                let sill = s.iter().filter(|p| p.1 < low + 0.15 * (high - low)).map(|p| p.0).fold(f32::MIN, f32::max);
                let travel = (sill - front - 0.05).min(0.9 * (rear - along[0])).max(0.0);
                // the travel in the bone's own space (a swing is applied there)
                let local = Mat4::from_cols_array(&model.joints[h].ibm).transform_vector3(t * travel);
                return Some((h, (3, local, 1.0)));
            }
            Some((
                h,
                if k == 0 {
                    // about Y a point moves in x by d.z * angle: outwards from the centre line
                    (k, Vec3::Y, if centre.x * d.z >= 0.0 { 1.0 } else { -1.0 })
                } else {
                    // about X a point moves in y by -d.z * angle: upwards
                    (k, Vec3::X, if d.z > 0.0 { -1.0 } else { 1.0 })
                },
            ))
        })
        .collect()
}

/// Struts and rods that span a hinged panel and the body: a bone named
/// `strut_male_<x>` / `strut_female_<x>` with a `strut_male_target_<x>` /
/// `strut_female_target_<x>` bone, or `<x>_lookat<y>` with `<x>_target<y>`,
/// where one of the two hangs from a door, the bonnet or the boot and the
/// other does not hang from the same panel.
fn find_aims(model: &glb::Model) -> Vec<(usize, usize)> {
    let names: Vec<String> = model.joints.iter().map(|j| j.name.to_ascii_lowercase()).collect();
    let by_name: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let panel = |n: &str| matches!(n, "door_dside_f" | "door_dside_r" | "door_pside_f" | "door_pside_r" | "bonnet" | "boot");
    // the panel a joint hangs from
    let owner = |i: usize| {
        let (mut k, mut depth) = (Some(i), 0);
        while let Some(j) = k {
            if panel(&names[j]) {
                return Some(j);
            }
            depth += 1;
            k = model.joints[j].parent.filter(|p| *p != j && depth < 64);
        }
        None
    };
    names
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let target = if n.contains("_lookat") {
                n.replacen("_lookat", "_target", 1)
            } else if n.starts_with("strut_") && !n.contains("target") && !n.contains("mesh") {
                if n.contains("_female") { n.replacen("_female", "_female_target", 1) } else if n.contains("_male") { n.replacen("_male", "_male_target", 1) } else { return None }
            } else {
                return None;
            };
            let t = *by_name.get(target.as_str())?;
            (owner(i) != owner(t)).then_some((i, t))
        })
        .collect()
}

fn is_rear(bone: &str) -> bool {
    bone.strip_prefix("wheel_").map(|s| s.chars().nth(1) == Some('r')).unwrap_or(false)
}

/// Radial scale of rim and tyre bead that puts the rim at `ratio` x the
/// tyre's outer radius (1 with no ratio, a single model, or a ratio the
/// models cannot take).
fn rim_factor(boxes: &[[[f32; 3]; 2]], ratio: f32) -> f32 {
    let radius = |b: &[[f32; 3]; 2]| b[0][1].abs().max(b[1][1].abs()).max(b[0][2].abs()).max(b[1][2].abs());
    let mut r: Vec<f32> = boxes.iter().map(radius).collect();
    r.sort_by(f32::total_cmp);
    match (r.first(), r.last()) {
        (Some(&rim), Some(&tyre)) if r.len() >= 2 && ratio > 0.0 && rim > 0.0 && tyre > rim => (ratio * tyre / rim).clamp(0.5, 0.97 * tyre / rim),
        _ => 1.0,
    }
}

/// The movers of the side windows (`window_lf_mover` with the glass on its
/// child `window_lf`): joint index, the downward direction along the glass
/// and a point on the glass's bottom edge, in the mover's own space. The
/// plane of the glass is taken from its triangles.
/// A leg or a door of a retractable landing gear: its joint, the axis it
/// turns about (in the joint's own space) and the angle of the full travel.
struct GearPart {
    joint: usize,
    axis: Vec3,
    angle: f32,
    door: bool,
    /// a leg's mesh in model space (bind pose): what is fitted inside it
    /// and hangs on no leg bone goes up with it
    bbox: [Vec3; 2],
    /// a wheel bone outside the leg's bones that sits in a leg's mesh: the
    /// leg's pivot and axis in model space, which it turns about instead
    follow: Option<(Vec3, Vec3)>,
    /// a door's actuator rod: drawn only while the doors are open
    hide: bool,
}

/// The retractable landing gear of an aircraft: only models with gear door
/// bones (`gear_door_*`, `gear_inner_door_*`); fixed gear and floats carry
/// leg bones too. Nothing in the files says how a leg folds, so it is
/// worked out from the meshes in the bind pose (gear down, doors open):
///
/// - a leg turns a quarter turn about a horizontal axis through its bone,
///   towards its doors (the middle of the door meshes on its side within
///   2.5 m along the body), along the body or across it, whichever is the
///   larger part; where the doors lie within 0.3 of the leg's length of
///   the bone, a leg on the centre line folds forwards and a side leg
///   inwards;
/// - a door that does not hang on a leg turns about its longer horizontal
///   side, towards the nearest leg's bone, until it lies level;
/// - wheel bones and brace or strut bones that hang from the body instead
///   of a leg bone go up with the leg they belong to, as one piece.
fn find_gear(model: &glb::Model) -> Vec<GearPart> {
    let kind = |n: &str| -> Option<bool> {
        let n = n.to_ascii_lowercase();
        if n.ends_with("_mesh") || n.ends_with("_parent") || n.ends_with("_frag") {
            return None;
        }
        if n.starts_with("gear_door_") || n.starts_with("gear_inner_door_") {
            return Some(true);
        }
        let r = n.strip_prefix("gear_")?;
        let r = r.trim_end_matches(|c: char| c.is_ascii_digit());
        matches!(r, "f" | "rl" | "rr" | "lf" | "rf" | "lr" | "lm" | "rm").then_some(false)
    };
    let kinds: Vec<Option<bool>> = model.joints.iter().map(|j| kind(&j.name)).collect();
    if !kinds.iter().any(|k| *k == Some(true)) || !kinds.iter().any(|k| *k == Some(false)) {
        return Vec::new();
    }
    // the leg or door each joint belongs to (itself or the nearest above)
    let owner_of = |i: usize| {
        let (mut k, mut depth) = (Some(i), 0);
        while let Some(j) = k {
            if kinds[j].is_some() {
                return Some(j);
            }
            depth += 1;
            k = model.joints[j].parent.filter(|p| *p != j && depth < 64);
        }
        None
    };
    let owner: Vec<Option<usize>> = (0..model.joints.len()).map(owner_of).collect();
    // model-space box and middle of each part's vertices
    let mut boxes: HashMap<usize, (Vec3, Vec3, Vec3, f32)> = HashMap::new();
    for me in model.meshes.iter().filter(|m| m.skinned) {
        for v in &me.verts {
            let Some(o) = (0..4).filter(|k| v.weights[*k] > 127).find_map(|k| owner.get(v.joints[k] as usize).copied().flatten()) else { continue };
            let p = Vec3::from(v.pos);
            let e = boxes.entry(o).or_insert((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), Vec3::ZERO, 0.0));
            *e = (e.0.min(p), e.1.max(p), e.2 + p, e.3 + 1.0);
        }
    }
    let pivot = |i: usize| Mat4::from_cols_array(&model.joints[i].ibm).inverse().w_axis.truncate();
    let part = |i: usize| boxes.get(&i).filter(|b| b.3 >= 8.0).map(|b| (pivot(i), b.2 / b.3, b.1 - b.0));
    let legs: Vec<(usize, Vec3, Vec3, Vec3)> = (0..kinds.len()).filter(|i| kinds[*i] == Some(false)).filter_map(|i| part(i).map(|(p, c, e)| (i, p, c, e))).collect();
    let doors: Vec<(usize, Vec3, Vec3, Vec3)> = (0..kinds.len()).filter(|i| kinds[*i] == Some(true)).filter_map(|i| part(i).map(|(p, c, e)| (i, p, c, e))).collect();
    // model axis -> the joint's own space
    let local = |i: usize, a: Vec3| Mat4::from_cols_array(&model.joints[i].ibm).transform_vector3(a).normalize_or_zero();
    let quarter = std::f32::consts::FRAC_PI_2;
    let mut out = Vec::new();
    for &(i, p, c, e) in &legs {
        let centre = p.x.abs() < 0.3;
        let mine: Vec<Vec3> = doors.iter().filter(|d| (d.2.z - p.z).abs() < 2.5 && if centre { d.2.x.abs() < 1.0 } else { d.2.x * p.x > 0.0 }).map(|d| d.2).collect();
        let to_bay = if mine.is_empty() { Vec3::ZERO } else { mine.iter().copied().sum::<Vec3>() / mine.len() as f32 - p };
        let h = Vec3::new(to_bay.x, 0.0, to_bay.z);
        let dir = if h.length() < 0.3 * e.y.max(0.1) {
            // forwards is -Z; inwards is towards the centre line
            if centre { Vec3::NEG_Z } else { Vec3::new(-p.x.signum(), 0.0, 0.0) }
        } else if h.x.abs() > h.z.abs() {
            Vec3::new(h.x.signum(), 0.0, 0.0)
        } else {
            Vec3::new(0.0, 0.0, h.z.signum())
        };
        // the leg hangs from its bone: a quarter turn about down x dir
        // brings it level, pointing along dir
        let down = (c - p).normalize_or(Vec3::NEG_Y);
        let axis = local(i, down.cross(dir));
        if axis != Vec3::ZERO {
            let b = boxes[&i];
            out.push(GearPart { joint: i, axis, angle: quarter, door: false, bbox: [b.0, b.1], follow: None, hide: false });
        }
    }
    for &(i, p, c, e) in &doors {
        // a door on a leg goes up with it
        let on_leg = {
            let (mut k, mut depth, mut found) = (model.joints[i].parent, 0, false);
            while let Some(j) = k {
                if kinds[j] == Some(false) {
                    found = true;
                    break;
                }
                depth += 1;
                k = model.joints[j].parent.filter(|q| *q != j && depth < 64);
            }
            found
        };
        let Some(leg) = legs.iter().min_by(|a, b| (a.1 - p).length().total_cmp(&(b.1 - p).length())) else { continue };
        if on_leg {
            continue;
        }
        // hinge along the longer horizontal side; the lower edge swings
        // towards the leg across that side
        let hinge = if e.z >= e.x { Vec3::Z } else { Vec3::X };
        let across = if hinge == Vec3::Z { Vec3::X } else { Vec3::Z };
        // where the door hangs from its hinge, seen along the hinge
        let hang = (c - p) - hinge * (c - p).dot(hinge);
        let hang = hang.normalize_or(Vec3::NEG_Y);
        // the bay is on the leg's side of the hinge: the door swings that
        // way until it lies level, by whatever angle that takes (a quarter
        // turn for a door hanging straight down, most of a half turn for
        // one modelled swung right out, as on lazer's main bays)
        let side = (leg.1 - p).dot(across);
        let want = across * if side >= 0.0 { 1.0 } else { -1.0 };
        let axis = local(i, hang.cross(want));
        let angle = hang.dot(want).clamp(-1.0, 1.0).acos();
        if axis != Vec3::ZERO && angle > 0.02 {
            out.push(GearPart { joint: i, axis, angle, door: true, bbox: NOWHERE, follow: None, hide: false });
        }
    }
    // wheel bones that hang on no leg bone but sit in a leg's mesh
    let pad = Vec3::splat(0.25);
    let mut followers = Vec::new();
    for (i, j) in model.joints.iter().enumerate() {
        if !is_wheel_bone(&j.name.to_ascii_lowercase()) || owner[i].is_some_and(|o| kinds[o] == Some(false)) {
            continue;
        }
        let p = pivot(i);
        if let Some(g) = out.iter().find(|g| !g.door && p.cmpge(g.bbox[0] - pad).all() && p.cmple(g.bbox[1] + pad).all()) {
            let to_model = Mat4::from_cols_array(&model.joints[g.joint].ibm).inverse();
            followers.push(GearPart { joint: i, axis: Vec3::ZERO, angle: g.angle, door: false, bbox: NOWHERE, follow: Some((to_model.w_axis.truncate(), to_model.transform_vector3(g.axis).normalize_or_zero())), hide: false });
        }
    }
    // braces and struts that hang from the body, not from a leg bone
    // (`IK_landgear_upr_strt_rr`, `landgear_strut_rr_1_mesh` ...): the top
    // one of each chain goes with the nearest leg, within 1.2 of the leg's
    // height, and takes the bones below it along
    // door actuator rods (`strut_01_female_lookat_lf`, `strut_male_mesh_f`):
    // two halves that aim at each other; they are not posed here, so they
    // are put away once the doors start to close
    let is_rod = |i: usize| {
        let n = model.joints[i].name.to_ascii_lowercase();
        n.contains("strut") && (n.contains("female") || n.contains("male"))
    };
    for i in (0..model.joints.len()).filter(|i| is_rod(*i)) {
        followers.push(GearPart { joint: i, axis: Vec3::ZERO, angle: 0.0, door: true, bbox: NOWHERE, follow: None, hide: true });
    }
    let is_brace = |i: usize| {
        let n = model.joints[i].name.to_ascii_lowercase();
        (n.contains("landgear") || n.contains("strut")) && !is_rod(i) && kinds[i].is_none() && !owner[i].is_some_and(|o| kinds[o] == Some(false))
    };
    // the top brace above each joint, and the middle of each brace's mesh
    let top_brace: Vec<Option<usize>> = (0..model.joints.len())
        .map(|i| {
            let (mut k, mut depth, mut top) = (Some(i), 0, None);
            while let Some(j) = k {
                if is_brace(j) {
                    top = Some(j);
                }
                depth += 1;
                k = model.joints[j].parent.filter(|q| *q != j && depth < 64);
            }
            top
        })
        .collect();
    let mut middles: HashMap<usize, (Vec3, f32)> = HashMap::new();
    for me in model.meshes.iter().filter(|m| m.skinned) {
        for v in &me.verts {
            if let Some(o) = (0..4).filter(|k| v.weights[*k] > 127).find_map(|k| top_brace.get(v.joints[k] as usize).copied().flatten()) {
                let e = middles.entry(o).or_insert((Vec3::ZERO, 0.0));
                *e = (e.0 + Vec3::from(v.pos), e.1 + 1.0);
            }
        }
    }
    for i in 0..model.joints.len() {
        if top_brace[i] != Some(i) {
            continue;
        }
        let p = pivot(i);
        let near = legs.iter().filter(|l| (l.1 - p).length() < 1.2 * l.3.y).min_by(|a, b| (a.1 - p).length().total_cmp(&(b.1 - p).length()));
        if let Some(g) = near.and_then(|l| out.iter().find(|g| g.joint == l.0 && !g.door)) {
            let to_model = Mat4::from_cols_array(&model.joints[g.joint].ibm).inverse();
            let (leg_pivot, leg_axis) = (to_model.w_axis.truncate(), to_model.transform_vector3(g.axis).normalize_or_zero());
            // going up with the leg must lift the brace; one anchored on
            // the far side of the leg's pivot would swing down and out
            // instead, and is put away with the doors
            let mid = middles.get(&i).filter(|m| m.1 > 0.0).map_or(p, |m| m.0 / m.1);
            let up = leg_pivot + Quat::from_axis_angle(leg_axis, g.angle) * (mid - leg_pivot);
            if up.y >= mid.y - 0.02 {
                followers.push(GearPart { joint: i, axis: Vec3::ZERO, angle: g.angle, door: false, bbox: NOWHERE, follow: Some((leg_pivot, leg_axis)), hide: false });
            } else {
                followers.push(GearPart { joint: i, axis: Vec3::ZERO, angle: 0.0, door: true, bbox: NOWHERE, follow: None, hide: true });
            }
        }
    }
    out.extend(followers);
    out
}

/// A box nothing lies in.
const NOWHERE: [Vec3; 2] = [Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)];

/// What an aircraft bone does in the viewer.
#[derive(Clone, Copy, PartialEq, Debug)]
enum AirKind {
    /// rotor or propeller hub: turns
    Spin,
    /// the blades shown when still or slow (`_slow` meshes)
    Still,
    /// the blurred blades shown at speed (`_fast` meshes, `_disc`)
    Blur,
    Flap,
    Aileron,
    Elevator,
    Rudder,
    Airbrake,
}

/// One moving part of an aircraft: its joint, the axis it turns about (in
/// the joint's own space) and the sign that turns it the named way (a flap
/// or elevator down, an air brake up, the left aileron down and the right
/// one up, the rudder's trailing edge to +X).
struct AirPart {
    joint: usize,
    kind: AirKind,
    axis: Vec3,
    sign: f32,
}

fn air_kind(name: &str) -> Option<AirKind> {
    let n = name.to_ascii_lowercase();
    let numbered = |pre: &str| n.strip_prefix(pre).is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()));
    let blade = n.starts_with("rotor_") || n.starts_with("prop_");
    Some(if n == "rotor_main" || n == "rotor_rear" || n == "rotor_main_2" || numbered("prop_") {
        AirKind::Spin
    } else if blade && (n.ends_with("_fast") || n.contains("_fast_") || n.ends_with("_disc")) {
        AirKind::Blur
    } else if blade && (n.ends_with("_slow") || n.contains("_slow_")) {
        AirKind::Still
    } else if matches!(n.as_str(), "flap_l" | "flap_r" | "flap_lm" | "flap_rm") {
        AirKind::Flap
    } else if n == "aileron_l" || n == "aileron_r" {
        AirKind::Aileron
    } else if n == "elevator_l" || n == "elevator_r" {
        AirKind::Elevator
    } else if n == "rudder" {
        AirKind::Rudder
    } else if n.starts_with("airbrake_") && !n.ends_with("_mesh") && !n.ends_with("_flex") {
        AirKind::Airbrake
    } else {
        return None;
    })
}

/// The rotors, propellers and control surfaces of an aircraft. A part's
/// axis is the axis of its joint along which its mesh (the vertices on the
/// joint and the joints below it) is thinnest for a rotor or propeller and
/// longest for a control surface; the sign comes from which way the middle
/// of the mesh moves.
fn find_air_parts(model: &glb::Model) -> Vec<AirPart> {
    let kinds: Vec<Option<AirKind>> = model.joints.iter().map(|j| air_kind(&j.name)).collect();
    if kinds.iter().all(|k| k.is_none()) {
        return Vec::new();
    }
    let moves = |k: AirKind| !matches!(k, AirKind::Still | AirKind::Blur);
    // the moving part each joint belongs to (itself or the nearest above)
    let owner: Vec<Option<usize>> = (0..model.joints.len())
        .map(|i| {
            let (mut k, mut depth) = (Some(i), 0);
            while let Some(j) = k {
                if kinds[j].is_some_and(moves) {
                    return Some(j);
                }
                depth += 1;
                k = model.joints[j].parent.filter(|p| *p != j && depth < 64);
            }
            None
        })
        .collect();
    // extent and middle of each part's vertices in its joint's space
    let mut boxes: HashMap<usize, (Vec3, Vec3, Vec3, f32)> = HashMap::new();
    for me in model.meshes.iter().filter(|m| m.skinned) {
        for v in &me.verts {
            let Some(o) = (0..4).filter(|k| v.weights[*k] > 127).find_map(|k| owner.get(v.joints[k] as usize).copied().flatten()) else { continue };
            let p = Mat4::from_cols_array(&model.joints[o].ibm).transform_point3(Vec3::from(v.pos));
            let e = boxes.entry(o).or_insert((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), Vec3::ZERO, 0.0));
            *e = (e.0.min(p), e.1.max(p), e.2 + p, e.3 + 1.0);
        }
    }
    let mut out = Vec::new();
    for (i, k) in kinds.iter().enumerate() {
        let Some(k) = *k else { continue };
        if !moves(k) {
            out.push(AirPart { joint: i, kind: k, axis: Vec3::Y, sign: 1.0 });
            continue;
        }
        let Some(&(lo, hi, sum, n)) = boxes.get(&i).filter(|b| b.3 >= 8.0) else { continue };
        let e = hi - lo;
        let pick = |want_min: bool| {
            let v = [e.x, e.y, e.z];
            let k = (0..3).min_by(|a, b| if want_min { v[*a].total_cmp(&v[*b]) } else { v[*b].total_cmp(&v[*a]) }).unwrap_or(0);
            [Vec3::X, Vec3::Y, Vec3::Z][k]
        };
        let axis = pick(k == AirKind::Spin);
        // a small turn about the axis moves the middle of the mesh by
        // axis x middle; in model space that tells down from up
        let to_model = Mat4::from_cols_array(&model.joints[i].ibm).inverse();
        let d = to_model.transform_vector3(axis.cross(sum / n));
        let left = model.joints[i].name.to_ascii_lowercase().ends_with("_l");
        let sign = match k {
            AirKind::Spin => 1.0,
            AirKind::Rudder => if d.x >= 0.0 { 1.0 } else { -1.0 },
            AirKind::Airbrake => if d.y >= 0.0 { 1.0 } else { -1.0 },
            // down; the right aileron goes the other way
            _ => (if d.y <= 0.0 { 1.0 } else { -1.0 }) * if k == AirKind::Aileron && !left { -1.0 } else { 1.0 },
        };
        out.push(AirPart { joint: i, kind: k, axis, sign });
    }
    out
}

fn find_window_movers(model: &glb::Model) -> Vec<(usize, Vec3, Vec3)> {
    let mut out = Vec::new();
    for (mi, mover) in model.joints.iter().enumerate() {
        let name = mover.name.to_ascii_lowercase();
        let Some(glass_name) = name.strip_suffix("_mover").filter(|n| n.starts_with("window_")) else { continue };
        let Some(gi) = model.joints.iter().position(|j| j.name.eq_ignore_ascii_case(glass_name)) else { continue };
        let (mut normal, mut pts) = (Vec3::ZERO, Vec::new());
        for m in &model.meshes {
            let on = |i: u32| m.verts.get(i as usize).is_some_and(|v| (0..4).any(|k| v.joints[k] as usize == gi && v.weights[k] > 127));
            // the plane from the glass triangles themselves (area-weighted
            // face normals; both faces of the glass count the same way)
            for t in m.indices.chunks_exact(3).filter(|t| t.iter().all(|&i| on(i))) {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(m.verts[i as usize].pos));
                let n = (b - a).cross(c - a);
                normal += if n.dot(normal) < 0.0 { -n } else { n };
                pts.extend([a, b, c]);
            }
        }
        if pts.len() < 8 || normal.length() < 1e-3 {
            continue;
        }
        let normal = normal.normalize();
        // straight down, kept in the plane of the glass
        let down = (Vec3::NEG_Y - normal * Vec3::NEG_Y.dot(normal)).normalize_or_zero();
        if down == Vec3::ZERO {
            continue;
        }
        // the lowest point of the glass (furthest along `down`)
        let Some(bottom) = pts.iter().copied().max_by(|a, b| a.dot(down).total_cmp(&b.dot(down))) else { continue };
        let ibm = Mat4::from_cols_array(&mover.ibm);
        out.push((mi, ibm.transform_vector3(down).normalize_or_zero(), ibm.transform_point3(bottom)));
    }
    out
}

/// Steering wheel turn per unit of road wheel angle, before the vehicle's
/// steerWheelMult (an estimate: about 1.2 turns each way at 35 degrees on a
/// car whose steerWheelMult is 0.7).
const STEERING_RATIO: f32 = 17.0;

/// A bone that steering turns (`wheel_turn_lf`, `wheel_turn_rf`).
fn is_steer_bone(n: &str) -> bool {
    n.to_ascii_lowercase().starts_with("wheel_turn_")
}

/// The steering wheel's joint and the axis it turns about, in joint space:
/// the direction in which the vertices skinned to it are thinnest (a
/// steering wheel is a flat ring around its column).
fn find_steering_wheel(model: &glb::Model) -> Option<(usize, Vec3)> {
    let ji = model.joints.iter().position(|j| j.name.eq_ignore_ascii_case("steeringwheel"))?;
    let ibm = Mat4::from_cols_array(&model.joints[ji].ibm);
    let (mut lo, mut hi, mut n) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0usize);
    for m in &model.meshes {
        for v in &m.verts {
            if (0..4).any(|k| v.joints[k] as usize == ji && v.weights[k] > 127) {
                let p = ibm.transform_point3(Vec3::from(v.pos));
                lo = lo.min(p);
                hi = hi.max(p);
                n += 1;
            }
        }
    }
    if n < 8 {
        return None;
    }
    let e = hi - lo;
    let axis = if e.x <= e.y && e.x <= e.z {
        Vec3::X
    } else if e.y <= e.z {
        Vec3::Y
    } else {
        Vec3::Z
    };
    Some((ji, axis))
}

/// One siren pattern on the loaded model: per lamp the joint, its steps of
/// (phase offset in texture-time seconds, track number) and its base light
/// colour (multiplied by the waveform atlas's sampled RGB).
struct Siren {
    label: String,
    speed: f32,
    texture: Option<u64>,
    lamps: Vec<(usize, Vec<(f32, u32)>, [f32; 3])>,
}

/// The light patterns of `lights` that reach a siren, strobe or beacon bone
/// of `model`: the ones `linked` by the configuration first, then the rest
/// of the vehicle's light pack. A lamp's lens bone (`<lamp>_glass`) flashes
/// with it.
fn find_sirens(model: &glb::Model, lights: &crate::vehicle_db::Lights, linked: &[String]) -> Vec<Siren> {
    let mut by_hash: HashMap<u32, Vec<(usize, f32)>> = HashMap::new();
    let mut special = std::collections::HashSet::new();
    for (i, j) in model.joints.iter().enumerate() {
        let n = j.name.to_ascii_lowercase();
        let (base, k) = n.strip_suffix("_glass").map_or((n.as_str(), 1.0), |b| (b, 0.7));
        let h = sixng_core::meta7a::joaat(base);
        if ["siren", "strobe", "beacon"].iter().any(|w| base.contains(w)) {
            special.insert(h);
        }
        by_hash.entry(h).or_default().push((i, k));
    }
    let colour = |bone: u32| -> [f32; 3] {
        if let Some((c, _)) = lights.lamp_lights.get(&bone) {
            let m = c[0].max(c[1]).max(c[2]).max(1e-3);
            return [c[0] / m * 1.5, c[1] / m * 1.5, c[2] / m * 1.5];
        }
        let a = lights.archetypes.get(&bone).map(|s| s.as_str()).unwrap_or("");
        if a.contains("red") {
            [1.6, 0.04, 0.02]
        } else if a.contains("amber") {
            [1.5, 0.6, 0.03]
        } else if a.contains("warm") {
            [1.5, 1.3, 1.0]
        } else {
            [1.5, 1.5, 1.5]
        }
    };
    let mut out: Vec<(bool, Siren)> = Vec::new();
    for p in &lights.patterns {
        let is_linked = linked.contains(&p.name);
        if !is_linked && !lights.pack.contains(&p.name) {
            continue;
        }
        if !p.lamps.iter().any(|(b, s)| special.contains(b) && s.iter().any(|x| x.1 != 0)) {
            continue;
        }
        let mut lamps = Vec::new();
        for (b, steps) in &p.lamps {
            let c = colour(*b);
            for (ji, k) in by_hash.get(b).into_iter().flatten() {
                lamps.push((*ji, steps.clone(), [c[0] * k, c[1] * k, c[2] * k]));
            }
        }
        let n = p.lamps.iter().filter(|(b, s)| by_hash.contains_key(b) && s.iter().any(|x| x.1 != 0)).count();
        let flashing = p.lamps.iter().any(|(_, s)| s.iter().any(|x| x.1 > 1));
        let speed = if p.speed != 1.0 { format!(", speed {}", p.speed) } else { String::new() };
        let label = format!("{} {} (slot {}, {n} lamps{speed}{})", if flashing { "flashing" } else { "steady" }, p.name, p.slot, if is_linked { "" } else { ", pack" });
        out.push((is_linked, Siren { label, speed: if p.speed > 0.0 { p.speed } else { 1.0 }, texture: p.texture, lamps }));
    }
    // linked first, flashing before steady
    out.sort_by_key(|(l, s)| (!*l, s.label.starts_with("steady")));
    out.into_iter().map(|x| x.1).collect()
}

/// The colour of a lamp bone's light set (largest channel 1); a lens bone
/// (`<lamp>_glass`) takes its lamp's.
fn lamp_colour(lights: &crate::vehicle_db::Lights, joint: &str) -> Option<[f32; 3]> {
    let n = joint.to_ascii_lowercase();
    let (c, _) = lights.lamp_lights.get(&sixng_core::meta7a::joaat(n.strip_suffix("_glass").unwrap_or(&n)))?;
    let m = c[0].max(c[1]).max(c[2]);
    (m > 1e-3).then(|| [c[0] / m, c[1] / m, c[2] / m])
}

/// Brightness 0..1 of a flash type at `phase` (in cycles; the lamp's offset
/// already taken off). Only the type numbers are in the files: 0 is taken
/// as off, 1 as steady, 6 (the indicators' type) as an even blink, and
/// every other number as a double flash at the start of the cycle.
fn flash(ty: u32, phase: f64) -> f32 {
    let p = phase.rem_euclid(1.0);
    let on = match ty {
        0 => false,
        1 => true,
        6 => p < 0.5,
        _ => p < 0.1 || (0.18..0.28).contains(&p),
    };
    if on { 1.0 } else { 0.0 }
}

/// Apply exact retail `LandingGearHandlingData` (`5ed163ea`) open angles
/// `[front, rear, rear2, rear_mid]` (radians) to detected aircraft gear doors.
fn apply_gear_door_angles(gear: &mut [GearPart], model: &glb::Model, doors: [f32; 4]) {
    let [front, rear, rear2, rear_mid] = doors;
    for g in gear.iter_mut().filter(|g| g.door && !g.hide) {
        let Some(j) = model.joints.get(g.joint) else { continue };
        let n = j.name.to_ascii_lowercase();
        let a = if n.contains("_f") && !n.contains("_rf") && !n.contains("_lf") {
            front
        } else if n.contains("_rm") || n.contains("_lm") || n.contains("mid") {
            if rear_mid > 0.02 { rear_mid } else { rear }
        } else if n.contains("inner") || n.ends_with('2') {
            if rear2 > 0.02 { rear2 } else { rear }
        } else {
            rear
        };
        if a > 0.02 && a < std::f32::consts::PI {
            g.angle = a;
        }
    }
}

/// Active rear aero wing / deployable spoiler bones on ground vehicles.
fn find_spoiler_bones(model: &glb::Model) -> Vec<(usize, Vec3, Vec3)> {
    let mut out = Vec::new();
    for (i, j) in model.joints.iter().enumerate() {
        let n = j.name.to_ascii_lowercase();
        if matches!(n.as_str(), "wing" | "spoiler" | "spoiler_1") {
            let ibm = Mat4::from_cols_array(&j.ibm);
            let up = ibm.transform_vector3(Vec3::Y).normalize_or(Vec3::Y);
            let pitch = ibm.transform_vector3(Vec3::X).normalize_or(Vec3::X);
            out.push((i, up, pitch));
        }
    }
    out
}

/// Windshield wiper arm bones (`wiper_arm_lf_mover` / `wiper_arm_rf_mover`, falling
/// back to `wiper_arm_lf` / `wiper_arm_rf` when no `_mover` exists).
fn find_wiper_bones(model: &glb::Model) -> Vec<(usize, Vec3, f32)> {
    let has_movers = model.joints.iter().any(|j| {
        let n = j.name.to_ascii_lowercase();
        n == "wiper_arm_lf_mover" || n == "wiper_arm_rf_mover"
    });
    let mut out = Vec::new();
    for (i, j) in model.joints.iter().enumerate() {
        let n = j.name.to_ascii_lowercase();
        let want = if has_movers {
            n == "wiper_arm_lf_mover" || n == "wiper_arm_rf_mover"
        } else {
            n == "wiper_arm_lf" || n == "wiper_arm_rf"
        };
        if want {
            // Windshield normal leans roughly upward-forward (+Y, -Z) in model space.
            let axis = Mat4::from_cols_array(&j.ibm)
                .transform_vector3(Vec3::new(0.0, 0.75, -0.66).normalize())
                .normalize_or(Vec3::Y);
            out.push((i, axis, 1.0));
        }
    }
    out
}

/// Which vehicle lamps are on.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Lamps {
    pub head: bool,
    pub high: bool,
    pub day: bool,
    pub fog: bool,
    pub tail: bool,
    pub brake: bool,
    pub reverse: bool,
    pub left: bool,
    pub right: bool,
    pub hazard: bool,
    pub interior: bool,
    pub nav: bool,
}

impl Lamps {
    /// The switch a lamp bone belongs to:
    /// 0 head, 1 high beam, 2 daytime, 3 tail, 4 brake (`brakelight*`/`breaklight*`),
    /// 5 reversing (`reversinglight*`/`reverselight*`), 6 left indicator,
    /// 7 right indicator, 8 interior / dashboard (`interiorlight*`/`dashglow*`/
    /// `dials`/`doorlight*`/`bootlight*`/`baylight*`/`footlight*`/`shiftlight*`),
    /// 9 fog / aux / search / landing, 10 license-plate light (`platelight*`),
    /// 11 navigation / taxi / neon (`navlight*`/`taxi*`/`neon*`).
    /// Housing/mount bones (`*case`, `*casing`, `*base`, `*_mnt`, `*_attach`,
    /// `*_parent`) are excluded so only actual bulbs, reflectors, and lenses light.
    pub fn kind(&self, bone: &str) -> Option<u8> {
        let n = bone.to_ascii_lowercase();
        if n.ends_with("case")
            || n.ends_with("casing")
            || n.ends_with("base")
            || n.ends_with("_mnt")
            || n.ends_with("_attach")
            || n.ends_with("_parent")
            || n.contains("case_")
            || n.contains("casing_")
            || n.contains("base_")
        {
            return None;
        }
        let n = n.strip_suffix("_glass").unwrap_or(&n);
        Some(if n.starts_with("headlight_hi") {
            1
        } else if n.starts_with("headlight_") {
            0
        } else if n.starts_with("drlight") {
            2
        } else if n.starts_with("foglight")
            || n.starts_with("auxlight")
            || n.starts_with("rooflight")
            || n.starts_with("searchlight")
            || n.starts_with("landinglight")
        {
            9
        } else if n.starts_with("platelight") {
            10
        } else if n.starts_with("taillight") {
            3
        } else if n.starts_with("brakelight") || n.starts_with("breaklight") {
            4
        } else if n.starts_with("reversinglight") || n.starts_with("reverselight") {
            5
        } else if n.starts_with("indicator_l")
            || n.starts_with("indicatorglass_l")
            || n.starts_with("mirrorindicator_l")
        {
            6
        } else if n.starts_with("indicator_r")
            || n.starts_with("indicatorglass_r")
            || n.starts_with("mirrorindicator_r")
        {
            7
        } else if n.starts_with("interiorlight")
            || n.starts_with("linteriorlight")
            || n.starts_with("intfixlights")
            || n.starts_with("dashglow")
            || n == "dials"
            || n == "dial"
            || n.starts_with("dialmov")
            || n.starts_with("shiftlight")
            || n.starts_with("footlight")
            || n.starts_with("doorlight")
            || n.starts_with("bootlight")
            || n.starts_with("baylight")
        {
            8
        } else if n.starts_with("navlight") || n.starts_with("taxi") || n.starts_with("neon") {
            11
        } else {
            return None;
        })
    }

    /// Light of a lamp bone at time `t` (seconds): linear colour x
    /// intensity, None when it is off. Indicators blink at 1.5 Hz. The
    /// colours here are fixed per kind (white, red, amber, port/starboard);
    /// the caller swaps in the lamp's own colour where the vehicle data has one.
    pub fn light(&self, bone: &str, t: f64) -> Option<[f32; 3]> {
        let blink = (t * 1.5).fract() < 0.5;
        let low = bone.to_ascii_lowercase();
        let (on, c) = match self.kind(&low)? {
            0 => (self.head, [1.0, 0.95, 0.85]),
            1 => (self.high, [1.0, 0.97, 0.92]),
            2 => (self.day, [0.95, 0.97, 1.0]),
            3 => (self.tail, [0.55, 0.02, 0.01]),
            4 => (self.brake, [1.2, 0.04, 0.02]),
            5 => (self.reverse, [1.0, 1.0, 1.0]),
            6 => ((self.left || self.hazard) && blink, [1.0, 0.42, 0.02]),
            7 => ((self.right || self.hazard) && blink, [1.0, 0.42, 0.02]),
            8 => {
                let col = if low.starts_with("shiftlight") {
                    [1.0, 0.22, 0.03]
                } else if low.starts_with("dashglow") || low.starts_with("dial") {
                    [0.85, 0.95, 1.0]
                } else {
                    [1.0, 0.9, 0.75]
                };
                (self.interior, col)
            }
            9 => (self.fog, [1.0, 0.94, 0.78]),
            10 => (self.tail || self.head, [0.95, 0.92, 0.85]),
            _ => {
                let col = if low.starts_with("taxi") {
                    [1.0, 0.72, 0.12]
                } else if low.starts_with("neon") {
                    [0.15, 0.85, 1.2]
                } else if low.contains("_l") {
                    [1.1, 0.04, 0.02] // port red
                } else if low.contains("_r") {
                    [0.04, 1.1, 0.08] // starboard green
                } else {
                    [1.0, 0.98, 0.92] // tail / strobe white
                };
                (self.nav, col)
            }
        };
        // the lens passes a little less than the reflector shows
        let k = if low.ends_with("_glass") || low.contains("glass_") { 0.7 } else { 1.0 };
        on.then(|| [c[0] * k, c[1] * k, c[2] * k])
    }

    /// From a list such as `head,fog,tail,left,interior,nav` (the `--lights` flag).
    pub fn parse(s: &str) -> Self {
        let has = |k: &str| s.split(',').any(|x| x.trim().eq_ignore_ascii_case(k));
        Lamps {
            head: has("head"),
            high: has("high"),
            day: has("day"),
            fog: has("fog") || has("aux"),
            tail: has("tail"),
            brake: has("brake"),
            reverse: has("reverse"),
            left: has("left"),
            right: has("right"),
            hazard: has("hazard"),
            interior: has("interior") || has("dash"),
            nav: has("nav") || has("taxi") || has("neon"),
        }
    }

    /// Format active lamps as a comma-separated CLI `--lamps` argument, or `None` if all off.
    pub fn to_cli_arg(&self) -> Option<String> {
        let mut out = Vec::new();
        if self.head { out.push("head"); }
        if self.high { out.push("high"); }
        if self.day { out.push("day"); }
        if self.fog { out.push("fog"); }
        if self.tail { out.push("tail"); }
        if self.brake { out.push("brake"); }
        if self.reverse { out.push("reverse"); }
        if self.hazard {
            out.push("hazard");
        } else {
            if self.left { out.push("left"); }
            if self.right { out.push("right"); }
        }
        if self.interior { out.push("interior"); }
        if self.nav { out.push("nav"); }
        (!out.is_empty()).then(|| out.join(","))
    }
}

/// What the viewer draws of a coat record (model.json
/// `part_colours.coat.records`): clear coat intensity and roughness, flake
/// orientation and size, and the base coat roughness when the record
/// overrides it. Film, sheen and anisotropy go by `coat_row`.
fn paint_coat(r: &serde_json::Value) -> ([f32; 4], Option<f32>) {
    let f = |k: &str| r[k].as_f64().unwrap_or(0.0) as f32;
    let on = |k: &str| r[k].as_bool().unwrap_or(false);
    let clear = if on("use_clear_coat") { f("clear_coat_intensity").clamp(0.0, 1.0) } else { 0.0 };
    let flakes = on("use_flakes") && f("flake_coverage") > 0.0;
    (
        [clear, f("clear_coat_roughness").clamp(0.0, 1.0), if flakes { f("flake_orientation").max(0.001) } else { 0.0 }, f("flake_size").max(0.0)],
        on("override_base_coat_roughness").then(|| f("base_coat_roughness").clamp(0.04, 1.0)),
    )
}

/// Outer radius and width of the tyre among the wheel models (the one with
/// the largest radius), at unit scale.
fn tyre_size(boxes: &[[[f32; 3]; 2]]) -> Option<(f32, f32)> {
    let radius = |b: &[[f32; 3]; 2]| b[0][1].abs().max(b[1][1].abs()).max(b[0][2].abs()).max(b[1][2].abs());
    let t = boxes.iter().max_by(|a, b| radius(a).total_cmp(&radius(b)))?;
    Some((radius(t), t[1][0] - t[0][0]))
}

/// Factor that fits a wheel to its arch: the arch radius is the nearest body
/// vertex (on a bodyshell, wing, arch liner, bumper, mudguard or chassis
/// bone) above the axle within 12 cm of the wheel's plane, and the tyre is
/// made to reach 93 % of it, smaller or larger than wheelScale gives (0.6 to
/// 1.5 times). 1.0 where no arch is found. An estimate: over 213 vehicles
/// 2 x wheelScale puts the tyre at a median 0.96 of the arch radius (0.83 to
/// 1.42), too big on ordinary cars and too small on sports cars, so no single
/// factor on wheelScale fits them all.
fn arch_fit(model: &glb::Model, p: Vec3, scale: f32, boxes: &[[[f32; 3]; 2]]) -> f32 {
    let Some((r, _)) = tyre_size(boxes) else { return 1.0 };
    let r = r * scale;
    if r <= 0.0 {
        return 1.0;
    }
    let body: Vec<bool> = model
        .joints
        .iter()
        .map(|j| {
            let n = j.name.to_lowercase();
            !n.contains("dummy") && ["bodyshell", "wing_", "archliner", "bumper_", "mudguard", "chassis"].iter().any(|k| n.contains(k))
        })
        .collect();
    let mut arch = f32::MAX;
    for m in &model.meshes {
        if !m.skinned {
            continue;
        }
        for v in &m.verts {
            if !body.get(v.joints[0] as usize).copied().unwrap_or(false) {
                continue;
            }
            if (v.pos[0] - p.x).abs() > 0.12 || v.pos[1] < p.y + 0.02 {
                continue;
            }
            let d = ((v.pos[1] - p.y).powi(2) + (v.pos[2] - p.z).powi(2)).sqrt();
            if d > 0.15 {
                arch = arch.min(d);
            }
        }
    }
    if arch == f32::MAX {
        return 1.0;
    }
    let f = 0.93 * arch / r;
    // nothing that far from the tyre is its arch (open wheels, high bodies)
    if f > 1.5 {
        return 1.0;
    }
    f.max(0.6)
}

/// Width factor of a shared wheel on a two-wheeler (mount on the centre
/// line): the widest the tyre can be and still pass between the body parts
/// beside it (fork legs, swingarm, stays), measured in the band between half
/// and 92 % of the tyre radius around the axle. 1.0 for other vehicles and
/// where nothing is beside the wheel. `p` and the model are in glTF space;
/// the wheel's axle is X.
fn fork_fit(model: &glb::Model, p: Vec3, scale: f32, boxes: &[[[f32; 3]; 2]]) -> f32 {
    if p.x.abs() > 0.05 || boxes.is_empty() {
        return 1.0;
    }
    let Some((r, w)) = tyre_size(boxes) else { return 1.0 };
    let (r, w) = (r * scale, w * scale);
    if r <= 0.0 || w <= 0.0 {
        return 1.0;
    }
    let mut half = f32::MAX;
    for m in &model.meshes {
        for v in &m.verts {
            let d = ((v.pos[1] - p.y).powi(2) + (v.pos[2] - p.z).powi(2)).sqrt();
            if d > 0.5 * r && d < 0.92 * r {
                half = half.min((v.pos[0] - p.x).abs());
            }
        }
    }
    if half == f32::MAX {
        return 1.0;
    }
    (0.9 * 2.0 * half / w).clamp(0.08, 1.0)
}

/// A wheel's own bone (`wheel_lf`, `wheel_rr`, `wheel_lm1`), not one of its
/// helpers: `wheel_turn_lf` steers a motorcycle's fork and
/// `wheel_parent_lr` / `wheel_lr_drive` carry the swingarm and the drive,
/// so spinning those threw the fork and the rear end around.
fn is_wheel_bone(n: &str) -> bool {
    let Some(r) = n.strip_prefix("wheel_") else { return false };
    let r = r.strip_suffix("_inr").unwrap_or(r);
    let b = r.as_bytes();
    b.len() >= 2 && matches!(b[0], b'l' | b'r') && matches!(b[1], b'f' | b'm' | b'r') && b[2..].iter().all(|c| c.is_ascii_digit())
}

/// The mod parts of a vehicle for the Parts panel, and per option (keyed by
/// its `off`) the models it stands for: (entry offset, joaat of the attach
/// bone, joaat of the stock bones it replaces).
///
/// A part record is named after its model (`comet7_bonnet_01`) or, for a
/// left / right pair, after the models' names without the side word
/// (`comet7_exhaust_histr_19` for `…_lr_19` and `…_rr_19`). Models are taken
/// at the vehicle's own LOD suffix. Options in the same slot replace each
/// other.
#[allow(clippy::type_complexity)]
/// The mod parts of a vehicle that have models here: the options, per
/// option the models it places (model, bone, stock bones it hides), per
/// option the name hashes of its parts (what a configuration's part list
/// holds; two parts can fit the same model), the asset id -> entry offset map
/// for switch elements, and permanent unswitched non-base chassis sub-parts.
#[allow(clippy::type_complexity)]
fn vehicle_part_options(ix: &ArchiveIndex, vehicle: &str, v: &crate::vehicle_db::Vehicle) -> (Vec<crate::assemble::PartOpt>, HashMap<u64, Vec<(u64, u32, Vec<u32>)>>, HashMap<u64, Vec<u32>>, HashMap<u64, u64>, Vec<(u64, u32, Vec<u32>)>) {
    let mut part_names: HashMap<u64, Vec<u32>> = HashMap::new();
    let joaat = sixng_core::meta7a::joaat;
    let vl = vehicle.to_ascii_lowercase();
    let suffix = ["_hi", "_mid"].into_iter().find(|s| vl.ends_with(s)).unwrap_or("");
    // model stem -> the largest copy at this LOD level
    let mut stems: HashMap<String, &sixng_core::scan::Entry> = HashMap::new();
    for e in &ix.entries {
        let Some(n) = e.name.as_deref() else { continue };
        let n = n.to_ascii_lowercase();
        let stem = match suffix {
            "" if n.ends_with("_hi") || n.ends_with("_mid") => continue,
            "" => n,
            s => match n.strip_suffix(s) {
                Some(b) => b.to_string(),
                None => continue,
            },
        };
        match stems.get(&stem) {
            Some(x) if x.usize >= e.usize => {}
            _ => {
                stems.insert(stem, e);
            }
        }
    }
    // name hash -> models: a model's own name, and kit names without the side word
    let mut by_hash: HashMap<u32, Vec<(&String, &sixng_core::scan::Entry)>> = HashMap::new();
    for (stem, e) in &stems {
        by_hash.entry(joaat(stem)).or_default().push((stem, e));
        for side in ["_l_", "_r_", "_lr_", "_rr_", "_lf_", "_rf_"] {
            if stem.contains(side) {
                by_hash.entry(joaat(&stem.replacen(side, "_", 1))).or_default().push((stem, e));
            }
        }
    }
    let is_body = |stem: &str| ["_pickup", "_flatbed", "_cargobed"].iter().any(|b| stem.ends_with(b));
    // `joaat("truckbed")`: the slot of the parts that fit a body behind the
    // cab (pickup bed, flatbed, tow bed ...); grouped as `"body"` in the UI.
    const BODY_SLOT: u32 = 0x1c9d_d6fe;
    // asset id -> model
    let by_asset: HashMap<u64, (&String, &sixng_core::scan::Entry)> = stems.iter().map(|(stem, e)| (sixng_core::meta7a::asset_id(stem), (stem, *e))).collect();
    // Elements controlled by a switch, grouped by owning part (`None` = chassis
    // switches, `Some(part)` = switches owned by that mod part).
    let mut sw_by_part: HashMap<Option<u32>, std::collections::HashSet<(u64, u32)>> = HashMap::new();
    for s in &v.switches {
        let set = sw_by_part.entry(s.part).or_default();
        for e in s.default.iter().chain(s.options.iter().filter_map(|o| o.2.as_ref())) {
            set.insert((e.asset, e.bone));
            set.insert((e.asset as u32 as u64, e.bone));
        }
    }
    let key = crate::vehicle_db::model_key(vehicle);
    let mut opts = Vec::new();
    let mut kits = HashMap::new();
    let mut chassis_fixed = Vec::new();
    // the parts of the first configuration are on to begin with
    let first_config: std::collections::HashSet<u32> = v.configs.first().map(|c| c.parts.iter().copied().collect()).unwrap_or_default();
    for m in &v.mods {
        if m.elements.is_empty() {
            continue;
        }
        if m.slot == joaat("chassis") {
            // Switch-controlled stock alternatives (bonnets, aerials, roof
            // lights) are handled by `v.switches`; permanent unswitched
            // non-base chassis sub-parts (e.g. `fortune_ext_ceiling`,
            // `coastguard_roof_frame`) mount unconditionally on the active
            // chassis part.
            if !v.configs.is_empty() && !first_config.contains(&m.name) {
                continue;
            }
            let sw = sw_by_part.get(&None);
            for (k, h) in m.models.iter().enumerate() {
                let bone = m.elements[k].0;
                if bone == 0 {
                    continue;
                }
                let asset = m.assets.get(k).copied().unwrap_or(0);
                if sw.is_some_and(|set| set.contains(&(asset, bone)) || set.contains(&(*h as u64, bone))) {
                    continue;
                }
                let found = (asset != 0)
                    .then(|| by_asset.get(&asset))
                    .flatten()
                    .or_else(|| by_hash.get(h).and_then(|x| x.iter().find(|x| joaat(x.0) == *h)));
                if let Some(x) = found {
                    if *x.0 != key {
                        chassis_fixed.push((x.1.off, bone, m.elements[k].1.clone()));
                    }
                }
            }
            continue;
        }
        // the models its elements name: by asset id in a vehicle's own
        // pack (a pickup's bed and rear bumper, kits), by name hash in the
        // library (truck beds, shared light bars ...).
        let named: Vec<(&(&String, &sixng_core::scan::Entry), usize)> = m
            .models
            .iter()
            .enumerate()
            .filter_map(|(k, h)| {
                let by_asset = m.assets.get(k).filter(|a| **a != 0).and_then(|a| by_asset.get(a));
                by_asset.or_else(|| by_hash.get(h).and_then(|x| x.iter().find(|x| joaat(x.0) == *h))).map(|x| (x, k))
            })
            .collect();
        let own_sw = sw_by_part.get(&Some(m.name));
        let mut ms: Vec<&(&String, &sixng_core::scan::Entry)>;
        let list: Vec<(u64, u32, Vec<u32>)> = if !named.is_empty() {
            ms = named.iter().map(|x| x.0).collect();
            named
                .iter()
                .filter(|(_, k)| {
                    let bone = m.elements[*k].0;
                    let asset = m.assets.get(*k).copied().unwrap_or(0);
                    let h = m.models.get(*k).copied().unwrap_or(0) as u64;
                    !own_sw.is_some_and(|set| set.contains(&(asset, bone)) || set.contains(&(h, bone)))
                })
                .map(|(x, k)| (x.1.off, m.elements[*k].0, m.elements[*k].1.clone()))
                .collect()
        } else {
            // else the model called like the part itself
            let Some(models) = by_hash.get(&m.name) else { continue };
            // a name that is both a model and a kit: the model itself
            ms = models.iter().filter(|x| joaat(x.0) == m.name).collect();
            if ms.is_empty() {
                ms = models.iter().collect();
            }
            ms.sort_by(|a, b| a.0.cmp(b.0));
            ms.dedup_by(|a, b| a.0 == b.0);
            if ms.is_empty() {
                continue;
            }
            // elements and models pair up in order (left before right in both)
            ms.iter().enumerate().map(|(k, x)| {
                let el = m.elements.get(k).or(m.elements.last()).unwrap();
                (x.1.off, el.0, el.1.clone())
            }).collect()
        };
        let first = ms[0].1;
        // a second part that fits the same model: the option answers to
        // both names
        if kits.contains_key(&first.off) {
            part_names.entry(first.off).or_default().push(m.name);
            if first_config.contains(&m.name) {
                if let Some(o) = opts.iter_mut().find(|o: &&mut crate::assemble::PartOpt| o.off == first.off) {
                    o.default = true;
                }
            }
            continue;
        }
        // wheels and brakes are fitted at the wheel mounts by the viewer
        if ["rim_", "tyre_", "brakedisc_", "caliper_", "drumbrake_"].iter().any(|w| ms[0].0.starts_with(w)) {
            continue;
        }
        let part = ms[0].0.strip_prefix(&format!("{}_", crate::vehicle_db::model_key(vehicle))).unwrap_or(ms[0].0).to_string();
        let label = if ms.len() > 1 { format!("{} (+{})", part.replace('_', " "), ms.len() - 1) } else { part.replace('_', " ") };
        opts.push(crate::assemble::PartOpt {
            off: first.off,
            id: first.id.clone(),
            name: ms[0].0.to_string(),
            // the part that fits a pickup's bed (and its rear bumper)
            group: if m.slot == BODY_SLOT || ms.iter().any(|x| is_body(x.0)) { "body".to_string() } else { sixng_core::vehicles::mod_slot_name(m.slot).map(|s| s.to_string()).unwrap_or_else(|| format!("slot {:08x}", m.slot)) },
            label,
            default: first_config.contains(&m.name),
        });
        part_names.entry(first.off).or_default().push(m.name);
        kits.insert(first.off, list);
    }
    // A pickup's bed is a model named `<vehicle>_pickup` (also `_flatbed`
    // ...), fitted by a part of the vehicle's pack whose elements name it
    // by asset id. Where no part names it (vehicle data from before the
    // asset ids, or a bed no part lists) it is offered as a part of its
    // own, placed at the `mod_bed_attach` bone (where those parts put
    // their models; the vehicle's origin without it), and is on to begin
    // with when the vehicle has configurations.
    let placed: std::collections::HashSet<u64> = kits.values().flatten().map(|x: &(u64, u32, Vec<u32>)| x.0).collect();
    // no configuration names a body part: the first one is on to begin with
    if !v.configs.is_empty() && !opts.iter().any(|o| o.group == "body" && o.default) {
        if let Some(o) = opts.iter_mut().filter(|o| o.group == "body").min_by(|a, b| a.label.cmp(&b.label)) {
            o.default = true;
        }
    }
    for (i, body) in ["pickup", "flatbed", "cargobed"].into_iter().enumerate() {
        let stem = format!("{key}_{body}");
        let Some(e) = stems.get(&stem) else { continue };
        if placed.contains(&e.off) || kits.contains_key(&e.off) || e.rtype.as_deref() != Some("ft") {
            continue;
        }
        opts.push(crate::assemble::PartOpt { off: e.off, id: e.id.clone(), name: stem.clone(), group: "body (link not known)".into(), label: body.to_string(), default: i == 0 && !v.configs.is_empty() && !opts.iter().any(|o| o.group == "body") });
        kits.insert(e.off, vec![(e.off, joaat("mod_bed_attach"), Vec::new())]);
    }
    // Parts without a model that set a key some switch answers to (a
    // front number plate, a roof aerial ...): offered as choices too, so a
    // configuration's and the user's choice of them reaches the switches.
    // They place nothing themselves.
    let answered: std::collections::HashSet<u32> = v.switches.iter().flat_map(|s| s.options.iter().flat_map(|o| [o.0, o.1])).filter(|k| *k != 0).collect();
    let with_model: std::collections::HashSet<u32> = part_names.values().flatten().copied().collect();
    // So are parts whose every model is a switch's to show (a truck's side
    // guards: one of several lengths and heights).
    let mut keyed: Vec<&u32> = v.part_keys.iter().filter(|(p, k)| !with_model.contains(p) && k.iter().any(|k| answered.contains(k))).map(|(p, _)| p).collect();
    let owners: Vec<u32> = v.switches.iter().filter_map(|s| s.part).filter(|p| !with_model.contains(p)).collect();
    keyed.extend(owners.iter());
    keyed.sort();
    keyed.dedup();
    if let Some(any) = ix.entries.first() {
        for p in keyed {
            // not an archive offset: the top bit marks a part without a model
            let off = (1u64 << 63) | *p as u64;
            opts.push(crate::assemble::PartOpt { off, id: any.id.clone(), name: format!("{p:08x}"), group: format!("no model {p:08x}"), label: "fitted (changes stock pieces)".into(), default: first_config.contains(p) });
            part_names.entry(off).or_default().push(*p);
            kits.insert(off, Vec::new());
        }
    }
    opts.sort_by(|a, b| a.group.cmp(&b.group).then(a.label.cmp(&b.label)));
    // asset id -> model, for the chassis part's stock alternatives
    let mut assets: HashMap<u64, u64> = by_asset.iter().map(|(a, x)| (*a, x.1.off)).collect();
    // a library part's element names its model by name hash (the low half
    // of the value), not by asset id
    for e in v.switches.iter().flat_map(|s| s.options.iter().filter_map(|o| o.2.as_ref()).chain(s.default.as_ref())) {
        if !assets.contains_key(&e.asset) {
            let h = e.asset as u32;
            if let Some(x) = by_hash.get(&h).and_then(|x| x.iter().find(|x| joaat(x.0) == h)) {
                assets.insert(e.asset, x.1.off);
            }
        }
    }
    (opts, kits, part_names, assets, chassis_fixed)
}

/// Move a model's geometry by a rigid transform (weapon parts onto their
/// attach points).
fn transform_model(m: &mut glb::Model, t: Mat4) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for me in &mut m.meshes {
        let mut c = Vec3::ZERO;
        for v in &mut me.verts {
            let p = t.transform_point3(Vec3::from(v.pos));
            v.pos = p.to_array();
            v.nrm = t.transform_vector3(Vec3::from(v.nrm)).to_array();
            let tan = t.transform_vector3(Vec3::new(v.tan[0], v.tan[1], v.tan[2]));
            v.tan = [tan.x, tan.y, tan.z, v.tan[3]];
            c += p;
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        me.centre = (c / me.verts.len().max(1) as f32).to_array();
    }
    if lo[0] <= hi[0] {
        m.bbox = [lo, hi];
    }
}

/// Export one entry into the viewer cache and load the GLB of a LOD level.
fn export_load(
    a: &sixng_core::game::ArchiveInfo,
    e: &sixng_core::scan::Entry,
    cache: &Path,
    lod: usize,
) -> anyhow::Result<(glb::Model, Vec<PathBuf>, serde_json::Value)> {
    export_load_skin(a, e, cache, lod, &[], (&[], 0))
}

/// `export_load` with the face textures an outfit names for a head
/// (`ExportOptions::part_skins`).
fn export_load_skin(
    a: &sixng_core::game::ArchiveInfo,
    e: &sixng_core::scan::Entry,
    cache: &Path,
    lod: usize,
    skins: &[(u64, u64)],
    decorations: (&[u32], u32),
) -> anyhow::Result<(glb::Model, Vec<PathBuf>, serde_json::Value)> {
    export_load_shaped(a, e, cache, lod, skins, decorations, NEUTRAL_BODY, &[], &[], None, None, (None, None))
        .map(|(m, _, lods, info)| (m, lods, info))
}

/// Deterministic FNV-1a 64-bit cache key for per-variation export overrides
/// (`skins`, `decorations` + `skin_tone`, `tex_remap`, `ped_tint`).
/// Returns `None` when all inputs are empty/neutral so default unstyled models
/// keep using the base cache directory unchanged.
pub(crate) fn variant_cache_key(
    skins: &[(u64, u64)],
    (decorations, skin_tone): (&[u32], u32),
    tex_remap: &[(u64, u64)],
    ped_tint: Option<(u32, [u8; 3])>,
) -> Option<u64> {
    if skins.is_empty() && decorations.is_empty() && tex_remap.is_empty() && ped_tint.is_none() {
        return None;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(&mut h, &(skins.len() as u32).to_le_bytes());
    for &(a, n) in skins {
        mix(&mut h, &a.to_le_bytes());
        mix(&mut h, &n.to_le_bytes());
    }
    mix(&mut h, &(decorations.len() as u32).to_le_bytes());
    for &d in decorations {
        mix(&mut h, &d.to_le_bytes());
    }
    mix(&mut h, &skin_tone.to_le_bytes());
    mix(&mut h, &(tex_remap.len() as u32).to_le_bytes());
    for &(old, new) in tex_remap {
        mix(&mut h, &old.to_le_bytes());
        mix(&mut h, &new.to_le_bytes());
    }
    if let Some((pal, rows)) = ped_tint {
        mix(&mut h, &[1]);
        mix(&mut h, &pal.to_le_bytes());
        mix(&mut h, &rows);
    } else {
        mix(&mut h, &[0]);
    }
    Some(h)
}

/// `export_load_skin` with a body shape (`BodyShape`) and optional direct rig
/// float inputs (e.g. per-head `Mouth_Shapes_*` / `Teeth_Shapes_Male` presets),
/// per-part texture remaps (`tex_remap`), and optional non-preset 3-row tint.
/// Shaped exports go to their own folder, and styled variations go to a
/// variant-hashed folder (`variant_<hash>`) so switching variations never
/// collides with or overwrites the cached neutral model or another variation.
#[allow(clippy::too_many_arguments)]
fn export_load_shaped(
    a: &sixng_core::game::ArchiveInfo,
    e: &sixng_core::scan::Entry,
    cache: &Path,
    lod: usize,
    skins: &[(u64, u64)],
    (decorations, skin_tone): (&[u32], u32),
    shape: BodyShape,
    extra_rig: &[(String, f32)],
    tex_remap: &[(u64, u64)],
    ped_tint: Option<(u32, [u8; 3])>,
    part_preset: Option<u32>,
    layer_rig_sources: (Option<&str>, Option<&str>),
) -> anyhow::Result<(glb::Model, Vec<glb::ExtraSkin>, Vec<PathBuf>, serde_json::Value)> {
    // a content-pack part of an outfit is read from its own archive
    let a = &*sixng_core::packparts::archive_of(a, e);
    let shaped = shape != NEUTRAL_BODY || !extra_rig.is_empty();
    let is_animal = e.name.as_deref().is_some_and(|n| sixng_core::partskin::animal_root(n).is_some());
    let animal_coat = if is_animal { ANIMAL_COAT.load(std::sync::atomic::Ordering::Relaxed) } else { 0 };
    let shape_hash = body_shape_hash(&shape);
    let var_key = variant_cache_key(skins, (decorations, skin_tone), tex_remap, ped_tint);
    let shaped_dir = match var_key {
        Some(vk) => cache.join(format!("shaped_{shape_hash:016x}_v{vk:016x}")),
        None => cache.join(format!("shaped_{shape_hash:016x}")),
    };
    let coat_dir = cache.join(format!("coat_{animal_coat}"));
    let variant_dir = (!shaped && animal_coat == 0)
        .then_some(var_key)
        .flatten()
        .map(|k| cache.join(format!("variant_{k:016x}")));
    let cache = if shaped {
        shaped_dir.as_path()
    } else if animal_coat > 0 {
        coat_dir.as_path()
    } else if let Some(vd) = &variant_dir {
        vd.as_path()
    } else {
        cache
    };
    let mut body_shape = if shape != NEUTRAL_BODY { sixng_core::bodyshape::parse_spec(&body_spec(&shape)).unwrap_or_default() } else { Vec::new() };
    body_shape.extend(extra_rig.iter().cloned());
    // Heads are exported again each time (small), so the chosen face variant applies.
    let head = sixng_core::headskin::is_head(e.name.as_deref().unwrap_or(""));
    let dir = cache
        .join("models")
        .join(sixng_core::game::index_stem(&a.id))
        .join(export::export_base_name(e));
    // Cached exports from before tint palettes were applied: export again.
    let stale_tint = std::fs::read_to_string(dir.join("model.json"))
        .is_ok_and(|j| j.contains("\"tintpalettetex\"") && !j.contains("\"tint_applied\""));
    // Cached vehicle exports from before lamp lenses, reflectors, tyres and
    // lamps got their classes (classification.stand_in dates the export).
    let stale_vehicle = std::fs::read_to_string(dir.join("model.json"))
        .is_ok_and(|j| {
            // by shader hash: exports from before shader names were recovered have no names
            ["99ad6fc9", "389206d1", "03b27476", "5a693bbe", "29648098"].iter().any(|h| j.contains(h)) && !j.contains("\"stand_in\"")
                // and from before interior and trim stopped taking the body colour
                || j.contains("\"car_paint\"") && !j.contains("\"paint_rule\"")
                // and from before the part colours were decoded (materials that
                // bind the vehicle material palette)
                || j.contains("\"19df25d7\"") && !j.contains(&format!("\"part_colours_version\": {}", sixng_core::vehcolour::EXPORT_VERSION)) && !j.contains(&format!("\"part_colours_version\":{}", sixng_core::vehcolour::EXPORT_VERSION))
                // and from before wiper masks, water stencils and runtime screen overlays were left out
                || (j.contains("bd71bdbf") || j.contains("fc34f08b") || j.contains("a800afccf01aa36b")) && !j.contains("\"hidden\"")
                // and from before rims stopped taking their placeholder tint palette
                || (j.contains("c5cdbdd2") || j.contains("99ad6fc9")) && j.contains("\"tintpalettetex\"") && !j.contains("a placeholder of marker colours")
                // and from before the 4 x u16 joint stream (0x4A) was read: body and
                // trim meshes that did not follow their bones
                || j.contains("\"skinned\"") && !j.contains("\"joint_format\"")
                // and from before the wheels' collision discs were read
                // and the inner wheels of dual pairs
                || (j.contains("\"bone\": \"wheel_") || j.contains("\"bone\":\"wheel_") || j.contains("\"wheel_discs\"")) && !j.contains("\"wheel_mounts_version\"")
                // and convertibles from before their roof clip was written
                || (j.contains("\"convertible_roof\"") || j.contains("\"wheel_mounts_version\"")) && !j.contains("\"roof_animation\"")
                // and from before brake discs and the vehicle's other clips
                || j.contains("\"wheel_mounts_version\"") && !j.contains("\"wheel_mounts_version\": 3")
                // and weapon parts from before their stand-in surface
                || j.contains("e68a4a98") && !j.contains("\"gunmetal\"") && !j.contains("\"weapon_parts\"")
                // and from before weapon parts took their preset colours
                || j.contains("e68a4a98") && !j.contains("\"weapon_preset\"")
                // and from before their metalness and roughness per sub-material
                || j.contains("\"weapon_parts\"") && !j.contains("\"sub_material_surface\"")
        });
    // Cached ped clothing from before the fabric shade came from the packed map.
    // Cached tyres whose shader is the `_lod` tyre variant, from before its
    // placeholder palette (entry 0 pure red) was left unapplied.
    let stale_tyre = std::fs::read_to_string(dir.join("model.json")).is_ok_and(|j| j.contains("b994d670") && j.contains("GLB COLOR_0 = palette entry"));
    let stale_cloth = std::fs::read_to_string(dir.join("model.json")).is_ok_and(|j| {
        (j.contains("739e3d0d") && !j.contains("shade_source"))
            || (part_preset.is_some() && j.contains("\"cloth_skins"))
            || (ped_tint.is_some() && !j.contains("\"palette\"") && !j.contains("shade_source"))
            || ((sixng_core::fabric::PED_MUV_CUTOUT_SHADERS
                .iter()
                .chain(sixng_core::fabric::PED_MUV_ALPHA_SHADERS)
                .any(|h| j.contains(h))
                || j.contains("\"render_bucket\": \"cutout\"")
                || j.contains("\"render_bucket\":\"cutout\""))
                && j.contains("\"shade_source\"")
                && !j.contains("\"alpha_preserved\""))
    });
    // Cached character glow layers from before they stopped lighting by their colour map.
    let stale_glow = std::fs::read_to_string(dir.join("model.json")).is_ok_and(|j| (j.contains("b8916043") || j.contains("2e920e9f")) && j.contains("\"colour_map\""));
    // Cached animal parts from before part skins (eyes, tint-mask coats, fish palettes).
    let stale_animal = e.name.as_deref().is_some_and(|n| sixng_core::partskin::animal_root(n).is_some())
        && std::fs::read_to_string(dir.join("model.json")).is_ok_and(|j| {
            !j.contains("\"part_skin\"")
                || j.contains("not decoded: show G as grey")
                || (j.contains("d00219c7") && j.contains("\"part_skin\": null"))
                || (j.contains("295b85a9") && j.contains("\"part_skin\": null") && j.contains("BC1_UNORM\""))
        });
    // Skin meshes and tinted/remapped garments are shared by many outfits:
    // decorations, remaps, or baked tints from an earlier outfit must not stay cached.
    let stale_deco = std::fs::read_to_string(dir.join("model.json"))
        .is_ok_and(|j| j.contains("\"decorations\"") || j.contains("\"replaced_by\"") || j.contains("\"palette\""));
    let opts = ExportOptions {
        out: cache.to_path_buf(),
        png: true,
        dds: false,
        raw: false,
        force: head || shaped || (variant_dir.is_none() && (!skins.is_empty() || !decorations.is_empty() || !tex_remap.is_empty() || ped_tint.is_some() || stale_deco)) || stale_tint || stale_vehicle || stale_animal || stale_cloth || stale_tyre || stale_glow,
        skip_embedded_textures: false,
        lod: export::LodSelection::Default,
        obj: false,
        body_shape,
        head_skin: HEAD_SKIN.load(std::sync::atomic::Ordering::Relaxed),
        animal_coat,
        paint: None,
        tex_remap: tex_remap.iter().copied().collect(),
        ped_tints: ped_tint
            .and_then(|pt| e.name.as_ref().map(|n| (n.to_ascii_lowercase(), pt)))
            .into_iter()
            .collect(),
        part_skins: e.name.as_ref().filter(|_| !skins.is_empty()).map(|n| (n.to_ascii_lowercase(), skins.to_vec())).into_iter().collect(),
        part_decorations: e.name.as_ref().filter(|_| !decorations.is_empty()).map(|n| (n.to_ascii_lowercase(), decorations.to_vec())).into_iter().collect(),
        skin_tone,
        part_colours: Default::default(),
        part_presets: part_preset
            .and_then(|p| e.name.as_ref().map(|n| (n.to_ascii_lowercase(), p)))
            .into_iter()
            .collect(),
        part_flat_colours: Default::default(),
        part_hidden: Default::default(),
        part_layers: e
            .name
            .as_ref()
            .filter(|_| layer_rig_sources.0.is_some() || layer_rig_sources.1.is_some())
            .map(|n| {
                (
                    n.to_ascii_lowercase(),
                    sixng_core::export::PartLayer {
                        rig_source_upper: layer_rig_sources.0.map(str::to_string),
                        rig_source_lower: layer_rig_sources.1.map(str::to_string),
                        ..Default::default()
                    },
                )
            })
            .into_iter()
            .collect(),
    };
    let _viewer_preview = export::enter_viewer_preview();
    let item = export::export_entry(a, e, &opts)?;
    let lods = lods_in(&dir);
    if lods.is_empty() {
        return Err(anyhow::anyhow!(
            "{} exported no model.glb (status {}, files {:?}{})",
            e.id,
            item.status,
            item.files,
            item.error.map(|x| format!(", {x}")).unwrap_or_default()
        ));
    }
    let lod = lod_index(&lods, lod);
    let info: serde_json::Value = std::fs::read(dir.join("model.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if head {
        if let Some(h) = info.get("head_skin") {
            let n = h["count"].as_u64().unwrap_or(0) as usize;
            if n > 0 {
                *HEAD_SKIN_SEEN.lock().unwrap() = Some((
                    h["index"].as_u64().unwrap_or(0) as usize,
                    n,
                    h["source"].as_str().unwrap_or("").to_string(),
                ));
            }
        }
    }
    let (mut model, skin2) = glb::load_with_skin2(&lods[lod], cache)?;
    crate::assemble::mark_missing_colour(&mut model);
    Ok((model, skin2, lods, info))
}

trait CloneWith {
    fn clone_with(self, r: &str) -> (String, Option<String>);
}
impl CloneWith for (String, Option<String>) {
    fn clone_with(self, r: &str) -> (String, Option<String>) {
        (self.0, Some(format!("~{r}")))
    }
}

fn find_name<'a>(ix: &'a ArchiveIndex, re: &str) -> anyhow::Result<&'a sixng_core::scan::Entry> {
    let r = regex::RegexBuilder::new(re)
        .case_insensitive(true)
        .build()?;
    // prefer fragments, then drawables
    let mut best: Option<&sixng_core::scan::Entry> = None;
    for e in &ix.entries {
        let Some(n) = &e.name else { continue };
        if !r.is_match(n) {
            continue;
        }
        let rank = |e: &sixng_core::scan::Entry| match e.rtype.as_deref() {
            Some("ft") => 0,
            Some("dr") => 1,
            _ => 2,
        };
        if best.map(|b| rank(e) < rank(b)).unwrap_or(true) {
            best = Some(e);
        }
    }
    best.filter(|e| matches!(e.rtype.as_deref(), Some("ft") | Some("dr") | Some("dd")))
        .ok_or_else(|| anyhow::anyhow!("no drawable/fragment named like {re}"))
}

/// Same rule as sixng_core::export::sanitize (kept local: it is private there).
pub(crate) fn export_sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Build a bounded, collision-free file stem for an exported animation clip or
/// clip dictionary (e.g. `gameplay@locomotion@..._walk/move` -> short readable
/// tail with an 8-hex hash prefix when the sanitized name would exceed 96 chars).
pub(crate) fn clip_export_stem(clip_spec: &str, suffix: &str) -> String {
    let trimmed = clip_spec.trim();
    let base = match trimmed.rsplit_once('/') {
        Some((d, c)) if !c.is_empty() => format!("{}__{}", export_sanitize(d), export_sanitize(c)),
        _ => export_sanitize(trimmed),
    };
    let clean = base.trim_matches(['_', '.']);
    let clean = if clean.is_empty() { "clip" } else { clean };
    const MAX_LEN: usize = 96;
    let max_body = MAX_LEN.saturating_sub(suffix.len());
    if clean.len() <= max_body {
        return format!("{clean}{suffix}");
    }
    let h = sixng_core::meta7a::joaat(trimmed);
    let prefix = format!("{h:08x}_");
    let keep = max_body.saturating_sub(prefix.len());
    let tail: String = clean
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let tail = tail.trim_start_matches('_');
    format!("{prefix}{tail}{suffix}")
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_clip_export_for_loaded(
    l: &Loaded,
    out_root: &str,
    clips: &[String],
    batch_label: Option<&str>,
    in_place: bool,
    rig_mode: sixng_core::outfit::RigMode,
    body_shape: &BodyShape,
    ped_pose: &PedPose,
) -> Option<(String, Vec<String>)> {
    let clean_clips: Vec<String> = clips
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if clean_clips.is_empty() {
        return None;
    }
    let (archive, prefix, is_character) = if let Some((arch, pref)) = l.base.split_once("#outfit:") {
        let pref = pref.split('#').next().unwrap_or(pref).trim();
        if pref.is_empty() {
            return None;
        }
        (arch.to_string(), pref.to_string(), true)
    } else if let Some(look) = &l.look {
        if look.model.trim().is_empty() {
            return None;
        }
        ("packs.rpf".to_string(), look.model.trim().to_string(), true)
    } else if !l.model.joints.is_empty() {
        let first_tok = l.source.split_whitespace().next().unwrap_or("");
        let archive = first_tok
            .split_once('@')
            .map(|(a, _)| a)
            .filter(|a| !a.is_empty())
            .unwrap_or("packs.rpf");
        let name_tok = l.source.split_whitespace().nth(1).unwrap_or(first_tok);
        let root = sixng_core::partskin::animal_root(name_tok)
            .map(str::to_string)
            .unwrap_or_else(|| name_tok.to_string());
        if !sixng_core::outfit::is_animal(&root) {
            return None;
        }
        (archive.to_string(), root, false)
    } else {
        return None;
    };

    let stem = match batch_label {
        Some(dict) => clip_export_stem(dict, "_all"),
        None => clip_export_stem(&clean_clips[0], ""),
    };
    let file = format!("{stem}.glb");
    let out = Path::new(out_root)
        .join("animations")
        .join(export_sanitize(&prefix))
        .join(&file);

    let mut args: Vec<String> = vec![
        "outfit".into(),
        prefix,
        "--archive".into(),
        archive,
        "-o".into(),
        out.display().to_string(),
        "--anim-only".into(),
    ];
    for c in &clean_clips {
        args.extend(["--clip".into(), c.clone()]);
    }
    if in_place {
        args.push("--in-place".into());
    }
    if is_character {
        if let Some(li) = &l.look {
            args.extend(["--look".into(), li.current.to_string()]);
            args.extend(["--body-shape".into(), body_shape_spec(body_shape)]);
        }
        match rig_mode {
            sixng_core::outfit::RigMode::Native => {}
            sixng_core::outfit::RigMode::Clean => {
                args.extend(["--rig".into(), "clean".into()]);
            }
            sixng_core::outfit::RigMode::BakedHelpers => {
                args.extend(["--rig".into(), "helpers".into()]);
            }
            sixng_core::outfit::RigMode::Simple => {
                args.extend(["--rig".into(), "simple".into()]);
            }
        }
        if !ped_pose.is_zero() {
            args.extend(["--pose".into(), ped_pose.spec()]);
        }
    }
    Some((file, args))
}

/// Quick one-click animation export buttons (`Export clip (.glb)` + `Export dict (N)`)
/// rendered inside both Character and Animal Animation panels.
#[allow(clippy::too_many_arguments)]
fn clip_export_buttons_ui(
    ui: &mut egui::Ui,
    l: &Loaded,
    out_root: &str,
    ped_clip: &PedClip,
    clip_picker: &crate::clip_picker::ClipPicker,
    rig_mode: sixng_core::outfit::RigMode,
    body_shape: &BodyShape,
    ped_pose: &PedPose,
) -> Option<(String, Vec<String>)> {
    let want = ped_clip.want.trim();
    if want.is_empty() {
        return None;
    }
    let single = build_clip_export_for_loaded(
        l,
        out_root,
        &[want.to_string()],
        None,
        ped_clip.in_place,
        rig_mode,
        body_shape,
        ped_pose,
    );
    let dict_batch = clip_picker
        .playable_clips_in_dict(want)
        .filter(|(_, clips)| clips.len() > 1)
        .and_then(|(dict, clips)| {
            let n = clips.len();
            build_clip_export_for_loaded(
                l,
                out_root,
                &clips,
                Some(&dict),
                ped_clip.in_place,
                rig_mode,
                body_shape,
                ped_pose,
            )
            .map(|res| (dict, n, res))
        });
    if single.is_none() && dict_batch.is_none() {
        return None;
    }
    let mut queued = None;
    ui.horizontal_wrapped(|ui| {
        if let Some((file, args)) = single {
            let tip = format!(
                "Queue `sixng outfit --anim-only` for `{want}` -> {out_root}/animations/<model>/{file} (skeleton + animation tracks only, honoring `in place` and `Rig:` mode)."
            );
            if ui
                .add_enabled(!ped_clip.loading, egui::Button::new("⬇ Export clip (.glb)"))
                .on_hover_text(tip)
                .clicked()
            {
                queued = Some((format!("export clip {file}"), args));
            }
        }
        if let Some((dict, n, (file, args))) = dict_batch {
            let tip = format!(
                "Queue `sixng outfit --anim-only` exporting all {n} playable clips in `{dict}` into one multi-animation GLB: {out_root}/animations/<model>/{file}."
            );
            if ui
                .button(format!("⬇ Export dict ({n})"))
                .on_hover_text(tip)
                .clicked()
            {
                queued = Some((format!("export dict {file}"), args));
            }
        }
    });
    queued
}

/// Entry ids of the parts an animal root or a character outfit is put
/// together from (None for ordinary models).
pub(crate) fn assembly_ids(
    ws: &Workspace,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    id: &str,
) -> Option<Vec<String>> {
    if let Some((archive, prefix)) = id.split_once("#outfit:") {
        let (_, ix) = index_for(ws, archive, idx).ok()?;
        return Some(
            crate::assemble::outfit_parts(&ix, prefix)
                .iter()
                .map(|e| e.id.clone())
                .collect(),
        );
    }
    let (archive, _) = id.split_once('@')?;
    let (_, ix) = index_for(ws, archive, idx).ok()?;
    let (e, member) = export::ModelResolver::new(&ix.entries)
        .resolve(&ix.entries, id)
        .ok()?;
    if member.is_some() {
        return None;
    }
    let name = e.name.as_deref()?;
    if e.rtype.as_deref() == Some("ft") && crate::assemble::is_animal(name) {
        let parts = crate::assemble::animal_parts(&ix, name);
        if !parts.is_empty() {
            return Some(
                std::iter::once(e.id.clone())
                    .chain(parts.iter().map(|p| p.id.clone()))
                    .collect(),
            );
        }
    }
    None
}

/// sRGB [0,1] triple as an egui colour.
/// A display (sRGB) colour as the linear one the renderer's paint takes.
fn srgb_to_linear(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) })
}

fn srgb32(c: [f32; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(
        (c[0] * 255.0).round() as u8,
        (c[1] * 255.0).round() as u8,
        (c[2] * 255.0).round() as u8,
    )
}

/// One-click Model Viewer lighting presets pairing Studio default or retail
/// timecycle weather/hour/sky/IBL + ACES 1.3 bloom settings.
#[derive(Clone, Copy, Debug)]
pub struct LightingPreset {
    pub label: &'static str,
    pub tip: &'static str,
    pub weather: &'static str,
    pub tod: f32,
    pub game_sky: bool,
    pub wet: f32,
    pub bloom: f32,
    pub sun_turn: f32,
}

pub const LIGHTING_PRESETS: &[LightingPreset] = &[
    LightingPreset {
        label: "Studio",
        tip: "Clean neutral viewer lighting with subtle ACES 1.3 emissive bloom",
        weather: "",
        tod: 12.0,
        game_sky: false,
        wet: 0.0,
        bloom: 0.35,
        sun_turn: 0.0,
    },
    LightingPreset {
        label: "Noon",
        tip: "Retail Sunny timecycle at 12:30 with physical sky dome & 6-face IBL",
        weather: "sunny",
        tod: 12.5,
        game_sky: true,
        wet: 0.0,
        bloom: 0.35,
        sun_turn: 0.0,
    },
    LightingPreset {
        label: "Golden Hour",
        tip: "Retail Sunny timecycle at 18:15 with warm low sunset & long shadows",
        weather: "sunny",
        tod: 18.2,
        game_sky: true,
        wet: 0.0,
        bloom: 0.45,
        sun_turn: 25.0,
    },
    LightingPreset {
        label: "Night",
        tip: "Retail Clear night at 22:30 with heightened bloom for headlights, sirens & neons",
        weather: "clear",
        tod: 22.5,
        game_sky: true,
        wet: 0.15,
        bloom: 0.65,
        sun_turn: 0.0,
    },
    LightingPreset {
        label: "Storm",
        tip: "Retail Thunderstorm at 15:00 with overcast sky IBL & wet surface sheen",
        weather: "thunderstorm",
        tod: 15.0,
        game_sky: true,
        wet: 0.65,
        bloom: 0.45,
        sun_turn: 0.0,
    },
    LightingPreset {
        label: "Foggy Dawn",
        tip: "Retail Fog timecycle at 06:30 with atmospheric morning sky & soft glow",
        weather: "fog",
        tod: 6.5,
        game_sky: true,
        wet: 0.20,
        bloom: 0.45,
        sun_turn: -20.0,
    },
];

#[cfg(test)]
mod tests {
    #[test]
    fn the_viewer_body_shape_reaches_the_export_whole() {
        let mut shape = super::NEUTRAL_BODY;
        shape[1] = 0.8;
        shape[super::BODY_BUTT] = 0.25;
        shape[shape.len() - 1] = 0.5;
        shape[0] = -0.5;
        let spec = super::body_shape_spec(&shape);
        let parsed = sixng_core::bodyshape::parse_spec(&spec).unwrap();
        assert_eq!(parsed.len(), shape.len());
        for ((name, v), (c, want)) in parsed.iter().zip(sixng_core::bodyshape::CONTROLS.iter().zip(shape)) {
            assert_eq!((name.as_str(), *v), (c.0, want));
        }
    }

    #[test]
    fn active_body_preset_label_matches_game_neutral_retail_and_custom() {
        let mut gp = super::NEUTRAL_BODY;
        gp[1] = 0.25;
        let mut retail = super::NEUTRAL_BODY;
        retail[0] = 1.0;
        let presets = vec![("Alpha".to_string(), retail)];
        assert_eq!(super::active_body_preset_label(&gp, Some(&gp), &presets), "Game preset");
        assert_eq!(super::active_body_preset_label(&super::NEUTRAL_BODY, Some(&gp), &presets), "Neutral (0)");
        assert_eq!(super::active_body_preset_label(&retail, Some(&gp), &presets), "Alpha");
        let mut custom = super::NEUTRAL_BODY;
        custom[3] = 0.42;
        assert_eq!(super::active_body_preset_label(&custom, Some(&gp), &presets), "Custom");
    }

    #[test]
    fn outfit_export_encodes_requested_lod_and_obj() {
        let mv = super::ModelView::new("", "");
        let (f0, a0) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(f0, "cs_ali.glb");
        assert!(!a0.iter().any(|x| x == "--lod"));
        assert!(!a0.iter().any(|x| x == "--obj"));
        assert!(!a0.iter().any(|x| x == "--raw-textures"));
        let out_idx = a0.iter().position(|x| x == "-o").unwrap();
        let expected_out = std::path::Path::new("/tmp/out")
            .join("characters")
            .join("cs_ali")
            .join("cs_ali.glb")
            .display()
            .to_string();
        assert_eq!(a0[out_idx + 1], expected_out);

        let (f2, a2) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(2), true).unwrap();
        assert_eq!(f2, "cs_ali_lod2.glb");
        let idx = a2.iter().position(|x| x == "--lod").unwrap();
        assert_eq!(a2[idx + 1], "2");
        assert!(a2.iter().any(|x| x == "--obj"));

        let (fall, aall) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", None, false).unwrap();
        assert_eq!(fall, "cs_ali.glb");
        let idx = aall.iter().position(|x| x == "--lod").unwrap();
        assert_eq!(aall[idx + 1], "all");
        assert!(!aall.iter().any(|x| x == "--obj"));
        assert!(!aall.iter().any(|x| x == "--rig"));

        let mut mv_clean = super::ModelView::new("", "");
        mv_clean.export_rig_mode = sixng_core::outfit::RigMode::Clean;
        let (_, aclean) = mv_clean.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        let cidx = aclean.iter().position(|x| x == "--rig").unwrap();
        assert_eq!(aclean[cidx + 1], "clean");
        assert_eq!(super::rig_mode_label(sixng_core::outfit::RigMode::Clean), "Clean (no clutter)");

        let mut mv_helpers = super::ModelView::new("", "");
        mv_helpers.export_rig_mode = sixng_core::outfit::RigMode::BakedHelpers;
        let (_, ahelpers) = mv_helpers.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        let hidx = ahelpers.iter().position(|x| x == "--rig").unwrap();
        assert_eq!(ahelpers[hidx + 1], "helpers");

        let mut mv_simple = super::ModelView::new("", "");
        mv_simple.export_rig_mode = sixng_core::outfit::RigMode::Simple;
        mv_simple.export_cloth = true;
        mv_simple.export_hair_abc = true;
        mv_simple.export_raw_textures = true;
        let (_, asimple) = mv_simple.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        let ridx = asimple.iter().position(|x| x == "--rig").unwrap();
        assert_eq!(asimple[ridx + 1], "simple");
        assert!(asimple.iter().any(|x| x == "--cloth"));
        assert!(asimple.iter().any(|x| x == "--hair-abc"));
        assert!(asimple.iter().any(|x| x == "--raw-textures"));
        assert!(!aall.iter().any(|x| x == "--cloth"));
        assert!(!aall.iter().any(|x| x == "--hair-abc"));
    }

    #[test]
    fn ped_user_helpers_format_named_and_unnamed_entries() {
        use sixng_core::pedlook::PedUser;
        let named_with_disp = PedUser {
            name: "cs_ali".into(),
            hash: "11223344".into(),
            named: true,
            display: Some("Ali".into()),
            resource: 0x100,
        };
        let named_same = PedUser {
            name: "cs_vicki".into(),
            hash: "22334455".into(),
            named: true,
            display: Some("cs_vicki".into()),
            resource: 0x200,
        };
        let unnamed = PedUser {
            name: "ped_0xdeadbeef".into(),
            hash: "deadbeef".into(),
            named: false,
            display: None,
            resource: 0x300,
        };
        assert_eq!(super::ped_user_label(&named_with_disp), "cs_ali (Ali)");
        assert_eq!(super::ped_user_label(&named_same), "cs_vicki");
        assert_eq!(super::ped_user_label(&unnamed), "ped_0xdeadbeef");
        assert_eq!(super::ped_user_open_id(&named_with_disp), "packs.rpf#outfit:cs_ali");
        assert_eq!(super::ped_user_open_id(&unnamed), "packs.rpf#outfit:ped_0xdeadbeef");
        assert_eq!(super::ped_users_summary(&[named_with_disp.clone()]), "1 named ped");
        assert_eq!(super::ped_users_summary(&[unnamed.clone()]), "1 unnamed ped");
        assert_eq!(
            super::ped_users_summary(&[named_with_disp, named_same, unnamed]),
            "3 peds (2 named, 1 unnamed)"
        );
        assert_eq!(
            super::loaded_drawable_name("packs.rpf@1234 shirt_fr1_000", &serde_json::json!({})),
            Some("shirt_fr1_000".into())
        );
        assert_eq!(
            super::loaded_drawable_name("packs.rpf@1234", &serde_json::json!({"name": "head_mr1_000"})),
            Some("head_mr1_000".into())
        );
        assert_eq!(
            super::loaded_drawable_name("packs.rpf#outfit:cs_ali", &serde_json::json!({"name": "cs_ali"})),
            None
        );
        assert_eq!(
            super::loaded_drawable_name("cs_ali (outfit, 13 parts)", &serde_json::json!({"name": "cs_ali"})),
            None
        );
    }

    #[test]
    fn loaded_is_outfit_matches_formatted_outfit_source_and_base() {
        let mut l = super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: Vec::new(),
                materials: Vec::new(),
                images: Vec::new(),
                joints: Vec::new(),
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: Vec::new(),
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "cs_ali (outfit, 13 parts)".into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: "packs.rpf#outfit:cs_ali#look=0".into(),
            fur: None,
            fur_skin: std::sync::Arc::default(),
            garment_skins: std::sync::Arc::default(),
            look: None,
            standalone_hair: Vec::new(),
            hair_bounds: None,
        };
        // Real runtime outfits format `source` without `#outfit:`; `base` carries it.
        assert!(l.is_outfit());

        // Non-outfit standalone drawable must not show outfit-only export options.
        l.source = "packs.rpf@1234 shirt_fr1_000".into();
        l.base = "packs.rpf@1234".into();
        assert!(!l.is_outfit());
    }

    #[test]
    fn ped_users_and_rig_mode_widgets_render_headlessly() {
        use sixng_core::outfit::RigMode;
        use sixng_core::pedlook::PedUser;
        let mut peds: Vec<PedUser> = (0..65)
            .map(|i| PedUser {
                name: if i == 0 { "cs_ali".into() } else { format!("ped_0x{i:08x}") },
                hash: format!("{i:08x}"),
                named: i == 0,
                display: (i == 0).then(|| "Ali".into()),
                resource: i as u64,
            })
            .collect();
        peds.sort_by(|a, b| (!a.named).cmp(&!b.named).then_with(|| a.name.cmp(&b.name)));
        let mut show_all = false;
        let mut mode = RigMode::BakedHelpers;
        let mut cloth = true;
        let mut hair_abc = true;
        let ctx = eframe::egui::Context::default();
        let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            eframe::egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    super::outfit_export_options_ui(ui, "test_outfit_opts", &mut mode, &mut cloth, &mut hair_abc);
                });
                let clicked = super::ped_users_links_ui(ui, "test_ped_links", &peds, &mut show_all, 180.0);
                assert!(clicked.is_none());
            });
        });
        out.textures_delta.clear();
        assert_eq!(mode, RigMode::BakedHelpers);
        assert!(cloth);
        assert!(hair_abc);
        assert!(!show_all);
    }

    #[test]
    fn clip_export_stem_is_readable_bounded_and_collision_free() {
        assert_eq!(super::clip_export_stem("anim@demo/walk", ""), "anim_demo__walk");
        assert_eq!(super::clip_export_stem("anim@demo", "_all"), "anim_demo_all");
        assert_eq!(super::clip_export_stem("cin@intro_scene", ""), "cin_intro_scene");
        let long_a = "gameplay@locomotion@female_character@kat@normal@standing@walk@stance_neutral@very_long_branch_alpha/move_forward_loop";
        let long_b = "gameplay@locomotion@female_character@kat@normal@standing@walk@stance_neutral@very_long_branch_bravo/move_forward_loop";
        let stem_a = super::clip_export_stem(long_a, "");
        let stem_b = super::clip_export_stem(long_b, "");
        assert!(stem_a.len() <= 96, "stem too long: {}", stem_a.len());
        assert!(stem_b.len() <= 96, "stem too long: {}", stem_b.len());
        assert!(stem_a.ends_with("__move_forward_loop"));
        assert_ne!(stem_a, stem_b);
    }

    #[test]
    fn clip_export_builds_anim_only_args_for_character_animal_cutscene_and_dict() {
        use sixng_core::outfit::RigMode;

        // Character clip export (single + batch dict + cutscene, honoring rig/in-place/look/body-shape/pose)
        let mut mv = super::ModelView::new("", "");
        mv.export_rig_mode = RigMode::BakedHelpers;
        mv.ped_clip.in_place = true;
        mv.ped_pose.head = [10.0, -5.0, 0.0];
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: Vec::new(),
                materials: Vec::new(),
                images: Vec::new(),
                joints: vec![crate::glb::Joint {
                    name: "SKEL_ROOT".into(),
                    parent: None,
                    local: glam::Mat4::IDENTITY.to_cols_array(),
                    ibm: glam::Mat4::IDENTITY.to_cols_array(),
                }],
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: Vec::new(),
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "packs.rpf#outfit:cs_vicki".into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: "packs.rpf#outfit:cs_vicki#look=2".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: Some(super::LookInfo {
                model: "cs_vicki".into(),
                labels: vec!["A".into(), "B".into(), "C".into()],
                current: 2,
                ..Default::default()
            }),
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });

        let (file, args) = mv
            .clip_export("/tmp/out", &["anim@demo/walk".into()], None)
            .expect("character clip export");
        assert_eq!(file, "anim_demo__walk.glb");
        assert_eq!(args[0], "outfit");
        assert_eq!(args[1], "cs_vicki");
        assert!(args.iter().any(|a| a == "--anim-only"));
        assert!(args.iter().any(|a| a == "--in-place"));
        let out_idx = args.iter().position(|a| a == "-o").unwrap();
        let expected_out = std::path::Path::new("/tmp/out")
            .join("animations")
            .join("cs_vicki")
            .join("anim_demo__walk.glb")
            .display()
            .to_string();
        assert_eq!(args[out_idx + 1], expected_out);
        let rig_idx = args.iter().position(|a| a == "--rig").unwrap();
        assert_eq!(args[rig_idx + 1], "helpers");
        let look_idx = args.iter().position(|a| a == "--look").unwrap();
        assert_eq!(args[look_idx + 1], "2");
        assert!(args.iter().any(|a| a == "--body-shape"));
        assert!(args.iter().any(|a| a == "--pose"));

        // Batch dictionary export with multiple clips
        let (dfile, dargs) = mv
            .clip_export(
                "/tmp/out",
                &["anim@demo/idle".into(), "anim@demo/walk".into()],
                Some("anim@demo"),
            )
            .expect("batch dict export");
        assert_eq!(dfile, "anim_demo_all.glb");
        let clip_vals: Vec<&str> = dargs
            .windows(2)
            .filter(|w| w[0] == "--clip")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(clip_vals, vec!["anim@demo/idle", "anim@demo/walk"]);

        // Cutscene clip export (`cin@<scene>`)
        let (cfile, cargs) = mv
            .clip_export("/tmp/out", &["cin@intro_scene".into()], None)
            .expect("cutscene clip export");
        assert_eq!(cfile, "cin_intro_scene.glb");
        assert!(cargs.windows(2).any(|w| w == ["--clip", "cin@intro_scene"]));

        // Animal clip export (non-outfit Loaded with joints -> extracts animal root)
        let mut mv_animal = super::ModelView::new("", "");
        mv_animal.ped_clip.in_place = false;
        mv_animal.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: Vec::new(),
                materials: Vec::new(),
                images: Vec::new(),
                joints: vec![crate::glb::Joint {
                    name: "SKEL_ROOT".into(),
                    parent: None,
                    local: glam::Mat4::IDENTITY.to_cols_array(),
                    ibm: glam::Mat4::IDENTITY.to_cols_array(),
                }],
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: Vec::new(),
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "packs.rpf@1234 crb_eagle_bald_m_00_body".into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: "packs.rpf@1234".into(),
            fur: Some(Err(String::new())),
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: None,
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });
        let (afile, aargs) = mv_animal
            .clip_export("/tmp/out", &["creatures@eagle@move/glide".into()], None)
            .expect("animal clip export");
        assert_eq!(afile, "creatures_eagle_move__glide.glb");
        assert_eq!(aargs[0], "outfit");
        assert_eq!(aargs[1], "crb_eagle_bald_m_00");
        assert!(aargs.iter().any(|a| a == "--anim-only"));
        assert!(!aargs.iter().any(|a| a == "--in-place"));
        assert!(!aargs.iter().any(|a| a == "--rig"));
    }

    #[test]
    fn hair_export_presets_forward_ribbons_density_max_points_and_no_guides() {
        let mut mv = super::ModelView::new("", "");
        let look = super::LookInfo {
            model: "cs_ali".into(),
            current: 0,
            hair: vec![super::HairPick {
                slot: "hair".into(),
                placeholder: "cs_ali_hair".into(),
                confidence: 1.0,
                exact: true,
                grooms: vec![0x100],
                off_head: 0,
                shown: true,
                colour: None,
                tone: None,
                mat_map_preset: None,
                garment_fur: false,
            }],
            ..Default::default()
        };
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: vec![],
                materials: vec![],
                images: vec![],
                joints: vec![],
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: vec![],
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "cs_ali".into(),
            info: serde_json::Value::Null,
            parts: vec![],
            selected: vec![],
            base: "packs.rpf#outfit:cs_ali#look=0".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: Some(look),
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });
        mv.hair.show = true;
        mv.hair.selected = vec![0x100];

        // Default FullCurves omits ribbon/cap/point/no-guides flags
        let (_, a_full) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert!(a_full.iter().any(|x| x == "--hair"));
        assert!(!a_full.iter().any(|x| x == "--hair-ribbons"));
        assert!(!a_full.iter().any(|x| x == "--hair-max"));
        assert!(!a_full.iter().any(|x| x == "--hair-points"));
        assert!(!a_full.iter().any(|x| x == "--hair-no-guides"));

        // GameRibbons preset forwards auto-width ribbons + low-poly budget flags
        mv.hair.apply_export_preset(super::HairExportPreset::GameRibbons);
        let (_, a_game) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        fn val<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
            args.iter().position(|x| x == flag).map(|i| args[i + 1].as_str())
        }
        let ridx = a_game.iter().position(|x| x == "--hair-ribbons").unwrap();
        // Auto width (`0.0`) emits bare `--hair-ribbons` followed by the next `--*` flag
        assert!(a_game.get(ridx + 1).is_none_or(|s| s.starts_with("--")));
        assert_eq!(val(&a_game, "--hair-density"), Some("0.250"));
        assert_eq!(val(&a_game, "--hair-max"), Some("12000"));
        assert_eq!(val(&a_game, "--hair-points"), Some("4"));
        assert!(a_game.iter().any(|x| x == "--hair-no-guides"));

        // Explicit ribbon width in Custom mode emits `--hair-ribbons <MM>`
        mv.hair.export_preset = super::HairExportPreset::Custom;
        mv.hair.export_ribbon_width_mm = 1.75;
        let (_, a_cust) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(val(&a_cust, "--hair-ribbons"), Some("1.75"));
    }

    #[test]
    fn linear_to_srgb_hex_roundtrips_parse_paint() {
        let orig = sixng_core::material::parse_paint("c82040").unwrap();
        let hex = super::linear_to_srgb_hex(orig);
        assert_eq!(hex, "c82040");
        assert_eq!(super::linear_to_srgb_hex([0.0, 0.0, 0.0]), "000000");
        assert_eq!(super::linear_to_srgb_hex([1.0, 1.0, 1.0]), "ffffff");
    }

    #[test]
    fn vehicle_export_args_preserve_all_user_choices() {
        let choice = crate::livery_ui::VehicleExportChoice {
            config: 2,
            with: vec![0xdead_beef, 0x0123_4567],
            without: vec![0x89ab_cdef],
            wheels: true,
            paint: Some(sixng_core::material::parse_paint("1040c0").unwrap()),
            paint2: Some(sixng_core::material::parse_paint("e08010").unwrap()),
            pearl: Some(sixng_core::material::parse_paint("20f0d0").unwrap()),
            pearl_amount: Some(0.65),
            finish: Some("chameleon".into()),
            wear: Some(0.4),
            lamps: Some("head,tail,brake".into()),
            rim: Some("rim_sport_001".into()),
            tyre: Some("tyre_car_002".into()),
            plate: Some("333e05a7".into()),
            plate_text: Some("VICE 06".into()),
            window_tint: Some(3),
        };
        let (file, args) = super::build_vehicle_export_args(
            "buffalo",
            "levels",
            "/tmp/out",
            &choice,
            Some(std::path::Path::new("/tmp/work/out/vehicles/vehicles.json")),
            Some(std::path::Path::new("/tmp/out/vehicles/buffalo/buffalo.livery.json")),
            Some(1),
            true,
            true,
            "both",
        );
        assert_eq!(file, "buffalo_cfg3_lod1.glb");
        let val = |flag: &str| args.iter().position(|x| x == flag).map(|i| args[i + 1].as_str());
        assert_eq!(args[0], "vehicle");
        assert_eq!(args[1], "buffalo");
        let expected_vout = std::path::Path::new("/tmp/out")
            .join("vehicles")
            .join("buffalo")
            .join("buffalo_cfg3_lod1.glb")
            .display()
            .to_string();
        assert_eq!(val("-o"), Some(expected_vout.as_str()));
        assert_eq!(val("--config"), Some("2"));
        assert_eq!(val("--with"), Some("deadbeef,01234567"));
        assert_eq!(val("--without"), Some("89abcdef"));
        assert_eq!(val("--paint"), Some("1040c0"));
        assert_eq!(val("--paint2"), Some("e08010"));
        assert_eq!(val("--pearl"), Some("20f0d0"));
        assert_eq!(val("--pearl-amount"), Some("0.650"));
        assert_eq!(val("--finish"), Some("chameleon"));
        assert_eq!(val("--wear"), Some("0.400"));
        assert_eq!(val("--lamps"), Some("head,tail,brake"));
        assert_eq!(val("--rim"), Some("rim_sport_001"));
        assert_eq!(val("--tyre"), Some("tyre_car_002"));
        assert_eq!(val("--plate"), Some("333e05a7"));
        assert_eq!(val("--plate-text"), Some("VICE 06"));
        assert_eq!(val("--window-tint"), Some("3"));
        assert_eq!(val("--lod"), Some("1"));
        assert!(args.iter().any(|x| x == "--obj"));
        assert!(args.iter().any(|x| x == "--raw-textures"));
        assert!(!args.iter().any(|x| x == "--no-wheels"));
        assert!(val("--livery").unwrap().ends_with("buffalo.livery.json"));

        let no_w = crate::livery_ui::VehicleExportChoice { wheels: false, ..Default::default() };
        let (f0, a0) = super::build_vehicle_export_args("dinghy", "levels", "/tmp/out", &no_w, None, None, None, false, false, "png");
        assert_eq!(f0, "dinghy.glb");
        assert!(a0.iter().any(|x| x == "--no-wheels"));
        assert!(!a0.iter().any(|x| x == "--raw-textures"));
        assert_eq!(a0.iter().position(|x| x == "--tex").map(|i| a0[i + 1].as_str()), Some("png"));
        assert_eq!(a0.iter().position(|x| x == "--lod").map(|i| a0[i + 1].as_str()), Some("all"));
    }

    #[test]
    fn tex_cli_arg_maps_png_and_dds_checkboxes() {
        assert_eq!(super::tex_cli_arg(true, false), "png");
        assert_eq!(super::tex_cli_arg(true, true), "both");
        assert_eq!(super::tex_cli_arg(false, true), "dds");
        assert_eq!(super::tex_cli_arg(false, false), "png");
        let mut mv = super::ModelView::new("", "");
        let (_, args_png) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        fn tex_of(a: &[String]) -> Option<&str> {
            a.iter().position(|x| x == "--tex").map(|i| a[i + 1].as_str())
        }
        assert_eq!(tex_of(&args_png), Some("png"));
        mv.export_tex_dds = true;
        let (_, args_both) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(tex_of(&args_both), Some("both"));
        mv.export_tex_png = false;
        let (_, args_dds) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(tex_of(&args_dds), Some("dds"));

        // Round-trip TexExportFormat <-> (png, dds) flags and headless combo render.
        for choice in super::TexExportFormat::ALL {
            let (p, d) = choice.to_flags();
            assert_eq!(super::TexExportFormat::from_flags(p, d), choice);
            let ctx = eframe::egui::Context::default();
            let mut png = p;
            let mut dds = d;
            let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    super::tex_format_combo_ui(ui, ("test_tex_fmt", choice.label()), &mut png, &mut dds);
                });
            });
            out.textures_delta.clear();
            assert_eq!((png, dds), (p, d));
        }

        // Passively rendering the combo must not overwrite (false, false) set on Archives.
        let ctx = eframe::egui::Context::default();
        let (mut png, mut dds) = (false, false);
        let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            eframe::egui::CentralPanel::default().show(ui, |ui| {
                super::tex_format_combo_ui(ui, "test_tex_fmt_both_off", &mut png, &mut dds);
            });
        });
        out.textures_delta.clear();
        assert_eq!((png, dds), (false, false));

        // Bake resolution CLI mapping, outfit_export forwarding, and headless combo render.
        assert_eq!(super::bake_res_cli_arg(0), None);
        assert_eq!(super::bake_res_cli_arg(1024), Some("1k"));
        assert_eq!(super::bake_res_cli_arg(2048), Some("2k"));
        assert_eq!(super::bake_res_cli_arg(4096), Some("4k"));
        assert_eq!(super::bake_res_cli_arg(8192), Some("8k"));
        assert_eq!(super::bake_res_cli_arg(16384), Some("8k"));
        fn bake_of(a: &[String]) -> Option<&str> {
            a.iter().position(|x| x == "--bake-res").map(|i| a[i + 1].as_str())
        }
        assert_eq!(bake_of(&args_png), None);
        mv.export_bake_res = 4096;
        let (_, args_4k) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(bake_of(&args_4k), Some("4k"));
        for &preset in sixng_core::export::BAKE_RES_PRESETS {
            let ctx = eframe::egui::Context::default();
            let mut cur = preset;
            let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        super::bake_res_combo_ui(ui, ("test_bake_res", preset), &mut cur);
                    });
                });
            });
            out.textures_delta.clear();
            assert_eq!(cur, preset);
        }
    }

    #[test]
    fn outfit_export_preserves_viewer_clip_pose_expr_head_skin_and_hair() {
        let mut mv = super::ModelView::new("", "");
        let look = super::LookInfo {
            model: "cs_ali".into(),
            current: 2,
            hair: vec![
                super::HairPick {
                    slot: "hair".into(),
                    placeholder: "cs_ali_hair".into(),
                    confidence: 1.0,
                    exact: true,
                    grooms: vec![0x100, 0x200],
                    off_head: 0,
                    shown: true,
                    colour: None,
                    tone: None,
                    mat_map_preset: None,
                    garment_fur: false,
                },
                super::HairPick {
                    slot: "brows".into(),
                    placeholder: "cs_ali_brows".into(),
                    confidence: 1.0,
                    exact: true,
                    grooms: vec![0x300],
                    off_head: 0,
                    shown: true,
                    colour: None,
                    tone: None,
                    mat_map_preset: None,
                    garment_fur: false,
                },
            ],
            ..Default::default()
        };
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: vec![],
                materials: vec![],
                images: vec![],
                joints: vec![],
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: vec![],
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "cs_ali".into(),
            info: serde_json::Value::Null,
            parts: vec![],
            selected: vec![],
            base: "packs.rpf#outfit:cs_ali#look=2".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: Some(look),
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });
        mv.ped_clip.want = "demo_dict/walk_clip".into();
        mv.ped_clip.in_place = true;
        mv.ped_pose = super::PedPose::preset("wave").unwrap();
        mv.expr = vec![("face_039".into(), 0.8), ("face_001".into(), 0.0)];
        mv.hair.show = true;
        mv.hair.selected = vec![0x100, 0x300];
        mv.hair.density = 0.5;
        let prev_hs = super::HEAD_SKIN.swap(2, std::sync::atomic::Ordering::Relaxed);
        let (file, args) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        super::HEAD_SKIN.store(prev_hs, std::sync::atomic::Ordering::Relaxed);

        let flag_val = |f: &str| args.iter().position(|x| x == f).map(|i| args[i + 1].as_str());
        assert_eq!(file, "cs_ali_outfit3.glb");
        assert_eq!(flag_val("--look"), Some("2"));
        assert_eq!(flag_val("--head-skin"), Some("2"));
        assert_eq!(flag_val("--clip"), Some("demo_dict/walk_clip"));
        assert!(args.iter().any(|x| x == "--in-place"));
        assert_eq!(flag_val("--pose"), Some("wave"));
        assert_eq!(flag_val("--expr"), Some("face_039=0.8"));
        assert!(args.iter().any(|x| x == "--hair"));
        assert_eq!(flag_val("--hair-slots"), Some("hair,brows"));
        assert_eq!(flag_val("--hair-density"), Some("0.500"));

        // Turning hair display off omits --hair without dropping other choices.
        mv.hair.show = false;
        let (_, args_no_hair) = mv.outfit_export("packs.rpf#outfit:cs_ali", "/tmp/out", Some(0), false).unwrap();
        assert!(!args_no_hair.iter().any(|x| x == "--hair"));
        assert!(args_no_hair.iter().any(|x| x == "--pose"));
        assert!(args_no_hair.iter().any(|x| x == "--expr"));
    }

    #[test]
    fn outfit_export_forwards_modified_parts_selection() {
        let mut mv = super::ModelView::new("", "");
        let look = super::LookInfo { model: "cs_jason".into(), current: 0, ..Default::default() };
        let parts = vec![
            crate::assemble::PartOpt { off: 1, id: "packs.rpf@1".into(), name: "player_story000_01_head_mr1_cau_000_m".into(), group: "head".into(), label: "head".into(), default: true },
            crate::assemble::PartOpt { off: 2, id: "packs.rpf@2".into(), name: "hand_mr1_000_nude_cull".into(), group: "body upper".into(), label: "body upper".into(), default: true },
            crate::assemble::PartOpt { off: 3, id: "packs.rpf@3".into(), name: "feet_mr1_000_nude_cull".into(), group: "body lower".into(), label: "body lower".into(), default: true },
            crate::assemble::PartOpt { off: 4, id: "packs.rpf@4".into(), name: "tanktopcasual_mr1_001_regular_un_full".into(), group: "top".into(), label: "tanktop".into(), default: true },
            crate::assemble::PartOpt { off: 5, id: "packs.rpf@5".into(), name: "jacket_mr1_002_full".into(), group: "top".into(), label: "jacket".into(), default: false },
        ];
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::new(),
                meshes: vec![],
                materials: vec![],
                images: vec![],
                joints: vec![],
                bbox: [[0.0; 3]; 2],
                extras: serde_json::Value::Null,
                triangles: 0,
                vertices: 0,
            },
            lods: vec![],
            lod: 0,
            out_root: std::path::PathBuf::new(),
            source: "cs_jason".into(),
            info: serde_json::Value::Null,
            parts,
            selected: vec![1, 2, 3, 4],
            base: "packs.rpf#outfit:cs_jason#look=0".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: Some(look),
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });
        fn flag_val<'a>(args: &'a [String], f: &str) -> Option<&'a str> {
            args.iter().position(|x| x == f).map(|i| args[i + 1].as_str())
        }

        // Unmodified default outfit selection omits --parts.
        let (_, args_def) = mv.outfit_export("packs.rpf#outfit:cs_jason", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(flag_val(&args_def, "--look"), Some("0"));
        assert_eq!(flag_val(&args_def, "--parts"), None);

        // Removing clothes (leaving only head + nude body) forwards exact --parts.
        mv.loaded.as_mut().unwrap().selected = vec![1, 2, 3];
        let (_, args_nude) = mv.outfit_export("packs.rpf#outfit:cs_jason", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(flag_val(&args_nude, "--look"), Some("0"));
        assert_eq!(
            flag_val(&args_nude, "--parts"),
            Some("^player_story000_01_head_mr1_cau_000_m$,^hand_mr1_000_nude_cull$,^feet_mr1_000_nude_cull$")
        );

        // Swapping top to a non-default variant also forwards --parts.
        mv.loaded.as_mut().unwrap().selected = vec![1, 2, 3, 5];
        let (_, args_swap) = mv.outfit_export("packs.rpf#outfit:cs_jason", "/tmp/out", Some(0), false).unwrap();
        assert_eq!(
            flag_val(&args_swap, "--parts"),
            Some("^player_story000_01_head_mr1_cau_000_m$,^hand_mr1_000_nude_cull$,^feet_mr1_000_nude_cull$,^jacket_mr1_002_full$")
        );
    }

    #[test]
    fn outfit_fallback_hint_guides_missing_texture_users() {
        let tu = super::outfit_fallback_hint("not used: texture-users index (work/index/texture_users.jsonl.gz) not found");
        assert!(tu.contains("Textures tab") && tu.contains("Build index") && tu.contains("Run setup again"));
        let other = super::outfit_fallback_hint("not used: no outfits for cs_nobody");
        assert!(other.contains("no outfits for cs_nobody") && !other.contains("not used:"));
    }

    #[test]
    fn hair_export_dir_honors_custom_out_folder() {
        let mut mv = super::ModelView::new("", "/work_dir");
        assert_eq!(
            mv.hair_export_dir("cs_hero"),
            std::path::PathBuf::from("/work_dir").join("out").join("hair").join("cs_hero")
        );
        mv.out = "/custom_exports".into();
        assert_eq!(
            mv.hair_export_dir("cs_hero"),
            std::path::PathBuf::from("/custom_exports").join("hair").join("cs_hero")
        );
    }

    #[test]
    fn extract_extra_args_and_current_export_preserve_viewer_choices() {
        use std::sync::atomic::Ordering;
        let prev_coat = super::ANIMAL_COAT.swap(2, Ordering::Relaxed);
        let prev_root = std::mem::replace(
            &mut *super::ANIMAL_COAT_ROOT.lock().unwrap(),
            "a_c_cat_01".into(),
        );
        let mv = super::ModelView::new("", "/work_dir");
        let extra = mv.extract_extra_args("packs.rpf@1234", "a_c_cat_01");
        assert_eq!(extra, vec!["--coat".to_string(), "2".to_string()]);
        let (_, outfit_args) = mv
            .outfit_export("packs.rpf#outfit:a_c_cat_01", "/tmp/out", Some(0), false)
            .expect("animal outfit_export args");
        assert!(outfit_args.windows(2).any(|w| w == ["--coat", "2"]));
        let unrelated = mv.extract_extra_args("levels.rpf@5678", "prop_bench_01");
        assert!(unrelated.is_empty());
        super::ANIMAL_COAT.store(prev_coat, Ordering::Relaxed);
        *super::ANIMAL_COAT_ROOT.lock().unwrap() = prev_root;
    }

    #[test]
    fn hair_look_key_invalidates_when_hair_slots_change() {
        let pick = |slot: &str, ph: &str, n: usize| super::HairPick {
            slot: slot.into(),
            placeholder: ph.into(),
            confidence: 1.0,
            exact: true,
            grooms: (0..n as u64).collect(),
            off_head: 0,
            shown: true,
            colour: None,
            tone: None,
            mat_map_preset: None,
            garment_fur: false,
        };
        let fallback_empty = super::LookInfo { model: "char_a".into(), current: 0, ..Default::default() };
        let fallback_own = super::LookInfo { model: "char_a".into(), current: 0, hair: vec![pick("hair", "char_a_hair", 5)], ..Default::default() };
        let full_outfit = super::LookInfo {
            model: "char_a".into(),
            current: 0,
            hair: vec![pick("hair", "char_a_hair", 5), pick("brows", "brows_0", 1), pick("lashes", "lashes_0", 1)],
            ..Default::default()
        };
        let k_empty = super::hair_look_key(&fallback_empty);
        let k_own = super::hair_look_key(&fallback_own);
        let k_full = super::hair_look_key(&full_outfit);
        assert_ne!(k_empty, k_own);
        assert_ne!(k_own, k_full);
        assert_eq!(k_full, super::hair_look_key(&full_outfit));
    }

    #[test]
    fn a_tint_data_map_is_told_from_a_colour_map() {
        use super::packed_tint_map;
        let map = |texels: &[[u8; 4]]| texels.iter().flatten().copied().collect::<Vec<u8>>();
        // the jewellery map's orange, blue and green regions
        assert!(packed_tint_map(&map(&[[255, 110, 1, 255], [1, 110, 255, 255], [0, 110, 0, 254], [255, 107, 1, 255]])));
        // a black or a plain colour map is not one
        assert!(!packed_tint_map(&map(&[[0, 0, 0, 255]; 4])));
        assert!(!packed_tint_map(&map(&[[200, 150, 90, 255], [255, 110, 1, 255], [180, 120, 60, 255], [190, 140, 80, 255]])));
    }

    #[test]
    fn coat_records_in_the_ramp_image() {
        use super::coat_row;
        // no record: all zero, so the shader draws no coat
        assert!(coat_row(None).iter().all(|b| *b == 0));
        let r = serde_json::json!({
            "use_clear_coat": true, "clear_coat_intensity": 0.5, "clear_coat_roughness": 0.0,
            "use_flakes": false, "flake_coverage": 0.0, "flake_orientation": 0.0, "flake_size": 0.0,
            "override_base_coat_roughness": true, "base_coat_roughness": 0.7,
            "use_anisotropy": true, "anisotropy_intensity": 0.55,
            "sheen_intensity": 0.0, "sheen_fade": 1.0, "sheen_reflectance": 0.0,
            "film_ior": 2.6, "film_thickness": 0.2,
        });
        let row = coat_row(Some(&r));
        assert_eq!(row.len(), 128 * 4);
        let a: Vec<u8> = row.chunks_exact(4).map(|c| c[3]).collect();
        // columns: clear coat, its roughness, flakes (off), flake size, base
        // roughness, anisotropy, sheen (off: no fade or reflectance), film IOR / 4, thickness
        assert_eq!(&a[..11], &[128, 0, 0, 0, 179, 140, 0, 0, 0, 166, 51]);
        // repeated every 16 columns, with zeros between
        assert_eq!(a[16..27], a[..11]);
        assert!(a[11..16].iter().all(|b| *b == 0));
        // anisotropy without useAnisotropy is not drawn
        let mut off = r.clone();
        off["use_anisotropy"] = false.into();
        assert_eq!(coat_row(Some(&off))[5 * 4 + 3], 0);
    }

    #[test]
    fn garment_levels_follow_the_hide_masks() {
        let fx = |layer: u8, region: u32, hides: &[u32]| PartFx { layer, region_layer: region, hides: hides.iter().map(|&h| (h, String::new())).collect(), ..Default::default() };
        // an open shirt naming the t-shirt's layer, both tops, under a jacket that names neither
        let m: HashMap<u64, PartFx> = [(1, fx(1, 0xa, &[])), (2, fx(1, 0xb, &[0xa])), (3, fx(2, 0xc, &[])), (4, fx(0, 0, &[0xa]))].into_iter().collect();
        let l = garment_levels([1, 2, 3, 4].into_iter(), &m);
        assert_eq!((l[&1], l[&2], l[&3]), (1, 2, 8));
        assert!(!l.contains_key(&4));
        // items naming each other's layer stay level
        let m: HashMap<u64, PartFx> = [(1, fx(1, 0xa, &[0xb])), (2, fx(1, 0xb, &[0xa]))].into_iter().collect();
        assert!(garment_levels([1, 2].into_iter(), &m).values().all(|&v| v == 1));
    }

    #[test]
    fn primer_set_from_the_mask() {
        use super::{primer_set, primer_set_masks};
        // one allowed set: always that one
        assert_eq!(primer_set(1, 2), 0);
        assert_eq!(primer_set(2, 0), 1);
        // all three: the chosen first set
        assert_eq!((0..3).map(|f| primer_set(7, f)).collect::<Vec<_>>(), [0, 1, 2]);
        // none: set 0
        assert_eq!(primer_set(0, 1), 0);
        let levels = "0307".to_string() + &"0101".repeat(255);
        let w = serde_json::json!({"levels_default": levels});
        assert_eq!(primer_set_masks(&w, None).map(|m| (m[0], m[1])), Some((7, 1)));
        assert_eq!(primer_set_masks(&serde_json::json!({}), None), None);
    }

    #[test]
    fn part_wear_from_the_configuration() {
        use super::{part_wear, PartWear};
        // part 0: level 1 on ladder 0, whose entry 1 has an age range 100..200;
        // part 1: level 4, a preset whose age record gives the range 0.6..1.0
        // and whose channel A turns on from 0.5; part 2: no level
        let mut levels = "ffff".repeat(256);
        levels.replace_range(0..8, "01010407");
        let mut ladder = "ff".repeat(256);
        ladder.replace_range(0..4, "0000");
        let w = serde_json::json!({
            "levels_by_config": {"k1": levels.clone(), "k2": "0000".repeat(256)},
            "levels_default": levels,
            "ladder_by_look": [ladder],
            "ladders": [{"wearPresets": ["p0", "p1", "p1", "p1", "p4", "p4"]}],
            "presets": {"p1": {"ageWearHash": "r1"}, "p4": {"ageWearHash": "a4", "controlIntensityA": 255, "b18a6db5": 127.5, "1b6a3e09": 255, "rustStart": 51, "rustEnd": 102,
                "rustStartB": 12, "rustEndB": 44, "primerGradientStart": 19, "primerGradientEnd": 255,
                "primerIntensityB": 102, "4eb87881": 0, "26007b2d": 255, "primerStart": 10, "primerEnd": 127, "8ed71149": 51, "eff390bd": true,
                "951a7677": 51, "b58896f4": 153, "8482c039": 0, "4cacba9c": 255, "fcf8c89c": 200,
                "87df7517": 102, "7c999233": 51, "851c6b0b": 0, "ac8e3a46": 255,
                "f86ce666": 128, "eb7223d6": 25, "d54c040a": 76, "7f1fe0a2": "e1",
                "879774bd": "cr"}},
            "colour_ranges": {"cr": {"minGreen": 102, "maxGreen": 153, "fb2b7f54": 0, "c5801a83": 102, "7e3dffd5": 255, "c82d2173": 255}},
            "age_ranges": {"r1": {"minWear": 100, "maxWear": 200}},
            "ages": {"a4": {"4e71efc8": 0.6, "b5fcdec9": 1.0, "aa7d4fbd": 2.0, "minTiling": 6.0, "maxTiling": 7.0,
                "1da6a331": 0.0, "5b934fe3": 0.5, "redScratchStart": 0.0, "redScratchEnd": 1.0, "d1f62b9a": 1.0, "193c7eb1": 1.0,
                "91b26647": 1.0, "6d9d81b3": true, "a06d3fe0": true}},
            "edges": {"e1": {"edgeIntensity": 0.275, "edgeStart": 0.05, "edgeEnd": 0.8}},
        });
        let a = part_wear(&w, 0, Some("k1")).unwrap();
        assert_eq!((a[0].amount, a[1].amount, a[2]), (150, 204, PartWear::default()));
        // v0 0.8: activation (0.8 - 0.5) / 0.5 = 0.6, scale 0.8 x 1 x 0.6 = 0.48
        assert_eq!((a[1].scale, a[1].start[0], a[1].width[0]), ([122, 0, 0], 51, 51));
        // primer channel B: 0.8 x 0.4 x act 0.8 = 0.256 times the range's
        // middle scale 0.5 = 0.128, bias 0.2 x 0.256, gamma 1; window 10,
        // width 117; no first range: scale 1, bias 0, gamma 1
        assert_eq!((a[1].primer, a[1].primer_bias, a[1].primer_gamma[1]), ([0, 32, 0], [0, 13, 0], 255));
        assert_eq!((a[1].primer_start, a[1].primer_width, a[1].primer_cross, a[1].primer_on_wear_mask), (10, 117, 51, true));
        assert_eq!((a[1].bias, a[1].gamma), ([0; 3], [255; 3]));
        // the game's float widths (rva 0x173f430): 12..44 gives one less
        // than the bytes' difference, 19..255 the difference itself
        assert_eq!((a[1].start[1], a[1].width[1]), (12, 31));
        assert_eq!((a[1].primer_gradient_start, a[1].primer_gradient_width), (19, 236));
        // W2 channel R: activation 0.8, start 0.8 x 51, width 0.8 x (153 -
        // 51), truncated; channel G ends before it starts: its width wraps
        // round (0.8 x -51 = -40.8 -> -40 -> 216); B and D4 not activated
        assert_eq!((a[1].w2_start, a[1].w2_width, a[1].w2_div), ([40, 81, 0, 0], [81, 216, 0, 0], [200, 0, 0, 0]));
        // the 4th channel: scale 0.8 x 128, window 25 with width 51
        assert_eq!((a[1].d4_scale, a[1].d4_start, a[1].d4_width), (102, 25, 51));
        // the edge record: intensity 0.275, start and end x 255 truncated;
        // the clear-coat loss 25.5 x 2
        assert_eq!((a[1].edge_intensity, a[1].edge_start, a[1].edge_end, a[1].coat_loss), (70, 12, 204, 51));
        // the dust and scratch mask: tiling 6.5 x 5.1, the red scratch
        // curve 0.5 x v0 = 0.4 (x 255; signed with its multiplier 1:
        // 127.5 + 127.5 x 0.4), base gain 1, flag bits 18 and 26; curves
        // without fields are 0 (signed: 127)
        assert_eq!(a[1].dust, [33, 102, 0, 0, 0, 0, 0, 255, 0, 0, 0, 178, 0, 127, 1, 4]);
        assert_eq!(super::primer_surface(&serde_json::json!({"primerPalette": {"roughnessLow": 0.45, "roughnessHigh": 0.78, "metallicLow": 0.0, "metallicHigh": 0.0}})), [0, 0, 114, 198]);
        assert_eq!(super::primer_surface(&serde_json::json!({})), [0, 0, 153, 153]);
        assert_eq!(part_wear(&w, 0, None).unwrap()[0].amount, 150);
        // a configuration without levels: no wear; level 0 without a ladder: the level's value
        assert_eq!(part_wear(&w, 0, Some("nope")).unwrap()[0], PartWear::default());
        assert_eq!(part_wear(&w, 0, Some("k2")).unwrap()[5].amount, 15);
        // a model without wear levels
        assert_eq!(part_wear(&serde_json::json!({"ladders": []}), 0, None), None);
    }

    #[test]
    fn part_surfaces_in_the_ramp_image() {
        use super::{hex4, part_surface_row, surface_of_code, PART_RAMP_ROWS};
        assert_eq!(hex4("e6ff1a66"), Some([0xe6, 0xff, 0x1a, 0x66]));
        assert_eq!(hex4("e6ff1a6"), None);
        assert_eq!(hex4("e6ff1a6g"), None);
        // the four values in the alpha of columns 0 to 3, where the shader loads them
        let row = part_surface_row([1, 2, 3, 4]);
        assert_eq!(row.len(), 128 * 4);
        assert_eq!([row[3], row[7], row[11], row[15]], [1, 2, 3, 4]);
        assert_eq!(&row[..3], &[0, 0, 0]);
        // three blocks of 256 rows: the shader's row coordinates divide by this
        assert_eq!(PART_RAMP_ROWS, 1281);
        // an export without surfaces: the look's code, low = high
        assert_eq!(surface_of_code(165), [255, 255, 78, 78]);
        assert_eq!(surface_of_code(49), [0, 0, 255, 255]);
        assert_eq!(surface_of_code(254), [0, 0, 192, 192]);
    }

    #[test]
    fn random_parts_keep_fitted_groups_fitted() {
        let opt = |off: u64, group: &str, default: bool| crate::assemble::PartOpt { off, id: String::new(), name: String::new(), group: group.into(), label: String::new(), default };
        let all = [opt(1, "bonnet", true), opt(2, "bonnet", false), opt(3, "spoiler", false), opt(4, "spoiler", false)];
        let mut groups: std::collections::BTreeMap<&str, Vec<&crate::assemble::PartOpt>> = Default::default();
        for o in &all {
            groups.entry(o.group.as_str()).or_default().push(o);
        }
        // the highest number: the last option, or none where none is allowed
        let top = super::random_parts(&groups, &mut |n| n - 1);
        assert_eq!(top, vec![2]);
        let first = super::random_parts(&groups, &mut |_| 0);
        assert_eq!(first, vec![1, 3]);
    }

    #[test]
    fn random_parts_skips_pre_damaged_variants() {
        let opt = |off: u64, name: &str, group: &str, default: bool| crate::assemble::PartOpt { off, id: String::new(), name: name.into(), group: group.into(), label: String::new(), default };
        let all = [
            opt(1, "ambulance_dmg_bonnet_01", "bonnet", false),
            opt(2, "car_bumper_f_01", "bumper_f", false),
            opt(3, "car_dmg_bumper_f_01", "bumper_f", false),
            opt(4, "beater_dmg_door_01", "doors", true),
        ];
        let mut groups: std::collections::BTreeMap<&str, Vec<&crate::assemble::PartOpt>> = Default::default();
        for o in &all {
            groups.entry(o.group.as_str()).or_default().push(o);
        }
        // bonnet (only _dmg_, no default) is skipped; bumper_f picks only clean part; beater default _dmg_ is preserved
        let first = super::random_parts(&groups, &mut |_| 0);
        assert_eq!(first, vec![2, 4]);
    }

    use super::*;

    #[test]
    fn lod_discovery_keeps_physical_numbers_across_holes() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sixng-lod-discovery-test-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        // Slots 2 and 3 export as model.glb and model_lod3.glb.
        for name in ["model.glb", "model_lod3.glb", "model_lod5.glb"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        let lods = lods_in(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            lods,
            [
                dir.join("model.glb"),
                dir.join("model_lod3.glb"),
                dir.join("model_lod5.glb")
            ]
        );
        assert_eq!(
            lods.iter().map(|p| lod_level(p)).collect::<Vec<_>>(),
            [None, Some(3), Some(5)]
        );
        for (level, index) in [(0, 0), (2, 0), (3, 1), (4, 1), (5, 2), (7, 2)] {
            assert_eq!(lod_index(&lods, level), index);
        }
    }

    #[test]
    fn fur_rig_uses_stored_groom_skin_weights() {
        let id = Mat4::IDENTITY.to_cols_array();
        let blank_mesh = |verts: Vec<glb::Vertex>, skinned: bool| glb::Mesh {
            name: String::new(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let blank_model = |meshes: Vec<glb::Mesh>, joints: Vec<glb::Joint>| glb::Model {
            path: PathBuf::new(),
            meshes,
            materials: Vec::new(),
            joints,
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        // Skin vertex at origin belongs to joint 0 ("SKEL_Root"); joint 1 ("SKEL_Head") is where the groom's A4/A5 points.
        let mut skin_v = glb::Vertex::default();
        skin_v.joints = [0, 0, 0, 0];
        skin_v.weights = [255, 0, 0, 0];
        let skin_m = blank_model(
            vec![blank_mesh(vec![skin_v], true)],
            vec![
                glb::Joint { name: "SKEL_Root".into(), parent: None, local: id, ibm: id },
                glb::Joint { name: "SKEL_Head".into(), parent: Some(0), local: id, ibm: id },
            ],
        );
        let rig = FurRig::of(&skin_m).unwrap();
        let mut g = sixng_core::groom::Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: 2,
            points: vec![[0.0; 3]; 6],
            w: vec![0.0; 6],
            roots: vec![[0, 1, 2]],
            lengths: vec![],
            root_uv: vec![],
            bones: vec![sixng_core::meta7a::joaat("skel_head"), sixng_core::meta7a::joaat("skel_root")],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0]; 3],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 3],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            curl: Default::default(),
            sim: None,
        };
        let coat = sixng_core::groom::Coat {
            k: 2,
            points: vec![[0.0; 3]; 2],
            guides: vec![([0, 1, 2], [1.0, 0.0, 0.0])],
            normals: vec![[0.0, 0.0, 1.0]],
            variants: vec![0],
            clumps: vec![0],
            stored: 1,
        };
        let mut gm = blank_model(vec![blank_mesh(vec![glb::Vertex::default(); 4], false)], Vec::new());
        rig.bind_groom(&mut gm, &g, Some(&coat));
        assert!(gm.meshes[0].skinned);
        // stored A4/A5 selects joint 1 (SKEL_Head), not joint 0 from the nearest skin vertex
        assert!(gm.meshes[0].verts.iter().all(|v| v.joints == [1, 0, 0, 0] && v.weights == [255, 0, 0, 0]));
        // without A4/A5, falls back to nearest skin vertex (joint 0)
        g.skin_bones.clear();
        g.skin_weights.clear();
        rig.bind_groom(&mut gm, &g, Some(&coat));
        assert!(gm.meshes[0].verts.iter().all(|v| v.joints == [0, 0, 0, 0] && v.weights == [255, 0, 0, 0]));
    }

    #[test]
    fn fur_rig_fallback_binds_entire_strand_to_root_across_limb_gap() {
        let id = Mat4::IDENTITY.to_cols_array();
        let mk_mesh = |verts: Vec<glb::Vertex>, skinned: bool| glb::Mesh {
            name: String::new(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let mk_model = |meshes: Vec<glb::Mesh>, joints: Vec<glb::Joint>| glb::Model {
            path: PathBuf::new(),
            meshes,
            materials: Vec::new(),
            joints,
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        // Two limbs separated by a 4 cm gap (like inner thighs / armpit / fingers).
        let mut limb_a = glb::Vertex::default();
        limb_a.pos = [0.0, 0.0, 0.0];
        limb_a.joints = [1, 0, 0, 0];
        limb_a.weights = [255, 0, 0, 0];
        let mut limb_b = glb::Vertex::default();
        limb_b.pos = [0.04, 0.0, 0.0];
        limb_b.joints = [2, 0, 0, 0];
        limb_b.weights = [255, 0, 0, 0];
        let skin_m = mk_model(
            vec![mk_mesh(vec![limb_a, limb_b], true)],
            vec![
                glb::Joint { name: "SKEL_ROOT".into(), parent: None, local: id, ibm: id },
                glb::Joint { name: "SKEL_L_Thigh".into(), parent: Some(0), local: id, ibm: id },
                glb::Joint { name: "SKEL_R_Thigh".into(), parent: Some(0), local: id, ibm: id },
            ],
        );
        let rig = FurRig::of(&skin_m).unwrap();

        // Groom whose A4/A5 bones are garment-local hashes absent from the base skeleton,
        // forcing nearest-skin fallback.
        let mut g = sixng_core::groom::Groom {
            tint_weight: 1.0,
            strands: 1,
            points_per_strand: 4,
            points: vec![[0.005, 0.0, 0.0], [0.018, 0.0, 0.0], [0.028, 0.0, 0.0], [0.038, 0.0, 0.0]],
            w: vec![0.0; 4],
            roots: vec![],
            lengths: vec![],
            root_uv: vec![],
            bones: vec![0xdead_beef],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0]],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            curl: Default::default(),
            sim: None,
        };
        let coat = sixng_core::groom::Coat {
            k: 4,
            points: g.points.clone(),
            guides: vec![([0, 0, 0], [1.0, 0.0, 0.0])],
            normals: vec![[0.0, 0.0, 1.0]],
            variants: vec![0],
            clumps: vec![0],
            stored: 1,
        };
        // Coat ribbon: 4 points * 2 verts/point = 8 verts; root at x=0.005 (near limb_a),
        // mid/tip cross to x=0.028..0.038 (much closer to limb_b).
        let xs = [0.005f32, 0.018, 0.028, 0.038];
        let coat_verts: Vec<glb::Vertex> = xs
            .iter()
            .flat_map(|&x| {
                let mut v0 = glb::Vertex::default();
                v0.pos = [x, -0.001, 0.0];
                let mut v1 = glb::Vertex::default();
                v1.pos = [x, 0.001, 0.0];
                [v0, v1]
            })
            .collect();
        let mut gm = mk_model(vec![mk_mesh(coat_verts.clone(), false)], Vec::new());
        rig.bind_groom(&mut gm, &g, Some(&coat));
        assert!(gm.meshes[0].verts.iter().all(|v| v.joints == [1, 0, 0, 0] && v.weights == [255, 0, 0, 0]));

        // Guide ribbon layout (4 points * 4 verts/point = 16 verts) also binds uniformly to root.
        let guide_verts: Vec<glb::Vertex> = xs
            .iter()
            .flat_map(|&x| {
                let mut v = glb::Vertex::default();
                v.pos = [x, 0.0, 0.0];
                [v; 4]
            })
            .collect();
        let mut gm_guides = mk_model(vec![mk_mesh(guide_verts, false)], Vec::new());
        rig.bind_groom(&mut gm_guides, &g, None);
        assert!(gm_guides.meshes[0].verts.iter().all(|v| v.joints == [1, 0, 0, 0] && v.weights == [255, 0, 0, 0]));

        // Even with no A4/A5 skin data at all, coat fallback still binds uniformly to root.
        g.skin_bones.clear();
        g.skin_weights.clear();
        let mut gm_no_a4 = mk_model(vec![mk_mesh(coat_verts, false)], Vec::new());
        rig.bind_groom(&mut gm_no_a4, &g, Some(&coat));
        assert!(gm_no_a4.meshes[0].verts.iter().all(|v| v.joints == [1, 0, 0, 0] && v.weights == [255, 0, 0, 0]));
    }

    #[test]
    fn fur_rig_garment_scoped_lookup_ignores_closer_foreign_mesh() {
        let id = Mat4::IDENTITY.to_cols_array();
        let mk_mesh = |name: &str, verts: Vec<glb::Vertex>, skinned: bool| glb::Mesh {
            name: name.into(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let mk_model = |meshes: Vec<glb::Mesh>, joints: Vec<glb::Joint>| glb::Model {
            path: PathBuf::new(),
            meshes,
            materials: Vec::new(),
            joints,
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        // Mesh 0 (foreign body/accessory) sits 1 mm from root with joint 2;
        // Mesh 1 (the fur's own garment) sits 15 mm from root with joint 1.
        let mut foreign_v = glb::Vertex::default();
        foreign_v.pos = [0.001, 0.0, 0.0];
        foreign_v.joints = [2, 0, 0, 0];
        foreign_v.weights = [255, 0, 0, 0];
        let mut garment_v = glb::Vertex::default();
        garment_v.pos = [0.015, 0.0, 0.0];
        garment_v.joints = [1, 0, 0, 0];
        garment_v.weights = [255, 0, 0, 0];
        let m = mk_model(
            vec![
                mk_mesh("model0", vec![foreign_v], true),
                mk_mesh("model0", vec![garment_v], true),
            ],
            vec![
                glb::Joint { name: "SKEL_ROOT".into(), parent: None, local: id, ibm: id },
                glb::Joint { name: "SKEL_Pelvis".into(), parent: Some(0), local: id, ibm: id },
                glb::Joint { name: "SKEL_L_Thigh".into(), parent: Some(0), local: id, ibm: id },
            ],
        );
        let gs = GarmentSurface {
            samples: Vec::new(),
            uv_surfaces: Vec::new(),
            skin_by_hash_rage: HashMap::new(),
            rigid_xform_rage: None,
            wrap_deltas_rage: Vec::new(),
            surface_deform: None,
            mesh_range: Some(1..2),
        };
        let garments = HashMap::from([("suit_fur_test".to_string(), gs)]);
        let rig = FurRig::of_with_garments(&m, &garments).unwrap();

        let g = sixng_core::groom::Groom {
            tint_weight: 1.0,
            strands: 1,
            points_per_strand: 2,
            points: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.02]],
            w: vec![0.0; 2],
            roots: vec![],
            lengths: vec![],
            root_uv: vec![],
            bones: vec![0xdead_beef],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0]],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            curl: Default::default(),
            sim: None,
        };
        let coat = sixng_core::groom::Coat {
            k: 2,
            points: g.points.clone(),
            guides: vec![([0, 0, 0], [1.0, 0.0, 0.0])],
            normals: vec![[0.0, 0.0, 1.0]],
            variants: vec![0],
            clumps: vec![0],
            stored: 1,
        };
        let mut gm = mk_model(vec![mk_mesh("", vec![glb::Vertex::default(); 4], false)], Vec::new());
        rig.bind_groom_for(&mut gm, &g, Some(&coat), Some("suit_fur_test"));
        assert!(gm.meshes[0].verts.iter().all(|v| v.joints == [1, 0, 0, 0] && v.weights == [255, 0, 0, 0]));

        // Unscoped lookup falls back to global nearest vertex (joint 2).
        let mut gm_global = mk_model(vec![mk_mesh("", vec![glb::Vertex::default(); 4], false)], Vec::new());
        rig.bind_groom_for(&mut gm_global, &g, Some(&coat), None);
        assert!(gm_global.meshes[0].verts.iter().all(|v| v.joints == [2, 0, 0, 0] && v.weights == [255, 0, 0, 0]));
    }

    #[test]
    fn rig_by_name_appends_extra_facial_bones_and_rebinds_vertices() {
        let id = Mat4::IDENTITY.to_cols_array();
        let mut head_v = glb::Vertex::default();
        head_v.joints = [2, 3, 0, 0];
        head_v.weights = [192, 64, 0, 0];
        let mut teeth_v = glb::Vertex::default();
        teeth_v.joints = [3, 0, 0, 0];
        teeth_v.weights = [255, 0, 0, 0];
        let mk_mesh = |verts: Vec<glb::Vertex>| glb::Mesh {
            name: String::new(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned: false,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let mut m = glb::Model {
            path: PathBuf::new(),
            meshes: vec![mk_mesh(vec![head_v]), mk_mesh(vec![teeth_v])],
            materials: Vec::new(),
            joints: vec![
                glb::Joint { name: "SKEL_ROOT".into(), parent: None, local: id, ibm: id },
                glb::Joint { name: "SKEL_Head".into(), parent: Some(0), local: id, ibm: id },
            ],
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        let mk_head_joints = || {
            vec![
                glb::Joint { name: "SKEL_ROOT".into(), parent: None, local: id, ibm: id },
                glb::Joint { name: "SKEL_Head".into(), parent: Some(0), local: id, ibm: id },
                glb::Joint { name: "FACIAL_C_FacialRoot".into(), parent: Some(1), local: id, ibm: id },
                glb::Joint { name: "FACIAL_C_Jaw".into(), parent: Some(2), local: id, ibm: id },
            ]
        };
        let bound = rig_by_name(&mut m, &[(0..1, mk_head_joints()), (1..2, mk_head_joints())]);
        assert_eq!(bound, 2);
        assert_eq!(m.joints.len(), 4);
        assert_eq!(m.joints[2].name, "FACIAL_C_FacialRoot");
        assert_eq!(m.joints[2].parent, Some(1));
        assert_eq!(m.joints[3].name, "FACIAL_C_Jaw");
        assert_eq!(m.joints[3].parent, Some(2));
        // Head and teeth vertices stay bound to the appended facial bones rather than collapsing onto SKEL_Head.
        assert_eq!(m.meshes[0].verts[0].joints[0], 2);
        assert_eq!(m.meshes[0].verts[0].joints[1], 3);
        assert_eq!(m.meshes[1].verts[0].joints[0], 3);
        assert!(m.meshes[0].skinned && m.meshes[1].skinned);
    }

    #[test]
    fn hair_head_cache_reapplies_after_gpu_replacement_with_same_count_and_head() {
        let mut cache = HairHeadCache::default();
        let head = Mat4::from_translation(Vec3::new(0.0, 0.05, 0.01));
        assert!(cache.needs_apply(head, 7));
        cache.mark_applied(head, 7);
        assert!(!cache.needs_apply(head, 7));
        // Switching outfits on a shaped character uploads 7 fresh GpuModels at IDENTITY
        // with the exact same head_shape matrix; invalidation must force re-applying `head`.
        cache.invalidate();
        assert!(cache.needs_apply(head, 7));
    }

    #[test]
    fn garment_surface_deforms_groom_and_matches_udim_multi_material_uv() {
        let bh = sixng_core::meta7a::joaat("BM_Head");
        let s_yup = Mat4::from_scale(Vec3::splat(1.25));
        let c = sixng_core::hairsim::rage_to_yup_mat();
        let s_rage = c.transpose() * s_yup * c;
        let orange = Arc::new(vec![255, 128, 0, 255].repeat(4));
        let olive = Arc::new(vec![128, 128, 64, 255].repeat(4));
        // Shaped 1.25x garment surface (two materials: orange outer fur, olive inner ear)
        let mut gs = GarmentSurface {
            samples: vec![([0.0, 0.0, 1.25], [255, 60, 0]), ([0.125, 0.0, 1.25], [255, 60, 0])],
            uv_surfaces: vec![
                GarmentUvSurface {
                    w: 2,
                    h: 2,
                    rgba: orange,
                    srgb: true,
                    factor: [1.0; 3],
                    tint_mask: false,
                    verts: vec![([0.0, 0.0, 1.25], [0.25, 0.5]), ([0.125, 0.0, 1.25], [0.75, 0.5])],
                },
                GarmentUvSurface {
                    w: 2,
                    h: 2,
                    rgba: olive,
                    srgb: true,
                    factor: [1.0; 3],
                    tint_mask: false,
                    verts: vec![([0.0, 0.0, 1.251], [0.9, 0.9]), ([0.125, 0.0, 1.251], [0.1, 0.1])],
                },
            ],
            skin_by_hash_rage: HashMap::from([(bh, s_rage)]),
            rigid_xform_rage: None,
            wrap_deltas_rage: Vec::new(),
            surface_deform: None,
            mesh_range: None,
        };
        let mut g = sixng_core::groom::Groom {
            strands: 2,
            points_per_strand: 2,
            points: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.05], [0.1, 0.0, 1.0], [0.1, 0.0, 1.05]],
            w: vec![0.1; 4],
            roots: Vec::new(),
            lengths: vec![0.05; 2],
            // UDIM u in [1, 2] matching surface 0 modulo 1.0
            root_uv: vec![[1.25, 0.5], [1.75, 0.5]],
            bones: vec![bh],
            skin_bones: vec![[0, 0, 0, 0, 0, 0, 0, 0]; 2],
            skin_weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 2],
            root_box: [[0.0, 0.0, 1.0], [0.1, 0.0, 1.0]],
            group_box: None,
            tri_counts: Vec::new(),
            width: 0.0004,
            taper: [255; 16],
            tint_weight: 1.0,
            pick_steps: Vec::new(),
            seed: 0,
            length_var: [0.0; 2],
            curl: Default::default(),
            head: Vec::new(),
            corners: Vec::new(),
            clump_scale: [1.0; 2],
            styles: Vec::new(),
            clump_type: 0,
            guide_tri: Vec::new(),
            twist: Vec::new(),
            style_steps: Vec::new(),
            cull_groups: Vec::new(),
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            sim: None,
        };
        assert!(gs.deform_groom(&mut g));
        assert!((g.points[0][2] - 1.25).abs() < 1e-5);
        assert_eq!(gs.matching_uv_surface(&g), Some(0));
        let px = gs.sample_uv_surface_u8(0, [1.25, 0.5]).unwrap();
        assert!(px[0] == 255 && px[1] > 40 && px[1] < 80 && px[2] == 0);
        // Body shape fingerprint changes whenever any slider moves
        let mut big = NEUTRAL_BODY;
        big[0] = 0.6;
        assert_ne!(body_shape_hash(&NEUTRAL_BODY), body_shape_hash(&big));
        gs.skin_by_hash_rage.clear();
        assert!(!gs.deform_groom(&mut g));
    }

    #[test]
    fn pose_feet_for_heels_moves_toenails_with_feet_and_leaves_shoes_fixed() {
        let j = |name: &str, parent: Option<usize>, p: Vec3| glb::Joint {
            name: name.into(),
            parent,
            local: Mat4::IDENTITY.to_cols_array(),
            ibm: Mat4::from_translation(-p).to_cols_array(),
        };
        let mk_mesh = |verts: Vec<glb::Vertex>, skinned: bool| glb::Mesh {
            name: String::new(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let joints = vec![
            j("SKEL_L_Foot", None, Vec3::new(0.15, 0.0, 0.0)),
            j("SKEL_L_Toe0", Some(0), Vec3::new(0.15, -0.05, 0.10)),
            j("BM_L_Toe", Some(0), Vec3::new(0.15, -0.05, 0.10)),
            j("SKEL_R_Foot", None, Vec3::new(-0.15, 0.0, 0.0)),
            j("SKEL_R_Toe0", Some(3), Vec3::new(-0.15, -0.05, 0.10)),
            j("BM_R_Toe", Some(3), Vec3::new(-0.15, -0.05, 0.10)),
        ];
        let vtx = |pos: [f32; 3], ji: u16| glb::Vertex { pos, nrm: [0.0, 1.0, 0.0], joints: [ji, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() };
        // Flat foot skin at y=-0.05, z=0.05..0.14; heeled shoe sole sloped down to y=-0.11 at toes.
        let skin = mk_mesh(
            vec![
                vtx([0.15, -0.05, 0.06], 0),
                vtx([0.15, -0.05, 0.12], 1),
                vtx([-0.15, -0.05, 0.06], 3),
                vtx([-0.15, -0.05, 0.12], 4),
            ],
            true,
        );
        // Toenails weighted to BM_L_Toe / BM_R_Toe (separate non-skin mesh).
        let nails = mk_mesh(vec![vtx([0.15, -0.045, 0.13], 2), vtx([-0.15, -0.045, 0.13], 5)], true);
        // Shoe sole triangle tilted down toward -Y at +Z so pose_feet_for_heels picks deg >= 20.
        let mut shoe = mk_mesh(
            vec![
                vtx([0.13, -0.075, 0.05], 0),
                vtx([0.17, -0.075, 0.05], 0),
                vtx([0.15, -0.105, 0.13], 0),
                vtx([-0.17, -0.075, 0.05], 3),
                vtx([-0.13, -0.075, 0.05], 3),
                vtx([-0.15, -0.105, 0.13], 3),
            ],
            true,
        );
        shoe.indices = vec![0, 1, 2, 3, 4, 5];
        let orig_nail_y = nails.verts[0].pos[1];
        let orig_shoe_y = shoe.verts[2].pos[1];
        let mut m = glb::Model {
            path: PathBuf::new(),
            meshes: vec![skin, nails, shoe],
            materials: Vec::new(),
            joints,
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        let deg = pose_feet_for_heels(&mut m, &[0..1], &[2..3], &[]).expect("heel tilt solved");
        assert!(deg >= 10.0, "expected noticeable heel tilt, got {deg}");
        // Skin and toenails both moved down into the heel; shoe mesh stayed untouched.
        assert!(m.meshes[0].verts[1].pos[1] < -0.07, "skin toe={:?}", m.meshes[0].verts[1].pos);
        assert!(m.meshes[1].verts[0].pos[1] < orig_nail_y - 0.02, "toenail did not move with foot: {:?}", m.meshes[1].verts[0].pos);
        assert!((m.meshes[1].verts[0].pos[1] - m.meshes[0].verts[1].pos[1]).abs() < 0.02, "toenail detached from skin toe");
        assert!((m.meshes[2].verts[2].pos[1] - orig_shoe_y).abs() < 1e-6, "shoe mesh must stay fixed");
    }

    #[test]
    fn pose_feet_for_heels_ignores_colliding_non_foot_helper_bone_indices() {
        // Regression test (GH #794): when the first merged part is a heeled shoe
        // whose part-own foot helper bones (e.g. MH_L_Foot, MH_R_Foot) sit at
        // indices >= shared skeleton length, other parts' own helper bones at the
        // same indices (eyes FB_R_Eyeball_Roll, jacket GM_U01_*) must NOT be
        // misclassified as foot bones and rotated around the ankle.
        let j = |name: &str, parent: Option<usize>, p: Vec3| glb::Joint {
            name: name.into(),
            parent,
            local: Mat4::IDENTITY.to_cols_array(),
            ibm: Mat4::from_translation(-p).to_cols_array(),
        };
        let mk_mesh = |verts: Vec<glb::Vertex>| glb::Mesh {
            name: String::new(),
            verts,
            indices: Vec::new(),
            material: None,
            skinned: true,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let shared = || {
            vec![
                j("SKEL_Head", None, Vec3::new(0.0, 1.55, 0.0)),
                j("SKEL_L_Foot", None, Vec3::new(0.15, 0.0, 0.0)),
                j("SKEL_L_Toe0", Some(1), Vec3::new(0.15, -0.05, 0.10)),
                j("SKEL_R_Foot", None, Vec3::new(-0.15, 0.0, 0.0)),
                j("SKEL_R_Toe0", Some(3), Vec3::new(-0.15, -0.05, 0.10)),
            ]
        };
        // Shoe skeleton (part 0 -> becomes m.joints): index 5 is MH_R_Foot under SKEL_R_Foot.
        let shoe_joints = || {
            let mut v = shared();
            v.push(j("MH_R_Foot", Some(3), Vec3::new(-0.15, -0.02, 0.03)));
            v
        };
        // Eyes skeleton (part 2): index 5 is FB_R_Eyeball_Roll under SKEL_Head (same index 5!).
        let mut eye_joints = shared();
        eye_joints.push(j("FB_R_Eyeball_Roll", Some(0), Vec3::new(-0.03, 1.60, 0.09)));

        let vtx = |pos: [f32; 3], ji: u16| glb::Vertex { pos, nrm: [0.0, 1.0, 0.0], joints: [ji, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() };
        let mut shoe = mk_mesh(vec![
            vtx([0.13, -0.075, 0.05], 1),
            vtx([0.17, -0.075, 0.05], 1),
            vtx([0.15, -0.105, 0.13], 1),
            vtx([-0.17, -0.075, 0.05], 3),
            vtx([-0.13, -0.075, 0.05], 3),
            vtx([-0.15, -0.105, 0.13], 3),
        ]);
        shoe.indices = vec![0, 1, 2, 3, 4, 5];
        let skin = mk_mesh(vec![
            vtx([0.15, -0.05, 0.06], 1),
            vtx([0.15, -0.05, 0.12], 2),
            vtx([-0.15, -0.05, 0.06], 3),
            vtx([-0.15, -0.05, 0.12], 4),
        ]);
        let eye_pos = [-0.03f32, 1.60, 0.09];
        let eyes = mk_mesh(vec![vtx(eye_pos, 5)]);
        let rig_parts = vec![
            (0..1, shoe_joints(), None),
            (1..2, shared(), None),
            (2..3, eye_joints, None),
        ];
        let mut m = glb::Model {
            path: PathBuf::new(),
            meshes: vec![shoe, skin, eyes],
            materials: Vec::new(),
            joints: shoe_joints(),
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 0,
            extras: serde_json::Value::Null,
        };
        let deg = pose_feet_for_heels(&mut m, &[1..2], &[0..1], &rig_parts).expect("heel tilt solved");
        assert!(deg >= 10.0, "expected noticeable heel tilt, got {deg}");
        // Foot skin must tilt into the heel, while eyes at colliding index 5 must not move at all.
        assert!(m.meshes[1].verts[1].pos[1] < -0.07, "skin toe should move into heel");
        assert_eq!(m.meshes[2].verts[0].pos, eye_pos, "eye vertex at colliding joint index 5 must stay fixed");
    }
}

/// Tracks the last `SKEL_Head * head_shape` matrix pushed to `hair.gpu` so it
/// is skipped on idle frames, while invalidating whenever `hair.gpu` is
/// replaced or cleared (even if the new upload has the same groom count).
#[derive(Default)]
struct HairHeadCache {
    head: Option<Mat4>,
    count: usize,
}

impl HairHeadCache {
    fn invalidate(&mut self) {
        self.head = None;
        self.count = 0;
    }

    fn needs_apply(&self, head: Mat4, gpu_len: usize) -> bool {
        self.head != Some(head) || self.count != gpu_len
    }

    fn mark_applied(&mut self, head: Mat4, gpu_len: usize) {
        self.head = Some(head);
        self.count = gpu_len;
    }
}

/// Hand a finished load to the viewer, unless a newer request was made
/// meanwhile.
fn finish_load(slot: &Pending, latest: &std::sync::atomic::AtomicU64, gen: u64, r: Result<Loaded, String>) {
    let mut s = slot.lock().unwrap();
    if latest.load(std::sync::atomic::Ordering::SeqCst) == gen {
        *s = Some((gen, r));
    }
}

/// A mesh's vertices with its morph targets applied at the given weights
/// (by target name). Normals turn with the faces: each vertex's normal
/// gets the change of its face-averaged normal.
fn morph_vertices(me: &glb::Mesh, weights: &[(String, f32)]) -> Vec<glb::Vertex> {
    let mut v = me.verts.clone();
    let active: std::collections::HashMap<&str, f32> = weights
        .iter()
        .filter(|e| e.1.abs() > 1e-5)
        .map(|e| (e.0.as_str(), e.1))
        .collect();
    if active.is_empty() {
        return v;
    }
    let mut any = false;
    for (name, d) in &me.morphs {
        let Some(&w) = active.get(name.as_str()) else { continue };
        any = true;
        for (x, d) in v.iter_mut().zip(d) {
            for k in 0..3 {
                x.pos[k] += w * d[k];
            }
        }
    }
    if !any {
        return v;
    }
    let normals = |vs: &[glb::Vertex]| -> Vec<Vec3> {
        let mut acc = vec![Vec3::ZERO; vs.len()];
        for t in me.indices.chunks_exact(3) {
            let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
            if a.max(b).max(c) >= vs.len() {
                continue;
            }
            let (pa, pb, pc) = (Vec3::from(vs[a].pos), Vec3::from(vs[b].pos), Vec3::from(vs[c].pos));
            let n = (pb - pa).cross(pc - pa);
            for i in [a, b, c] {
                acc[i] += n;
            }
        }
        acc.into_iter().map(|n| n.normalize_or_zero()).collect()
    };
    let (n0, n1) = (normals(&me.verts), normals(&v));
    for ((x, a), b) in v.iter_mut().zip(n0).zip(n1) {
        let n = (Vec3::from(x.nrm) + b - a).normalize_or_zero();
        if n != Vec3::ZERO {
            x.nrm = n.into();
        }
    }
    v
}

/// One active vehicle lamp or siren emitter in world space, consumed by
/// [`build_vehicle_lights`] to populate Model Viewer local point lights and
/// additive Gaussian coronas.
struct ActiveLampEmitter {
    /// Lamp kind from [`Lamps::kind`] (`0..=11`), or `u8::MAX` for an emergency siren.
    kind: u8,
    /// Lower-case bone name (used to deduplicate `*_glass` lens pairs).
    name: String,
    /// Posed world-space bone origin (m).
    pos: Vec3,
    /// Linear RGB emission colour × intensity.
    rgb: [f32; 3],
}

/// Turn active vehicle lamp and siren bones into Model Viewer local lights
/// (illuminating body panels and the studio floor) and Gaussian lens coronas.
fn build_vehicle_lights(
    emitters: &[ActiveLampEmitter],
    veh_ctr: Vec3,
    ground_y: f32,
) -> (Vec<crate::lights::GpuLight>, Vec<crate::lights::Glow>) {
    let mut lights = Vec::new();
    let mut glows = Vec::new();
    let mut non_glass: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for e in emitters {
        if e.kind != u8::MAX && !e.name.ends_with("_glass") {
            non_glass.insert(e.name.as_str());
        }
    }
    let mut seen: std::collections::HashSet<(&str, u8)> = std::collections::HashSet::new();
    for e in emitters {
        let peak = e.rgb[0].max(e.rgb[1]).max(e.rgb[2]);
        if peak <= 1e-4 {
            continue;
        }
        if e.kind != u8::MAX {
            let stem = e.name.strip_suffix("_glass").unwrap_or(e.name.as_str());
            if e.name.ends_with("_glass") && non_glass.contains(stem) {
                continue;
            }
            if !seen.insert((stem, e.kind)) {
                continue;
            }
        }
        let horiz = Vec3::new(e.pos.x - veh_ctr.x, 0.0, e.pos.z - veh_ctr.z);
        let out = horiz.normalize_or_zero();
        // RAGE/glTF vehicle front is -Z and rear is +Z, so signum(z - ctr.z)
        // points cleanly forward for front lamps and backward for rear lamps.
        let fwd_z = if (e.pos.z - veh_ctr.z).abs() > 0.15 {
            (e.pos.z - veh_ctr.z).signum()
        } else {
            -1.0
        };
        let fwd = Vec3::new(0.0, 0.0, fwd_z);
        let scale = |k: f32, fe: f32| [e.rgb[0] * k, e.rgb[1] * k, e.rgb[2] * k, fe];
        let push_light = |lights: &mut Vec<crate::lights::GpuLight>, p: Vec3, range: f32, k: f32, fe: f32| {
            lights.push(crate::lights::GpuLight {
                pos_range: [p.x, p.y, p.z, range],
                col_fe: scale(k, fe),
            });
        };
        let push_glow = |glows: &mut Vec<crate::lights::Glow>, p: Vec3, w: f32| {
            glows.push(crate::lights::Glow {
                pos: [p.x, p.y, p.z, w],
                col: [e.rgb[0], e.rgb[1], e.rgb[2], 1.0],
            });
        };

        match e.kind {
            // Headlight (0) & high beam (1): outer lens corona + near bumper fill + forward road beam pool.
            0 | 1 => {
                let high = e.kind == 1;
                push_glow(&mut glows, e.pos + out * 0.10 + fwd * 0.04, if high { 0.32 } else { 0.22 });
                push_light(&mut lights, e.pos + out * 0.22 + fwd * 0.14, 4.5, if high { 1.2 } else { 0.85 }, 2.4);
                let beam_p = Vec3::new(e.pos.x + out.x * 0.35, ground_y + 0.75, e.pos.z + fwd_z * 2.6);
                push_light(&mut lights, beam_p, if high { 10.0 } else { 7.5 }, if high { 2.2 } else { 1.45 }, 2.0);
            }
            // Daytime running lights (2).
            2 => {
                push_glow(&mut glows, e.pos + out * 0.08 + fwd * 0.03, 0.12);
                push_light(&mut lights, e.pos + out * 0.18 + fwd * 0.08, 3.0, 0.45, 2.5);
            }
            // Fog / auxiliary / search / landing lights (9): low wide ground pool.
            9 => {
                push_glow(&mut glows, e.pos + out * 0.09 + fwd * 0.03, 0.16);
                let pool_p = Vec3::new(e.pos.x + out.x * 0.25, ground_y + 0.50, e.pos.z + fwd_z * 1.45);
                push_light(&mut lights, pool_p, 5.2, 0.90, 2.2);
            }
            // Taillight (3) & brake (4): red lens corona + tight rear bumper/asphalt glow.
            3 | 4 => {
                let brake = e.kind == 4;
                push_glow(&mut glows, e.pos + out * 0.08 + fwd * 0.03, if brake { 0.19 } else { 0.12 });
                let rear_p = Vec3::new(
                    e.pos.x + out.x * 0.20,
                    e.pos.y.max(ground_y + 0.50),
                    e.pos.z + fwd_z * 0.45,
                );
                push_light(&mut lights, rear_p, if brake { 4.4 } else { 3.6 }, if brake { 0.85 } else { 0.55 }, 2.4);
            }
            // Reversing lights (5): crisp white rear floor pool.
            5 => {
                push_glow(&mut glows, e.pos + out * 0.08 + fwd * 0.03, 0.16);
                let rev_p = Vec3::new(e.pos.x + out.x * 0.20, ground_y + 0.60, e.pos.z + fwd_z * 1.15);
                push_light(&mut lights, rev_p, 5.0, 1.0, 2.2);
            }
            // Left / right indicators (6, 7): blinking amber corona + fender/ground wash.
            6 | 7 => {
                push_glow(&mut glows, e.pos + out * 0.09, 0.16);
                push_light(&mut lights, e.pos + out * 0.24, 3.8, 0.80, 2.4);
            }
            // Interior / dashboard / footwell / boot (8): soft cabin fill, no exterior corona.
            8 => {
                push_light(&mut lights, e.pos + Vec3::new(0.0, 0.12, 0.0), 2.2, 0.40, 2.8);
            }
            // License plate light (10): tight downward plate & bumper illumination.
            10 => {
                push_light(&mut lights, e.pos + out * 0.06 - Vec3::Y * 0.06, 1.6, 0.35, 2.5);
            }
            // Navigation / taxi / neon (11).
            11 => {
                push_glow(&mut glows, e.pos + out * 0.08, 0.16);
                push_light(&mut lights, e.pos + out * 0.20, 4.5, 0.90, 2.3);
            }
            // Emergency siren strobe (`u8::MAX`): bright lightbar corona + vivid roof/ground wash.
            _ => {
                push_glow(&mut glows, e.pos + out * 0.06 + Vec3::Y * 0.04, 0.28);
                push_light(&mut lights, e.pos + out * 0.22 + Vec3::Y * 0.16, 8.0, 1.8, 2.0);
            }
        }
    }
    (lights, glows)
}

#[cfg(test)]
mod vehicle_lamp_tests {
    use super::{build_vehicle_lights, ActiveLampEmitter, Lamps, FINISHES};
    use glam::Vec3;

    #[test]
    fn retail_lamp_bones_classify_and_exclude_housings() {
        let all = Lamps::parse("head,high,day,fog,tail,brake,reverse,left,right,interior,nav");
        assert!(all.fog && all.interior && all.nav);
        // Retail bones including Rockstar's `breaklight` typo, `foglight`, `dashglow`/`dials`,
        // `platelight`, `mirrorindicator`, `bootlight`, and `navlight`.
        assert_eq!(all.kind("foglight_lf"), Some(9));
        assert_eq!(all.kind("foglight_rf_glass"), Some(9));
        assert_eq!(all.kind("breaklight_lr_glass"), Some(4));
        assert_eq!(all.kind("reverselight_l"), Some(5));
        assert_eq!(all.kind("mirrorindicator_l"), Some(6));
        assert_eq!(all.kind("indicatorglass_r"), Some(7));
        assert_eq!(all.kind("dashglow"), Some(8));
        assert_eq!(all.kind("dials"), Some(8));
        assert_eq!(all.kind("bootlight_m_glass"), Some(8));
        assert_eq!(all.kind("platelight"), Some(10));
        assert_eq!(all.kind("navlight_l"), Some(11));
        assert_eq!(all.kind("navlight_r"), Some(11));
        // Housing / mount bones must never light up.
        assert_eq!(all.kind("headlightcase_lf"), None);
        assert_eq!(all.kind("foglightcase_rf"), None);
        assert_eq!(all.kind("taillightcase_l"), None);
        assert_eq!(all.kind("auxlightbase_1"), None);
        // Platelight emits warm white (not red taillight), and port/starboard navlights emit red/green.
        let pl = all.light("platelight", 0.0).unwrap();
        assert!(pl[0] > 0.8 && pl[1] > 0.8 && pl[2] > 0.7, "platelight={pl:?}");
        let port = all.light("navlight_l", 0.0).unwrap();
        let stbd = all.light("navlight_r", 0.0).unwrap();
        assert!(port[0] > 0.9 && port[1] < 0.1);
        assert!(stbd[1] > 0.9 && stbd[0] < 0.1);
    }

    #[test]
    fn vehicle_lights_dedup_glass_project_beams_and_emit_sirens() {
        assert_eq!(FINISHES[5], "chameleon");
        assert_eq!(FINISHES[6], "satin");
        let ctr = Vec3::new(0.0, 0.7, 0.0);
        let emitters = vec![
            ActiveLampEmitter { kind: 0, name: "headlight_l".into(), pos: Vec3::new(-0.7, 0.75, -2.1), rgb: [1.0, 0.95, 0.85] },
            ActiveLampEmitter { kind: 0, name: "headlight_l_glass".into(), pos: Vec3::new(-0.7, 0.75, -2.12), rgb: [0.7, 0.66, 0.6] },
            ActiveLampEmitter { kind: 4, name: "brakelight_r_glass".into(), pos: Vec3::new(0.7, 0.8, 2.2), rgb: [1.2, 0.04, 0.02] },
            ActiveLampEmitter { kind: 8, name: "dashglow".into(), pos: Vec3::new(-0.3, 1.0, -0.4), rgb: [0.85, 0.95, 1.0] },
            ActiveLampEmitter { kind: u8::MAX, name: "siren1".into(), pos: Vec3::new(-0.35, 1.65, 0.0), rgb: [0.05, 0.25, 1.2] },
        ];
        let (lights, glows) = build_vehicle_lights(&emitters, ctr, 0.0);
        // headlight_l_glass must be deduplicated against headlight_l:
        // expected glows = headlight_l (1) + brakelight_r_glass (1, no bulb bone) + siren1 (1) = 3 (no glow for dashglow).
        assert_eq!(glows.len(), 3, "glows={glows:?}");
        // expected lights = headlight_l (near + forward beam = 2) + brakelight_r_glass (1) + dashglow (1) + siren1 (1) = 5.
        assert_eq!(lights.len(), 5, "lights={lights:?}");
        // Forward headlight beam pool projects ahead along -Z well past the bumper (-2.1).
        assert!(lights[1].pos_range[2] < -4.0, "beam_z={}", lights[1].pos_range[2]);
        // Brake light projects behind along +Z past the rear bumper (+2.2).
        assert!(lights[2].pos_range[2] > 2.5, "brake_z={}", lights[2].pos_range[2]);
        // Siren light carries dominant blue channel on roof.
        assert!(lights[4].col_fe[2] > lights[4].col_fe[0] * 10.0);
    }

    #[test]
    fn lighting_presets_reference_valid_retail_weathers_and_apply_cleanly() {
        use super::{ModelView, LIGHTING_PRESETS};
        assert_eq!(LIGHTING_PRESETS.len(), 6);
        for p in LIGHTING_PRESETS {
            assert!((0.0..=24.0).contains(&p.tod), "tod out of range for {}", p.label);
            assert!((0.0..=1.5).contains(&p.bloom), "bloom out of range for {}", p.label);
            assert!((0.0..=1.0).contains(&p.wet), "wet out of range for {}", p.label);
            if !p.weather.is_empty() {
                assert!(
                    sixng_core::daylight::WEATHERS.iter().any(|w| w.0 == p.weather),
                    "preset {} references unknown retail weather '{}'",
                    p.label,
                    p.weather
                );
                assert!(p.game_sky, "retail timecycle preset {} should enable game_sky", p.label);
            }
        }
        let mut mv = ModelView::new("", "");
        let night = LIGHTING_PRESETS.iter().find(|p| p.label == "Night").unwrap();
        mv.apply_lighting_preset(night);
        assert_eq!(mv.weather, "clear");
        assert!(mv.game_sky);
        assert!((mv.tod - 22.5).abs() < 1e-4);
        assert!((mv.look.bloom - 0.65).abs() < 1e-4);
        assert!((mv.look.wet - 0.15).abs() < 1e-4);

        let studio = LIGHTING_PRESETS.iter().find(|p| p.label == "Studio").unwrap();
        mv.apply_lighting_preset(studio);
        assert!(mv.weather.is_empty());
        assert!(!mv.game_sky);
        assert!((mv.look.bloom - 0.35).abs() < 1e-4);
    }

    #[test]
    fn facial_hair_bind_tracks_morphed_eyelid_and_prefers_outward_surface() {
        use super::{morph_vertices, FacialHairBind};
        let mk_v = |pos: [f32; 3], nrm: [f32; 3], tan: [f32; 4]| crate::glb::Vertex {
            pos,
            nrm,
            tan,
            uv0: [0.0, 0.0],
            uv1: [0.0, 0.0],
            col: [255; 4],
            joints: [0; 4],
            weights: [0; 4],
            tint: [255; 4],
            zone: [0; 4],
            uv23: [0; 4],
        };
        // Two triangles stacked 1.5 mm apart at Z = 0:
        // tri 0 (outer eyelid): normal +Z, at Z = 0.0015; moves -0.01 in Y and pitches downward when closed.
        // tri 1 (inner socket): normal -Z, at Z = 0.0000 (closer to root at Z = 0.0005, but back-facing!).
        let verts = vec![
            // outer eyelid (CCW from +Z)
            mk_v([0.0, 0.0, 0.0015], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]),
            mk_v([0.02, 0.0, 0.0015], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]),
            mk_v([0.0, 0.02, 0.0015], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]),
            // inner eyelid socket (CW from +Z -> normal -Z), static
            mk_v([0.0, 0.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0, 1.0]),
            mk_v([0.0, 0.02, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0, 1.0]),
            mk_v([0.02, 0.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0, 1.0]),
        ];
        // Eyelid close: shift outer triangle down -10 mm in Y and tilt top edge forward (+Z) by +10 mm
        // (rotating the triangle's normal downward around +X).
        let delta = vec![
            [0.0, -0.01, 0.0],
            [0.0, -0.01, 0.0],
            [0.0, -0.01 - 0.02 + 0.0, 0.02], // top vertex rotates 90 deg forward: (0,0.02,0.0015) -> (0,-0.01,0.0215)
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ];
        let head = crate::glb::Mesh {
            name: "head_test_full".into(),
            verts,
            indices: vec![0, 1, 2, 3, 4, 5],
            material: Some(0),
            skinned: false,
            has_tangents: true,
            uv_sets: 1,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: vec![("face_020_l_eyelid_close".into(), delta)],
        };
        // One eyelash strand (k=2 points, 4 ribbon vertices) rooted at (0.005, 0.005, 0.0005),
        // growing outward in +Z to (0.005, 0.005, 0.0105) with ribbon width encoded in tan[3] = 2.5.
        let strand = vec![
            mk_v([0.005, 0.005, 0.0005], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 2.5]),
            mk_v([0.005, 0.005, 0.0005], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0, -2.5]),
            mk_v([0.005, 0.005, 0.0105], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 2.5]),
            mk_v([0.005, 0.005, 0.0105], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0, -2.5]),
        ];
        let mut bind = FacialHairBind::build(0, &head, glam::Mat4::IDENTITY, strand, 4).expect("bind built");
        // Must pick outward-facing outer eyelid (tri 0) rather than closer back-facing socket (tri 1).
        assert_eq!(bind.strands[0].0, [0, 1, 2]);

        let morphed = morph_vertices(&head, &[("face_020_l_eyelid_close".into(), 1.0)]);
        let out = bind.apply(&morphed);
        // Root must follow outer eyelid downward by ~10 mm, and tip (+Z) must pitch downward (-Y)!
        assert!(out[0].pos[1] < -0.004, "eyelash root should move down with eyelid, got {:?}", out[0].pos);
        assert!(out[2].pos[1] < out[0].pos[1] - 0.008, "eyelash tip should rotate downward with eyelid, got root={:?} tip={:?}", out[0].pos, out[2].pos);
        // Ribbon width encoding in tan.w must be preserved verbatim.
        assert_eq!(out[0].tan[3], 2.5);
        assert_eq!(out[1].tan[3], -2.5);
    }

    #[test]
    fn apply_pose_uses_all_eight_influences() {
        use glam::{Mat4, Vec3};
        let id = Mat4::IDENTITY.to_cols_array();
        // 6 joints: bones 0..4 stay at identity, bone 4 translates +0.10 in Z,
        // bone 5 scales 2x in X/Y/Z.
        let joints = vec![
            crate::glb::Joint { name: "b0".into(), parent: None, local: id, ibm: id },
            crate::glb::Joint { name: "b1".into(), parent: Some(0), local: id, ibm: id },
            crate::glb::Joint { name: "b2".into(), parent: Some(0), local: id, ibm: id },
            crate::glb::Joint { name: "b3".into(), parent: Some(0), local: id, ibm: id },
            crate::glb::Joint {
                name: "b4".into(),
                parent: Some(0),
                local: Mat4::from_translation(Vec3::new(0.0, 0.0, 0.10)).to_cols_array(),
                ibm: id,
            },
            crate::glb::Joint {
                name: "b5".into(),
                parent: Some(0),
                local: Mat4::from_scale(Vec3::splat(2.0)).to_cols_array(),
                ibm: id,
            },
        ];
        // Vertex at (0, 0, 0.10): 50% on bones 0..3 (total 128), 25% on b4 (64), 25% on b5 (64).
        // Exact 8-bone LBS z = 0.50*0.10 + 0.25*(0.10 + 0.10) + 0.25*(2.0*0.10) = 0.150.
        // 4-bone truncation would leave it stuck at 0.100 (50 mm error!).
        let v = crate::glb::Vertex {
            pos: [0.0, 0.0, 0.10],
            nrm: [0.0, 0.0, 1.0],
            joints: [0, 1, 2, 3],
            weights: [32, 32, 32, 32],
            ..Default::default()
        };
        let mut m = crate::glb::Model {
            path: std::path::PathBuf::new(),
            meshes: vec![crate::glb::Mesh {
                name: "eight_bone_mesh".into(),
                verts: vec![v],
                indices: vec![],
                material: None,
                skinned: true,
                has_tangents: false,
                uv_sets: 0,
                centre: [0.0; 3],
                strand_lod: None,
                region2: Vec::new(),
                morphs: Vec::new(),
            }],
            materials: Vec::new(),
            joints,
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 1,
            extras: serde_json::Value::Null,
        };
        let skin2 = vec![crate::glb::ExtraSkin {
            joints1: vec![[4, 5, 0, 0]],
            weights1: vec![[64, 64, 0, 0]],
        }];
        let moved = super::apply_pose(&mut m, &skin2);
        assert!(moved, "apply_pose should detect motion from joints1/weights1");
        assert!((m.meshes[0].verts[0].pos[2] - 0.15).abs() < 1e-5, "got {:?}", m.meshes[0].verts[0].pos);
    }

    #[test]
    fn rig_character_merges_eight_influences_onto_shared_skeleton() {
        let id = glam::Mat4::IDENTITY.to_cols_array();
        // Shared skeleton of 400 joints plus 2 part-own helper joints (400, 401) parented to joint 10.
        let mut pj: Vec<crate::glb::Joint> = (0..400)
            .map(|i| crate::glb::Joint {
                name: format!("SKEL_{i}"),
                parent: (i > 0).then_some(0),
                local: id,
                ibm: id,
            })
            .collect();
        pj.push(crate::glb::Joint { name: "GM_Helper_A".into(), parent: Some(10), local: id, ibm: id });
        pj.push(crate::glb::Joint { name: "GM_Helper_B".into(), parent: Some(10), local: id, ibm: id });
        // Vertex has 4 shared bones in slots 0..3 (total 160) plus 2 helpers under joint 10 in slots 4..5 (48 + 47 = 95).
        // Merging all 8 onto the shared skeleton should combine GM_Helper_A + GM_Helper_B into joint 10 (weight 95 -> top slot!).
        let v = crate::glb::Vertex {
            pos: [0.0, 0.0, 0.0],
            nrm: [0.0, 0.0, 1.0],
            joints: [1, 2, 3, 4],
            weights: [60, 45, 35, 20],
            ..Default::default()
        };
        let mut m = crate::glb::Model {
            path: std::path::PathBuf::new(),
            meshes: vec![crate::glb::Mesh {
                name: "garment".into(),
                verts: vec![v],
                indices: vec![],
                material: None,
                skinned: true,
                has_tangents: false,
                uv_sets: 0,
                centre: [0.0; 3],
                strand_lod: None,
                region2: Vec::new(),
                morphs: Vec::new(),
            }],
            materials: Vec::new(),
            joints: Vec::new(),
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 1,
            extras: serde_json::Value::Null,
        };
        let shared_only: Vec<crate::glb::Joint> = pj[..400]
            .iter()
            .map(|j| crate::glb::Joint { name: j.name.clone(), parent: j.parent, local: j.local, ibm: j.ibm })
            .collect();
        let parts = vec![(0..0, shared_only, None), (0..1, pj, None)];
        let parts_skin2 = vec![
            Vec::new(),
            vec![crate::glb::ExtraSkin {
                joints1: vec![[400, 401, 0, 0]],
                weights1: vec![[48, 47, 0, 0]],
            }],
        ];
        assert!(super::rig_character(&mut m, &parts, &parts_skin2, &[]));
        let out = m.meshes[0].verts[0];
        assert_eq!(out.joints[0], 10, "merged helper weight (95) must become top shared bone, got {:?}", out.joints);
        assert_eq!(out.weights.iter().map(|&w| w as u32).sum::<u32>(), 255);
        assert!(out.weights[0] > out.weights[1], "weights should be sorted descending: {:?}", out.weights);
    }

    #[test]
    fn rig_character_preserves_parented_helpers_and_falls_back_only_for_root_orphans() {
        let id = glam::Mat4::IDENTITY.to_cols_array();
        let make_shared = || -> Vec<crate::glb::Joint> {
            (0..400)
                .map(|i| crate::glb::Joint {
                    name: format!("SKEL_{i}"),
                    parent: (i > 0).then_some(0),
                    local: id,
                    ibm: id,
                })
                .collect()
        };
        let make_mesh = |name: &str, verts: Vec<crate::glb::Vertex>| crate::glb::Mesh {
            name: name.into(),
            verts,
            indices: vec![],
            material: None,
            skinned: true,
            has_tangents: false,
            uv_sets: 0,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };

        // Mesh 0: body skin (e.g., neck=20, thigh=30) sitting right next to accessory/garment vertices.
        let body_verts = vec![
            crate::glb::Vertex { pos: [0.0, 1.55, 0.0], nrm: [0.0, 0.0, 1.0], joints: [20, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() },
            crate::glb::Vertex { pos: [0.0, 0.85, 0.0], nrm: [0.0, 0.0, 1.0], joints: [30, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() },
        ];

        // Part 1 (eyewear/garment): joint 400 parented to head (50), joint 401 parented to pelvis (1),
        // and joint 402 genuinely root-orphaned (parent = root 0).
        let mut pj = make_shared();
        pj.push(crate::glb::Joint { name: "PH_EyewearSide".into(), parent: Some(50), local: id, ibm: id });
        pj.push(crate::glb::Joint { name: "GM_Pelvis_CB".into(), parent: Some(1), local: id, ibm: id });
        pj.push(crate::glb::Joint { name: "GM_Orphan_Root".into(), parent: Some(0), local: id, ibm: id });

        let garment_verts = vec![
            // Temple vertex 5 cm from neck skin (joint 20), skinned 100% to PH_EyewearSide -> head (50).
            crate::glb::Vertex { pos: [0.0, 1.60, 0.0], nrm: [0.0, 0.0, 1.0], joints: [400, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() },
            // Pelvis/belt vertex 3 cm from thigh skin (joint 30), skinned 100% to GM_Pelvis_CB -> pelvis (1).
            crate::glb::Vertex { pos: [0.0, 0.88, 0.0], nrm: [0.0, 0.0, 1.0], joints: [401, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() },
            // Root-orphaned helper vertex 3 cm from thigh skin (joint 30) -> must fall back to joint 30.
            crate::glb::Vertex { pos: [0.0, 0.88, 0.0], nrm: [0.0, 0.0, 1.0], joints: [402, 0, 0, 0], weights: [255, 0, 0, 0], ..Default::default() },
        ];

        let mut m = crate::glb::Model {
            path: std::path::PathBuf::new(),
            meshes: vec![make_mesh("body_skin", body_verts), make_mesh("garment", garment_verts)],
            materials: Vec::new(),
            joints: Vec::new(),
            images: Vec::new(),
            bbox: [[0.0; 3]; 2],
            triangles: 0,
            vertices: 5,
            extras: serde_json::Value::Null,
        };
        let parts = vec![(0..1, make_shared(), None), (1..2, pj, None)];
        let parts_skin2 = vec![Vec::new(), Vec::new()];
        let skin_meshes = vec![0..1];

        assert!(super::rig_character(&mut m, &parts, &parts_skin2, &skin_meshes));
        let out = &m.meshes[1].verts;
        assert_eq!(out[0].joints[0], 50, "parented eyewear helper must keep head ancestor (50), not neck skin (20)");
        assert_eq!(out[1].joints[0], 1, "parented pelvis/tail helper must keep pelvis ancestor (1), not thigh skin (30)");
        assert_eq!(out[2].joints[0], 30, "root-orphaned helper (sj == 0) must still fall back to nearest skin bone (30)");
    }

    #[test]
    fn garment_fur_fallback_params_are_camera_facing_rough_fur() {
        // Zero groom width -> 0.36 mm default width, camera-facing ramped lighting (lit = 2.0, thick = 0.0)
        let root = super::garment_fur_fallback_params(0.0, 0.0);
        assert!((root[0] - 0.78).abs() < 1e-6);
        assert!((root[1] - 1.0).abs() < 1e-6);
        assert!((root[2] - 0.90).abs() < 1e-6);
        assert!((root[3] - 0.00036).abs() < 1e-7);
        assert!((root[4] - 2.0).abs() < 1e-6);
        assert!((root[5] - 0.0).abs() < 1e-6);
        // Tip tapers cleanly below root width while remaining positive
        let tip = super::garment_fur_fallback_params(0.0, 1.0);
        assert!(tip[3] < root[3] * 0.25 && tip[3] > 0.0);
        // Explicit groom width is respected within [0.24 mm, 0.42 mm]
        let mid = super::garment_fur_fallback_params(0.00032, 0.5);
        assert!((mid[3] - 0.00032).abs() < 1e-7);
        let clamped_hi = super::garment_fur_fallback_params(0.005, 0.0);
        assert!((clamped_hi[3] - 0.00042).abs() < 1e-7);
        let clamped_lo = super::garment_fur_fallback_params(0.00005, 0.0);
        assert!((clamped_lo[3] - 0.00024).abs() < 1e-7);

        // Facial hair fallback widths clamp lashes/brows/beard to fine tapered widths
        let lash_root = super::facial_hair_fallback_params("lashes", 0.00060, 0.0).unwrap();
        let lash_tip = super::facial_hair_fallback_params("lashes", 0.00060, 1.0).unwrap();
        assert!((lash_root[3] - 0.00016).abs() < 1e-7);
        assert!(lash_tip[3] < lash_root[3] * 0.25);
        assert_eq!(lash_root[5], 1.0);
        assert!(super::facial_hair_fallback_params("brows", 0.0, 0.0).is_some());
        assert!(super::facial_hair_fallback_params("beard", 0.0, 0.0).is_some());
        assert!(super::facial_hair_fallback_params("hair", 0.0, 0.0).is_none());
    }

    #[test]
    fn coat_share_and_fallback_lod_scale_short_fur_and_preserve_long_hair() {
        // 10-point human hairstyle (9 segs/strand, 100k stored) stays at 90k strands (share = 0.90)
        assert!((super::coat_share(1.0, 100_000, 900_000) - 0.90).abs() < 1e-5);
        // Multi-groom short clothing fur (730k stored, ~1.2 segs/strand = 876k segs) gets 360k strands
        let fur_share = super::coat_share(1.0, 730_000, 876_000);
        assert!((fur_share - (360_000.0 / 730_000.0)).abs() < 1e-5, "fur_share={fur_share}");
        // Short animal coat (365k stored, 1 seg/strand) gets nearly full coat (360k / 365k)
        let cat_share = super::coat_share(1.0, 365_000, 365_000);
        assert!((cat_share - (360_000.0 / 365_000.0)).abs() < 1e-5);
        // Density scales proportionally
        assert!((super::coat_share(0.5, 100_000, 900_000) - 0.45).abs() < 1e-5);

        // Fallback StrandLod carries stored/built counts and version 1 rule for non-TOC garment fur
        let coat = sixng_core::groom::Coat {
            k: 2,
            points: Vec::new(),
            guides: vec![([0, 0, 0], [1.0, 0.0, 0.0]); 12_000],
            normals: Vec::new(),
            variants: Vec::new(),
            clumps: Vec::new(),
            stored: 100_000,
        };
        let l = super::garment_fur_fallback_lod(0.0, &coat);
        assert_eq!(l.version, 1);
        assert_eq!(l.strands, 12_000);
        assert_eq!(l.stored, 100_000);
        assert!((l.target - 1.5).abs() < 1e-6);
        assert!(l.t > 0.00028 && l.t < 0.00036, "unexpected mean thickness t={}", l.t);
    }

    #[test]
    fn lens_transmission_prefers_large_area_lens_over_high_poly_nose_pads() {
        let mk_vert = |pos: [f32; 3], sub: u8| crate::glb::Vertex {
            pos,
            col: [255, sub * 4 + 2, 255, 255],
            ..Default::default()
        };
        let mut verts = Vec::new();
        let mut indices = Vec::new();
        // Sub 5: one large flat lens quad (4 verts, 2 tris, area = 0.05 * 0.03 = 0.0015 m^2)
        let lens_base = verts.len() as u32;
        verts.push(mk_vert([0.0, 0.0, 0.0], 5));
        verts.push(mk_vert([0.05, 0.0, 0.0], 5));
        verts.push(mk_vert([0.05, 0.03, 0.0], 5));
        verts.push(mk_vert([0.0, 0.03, 0.0], 5));
        indices.extend_from_slice(&[lens_base, lens_base + 1, lens_base + 2, lens_base, lens_base + 2, lens_base + 3]);

        // Sub 7: 40 tiny curved nose-pad triangles (120 verts >> 4 verts, total area = 40 * 0.5e-6 = 0.00002 m^2)
        for i in 0..40u32 {
            let b = verts.len() as u32;
            let x = (i as f32) * 0.0001;
            verts.push(mk_vert([x, 0.0, 0.0], 7));
            verts.push(mk_vert([x + 0.001, 0.0, 0.0], 7));
            verts.push(mk_vert([x, 0.001, 0.0], 7));
            indices.extend_from_slice(&[b, b + 1, b + 2]);
        }

        let mesh = crate::glb::Mesh {
            name: "shades_lens".into(),
            verts,
            indices,
            material: Some(1),
            skinned: false,
            has_tangents: false,
            uv_sets: 2,
            centre: [0.0; 3],
            strand_lod: None,
            region2: Vec::new(),
            morphs: Vec::new(),
        };
        let tx = |profile: u32, abs: [f32; 3]| sixng_core::matlib::Transmission {
            absorption: abs,
            absorption_albedo: 0.0,
            scattering: [0.0; 3],
            scattering_albedo: 0.0,
            thickness: 0.002,
            thickness_mask: 0.0,
            path_cap: 0.01,
            anisotropy: 0.0,
            back_front: -1.0,
            alpha_divisor: 1.0,
            opaque_from: 1.0,
            profile,
        };
        // Even when both sub 5 and sub 7 have active profiles, large-area lens (sub 5) wins over dense nose pads (sub 7)
        let meshes = [mesh];
        let (picked_sub, picked_rec) = super::pick_lens_transmission_sub(&meshes, 1, |s| match s {
            5 => Some(tx(0x1111_2222, [3.0, 2.5, 2.0])),
            7 => Some(tx(0x3333_4444, [0.1, 0.1, 0.1])),
            _ => None,
        })
        .expect("should pick lens sub");
        assert_eq!(picked_sub, 5);
        assert_eq!(picked_rec.profile, 0x1111_2222);

        // And when nose pads have default/no profile (0), lens still wins
        let (picked_sub2, _) = super::pick_lens_transmission_sub(&meshes, 1, |s| match s {
            5 => Some(tx(0x1111_2222, [3.0, 2.5, 2.0])),
            7 => Some(tx(0, [0.0; 3])),
            _ => None,
        })
        .expect("should pick active lens sub");
        assert_eq!(picked_sub2, 5);
    }

    #[test]
    fn variant_cache_key_distinguishes_styling_channels() {
        assert_eq!(super::variant_cache_key(&[], (&[], 0), &[], None), None);
        let k_skin_a = super::variant_cache_key(&[(0xaaaa, 0)], (&[], 0), &[], None).unwrap();
        let k_skin_b = super::variant_cache_key(&[(0xbbbb, 0)], (&[], 0), &[], None).unwrap();
        let k_tint = super::variant_cache_key(&[(0xaaaa, 0)], (&[], 0), &[], Some((0x1234, [0, 0, 0]))).unwrap();
        let k_tint2 = super::variant_cache_key(&[(0xaaaa, 0)], (&[], 0), &[], Some((0x1234, [1, 0, 0]))).unwrap();
        let k_remap = super::variant_cache_key(&[], (&[], 0), &[(0x1111, 0x2222)], None).unwrap();
        let k_deco = super::variant_cache_key(&[], (&[0x9999], 0), &[], None).unwrap();
        assert_ne!(k_skin_a, k_skin_b);
        assert_ne!(k_skin_a, k_tint);
        assert_ne!(k_tint, k_tint2);
        assert_ne!(k_skin_a, k_remap);
        assert_ne!(k_skin_a, k_deco);
        // Deterministic on repeat calls
        assert_eq!(k_tint, super::variant_cache_key(&[(0xaaaa, 0)], (&[], 0), &[], Some((0x1234, [0, 0, 0]))).unwrap());
    }

    #[test]
    fn split_variant_and_stepper_ui_render_headlessly() {
        assert_eq!(super::split_variant("packs.rpf@1234#variant=2"), ("packs.rpf@1234", Some(1)));
        assert_eq!(super::split_variant("packs.rpf@1234#variant=0"), ("packs.rpf@1234#variant=0", None));
        assert_eq!(super::split_variant("packs.rpf@1234"), ("packs.rpf@1234", None));

        let vset = sixng_core::pedlook::DrawableVariantSet {
            variants: vec![sixng_core::pedlook::DrawableVariant {
                part: sixng_core::pedlook::LookPart {
                    slot: "badge".into(),
                    drawable: "badge_f_000_full".into(),
                    item: "1".into(),
                    strands: false,
                    guid: None,
                    tint: None,
                    colour: None,
                    colour_tag: None,
                    hair_preset: None,
                    hair_colour_set: None,
                    material_map_preset: None,
                    layer_set: None,
                    preset_colours: vec![],
                    preset: None,
                    tex_remap: vec![],
                    skins: vec![("aaaa111122223333".into(), "0".into())],
                    decorations: vec![],
                    skin_tone: None,
                    skin_overlays: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    found_by: "test",
                    category: None,
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    hair_state: None,
                    skin_from: None,
                    state_guids: vec![],
                },
                users: vec![sixng_core::pedlook::DrawableVariantUser {
                    ped: "cs_officer".into(),
                    display: Some("Officer".into()),
                    named: true,
                    outfits: vec!["Outfit 1".into()],
                }],
                summary: "skin aaaa1111…".into(),
                label: "Officer (cs_officer) (outfit 1) · skin aaaa1111…".into(),
            }],
            scanned_resources: 1,
            total_resources: 1,
        };
        let ctx = eframe::egui::Context::default();
        let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            eframe::egui::CentralPanel::default().show(ui, |ui| {
                assert!(super::standalone_variant_stepper_ui(ui, "badge_f_000_full", &vset, None).is_none());
                assert!(super::standalone_variant_stepper_ui(ui, "badge_f_000_full", &vset, Some(0)).is_none());
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn side_panels_preserve_resized_widths_and_bound_model_json_and_long_variations() {
        use eframe::egui;

        assert_eq!(super::side_panel_max_width(1280.0), 560.0);
        assert_eq!(super::side_panel_max_width(800.0), 360.0);
        assert_eq!(super::side_panel_max_width(400.0), 240.0);

        let huge_val = serde_json::json!({ "blob": "a".repeat(300 * 1024) });
        let capped = super::format_model_json_preview(&huge_val);
        assert!(capped.ends_with("truncated; open model.json on disk for full output)"));
        assert!(capped.len() < 270 * 1024);

        let long_json = super::format_model_json_preview(&serde_json::json!({
            "looks": ["f".repeat(4096)],
            "name": "very_long_model_entry_name_for_layout_stress_test"
        }));
        let long_label = format!("{} (outfits 1, 2, 3, 4) +99 peds", "character_long_name_".repeat(12));
        let long_summary = format!("skin {} · preset {} · deco {}", "aaaa".repeat(16), "bbbb".repeat(16), "cccc".repeat(16));
        let vset = sixng_core::pedlook::DrawableVariantSet {
            variants: vec![sixng_core::pedlook::DrawableVariant {
                part: sixng_core::pedlook::LookPart {
                    slot: "top".into(),
                    drawable: "shirt_test_full".into(),
                    item: "1".into(),
                    strands: false,
                    guid: None,
                    tint: None,
                    colour: None,
                    colour_tag: None,
                    hair_preset: None,
                    hair_colour_set: None,
                    material_map_preset: None,
                    layer_set: None,
                    preset_colours: vec![],
                    preset: None,
                    tex_remap: vec![],
                    skins: vec![],
                    decorations: vec![],
                    skin_tone: None,
                    skin_overlays: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    found_by: "test",
                    category: None,
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    hair_state: None,
                    skin_from: None,
                    state_guids: vec![],
                },
                users: vec![],
                summary: long_summary,
                label: long_label,
            }],
            scanned_resources: 1,
            total_resources: 1,
        };

        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let mut search = String::new();
        let mut f1 = false;
        let mut f2 = false;
        let mut f3 = false;

        let run_frame = |ctx: &egui::Context,
                         search: &mut String,
                         f1: &mut bool,
                         f2: &mut bool,
                         f3: &mut bool|
         -> (f32, f32, f32) {
            let mut left_w = 0.0;
            let mut right_w = 0.0;
            let mut vp_w = 0.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let panel_max = super::side_panel_max_width(ui.available_width());
                    let lr = egui::Panel::left("test_model_picker")
                        .resizable(true)
                        .default_size(300.0)
                        .size_range(200.0..=panel_max)
                        .show(ui, |ui| {
                            let w = ui.available_width();
                            ui.set_min_width(w);
                            ui.set_max_width(w);
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let _ = ui.small_button("✖");
                                    let sw = ui.available_width().max(60.0);
                                    let sh = ui.spacing().interact_size.y;
                                    let _ = ui.add_sized(
                                        [sw, sh],
                                        egui::TextEdit::singleline(search).hint_text("search names / ids"),
                                    );
                                });
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(f1, "★ favourites only");
                                ui.checkbox(f2, "raw names");
                                ui.checkbox(f3, "hide LOD copies");
                            });
                            egui::ScrollArea::vertical()
                                .id_salt("test_picker_list")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let _ = ui.add(egui::Button::new("☆").small().frame(false));
                                        let _ = ui.add(
                                            egui::Button::selectable(
                                                false,
                                                "very_long_model_name_".repeat(10),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                        });
                    left_w = lr.response.rect.width();

                    let rr = egui::Panel::right("test_model_side")
                        .resizable(true)
                        .default_size(330.0)
                        .size_range(200.0..=panel_max)
                        .show(ui, |ui| {
                            let w = ui.available_width();
                            ui.set_min_width(w);
                            ui.set_max_width(w);
                            egui::ScrollArea::both()
                                .id_salt("test_model_side_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_max_width(w);
                                    let _ = super::standalone_variant_stepper_ui(
                                        ui,
                                        "shirt_test_full",
                                        &vset,
                                        Some(0),
                                    );
                                    super::model_json_viewer_ui(ui, &long_json);
                                });
                        });
                    right_w = rr.response.rect.width();
                    vp_w = ui.available_width();
                });
            });
            out.textures_delta.clear();
            (left_w, right_w, vp_w)
        };

        // 1. Initial layout: both panels stay rock-steady across 10 frames; 4096-char model.json & long variation do NOT collapse viewport.
        for frame in 0..10 {
            let last = run_frame(&ctx, &mut search, &mut f1, &mut f2, &mut f3);
            assert!(
                (last.0 - 300.0).abs() <= 0.5,
                "left drifted on default frame {frame}: {}",
                last.0
            );
            assert!(
                (last.1 - 330.0).abs() <= 0.5,
                "right drifted on default frame {frame}: {}",
                last.1
            );
            assert!(last.2 > 550.0, "viewport squeezed on frame {frame}: {}", last.2);
        }

        // 2. Simulating wider dragged panel widths: must persist cleanly across 10 frames (no creep or snap-back).
        let set_panel_width = |ctx: &egui::Context, id_str: &str, left_side: bool, width: f32| {
            let id = egui::Id::new(id_str);
            let rect = if left_side {
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 800.0))
            } else {
                egui::Rect::from_min_size(egui::pos2(1280.0 - width, 0.0), egui::vec2(width, 800.0))
            };
            ctx.data_mut(|d| {
                d.insert_persisted(id, egui::containers::panel::PanelState { outer_rect: rect });
            });
        };
        set_panel_width(&ctx, "test_model_picker", true, 420.0);
        set_panel_width(&ctx, "test_model_side", false, 450.0);
        for frame in 0..10 {
            let last = run_frame(&ctx, &mut search, &mut f1, &mut f2, &mut f3);
            assert!(
                (last.0 - 420.0).abs() <= 0.5,
                "left panel crept/snapped from 420 on frame {frame}: {}",
                last.0
            );
            assert!(
                (last.1 - 450.0).abs() <= 0.5,
                "right panel snapped from 450 on frame {frame}: {}",
                last.1
            );
            assert!(last.2 > 350.0, "viewport too narrow after resize on frame {frame}: {}", last.2);
        }

        // 3. Simulating narrower dragged panel widths even with long variation & 4096-char model.json open.
        set_panel_width(&ctx, "test_model_picker", true, 230.0);
        set_panel_width(&ctx, "test_model_side", false, 240.0);
        for frame in 0..10 {
            let last = run_frame(&ctx, &mut search, &mut f1, &mut f2, &mut f3);
            assert!(
                (last.0 - 230.0).abs() <= 0.5,
                "left panel resisted narrowing to 230 on frame {frame}: {}",
                last.0
            );
            assert!(
                (last.1 - 240.0).abs() <= 0.5,
                "right panel resisted narrowing to 240 on frame {frame}: {}",
                last.1
            );
        }
    }

    #[test]
    fn loaded_is_ped_piece_distinguishes_standalone_ped_from_outfits_animals_and_props() {
        let mk_joint = |name: &str| crate::glb::Joint {
            name: name.into(),
            parent: None,
            local: glam::Mat4::IDENTITY.to_cols_array(),
            ibm: glam::Mat4::IDENTITY.to_cols_array(),
        };
        let mk_loaded = |source: &str, base: &str, joints: Vec<crate::glb::Joint>, look: bool| super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::from("model.glb"),
                meshes: Vec::new(),
                materials: Vec::new(),
                joints,
                images: Vec::new(),
                bbox: [[0.0; 3], [1.0; 3]],
                triangles: 0,
                vertices: 0,
                extras: serde_json::json!({}),
            },
            lods: vec![std::path::PathBuf::from("model.glb")],
            lod: 0,
            out_root: std::path::PathBuf::from("."),
            source: source.into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: base.into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: look.then(super::LookInfo::default),
            standalone_hair: Vec::new(),
            hair_bounds: None,
        };

        let shirt = mk_loaded(
            "packs.rpf@1234 sample_fr1_000_tshirt_full",
            "packs.rpf@1234",
            vec![mk_joint("SKEL_ROOT"), mk_joint("SKEL_Spine2")],
            false,
        );
        assert!(shirt.is_ped_piece());
        assert!(shirt.takes_clips());

        let head = mk_loaded(
            "packs.rpf@2345 sample_mr1_000_head_full",
            "packs.rpf@2345",
            vec![mk_joint("SKEL_ROOT"), mk_joint("SKEL_Head")],
            false,
        );
        assert!(head.is_ped_piece());
        assert!(head.takes_clips());

        let outfit = mk_loaded(
            "sample_ped (outfit, 4 parts)",
            "packs.rpf#outfit:sample_ped",
            vec![mk_joint("SKEL_ROOT"), mk_joint("SKEL_Head")],
            true,
        );
        assert!(!outfit.is_ped_piece());

        let animal = mk_loaded(
            "packs.rpf@3456 crr_sample_m_01_body_000",
            "packs.rpf@3456",
            vec![mk_joint("SKEL_ROOT"), mk_joint("SKEL_Head")],
            false,
        );
        assert!(!animal.is_ped_piece());

        let prop = mk_loaded(
            "levels.rpf@4567 prop_chair_01",
            "levels.rpf@4567",
            vec![mk_joint("root_bone")],
            false,
        );
        assert!(!prop.is_ped_piece());
        assert!(!prop.takes_clips());
    }

    #[test]
    fn standalone_ped_current_export_forwards_rig_variant_and_body_shape() {
        let mut mv = super::ModelView::new("", "/work_dir");
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::from("model.glb"),
                meshes: Vec::new(),
                materials: Vec::new(),
                joints: vec![crate::glb::Joint {
                    name: "SKEL_ROOT".into(),
                    parent: None,
                    local: glam::Mat4::IDENTITY.to_cols_array(),
                    ibm: glam::Mat4::IDENTITY.to_cols_array(),
                }],
                images: Vec::new(),
                bbox: [[0.0; 3], [1.0; 3]],
                triangles: 0,
                vertices: 0,
                extras: serde_json::json!({}),
            },
            lods: vec![std::path::PathBuf::from("model.glb")],
            lod: 0,
            out_root: std::path::PathBuf::from("."),
            source: "packs.rpf@9999 sample_fr1_000_tshirt_full".into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: "packs.rpf@9999".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: Default::default(),
            look: None,
            standalone_hair: Vec::new(),
            hair_bounds: None,
        });

        // Default native + neutral + no variant: none of --rig / --variant / --body-shape are emitted.
        let (_, base_args) = mv.current_export("/out_dir", false).expect("standalone export args");
        assert!(!base_args.iter().any(|a| a == "--rig" || a == "--variant" || a == "--body-shape"));

        // Non-native rig + variant pick + non-neutral body shape: all three forward cleanly.
        mv.export_rig_mode = sixng_core::outfit::RigMode::BakedHelpers;
        mv.drawable_variant_pick = Some(1); // 0-based index 1 => 1-based --variant 2
        mv.body_shape_shown[0] = 0.5;
        let (_, args) = mv.current_export("/out_dir", false).expect("standalone export args");
        assert!(args.windows(2).any(|w| w == ["--rig", "helpers"]), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--variant", "2"]), "args={args:?}");
        assert!(
            args.windows(2).any(|w| w[0] == "--body-shape" && w[1].contains("=0.5")),
            "args={args:?}"
        );

        // Unrelated non-ped prop never receives --rig, --variant, or --body-shape.
        let prop_extra = mv.extract_extra_args("levels.rpf@4567", "prop_bench_01");
        assert!(prop_extra.is_empty(), "prop_extra={prop_extra:?}");
    }

    #[test]
    fn standalone_fur_garment_surface_key_and_export_args() {
        let shape_a = super::NEUTRAL_BODY;
        let mut shape_b = super::NEUTRAL_BODY;
        shape_b[0] = 0.6;
        let mut skins_red = std::collections::HashMap::new();
        skins_red.insert(
            "garment_fur_demo_full".to_string(),
            super::GarmentSurface {
                samples: vec![([0.0, 0.0, 1.0], [220, 40, 20])],
                uv_surfaces: Vec::new(),
                skin_by_hash_rage: std::collections::HashMap::new(),
                rigid_xform_rage: None,
                wrap_deltas_rage: Vec::new(),
                surface_deform: None,
                mesh_range: Some(0..1),
            },
        );
        let mut skins_blue = std::collections::HashMap::new();
        skins_blue.insert(
            "garment_fur_demo_full".to_string(),
            super::GarmentSurface {
                samples: vec![([0.0, 0.0, 1.0], [20, 40, 220])],
                uv_surfaces: Vec::new(),
                skin_by_hash_rage: std::collections::HashMap::new(),
                rigid_xform_rage: None,
                wrap_deltas_rage: Vec::new(),
                surface_deform: None,
                mesh_range: Some(0..1),
            },
        );
        let k_default = super::garment_surface_key(&shape_a, None, &skins_red);
        let k_var1 = super::garment_surface_key(&shape_a, Some("Variation 1"), &skins_red);
        let k_var1_blue = super::garment_surface_key(&shape_a, Some("Variation 1"), &skins_blue);
        let k_shaped = super::garment_surface_key(&shape_b, Some("Variation 1"), &skins_red);
        assert_ne!(k_default, k_var1, "variant label change must invalidate fur cache");
        assert_ne!(k_var1, k_var1_blue, "garment albedo change must invalidate fur cache");
        assert_ne!(k_var1, k_shaped, "body shape change must invalidate fur cache");

        // Standalone clothing-with-fur forwards --hair, --hair-abc, --hair-ribbons,
        // and strand budget flags alongside --rig, --variant, and --body-shape.
        let mut mv = super::ModelView::new("", "/work_dir");
        mv.loaded = Some(super::Loaded {
            model: crate::glb::Model {
                path: std::path::PathBuf::from("model.glb"),
                meshes: Vec::new(),
                materials: Vec::new(),
                joints: vec![crate::glb::Joint {
                    name: "SKEL_ROOT".into(),
                    parent: None,
                    local: glam::Mat4::IDENTITY.to_cols_array(),
                    ibm: glam::Mat4::IDENTITY.to_cols_array(),
                }],
                images: Vec::new(),
                bbox: [[0.0; 3], [1.0; 3]],
                triangles: 0,
                vertices: 0,
                extras: serde_json::json!({}),
            },
            lods: vec![std::path::PathBuf::from("model.glb")],
            lod: 0,
            out_root: std::path::PathBuf::from("."),
            source: "packs.rpf@aaaa sample_mr1_000_furcoat_full".into(),
            info: serde_json::json!({}),
            parts: Vec::new(),
            selected: Vec::new(),
            base: "packs.rpf@aaaa".into(),
            fur: None,
            fur_skin: Default::default(),
            garment_skins: std::sync::Arc::new(skins_red),
            look: None,
            standalone_hair: vec![super::HairPick {
                slot: "top".into(),
                placeholder: "sample_mr1_000_furcoat_full".into(),
                confidence: 1.0,
                exact: true,
                grooms: vec![0x12340010],
                off_head: 0,
                shown: true,
                colour: None,
                tone: None,
                mat_map_preset: None,
                garment_fur: true,
            }],
            hair_bounds: None,
        });
        assert!(!mv.loaded.as_ref().unwrap().is_outfit());
        assert!(mv.loaded.as_ref().unwrap().is_ped_piece());
        assert!(mv.loaded.as_ref().unwrap().has_garment_fur());

        mv.hair.show = true;
        mv.hair.selected = vec![0x12340010];
        mv.export_hair_abc = true;
        mv.hair.export_ribbons = true;
        mv.hair.export_ribbon_width_mm = 1.5;
        mv.hair.density = 0.5;
        mv.hair.export_max_strands = 8000;
        mv.hair.export_points = 5;
        mv.hair.export_no_guides = true;
        mv.export_rig_mode = sixng_core::outfit::RigMode::BakedHelpers;
        mv.drawable_variant_pick = Some(0);

        let (_, args) = mv.current_export("/out_dir", false).expect("standalone fur export args");
        assert!(args.iter().any(|a| a == "--hair"), "args={args:?}");
        assert!(args.iter().any(|a| a == "--hair-abc"), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--hair-ribbons", "1.50"]), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--hair-density", "0.500"]), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--hair-max", "8000"]), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--hair-points", "5"]), "args={args:?}");
        assert!(args.iter().any(|a| a == "--hair-no-guides"), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--rig", "helpers"]), "args={args:?}");
        assert!(args.windows(2).any(|w| w == ["--variant", "1"]), "args={args:?}");

        // Hiding hair suppresses --hair* flags on export.
        mv.hair.show = false;
        let (_, hidden_args) = mv.current_export("/out_dir", false).expect("hidden fur export args");
        assert!(!hidden_args.iter().any(|a| a.starts_with("--hair")), "hidden_args={hidden_args:?}");
    }
}
