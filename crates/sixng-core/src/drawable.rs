//! Drawable / fragment resources (".#dr", ".#ft", ...).
//!
//! Geometry lives in "mesh blobs" (graphics buffers starting with u32 0x4042):
//! a 0x80-byte header holding a vertex-stream table (slot k at +4k:
//! `offset_in_2_byte_units << 8 | format`), a position base (f32 x3 at +0x60)
//! and a quantisation step (f32 x3 at +0x70). Triangles live in a separate
//! "meshlet" buffer: descriptors, 7-bit local indices packed in u32s and a u16
//! vertex remap.
use crate::resource::{find_resource_name, Resource};
use serde::{Deserialize, Serialize};

/// One drawable root in a drawable dictionary, in name-string order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictMember {
    pub name: String,
    pub root: usize,
}

/// Resolve and validate one drawable LOD entry and its model pointer array.
pub(crate) fn lod_models(r: &Resource, root: usize, lod: usize) -> Option<Vec<usize>> {
    let entry = r.sys_off(r.u64(root + 0x50 + 8 * lod))?;
    if entry + 16 > r.sys.len() {
        return None;
    }
    let array = r.sys_off(r.u64(entry))?;
    let count = r.u16(entry + 8) as usize;
    if !(1..64).contains(&count) || array + 8 * count > r.sys.len() {
        return None;
    }
    (0..count).map(|i| r.sys_off(r.u64(array + 8 * i))).collect()
}

/// Find named drawable roots with valid LOD tables. A single drawable is
/// deliberately not a dictionary. A root with its own drawable LOD table is
/// also not a dictionary: other named drawables are its embedded parts.
/// All pointers resolve against assembled sys.
pub fn dictionary_members(r: &Resource) -> Vec<DictMember> {
    use std::collections::{HashMap, HashSet};
    if find_resource_name(&r.sys).is_some_and(|(_, tag)| tag == "ft") || (0..4).any(|lod| lod_models(r, 0, lod).is_some()) {
        return Vec::new();
    }
    let mut names = Vec::new();
    for (at, suffix) in r.sys.windows(4).enumerate() {
        if suffix != b".#dr" || r.sys.get(at + 4) != Some(&0) {
            continue;
        }
        let mut start = at;
        while start > 0 && crate::resource::is_name_char(r.sys[start - 1]) {
            start -= 1;
        }
        if at - start >= 2 {
            names.push((start, String::from_utf8_lossy(&r.sys[start..at]).into_owned()));
        }
    }
    if names.len() < 2 {
        return Vec::new();
    }
    // Scan aligned references once, rather than once per member name.
    let mut references: HashMap<usize, Vec<usize>> = names.iter().map(|(offset, _)| (*offset, Vec::new())).collect();
    for location in (0xA8..r.sys.len().saturating_sub(7)).step_by(8) {
        if let Some(target) = r.sys_off(r.u64(location)) {
            if let Some(locations) = references.get_mut(&target) {
                locations.push(location);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut members = Vec::new();
    for (start, name) in names {
        for &location in references.get(&start).into_iter().flatten() {
            let root = location - 0xA8;
            if (0..4).any(|lod| lod_models(r, root, lod).is_some()) && seen.insert(name.clone()) {
                members.push(DictMember { name: name.clone(), root });
            }
        }
    }
    if members.len() < 2 { Vec::new() } else { members }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GfxBuffer {
    pub struct_off: u64,
    pub gfx_off: u64,
    pub bytes: u64,
    pub flags: u32,
    pub kind_hint: u16,
    /// Present when the buffer is a 0x4042 mesh blob.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh_blob: Option<MeshBlobHeader>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshBlobHeader {
    /// (slot, byte offset, format code) for every non-empty vertex stream.
    /// Slot 0 is the position stream (always at 0x80, format 0x42).
    pub sections: Vec<(u32, u32, u32)>,
    pub position_base: [f32; 3],
    pub position_step: [f32; 3],
    pub w: f32,
    pub unk_5c: u32,
    /// Vertex count: positions are 8 bytes each from 0x80 up to the next
    /// stream (12 bytes from 0x60 for float positions).
    pub vertex_count_guess: Option<u32>,
    /// Slot 0 is format 0x63 (3 x f32, unquantised) at 0x60 instead of
    /// packed u16 at 0x80. Seen on cable drawables.
    #[serde(default)]
    pub float_positions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrawableInfo {
    #[serde(default)]
    pub members: Vec<String>,
    pub name: Option<String>,
    pub tag: Option<String>,
    /// Floats at +0x2C..+0x4C of the root object (radius?, bbox min, bbox max).
    /// Meaningless on fragments: use `bounds`.
    pub bounds_raw: Vec<f32>,
    /// Model-space bbox [min, max] (RAGE, Z-up): the root drawable's, or for
    /// a fragment the drawable that the root's +0x18 pointer reaches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[[f32; 3]; 2]>,
    pub buffers: Vec<GfxBuffer>,
    pub embedded_textures: Vec<crate::texture::TexInfo>,
    /// Mesh blob + index buffer pairs.
    #[serde(default)]
    pub geometries: Vec<Geometry>,
    /// Geometry groups with per-geometry shader indices.
    #[serde(default)]
    pub models: Vec<Model>,
    /// Shader instances (materials); names are hashed.
    #[serde(default)]
    pub shaders: Vec<Shader>,
    /// Skeleton / node hierarchy (vehicles: chassis, wheels, hubs, doors,
    /// steering wheel...). Hierarchy verified; local transforms unverified.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub skeleton: Vec<Bone>,
    /// Identifier-like strings found in the system page (names of bones,
    /// attach points, etc.).
    pub strings: Vec<String>,
}

/// One bone record (0x50 bytes): +0x00 rotation quaternion (x,y,z,w),
/// +0x10 translation (+ u32 joaat of the name), +0x20 scale (+ u32 parent
/// hash, see `parent_hash`), +0x30 name ptr, +0x40 8×u16 (flags, ?, next
/// sibling, parent, index, name hash, index, ?).
/// The skeleton header (found by its pointer to the bone array) is followed
/// by pointers to the inverse bind matrices (+0x08, 4x4 f32, row-vector
/// convention: p_bone = p_model · M), local bind matrices (+0x10) and u16
/// parent indices (+0x18).
/// A door bone that slides instead of turning. The low byte of the bone
/// flags is the bone's freedom: 0x07 rotation about x, y, z, 0x08 that
/// rotation is limited, 0x70 translation along x, y, z, 0x80 that
/// translation is limited. A hinged door has 0x7f, a sliding one 0xf7 (a
/// van's side door, a delivery van's cab doors). The names of the bits are
/// a reading of which bones carry them.
pub fn slides(b: &Bone) -> bool {
    b.name.to_ascii_lowercase().starts_with("door_") && b.flags & 0x88 == 0x80
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bone {
    pub index: u16,
    pub name: String,
    /// Parent bone index, None for the root.
    pub parent: Option<u16>,
    pub next_sibling: Option<u16>,
    pub flags: u16,
    pub hash16: u16,
    /// Local rotation (x, y, z, w) as stored in the bone record.
    pub rotation: [f32; 4],
    /// Local translation as stored in the bone record, metres.
    pub translation: [f32; 3],
    pub scale: [f32; 3],
    /// Bind pose in model space (bone -> model), 4x4 column-major, RAGE
    /// Z-up, from the inverse bind matrices. Verified: wheels, doors and
    /// lights come out symmetric and in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_matrix: Option<[f32; 16]>,
    /// Translation part of `bind_matrix` (the pivot, model space).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pivot: Option<[f32; 3]>,
    /// joaat of the parent bone in another skeleton (u32 at +0x2C, after
    /// the scale; 0 = none). Ped clothing helper bones (`GM_U01_*`) are
    /// roots of the drawable's own skeleton and name their parent in the
    /// shared ped skeleton here (`SKEL_Spine3`, `RB_L_Thigh01` …); their
    /// translation and bind are relative to that parent. Bones of full
    /// skeletons have 0. Only read for root bones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_hash: Option<u32>,
}

/// Invert an affine 4x4 column-major matrix (last row 0,0,0,1).
pub fn affine_inverse(m: &[f32; 16]) -> [f32; 16] {
    let a = |r: usize, c: usize| m[c * 4 + r];
    let det = a(0, 0) * (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) - a(0, 1) * (a(1, 0) * a(2, 2) - a(1, 2) * a(2, 0))
        + a(0, 2) * (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0));
    let id = if det.abs() < 1e-12 { 0.0 } else { 1.0 / det };
    let mut inv = [0f32; 9];
    inv[0] = (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) * id;
    inv[1] = (a(0, 2) * a(2, 1) - a(0, 1) * a(2, 2)) * id;
    inv[2] = (a(0, 1) * a(1, 2) - a(0, 2) * a(1, 1)) * id;
    inv[3] = (a(1, 2) * a(2, 0) - a(1, 0) * a(2, 2)) * id;
    inv[4] = (a(0, 0) * a(2, 2) - a(0, 2) * a(2, 0)) * id;
    inv[5] = (a(0, 2) * a(1, 0) - a(0, 0) * a(1, 2)) * id;
    inv[6] = (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0)) * id;
    inv[7] = (a(0, 1) * a(2, 0) - a(0, 0) * a(2, 1)) * id;
    inv[8] = (a(0, 0) * a(1, 1) - a(0, 1) * a(1, 0)) * id;
    let t = [a(0, 3), a(1, 3), a(2, 3)];
    let mut o = [0f32; 16];
    for r in 0..3 {
        for c in 0..3 {
            o[c * 4 + r] = inv[r * 3 + c];
        }
        o[12 + r] = -(inv[r * 3] * t[0] + inv[r * 3 + 1] * t[1] + inv[r * 3 + 2] * t[2]);
    }
    o[15] = 1.0;
    o
}

/// Find the bone array: consecutive 0x50-byte records whose index field
/// counts 0, 1, 2... and whose name pointer resolves to a name.
pub fn find_skeleton(r: &Resource) -> Vec<Bone> {
    scan_skeletons(r, true).into_iter().next().unwrap_or_default()
}

/// Every bone array of a resource, in system page order. Ped clothing can
/// hold several (helper sets for the torso, upper arms, forearms …), and its
/// bone palettes name bones of all of them; `find_skeleton` returns the first.
pub fn find_skeletons(r: &Resource) -> Vec<Vec<Bone>> {
    scan_skeletons(r, false)
}

fn scan_skeletons(r: &Resource, first_only: bool) -> Vec<Vec<Bone>> {
    // Vehicle skeletons name their breakable joints with dashes
    // (`connect-chassis-bumper_f-1`); stopping there cut a motorhome's
    // skeleton at bone 107, before its wheel bones.
    let ok_name = |s: &str| !s.is_empty() && s.len() < 96 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b' ' | b'#' | b'+'));
    // q = record start; name ptr at +0x30, u16 fields at +0x40.
    let rec = |q: usize, k: u16| -> Option<Bone> {
        let np = r.sys_off(r.u64(q + 0x30))?;
        let name = r.cstr(np)?;
        if !ok_name(&name) || r.u16(q + 0x48) != k {
            return None;
        }
        let opt = |v: u16| if v == 0xffff { None } else { Some(v) };
        Some(Bone {
            index: k,
            name,
            parent: opt(r.u16(q + 0x46)),
            next_sibling: opt(r.u16(q + 0x44)),
            flags: r.u16(q + 0x40),
            hash16: r.u16(q + 0x4a),
            rotation: [r.f32(q), r.f32(q + 4), r.f32(q + 8), r.f32(q + 12)],
            translation: [r.f32(q + 0x10), r.f32(q + 0x14), r.f32(q + 0x18)],
            scale: [r.f32(q + 0x20), r.f32(q + 0x24), r.f32(q + 0x28)],
            bind_matrix: None,
            pivot: None,
            parent_hash: Some(r.u32(q + 0x2c)).filter(|&h| h != 0 && r.u16(q + 0x46) == 0xffff),
        })
    };
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 0x50 <= r.sys.len() {
        if let Some(b0) = rec(p, 0) {
            if b0.parent.is_none() {
                let mut v = vec![b0];
                while let Some(b) = rec(p + v.len() * 0x50, v.len() as u16) {
                    v.push(b);
                }
                if v.len() >= 2 {
                    attach_binds(r, p, &mut v);
                    p += v.len() * 0x50;
                    out.push(v);
                    if first_only {
                        break;
                    }
                    continue;
                }
            }
        }
        p += 16;
    }
    out
}

/// Read the inverse bind matrices through the skeleton header and store
/// each bone's model-space bind matrix.
fn attach_binds(r: &Resource, start: usize, bones: &mut [Bone]) {
    let target = 0x5000_0000u64 | start as u64;
    let n = bones.len();
    let Some(hdr) = (0..r.sys.len().saturating_sub(0x20)).step_by(8).find(|&o| r.u64(o) == target) else { return };
    let Some(ibm) = r.sys_off(r.u64(hdr + 8)) else { return };
    if ibm + 64 * n > r.sys.len() {
        return;
    }
    if let Some(par) = r.sys_off(r.u64(hdr + 0x18)) {
        // sanity: the parent table must agree with the bone records
        let ok = bones.iter().all(|b| {
            let v = r.u16(par + 2 * b.index as usize);
            b.parent.map(|x| x == v).unwrap_or(v == 0xffff)
        });
        if !ok {
            return;
        }
    }
    for b in bones.iter_mut() {
        let o = ibm + 64 * b.index as usize;
        // Stored for row vectors (p · M); read column-major = column-vector form.
        let mut m = [0f32; 16];
        for (k, x) in m.iter_mut().enumerate() {
            *x = r.f32(o + 4 * k);
        }
        m[3] = 0.0;
        m[7] = 0.0;
        m[11] = 0.0;
        m[15] = 1.0;
        let w = affine_inverse(&m);
        b.pivot = Some([w[12], w[13], w[14]]);
        b.bind_matrix = Some(w);
    }
}

fn f32le(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub fn parse_mesh_blob(b: &[u8]) -> Option<MeshBlobHeader> {
    if b.len() < 0x80 {
        return None;
    }
    let float_positions = u32le(b, 0) == 0x3063;
    if u32le(b, 0) != 0x4042 && !float_positions {
        return None;
    }
    let (p0, stride) = if float_positions { (0x60u32, 12u32) } else { (0x80, 8) };
    let mut sections = Vec::new();
    for slot in 0..23u32 {
        let v = u32le(b, (slot * 4) as usize);
        if v != 0 && slot * 4 < 0x5c {
            sections.push((slot, (v >> 8) * 2, v & 0xff));
        }
    }
    let vertex_count_guess = sections
        .iter()
        .map(|s| s.1)
        .filter(|&o| o > p0 && (o as usize) <= b.len())
        .min()
        .map(|o| (o - p0) / stride);
    Some(MeshBlobHeader {
        sections,
        position_base: if float_positions { [0.0; 3] } else { [f32le(b, 0x60), f32le(b, 0x64), f32le(b, 0x68)] },
        position_step: if float_positions { [0.0; 3] } else { [f32le(b, 0x70), f32le(b, 0x74), f32le(b, 0x78)] },
        w: if float_positions { 0.0 } else { f32le(b, 0x7c) },
        unk_5c: u32le(b, 0x5c),
        vertex_count_guess,
        float_positions,
    })
}

pub fn find_buffers(r: &Resource) -> Vec<GfxBuffer> {
    let mut v = Vec::new();
    let mut p = 0usize;
    while p + 0x20 <= r.sys.len() {
        let ptr = r.u64(p + 0x18);
        let k = r.u16(p + 0x0E);
        if ptr >> 28 == 6 && r.u16(p + 0x0C) == 4 && (k == 8 || k == 9) {
            let dw = r.u32(p + 8) as u64;
            if let Some(go) = r.gfx_off(ptr) {
                let bytes = dw * 4;
                let mesh_blob = r.gfx.get(go..(go + bytes as usize).min(r.gfx.len())).and_then(parse_mesh_blob);
                v.push(GfxBuffer {
                    struct_off: p as u64,
                    gfx_off: go as u64,
                    bytes,
                    flags: r.u32(p + 0x10),
                    kind_hint: k,
                    mesh_blob,
                });
                p += 0x20;
                continue;
            }
        }
        p += 8;
    }
    v
}

pub fn strings(sys: &[u8], min: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for &c in sys {
        if (0x20..0x7f).contains(&c) {
            cur.push(c);
        } else {
            if cur.len() >= min && c == 0 {
                let s = String::from_utf8_lossy(&cur).to_string();
                if s.chars().any(|c| c.is_ascii_alphabetic()) && !out.contains(&s) {
                    out.push(s);
                }
            }
            cur.clear();
        }
    }
    out
}

/// Model-space bbox of a drawable or fragment resource (system page only).
/// Drawables keep it at +0x30 (min) / +0x40 (max) of the root. A fragment
/// root has other data there; its drawable is at the pointer in +0x18.
pub fn drawable_bounds(r: &Resource) -> Option<[[f32; 3]; 2]> {
    let at = |o| bounds_at(r, o);
    if find_resource_name(&r.sys).map_or(false, |t| t.1 == "ft") {
        return r.sys_off(r.u64(0x18)).and_then(at).or_else(|| at(0));
    }
    at(0)
}

/// Apply the same validation to root and decoded geometry bounds.
fn sane_bounds(b: [[f32; 3]; 2]) -> Option<[[f32; 3]; 2]> {
    let sane = |v: f32| v.is_finite() && v.abs() < 1e5 && (v == 0.0 || v.abs() > 1e-20);
    (b.iter().flatten().all(|&v| sane(v)) && (0..3).all(|k| b[1][k] >= b[0][k])
        && (0..3).any(|k| b[1][k] - b[0][k] > 1e-3)).then_some(b)
}

fn bounds_at(r: &Resource, o: usize) -> Option<[[f32; 3]; 2]> {
    if r.sys.len() < o + 0x4c { return None; }
    sane_bounds([[r.f32(o + 0x30), r.f32(o + 0x34), r.f32(o + 0x38)],
        [r.f32(o + 0x40), r.f32(o + 0x44), r.f32(o + 0x48)]])
}

/// Bounds for a selected member prefer its highest populated LOD's geometry.
/// Ordinary drawables/fragments retain their existing root bounds behaviour.
pub fn model_bounds(r: &Resource, member: Option<&str>) -> Option<[[f32; 3]; 2]> {
    let Some(name) = member else { return drawable_bounds(r) };
    let members = dictionary_members(r);
    let index = members.iter().position(|m| m.name == name)?;
    let bufs = find_buffers(r);
    let geoms = find_geometries(r, &bufs);
    let models = find_models(r, &geoms);
    let lod = models.iter().filter(|m| m.member == Some(index as u32)).map(|m| m.lod).min();
    let mut b = [[f32::MAX; 3], [f32::MIN; 3]];
    for m in models.iter().filter(|m| m.member == Some(index as u32) && Some(m.lod) == lod) {
        for &gi in &m.geometries {
            let buf = &bufs[geoms[gi].vertex_buffer];
            if let Some(h) = &buf.mesh_blob {
                let end = (buf.gfx_off + buf.bytes).min(r.gfx.len() as u64) as usize;
                if let Some(bytes) = r.gfx.get(buf.gfx_off as usize..end) {
                    let ib = &bufs[geoms[gi].index_buffer];
                    let ib_end = (ib.gfx_off + ib.bytes).min(r.gfx.len() as u64) as usize;
                    let indices = r.gfx.get(ib.gfx_off as usize..ib_end).unwrap_or_default();
                    for p in decode_mesh(bytes, h, indices).positions {
                        if !p.iter().all(|v| v.is_finite()) { return bounds_at(r, members[index].root); }
                        for k in 0..3 { b[0][k] = b[0][k].min(p[k]); b[1][k] = b[1][k].max(p[k]); }
                    }
                }
            }
        }
    }
    sane_bounds(b).or_else(|| bounds_at(r, members[index].root))
}

/// Keep only the assets referenced by one dictionary member and remap indices.
pub fn select_member(r: &Resource, info: &mut DrawableInfo, name: &str) -> anyhow::Result<()> {
    use std::collections::{BTreeSet, HashMap};
    let index = info.members.iter().position(|n| n == name)
        .ok_or_else(|| anyhow::anyhow!("no drawable member {name}"))?;
    info.models.retain(|m| m.member == Some(index as u32));
    info.name = Some(name.to_string());
    let root = dictionary_members(r)[index].root;
    info.bounds_raw = (0..8).map(|i| r.f32(root + 0x2c + i * 4)).collect();
    info.bounds = model_bounds(r, Some(name));
    // Model shader indices are local to the member's shader group. The
    // resource-wide longest run may belong to a different drawable.
    if let Some(array) = r.sys_off(r.u64(root + 0x10)).and_then(|s| r.sys_off(r.u64(s + 0x10))) {
        let shaders = shaders_at(r, array);
        if !shaders.is_empty() {
            info.shaders = shaders;
        }
    }
    let shader_ids: BTreeSet<usize> = info.models.iter().flat_map(|m| m.shader_indices.iter().map(|&i| i as usize)).collect();
    let mut shader_map = HashMap::new();
    info.shaders = info.shaders.iter().enumerate().filter(|(i, _)| shader_ids.contains(i)).map(|(i, s)| {
        let mut s = s.clone(); s.index = shader_map.len(); shader_map.insert(i, s.index); s
    }).collect();
    for m in &mut info.models { for i in &mut m.shader_indices { *i = shader_map.get(&(*i as usize)).copied().unwrap_or(u16::MAX as usize) as u16; } }
    let geom_ids: BTreeSet<usize> = info.models.iter().flat_map(|m| m.geometries.iter().copied()).collect();
    let geom_map: HashMap<usize, usize> = geom_ids.iter().enumerate().map(|(new, &old)| (old, new)).collect();
    info.geometries = geom_ids.iter().map(|&i| info.geometries[i].clone()).collect();
    for m in &mut info.models { for i in &mut m.geometries { *i = geom_map[i]; } }
    let buf_ids: BTreeSet<usize> = info.geometries.iter().flat_map(|g| [g.vertex_buffer, g.index_buffer]).collect();
    let buf_map: HashMap<usize, usize> = buf_ids.iter().enumerate().map(|(new, &old)| (old, new)).collect();
    info.buffers = buf_ids.iter().map(|&i| info.buffers[i].clone()).collect();
    for g in &mut info.geometries { g.vertex_buffer = buf_map[&g.vertex_buffer]; g.index_buffer = buf_map[&g.index_buffer]; }
    let hashes: BTreeSet<u32> = info.shaders.iter().flat_map(|s| &s.textures).filter_map(|t| u32::from_str_radix(&t.hash32, 16).ok()).collect();
    // Embedded texture slots point straight to texture structs; external
    // references use hashes. Keep both forms, including unnamed embedded data.
    let embedded_offsets: BTreeSet<u64> = info.shaders.iter().flat_map(|s| {
        let slots = r.sys_off(r.u64(s.record_off as usize + 0x10));
        (0..s.param_hashes.len()).filter_map(move |i| slots.and_then(|at| r.sys_off(r.u64(at + 8 * i))).map(|at| at as u64))
    }).collect();
    info.embedded_textures.retain(|t| embedded_offsets.contains(&t.struct_off) || hashes.contains(&crate::meta7a::joaat(&t.name)));
    Ok(())
}

pub fn describe(r: &Resource) -> DrawableInfo {
    let nt = find_resource_name(&r.sys);
    let bounds_raw = if r.sys.len() >= 0x4c { (0..8).map(|i| r.f32(0x2c + i * 4)).collect() } else { vec![] };
    let buffers = find_buffers(r);
    let geometries = find_geometries(r, &buffers);
    DrawableInfo {
        members: dictionary_members(r).into_iter().map(|m| m.name).collect(),
        name: nt.as_ref().map(|x| x.0.clone()),
        tag: nt.map(|x| x.1),
        bounds_raw,
        bounds: drawable_bounds(r),
        models: find_models(r, &geometries),
        shaders: find_shaders(r),
        geometries,
        buffers,
        embedded_textures: crate::texture::find_textures(r),
        skeleton: find_skeleton(r),
        strings: strings(&r.sys, 4)
            .into_iter()
            .filter(|s| s.len() >= 4 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.' || c == b'#') && s.bytes().any(|c| c.is_ascii_lowercase()))
            .take(4000)
            .collect(),
    }
}

/// Decode the packed positions of a mesh blob. Each vertex is one u64 at
/// 0x80 + 8*i. x and y are 24-bit: high 16 bits at 16..31 (x) and 32..47
/// (y), low bytes at 0..7 (x) and 8..15 (y). z is 16-bit at 48..63.
pub fn decode_positions(b: &[u8], h: &MeshBlobHeader) -> Vec<[f32; 3]> {
    let n = h.vertex_count_guess.unwrap_or(0) as usize;
    let mut v = Vec::with_capacity(n);
    if h.float_positions {
        for i in 0..n {
            let o = 0x60 + 12 * i;
            if o + 12 > b.len() { break }
            v.push([f32le(b, o), f32le(b, o + 4), f32le(b, o + 8)]);
        }
        return v;
    }
    for i in 0..n {
        let o = 0x80 + 8 * i;
        let Some(q) = b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap())) else { break };
        let (bx, sx) = (h.position_base, h.position_step);
        v.push([
            ((((q >> 16) & 0xffff) << 8) | (q & 0xff)) as f32 * sx[0] + bx[0],
            ((((q >> 32) & 0xffff) << 8) | ((q >> 8) & 0xff)) as f32 * sx[1] + bx[1],
            (q >> 48) as f32 * sx[2] + bx[2],
        ]);
    }
    v
}

/// A decoded mesh (one geometry), RAGE space (Z-up, metres).
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    /// (vertex-stream slot, UVs). Slots 3, 4, 14, 15 = UV0..UV3.
    pub uvs: Vec<(u32, Vec<[f32; 2]>)>,
    /// Slot 1 RGBA8 (vertex colour).
    pub colors: Option<Vec<[u8; 4]>>,
    /// The second colour stream (slot 12), as stored.
    pub colors1: Option<Vec<[u8; 4]>>,
    /// Raw stream 13 (4 bytes per vertex); on people byte 0 is the vertex's
    /// region for the hide masks of clothes.
    pub regions: Option<Vec<[u8; 4]>>,
    pub indices: Vec<u32>,
    /// Triangles whose winding was flipped to agree with stored normals.
    pub flipped: usize,
    /// Triangles dropped (index out of range or degenerate).
    pub dropped: usize,
    /// Vertices whose stored normal word held no normal (bit 31 clear);
    /// their normals were rebuilt from the faces around them.
    pub rebuilt_normals: usize,
    /// Model axis held by each quantised position slot (x, y, z slot).
    /// [0, 1, 2] = identity. The encoder puts the flattest axis in the
    /// 16-bit z slot and rotates the others cyclically.
    pub axis_order: [usize; 3],
    /// Skin joints per vertex (skeleton bone indices). Stream 8: format
    /// 0x25 = 4 x u8 blend indices; format 0x00 is sized per vertex:
    /// 1 byte = one u8 bone, 2 = one u16 bone (rigid), 4 = 4 x u8,
    /// 8 = 4 x u16 blend indices. Format 0x4A = 4 x u16 blend indices
    /// (vehicle body and trim meshes). Format 0x8C (ped heads and clothing) = 4 x
    /// u32 per vertex, the joint index in the low 12 bits of each; in stream
    /// 8 bits 12-15 and the high u16 hold other per-vertex data (on a
    /// jacket, 0 of 82,042 weighted low-12-bit indices fall outside the bone
    /// palette; the full low u16 misses on 26 %).
    pub joints: Option<Vec<[u16; 4]>>,
    /// Skin weights per vertex (u8, sum 255). Stream 6 (format 0x26) when
    /// stream 8 has 4 indices; otherwise (255, 0, 0, 0).
    pub weights: Option<Vec<[u8; 4]>>,
    /// Second influence set (influences 5-8): stream 9 (format 0x25, 4 x u8
    /// joint indices, or 0x8C next to a 0x8C stream 8) and stream 7 (format 0x26, weights). Seen on ped
    /// meshes; the 8 weights together sum to 255 and are sorted descending.
    pub joints1: Option<Vec<[u16; 4]>>,
    pub weights1: Option<Vec<[u8; 4]>>,
    /// Format code of the joint stream (stream 8), when the mesh has one.
    pub joint_format: Option<u32>,
    /// Tangents (x, y, z, w), model space like the normals: stream 11,
    /// format 0x27 = R10G10B10A2 (xyz = v / 1023 * 2 - 1, A2 = 3 when the
    /// bitangent is flipped, so w = -1). Orthonormalised against the normal.
    /// The frame follows the SECOND UV set where a mesh has two (rhino_hi:
    /// agrees with UV1 on 100 % of the surface, with UV0 on 49 %; ped jeans
    /// 99.9 % / 93.5 %), so it is not the frame of a normal map sampled on
    /// UV0; `cross(n, t) * w` runs along +v of that set.
    pub tangents: Option<Vec<[f32; 4]>>,
}

/// Half-width (m) given to cable ribbons, which the game widens in its
/// cable shader. Power and phone lines are a few centimetres thick.
pub const CABLE_RADIUS: f32 = 0.02;

/// Streams that hold texture coordinates, in UV-set order.
pub const UV_SLOTS: [u32; 4] = [3, 4, 14, 15];

/// The UV stream in `slot` of a mesh blob with `v` vertices: 2 x s16 (1.0 =
/// 8192, format 0x28) or 2 x f32 (0x42). None when the blob has no such
/// stream or it is in another format.
pub fn decode_uv_stream(blob: &[u8], h: &MeshBlobHeader, slot: u32, v: usize) -> Option<Vec<[f32; 2]>> {
    let &(_, off, fmt) = h.sections.iter().find(|s| s.0 == slot)?;
    let off = off as usize;
    match fmt {
        0x28 => blob.get(off..off + 4 * v).map(|b| {
            b.chunks_exact(4)
                .map(|c| [i16::from_le_bytes([c[0], c[1]]) as f32 / 8192.0, i16::from_le_bytes([c[2], c[3]]) as f32 / 8192.0])
                .collect()
        }),
        0x42 => blob.get(off..off + 8 * v).map(|b| {
            b.chunks_exact(8)
                .map(|c| [f32::from_le_bytes(c[0..4].try_into().unwrap()), f32::from_le_bytes(c[4..8].try_into().unwrap())])
                .collect()
        }),
        _ => None,
    }
}

/// Stream 11 (format 0x27): R10G10B10A2 tangent. Checked against tangents
/// computed from UV0 (mean |dot| 1.000) and handedness (A2 vs UV winding,
/// correlation 0.999) on a map piece.
fn tangent_decode(w: u32, n: Option<[f32; 3]>) -> [f32; 4] {
    let c = |s: u32| ((w >> s) & 1023) as f32 / 1023.0 * 2.0 - 1.0;
    let mut t = [c(0), c(10), c(20)];
    if let Some(n) = n {
        let d = t[0] * n[0] + t[1] * n[1] + t[2] * n[2];
        for k in 0..3 {
            t[k] -= d * n[k];
        }
        if t.iter().map(|x| x * x).sum::<f32>() < 1e-8 {
            // Degenerate: any unit vector perpendicular to the normal.
            t = if n[0].abs() < 0.9 { [1.0 - n[0] * n[0], -n[0] * n[1], -n[0] * n[2]] } else { [-n[1] * n[0], 1.0 - n[1] * n[1], -n[1] * n[2]] };
        }
    }
    let l = t.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    let sign = if (w >> 31) & 1 == 1 { -1.0 } else { 1.0 };
    [t[0] / l, t[1] / l, t[2] / l, sign]
}

/// Normal word (stream 2, format 0x21): dual-mode 32-bit packed octahedral
/// normal switched by bit 31:
/// - `w >> 31 == 1`: 10+10-bit unsigned octahedral normal in `bits[9:0]` (x)
///   and `bits[19:10]` (y).
/// - `w >> 31 == 0` (non-zero): 8+8-bit unsigned octahedral normal in
///   `bits[7:0]` (x) and `bits[15:8]` (y).
/// Only an all-zero word (`w == 0`) carries no stored normal and is rebuilt
/// from oriented face normals.
fn octa_decode_checked(w: u32) -> Option<[f32; 3]> {
    if w == 0 {
        return None;
    }
    if w >> 31 == 1 {
        Some(octa_decode(w))
    } else {
        Some(octa8_decode(w))
    }
}

fn octa_from_xy(x: f32, y: f32) -> [f32; 3] {
    let z = 1.0 - x.abs() - y.abs();
    let t = (-z).max(0.0);
    let x = x + if x >= 0.0 { -t } else { t };
    let y = y + if y >= 0.0 { -t } else { t };
    let l = (x * x + y * y + z * z).sqrt().max(1e-12);
    [x / l, y / l, z / l]
}

fn octa_decode(w: u32) -> [f32; 3] {
    let x = (w & 1023) as f32 / 1023.0 * 2.0 - 1.0;
    let y = ((w >> 10) & 1023) as f32 / 1023.0 * 2.0 - 1.0;
    octa_from_xy(x, y)
}

fn octa8_decode(w: u32) -> [f32; 3] {
    let x = (w & 255) as f32 / 255.0 * 2.0 - 1.0;
    let y = ((w >> 8) & 255) as f32 / 255.0 * 2.0 - 1.0;
    octa_from_xy(x, y)
}

/// Decode the meshlet index buffer into a triangle list (vertex indices).
/// Layout: a 12-byte header (u16 meshlet count, u16 ?, u32 triangle count,
/// u32 remap count); then 16-byte meshlet descriptors from 0x0C (u32 ?,
/// u16 remap start, u16 triangle start, ...); then one u32 per triangle
/// (7 bits per local index, meshlet number from bit 21); then the u16 remap
/// list (local -> vertex index). The two counts are 32-bit: a motorcycle
/// body has 70,057 triangles and 69,901 remap entries. The descriptor's
/// remap start stays 16-bit and wraps there, so it is unwrapped along the
/// (ascending) meshlet order.
pub fn decode_meshlets(ib: &[u8], vertex_count: usize) -> (Vec<u32>, usize) {
    decode_meshlets_with(ib, vertex_count, false)
}

fn decode_meshlets_with(ib: &[u8], vertex_count: usize, preserve_indices: bool) -> (Vec<u32>, usize) {
    let u16at = |o: usize| ib.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize);
    let u32at = |o: usize| ib.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
    let (Some(n), Some(ntri), Some(nremap)) = (u16at(0), u32at(4), u32at(8)) else { return (vec![], 0) };
    let tri0 = 0x0c + 16 * n;
    let ntri = ntri.min(ib.len().saturating_sub(tri0) / 4);
    let rem0 = tri0 + 4 * ntri;
    let mut wrap = 0;
    let mut prev = 0;
    let starts: Vec<usize> = (0..n)
        .map(|k| {
            let s = u16at(0x10 + 16 * k).unwrap_or(0);
            if s < prev {
                wrap += 0x1_0000;
            }
            prev = s;
            s + wrap
        })
        .collect();
    let nremap = nremap.min(ib.len().saturating_sub(rem0) / 2);
    let mut idx = Vec::with_capacity(ntri * 3);
    let mut dropped = 0;
    for t in 0..ntri {
        let Some(w) = ib.get(tri0 + 4 * t..tri0 + 4 * t + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())) else { break };
        let ml = (w >> 21) as usize;
        let Some(&base) = starts.get(ml) else {
            dropped += 1;
            continue;
        };
        let mut tri = [0u32; 3];
        let mut ok = true;
        for (k, sh) in [0u32, 7, 14].iter().enumerate() {
            let local = ((w >> sh) & 0x7f) as usize;
            if preserve_indices && local >= 1 + (u16at(0x0c + 16 * ml).unwrap_or(0) & 0x7f) {
                ok = false;
            }
            let r = base + local;
            match if r < nremap { u16at(rem0 + 2 * r) } else { None } {
                Some(v) if v < vertex_count => tri[k] = v as u32,
                _ => ok = false,
            }
        }
        if ok && (preserve_indices || tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2]) {
            idx.extend_from_slice(&tri);
        } else {
            dropped += 1;
        }
    }
    (idx, dropped)
}

/// Decode a full mesh from a mesh blob and its meshlet index buffer.
pub fn decode_mesh(blob: &[u8], h: &MeshBlobHeader, ib: &[u8]) -> Mesh {
    decode_mesh_with(blob, h, ib, true)
}

/// Read stored packed geometry without repair or virtual cable geometry.
/// Unlike the preview decoder, an incomplete stream is a hard error.
pub(crate) fn decode_mesh_strict(blob: &[u8], h: &MeshBlobHeader, ib: &[u8]) -> anyhow::Result<Mesh> {
    use anyhow::ensure;
    ensure!(!h.float_positions, "float-position and shader-expanded geometry is outside strict export");
    let mode = blob.get(0x6c..0x70).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    ensure!(matches!(mode, Some(0..=2)), "missing or unknown stored position-axis order");
    let vertices = h.vertex_count_guess.unwrap_or(0) as usize;
    ensure!(vertices > 0 && vertices <= 65_536 && blob.len() >= 0x80 + 8 * vertices,
        "incomplete packed position stream");
    ensure!(h.sections.iter().all(|&(_, offset, _)| (offset as usize) < blob.len()), "vertex stream is out of range");

    ensure!(ib.len() >= 12, "incomplete meshlet header");
    let count = u16::from_le_bytes(ib[..2].try_into().unwrap()) as u64;
    let triangles = u32::from_le_bytes(ib[4..8].try_into().unwrap()) as u64;
    let remaps = u32::from_le_bytes(ib[8..12].try_into().unwrap()) as u64;
    ensure!(count > 0 && triangles > 0 && remaps > 0 && 12 + 16 * count + 4 * triangles + 2 * remaps <= ib.len() as u64,
        "incomplete meshlet buffers");

    let mesh = decode_mesh_with(blob, h, ib, false);
    ensure!(mesh.positions.len() == vertices && mesh.positions.iter().flatten().all(|v| v.is_finite()),
        "invalid packed position stream");
    ensure!(mesh.indices.len() as u64 == 3 * triangles && mesh.dropped == 0, "invalid meshlet triangle indices");
    if h.sections.iter().any(|s| s.0 == 2) {
        ensure!(mesh.normals.as_ref().is_some_and(|n| n.len() == vertices &&
            n.iter().all(|p| p.iter().all(|k| k.is_finite()) && p.iter().any(|&k| k != 0.0))),
            "stored normal stream is invalid or unsupported");
    }
    for &(slot, _, _) in &h.sections {
        if UV_SLOTS.contains(&slot) {
            ensure!(mesh.uvs.iter().any(|(s, uv)| *s == slot && uv.len() == vertices && uv.iter().flatten().all(|v| v.is_finite())),
                "invalid or unsupported UV stream {slot}");
        }
    }
    Ok(mesh)
}

fn decode_mesh_with(blob: &[u8], h: &MeshBlobHeader, ib: &[u8], repair: bool) -> Mesh {
    let mut positions = decode_positions(blob, h);
    let v = positions.len();
    let stream = |slot: u32| h.sections.iter().find(|s| s.0 == slot).map(|s| (s.1 as usize, s.2));
    // Vertices whose normal word has no usable normal get a zero normal here
    // (left out of the axis and winding checks) and are rebuilt from the
    // faces at the end.
    let mut invalid: Vec<usize> = Vec::new();
    let mut raw_normal_words: Option<Vec<u32>> = None;
    let mut normals = stream(2).filter(|s| s.1 == 0x21).and_then(|s| blob.get(s.0..s.0 + 4 * v)).map(|b| {
        let mut words = if repair { Vec::with_capacity(v) } else { Vec::new() };
        let out = b
            .chunks_exact(4)
            .enumerate()
            .map(|(i, c)| {
                let w = u32::from_le_bytes(c.try_into().unwrap());
                if repair {
                    words.push(w);
                }
                match octa_decode_checked(w) {
                    Some(n) => n,
                    None => {
                        invalid.push(i);
                        [0.0; 3]
                    }
                }
            })
            .collect::<Vec<_>>();
        if repair {
            raw_normal_words = Some(words);
        }
        out
    });
    let mut uvs = Vec::new();
    for slot in UV_SLOTS {
        if let Some(uv) = decode_uv_stream(blob, h, slot, v) {
            uvs.push((slot, uv));
        }
    }
    let colors = stream(1)
        .filter(|s| s.1 == 0x26)
        .and_then(|s| blob.get(s.0..s.0 + 4 * v))
        .map(|b| b.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect());
    let colors1: Option<Vec<[u8; 4]>> = stream(12)
        .filter(|s| s.1 == 0x26)
        .and_then(|s| blob.get(s.0..s.0 + 4 * v))
        .map(|b| b.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect());
    let regions: Option<Vec<[u8; 4]>> = stream(13)
        .filter(|s| s.1 == 0x26)
        .and_then(|s| blob.get(s.0..s.0 + 4 * v))
        .map(|b| b.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect());
    let (mut indices, dropped) = decode_meshlets_with(ib, v, !repair);
    // Stream 8 is sized per vertex: the next section's offset (or the blob
    // end) minus this one, over the vertex count, gives its width.
    let width = |slot: u32| -> usize {
        let Some((o, _)) = stream(slot) else { return 0 };
        let next = h.sections.iter().map(|s| s.1 as usize).filter(|&x| x > o).min().unwrap_or(blob.len());
        if v == 0 { 0 } else { (next.min(blob.len()) - o) / v }
    };
    let u16le = |c: &[u8]| u16::from_le_bytes([c[0], c[1]]);
    let quad_u32 = |b: &[u8]| -> Vec<[u16; 4]> { b.chunks_exact(16).map(|c| [0, 4, 8, 12].map(|k| u16le(&c[k..]) & 0x0fff)).collect() };
    let jw = width(8);
    let joints: Option<Vec<[u16; 4]>> = match stream(8) {
        Some((o, 0x25)) => blob.get(o..o + 4 * v).map(|b| b.chunks_exact(4).map(|c| [c[0] as u16, c[1] as u16, c[2] as u16, c[3] as u16]).collect()),
        // 4 x u32 (peds): joint index in the low 12 bits of each
        Some((o, 0x8c)) => blob.get(o..o + 16 * v).map(quad_u32),
        // one u16 bone per vertex (rigid, skeletons over 255 bones)
        Some((o, 0x00)) if (2..4).contains(&jw) => blob.get(o..o + 2 * v).map(|b| b.chunks_exact(2).map(|c| [u16le(c), 0, 0, 0]).collect()),
        // 4 x u16 blend indices (0x4A: vehicle bodies and trim on skeletons
        // over 255 bones, weights in stream 6)
        Some((o, 0x4a)) => blob.get(o..o + 8 * v).map(|b| b.chunks_exact(8).map(|c| [u16le(&c[0..]), u16le(&c[2..]), u16le(&c[4..]), u16le(&c[6..])]).collect()),
        Some((o, 0x00)) if (8..16).contains(&jw) => blob.get(o..o + 8 * v).map(|b| b.chunks_exact(8).map(|c| [u16le(&c[0..]), u16le(&c[2..]), u16le(&c[4..]), u16le(&c[6..])]).collect()),
        // 4 x u8 blend indices in a format-0 stream
        Some((o, 0x00)) if (4..8).contains(&jw) => blob.get(o..o + 4 * v).map(|b| b.chunks_exact(4).map(|c| [c[0] as u16, c[1] as u16, c[2] as u16, c[3] as u16]).collect()),
        Some((o, 0x00)) if jw < 2 => blob.get(o..o + v).map(|b| b.iter().map(|&j| [j as u16, 0, 0, 0]).collect()),
        _ => None,
    };
    let blend = joints.is_some() && (matches!(stream(8).map(|s| s.1), Some(0x25 | 0x8c | 0x4a)) || (4..16).contains(&jw));
    let weights: Option<Vec<[u8; 4]>> = joints.as_ref().map(|j| {
        if blend {
            stream(6)
                .filter(|s| s.1 == 0x26)
                .and_then(|s| blob.get(s.0..s.0 + 4 * v))
                .map(|b| b.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect())
                .unwrap_or_else(|| vec![[255, 0, 0, 0]; j.len()])
        } else {
            vec![[255, 0, 0, 0]; j.len()]
        }
    });
    // Influences 5-8 (peds): only next to a 4-index blend set.
    let quad = |slot: u32, fmt: u32| stream(slot).filter(|s| s.1 == fmt).and_then(|s| blob.get(s.0..s.0 + 4 * v)).map(|b| b.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect::<Vec<[u8; 4]>>());
    let second = match stream(8).map(|s| s.1) {
        Some(0x25) if blend => quad(9, 0x25).map(|j| j.iter().map(|c| c.map(|x| x as u16)).collect::<Vec<_>>()),
        Some(0x8c) if blend => stream(9).filter(|s| s.1 == 0x8c).and_then(|s| blob.get(s.0..s.0 + 16 * v)).map(quad_u32),
        _ => None,
    };
    let (joints1, weights1) = match (second, quad(7, 0x26)) {
        (Some(j), Some(w)) if w.iter().any(|x| x.iter().any(|&y| y > 0)) => (Some(j), Some(w)),
        _ => (None, None),
    };
    if std::env::var_os("SIXNG_DEBUG_SKIN").is_some() {
        eprintln!("skin: v={v} stream8 fmt={:?} width={jw} max={:?}", stream(8).map(|s| s.1), joints.as_ref().map(|j| j.iter().flatten().max().copied()));
    }
    // Undo the axis rotation of the position quantiser: the header's u32 at
    // +0x6C says which order was used (2 = identity, 1 / 0 = rotated, see
    // below). Only when it holds another value is the order picked by how
    // well the faces agree with the stored (model-space) normals.
    // Cables: float positions, slot 2 = unit direction along the wire, UV0.x
    // = +-1 = which side the shader pushes the vertex to. Each vertex pair
    // shares a position, so the stored ribbons have zero width. Widen them
    // here into two crossed ribbons (horizontal and vertical) so the wire is
    // visible without the cable shader.
    if repair && h.float_positions {
        let dir: Option<Vec<[f32; 3]>> = stream(2).filter(|s| s.1 == 0x63).and_then(|s| blob.get(s.0..s.0 + 12 * v)).map(|b| {
            b.chunks_exact(12).map(|c| [f32le(c, 0), f32le(c, 4), f32le(c, 8)]).collect()
        });
        let side: Option<Vec<f32>> = uvs.iter().find(|u| u.0 == 3).map(|u| u.1.iter().map(|x| x[0]).collect());
        if let (Some(dir), Some(side)) = (dir, side) {
            // Every position appears exactly twice (one vertex per side).
            let mut seen: std::collections::HashMap<[u32; 3], u32> = std::collections::HashMap::new();
            for p in &positions {
                *seen.entry(p.map(f32::to_bits)).or_default() += 1;
            }
            let paired = v >= 4 && seen.values().all(|&c| c == 2);
            if paired && side.iter().all(|s| (s.abs() - 1.0).abs() < 1e-3) {
                let norm = |a: [f32; 3]| { let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt(); if l < 1e-6 { None } else { Some([a[0] / l, a[1] / l, a[2] / l]) } };
                let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                let mut pos2 = Vec::with_capacity(2 * v);
                let mut nrm2 = Vec::with_capacity(2 * v);
                let mut pos_v = Vec::with_capacity(v);
                let mut nrm_v = Vec::with_capacity(v);
                for i in 0..v {
                    let t = norm(dir[i]).unwrap_or([1.0, 0.0, 0.0]);
                    let hz = norm(cross(t, [0.0, 0.0, 1.0])).unwrap_or([1.0, 0.0, 0.0]);
                    let vt = norm(cross(hz, t)).unwrap_or([0.0, 0.0, 1.0]);
                    let (p, s) = (positions[i], side[i] * CABLE_RADIUS);
                    pos2.push([p[0] + s * hz[0], p[1] + s * hz[1], p[2] + s * hz[2]]);
                    nrm2.push(vt);
                    pos_v.push([p[0] + s * vt[0], p[1] + s * vt[1], p[2] + s * vt[2]]);
                    nrm_v.push(hz);
                }
                pos2.extend(pos_v);
                nrm2.extend(nrm_v);
                let n0 = indices.len();
                for k in 0..n0 { let x = indices[k] + v as u32; indices.push(x); }
                for u in uvs.iter_mut() { let c = u.1.clone(); u.1.extend(c); }
                let colors: Option<Vec<[u8; 4]>> = colors.map(|c: Vec<[u8; 4]>| { let mut d = c.clone(); d.extend(c); d });
                let colors1: Option<Vec<[u8; 4]>> = colors1.map(|c: Vec<[u8; 4]>| { let mut d = c.clone(); d.extend(c); d });
                let regions: Option<Vec<[u8; 4]>> = regions.map(|c: Vec<[u8; 4]>| { let mut d = c.clone(); d.extend(c); d });
                return Mesh { positions: pos2, normals: Some(nrm2), uvs, colors, colors1, regions, indices, flipped: 0, dropped, axis_order: [0, 1, 2], joints: None, weights: None, joints1: None, weights1: None, joint_format: None, tangents: None, rebuilt_normals: 0 };
            }
        }
    }
    // Float-position meshes (water planes) keep 3 x f32 normals in slot 2.
    if normals.is_none() && h.float_positions {
        normals = stream(2).filter(|s| s.1 == 0x63).and_then(|s| blob.get(s.0..s.0 + 12 * v)).map(|b| {
            b.chunks_exact(12).map(|c| { let n = [f32le(c, 0), f32le(c, 4), f32le(c, 8)]; let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12); [n[0] / l, n[1] / l, n[2] / l] }).collect()
        });
    }
    let mode = if h.float_positions { 2 } else { blob.get(0x6c..0x70).map(|x| u32::from_le_bytes(x.try_into().unwrap())).unwrap_or(2) };
    // The three cyclic orders first (the header hints between them), then
    // the three swaps, which some building drawables use (wall panels
    // came out lying flat with only the cyclic orders).
    let orders: [[usize; 3]; 6] = [[0, 1, 2], [2, 0, 1], [1, 2, 0], [0, 2, 1], [2, 1, 0], [1, 0, 2]];
    // +0x6C is the model axis held in the flat 16-bit slot: 0 = x (slots
    // hold z, y, x: a swap), 1 = y (z, x, y), 2 = z (identity). Checked on
    // dn_14_structure_03_b: the hinted order scores ~1.0 against the normals
    // on every geometry.
    //
    // The header is taken at its word. An earlier rule switched to another
    // order when its faces agreed more than 0.05 better with the normals;
    // over 36,305 sampled meshes that switched 114, and all 7 that could be
    // checked another way (against the model's other LODs, its bounds or
    // matching parts) were right before the switch: a handcuffs chain of
    // 52,586 triangles, one ped head of 55, helicopter rotor-blade pieces.
    // The switches came from meshes with few usable normals (often 1-20
    // scored triangles) or normals that fit no order (best score 0.5-0.7).
    let hinted = match mode { 1 => 1, 0 => 4, _ => 0 };
    let known = h.float_positions || mode <= 2;
    let mut axis_order = orders[hinted];
    if let Some(n) = &normals {
        let score = |o: &[usize; 3]| -> f32 {
            let mut sum = 0.0;
            let mut cnt = 0usize;
            for t in indices.chunks_exact(3).step_by(1 + indices.len() / 3 / 4000) {
                let m = |i: u32| { let p = positions[i as usize]; let mut q = [0f32; 3]; for k in 0..3 { q[o[k]] = p[k]; } q };
                let (a, b, c) = (m(t[0]), m(t[1]), m(t[2]));
                let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let f = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
                let nn: Vec<f32> = (0..3).map(|k| n[t[0] as usize][k] + n[t[1] as usize][k] + n[t[2] as usize][k]).collect();
                let lf = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
                let ln = (nn[0] * nn[0] + nn[1] * nn[1] + nn[2] * nn[2]).sqrt();
                if lf > 0.0 && ln > 0.0 {
                    sum += ((f[0] * nn[0] + f[1] * nn[1] + f[2] * nn[2]) / (lf * ln)).abs();
                    cnt += 1;
                }
            }
            if cnt == 0 { 0.0 } else { sum / cnt as f32 }
        };
        let sh = score(&orders[hinted]);
        if std::env::var_os("SIXNG_DEBUG_AXIS").is_some() {
            eprintln!("axis: v={v} mode={mode} scores={:?}", orders.iter().map(|o| (score(o) * 1000.0).round() / 1000.0).collect::<Vec<_>>());
        }
        if !known {
            let (bi, _) = orders.iter().enumerate().map(|(i, o)| (i, score(o))).fold((hinted, sh), |a, b| if b.1 > a.1 + 0.05 { b } else { a });
            axis_order = orders[bi];
        }
    }
    if axis_order != [0, 1, 2] {
        for p in positions.iter_mut() {
            let d = *p;
            for k in 0..3 { p[axis_order[k]] = d[k]; }
        }
    }
    // Orient triangles consistently (valid vertex normals first, then manifold
    // position-edge BFS for all-invalid clusters) and rebuild invalid normals
    // across UV/meshlet seams from all oriented neighbor faces.
    let (flipped, rebuilt_normals) = match normals.as_mut() {
        Some(n) if repair => orient_and_rebuild_normals(&positions, n, &mut indices, &invalid, raw_normal_words.as_deref()),
        Some(_) => (0, 0),
        None => (0, 0),
    };
    let tangents = stream(11).filter(|s| s.1 == 0x27).and_then(|s| blob.get(s.0..s.0 + 4 * v)).map(|b| {
        b.chunks_exact(4)
            .enumerate()
            .map(|(i, c)| tangent_decode(u32::from_le_bytes(c.try_into().unwrap()), normals.as_ref().map(|n| n[i])))
            .collect::<Vec<_>>()
    });
    let joint_format = stream(8).map(|s| s.1);
    Mesh { positions, normals, uvs, colors, colors1, regions, indices, flipped, dropped, axis_order, joints, weights, joints1, weights1, joint_format, tangents, rebuilt_normals }
}

#[inline]
fn octa_payload(w: u32) -> u32 {
    if w >> 31 == 1 { w & 0x000f_ffff } else { w & 0xffff }
}

/// Orient triangle winding consistently against valid stored vertex normals,
/// propagating consistent half-edge winding via strictly manifold (`deg == 2`)
/// quantized-position-edge BFS into all-`invalid` triangle clusters, then
/// detect & rebuild invalid / inverted / proximity-transferred fold normals
/// via same-hemisphere area-weighted face-normal welding across UV and meshlet
/// seams (`O(V + T)`).
fn orient_and_rebuild_normals(
    positions: &[[f32; 3]],
    normals: &mut [[f32; 3]],
    indices: &mut [u32],
    invalid: &[usize],
    raw_normal_words: Option<&[u32]>,
) -> (usize, usize) {
    let v = positions.len();
    let nt = indices.len() / 3;
    if v == 0 || nt == 0 {
        return (0, 0);
    }

    let mut is_invalid = vec![false; v];
    for &i in invalid {
        if i < v {
            is_invalid[i] = true;
        }
    }

    // Quantize positions to 0.01 mm (10 um) so coincident meshlet-split & UV-seam
    // vertices connect without colliding tight anatomical features (eyelids/lips).
    let key = |p: [f32; 3]| [(p[0] * 1e5).round() as i64, (p[1] * 1e5).round() as i64, (p[2] * 1e5).round() as i64];
    let mut pos_map: std::collections::HashMap<[i64; 3], u32> = std::collections::HashMap::with_capacity(v);
    let mut pos_id: Vec<u32> = Vec::with_capacity(v);
    for &p in positions {
        let next = pos_map.len() as u32;
        let id = *pos_map.entry(key(p)).or_insert(next);
        pos_id.push(id);
    }

    let face_normal = |t: &[u32]| -> [f32; 3] {
        let (a, b, c) = (positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]);
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]]
    };

    // Pre-Pass 1 guard: some drawables store non-zero upper payload bits (e.g.
    // bit 31 = 1 + tangent bits) with an all-zero octahedral payload that
    // decodes to `(0, 0, -1)` across an entire curved surface. If left valid
    // during Pass 1, those placeholder south-pole vectors can flip a curved
    // shell inside-out. Detect unpopulated zero-payload runs via the
    // orientation-invariant check `|fn_unit.z| < 0.7` so genuine flat `-Z`
    // undersides stay untouched while unpopulated buffers are marked invalid
    // before Pass 1 voting.
    if let Some(words) = raw_normal_words.filter(|w| w.len() == v) {
        let zero_octa: Vec<usize> = words
            .iter()
            .enumerate()
            .filter_map(|(i, &w)| (!is_invalid[i] && w != 0 && octa_payload(w) == 0).then_some(i))
            .collect();
        if zero_octa.len() >= 16 {
            let mut raw_acc = vec![[0.0f32; 3]; v];
            for t in indices.chunks_exact(3) {
                let f = face_normal(t);
                for &vi in t {
                    let e = &mut raw_acc[vi as usize];
                    for k in 0..3 {
                        e[k] += f[k];
                    }
                }
            }
            let mut active = 0usize;
            let mut non_south = 0usize;
            for &i in &zero_octa {
                let a = raw_acc[i];
                let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
                if l > 1e-12 {
                    active += 1;
                    if (a[2] / l).abs() < 0.7 {
                        non_south += 1;
                    }
                }
            }
            if active >= 16 && non_south * 2 > active {
                for i in zero_octa {
                    is_invalid[i] = true;
                }
            }
        }
    }

    // Pass 1: Build strictly manifold (`deg == 2`) quantized-position edge
    // adjacency and orient each connected manifold component consistently via
    // BFS, then flip the whole component if its area-weighted valid-normal vote
    // is negative. Voting per connected component preserves 100% consistent
    // retail RAGE winding on manifold shells (such as ped heads) instead of
    // punching inside-out holes where a grazing artist-authored normal disagrees
    // with a single face, while still flipping inverted shells and all-invalid
    // triangle clusters consistently.
    #[derive(Clone, Copy)]
    enum EdgeTris {
        One(u32),
        Two(u32, u32),
        NonManifold,
    }
    let mut edges: std::collections::HashMap<(u32, u32), EdgeTris> = std::collections::HashMap::with_capacity(nt * 2);
    for ti in 0..nt {
        let t = &indices[3 * ti..3 * ti + 3];
        let p = [pos_id[t[0] as usize], pos_id[t[1] as usize], pos_id[t[2] as usize]];
        for e in 0..3 {
            let (u, w) = (p[e], p[(e + 1) % 3]);
            if u == w {
                continue;
            }
            let ek = (u.min(w), u.max(w));
            edges
                .entry(ek)
                .and_modify(|slot| {
                    *slot = match *slot {
                        EdgeTris::One(a) if a != ti as u32 => EdgeTris::Two(a, ti as u32),
                        EdgeTris::One(a) => EdgeTris::One(a),
                        _ => EdgeTris::NonManifold,
                    };
                })
                .or_insert(EdgeTris::One(ti as u32));
        }
    }

    let mut flipped = 0usize;
    let mut visited = vec![false; nt];
    let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut comp: Vec<usize> = Vec::new();
    for start in 0..nt {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        queue.push_back(start);
        comp.clear();
        let mut comp_flips = 0usize;
        while let Some(ti) = queue.pop_front() {
            comp.push(ti);
            let p_i = [
                pos_id[indices[3 * ti] as usize],
                pos_id[indices[3 * ti + 1] as usize],
                pos_id[indices[3 * ti + 2] as usize],
            ];
            for e in 0..3 {
                let (u, w) = (p_i[e], p_i[(e + 1) % 3]);
                if u == w {
                    continue;
                }
                let Some(EdgeTris::Two(a, b)) = edges.get(&(u.min(w), u.max(w))).copied() else {
                    continue;
                };
                let tj = if a as usize == ti { b as usize } else { a as usize };
                if visited[tj] {
                    continue;
                }
                let p_j = [
                    pos_id[indices[3 * tj] as usize],
                    pos_id[indices[3 * tj + 1] as usize],
                    pos_id[indices[3 * tj + 2] as usize],
                ];
                // Consistently oriented manifold neighbors traverse their shared
                // edge in opposite directions (`u -> w` in `ti`, `w -> u` in `tj`).
                let same_dir = (0..3).any(|ej| p_j[ej] == u && p_j[(ej + 1) % 3] == w);
                if same_dir {
                    indices[3 * tj..3 * tj + 3].swap(1, 2);
                    comp_flips += 1;
                }
                visited[tj] = true;
                queue.push_back(tj);
            }
        }
        let mut vote = 0.0f64;
        for &ti in &comp {
            let t = &indices[3 * ti..3 * ti + 3];
            let f = face_normal(t);
            let mut nsum = [0.0f32; 3];
            for &vi in t {
                let vi = vi as usize;
                if !is_invalid[vi] {
                    for k in 0..3 {
                        nsum[k] += normals[vi][k];
                    }
                }
            }
            vote += (f[0] * nsum[0] + f[1] * nsum[1] + f[2] * nsum[2]) as f64;
        }
        if vote < 0.0 {
            for &ti in &comp {
                indices[3 * ti..3 * ti + 3].swap(1, 2);
            }
            flipped += comp.len() - comp_flips;
        } else {
            flipped += comp_flips;
        }
    }

    // Compute post-Pass-1 directly-incident area-weighted face normal sums for
    // every vertex once, reused by Tier 1, Tier 2, and Pass 2.
    let mut own_acc: Vec<[f32; 3]> = vec![[0.0; 3]; v];
    for t in indices.chunks_exact(3) {
        let f = face_normal(t);
        for &vi in t {
            let e = &mut own_acc[vi as usize];
            for k in 0..3 {
                e[k] += f[k];
            }
        }
    }
    let own_unit: Vec<Option<[f32; 3]>> = own_acc
        .iter()
        .map(|o| {
            let l = (o[0] * o[0] + o[1] * o[1] + o[2] * o[2]).sqrt();
            (l > 1e-12).then_some([o[0] / l, o[1] / l, o[2] / l])
        })
        .collect();
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

    let initially_invalid = is_invalid.clone();

    // Tier 1 (universal safety net): any vertex whose stored normal points into
    // the back side of its own directly-incident oriented faces (`dot < 0.0`)
    // is corrupted (e.g. copied across a closed lip seam or opposite wall) and
    // is queued for Pass 2 same-hemisphere welded rebuild. Hard-edged creases
    // split vertex indices so every valid hard-edge vertex has `dot > 0` and is
    // untouched.
    let mut tier1_inverted = 0usize;
    for i in 0..v {
        if !is_invalid[i] {
            if let Some(ou) = own_unit[i] {
                if dot3(normals[i], ou) < 0.0 {
                    is_invalid[i] = true;
                    tier1_inverted += 1;
                }
            }
        }
    }

    // Tier 2 (proximity-transferred fold corruption on smooth organic meshes):
    // morphable smooth shells can carry spatial-proximity-transferred normals
    // across tight anatomical creases (closed lips, deeply folded upper eyelids)
    // where adjacent vertices share identical octahedral normal payloads with
    // opposing-fold faces, leaving 25-60 deg (`dot = 0.50..0.93`) alternating
    // errors that become visible facets when unfolded (e.g. eyelid close).
    // Trigger a full same-hemisphere welded smooth rebuild ONLY when:
    //   1. `tier1_inverted >= 8` (significant strictly inverted opposing-fold normals),
    //   2. intentional hard-edge normal splits are < 2% of unique positions
    //      (preserves hard-edged vehicles, buildings, props, and crisp garments), and
    //   3. `transfer_conflicts >= 12` (vertices sharing an exact octahedral
    //      normal payload with an agreeing `dot > 0.70` vertex elsewhere while
    //      disagreeing `dot < 0.60` with their own directly-incident faces).
    if tier1_inverted >= 8 {
        let unique_pos = pos_map.len();
        let mut pos_verts: Vec<Vec<usize>> = vec![Vec::new(); unique_pos];
        for i in 0..v {
            if !initially_invalid[i] && own_unit[i].is_some() {
                pos_verts[pos_id[i] as usize].push(i);
            }
        }
        let mut hard_split_pos = 0usize;
        for grp in &pos_verts {
            if grp.len() < 2 {
                continue;
            }
            'pair: for ai in 0..grp.len() {
                let a = grp[ai];
                let Some(oa) = own_unit[a] else { continue };
                if dot3(normals[a], oa) <= 0.85 {
                    continue;
                }
                for &b in &grp[ai + 1..] {
                    let Some(ob) = own_unit[b] else { continue };
                    if dot3(normals[b], ob) <= 0.85 {
                        continue;
                    }
                    if dot3(normals[a], normals[b]) < 0.75 && dot3(oa, ob) > -0.80 {
                        hard_split_pos += 1;
                        break 'pair;
                    }
                }
            }
        }
        if hard_split_pos * 50 < unique_pos {
            #[derive(Hash, Eq, PartialEq)]
            enum NormalKey {
                Raw(u32),
                Quant([i16; 3]),
            }
            let raw_ok = raw_normal_words.filter(|w| w.len() == v);
            let mut by_key: std::collections::HashMap<NormalKey, Vec<usize>> = std::collections::HashMap::with_capacity(v / 2);
            for i in 0..v {
                if initially_invalid[i] || own_unit[i].is_none() {
                    continue;
                }
                let nk = match raw_ok {
                    Some(words) => {
                        let w = words[i];
                        NormalKey::Raw(((w >> 31) << 20) | octa_payload(w))
                    }
                    None => NormalKey::Quant([
                        (normals[i][0] * 256.0).round() as i16,
                        (normals[i][1] * 256.0).round() as i16,
                        (normals[i][2] * 256.0).round() as i16,
                    ]),
                };
                by_key.entry(nk).or_default().push(i);
            }
            let mut transfer_conflicts = 0usize;
            for grp in by_key.values() {
                if grp.len() < 2 {
                    continue;
                }
                let mut max_dot = f32::NEG_INFINITY;
                for &j in grp {
                    if let Some(oj) = own_unit[j] {
                        let d = dot3(normals[j], oj);
                        if d > max_dot {
                            max_dot = d;
                        }
                    }
                }
                if max_dot > 0.70 {
                    for &i in grp {
                        if let Some(oi) = own_unit[i] {
                            if dot3(normals[i], oi) < 0.60 {
                                transfer_conflicts += 1;
                            }
                        }
                    }
                }
            }
            if transfer_conflicts >= 12 {
                for i in 0..v {
                    if own_unit[i].is_some() {
                        is_invalid[i] = true;
                    }
                }
            }
        }
    }

    // Pass 2: O(V + T) same-hemisphere cross-seam welded normal rebuild across
    // oriented faces. Each rebuilt vertex uses its own directly-incident
    // face-normal sum `own_acc` and only accumulates coincident `pos_id`
    // triangles in the same hemisphere (`dot(f, own_acc) >= -eps`), preventing
    // front/back cancellation on zero-thickness double-sided sheets and closed
    // lip seams while preserving smooth cross-UV/meshlet-seam shading.
    let mut rebuilt_normals = 0usize;
    let inv_verts: Vec<usize> = (0..v).filter(|&i| is_invalid[i]).collect();
    if !inv_verts.is_empty() {
        let mut pos_inv: Vec<Vec<usize>> = vec![Vec::new(); pos_map.len()];
        for (slot, &i) in inv_verts.iter().enumerate() {
            pos_inv[pos_id[i] as usize].push(slot);
        }
        let mut weld_acc: Vec<[f32; 3]> = vec![[0.0; 3]; inv_verts.len()];
        for t in indices.chunks_exact(3) {
            let p0 = pos_id[t[0] as usize] as usize;
            let p1 = pos_id[t[1] as usize] as usize;
            let p2 = pos_id[t[2] as usize] as usize;
            let has_any = !pos_inv[p0].is_empty()
                || (p1 != p0 && !pos_inv[p1].is_empty())
                || (p2 != p0 && p2 != p1 && !pos_inv[p2].is_empty());
            if !has_any {
                continue;
            }
            let f = face_normal(t);
            let f_len2 = f[0] * f[0] + f[1] * f[1] + f[2] * f[2];
            if f_len2 == 0.0 {
                continue;
            }
            let ps = [p0, p1, p2];
            for (c, &p) in ps.iter().enumerate() {
                if (c == 1 && p == p0) || (c == 2 && (p == p0 || p == p1)) {
                    continue;
                }
                for &slot in &pos_inv[p] {
                    let o = own_acc[inv_verts[slot]];
                    let o_len2 = o[0] * o[0] + o[1] * o[1] + o[2] * o[2];
                    let same_hemi = if o_len2 == 0.0 {
                        true
                    } else {
                        let dot = f[0] * o[0] + f[1] * o[1] + f[2] * o[2];
                        dot >= -1e-5 * (f_len2 * o_len2).sqrt()
                    };
                    if same_hemi {
                        let e = &mut weld_acc[slot];
                        for k in 0..3 {
                            e[k] += f[k];
                        }
                    }
                }
            }
        }
        for (slot, &i) in inv_verts.iter().enumerate() {
            let mut g = weld_acc[slot];
            let mut l = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
            if l <= 1e-12 {
                g = own_acc[i];
                l = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
            }
            if l > 0.0 {
                normals[i] = [g[0] / l, g[1] / l, g[2] / l];
                rebuilt_normals += 1;
            }
        }
    }

    (flipped, rebuilt_normals)
}

/// A geometry: a mesh blob paired with its meshlet index buffer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Geometry {
    /// Index into `DrawableInfo::buffers` of the mesh blob.
    pub vertex_buffer: usize,
    /// Index into `DrawableInfo::buffers` of the meshlet index buffer.
    pub index_buffer: usize,
    /// System-page offset of the geometry record (blob pointer at +0x00,
    /// pointer to the index-buffer holder at +0x38).
    pub record_off: u64,
}

/// Pair mesh blobs with their index buffers via the geometry records.
pub fn find_geometries(r: &Resource, bufs: &[GfxBuffer]) -> Vec<Geometry> {
    use std::collections::HashMap;
    let by_struct: HashMap<u64, usize> = bufs.iter().enumerate().map(|(i, b)| (b.struct_off, i)).collect();
    let target = |ptr: u64| -> Option<usize> { r.sys_off(ptr).and_then(|o| by_struct.get(&(o as u64)).copied()) };
    let mut out = Vec::new();
    let mut o = 0;
    while o + 0x40 <= r.sys.len() {
        if let Some(vb) = target(r.u64(o)).filter(|&i| bufs[i].mesh_blob.is_some()) {
            if let Some(holder) = r.sys_off(r.u64(o + 0x38)) {
                if let Some(ib) = target(r.u64(holder)).filter(|&i| bufs[i].mesh_blob.is_none()) {
                    out.push(Geometry { vertex_buffer: vb, index_buffer: ib, record_off: o as u64 });
                }
            }
        }
        o += 8;
    }
    out.sort_by_key(|g| g.vertex_buffer);
    out.dedup_by_key(|g| g.vertex_buffer);
    out
}

/// A model: a group of geometries drawn together, each with a shader index.
/// Struct: +0x00 ptr to an array of geometry-record ptrs, +0x08 u16 count,
/// +0x0A u16 capacity, +0x0C u32 (bone count?), +0x18 ptr to u16 shader
/// indices (one per geometry), +0x2C u8 render-phase bitmask (`grmModel::m_Mask`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    /// Index into `dictionary_members`, absent for ordinary drawables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<u32>,
    pub struct_off: u64,
    /// Indices into `DrawableInfo::geometries`.
    pub geometries: Vec<usize>,
    /// Shader index (into `DrawableInfo::shaders`) for each geometry.
    pub shader_indices: Vec<u16>,
    /// Level of detail (0 = highest), from the drawable's LOD table:
    /// 16-byte entries {ptr to an array of model ptrs, u16 count, u16 cap}.
    /// Ranked by table position; empty levels are not counted.
    #[serde(default)]
    pub lod: usize,
    /// Not in the main drawable's LOD group: a model of an embedded drawable
    /// (fragment child, nested sub-drawable). `lod` is then 0.
    #[serde(default)]
    pub part: bool,
    /// 8-bit render-phase bitmask (`grmModel::m_Mask` at `struct_off + 0x2c`,
    /// i.e. `grmModel + 0x34`). Bit 0 (`0x01`) is the main visible G-Buffer
    /// camera pass; non-zero masks with bit 0 clear identify shadow / reflection
    /// / RT / rainfall / MLO proxy models. Zero when absent (e.g. legacy JSON
    /// or zero-filled synthetic buffers).
    #[serde(default)]
    pub render_mask: u8,
    /// Skinning palette (peds): the vertex joint indices of this model's
    /// geometries index this list of bone name hashes (joaat, sorted
    /// ascending), not the drawable's own bone order. The bones are the
    /// drawable's own (`GM_U01_*` girth helpers) and bones of the shared ped
    /// skeleton, which is not in the file. Model record: +0x0C u16 count,
    /// +0x20 pointer. Vehicle models use these fields for something else
    /// (the list is not ascending), so only an ascending list is taken.
    /// A one-bone palette is a rigid part on that bone (an animal's eyes and
    /// tongue on `SKEL_Head`): its vertices carry no joints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bone_palette: Option<Vec<u32>>,
}

impl Model {
    /// True when this model is a non-GBuffer proxy (`render_mask != 0` with
    /// main-pass bit 0 clear, e.g. shadow / reflection / RT / rainfall proxy).
    pub fn is_proxy(&self) -> bool {
        self.render_mask != 0 && (self.render_mask & 0x01) == 0
    }
}

/// Bone palette of a model record (see `Model::bone_palette`).
fn model_palette(r: &Resource, o: usize) -> Option<Vec<u32>> {
    let n = r.u16(o + 12) as usize;
    if !(1..=1024).contains(&n) {
        return None;
    }
    let p = r.sys_off(r.u64(o + 0x20))?;
    if p + 4 * n > r.sys.len() {
        return None;
    }
    let v: Vec<u32> = (0..n).map(|k| r.u32(p + 4 * k)).collect();
    v.windows(2).all(|w| w[0] < w[1]).then_some(v)
}

/// One shader instance (64-byte record tagged "atem"): +0x00 u32 shader
/// name hash, +0x04 "atem", +0x10 ptr to per-parameter texture slots,
/// +0x20 ptr to the parameter table (u8 ?, u8 count, ..., then count x
/// (u32 parameter name hash, u32 data offset)).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shader {
    pub index: usize,
    pub record_off: u64,
    /// Shader name hash (unresolved: does not match joaat of known names).
    pub name_hash: String,
    pub param_hashes: Vec<String>,
    pub textures: Vec<TexRef>,
    /// Record bytes +0x38..+0x40 (render bucket flags, see material.rs).
    #[serde(default)]
    pub flags: Vec<u8>,
    /// Non-texture parameters (constants), in table order.
    #[serde(default)]
    pub constants: Vec<ShaderConst>,
}

/// A constant of a shader: the parameter table continues after the
/// texture entries with {u32 name hash, u32 descriptor}. A descriptor is
/// `components << 22 | byte offset << 8 | buffer`: the number of floats (1
/// to 4), the value's byte offset in its constant buffer (14 bits), and
/// which buffer (seen: 0x03, and 0x07 on materials with a second one).
/// The constant block (record +0x08) starts with one pointer per buffer, in
/// rising order of the buffer byte, each to that buffer's data inside the
/// block (at +8 with one buffer, +16 with two). `values` holds the
/// value's `count` floats (the rest 0), or None when it does not lie
/// inside its buffer.
///
/// Until 2026-11-24 the offset was taken as a float index into the block
/// itself (8 bits), which gave wrong values for nearly every constant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaderConst {
    pub hash: String,
    pub desc: String,
    /// Byte offset in the constant buffer.
    pub offset: usize,
    pub values: Option<[f32; 4]>,
    /// Which constant buffer (the descriptor's low byte).
    #[serde(default)]
    pub buffer: u8,
    /// Number of floats of the value (0 in data written before this field existed).
    #[serde(default)]
    pub count: u8,
    /// The value's type from the shader archive's tables (`float`, `int`,
    /// `bool`, `float4` ...), filled in by the exporter where the effect
    /// and the parameter are found there. The drawable itself does not
    /// store it.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
}

impl ShaderConst {
    /// The value as JSON: a scalar as one number, a vector as its own
    /// components; an integer type (`int`, `int3` ...) as the integers its
    /// bits hold, a type that is not identified (`type_xx`) as unsigned
    /// integers, since it is not a float.
    pub fn json(&self) -> Option<serde_json::Value> {
        let v = self.components()?;
        let one = |x: f32| match self.ty.as_deref() {
            Some(t) if t.starts_with("int") => serde_json::json!(x.to_bits() as i32),
            Some(t) if t.starts_with("type_") => serde_json::json!(x.to_bits()),
            _ => serde_json::json!(x),
        };
        Some(if v.len() == 1 { one(v[0]) } else { v.iter().map(|&x| one(x)).collect() })
    }

    /// The value's own components (all four where the count is not recorded).
    pub fn components(&self) -> Option<&[f32]> {
        self.values.as_ref().map(|v| match self.count {
            0 => &v[..],
            n => &v[..(n as usize).min(4)],
        })
    }
}

/// A texture slot of a shader: the parameter it binds to and the texture
/// reference hashes (64-bit and 32-bit; unresolved).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TexRef {
    pub param: usize,
    pub param_hash: String,
    pub hash64: String,
    pub hash32: String,
}

/// Find the shader array: the longest run of pointers to "atem" records.
pub fn find_shaders(r: &Resource) -> Vec<Shader> {
    let is_shader = |p: u64| r.sys_off(p).filter(|&o| r.sys.get(o + 4..o + 8) == Some(b"atem")).is_some();
    let mut best = (0usize, 0usize);
    let mut o = 0;
    while o + 8 <= r.sys.len() {
        let mut n = 0;
        while is_shader(r.u64(o + 8 * n)) {
            n += 1;
        }
        if n > best.1 {
            best = (o, n);
        }
        o += 8 * n.max(1);
    }
    shaders_at(r, best.0)
}

/// Decode consecutive pointers to "atem" records starting at this array.
fn shaders_at(r: &Resource, arr: usize) -> Vec<Shader> {
    (arr..r.sys.len().saturating_sub(7)).step_by(8)
        .map_while(|at| r.sys_off(r.u64(at)).filter(|&s| r.sys.get(s + 4..s + 8) == Some(b"atem")))
        .enumerate()
        .map(|(k, s)| {
            let mut sh = Shader { index: k, record_off: s as u64, name_hash: format!("{:08x}", r.u32(s)), param_hashes: vec![], textures: vec![], flags: r.sys.get(s + 0x38..s + 0x40).map(|b| b.to_vec()).unwrap_or_default(), constants: vec![] };
            if let Some(pt) = r.sys_off(r.u64(s + 0x20)) {
                let np = r.sys.get(pt + 1).copied().unwrap_or(0) as usize;
                sh.param_hashes = (0..np).map(|i| format!("{:08x}", r.u32(pt + 8 + 8 * i))).collect();
                if let Some(ta) = r.sys_off(r.u64(s + 0x10)) {
                    for i in 0..np {
                        let Some(t) = r.sys_off(r.u64(ta + 8 * i)) else { continue };
                        let Some(tr) = r.sys_off(r.u64(t + 0x30)) else { continue };
                        // In RAGE 9, each external texture reference block is 0x20 bytes:
                        //   tr - 0x10: u32 tag == 6
                        //   tr - 0x08: u32 hash32
                        //   tr + 0x00: sys ptr (name / empty string)
                        //   tr + 0x08: u64 hash64 (TTPF store key)
                        // Checking `tr + 0x10 == 6` accidentally inspected the *next* entry's tag,
                        // shifting `hash32` by one entry and silently dropping the last texture
                        // slot (e.g. `bumptex` / `speculartex2` / vehicle mask pack). Keep
                        // `tr + 0x10 == 6` only as a fallback if `tr - 0x10 != 6`.
                        let hash32 = if tr >= 0x10 && r.u32(tr - 0x10) == 6 {
                            r.u32(tr - 0x08)
                        } else if r.u32(tr + 0x10) == 6 {
                            r.u32(tr + 0x18)
                        } else {
                            continue;
                        };
                        sh.textures.push(TexRef {
                            param: i,
                            param_hash: sh.param_hashes[i].clone(),
                            hash64: format!("{:016x}", r.u64(tr + 8)),
                            hash32: format!("{:08x}", hash32),
                        });
                    }
                }
                // constants: table entries after the textures (total count in byte 4 of the header)
                let total = r.sys.get(pt + 4).copied().unwrap_or(0) as usize;
                let entries: Vec<(u32, u32)> = (np..total.min(256)).map(|i| r.u64(pt + 8 + 8 * i)).take_while(|&v| v != 0).map(|v| (v as u32, (v >> 32) as u32)).collect();
                sh.constants = constants(r, s, pt, &entries);
            }
            sh
        })
        .collect()
}

/// The constants of the shader record at `s` (parameter table at `pt`) from
/// its (name hash, descriptor) entries: see [`ShaderConst`].
fn constants(r: &Resource, s: usize, pt: usize, entries: &[(u32, u32)]) -> Vec<ShaderConst> {
    let mut ids: Vec<u8> = entries.iter().map(|e| e.1 as u8).collect();
    ids.sort_unstable();
    ids.dedup();
    let cb = r.sys_off(r.u64(s + 0x08));
    // each buffer's data: the k-th pointer of the block, up to the next buffer or the next structure after the block
    let bases: Vec<Option<usize>> = (0..ids.len()).map(|k| cb.and_then(|cb| r.sys_off(r.u64(cb + 8 * k)).filter(|&b| b > cb))).collect();
    let stops = [r.sys_off(r.u64(s + 0x10)), Some(pt), Some(s), Some(r.sys.len())];
    let end_of = |base: usize| bases.iter().chain(&stops).flatten().copied().filter(|&x| x > base).min().unwrap_or(base);
    entries
        .iter()
        .map(|&(h, d)| {
            let (buffer, offset, count) = (d as u8, ((d >> 8) & 0x3fff) as usize, (d >> 22) as usize);
            let base = ids.iter().position(|&i| i == buffer).and_then(|k| bases[k]);
            let values = base.filter(|&b| (1..=4).contains(&count) && b + offset + 4 * count <= end_of(b)).map(|b| std::array::from_fn(|k| if k < count { r.f32(b + offset + 4 * k) } else { 0.0 }));
            ShaderConst { hash: format!("{h:08x}"), desc: format!("{d:08x}"), offset, values, buffer, count: count.min(255) as u8, ty: None }
        })
        .collect()
}

#[cfg(test)]
mod constant_tests {
    use super::*;

    #[test]
    fn constants_come_from_their_buffer_at_their_byte_offset() {
        // shader record at 0x100: constant block at 0x200 (ends at the texture array 0x300), parameter table at 0x400
        let mut r = Resource { sys: vec![0; 0x500], gfx: vec![], gfx_base: 0 };
        let put = |r: &mut Resource, at: usize, b: &[u8]| r.sys[at..at + b.len()].copy_from_slice(b);
        let ptr = |o: usize| (crate::resource::SYS_BASE + o as u64).to_le_bytes();
        put(&mut r, 0x108, &ptr(0x200));
        put(&mut r, 0x110, &ptr(0x300));
        // two buffers: 0x03 at +16 (16 bytes), 0x07 at +32
        put(&mut r, 0x200, &ptr(0x210));
        put(&mut r, 0x208, &ptr(0x220));
        for (at, v) in [(0x214, 0.5f32), (0x220, 128.0), (0x224, 64.0), (0x228, 1.0), (0x22c, 2.0), (0x2fc, 9.0)] {
            put(&mut r, at, &v.to_le_bytes());
        }
        let desc = |count: u32, offset: u32, buffer: u32| count << 22 | offset << 8 | buffer;
        // listed with the second buffer first: the pointers follow the buffer byte, not the table order
        let c = constants(&r, 0x100, 0x400, &[(0xaa, desc(4, 0, 7)), (0xbb, desc(1, 4, 3)), (0xcc, desc(1, 0xdc, 7)), (0xdd, desc(1, 16, 3)), (0xee, desc(2, 0xdc, 7)), (0xff, desc(16, 0, 7))]);
        assert_eq!((c[0].values, c[0].count, c[0].buffer, c[0].offset), (Some([128.0, 64.0, 1.0, 2.0]), 4, 7, 0));
        assert_eq!((c[1].values, c[1].components()), (Some([0.5, 0.0, 0.0, 0.0]), Some(&[0.5f32][..])));
        // the last float of the second buffer is read; one past the first buffer, past the block, or more than 4 floats is not
        assert_eq!((c[2].values.map(|v| v[0]), c[2].offset), (Some(9.0), 0xdc));
        assert!(c[3].values.is_none() && c[4].values.is_none() && c[5].values.is_none());
        // one buffer: its data starts 8 bytes into the block
        put(&mut r, 0x200, &ptr(0x208));
        put(&mut r, 0x208, &0.25f32.to_le_bytes());
        put(&mut r, 0x20c, &0.75f32.to_le_bytes());
        let c = constants(&r, 0x100, 0x400, &[(1, desc(1, 4, 3)), (2, desc(1, 0, 3))]);
        assert_eq!((c[0].values.map(|v| v[0]), c[1].values.map(|v| v[0])), (Some(0.75), Some(0.25)));
        // no block: nothing is read
        let c = constants(&Resource { sys: vec![0; 0x500], gfx: vec![], gfx_base: 0 }, 0x100, 0x400, &[(1, desc(1, 0, 3))]);
        assert!(c[0].values.is_none());
        // typed output: an int shows the integer in its bits, a float stays a float, a vector keeps its components
        let k = |ty: Option<&str>, count: u8, v: [f32; 4]| ShaderConst { hash: String::new(), desc: String::new(), offset: 0, values: Some(v), buffer: 3, count, ty: ty.map(str::to_string) };
        assert_eq!(k(Some("int"), 1, [f32::from_bits(0x12b1), 0.0, 0.0, 0.0]).json(), Some(serde_json::json!(0x12b1)));
        assert_eq!(k(Some("int3"), 3, [f32::from_bits(0xffff_ffff), f32::from_bits(2), 0.0, 0.0]).json(), Some(serde_json::json!([-1, 2, 0])));
        assert_eq!(k(Some("type_05"), 1, [f32::from_bits(0xe4e4_e4e4), 0.0, 0.0, 0.0]).json(), Some(serde_json::json!(0xe4e4_e4e4u32)));
        assert_eq!((k(Some("float"), 1, [0.5, 0.0, 0.0, 0.0]).json(), k(None, 2, [0.5, 1.5, 0.0, 0.0]).json()), (Some(serde_json::json!(0.5)), Some(serde_json::json!([0.5, 1.5]))));
    }
}

/// Find the models (geometry groups) and their shader index maps.
pub fn find_models(r: &Resource, geoms: &[Geometry]) -> Vec<Model> {
    use std::collections::HashMap;
    // Geometry records start 8 bytes before the blob pointer.
    let by_rec: HashMap<usize, usize> = geoms.iter().enumerate().map(|(i, g)| (g.record_off.saturating_sub(8) as usize, i)).collect();
    let mut out = Vec::new();
    let mut o = 0;
    while o + 0x30 <= r.sys.len() {
        let n = r.u16(o + 8) as usize;
        if n > 0 && n == r.u16(o + 10) as usize {
            if let (Some(a), Some(m)) = (r.sys_off(r.u64(o)), r.sys_off(r.u64(o + 0x18))) {
                let g: Option<Vec<usize>> = (0..n).map(|k| r.sys_off(r.u64(a + 8 * k)).and_then(|x| by_rec.get(&x).copied())).collect();
                if let Some(g) = g {
                    out.push(Model {
                        member: None,
                        struct_off: o as u64,
                        geometries: g,
                        shader_indices: (0..n).map(|k| r.u16(m + 2 * k)).collect(),
                        lod: 0,
                        part: false,
                        render_mask: r.sys[o + 0x2c],
                        bone_palette: model_palette(r, o),
                    });
                }
            }
        }
        o += 8;
    }
    let members = dictionary_members(r);
    if !members.is_empty() {
        let model_at: HashMap<usize, usize> = out.iter().enumerate()
            .filter_map(|(i, m)| m.struct_off.checked_sub(8).map(|o| (o as usize, i))).collect();
        let mut occurrences = Vec::new();
        let mut covered = vec![false; out.len()];
        for (member, d) in members.iter().enumerate() {
            for lod in 0..4 {
                if let Some(models) = lod_models(r, d.root, lod) {
                    for offset in models {
                        if let Some(&i) = model_at.get(&offset) {
                            let mut model = out[i].clone();
                            model.member = Some(member as u32);
                            model.lod = lod;
                            model.part = false;
                            occurrences.push(model);
                            covered[i] = true;
                        }
                    }
                }
            }
        }
        // Uncovered models are embedded parts; dictionary tables determine LODs.
        for (i, mut model) in out.into_iter().enumerate() {
            if !covered[i] {
                model.part = true;
                occurrences.push(model);
            }
        }
        return occurrences;
    }
    // LOD table: model structs are referenced (at struct - 8) from arrays of
    // pointers; each array is referenced by a LOD entry.
    let mut arrays: Vec<(usize, Vec<usize>)> = Vec::new();
    let model_at: HashMap<u64, usize> = out.iter().enumerate().map(|(i, m)| (0x5000_0000 | (m.struct_off - 8), i)).collect();
    let mut o = 0;
    while o + 0x10 <= r.sys.len() {
        let n = r.u16(o + 8) as usize;
        if n > 0 && n == r.u16(o + 10) as usize {
            if let Some(a) = r.sys_off(r.u64(o)) {
                let ms: Option<Vec<usize>> = (0..n).map(|k| model_at.get(&r.u64(a + 8 * k)).copied()).collect();
                if let Some(ms) = ms {
                    arrays.push((o, ms));
                }
            }
        }
        o += 8;
    }
    // The main drawable's LOD group holds the model lists at +0x50 + 8*k
    // (k = 0..3: high, med, low, vlow). The main drawable is the root for
    // drawables and the struct at root+0x18 for fragments. Other model lists
    // belong to embedded drawables (fragment children at root+0x10, nested
    // sub-drawables): those models are parts, not LODs.
    let base = if find_resource_name(&r.sys).map_or(false, |t| t.1 == "ft") { r.sys_off(r.u64(0x18)) } else { Some(0) };
    let mut main_hit = false;
    if let Some(d) = base {
        let slot_of: HashMap<u64, usize> = (0..4).filter(|k| d + 0x58 + 8 * k <= r.sys.len()).map(|k| (r.u64(d + 0x50 + 8 * k), k)).filter(|x| x.0 != 0).collect();
        for (o, ms) in &arrays {
            let k = slot_of.get(&(0x5000_0000 | *o as u64)).copied();
            main_hit |= k.is_some();
            for &m in ms {
                match k {
                    Some(k) => out[m].lod = k,
                    None => out[m].part = true,
                }
            }
        }
    }
    if !main_hit {
        // layout not recognised (e.g. drawable dictionaries): rank by position
        arrays.sort_by_key(|a| a.0);
        for (lod, (_, ms)) in arrays.iter().enumerate() {
            for &m in ms {
                out[m].lod = lod;
                out[m].part = false;
            }
        }
    }
    out
}

#[cfg(test)]
mod dictionary_tests {
    use super::*;

    fn put64(r: &mut Resource, at: usize, value: u64) {
        r.sys[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn fixture() -> (Resource, Vec<Geometry>) {
        let mut r = Resource { sys: vec![0; 0x1000], gfx: vec![], gfx_base: 0 };
        let mut geoms = Vec::new();
        for (i, name) in ["alpha-01", "beta_02"].iter().enumerate() {
            let root = 0x100 + i * 0x100;
            let string = 0x800 + i * 0x20;
            let entry = 0x400 + i * 0x20;
            let array = 0x480 + i * 0x10;
            let model = 0x508 + i * 0x100;
            let geometry_array = 0x580 + i * 0x100;
            let shader_array = 0x590 + i * 0x100;
            let geometry = 0x700 + i * 0x20;
            let text = format!("{name}.#dr\0");
            r.sys[string..string + text.len()].copy_from_slice(text.as_bytes());
            put64(&mut r, root + 0xA8, 0x5000_0000 | string as u64);
            // Physical LOD slots matter, even with holes before them.
            put64(&mut r, root + 0x50 + if i == 0 { 16 } else { 0 }, 0x5000_0000 | entry as u64);
            put64(&mut r, entry, 0x5000_0000 | array as u64);
            // Spare capacity is permitted by the dictionary layout.
            r.sys[entry + 8..entry + 12].copy_from_slice(&[1, 0, 2, 0]);
            put64(&mut r, array, 0x5000_0000 | (model - 8) as u64);
            put64(&mut r, model, 0x5000_0000 | geometry_array as u64);
            r.sys[model + 8..model + 12].copy_from_slice(&[1, 0, 1, 0]);
            put64(&mut r, model + 0x18, 0x5000_0000 | shader_array as u64);
            put64(&mut r, geometry_array, 0x5000_0000 | geometry as u64);
            geoms.push(Geometry { vertex_buffer: i, index_buffer: i, record_off: (geometry + 8) as u64 });
        }
        (r, geoms)
    }

    #[test]
    fn members_and_models_follow_each_roots_lod_slots() {
        let (r, geoms) = fixture();
        assert_eq!(dictionary_members(&r), vec![
            DictMember { name: "alpha-01".into(), root: 0x100 },
            DictMember { name: "beta_02".into(), root: 0x200 },
        ]);
        let models = find_models(&r, &geoms);
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].member, models[0].lod, models[0].part), (Some(0), 2, false));
        assert_eq!((models[1].member, models[1].lod, models[1].part), (Some(1), 0, false));
        assert_eq!(describe(&r).members, ["alpha-01", "beta_02"]);
    }

    #[test]
    fn shared_models_keep_each_member_and_lod_occurrence() {
        let (mut r, geoms) = fixture();
        // Both members and two slots of alpha reference the same model.
        put64(&mut r, 0x490, 0x5000_0500);
        put64(&mut r, 0x168, 0x5000_0400);
        let models = find_models(&r, &geoms);
        let occurrences: Vec<_> = models.iter().filter(|m| m.struct_off == 0x508)
            .map(|m| (m.member, m.lod, m.part, m.geometries.clone())).collect();
        assert_eq!(occurrences, [
            (Some(0), 2, false, vec![0]),
            (Some(0), 3, false, vec![0]),
            (Some(1), 0, false, vec![0]),
        ]);
        assert!(models.iter().any(|m| m.struct_off == 0x608 && m.member.is_none() && m.part));
        for (name, lods) in [("alpha-01", vec![2, 3]), ("beta_02", vec![0])] {
            let mut info = describe(&r);
            info.models = models.clone();
            info.geometries = geoms.clone();
            info.buffers = (0..2).map(|i| GfxBuffer { struct_off: i, gfx_off: i, bytes: 0, flags: 0, kind_hint: 8, mesh_blob: None }).collect();
            select_member(&r, &mut info, name).unwrap();
            assert_eq!(info.models.iter().map(|m| m.lod).collect::<Vec<_>>(), lods);
            assert!(info.models.iter().all(|m| m.geometries == [0]));
        }
    }

    #[test]
    fn named_nested_drawables_are_parts_of_an_ordinary_drawable() {
        let (mut r, geoms) = fixture();
        // The resource root is itself a named drawable, with beta nested inside.
        put64(&mut r, 0xA8, 0x5000_0800);
        put64(&mut r, 0x58, 0x5000_0400);
        for entry in [0x400, 0x420] {
            r.sys[entry + 10..entry + 12].copy_from_slice(&1u16.to_le_bytes());
        }
        assert!(dictionary_members(&r).is_empty());
        assert!(describe(&r).members.is_empty());
        let models = find_models(&r, &geoms);
        assert_eq!((models[0].member, models[0].lod, models[0].part), (None, 1, false));
        assert_eq!((models[1].member, models[1].part), (None, true));
    }

    #[test]
    fn plain_drawable_and_fragment_keep_the_main_lod_and_embedded_parts() {
        let (mut r, geoms) = fixture();
        // A single named drawable is not treated as a dictionary.
        put64(&mut r, 0x2A8, 0);
        for entry in [0x400, 0x420] {
            r.sys[entry + 10..entry + 12].copy_from_slice(&1u16.to_le_bytes());
        }
        put64(&mut r, 0x58, 0x5000_0400);
        assert!(dictionary_members(&r).is_empty());
        let models = find_models(&r, &geoms);
        assert_eq!((models[0].member, models[0].lod, models[0].part), (None, 1, false));
        assert!(models[1].part);
        // The fragment's main drawable is reached through root + 0x18.
        r.sys[0x80a..0x80c].copy_from_slice(b"ft");
        put64(&mut r, 0x18, 0x5000_0100);
        let models = find_models(&r, &geoms);
        assert_eq!((models[0].member, models[0].lod, models[0].part), (None, 2, false));
        assert!(models[1].part);
    }

    #[test]
    fn member_bounds_prefer_own_geometry_even_without_lod_zero() {
        let (mut r, _) = fixture();
        // One float-position vertex buffer and its paired index buffer for alpha.
        r.gfx = vec![0; 0x94];
        r.gfx[0..4].copy_from_slice(&0x3063u32.to_le_bytes());
        r.gfx[4..8].copy_from_slice(&0x4201u32.to_le_bytes()); // next stream at 0x84: three vertices
        for (i, p) in [[-8.0f32, -2.0, 1.0], [6.0, 4.0, 3.0], [0.0, 0.0, 0.0]].iter().enumerate() {
            for (k, v) in p.iter().enumerate() { r.gfx[0x60 + i * 12 + k * 4..0x64 + i * 12 + k * 4].copy_from_slice(&v.to_le_bytes()); }
        }
        for (offset, gfx_offset, words) in [(0x900, 0, 0x24u32), (0x920, 0x90, 1)] {
            r.sys[offset + 8..offset + 12].copy_from_slice(&words.to_le_bytes());
            r.sys[offset + 12..offset + 16].copy_from_slice(&[4, 0, 8, 0]);
            put64(&mut r, offset + 0x18, 0x6000_0000 | gfx_offset);
        }
        put64(&mut r, 0x708, 0x5000_0900);
        put64(&mut r, 0x740, 0x5000_0b00);
        put64(&mut r, 0xb00, 0x5000_0920);
        // The other member has no geometry; it must not borrow alpha's bounds.
        assert_eq!(model_bounds(&r, Some("alpha-01")), Some([[-8.0, -2.0, 0.0], [6.0, 4.0, 3.0]]));
        assert!(model_bounds(&r, Some("beta_02")).is_none());
    }

    #[test]
    fn member_selection_uses_its_own_shader_array_and_textures() {
        let (mut r, geoms) = fixture();
        r.sys.resize(0x1400, 0);
        for (i, texture) in ["alpha_texture", "beta_texture"].iter().enumerate() {
            let base = 0x1000 + i * 0x200;
            put64(&mut r, 0x100 + i * 0x100 + 0x10, 0x5000_0000 | base as u64);
            put64(&mut r, base + 0x10, 0x5000_0000 | (base + 0x20) as u64);
            put64(&mut r, base + 0x20, 0x5000_0000 | (base + 0x40) as u64);
            // Beta has the longest run, so the global heuristic chooses it.
            if i == 1 {
                put64(&mut r, base + 0x28, 0x5000_0000 | (base + 0x80) as u64);
                r.sys[base + 0x84..base + 0x88].copy_from_slice(b"atem");
            }
            r.sys[base + 0x40..base + 0x44].copy_from_slice(&(0xa000_0000u32 + i as u32).to_le_bytes());
            r.sys[base + 0x44..base + 0x48].copy_from_slice(b"atem");
            put64(&mut r, base + 0x50, 0x5000_0000 | (base + 0xe0) as u64);
            put64(&mut r, base + 0x60, 0x5000_0000 | (base + 0xc0) as u64);
            r.sys[base + 0xc1] = 1;
            r.sys[base + 0xc8..base + 0xcc].copy_from_slice(&0x12345678u32.to_le_bytes());
            put64(&mut r, base + 0xe0, 0x5000_0000 | (base + 0x100) as u64);
            put64(&mut r, base + 0x130, 0x5000_0000 | (base + 0x160) as u64);
            r.sys[base + 0x150..base + 0x154].copy_from_slice(&6u32.to_le_bytes());
            r.sys[base + 0x158..base + 0x15c].copy_from_slice(&crate::meta7a::joaat(texture).to_le_bytes());
        }
        let mut original = describe(&r);
        assert_eq!(original.shaders.len(), 2);
        assert_eq!(original.shaders[0].name_hash, "a0000001");
        original.models = find_models(&r, &geoms);
        original.geometries = geoms;
        original.buffers = (0..2).map(|i| GfxBuffer { struct_off: i, gfx_off: i, bytes: 0, flags: 0, kind_hint: 8, mesh_blob: None }).collect();
        original.embedded_textures = ["alpha_texture", "beta_texture", "", ""].iter().enumerate().map(|(i, name)| crate::texture::TexInfo {
            name: name.to_string(), width: 1, height: 1, depth: 1, dimension: 1, mips: 1, dxgi_format: 28,
            format: String::new(), struct_off: if i < 2 { 0 } else { 0x1100 + (i as u64 - 2) * 0x200 },
            data_off: 0, size_field: 0, swizzle: String::new(),
        }).collect();
        for (i, name) in ["alpha-01", "beta_02"].iter().enumerate() {
            let mut info = original.clone();
            select_member(&r, &mut info, name).unwrap();
            assert_eq!(info.shaders.len(), 1);
            assert_eq!(info.shaders[0].index, 0);
            assert_eq!(info.shaders[0].record_off, 0x1040 + i as u64 * 0x200);
            assert_eq!(info.shaders[0].name_hash, format!("{:08x}", 0xa000_0000u32 + i as u32));
            let texture = ["alpha_texture", "beta_texture"][i];
            assert_eq!(info.shaders[0].textures.len(), 1);
            assert_eq!(info.shaders[0].textures[0].hash32, format!("{:08x}", crate::meta7a::joaat(texture)));
            assert_eq!(info.models[0].shader_indices, [0]);
            assert_eq!(info.embedded_textures.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), [texture, ""]);
            assert_eq!(info.embedded_textures[1].struct_off, 0x1100 + i as u64 * 0x200);
        }
        // Unrecognised member layouts retain the resource-wide fallback.
        for (group, array) in [(0, 0), (0x5000_1000, 0), (0x5000_1000, 0x5000_1100), (0x5000_1000, 0x5000_13fc)] {
            put64(&mut r, 0x110, group);
            put64(&mut r, 0x1010, array);
            let mut info = original.clone();
            select_member(&r, &mut info, "alpha-01").unwrap();
            assert_eq!(info.shaders[0].name_hash, "a0000001");
            assert_eq!(info.embedded_textures.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["beta_texture", ""]);
        }
    }

    #[test]
    fn member_selection_scopes_assets_and_validates_bounds() {
        let (mut r, mut geoms) = fixture();
        for (o, value) in [(0x130, -2.0f32), (0x134, -3.0), (0x138, -4.0), (0x140, 2.0), (0x144, 3.0), (0x148, 4.0)] {
            r.sys[o..o + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut info = describe(&r);
        info.models = find_models(&r, &geoms);
        info.models[0].shader_indices = vec![2];
        geoms[0].vertex_buffer = 2; geoms[0].index_buffer = 3;
        geoms[1].vertex_buffer = 0; geoms[1].index_buffer = 1;
        info.geometries = geoms;
        info.buffers = (0..4).map(|i| GfxBuffer { struct_off: i, gfx_off: i, bytes: 0, flags: 0, kind_hint: 8, mesh_blob: None }).collect();
        info.shaders = (0..3).map(|i| Shader { index: i, record_off: i as u64, name_hash: format!("shader{i}"), param_hashes: vec![], textures: vec![], flags: vec![], constants: vec![] }).collect();
        info.shaders[2].textures.push(TexRef { param: 0, param_hash: String::new(), hash64: String::new(), hash32: format!("{:08x}", crate::meta7a::joaat("own")) });
        info.embedded_textures = ["other", "own"].iter().map(|name| crate::texture::TexInfo {
            name: name.to_string(), width: 1, height: 1, depth: 1, dimension: 1, mips: 1, dxgi_format: 28,
            format: String::new(), struct_off: 0, data_off: 0, size_field: 0, swizzle: String::new(),
        }).collect();
        info.shaders[2].record_off = 0xc00;
        info.shaders[2].param_hashes.push("embedded".into());
        put64(&mut r, 0xc10, 0x5000_0c80);
        put64(&mut r, 0xc80, 0x5000_0d00);
        let mut unnamed = info.embedded_textures[0].clone();
        unnamed.name.clear(); unnamed.struct_off = 0xd00;
        info.embedded_textures.push(unnamed);
        select_member(&r, &mut info, "alpha-01").unwrap();
        assert_eq!(info.models.len(), 1);
        assert_eq!(info.models[0].shader_indices, [0]);
        assert_eq!(info.models[0].geometries, [0]);
        assert_eq!(info.shaders.len(), 1);
        assert_eq!((info.shaders[0].index, info.shaders[0].name_hash.as_str()), (0, "shader2"));
        assert_eq!(info.buffers.iter().map(|b| b.gfx_off).collect::<Vec<_>>(), [2, 3]);
        assert_eq!((info.geometries[0].vertex_buffer, info.geometries[0].index_buffer), (0, 1));
        assert_eq!(info.embedded_textures.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["own", ""]);
        assert_eq!(info.bounds, Some([[-2.0, -3.0, -4.0], [2.0, 3.0, 4.0]]));
        r.sys[0x140..0x144].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(model_bounds(&r, Some("alpha-01")).is_none());
    }

    #[test]
    fn member_names_require_nul_and_fragments_never_have_members() {
        let (mut r, _) = fixture();
        r.sys[0x80c] = b'x'; // alpha-01.#dr must end here
        assert!(dictionary_members(&r).is_empty());
        let (mut r, _) = fixture();
        r.sys[0x40..0x4c].copy_from_slice(b"fragment.#ft");
        assert!(dictionary_members(&r).is_empty());
    }

    #[test]
    fn invalid_arrays_single_members_and_duplicate_names_are_rejected() {
        let (mut r, _) = fixture();
        // A second valid root referencing the same name does not add a member.
        put64(&mut r, 0x3A8, 0x5000_0800);
        put64(&mut r, 0x350, 0x5000_0400);
        assert_eq!(dictionary_members(&r).len(), 2);
        // Array starts in sys but extends beyond its end.
        put64(&mut r, 0x420, 0x5000_0ffc);
        assert!(dictionary_members(&r).is_empty());
        put64(&mut r, 0x420, 0x5000_0490);
        // Every array element must be a valid system pointer.
        put64(&mut r, 0x490, 0x6000_0600);
        assert!(dictionary_members(&r).is_empty());
        put64(&mut r, 0x490, 0x5000_0600);
        r.sys[0x428..0x42a].copy_from_slice(&64u16.to_le_bytes());
        assert!(dictionary_members(&r).is_empty());
        assert!(dictionary_members(&Resource { sys: vec![], gfx: vec![], gfx_base: 0 }).is_empty());
    }
}

#[cfg(test)]
mod meshlet_tests {
    use super::*;

    #[test]
    fn meshlets_with_32_bit_counts() {
        // two meshlets; the second one's remap start (65,636) wraps in its
        // u16 field, and the remap count does not fit 16 bits
        let nremap: u32 = 65_639;
        let mut ib = vec![0u8; 0x0c + 32];
        ib[0..2].copy_from_slice(&2u16.to_le_bytes());
        ib[4..8].copy_from_slice(&1u32.to_le_bytes());
        ib[8..12].copy_from_slice(&nremap.to_le_bytes());
        ib[0x10..0x12].copy_from_slice(&65_000u16.to_le_bytes());
        ib[0x20..0x22].copy_from_slice(&100u16.to_le_bytes());
        // one triangle in meshlet 1: local indices 0, 1, 2
        ib.extend_from_slice(&((1u32 << 21) | (2 << 14) | (1 << 7)).to_le_bytes());
        let mut remap = vec![0u16; nremap as usize];
        remap[65_636..].copy_from_slice(&[5, 6, 7]);
        ib.extend(remap.iter().flat_map(|v| v.to_le_bytes()));
        assert_eq!(decode_meshlets(&ib, 10), (vec![5, 6, 7], 0));
    }

    #[test]
    fn orient_and_rebuild_all_invalid_triangles_via_bfs() {
        // 3-triangle flat strip along +X on the z=0 plane (outward normal +Z).
        // Tri 0 has valid +Z normals; Tri 1 & Tri 2 have ALL-invalid ([0,0,0])
        // normals and inverted winding (-Z) across shared edges, including a
        // meshlet-split duplicate vertex at (1, 0, 0) / (1, 1, 0).
        let positions = vec![
            [0.0, 0.0, 0.0], // 0
            [1.0, 0.0, 0.0], // 1
            [0.0, 1.0, 0.0], // 2
            [1.0, 0.0, 0.0], // 3 (duplicate of 1 across meshlet seam)
            [1.0, 1.0, 0.0], // 4 (invalid)
            [2.0, 0.0, 0.0], // 5 (invalid)
            [2.0, 1.0, 0.0], // 6 (invalid)
        ];
        let mut normals = vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0], // invalid
            [0.0, 0.0, 0.0], // invalid
            [0.0, 0.0, 0.0], // invalid
            [0.0, 0.0, 0.0], // invalid
        ];
        let invalid = vec![3, 4, 5, 6];
        // Tri 0: (0,1,2) -> +Z (valid seed)
        // Tri 1: (3,2,4) -> -Z (inverted! shares pos edge (1,0)-(0,1) with Tri 0)
        // Tri 2: (3,4,5) -> -Z (inverted! all 3 verts invalid, shares (1,0)-(1,1) with Tri 1)
        // Tri 3: (4,6,5) -> -Z (inverted! all 3 verts invalid, shares (1,1)-(2,0) with Tri 2)
        let mut indices = vec![0, 1, 2, 3, 2, 4, 3, 4, 5, 4, 6, 5];

        let (flipped, rebuilt) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &invalid, None);
        assert_eq!(flipped, 3, "all 3 inverted triangles must be flipped via BFS");
        assert_eq!(rebuilt, 4);
        for t in indices.chunks_exact(3) {
            let (a, b, c) = (positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]);
            let fz = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            assert!(fz > 0.0, "triangle {t:?} must face +Z after BFS, got fz={fz}");
        }
        for &vi in &invalid {
            assert!(normals[vi][2] > 0.999, "rebuilt normal {vi} must point +Z, got {:?}", normals[vi]);
        }
    }

    #[test]
    fn rebuild_normals_cross_uv_seam_includes_valid_neighbor_faces() {
        // Two angled faces meeting at a UV seam along x=0 (tilted +/-45 deg around Y).
        // Vertex 0 (left side) has a valid normal; coincident vertex 3 (right side of UV seam)
        // is invalid. Rebuilding vertex 3 must accumulate BOTH faces (yielding pure +Z),
        // not just the right face (+X/+Z).
        let positions = vec![
            [0.0, 0.0, 0.0],  // 0 (valid seam vertex, left face)
            [0.0, 1.0, 0.0],  // 1 (valid)
            [-1.0, 0.0, -1.0], // 2 (valid)
            [0.0, 0.0, 0.0],  // 3 (invalid seam vertex, coincident with 0, right face)
            [0.0, 1.0, 0.0],  // 4 (valid seam vertex, coincident with 1)
            [1.0, 0.0, -1.0], // 5 (valid)
        ];
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let mut normals = vec![
            [-s, 0.0, s],
            [-s, 0.0, s],
            [-s, 0.0, s],
            [0.0, 0.0, 0.0], // invalid
            [s, 0.0, s],
            [s, 0.0, s],
        ];
        let invalid = vec![3];
        // Left face: (0,1,2) -> normal (-1, 0, +1); Right face: (3,5,4) -> normal (+1, 0, +1).
        let mut indices = vec![0, 1, 2, 3, 5, 4];

        let (flipped, rebuilt) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &invalid, None);
        assert_eq!(flipped, 0);
        assert_eq!(rebuilt, 1);
        assert!(normals[3][0].abs() < 1e-5 && normals[3][2] > 0.999, "cross-seam rebuilt normal must average both sides to +Z, got {:?}", normals[3]);
    }

    #[test]
    fn non_manifold_edge_does_not_cross_flip() {
        // Three triangles sharing edge (0, 1): Tri 0 is valid seed (+Z);
        // Tri 1 and Tri 2 are all-invalid with inverted winding (-Z) sharing
        // ONLY the non-manifold edge (0, 1) (degree 3). BFS must skip degree > 2 edges.
        let positions = vec![
            [0.0, 0.0, 0.0], // 0 (valid)
            [1.0, 0.0, 0.0], // 1 (valid)
            [0.0, 1.0, 0.0], // 2 (valid)
            [0.0, 0.0, 0.0], // 3 (invalid, coincident with 0)
            [1.0, 0.0, 0.0], // 4 (invalid, coincident with 1)
            [0.5, -1.0, 0.0], // 5 (invalid)
            [0.5, 0.0, 1.0],  // 6 (invalid)
        ];
        let mut normals = vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ];
        let invalid = vec![3, 4, 5, 6];
        let mut indices = vec![0, 1, 2, 3, 4, 5, 3, 4, 6];

        let (flipped, _) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &invalid, None);
        assert_eq!(flipped, 0, "degree-3 non-manifold edge must not be traversed by BFS");
    }

    #[test]
    fn shaders_at_keeps_last_texref_slot_with_preceding_tag6() {
        let mut r = Resource { sys: vec![0; 0x800], gfx: vec![], gfx_base: 0 };
        let put32 = |r: &mut Resource, o: usize, v: u32| r.sys[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |r: &mut Resource, o: usize, v: u64| r.sys[o..o + 8].copy_from_slice(&v.to_le_bytes());

        // Shader pointer array at 0x100 -> shader record at 0x200
        put64(&mut r, 0x100, 0x5000_0200);
        // Shader record ("atem") at 0x200: ta at 0x300, pt at 0x380
        put32(&mut r, 0x200, 0xbcf0_3fc1);
        r.sys[0x204..0x208].copy_from_slice(b"atem");
        put64(&mut r, 0x210, 0x5000_0300);
        put64(&mut r, 0x220, 0x5000_0380);

        // Param table at 0x380: 2 texture params (diffusetex, bumptex)
        r.sys[0x381] = 2;
        put32(&mut r, 0x388, 0xc8e8_c282);
        put32(&mut r, 0x390, 0x1e77_bf4c);

        // Texture pointer array at 0x300 -> grcTextureReference structs at 0x400, 0x450
        put64(&mut r, 0x300, 0x5000_0400);
        put64(&mut r, 0x308, 0x5000_0450);
        put64(&mut r, 0x430, 0x5000_0510);
        put64(&mut r, 0x480, 0x5000_0530);

        // TexRef 0 at 0x500..0x520 (tr = 0x510)
        put32(&mut r, 0x500, 6);
        put32(&mut r, 0x508, 0x1111_2222);
        put64(&mut r, 0x518, 0x1111_2222_3333_4444);
        // TexRef 1 (LAST slot) at 0x520..0x540 (tr = 0x530); followed by unrelated pointer at 0x540
        put32(&mut r, 0x520, 6);
        put32(&mut r, 0x528, 0x3333_4444);
        put64(&mut r, 0x538, 0x5555_6666_7777_8888);
        put64(&mut r, 0x540, 0x5000_0700);

        let shaders = shaders_at(&r, 0x100);
        assert_eq!(shaders.len(), 1);
        assert_eq!(shaders[0].textures.len(), 2);
        assert_eq!(shaders[0].textures[0].param_hash, "c8e8c282");
        assert_eq!(shaders[0].textures[0].hash64, "1111222233334444");
        assert_eq!(shaders[0].textures[0].hash32, "11112222");
        assert_eq!(shaders[0].textures[1].param_hash, "1e77bf4c");
        assert_eq!(shaders[0].textures[1].hash64, "5555666677778888");
        assert_eq!(shaders[0].textures[1].hash32, "33334444");
    }

    #[test]
    fn octa_decode_checked_decodes_10bit_and_8bit_and_rejects_zero() {
        assert!(octa_decode_checked(0).is_none(), "all-zero normal word must remain invalid");

        // bit 31 == 1: 10+10-bit octahedral encoding in bits[9:0] and bits[19:10].
        let pack10 = |ux: u32, uy: u32| (1u32 << 31) | ((uy & 1023) << 10) | (ux & 1023);
        let pz10 = octa_decode_checked(pack10(511, 511)).unwrap();
        assert!(pz10[2] > 0.998 && pz10[0].abs() < 0.01 && pz10[1].abs() < 0.01, "10-bit +Z: {pz10:?}");
        let px10 = octa_decode_checked(pack10(1023, 511)).unwrap();
        assert!(px10[0] > 0.998 && px10[1].abs() < 0.01 && px10[2].abs() < 0.01, "10-bit +X: {px10:?}");
        let nz10 = octa_decode_checked(pack10(0, 0)).unwrap();
        assert!(nz10[2] < -0.998 && nz10[0].abs() < 0.01 && nz10[1].abs() < 0.01, "10-bit -Z: {nz10:?}");

        // bit 31 == 0 (non-zero): 8+8-bit octahedral encoding in bits[7:0] and bits[15:8],
        // ignoring secondary payload bits[30:16].
        let pack8 = |ux: u32, uy: u32, extra: u32| ((extra & 0x7fff) << 16) | ((uy & 255) << 8) | (ux & 255);
        let pz8 = octa_decode_checked(pack8(128, 128, 0x5a3c)).unwrap();
        assert!(pz8[2] > 0.998 && pz8[0].abs() < 0.02 && pz8[1].abs() < 0.02, "8-bit +Z: {pz8:?}");
        let px8 = octa_decode_checked(pack8(255, 128, 0x1234)).unwrap();
        assert!(px8[0] > 0.998 && px8[1].abs() < 0.02 && px8[2].abs() < 0.02, "8-bit +X: {px8:?}");
        let my8 = octa_decode_checked(pack8(128, 0, 0x7fff)).unwrap();
        assert!(my8[1] < -0.998 && my8[0].abs() < 0.02 && my8[2].abs() < 0.02, "8-bit -Y: {my8:?}");
        let nz8 = octa_decode_checked(pack8(0, 0, 0x0001)).unwrap();
        assert!(nz8[2] < -0.998 && nz8[0].abs() < 0.01 && nz8[1].abs() < 0.01, "8-bit -Z: {nz8:?}");
    }

    #[test]
    fn rebuild_normals_double_sided_sheet_does_not_cancel_across_opposite_faces() {
        // Zero-thickness double-sided quad on z = 0:
        // - Front sheet faces -Z (verts 0..4, with vert 1 invalid and coincident seam copy 4 valid)
        // - Back sheet faces +Z (verts 5..9 at exact same 3D positions, with vert 6 invalid)
        // Same-hemisphere Pass 2 must rebuild vert 1 to -Z and vert 6 to +Z without canceling to noise.
        let positions = vec![
            [0.0, 0.0, 0.0], // 0 front
            [1.0, 0.0, 0.0], // 1 front (invalid)
            [1.0, 1.0, 0.0], // 2 front
            [0.0, 1.0, 0.0], // 3 front
            [1.0, 0.0, 0.0], // 4 front UV-seam duplicate of 1
            [0.0, 0.0, 0.0], // 5 back
            [1.0, 0.0, 0.0], // 6 back (invalid, coincident with 1 & 4)
            [1.0, 1.0, 0.0], // 7 back
            [0.0, 1.0, 0.0], // 8 back
        ];
        let mut normals = vec![
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 0.0], // invalid front
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0], // invalid back
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
        ];
        let invalid = vec![1, 6];
        // Front tris wound for -Z: (0,2,1), (0,3,2), plus UV-seam tri sharing 4: (0,2,4)
        // Back tris wound for +Z: (5,6,7), (5,7,8)
        let mut indices = vec![
            0, 2, 1,
            0, 3, 2,
            5, 6, 7,
            5, 7, 8,
        ];
        let (flipped, rebuilt) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &invalid, None);
        assert_eq!(flipped, 0);
        assert_eq!(rebuilt, 2);
        assert!(normals[1][2] < -0.999, "front-sheet invalid vertex must rebuild to -Z, got {:?}", normals[1]);
        assert!(normals[6][2] > 0.999, "back-sheet invalid vertex must rebuild to +Z, got {:?}", normals[6]);
    }

    #[test]
    fn rebuild_normals_tier1_repairs_inverted_normals_without_cancelling_opposing_seam() {
        // Two touching quad strips meeting face-to-face at z = 0 with opposite
        // normals (+Z lower lip, -Z upper lip). Vertex 2 on the lower lip carries
        // the upper lip's inverted (-Z) stored normal, while all vertices are
        // non-zero (invalid = []). Tier 1 must detect dot(n, own_fn) < 0 and
        // rebuild only vertex 2 to +Z via same-hemisphere welding without
        // cancelling against the coincident -Z upper lip.
        let positions = vec![
            // Lower lip (faces +Z)
            [0.0, 0.0, 0.0], // 0
            [1.0, 0.0, 0.0], // 1
            [1.0, 1.0, 0.0], // 2 (inverted normal!)
            [0.0, 1.0, 0.0], // 3
            // Upper lip (faces -Z, coincident touching sheet)
            [0.0, 0.0, 0.0], // 4
            [1.0, 0.0, 0.0], // 5
            [1.0, 1.0, 0.0], // 6
            [0.0, 1.0, 0.0], // 7
        ];
        let mut normals = vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0], // corrupted: opposite lip's normal!
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, -1.0],
        ];
        let mut indices = vec![
            0, 1, 2, 0, 2, 3, // lower lip: +Z
            4, 6, 5, 4, 7, 6, // upper lip: -Z
        ];
        let (flipped, rebuilt) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &[], None);
        assert_eq!(flipped, 0);
        assert_eq!(rebuilt, 1);
        assert!(normals[2][2] > 0.999, "Tier 1 must rebuild inverted seam vertex to +Z, got {:?}", normals[2]);
        assert!(normals[6][2] < -0.999, "opposing seam vertex must remain -Z, got {:?}", normals[6]);
    }

    #[test]
    fn rebuild_normals_tier2_repairs_proximity_transferred_fold_including_dot075() {
        // Synthetic smooth folded mesh with 20 columns:
        // - Lower sheet (y in [0, 1], z = 0) faces +Z (21+21 = 42 verts).
        // - Upper fold (y in [1, 2], z = 0) faces -Z (21+21 = 42 verts).
        // - Flat lid strip (y in [2, 3], z = 0) faces +Z (21+21 = 42 verts).
        // Inject retail-like proximity-transfer corruption:
        // - 14 vertices on the upper fold copy the +Z normal word of the lower sheet (dot = -1.0 -> Tier 1 + transfer conflict).
        // - 4 vertices on the lid strip receive a ~41 deg tilted normal (dot = 0.75 against +Z) that Tier 1 alone would miss.
        // Tier 2 must detect smooth surface (0 hard splits) + inverted seam + duplicate-payload conflicts and rebuild
        // the smooth shell via same-hemisphere welding so even the dot=0.75 vertices recover +Z (> 0.999).
        let cols = 20usize;
        let stride = cols + 1;
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut raw_words = Vec::new();
        let mut indices = Vec::new();
        let pack10 = |ux: u32, uy: u32| (1u32 << 31) | ((uy & 1023) << 10) | (ux & 1023);
        let w_pz = pack10(511, 511); // +Z
        let w_nz = pack10(0, 0);     // -Z
        let n_pz = octa_decode_checked(w_pz).unwrap();
        let n_nz = octa_decode_checked(w_nz).unwrap();
        // ~41 deg tilted normal: dot(n_tilt, +Z) ~= 0.75
        let w_tilt = pack10(751, 511);
        let n_tilt = octa_decode_checked(w_tilt).unwrap();
        assert!((n_tilt[2] - 0.75).abs() < 0.05, "expected dot ~= 0.75, got {:?}", n_tilt);

        let add_strip = |positions: &mut Vec<[f32; 3]>,
                         normals: &mut Vec<[f32; 3]>,
                         raw_words: &mut Vec<u32>,
                         indices: &mut Vec<u32>,
                         y0: f32,
                         y1: f32,
                         z: f32,
                         up: bool|
         -> usize {
            let base = positions.len();
            for row in 0..2 {
                let y = if row == 0 { y0 } else { y1 };
                for c in 0..=cols {
                    positions.push([c as f32 * 0.1, y, z]);
                    normals.push(if up { n_pz } else { n_nz });
                    raw_words.push(if up { w_pz } else { w_nz });
                }
            }
            for c in 0..cols {
                let a = (base + c) as u32;
                let b = (base + c + 1) as u32;
                let d = (base + stride + c + 1) as u32;
                let e = (base + stride + c) as u32;
                if up {
                    indices.extend_from_slice(&[a, b, d, a, d, e]);
                } else {
                    indices.extend_from_slice(&[a, d, b, a, e, d]);
                }
            }
            base
        };

        let _lower = add_strip(&mut positions, &mut normals, &mut raw_words, &mut indices, 0.0, 1.0, 0.0, true);
        let upper = add_strip(&mut positions, &mut normals, &mut raw_words, &mut indices, 1.0, 2.0, 0.001, false);
        let lid = add_strip(&mut positions, &mut normals, &mut raw_words, &mut indices, 2.0, 3.0, 0.002, true);

        // Corrupt 14 seam vertices on the -Z upper fold with the +Z lower-sheet normal word.
        for c in 0..14 {
            normals[upper + c] = n_pz;
            raw_words[upper + c] = w_pz;
        }
        // Corrupt 4 vertices on the +Z lid strip with dot ~= 0.75 tilted normal.
        for c in 4..8 {
            normals[lid + c] = n_tilt;
            raw_words[lid + c] = w_tilt;
        }

        let (flipped, rebuilt) =
            orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &[], Some(&raw_words));
        assert_eq!(flipped, 0);
        assert_eq!(rebuilt, positions.len(), "Tier 2 must rebuild full smooth shell");
        for c in 0..14 {
            assert!(normals[upper + c][2] < -0.999, "upper fold vert {c} must rebuild to -Z, got {:?}", normals[upper + c]);
        }
        for c in 4..8 {
            assert!(normals[lid + c][2] > 0.999, "lid dot=0.75 vert {c} must rebuild to +Z, got {:?}", normals[lid + c]);
        }
    }

    #[test]
    fn rebuild_normals_hard_edged_cube_preserves_split_normals() {
        // Standard hard-edged unit cube: 6 faces * 4 split vertices = 24 vertices, 8 unique corners.
        // Every vertex carries its face's exact normal; 100% of corners are intentional hard splits.
        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            ([0.0, 0.0, 1.0], [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0]]),
            ([0.0, 0.0, -1.0], [[0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 0.0]]),
            ([1.0, 0.0, 0.0], [[1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 1.0], [1.0, 0.0, 1.0]]),
            ([-1.0, 0.0, 0.0], [[0.0, 0.0, 1.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0]]),
            ([0.0, 1.0, 0.0], [[0.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]]),
            ([0.0, -1.0, 0.0], [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 0.0, 1.0]]),
        ];
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut indices = Vec::new();
        for (n, verts) in &faces {
            let b = positions.len() as u32;
            positions.extend_from_slice(verts);
            normals.extend_from_slice(&[*n; 4]);
            indices.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
        }
        let orig = normals.clone();
        let (flipped, rebuilt) = orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &[], None);
        assert_eq!(flipped, 0);
        assert_eq!(rebuilt, 0, "hard-edged cube must not trigger any normal rebuild");
        assert_eq!(normals, orig, "hard-edged split normals must stay verbatim");
    }

    #[test]
    fn rebuild_normals_unpopulated_zero_octa_payload_preserves_outward_winding() {
        // Curved dome (+Z-facing strip with outward-wound triangles) whose vertices
        // carry bit 31 = 1 + non-zero tangent bits but all-zero 20-bit octahedral
        // payload (decodes to (0, 0, -1)), plus 2 valid +Z anchor vertices.
        // Pre-Pass 1 must detect the unpopulated placeholder words so Pass 1 does
        // not flip the dome inside-out, and Pass 2 must rebuild all normals to +Z.
        let cols = 12usize;
        let stride = cols + 1;
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut raw_words = Vec::new();
        let mut indices = Vec::new();
        let w_placeholder = 0x8130_0000u32; // bit 31 = 1, bits[30:20] != 0, octa payload == 0 -> (0,0,-1)
        let w_px = (1u32 << 31) | (511 << 10) | 1023; // +X
        let n_placeholder = octa_decode_checked(w_placeholder).unwrap();
        let n_px = octa_decode_checked(w_px).unwrap();
        // Vertical wall facing +X (x = 0, y in [0, 1.2], z in [0, 1]) so |fn.z| = 0 < 0.7
        for row in 0..2 {
            let z = row as f32;
            for c in 0..=cols {
                positions.push([0.0, c as f32 * 0.1, z]);
                if row == 0 && c < 2 {
                    normals.push(n_px);
                    raw_words.push(w_px);
                } else {
                    normals.push(n_placeholder);
                    raw_words.push(w_placeholder);
                }
            }
        }
        for c in 0..cols {
            let a = c as u32;
            let b = (c + 1) as u32;
            let d = (stride + c + 1) as u32;
            let e = (stride + c) as u32;
            // Wound for +X normal: (b - a) = +Y, (d - a) = +Y + +Z -> cross = +X
            indices.extend_from_slice(&[a, b, d, a, d, e]);
        }
        let (flipped, rebuilt) =
            orient_and_rebuild_normals(&positions, &mut normals, &mut indices, &[], Some(&raw_words));
        assert_eq!(flipped, 0, "unpopulated zero-octa placeholders must not flip outward winding");
        assert_eq!(rebuilt, positions.len() - 2);
        for (i, n) in normals.iter().enumerate() {
            assert!(n[0] > 0.99, "vert {i} must point +X after rebuild, got {n:?}");
        }
    }

    #[test]
    fn decode_mesh_strict_leaves_inverted_normals_untouched() {
        // Minimal valid packed mesh blob + meshlet IB (1 triangle facing +Z, but
        // all 3 vertices store -Z normal in stream 2).
        // `decode_mesh_strict` (repair = false) must keep exact stored -Z normals
        // and original winding without flipping or rebuilding.
        let v = 3usize;
        let off_nrm = 0x80 + 8 * v;
        let mut blob = vec![0u8; off_nrm + 4 * v];
        // mode = 2 (identity axis order) at +0x6c
        blob[0x6c..0x70].copy_from_slice(&2u32.to_le_bytes());
        // Pack 3 positions: (0,0,0), (1,0,0), (0,1,0) with base=0, step=1
        let pack_pos = |x: u32, y: u32, z: u16| -> u64 {
            ((z as u64) << 48)
                | ((((y >> 8) & 0xffff) as u64) << 32)
                | ((((x >> 8) & 0xffff) as u64) << 16)
                | (((y & 0xff) as u64) << 8)
                | ((x & 0xff) as u64)
        };
        let pts = [(0u32, 0u32, 0u16), (1, 0, 0), (0, 1, 0)];
        for (i, &(x, y, z)) in pts.iter().enumerate() {
            blob[0x80 + 8 * i..0x80 + 8 * i + 8].copy_from_slice(&pack_pos(x, y, z).to_le_bytes());
        }
        // Stored normal = -Z (bit31 = 1, ux = 0, uy = 0)
        let w_nz: u32 = 1u32 << 31;
        for i in 0..v {
            blob[off_nrm + 4 * i..off_nrm + 4 * i + 4].copy_from_slice(&w_nz.to_le_bytes());
        }
        let h = MeshBlobHeader {
            vertex_count_guess: Some(v as u32),
            float_positions: false,
            position_base: [0.0, 0.0, 0.0],
            position_step: [1.0, 1.0, 1.0],
            w: 0.0,
            unk_5c: 0,
            sections: vec![(0, 0x80, 0x42), (2, off_nrm as u32, 0x21)],
        };
        // Meshlet IB: 1 meshlet, 1 triangle (0, 1, 2 -> +Z face), 3 remap entries [0, 1, 2]
        let mut ib = Vec::new();
        ib.extend_from_slice(&1u16.to_le_bytes()); // meshlet count
        ib.extend_from_slice(&0u16.to_le_bytes());
        ib.extend_from_slice(&1u32.to_le_bytes()); // tri count
        ib.extend_from_slice(&3u32.to_le_bytes()); // remap count
        let mut desc = [0u8; 16];
        desc[0..2].copy_from_slice(&2u16.to_le_bytes()); // local vertex count - 1 = 2 (3 verts)
        ib.extend_from_slice(&desc); // descriptor: remap_start = 0 at +0x10
        let tri_word: u32 = (0u32) | (1u32 << 7) | (2u32 << 14); // ml = 0, (0, 1, 2)
        ib.extend_from_slice(&tri_word.to_le_bytes());
        for r in 0u16..3 {
            ib.extend_from_slice(&r.to_le_bytes());
        }

        let strict = decode_mesh_strict(&blob, &h, &ib).expect("strict decode must succeed");
        assert_eq!(strict.flipped, 0);
        assert_eq!(strict.rebuilt_normals, 0);
        assert_eq!(strict.indices, vec![0, 1, 2], "strict decode must preserve exact raw winding");
        let sn = strict.normals.expect("strict decode must return normals");
        for n in &sn {
            assert!(n[2] < -0.998, "strict decode must preserve raw -Z normal, got {n:?}");
        }
    }

    #[test]
    fn find_models_reads_render_mask_and_classifies_proxy() {
        let mut r = Resource { sys: vec![0; 0x800], gfx: vec![], gfx_base: 0 };
        let put16 = |r: &mut Resource, o: usize, v: u16| r.sys[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let put64 = |r: &mut Resource, o: usize, v: u64| r.sys[o..o + 8].copy_from_slice(&v.to_le_bytes());

        // Geometry record at 0x108 (rec_start = 0x100) and 0x158 (rec_start = 0x150).
        let geoms = vec![
            Geometry { vertex_buffer: 0, index_buffer: 1, record_off: 0x108 },
            Geometry { vertex_buffer: 2, index_buffer: 3, record_off: 0x158 },
        ];
        // Model 0 at struct_off = 0x208 (main pass: m_Mask = 0xc1 at +0x2c = 0x234).
        put64(&mut r, 0x208, 0x5000_0300); // geom ptr array
        put16(&mut r, 0x210, 1);
        put16(&mut r, 0x212, 1);
        put64(&mut r, 0x220, 0x5000_0320); // shader index array
        r.sys[0x234] = 0xc1;
        put64(&mut r, 0x300, 0x5000_0100);
        put16(&mut r, 0x320, 0);

        // Model 1 at struct_off = 0x288 (shadow/RT proxy: m_Mask = 0xae at +0x2c = 0x2b4).
        put64(&mut r, 0x288, 0x5000_0340);
        put16(&mut r, 0x290, 1);
        put16(&mut r, 0x292, 1);
        put64(&mut r, 0x2a0, 0x5000_0360);
        r.sys[0x2b4] = 0xae;
        put64(&mut r, 0x340, 0x5000_0150);
        put16(&mut r, 0x360, 1);

        let models = find_models(&r, &geoms);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].render_mask, 0xc1);
        assert!(!models[0].is_proxy());
        assert_eq!(models[1].render_mask, 0xae);
        assert!(models[1].is_proxy());

        // Zero mask (synthetic/legacy) and odd masks (bit 0 set) are non-proxy; even non-zero masks are proxy.
        let mut zero_mask = models[0].clone();
        zero_mask.render_mask = 0x00;
        assert!(!zero_mask.is_proxy());
        zero_mask.render_mask = 0xff;
        assert!(!zero_mask.is_proxy());
        zero_mask.render_mask = 0x80;
        assert!(zero_mask.is_proxy());
    }
}
