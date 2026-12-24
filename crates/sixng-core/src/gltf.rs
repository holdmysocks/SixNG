//! Minimal binary glTF (GLB) writer.
//!
//! `mesh_glb` writes triangle meshes (POSITION, NORMAL, TEXCOORD_n, u32
//! indices). `points_glb` writes point clouds, used as a fallback when a
//! mesh blob has no index buffer.
//!
//! RAGE is Z-up; glTF is Y-up, so every position and normal is converted
//! with (x, y, z) -> (x, z, -y). UVs are written as stored (top-left
//! origin, same convention as glTF).
use serde_json::{json, Value};

pub struct PointPrim {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
}

/// One triangle primitive (one geometry), in RAGE space.
#[derive(Clone)]
pub struct TriPrim {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    /// Tangents (x, y, z, w) in RAGE space, written as TANGENT.
    pub tangents: Option<Vec<[f32; 4]>>,
    /// UV sets in order (TEXCOORD_0, TEXCOORD_1, ...).
    pub uvs: Vec<Vec<[f32; 2]>>,
    /// Raw RGBA8 stream, written as the custom attribute `_COLOR0`
    /// (meaning unverified, so not COLOR_0).
    pub colors: Option<Vec<[u8; 4]>>,
    /// Second raw RGBA8 stream (mesh stream 12), written as `_COLOR1`. On
    /// vehicle bodies one of its bytes is the sticker zone of the vertex.
    pub colors1: Option<Vec<[u8; 4]>>,
    /// Raw mesh stream 13, written as `_REGION`. On people its first byte is
    /// the region of the vertex (1 to 255) that the hide masks of clothes
    /// address (`wardrobe::Part::hides`). On body skins the second byte is a
    /// region in a second layer that both halves share (the waist strip);
    /// the other bytes are 0.
    pub regions: Option<Vec<[u8; 4]>>,
    /// Per-vertex colour (linear RGBA8) written as COLOR_0, which glTF
    /// multiplies into the base colour: the model's tint palette entry.
    pub tint: Option<Vec<[u8; 4]>>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
    /// Per-vertex skin joints (skeleton bone indices) and u8 weights
    /// (sum 255), written as JOINTS_0 / WEIGHTS_0 when a skeleton is given.
    pub joints: Option<Vec<[u16; 4]>>,
    pub weights: Option<Vec<[u8; 4]>>,
    /// Influences 5-8, written as JOINTS_1 / WEIGHTS_1. The 8 weights
    /// together sum to 255.
    pub joints1: Option<Vec<[u16; 4]>>,
    pub weights1: Option<Vec<[u8; 4]>>,
    /// Morph targets (glTF `targets`, Blender shape keys): name and one
    /// position offset per vertex, RAGE space. Names go to the mesh's
    /// `extras.targetNames`.
    pub morphs: Vec<(String, Vec<[f32; 3]>)>,
}

/// A skeleton joint: name, parent index, bind pose (bone -> model,
/// column-major 4x4, RAGE Z-up).
pub struct Joint {
    pub name: String,
    pub parent: Option<usize>,
    pub bind: [f32; 16],
    /// Rest pose (bone -> model, Z-up) when it differs from the bind pose,
    /// e.g. a body shape applied to the shared ped skeleton. The node
    /// transforms use it; the inverse bind matrices still use `bind`.
    pub pose: Option<[f32; 16]>,
}

/// Joint property an animation channel drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimPath {
    Translation,
    Rotation,
    Scale,
}

/// Keyframes of one joint property, in RAGE space (Z-up) and relative to
/// the parent joint: translation / scale (x, y, z, unused), rotation
/// quaternion (x, y, z, w). Times in seconds, ascending.
pub struct AnimChannel {
    pub joint: usize,
    pub path: AnimPath,
    pub times: Vec<f32>,
    pub values: Vec<[f32; 4]>,
}

/// Keyframes of one primitive's morph-target weights (`target.path = "weights"`).
/// `weights` is flat row-major: `times.len() * morph_count` floats (keyframe `f`,
/// target `k` at `f * morph_count + k`).
pub struct MorphChannel {
    pub group: usize,
    pub prim: usize,
    pub times: Vec<f32>,
    pub weights: Vec<f32>,
}

/// A glTF animation over the skeleton joints and/or mesh morph targets.
pub struct Animation {
    pub name: String,
    pub channels: Vec<AnimChannel>,
    pub morph_channels: Vec<MorphChannel>,
}

/// Canonicalize `-0.0` to `+0.0` so bit-level float comparisons treat both zeroes identically.
#[inline]
fn f32_bits_canon(x: f32) -> u32 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// Losslessly weld exact-attribute duplicate vertices (e.g., RAGE 64-vertex GPU
/// meshlet boundary copies and internal cull-patch `_REGION` splits that share
/// identical position, normal, tangent, all UV sets, colours, skin influences,
/// and every morph-target delta).
///
/// Returns `Cow::Borrowed(p)` with zero allocation when no exact duplicates
/// exist. True UV, normal, tangent, skin, colour, or morph-target seams are
/// preserved bit-for-bit; internal `_REGION` patch IDs are intentionally not
/// treated as topological seam breakers so character heads and body meshes do
/// not stay shattered into hundreds of disconnected islands inside continuous
/// UV regions.
pub fn weld_exact_duplicates(p: &TriPrim) -> std::borrow::Cow<'_, TriPrim> {
    let n = p.positions.len();
    if n < 2 || p.indices.is_empty() {
        return std::borrow::Cow::Borrowed(p);
    }

    let normals = p.normals.as_deref().filter(|v| v.len() == n);
    let tangents = p.tangents.as_deref().filter(|v| v.len() == n);
    let colors = p.colors.as_deref().filter(|v| v.len() == n);
    let colors1 = p.colors1.as_deref().filter(|v| v.len() == n);
    let regions = p.regions.as_deref().filter(|v| v.len() == n);
    let tint = p.tint.as_deref().filter(|v| v.len() == n);
    let joints = p.joints.as_deref().filter(|v| v.len() == n);
    let weights = p.weights.as_deref().filter(|v| v.len() == n);
    let joints1 = p.joints1.as_deref().filter(|v| v.len() == n);
    let weights1 = p.weights1.as_deref().filter(|v| v.len() == n);
    let uv0 = p.uvs.first().filter(|v| v.len() == n).map(|v| v.as_slice());

    #[derive(Hash, PartialEq, Eq)]
    struct FastKey {
        pos: [u32; 3],
        nrm: [u32; 3],
        uv0: [u32; 2],
    }

    let same_full = |a: usize, b: usize| -> bool {
        if let Some(t) = tangents {
            let (ta, tb) = (t[a], t[b]);
            if (0..4).any(|k| f32_bits_canon(ta[k]) != f32_bits_canon(tb[k])) {
                return false;
            }
        }
        for uv in p.uvs.iter().skip(1) {
            if uv.len() == n {
                let (ua, ub) = (uv[a], uv[b]);
                if f32_bits_canon(ua[0]) != f32_bits_canon(ub[0]) || f32_bits_canon(ua[1]) != f32_bits_canon(ub[1]) {
                    return false;
                }
            }
        }
        if colors.is_some_and(|c| c[a] != c[b])
            || colors1.is_some_and(|c| c[a] != c[b])
            || tint.is_some_and(|c| c[a] != c[b])
            || joints.is_some_and(|j| j[a] != j[b])
            || weights.is_some_and(|w| w[a] != w[b])
            || joints1.is_some_and(|j| j[a] != j[b])
            || weights1.is_some_and(|w| w[a] != w[b])
        {
            return false;
        }
        for (_, deltas) in &p.morphs {
            if deltas.len() == n {
                let (da, db) = (deltas[a], deltas[b]);
                if (0..3).any(|k| f32_bits_canon(da[k]) != f32_bits_canon(db[k])) {
                    return false;
                }
            }
        }
        true
    };

    let mut buckets: std::collections::HashMap<FastKey, Vec<(usize, u32)>> = std::collections::HashMap::with_capacity(n);
    let mut remap: Vec<u32> = Vec::with_capacity(n);
    let mut kept: Vec<usize> = Vec::with_capacity(n);
    let mut any_welded = false;

    for i in 0..n {
        let pos = p.positions[i];
        let nrm = normals.map_or([0.0; 3], |ns| ns[i]);
        let u0 = uv0.map_or([0.0; 2], |u| u[i]);
        let key = FastKey {
            pos: [f32_bits_canon(pos[0]), f32_bits_canon(pos[1]), f32_bits_canon(pos[2])],
            nrm: [f32_bits_canon(nrm[0]), f32_bits_canon(nrm[1]), f32_bits_canon(nrm[2])],
            uv0: [f32_bits_canon(u0[0]), f32_bits_canon(u0[1])],
        };
        let list = buckets.entry(key).or_default();
        if let Some(&(_, new_idx)) = list.iter().find(|&&(orig_idx, _)| same_full(orig_idx, i)) {
            remap.push(new_idx);
            any_welded = true;
        } else {
            let new_idx = kept.len() as u32;
            list.push((i, new_idx));
            kept.push(i);
            remap.push(new_idx);
        }
    }

    if !any_welded {
        return std::borrow::Cow::Borrowed(p);
    }

    let compact = |src: &[[f32; 3]]| -> Vec<[f32; 3]> { kept.iter().map(|&i| src[i]).collect() };
    let out = TriPrim {
        name: p.name.clone(),
        positions: compact(&p.positions),
        normals: normals.map(compact).or_else(|| p.normals.clone()),
        tangents: tangents.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.tangents.clone()),
        uvs: p
            .uvs
            .iter()
            .map(|u| if u.len() == n { kept.iter().map(|&i| u[i]).collect() } else { u.clone() })
            .collect(),
        colors: colors.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.colors.clone()),
        colors1: colors1.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.colors1.clone()),
        regions: regions.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.regions.clone()),
        tint: tint.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.tint.clone()),
        indices: p.indices.iter().map(|&idx| remap.get(idx as usize).copied().unwrap_or(idx)).collect(),
        material: p.material,
        joints: joints.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.joints.clone()),
        weights: weights.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.weights.clone()),
        joints1: joints1.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.joints1.clone()),
        weights1: weights1.map(|s| kept.iter().map(|&i| s[i]).collect()).or_else(|| p.weights1.clone()),
        morphs: p
            .morphs
            .iter()
            .map(|(nm, d)| (nm.clone(), if d.len() == n { compact(d) } else { d.clone() }))
            .collect(),
    };
    std::borrow::Cow::Owned(out)
}

/// Extra choices for `mesh_glb_with`.
#[derive(Default)]
pub struct GlbOptions<'a> {
    /// Animations of the skeleton joints. Joint nodes are written as TRS
    /// when there are any (glTF animates TRS nodes only).
    pub animations: &'a [Animation],
    /// Write joint nodes as translation / rotation / scale instead of a matrix.
    pub trs_joints: bool,
    /// Put skinned mesh nodes at the scene root (glTF ignores their parent
    /// transforms anyway) instead of under one node per group.
    pub skinned_meshes_at_root: bool,
    /// Optional default morph-target weights (`(target_name, weight)`) written
    /// to glTF `mesh.weights` for matching target names (unset targets stay 0).
    pub morph_weights: &'a [(String, f32)],
}

/// Split an affine column-major 4x4 into translation, rotation quaternion
/// (x, y, z, w) and scale. Assumes no shear.
pub fn decompose(m: &[f32; 16]) -> ([f32; 3], [f32; 4], [f32; 3]) {
    let col = |c: usize| [m[c * 4] as f64, m[c * 4 + 1] as f64, m[c * 4 + 2] as f64];
    let len = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let (c0, c1, c2) = (col(0), col(1), col(2));
    let mut sc = [len(c0), len(c1), len(c2)];
    let det = c0[0] * (c1[1] * c2[2] - c2[1] * c1[2]) - c1[0] * (c0[1] * c2[2] - c2[1] * c0[2]) + c2[0] * (c0[1] * c1[2] - c1[1] * c0[2]);
    if det < 0.0 {
        sc[0] = -sc[0];
    }
    let r = |row: usize, c: usize| [c0, c1, c2][c][row] / if sc[c].abs() < 1e-12 { 1.0 } else { sc[c] };
    let tr = r(0, 0) + r(1, 1) + r(2, 2);
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(r(2, 1) - r(1, 2)) / s, (r(0, 2) - r(2, 0)) / s, (r(1, 0) - r(0, 1)) / s, 0.25 * s]
    } else if r(0, 0) > r(1, 1) && r(0, 0) > r(2, 2) {
        let s = (1.0 + r(0, 0) - r(1, 1) - r(2, 2)).sqrt() * 2.0;
        [0.25 * s, (r(0, 1) + r(1, 0)) / s, (r(0, 2) + r(2, 0)) / s, (r(2, 1) - r(1, 2)) / s]
    } else if r(1, 1) > r(2, 2) {
        let s = (1.0 + r(1, 1) - r(0, 0) - r(2, 2)).sqrt() * 2.0;
        [(r(0, 1) + r(1, 0)) / s, 0.25 * s, (r(1, 2) + r(2, 1)) / s, (r(0, 2) - r(2, 0)) / s]
    } else {
        let s = (1.0 + r(2, 2) - r(0, 0) - r(1, 1)).sqrt() * 2.0;
        [(r(0, 2) + r(2, 0)) / s, (r(1, 2) + r(2, 1)) / s, 0.25 * s, (r(1, 0) - r(0, 1)) / s]
    };
    let n = (q.iter().map(|x| x * x).sum::<f64>()).sqrt().max(1e-12);
    let q = [q[0] / n, q[1] / n, q[2] / n, q[3] / n];
    ([m[12], m[13], m[14]], q.map(|x| x as f32), sc.map(|x| x as f32))
}

/// A RAGE (Z-up) channel value in glTF (Y-up) space.
fn yup_value(path: AnimPath, v: [f32; 4]) -> [f32; 4] {
    match path {
        AnimPath::Translation => [v[0], v[2], -v[1], 0.0],
        // C is a proper rotation, so the quaternion's vector part turns with it
        AnimPath::Rotation => [v[0], v[2], -v[1], v[3]],
        AnimPath::Scale => [v[0], v[2], v[1], 0.0],
    }
}

/// RAGE (Z-up) -> glTF (Y-up) for a column-major 4x4: C * M * C^T with
/// C = (x, y, z) -> (x, z, -y).
pub(crate) fn yup_mat(m: &[f32; 16]) -> [f32; 16] {
    let c = [[1.0f32, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]];
    let a = |r: usize, k: usize| m[k * 4 + r];
    let mut o = [0f32; 16];
    for r in 0..3 {
        for k in 0..3 {
            let mut v = 0.0;
            for i in 0..3 {
                for j in 0..3 {
                    v += c[r][i] * a(i, j) * c[k][j];
                }
            }
            o[k * 4 + r] = v;
        }
        o[12 + r] = (0..3).map(|i| c[r][i] * a(i, 3)).sum();
    }
    o[15] = 1.0;
    o
}

/// glTF (Y-up) -> RAGE (Z-up) for a column-major 4x4: C^T * M * C with
/// C^T = (x, y, z) -> (x, -z, y). Exact inverse of [`yup_mat`].
pub(crate) fn rage_mat(m: &[f32; 16]) -> [f32; 16] {
    let ct = [[1.0f32, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]];
    let a = |r: usize, k: usize| m[k * 4 + r];
    let mut o = [0f32; 16];
    for r in 0..3 {
        for k in 0..3 {
            let mut v = 0.0;
            for i in 0..3 {
                for j in 0..3 {
                    v += ct[r][i] * a(i, j) * ct[k][j];
                }
            }
            o[k * 4 + r] = v;
        }
        o[12 + r] = (0..3).map(|i| ct[r][i] * a(i, 3)).sum();
    }
    o[15] = 1.0;
    o
}

/// Product of two column-major 4x4 matrices (a · b).
pub fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut o = [0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

/// A group of primitives under one parent node (one RAGE model).
#[derive(Clone)]
pub struct NodeGroup {
    pub name: String,
    pub prims: Vec<TriPrim>,
}

#[derive(Clone)]
pub struct Material {
    pub name: String,
    /// Relative URI of a base-colour image, if resolved.
    pub base_color_uri: Option<String>,
    /// Relative URI of a tangent-space normal map, if resolved.
    pub normal_uri: Option<String>,
    /// Extra glTF material fields (alphaMode, pbrMetallicRoughness factors), merged in.
    pub gltf: Value,
    pub extras: Value,
}

fn yup(v: [f32; 3]) -> [f32; 3] {
    [v[0], v[2], -v[1]]
}

#[derive(Default)]
struct Builder {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Builder {
    fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        while self.bin.len() % 4 != 0 {
            self.bin.push(0);
        }
        let off = self.bin.len();
        self.bin.extend_from_slice(bytes);
        let mut v = json!({"buffer": 0, "byteOffset": off, "byteLength": bytes.len()});
        if let Some(t) = target {
            v["target"] = json!(t);
        }
        self.views.push(v);
        self.views.len() - 1
    }
    /// A VEC3 float accessor stored sparse: only the non-zero elements (with
    /// their u32 indices), the rest read as zero. For morph targets, which
    /// move a small part of a mesh.
    fn vec3_sparse(&mut self, data: &[[f32; 3]]) -> usize {
        let (mut mn, mut mx) = ([0f32; 3], [0f32; 3]);
        let (mut idx, mut val) = (Vec::new(), Vec::new());
        for (i, v) in data.iter().enumerate() {
            if v.iter().all(|&x| x == 0.0) {
                continue;
            }
            idx.extend_from_slice(&(i as u32).to_le_bytes());
            for k in 0..3 {
                mn[k] = mn[k].min(v[k]);
                mx[k] = mx[k].max(v[k]);
                val.extend_from_slice(&v[k].to_le_bytes());
            }
        }
        let n = idx.len() / 4;
        let mut a = json!({"componentType": 5126, "count": data.len(), "type": "VEC3", "min": mn, "max": mx});
        if n > 0 {
            let iv = self.view(&idx, None);
            let vv = self.view(&val, None);
            a["sparse"] = json!({"count": n, "indices": {"bufferView": iv, "componentType": 5125}, "values": {"bufferView": vv}});
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }

    fn vec3(&mut self, data: &[[f32; 3]], minmax: bool) -> usize {
        let mut bytes = Vec::with_capacity(data.len() * 12);
        let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in data {
            for k in 0..3 {
                mn[k] = mn[k].min(v[k]);
                mx[k] = mx[k].max(v[k]);
                bytes.extend_from_slice(&v[k].to_le_bytes());
            }
        }
        let bv = self.view(&bytes, Some(34962));
        let mut a = json!({"bufferView": bv, "componentType": 5126, "count": data.len(), "type": "VEC3"});
        if minmax {
            a["min"] = json!(mn);
            a["max"] = json!(mx);
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }
    fn vec4(&mut self, data: &[[f32; 4]]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|v| v.iter().flat_map(|x| x.to_le_bytes())).collect();
        let bv = self.view(&bytes, Some(34962));
        self.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": data.len(), "type": "VEC4"}));
        self.accessors.len() - 1
    }
    fn vec2(&mut self, data: &[[f32; 2]]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|v| [v[0].to_le_bytes(), v[1].to_le_bytes()].concat()).collect();
        let bv = self.view(&bytes, Some(34962));
        self.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": data.len(), "type": "VEC2"}));
        self.accessors.len() - 1
    }
    fn rgba8(&mut self, data: &[[u8; 4]]) -> usize {
        let bytes: Vec<u8> = data.iter().flatten().copied().collect();
        let bv = self.view(&bytes, Some(34962));
        self.accessors.push(json!({"bufferView": bv, "componentType": 5121, "normalized": true, "count": data.len(), "type": "VEC4"}));
        self.accessors.len() - 1
    }
    fn scalar(&mut self, data: &[f32]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let bv = self.view(&bytes, Some(34962));
        self.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": data.len(), "type": "SCALAR"}));
        self.accessors.len() - 1
    }
    fn indices(&mut self, data: &[u32]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|i| i.to_le_bytes()).collect();
        let bv = self.view(&bytes, Some(34963));
        self.accessors.push(json!({"bufferView": bv, "componentType": 5125, "count": data.len(), "type": "SCALAR"}));
        self.accessors.len() - 1
    }
}

pub(crate) fn pack(doc: &Value, mut bin: Vec<u8>) -> Vec<u8> {
    let mut js = serde_json::to_vec(doc).unwrap();
    while js.len() % 4 != 0 {
        js.push(b' ');
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let total = 12 + 8 + js.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(js.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&js);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// Inline matching external PNG `images[].uri` entries directly into a packed
/// GLB's BIN chunk (`bufferView` + `mimeType: "image/png"`), making the GLB
/// self-contained without changing any `Material` or `GlbOptions` struct.
///
/// Repeated references to the same URI share a single `bufferView`; images
/// whose URI is not present in `blobs` are left untouched.
pub fn embed_glb_images(glb: &[u8], blobs: &[(&str, &[u8])]) -> Vec<u8> {
    if blobs.is_empty() || glb.len() < 20 || &glb[0..4] != b"glTF" {
        return glb.to_vec();
    }
    let jlen = u32::from_le_bytes([glb[12], glb[13], glb[14], glb[15]]) as usize;
    if &glb[16..20] != b"JSON" || 20 + jlen > glb.len() {
        return glb.to_vec();
    }
    let Ok(mut doc) = serde_json::from_slice::<Value>(&glb[20..20 + jlen]) else {
        return glb.to_vec();
    };
    let bin_hdr = 20 + jlen;
    let mut bin: Vec<u8> = if bin_hdr + 8 <= glb.len() && &glb[bin_hdr + 4..bin_hdr + 8] == b"BIN\0" {
        let blen = u32::from_le_bytes([glb[bin_hdr], glb[bin_hdr + 1], glb[bin_hdr + 2], glb[bin_hdr + 3]]) as usize;
        let end = (bin_hdr + 8 + blen).min(glb.len());
        glb[bin_hdr + 8..end].to_vec()
    } else {
        Vec::new()
    };
    let Some(img_count) = doc.get("images").and_then(|v| v.as_array()).map(Vec::len) else {
        return glb.to_vec();
    };
    let blob_map: std::collections::HashMap<&str, &[u8]> = blobs.iter().copied().collect();
    let mut uri_to_bv: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut changed = false;

    for i in 0..img_count {
        let uri_opt = doc["images"][i]["uri"].as_str().map(str::to_string);
        let Some(uri) = uri_opt else { continue };
        let Some(&png) = blob_map.get(uri.as_str()) else { continue };
        let bv_idx = if let Some(&existing) = uri_to_bv.get(&uri) {
            existing
        } else {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            let off = bin.len();
            bin.extend_from_slice(png);
            let bvs = doc
                .as_object_mut()
                .expect("glTF root is object")
                .entry("bufferViews")
                .or_insert_with(|| json!([]));
            let arr = bvs.as_array_mut().expect("bufferViews is array");
            let idx = arr.len();
            arr.push(json!({"buffer": 0, "byteOffset": off, "byteLength": png.len()}));
            uri_to_bv.insert(uri.clone(), idx);
            idx
        };
        if let Some(obj) = doc["images"][i].as_object_mut() {
            obj.remove("uri");
            obj.insert("bufferView".into(), json!(bv_idx));
            obj.insert("mimeType".into(), json!("image/png"));
            obj.entry("name").or_insert_with(|| json!(uri));
            changed = true;
        }
    }
    if !changed {
        return glb.to_vec();
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let bufs = doc
        .as_object_mut()
        .expect("glTF root is object")
        .entry("buffers")
        .or_insert_with(|| json!([{}]));
    if let Some(arr) = bufs.as_array_mut() {
        if arr.is_empty() {
            arr.push(json!({"byteLength": bin.len()}));
        } else {
            arr[0]["byteLength"] = json!(bin.len());
        }
    }
    pack(&doc, bin)
}

/// Build a triangle-mesh GLB: a root node, one child node per group, and
/// one node + mesh per primitive under it. Materials are double-sided.
pub fn mesh_glb(name: &str, groups: &[NodeGroup], materials: &[Material], skeleton: &[Joint], extras: Value) -> Vec<u8> {
    mesh_glb_with(name, groups, materials, skeleton, extras, &GlbOptions::default())
}

/// `mesh_glb` with animations and node layout options.
pub fn mesh_glb_with(name: &str, groups: &[NodeGroup], materials: &[Material], skeleton: &[Joint], extras: Value, opt: &GlbOptions) -> Vec<u8> {
    let mut b = Builder::default();
    let trs = opt.trs_joints || !opt.animations.is_empty();
    let mut nodes: Vec<Value> = Vec::new();
    // Joint nodes first (indices 0..n), local matrices from model binds.
    let binds: Vec<[f32; 16]> = skeleton.iter().map(|j| yup_mat(&j.bind)).collect();
    let poses: Vec<[f32; 16]> = skeleton.iter().map(|j| yup_mat(j.pose.as_ref().unwrap_or(&j.bind))).collect();
    for (i, j) in skeleton.iter().enumerate() {
        let local = match j.parent.filter(|&p| p < skeleton.len()) {
            Some(p) => mat_mul(&crate::drawable::affine_inverse(&poses[p]), &poses[i]),
            None => poses[i],
        };
        let children: Vec<usize> = skeleton.iter().enumerate().filter(|(_, c)| c.parent == Some(i)).map(|(k, _)| k).collect();
        let mut nd = json!({"name": j.name});
        if trs {
            let (t, r, sc) = decompose(&local);
            nd["translation"] = json!(t);
            nd["rotation"] = json!(r);
            nd["scale"] = json!(sc);
        } else {
            nd["matrix"] = json!(local);
        }
        if !children.is_empty() {
            nd["children"] = json!(children);
        }
        nodes.push(nd);
    }
    let joint_roots: Vec<usize> = skeleton.iter().enumerate().filter(|(_, j)| j.parent.map(|p| p >= skeleton.len()).unwrap_or(true)).map(|(i, _)| i).collect();
    let skin = if skeleton.is_empty() {
        None
    } else {
        let ibm: Vec<u8> = binds.iter().flat_map(|m| crate::drawable::affine_inverse(m)).flat_map(|f| f.to_le_bytes()).collect();
        let bv = b.view(&ibm, None);
        b.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": skeleton.len(), "type": "MAT4"}));
        let mut sk = json!({"name": "skeleton", "joints": (0..skeleton.len()).collect::<Vec<_>>(), "inverseBindMatrices": b.accessors.len() - 1});
        // `skeleton` must be a common root of all joints; with several joint
        // roots there is none among the joints, so it is left out.
        if joint_roots.len() == 1 {
            sk["skeleton"] = json!(joint_roots[0]);
        }
        Some(sk)
    };
    let mut meshes = Vec::new();
    let mut group_nodes = Vec::new();
    let mut scene_meshes = Vec::new();
    let mut images = Vec::new();
    let mut textures = Vec::new();
    let mats: Vec<Value> = materials
        .iter()
        .map(|m| {
            let mut pbr = json!({"metallicFactor": 0.0, "roughnessFactor": 0.8});
            if let Some(uri) = &m.base_color_uri {
                images.push(json!({"uri": uri}));
                textures.push(json!({"source": images.len() - 1}));
                // `extras.clamp`: the picture is not repeated (a sticker)
                if m.extras["clamp"] == true {
                    textures.last_mut().unwrap()["sampler"] = json!(1);
                }
                pbr["baseColorTexture"] = json!({"index": textures.len() - 1});
                // `extras.base_uv`: the picture is laid out in another UV set
                // (an upper body with its decorations, `peddeco::Space`)
                if let Some(n) = m.extras["base_uv"].as_u64().filter(|&n| n != 0) {
                    pbr["baseColorTexture"]["texCoord"] = json!(n);
                }
            }
            let mut mat = json!({"name": m.name, "doubleSided": true, "pbrMetallicRoughness": pbr, "extras": m.extras});
            if let Some(uri) = &m.normal_uri {
                images.push(json!({"uri": uri}));
                textures.push(json!({"source": images.len() - 1}));
                if m.extras["clamp"] == true {
                    textures.last_mut().unwrap()["sampler"] = json!(1);
                }
                mat["normalTexture"] = json!({"index": textures.len() - 1});
            }
            if let Some(o) = m.gltf.as_object() {
                for (k, v) in o {
                    if k == "pbrMetallicRoughness" {
                        if let Some(po) = v.as_object() {
                            for (pk, pv) in po {
                                mat["pbrMetallicRoughness"][pk] = pv.clone();
                            }
                        }
                    } else {
                        mat[k] = v.clone();
                    }
                }
            }
            // {"uri": …} metallic-roughness map (skin spec maps).
            if let Some(uri) = mat["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"].as_str().map(|u| u.to_string()) {
                images.push(json!({"uri": uri}));
                textures.push(json!({"source": images.len() - 1}));
                mat["pbrMetallicRoughness"]["metallicRoughnessTexture"] = json!({"index": textures.len() - 1});
            }
            // {"uri": …, "strength"} occlusion map (skin with an occlusion strength).
            if let Some(uri) = mat["occlusionTexture"]["uri"].as_str().map(|u| u.to_string()) {
                images.push(json!({"uri": uri}));
                textures.push(json!({"source": images.len() - 1}));
                let st = mat["occlusionTexture"]["strength"].clone();
                mat["occlusionTexture"] = json!({"index": textures.len() - 1, "strength": st});
            }
            // {"uri": …} textures inside KHR_materials_* extensions.
            for &(ext, key) in PBR_EXT_TEX_SLOTS {
                if let Some(uri) = mat["extensions"][ext][key]["uri"].as_str().map(|u| u.to_string()) {
                    images.push(json!({"uri": uri}));
                    textures.push(json!({"source": images.len() - 1}));
                    rewrite_ext_tex_uri(&mut mat["extensions"][ext][key], textures.len() - 1);
                }
            }
            // "emissiveTexture": "base" = light with the base-colour texture;
            // {"uri": …} = the material's own emissive map. With neither
            // texture nothing lights up (a flat white glow would be wrong).
            if let Some(uri) = mat["emissiveTexture"]["uri"].as_str().map(|u| u.to_string()) {
                images.push(json!({"uri": uri}));
                textures.push(json!({"source": images.len() - 1}));
                mat["emissiveTexture"] = json!({"index": textures.len() - 1});
            } else if mat["emissiveTexture"] == "base" {
                match mat["pbrMetallicRoughness"]["baseColorTexture"].get("index").cloned() {
                    Some(i) => mat["emissiveTexture"] = json!({"index": i}),
                    None => {
                        let o = mat.as_object_mut().unwrap();
                        o.remove("emissiveTexture");
                        o.remove("emissiveFactor");
                        if let Some(x) = o.get_mut("extensions").and_then(|x| x.as_object_mut()) {
                            x.remove("KHR_materials_emissive_strength");
                        }
                        if o.get("extensions").and_then(|x| x.as_object()).is_some_and(|x| x.is_empty()) {
                            o.remove("extensions");
                        }
                    }
                }
            }
            mat
        })
        .collect();
    let mut prim_nodes: std::collections::HashMap<(usize, usize), (usize, usize)> = Default::default();
    for (gi, g) in groups.iter().enumerate() {
        let mut children = Vec::new();
        for (pi, p_raw) in g.prims.iter().enumerate() {
            if p_raw.positions.is_empty() || p_raw.indices.is_empty() {
                continue;
            }
            let p_welded = weld_exact_duplicates(p_raw);
            let p = p_welded.as_ref();
            let pos: Vec<[f32; 3]> = p.positions.iter().map(|&v| yup(v)).collect();
            let mut attrs = json!({"POSITION": b.vec3(&pos, true)});
            if let Some(n) = &p.normals {
                let n: Vec<[f32; 3]> = n.iter().map(|&v| yup(v)).collect();
                attrs["NORMAL"] = json!(b.vec3(&n, false));
                if let Some(t) = &p.tangents {
                    let t: Vec<[f32; 4]> = t.iter().map(|v| { let y = yup([v[0], v[1], v[2]]); [y[0], y[1], y[2], v[3]] }).collect();
                    attrs["TANGENT"] = json!(b.vec4(&t));
                }
            }
            for (k, uv) in p.uvs.iter().enumerate() {
                attrs[format!("TEXCOORD_{k}")] = json!(b.vec2(uv));
            }
            if let Some(c) = &p.colors {
                attrs["_COLOR0"] = json!(b.rgba8(c));
            }
            if let Some(c) = &p.colors1 {
                attrs["_COLOR1"] = json!(b.rgba8(c));
            }
            if let Some(c) = &p.regions {
                attrs["_REGION"] = json!(b.rgba8(c));
            }
            if let Some(t) = &p.tint {
                attrs["COLOR_0"] = json!(b.rgba8(t));
            }
            let skinned = skin.is_some() && p.joints.is_some();
            if let (true, Some(js)) = (skinned, &p.joints) {
                let n = skeleton.len();
                let ws = p.weights.clone().unwrap_or_else(|| vec![[255, 0, 0, 0]; js.len()]);
                // Influences 5-8 when present (both sets together sum to 255).
                let second = match (&p.joints1, &p.weights1) {
                    (Some(j1), Some(w1)) if j1.len() == js.len() && w1.len() == js.len() => Some((j1, w1)),
                    _ => None,
                };
                let sets = if second.is_some() { 2 } else { 1 };
                let wide = js.iter().chain(second.iter().flat_map(|s| s.0.iter())).flatten().any(|&j| j > 255 && (j as usize) < n);
                let mut jb: Vec<Vec<u8>> = vec![Vec::with_capacity(js.len() * 8); sets];
                let mut wb: Vec<Vec<u8>> = vec![Vec::with_capacity(js.len() * 4); sets];
                for i in 0..js.len() {
                    let mut jj = [0u16; 8];
                    let mut ww = [0u8; 8];
                    jj[..4].copy_from_slice(&js[i]);
                    ww[..4].copy_from_slice(&ws[i]);
                    if let Some((j1, w1)) = second {
                        jj[4..].copy_from_slice(&j1[i]);
                        ww[4..].copy_from_slice(&w1[i]);
                    }
                    for k in 0..4 * sets {
                        if (jj[k] as usize) >= n {
                            jj[k] = 0;
                            ww[k] = 0;
                        }
                    }
                    // keep weights summing to 255 if an index was dropped:
                    // the remainder goes to the largest kept weight
                    let sum: u32 = ww.iter().map(|&x| x as u32).sum();
                    if sum != 255 {
                        let top = (0..4 * sets).max_by_key(|&k| ww[k]).unwrap_or(0);
                        ww[top] = (ww[top] as u32 + 255u32.saturating_sub(sum)).min(255) as u8;
                    }
                    // unused slots point at joint 0 (glTF: zero weight, joint 0)
                    for k in 0..4 * sets {
                        if ww[k] == 0 {
                            jj[k] = 0;
                        }
                    }
                    for s in 0..sets {
                        for k in 4 * s..4 * s + 4 {
                            if wide { jb[s].extend_from_slice(&jj[k].to_le_bytes()) } else { jb[s].push(jj[k] as u8) }
                            wb[s].push(ww[k]);
                        }
                    }
                }
                for s in 0..sets {
                    let bv = b.view(&jb[s], Some(34962));
                    b.accessors.push(json!({"bufferView": bv, "componentType": if wide { 5123 } else { 5121 }, "count": js.len(), "type": "VEC4"}));
                    attrs[format!("JOINTS_{s}")] = json!(b.accessors.len() - 1);
                    let bv = b.view(&wb[s], Some(34962));
                    b.accessors.push(json!({"bufferView": bv, "componentType": 5121, "normalized": true, "count": js.len(), "type": "VEC4"}));
                    attrs[format!("WEIGHTS_{s}")] = json!(b.accessors.len() - 1);
                }
            }
            let mut prim = json!({"attributes": attrs, "indices": b.indices(&p.indices), "mode": 4});
            if let Some(m) = p.material.filter(|&m| m < mats.len()) {
                prim["material"] = json!(m);
            }
            let morphs: Vec<&(String, Vec<[f32; 3]>)> = p.morphs.iter().filter(|m| m.1.len() == p.positions.len()).collect();
            let mut mesh = json!({"name": p.name, "primitives": [prim]});
            if !morphs.is_empty() {
                let targets: Vec<Value> = morphs.iter().map(|m| { let d: Vec<[f32; 3]> = m.1.iter().map(|&v| yup(v)).collect(); json!({"POSITION": b.vec3_sparse(&d)}) }).collect();
                let weights: Vec<f32> = morphs
                    .iter()
                    .map(|m| {
                        opt.morph_weights
                            .iter()
                            .rev()
                            .find(|(k, _)| crate::facegraph::morph_name_matches(k, &m.0))
                            .map_or(0.0, |(_, w)| if w.is_finite() { *w } else { 0.0 })
                    })
                    .collect();
                mesh["primitives"][0]["targets"] = json!(targets);
                mesh["weights"] = json!(weights);
                mesh["extras"] = json!({"targetNames": morphs.iter().map(|m| m.0.as_str()).collect::<Vec<_>>()});
            }
            meshes.push(mesh);
            let mut nd = json!({"name": p.name, "mesh": meshes.len() - 1});
            if skinned {
                nd["skin"] = json!(0);
            }
            nodes.push(nd);
            let node_idx = nodes.len() - 1;
            if !morphs.is_empty() {
                prim_nodes.insert((gi, pi), (node_idx, morphs.len()));
            }
            if skinned && opt.skinned_meshes_at_root {
                scene_meshes.push(node_idx);
            } else {
                children.push(node_idx);
            }
        }
        if !children.is_empty() || !opt.skinned_meshes_at_root {
            nodes.push(json!({"name": g.name, "children": children}));
            group_nodes.push(nodes.len() - 1);
        }
    }
    let mut root_children = joint_roots.clone();
    root_children.extend(group_nodes);
    nodes.push(json!({"name": name, "children": root_children}));
    let root = nodes.len() - 1;
    let mut scene_nodes = vec![root];
    scene_nodes.extend(scene_meshes);
    // Animations: one sampler per channel, time accessors shared.
    let mut anims = Vec::new();
    let mut time_acc: std::collections::HashMap<Vec<u32>, usize> = Default::default();
    for an in opt.animations {
        let mut samplers = Vec::new();
        let mut channels = Vec::new();
        for ch in an.channels.iter().filter(|c| c.joint < skeleton.len() && !c.times.is_empty() && c.times.len() == c.values.len()) {
            let key: Vec<u32> = ch.times.iter().map(|t| t.to_bits()).collect();
            let input = *time_acc.entry(key).or_insert_with(|| {
                let bytes: Vec<u8> = ch.times.iter().flat_map(|t| t.to_le_bytes()).collect();
                let bv = b.view(&bytes, None);
                let (mn, mx) = (ch.times[0], *ch.times.last().unwrap());
                b.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": ch.times.len(), "type": "SCALAR", "min": [mn], "max": [mx]}));
                b.accessors.len() - 1
            });
            let n = if ch.path == AnimPath::Rotation { 4 } else { 3 };
            let bytes: Vec<u8> = ch.values.iter().flat_map(|v| {
                let mut y = yup_value(ch.path, *v);
                if ch.path == AnimPath::Rotation {
                    let l = (y.iter().map(|x| x * x).sum::<f32>()).sqrt().max(1e-12);
                    y = y.map(|x| x / l);
                }
                y[..n].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>()
            }).collect();
            let bv = b.view(&bytes, None);
            b.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": ch.values.len(), "type": if n == 4 { "VEC4" } else { "VEC3" }}));
            samplers.push(json!({"input": input, "output": b.accessors.len() - 1, "interpolation": "LINEAR"}));
            let path = match ch.path {
                AnimPath::Translation => "translation",
                AnimPath::Rotation => "rotation",
                AnimPath::Scale => "scale",
            };
            channels.push(json!({"sampler": samplers.len() - 1, "target": {"node": ch.joint, "path": path}}));
        }
        for mc in &an.morph_channels {
            let Some(&(node_idx, morph_count)) = prim_nodes.get(&(mc.group, mc.prim)) else { continue };
            if mc.times.is_empty() || morph_count == 0 || mc.weights.len() != mc.times.len() * morph_count {
                continue;
            }
            let key: Vec<u32> = mc.times.iter().map(|t| t.to_bits()).collect();
            let input = *time_acc.entry(key).or_insert_with(|| {
                let bytes: Vec<u8> = mc.times.iter().flat_map(|t| t.to_le_bytes()).collect();
                let bv = b.view(&bytes, None);
                let (mn, mx) = (mc.times[0], *mc.times.last().unwrap());
                b.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": mc.times.len(), "type": "SCALAR", "min": [mn], "max": [mx]}));
                b.accessors.len() - 1
            });
            let bytes: Vec<u8> = mc.weights.iter().flat_map(|w| w.to_le_bytes()).collect();
            let bv = b.view(&bytes, None);
            b.accessors.push(json!({"bufferView": bv, "componentType": 5126, "count": mc.weights.len(), "type": "SCALAR"}));
            samplers.push(json!({"input": input, "output": b.accessors.len() - 1, "interpolation": "LINEAR"}));
            channels.push(json!({"sampler": samplers.len() - 1, "target": {"node": node_idx, "path": "weights"}}));
        }
        if !channels.is_empty() {
            anims.push(json!({"name": an.name, "samplers": samplers, "channels": channels}));
        }
    }
    let mut doc = json!({
        "asset": {"version": "2.0", "generator": "sixng-extractor"},
        "scene": 0,
        "scenes": [{"name": name, "nodes": scene_nodes, "extras": extras}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": mats,
        "accessors": b.accessors,
        "bufferViews": b.views,
        "buffers": [{"byteLength": b.bin.len()}],
    });
    if let Some(sk) = skin {
        doc["skins"] = json!([sk]);
    }
    let used = extensions_used(&doc["materials"]);
    if !used.is_empty() {
        doc["extensionsUsed"] = json!(used);
    }
    if !anims.is_empty() {
        doc["animations"] = json!(anims);
    }
    if !images.is_empty() {
        doc["images"] = json!(images);
        doc["textures"] = json!(textures);
        let clamped = textures.iter().any(|t| t["sampler"] == 1);
        doc["textures"] = json!(textures);
        doc["samplers"] = json!([{"wrapS": 10497, "wrapT": 10497}]);
        if clamped {
            doc["samplers"].as_array_mut().unwrap().push(json!({"wrapS": 33071, "wrapT": 33071}));
        }
        for t in doc["textures"].as_array_mut().unwrap() {
            if t["sampler"].is_null() {
                t["sampler"] = json!(0);
            }
        }
    }
    pack(&doc, b.bin)
}

/// Standard glTF 2.0 `KHR_materials_*` extension texture slots whose `{"uri": ...}`
/// entries are rewritten into embedded/referenced `images` + `textures` indices.
const PBR_EXT_TEX_SLOTS: &[(&str, &str)] = &[
    ("KHR_materials_diffuse_transmission", "diffuseTransmissionTexture"),
    ("KHR_materials_diffuse_transmission", "diffuseTransmissionColorTexture"),
    ("KHR_materials_clearcoat", "clearcoatTexture"),
    ("KHR_materials_clearcoat", "clearcoatRoughnessTexture"),
    ("KHR_materials_clearcoat", "clearcoatNormalTexture"),
    ("KHR_materials_iridescence", "iridescenceTexture"),
    ("KHR_materials_iridescence", "iridescenceThicknessTexture"),
    ("KHR_materials_anisotropy", "anisotropyTexture"),
    ("KHR_materials_sheen", "sheenColorTexture"),
    ("KHR_materials_sheen", "sheenRoughnessTexture"),
    ("KHR_materials_transmission", "transmissionTexture"),
    ("KHR_materials_specular", "specularTexture"),
    ("KHR_materials_specular", "specularColorTexture"),
];

/// Replace `"uri"` with `"index": idx` on a glTF `textureInfo` object while
/// preserving sibling fields such as `"texCoord"` or `"scale"`.
fn rewrite_ext_tex_uri(slot: &mut Value, idx: usize) {
    if let Some(obj) = slot.as_object_mut() {
        obj.remove("uri");
        obj.insert("index".into(), json!(idx));
    } else {
        *slot = json!({"index": idx});
    }
}

/// The glTF extensions the materials use (`KHR_materials_emissive_strength`),
/// sorted, for `extensionsUsed`.
fn extensions_used(materials: &Value) -> Vec<String> {
    let mut used: Vec<String> = materials.as_array().into_iter().flatten().filter_map(|m| m["extensions"].as_object()).flat_map(|x| x.keys().cloned()).collect();
    used.sort();
    used.dedup();
    used
}

/// One unique reusable static model inside an assembled multi-instance glTF scene.
pub struct SceneAsset {
    pub name: String,
    pub groups: Vec<NodeGroup>,
    pub materials: Vec<Material>,
}

/// One placed instance of a [`SceneAsset`] inside an assembled glTF scene.
pub struct SceneInstance {
    pub name: String,
    /// Index into `assets`.
    pub asset: usize,
    /// Parent group node name (e.g. `"Room_main_floor"` or `"EntitySet_bar"`).
    pub group: String,
    /// glTF Y-up translation.
    pub translation: [f32; 3],
    /// glTF Y-up unit quaternion `(x, y, z, w)`.
    pub rotation: [f32; 4],
    /// glTF Y-up scale `(sx, sy, sz)`.
    pub scale: [f32; 3],
    pub extras: Value,
}

/// Optional transform applied to the scene's root node (e.g. MLO world transform).
#[derive(Debug, Clone, Copy)]
pub struct SceneRootTransform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// Punctual light type for `KHR_lights_punctual` inside [`scene_glb_with_lights`].
#[derive(Debug, Clone, Copy)]
pub enum SceneLightKind {
    Point,
    Spot {
        /// Inner cone half-angle in radians (`0 <= inner < outer <= pi/2`).
        inner_cone_rad: f32,
        /// Outer cone half-angle in radians.
        outer_cone_rad: f32,
    },
}

/// One placed punctual light (`KHR_lights_punctual`) inside an assembled glTF scene.
#[derive(Debug, Clone)]
pub struct SceneLight {
    pub name: String,
    /// Parent group node name (e.g. `"Lights"`).
    pub group: String,
    pub kind: SceneLightKind,
    /// Linear RGB colour (`0..=1`).
    pub color: [f32; 3],
    /// Luminous intensity (candelas for point/spot).
    pub intensity: f32,
    /// Cut-off range in metres (`<= 0` omits `range`).
    pub range: f32,
    /// glTF Y-up translation.
    pub translation: [f32; 3],
    /// glTF Y-up unit quaternion `(x, y, z, w)` orienting local `-Z` along light direction.
    pub rotation: [f32; 4],
    pub extras: Value,
}

/// Compute a unit glTF quaternion `(x, y, z, w)` rotating local `-Z` (`[0, 0, -1]`)
/// onto `dir_yup`, matching the `KHR_lights_punctual` spotlight convention.
pub fn neg_z_to_dir_quat(dir_yup: [f32; 3]) -> [f32; 4] {
    let len = (dir_yup[0] * dir_yup[0] + dir_yup[1] * dir_yup[1] + dir_yup[2] * dir_yup[2]).sqrt();
    if !len.is_finite() || len < 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let d = [dir_yup[0] / len, dir_yup[1] / len, dir_yup[2] / len];
    // dot([0, 0, -1], d) = -d[2]
    let dot = -d[2];
    if dot > 0.99999 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if dot < -0.99999 {
        // 180 deg around +Y maps [0, 0, -1] -> [0, 0, +1].
        return [0.0, 1.0, 0.0, 0.0];
    }
    // cross([0, 0, -1], d) = (d[1], -d[0], 0)
    normalize_quat([d[1], -d[0], 0.0, 1.0 + dot])
}

fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !len2.is_finite() || len2 < 1e-12 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        let inv = 1.0 / len2.sqrt();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    }
}

fn clean_vec3(v: [f32; 3], fallback: f32) -> [f32; 3] {
    [
        if v[0].is_finite() { v[0] } else { fallback },
        if v[1].is_finite() { v[1] } else { fallback },
        if v[2].is_finite() { v[2] } else { fallback },
    ]
}

/// Build an assembled multi-instance glTF 2.0 GLB scene.
///
/// Each [`SceneAsset`] has its geometry and materials written once into the GLB
/// (with shared texture/image deduplication by URI), and every [`SceneInstance`]
/// references that mesh via a lightweight glTF node with its exact transform,
/// organized under named group nodes (`Room_*`, `EntitySet_*`, etc.).
pub fn scene_glb(
    name: &str,
    assets: &[SceneAsset],
    instances: &[SceneInstance],
    root_transform: Option<SceneRootTransform>,
    extras: Value,
) -> Vec<u8> {
    scene_glb_with_lights(name, assets, instances, &[], root_transform, extras)
}

/// Build an assembled multi-instance glTF 2.0 GLB scene with optional
/// `KHR_lights_punctual` light nodes.
pub fn scene_glb_with_lights(
    name: &str,
    assets: &[SceneAsset],
    instances: &[SceneInstance],
    lights: &[SceneLight],
    root_transform: Option<SceneRootTransform>,
    extras: Value,
) -> Vec<u8> {
    let mut b = Builder::default();
    let mut images: Vec<Value> = Vec::new();
    let mut textures: Vec<Value> = Vec::new();
    let mut img_cache: std::collections::HashMap<String, usize> = Default::default();
    let mut tex_cache: std::collections::HashMap<(String, bool), usize> = Default::default();

    let mut add_tex = |uri: &str, clamp: bool, images: &mut Vec<Value>, textures: &mut Vec<Value>| -> usize {
        let key = (uri.to_string(), clamp);
        if let Some(&idx) = tex_cache.get(&key) {
            return idx;
        }
        let img_idx = *img_cache.entry(uri.to_string()).or_insert_with(|| {
            images.push(json!({"uri": uri}));
            images.len() - 1
        });
        let mut t = json!({"source": img_idx});
        if clamp {
            t["sampler"] = json!(1);
        }
        textures.push(t);
        let idx = textures.len() - 1;
        tex_cache.insert(key, idx);
        idx
    };

    let mut mats: Vec<Value> = Vec::new();
    let mut meshes: Vec<Value> = Vec::new();
    // Per asset: Option<gltf mesh index>
    let mut asset_mesh: Vec<Option<usize>> = Vec::with_capacity(assets.len());

    for asset in assets {
        let mat_base = mats.len();
        for m in &asset.materials {
            let mut pbr = json!({"metallicFactor": 0.0, "roughnessFactor": 0.8});
            if let Some(uri) = &m.base_color_uri {
                let clamp = m.extras["clamp"] == true;
                let ti = add_tex(uri, clamp, &mut images, &mut textures);
                pbr["baseColorTexture"] = json!({"index": ti});
                if let Some(n) = m.extras["base_uv"].as_u64().filter(|&n| n != 0) {
                    pbr["baseColorTexture"]["texCoord"] = json!(n);
                }
            }
            let mut mat = json!({"name": m.name, "doubleSided": true, "pbrMetallicRoughness": pbr, "extras": m.extras});
            if let Some(uri) = &m.normal_uri {
                let ti = add_tex(uri, false, &mut images, &mut textures);
                mat["normalTexture"] = json!({"index": ti});
            }
            if let Some(o) = m.gltf.as_object() {
                for (k, v) in o {
                    if k == "pbrMetallicRoughness" {
                        if let Some(po) = v.as_object() {
                            for (pk, pv) in po {
                                mat["pbrMetallicRoughness"][pk] = pv.clone();
                            }
                        }
                    } else {
                        mat[k] = v.clone();
                    }
                }
            }
            if let Some(uri) = mat["pbrMetallicRoughness"]["metallicRoughnessTexture"]["uri"].as_str().map(|u| u.to_string()) {
                let ti = add_tex(&uri, false, &mut images, &mut textures);
                mat["pbrMetallicRoughness"]["metallicRoughnessTexture"] = json!({"index": ti});
            }
            if let Some(uri) = mat["occlusionTexture"]["uri"].as_str().map(|u| u.to_string()) {
                let ti = add_tex(&uri, false, &mut images, &mut textures);
                let st = mat["occlusionTexture"]["strength"].clone();
                mat["occlusionTexture"] = json!({"index": ti, "strength": st});
            }
            for &(ext, key) in PBR_EXT_TEX_SLOTS {
                if let Some(uri) = mat["extensions"][ext][key]["uri"].as_str().map(|u| u.to_string()) {
                    let ti = add_tex(&uri, false, &mut images, &mut textures);
                    rewrite_ext_tex_uri(&mut mat["extensions"][ext][key], ti);
                }
            }
            if let Some(uri) = mat["emissiveTexture"]["uri"].as_str().map(|u| u.to_string()) {
                let ti = add_tex(&uri, false, &mut images, &mut textures);
                mat["emissiveTexture"] = json!({"index": ti});
            } else if mat["emissiveTexture"] == "base" {
                match mat["pbrMetallicRoughness"]["baseColorTexture"].get("index").cloned() {
                    Some(i) => mat["emissiveTexture"] = json!({"index": i}),
                    None => {
                        let o = mat.as_object_mut().unwrap();
                        o.remove("emissiveTexture");
                        o.remove("emissiveFactor");
                        if let Some(x) = o.get_mut("extensions").and_then(|x| x.as_object_mut()) {
                            x.remove("KHR_materials_emissive_strength");
                        }
                        if o.get("extensions").and_then(|x| x.as_object()).is_some_and(|x| x.is_empty()) {
                            o.remove("extensions");
                        }
                    }
                }
            }
            mats.push(mat);
        }

        let mut prims_json: Vec<Value> = Vec::new();
        for g in &asset.groups {
            for p in &g.prims {
                if p.positions.is_empty() || p.indices.is_empty() {
                    continue;
                }
                let pos: Vec<[f32; 3]> = p.positions.iter().map(|&v| yup(v)).collect();
                let mut attrs = json!({"POSITION": b.vec3(&pos, true)});
                if let Some(n) = &p.normals {
                    let n: Vec<[f32; 3]> = n.iter().map(|&v| yup(v)).collect();
                    attrs["NORMAL"] = json!(b.vec3(&n, false));
                    if let Some(t) = &p.tangents {
                        let t: Vec<[f32; 4]> = t
                            .iter()
                            .map(|v| {
                                let y = yup([v[0], v[1], v[2]]);
                                [y[0], y[1], y[2], v[3]]
                            })
                            .collect();
                        attrs["TANGENT"] = json!(b.vec4(&t));
                    }
                }
                for (k, uv) in p.uvs.iter().enumerate() {
                    attrs[format!("TEXCOORD_{k}")] = json!(b.vec2(uv));
                }
                if let Some(c) = &p.colors {
                    attrs["_COLOR0"] = json!(b.rgba8(c));
                }
                if let Some(c) = &p.colors1 {
                    attrs["_COLOR1"] = json!(b.rgba8(c));
                }
                if let Some(c) = &p.regions {
                    attrs["_REGION"] = json!(b.rgba8(c));
                }
                if let Some(t) = &p.tint {
                    attrs["COLOR_0"] = json!(b.rgba8(t));
                }
                let mut prim = json!({"attributes": attrs, "indices": b.indices(&p.indices), "mode": 4});
                if let Some(m) = p.material.filter(|&m| m < asset.materials.len()) {
                    prim["material"] = json!(mat_base + m);
                }
                prims_json.push(prim);
            }
        }
        if prims_json.is_empty() {
            asset_mesh.push(None);
        } else {
            meshes.push(json!({"name": asset.name, "primitives": prims_json}));
            asset_mesh.push(Some(meshes.len() - 1));
        }
    }

    let mut nodes: Vec<Value> = Vec::new();
    // Group name -> list of child node indices, preserving first-seen order.
    let mut group_order: Vec<String> = Vec::new();
    let mut group_children: std::collections::HashMap<String, Vec<usize>> = Default::default();

    for inst in instances {
        let Some(Some(mesh_idx)) = asset_mesh.get(inst.asset) else {
            continue;
        };
        let t = clean_vec3(inst.translation, 0.0);
        let r = normalize_quat(inst.rotation);
        let s = clean_vec3(inst.scale, 1.0);
        let mut nd = json!({
            "name": inst.name,
            "mesh": mesh_idx,
            "translation": t,
            "rotation": r,
            "scale": s,
        });
        if !inst.extras.is_null() {
            nd["extras"] = inst.extras.clone();
        }
        nodes.push(nd);
        let idx = nodes.len() - 1;
        if !group_children.contains_key(&inst.group) {
            group_order.push(inst.group.clone());
        }
        group_children.entry(inst.group.clone()).or_default().push(idx);
    }

    let mut light_defs: Vec<Value> = Vec::with_capacity(lights.len());
    for light in lights {
        let mut ld = json!({
            "name": light.name,
            "color": [
                if light.color[0].is_finite() { light.color[0].clamp(0.0, 1.0) } else { 1.0 },
                if light.color[1].is_finite() { light.color[1].clamp(0.0, 1.0) } else { 1.0 },
                if light.color[2].is_finite() { light.color[2].clamp(0.0, 1.0) } else { 1.0 },
            ],
            "intensity": if light.intensity.is_finite() { light.intensity.max(0.0) } else { 1.0 },
        });
        if light.range.is_finite() && light.range > 0.0 {
            ld["range"] = json!(light.range);
        }
        match light.kind {
            SceneLightKind::Point => {
                ld["type"] = json!("point");
            }
            SceneLightKind::Spot { inner_cone_rad, outer_cone_rad } => {
                let max_outer = std::f32::consts::FRAC_PI_2 - 0.001;
                let outer = if outer_cone_rad.is_finite() {
                    outer_cone_rad.clamp(0.01, max_outer)
                } else {
                    std::f32::consts::FRAC_PI_4
                };
                let inner = if inner_cone_rad.is_finite() {
                    inner_cone_rad.clamp(0.0, (outer - 0.001).max(0.0))
                } else {
                    0.0
                };
                ld["type"] = json!("spot");
                ld["spot"] = json!({
                    "innerConeAngle": inner,
                    "outerConeAngle": outer,
                });
            }
        }
        let light_idx = light_defs.len();
        light_defs.push(ld);

        let mut nd = json!({
            "name": light.name,
            "translation": clean_vec3(light.translation, 0.0),
            "rotation": normalize_quat(light.rotation),
            "extensions": {
                "KHR_lights_punctual": { "light": light_idx }
            },
        });
        if !light.extras.is_null() {
            nd["extras"] = light.extras.clone();
        }
        nodes.push(nd);
        let idx = nodes.len() - 1;
        if !group_children.contains_key(&light.group) {
            group_order.push(light.group.clone());
        }
        group_children.entry(light.group.clone()).or_default().push(idx);
    }

    let mut root_children: Vec<usize> = Vec::new();
    for gname in group_order {
        if let Some(ch) = group_children.remove(&gname) {
            if !ch.is_empty() {
                nodes.push(json!({"name": gname, "children": ch}));
                root_children.push(nodes.len() - 1);
            }
        }
    }

    let mut root_node = json!({"name": name, "children": root_children});
    if let Some(rt) = root_transform {
        root_node["translation"] = json!(clean_vec3(rt.translation, 0.0));
        root_node["rotation"] = json!(normalize_quat(rt.rotation));
        root_node["scale"] = json!(clean_vec3(rt.scale, 1.0));
    }
    nodes.push(root_node);
    let root = nodes.len() - 1;

    let mut doc = json!({
        "asset": {"version": "2.0", "generator": "sixng-extractor"},
        "scene": 0,
        "scenes": [{"name": name, "nodes": [root], "extras": extras}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": mats,
        "accessors": b.accessors,
        "bufferViews": b.views,
        "buffers": [{"byteLength": b.bin.len()}],
    });
    let mut used = extensions_used(&doc["materials"]);
    if !light_defs.is_empty() {
        doc["extensions"] = json!({
            "KHR_lights_punctual": { "lights": light_defs }
        });
        used.push("KHR_lights_punctual".to_string());
        used.sort();
        used.dedup();
    }
    if !used.is_empty() {
        doc["extensionsUsed"] = json!(used);
    }
    if !images.is_empty() {
        doc["images"] = json!(images);
        let clamped = textures.iter().any(|t| t["sampler"] == 1);
        for t in &mut textures {
            if t["sampler"].is_null() {
                t["sampler"] = json!(0);
            }
        }
        doc["textures"] = json!(textures);
        doc["samplers"] = json!([{"wrapS": 10497, "wrapT": 10497}]);
        if clamped {
            doc["samplers"].as_array_mut().unwrap().push(json!({"wrapS": 33071, "wrapT": 33071}));
        }
    }
    pack(&doc, b.bin)
}

/// Build a line GLB: one node with line segments (mode 1, `segments` =
/// index pairs into `positions`) and, when `tris` is not empty, a second
/// node with triangles over the same positions (mode 4). RAGE space in.
/// `width` (custom `_WIDTH`) and `uv` (TEXCOORD_0) are written when they
/// have one value per position.
pub fn lines_glb(name: &str, positions: &[[f32; 3]], width: &[f32], uv: &[[f32; 2]], segments: &[u32], tris: &[u32], extras: Value) -> Vec<u8> {
    let mut b = Builder::default();
    let pos: Vec<[f32; 3]> = positions.iter().map(|&v| yup(v)).collect();
    let a = b.vec3(&pos, true);
    let mut attrs = json!({"POSITION": a});
    if width.len() == positions.len() {
        attrs["_WIDTH"] = json!(b.scalar(width));
    }
    if uv.len() == positions.len() {
        attrs["TEXCOORD_0"] = json!(b.vec2(uv));
    }
    let li = b.indices(segments);
    let mut meshes = vec![json!({"name": format!("{name}_strands"), "primitives": [{"attributes": attrs, "indices": li, "mode": 1}]})];
    let mut nodes = vec![json!({"name": format!("{name}_strands"), "mesh": 0})];
    if !tris.is_empty() {
        let ti = b.indices(tris);
        meshes.push(json!({"name": format!("{name}_roots"), "primitives": [{"attributes": {"POSITION": a}, "indices": ti, "mode": 4, "material": 0}]}));
        nodes.push(json!({"name": format!("{name}_roots"), "mesh": 1}));
    }
    let n = nodes.len();
    nodes.push(json!({"name": name, "children": (0..n).collect::<Vec<_>>()}));
    let doc = json!({
        "asset": {"version": "2.0", "generator": "sixng-extractor (lines)"},
        "scene": 0,
        "scenes": [{"name": name, "nodes": [n], "extras": extras}],
        "nodes": nodes,
        "meshes": meshes,
        "materials": [{"name": "roots", "doubleSided": true, "pbrMetallicRoughness": {"baseColorFactor": [0.5, 0.5, 0.5, 1.0], "metallicFactor": 0.0}}],
        "accessors": b.accessors,
        "bufferViews": b.views,
        "buffers": [{"byteLength": b.bin.len()}],
    });
    pack(&doc, b.bin)
}

/// One strand piece of `strands_glb`: `positions` are n strands of `k`
/// points each, strand-major (RAGE space). `uv` (TEXCOORD_0), `colour`
/// (COLOR_0, linear RGBA) and every `attrs` entry (custom attributes,
/// names starting with `_`) hold one value per point when not empty.
/// When `transform` is `Some`, it is a column-major glTF Y-up 4×4 matrix
/// placed on the piece's glTF node (e.g. the attachment bone's body-shape
/// skinning transform) while `positions` stay in neutral bind space.
pub struct StrandPrim {
    pub name: String,
    pub k: usize,
    pub positions: Vec<[f32; 3]>,
    pub uv: Vec<[f32; 2]>,
    pub colour: Vec<[f32; 4]>,
    pub attrs: Vec<(String, Vec<f32>)>,
    pub transform: Option<[f32; 16]>,
    pub extras: Value,
}

/// Build a strand GLB: one node and mesh per piece, the strands as line
/// segments (mode 1) along each strand, so `k - 1` segments per strand and
/// no segment between strands. Points stay in strand order, so point `i`
/// is point `i % k` of strand `i / k`.
pub fn strands_glb(name: &str, prims: &[StrandPrim], extras: Value) -> Vec<u8> {
    let mut b = Builder::default();
    let (mut nodes, mut meshes) = (Vec::new(), Vec::new());
    for p in prims.iter().filter(|p| p.k >= 2 && !p.positions.is_empty() && p.positions.len() % p.k == 0) {
        let n = p.positions.len();
        let pos: Vec<[f32; 3]> = p.positions.iter().map(|&v| yup(v)).collect();
        let mut attrs = json!({"POSITION": b.vec3(&pos, true)});
        if p.uv.len() == n {
            attrs["TEXCOORD_0"] = json!(b.vec2(&p.uv));
        }
        if p.colour.len() == n {
            attrs["COLOR_0"] = json!(b.vec4(&p.colour));
        }
        for (key, v) in p.attrs.iter().filter(|a| a.1.len() == n) {
            attrs[key.as_str()] = json!(b.scalar(v));
        }
        let mut seg = Vec::with_capacity(n / p.k * (p.k - 1) * 2);
        for s in 0..(n / p.k) as u32 {
            for j in 0..p.k as u32 - 1 {
                let i = s * p.k as u32 + j;
                seg.extend_from_slice(&[i, i + 1]);
            }
        }
        let li = b.indices(&seg);
        meshes.push(json!({"name": p.name, "primitives": [{"attributes": attrs, "indices": li, "mode": 1}], "extras": p.extras}));
        let mut node = json!({"name": p.name, "mesh": meshes.len() - 1, "extras": p.extras});
        if let Some(m) = p.transform {
            let mat = glam::Mat4::from_cols_array(&m);
            let (sc, rot, tr) = mat.to_scale_rotation_translation();
            let valid_trs = sc.is_finite()
                && rot.is_finite()
                && tr.is_finite()
                && sc.x > 1e-6
                && sc.y > 1e-6
                && sc.z > 1e-6
                && glam::Mat4::from_scale_rotation_translation(sc, rot, tr).abs_diff_eq(mat, 1e-4);
            if valid_trs {
                if tr.length_squared() > 1e-12 {
                    node["translation"] = json!(tr.to_array());
                }
                let q = rot.normalize();
                if (q.w.abs() - 1.0).abs() > 1e-6 || q.xyz().length_squared() > 1e-12 {
                    node["rotation"] = json!([q.x, q.y, q.z, q.w]);
                }
                if (sc - glam::Vec3::ONE).length_squared() > 1e-10 {
                    node["scale"] = json!(sc.to_array());
                }
            } else {
                node["matrix"] = json!(m);
            }
        }
        nodes.push(node);
    }
    let n = nodes.len();
    nodes.push(json!({"name": name, "children": (0..n).collect::<Vec<_>>()}));
    let doc = json!({
        "asset": {"version": "2.0", "generator": "sixng-extractor (strands)"},
        "scene": 0,
        "scenes": [{"name": name, "nodes": [n], "extras": extras}],
        "nodes": nodes,
        "meshes": meshes,
        "accessors": b.accessors,
        "bufferViews": b.views,
        "buffers": [{"byteLength": b.bin.len()}],
    });
    pack(&doc, b.bin)
}

/// Build a point-cloud GLB (mode 0), one node per primitive.
pub fn points_glb(name: &str, prims: &[PointPrim], extras: Value) -> Vec<u8> {
    let mut b = Builder::default();
    let mut nodes = Vec::new();
    let mut meshes = Vec::new();
    for p in prims.iter().filter(|p| !p.positions.is_empty()) {
        let pos: Vec<[f32; 3]> = p.positions.iter().map(|&v| yup(v)).collect();
        let a = b.vec3(&pos, true);
        meshes.push(json!({"name": p.name, "primitives": [{"attributes": {"POSITION": a}, "mode": 0}]}));
        nodes.push(json!({"name": p.name, "mesh": meshes.len() - 1}));
    }
    let n = nodes.len();
    nodes.push(json!({"name": name, "children": (0..n).collect::<Vec<_>>()}));
    let doc = json!({
        "asset": {"version": "2.0", "generator": "sixng-extractor (points)"},
        "scene": 0,
        "scenes": [{"name": name, "nodes": [n], "extras": extras}],
        "nodes": nodes,
        "meshes": meshes,
        "accessors": b.accessors,
        "bufferViews": b.views,
        "buffers": [{"byteLength": b.bin.len()}],
    });
    pack(&doc, b.bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_used_lists_material_extensions_once() {
        let mats = json!([
            {"name": "a", "extensions": {"KHR_materials_emissive_strength": {"emissiveStrength": 6.28}}},
            {"name": "b"},
            {"name": "c", "extensions": {"KHR_materials_emissive_strength": {"emissiveStrength": 32.3}}},
        ]);
        assert_eq!(extensions_used(&mats), vec!["KHR_materials_emissive_strength".to_string()]);
        assert!(extensions_used(&json!([{"name": "a"}])).is_empty());
    }

    #[test]
    fn pbr_extension_textures_resolve_to_indices() {
        let prim = TriPrim {
            name: "p".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None, tangents: None, uvs: vec![], colors: None, colors1: None, regions: None, tint: None,
            indices: vec![0, 1, 2], material: Some(0), joints: None, weights: None, joints1: None, weights1: None, morphs: vec![],
        };
        let mats = vec![Material {
            name: "irid_cc".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "extensions": {
                    "KHR_materials_clearcoat": {"clearcoatFactor": 1.0, "clearcoatTexture": {"uri": "textures/cc.png"}},
                    "KHR_materials_iridescence": {"iridescenceFactor": 1.0, "iridescenceThicknessTexture": {"uri": "textures/ir.png"}},
                    "KHR_materials_anisotropy": {"anisotropyStrength": 0.8, "anisotropyTexture": {"uri": "textures/aniso.png", "texCoord": 1}},
                    "KHR_materials_sheen": {"sheenColorFactor": [0.5, 0.7, 0.9], "sheenColorTexture": {"uri": "textures/sheen.png"}},
                    "KHR_materials_specular": {"specularFactor": 1.0, "specularTexture": {"uri": "textures/spec.png"}},
                    "KHR_materials_transmission": {"transmissionFactor": 0.85, "transmissionTexture": {"uri": "textures/trans.png"}},
                }
            }),
            extras: json!({}),
        }];
        let glb = mesh_glb("m", &[NodeGroup { name: "g".into(), prims: vec![prim.clone()] }], &mats, &[], json!({}));
        let jlen = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let doc: Value = serde_json::from_slice(&glb[20..20 + jlen]).unwrap();
        let exts = &doc["materials"][0]["extensions"];
        assert_eq!(exts["KHR_materials_clearcoat"]["clearcoatTexture"]["index"], 0);
        assert_eq!(exts["KHR_materials_iridescence"]["iridescenceThicknessTexture"]["index"], 1);
        assert_eq!(exts["KHR_materials_anisotropy"]["anisotropyTexture"]["index"], 2);
        assert_eq!(exts["KHR_materials_anisotropy"]["anisotropyTexture"]["texCoord"], 1);
        assert!(exts["KHR_materials_anisotropy"]["anisotropyTexture"]["uri"].is_null());
        assert_eq!(exts["KHR_materials_sheen"]["sheenColorTexture"]["index"], 3);
        assert_eq!(exts["KHR_materials_transmission"]["transmissionTexture"]["index"], 4);
        assert_eq!(exts["KHR_materials_specular"]["specularTexture"]["index"], 5);
        assert_eq!(doc["images"][2]["uri"], "textures/aniso.png");
        assert_eq!(
            doc["extensionsUsed"],
            json!([
                "KHR_materials_anisotropy",
                "KHR_materials_clearcoat",
                "KHR_materials_iridescence",
                "KHR_materials_sheen",
                "KHR_materials_specular",
                "KHR_materials_transmission"
            ])
        );

        // Verify `scene_glb` resolves the same extension textures and preserves `texCoord`.
        let scene = scene_glb(
            "s",
            &[SceneAsset { name: "a".into(), groups: vec![NodeGroup { name: "g".into(), prims: vec![prim] }], materials: mats }],
            &[SceneInstance {
                name: "i0".into(),
                asset: 0,
                group: "g".into(),
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                extras: json!({}),
            }],
            None,
            json!({}),
        );
        let sjlen = u32::from_le_bytes(scene[12..16].try_into().unwrap()) as usize;
        let sdoc: Value = serde_json::from_slice(&scene[20..20 + sjlen]).unwrap();
        let sexts = &sdoc["materials"][0]["extensions"];
        assert_eq!(sexts["KHR_materials_anisotropy"]["anisotropyTexture"]["texCoord"], 1);
        assert!(sexts["KHR_materials_anisotropy"]["anisotropyTexture"]["index"].is_u64());
        assert!(sexts["KHR_materials_anisotropy"]["anisotropyTexture"]["uri"].is_null());
        assert!(sexts["KHR_materials_sheen"]["sheenColorTexture"]["index"].is_u64());
    }

    #[test]
    fn morph_weight_animation_channel_emits_valid_gltf() {
        let prim = TriPrim {
            name: "head".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: None,
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![
                ("face_000".into(), vec![[0.0, 0.0, 0.1]; 3]),
                ("face_001".into(), vec![[0.0, 0.1, 0.0]; 3]),
            ],
        };
        let groups = vec![NodeGroup { name: "g".into(), prims: vec![prim] }];
        let anims = vec![Animation {
            name: "smile".into(),
            channels: vec![],
            morph_channels: vec![MorphChannel {
                group: 0,
                prim: 0,
                times: vec![0.0, 0.5, 1.0],
                weights: vec![0.0, 0.0, 0.8, 0.2, 0.1, 0.9],
            }],
        }];
        let opt = GlbOptions { animations: &anims, ..Default::default() };
        let glb = mesh_glb_with("m", &groups, &[], &[], json!({}), &opt);
        let jlen = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let doc: Value = serde_json::from_slice(&glb[20..20 + jlen]).unwrap();
        let ch = &doc["animations"][0]["channels"][0];
        assert_eq!(ch["target"]["path"], "weights");
        let node = ch["target"]["node"].as_u64().unwrap() as usize;
        assert_eq!(doc["nodes"][node]["name"], "head");
        let sampler = &doc["animations"][0]["samplers"][ch["sampler"].as_u64().unwrap() as usize];
        let out_acc = &doc["accessors"][sampler["output"].as_u64().unwrap() as usize];
        assert_eq!(out_acc["type"], "SCALAR");
        assert_eq!(out_acc["count"], 6);

        // Default morph weights from GlbOptions::morph_weights populate mesh.weights
        let mw = vec![("face_001".to_string(), 0.65f32)];
        let opt_w = GlbOptions { morph_weights: &mw, ..Default::default() };
        let glb_w = mesh_glb_with("m", &groups, &[], &[], json!({}), &opt_w);
        let jlen_w = u32::from_le_bytes(glb_w[12..16].try_into().unwrap()) as usize;
        let doc_w: Value = serde_json::from_slice(&glb_w[20..20 + jlen_w]).unwrap();
        let ws: Vec<f64> = doc_w["meshes"][0]["weights"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert_eq!(ws.len(), 2);
        assert!(ws[0].abs() < 1e-6);
        assert!((ws[1] - 0.65).abs() < 1e-5);

        // Bare shorthand ("face_001") also matches named target ("face_001_r_innerbrow_raise")
        let mut named_groups = groups.clone();
        named_groups[0].prims[0].morphs[0].0 = "face_000_l_innerbrow_raise".into();
        named_groups[0].prims[0].morphs[1].0 = "face_001_r_innerbrow_raise".into();
        let glb_n = mesh_glb_with("m", &named_groups, &[], &[], json!({}), &opt_w);
        let jlen_n = u32::from_le_bytes(glb_n[12..16].try_into().unwrap()) as usize;
        let doc_n: Value = serde_json::from_slice(&glb_n[20..20 + jlen_n]).unwrap();
        let ws_n: Vec<f64> = doc_n["meshes"][0]["weights"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert_eq!(ws_n.len(), 2);
        assert!(ws_n[0].abs() < 1e-6);
        assert!((ws_n[1] - 0.65).abs() < 1e-5);
    }

    #[test]
    fn strands_glb_emits_node_transform_when_set() {
        let m = glam::Mat4::from_scale_rotation_translation(
            glam::Vec3::splat(1.08),
            glam::Quat::IDENTITY,
            glam::Vec3::new(0.0, -0.0444, -0.0012),
        )
        .to_cols_array();
        let prims = vec![
            StrandPrim {
                name: "hair_shaped".into(),
                k: 2,
                positions: vec![[0.0, 0.0, 1.6], [0.0, 0.0, 1.7]],
                uv: vec![[0.5, 0.5]; 2],
                colour: vec![],
                attrs: vec![],
                transform: Some(m),
                extras: json!({"slot": "hair"}),
            },
            StrandPrim {
                name: "hair_neutral".into(),
                k: 2,
                positions: vec![[0.0, 0.0, 1.6], [0.0, 0.0, 1.7]],
                uv: vec![[0.5, 0.5]; 2],
                colour: vec![],
                attrs: vec![],
                transform: None,
                extras: json!({"slot": "hair"}),
            },
        ];
        let glb = strands_glb("test_hair", &prims, json!({}));
        let jlen = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let doc: Value = serde_json::from_slice(&glb[20..20 + jlen]).unwrap();
        let n0 = &doc["nodes"][0];
        let sc: Vec<f64> = n0["scale"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let tr: Vec<f64> = n0["translation"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert!((sc[0] - 1.08).abs() < 1e-5 && (sc[1] - 1.08).abs() < 1e-5 && (sc[2] - 1.08).abs() < 1e-5, "{sc:?}");
        assert!(tr[0].abs() < 1e-5 && (tr[1] + 0.0444).abs() < 1e-5 && (tr[2] + 0.0012).abs() < 1e-5, "{tr:?}");
        let n1 = &doc["nodes"][1];
        assert!(n1.get("scale").is_none() && n1.get("translation").is_none() && n1.get("matrix").is_none());
    }

    #[test]
    fn weld_exact_duplicates_merges_meshlet_copies_and_preserves_seams_and_morphs() {
        // Verts 0 and 1 are identical meshlet-boundary copies (including -0.0 vs +0.0) -> must weld.
        // Vert 2 has a different UV0 (UV seam) -> must stay split.
        // Vert 3 has a different morph delta -> must stay split.
        // Vert 4 has a different skin weight -> must stay split.
        let p = TriPrim {
            name: "head".into(),
            positions: vec![
                [1.0, -0.0, 2.0],
                [1.0, 0.0, 2.0],
                [1.0, 0.0, 2.0],
                [1.0, 0.0, 2.0],
                [1.0, 0.0, 2.0],
            ],
            normals: Some(vec![[0.0, 0.0, 1.0]; 5]),
            tangents: None,
            uvs: vec![vec![[0.5, 0.5], [0.5, 0.5], [0.9, 0.5], [0.5, 0.5], [0.5, 0.5]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2, 1, 3, 4],
            material: None,
            joints: Some(vec![[1, 0, 0, 0]; 5]),
            weights: Some(vec![[255, 0, 0, 0], [255, 0, 0, 0], [255, 0, 0, 0], [255, 0, 0, 0], [200, 55, 0, 0]]),
            joints1: None,
            weights1: None,
            morphs: vec![("face_000".into(), vec![[0.1, 0.0, 0.0], [0.1, 0.0, 0.0], [0.1, 0.0, 0.0], [0.2, 0.0, 0.0], [0.1, 0.0, 0.0]])],
        };
        let w = weld_exact_duplicates(&p);
        assert!(matches!(w, std::borrow::Cow::Owned(_)));
        assert_eq!(w.positions.len(), 4, "exact meshlet copy (vert 1) must weld into 0 while UV/morph/weight seams stay split");
        assert_eq!(w.indices, vec![0, 0, 1, 0, 2, 3]);
        assert_eq!(w.morphs[0].1.len(), 4);
        assert_eq!(w.morphs[0].1[2], [0.2, 0.0, 0.0]);
        assert_eq!(w.weights.as_ref().unwrap()[3], [200, 55, 0, 0]);
        // Re-running on an already-welded primitive must be zero-copy Cow::Borrowed.
        assert!(matches!(weld_exact_duplicates(w.as_ref()), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn weld_exact_duplicates_merges_across_internal_region_patch_boundaries() {
        // Two triangles sharing an edge whose only differing attribute is internal `_REGION`
        // (cull-patch IDs) must weld into one connected quad while preserving UV/normal/morph seams.
        let p = TriPrim {
            name: "head_patches".into(),
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0], // same as vert 1, different _REGION
                [0.0, 1.0, 0.0], // same as vert 2, different _REGION
                [1.0, 1.0, 0.0],
            ],
            normals: Some(vec![[0.0, 0.0, 1.0]; 6]),
            tangents: None,
            uvs: vec![vec![
                [0.0, 0.0],
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
            ]],
            colors: None,
            colors1: None,
            regions: Some(vec![
                [124, 0, 0, 0],
                [124, 0, 0, 0],
                [124, 0, 0, 0],
                [125, 0, 0, 0],
                [125, 0, 0, 0],
                [125, 0, 0, 0],
            ]),
            tint: None,
            indices: vec![0, 1, 2, 3, 5, 4],
            material: None,
            joints: Some(vec![[1, 0, 0, 0]; 6]),
            weights: Some(vec![[255, 0, 0, 0]; 6]),
            joints1: None,
            weights1: None,
            morphs: vec![("expr_00".into(), vec![[0.0, 0.01, 0.0]; 6])],
        };
        let w = weld_exact_duplicates(&p);
        assert!(matches!(w, std::borrow::Cow::Owned(_)));
        assert_eq!(w.positions.len(), 4, "_REGION-only splits must weld into 4 unique vertices");
        assert_eq!(w.indices, vec![0, 1, 2, 1, 3, 2]);
        assert_eq!(w.regions.as_ref().unwrap().len(), 4);
        assert_eq!(w.morphs[0].1.len(), 4);
    }

    #[test]
    fn embed_glb_images_inlines_matching_pngs_and_deduplicates_views() {
        let prim = TriPrim {
            name: "card".into(),
            positions: vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.0, 0.0, 0.1]],
            normals: Some(vec![[0.0, -1.0, 0.0]; 3]),
            tangents: Some(vec![[1.0, 0.0, 0.0, 1.0]; 3]),
            uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(0),
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: vec![],
        };
        let mats = vec![
            Material {
                name: "mat0".into(),
                base_color_uri: Some("albedo.png".into()),
                normal_uri: Some("normal.png".into()),
                gltf: json!({"alphaMode": "MASK", "alphaCutoff": 0.35}),
                extras: json!({"clamp": true}),
            },
            Material {
                name: "mat1".into(),
                base_color_uri: Some("albedo.png".into()),
                normal_uri: Some("external.png".into()),
                gltf: json!({}),
                extras: json!({}),
            },
        ];
        let raw = mesh_glb("m", &[NodeGroup { name: "g".into(), prims: vec![prim] }], &mats, &[], json!({}));
        let png_a: &[u8] = b"\x89PNG\r\n\x1a\nALBEDO_PAYLOAD";
        let png_n: &[u8] = b"\x89PNG\r\n\x1a\nNORMAL_PAYLOAD_123";
        let embedded = embed_glb_images(&raw, &[("albedo.png", png_a), ("normal.png", png_n)]);
        assert!(embedded.starts_with(b"glTF"));

        let jlen = u32::from_le_bytes(embedded[12..16].try_into().unwrap()) as usize;
        let doc: Value = serde_json::from_slice(&embedded[20..20 + jlen]).unwrap();
        let b_hdr = 20 + jlen;
        let blen = u32::from_le_bytes(embedded[b_hdr..b_hdr + 4].try_into().unwrap()) as usize;
        let bin = &embedded[b_hdr + 8..b_hdr + 8 + blen];
        assert_eq!(doc["buffers"][0]["byteLength"].as_u64().unwrap() as usize, bin.len());

        let imgs = doc["images"].as_array().unwrap();
        assert_eq!(imgs.len(), 4);
        // images[0] & images[2] both referenced "albedo.png" -> share the exact same bufferView!
        let bv_a0 = imgs[0]["bufferView"].as_u64().unwrap() as usize;
        let bv_n = imgs[1]["bufferView"].as_u64().unwrap() as usize;
        let bv_a1 = imgs[2]["bufferView"].as_u64().unwrap() as usize;
        assert_eq!(bv_a0, bv_a1);
        assert_ne!(bv_a0, bv_n);
        assert!(imgs[0]["uri"].is_null());
        assert_eq!(imgs[0]["mimeType"], "image/png");
        assert_eq!(imgs[0]["name"], "albedo.png");
        // images[3] was not in blobs -> remains external URI
        assert_eq!(imgs[3]["uri"], "external.png");
        assert!(imgs[3]["bufferView"].is_null());

        let slice_of = |bv_i: usize| {
            let bv = &doc["bufferViews"][bv_i];
            let off = bv["byteOffset"].as_u64().unwrap() as usize;
            let len = bv["byteLength"].as_u64().unwrap() as usize;
            assert_eq!(off % 4, 0, "bufferView byteOffset must be 4-byte aligned");
            &bin[off..off + len]
        };
        assert_eq!(slice_of(bv_a0), png_a);
        assert_eq!(slice_of(bv_n), png_n);
    }
}
