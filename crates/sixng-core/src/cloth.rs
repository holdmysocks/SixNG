//! Verlet cloth and character soft bodies: unnamed `packs.rpf` (and map pack)
//! resources with system byte `0x1A = 2` (flags, canopies, awnings, tarps,
//! garment pieces). Character garment cloth carries tag `0x7d8f3db3` at `0x1C`
//! (`SOFT_TAG`) and binds dual garment-morph (`GM_*`) and body (`BM_*`/`MH_*`/`RB_*`)
//! skeletons; environment cloth has tag `0`.
//!
//! System page layout: two consecutive `0x2A0`-byte `phVerletCloth` LOD structs
//! starting at `0x020` (LOD 0) and `0x2C0` (LOD 1), followed by LOD transfer
//! weight tables at `0x570`/`0x580`.
//!
//! Inside each `0x2A0`-byte LOD block (`base = 0x020` / `0x2C0`):
//! * `+0x008`: `{ptr, u16 n, u16 cap}` — `n` particles `[x, y, z, inv_mass]`
//!   (model space, Z-up metres; `inv_mass = 1 / (areal_density * voronoi_area)`).
//! * `+0x018`: `{ptr, u16 m, u16 cap}` — `m` constraint edges
//!   `{u16 a, u16 b, f32 rest_length, f32 k, u32 flags}`, graph-colored into
//!   8-wide SIMD batches (`a == 0 && b == 0 && k == 0` are dummy padding lanes;
//!   all real edges match their rest-pose particle distance).
//! * `+0x0F0`: `u64` per-LOD asset GUID.
//! * `+0x120`: `f32` total mass in kg (`== sum(1 / inv_mass)`).
//! * `+0x140`: `{ptr, u32 align8(n), u32 align8(n)}` — `22 B` per-vertex 1-ring
//!   adjacency / bend descriptors.
//! * `+0x150..+0x180`: four `u16[align8(n)]` neighbor tables (`+V, -V, -U, +U`)
//!   for SIMD normal recomputation.
//! * `+0x190`: `ptr` — `n × 40 B` primary 8-bone skinning table (`8 × u32` bone
//!   hashes + `8 × u8` normalized weights summing to ~255; `GM_*` garment-morph
//!   body-slider rig on character cloth), paired with SwissTable bone map at `+0x1B0`.
//! * `+0x200`: `ptr` — `n × 40 B` secondary 8-bone skinning table (`BM_*`/`MH_*`/
//!   `RB_*` animation skeleton on character cloth), paired with map at `+0x220`.
//! * `+0x230`/`+0x238`: `u32 count` + `ptr` to `count × 24 B` named per-vertex
//!   `u8[n]` weight/pin-radius channels (`e4df46d5` = `"default"`, `e3da9c8b` =
//!   `"Legacy"`, plus 13 character posture-context weight sets).
//! * `+0x240`/`+0x248`: `u32 count` + `ptr` to `u16[count]` quad surface mesh
//!   topology (`4 × u16` per quad).
//! * `+0x268`: `ptr` — `9 × align8(n)` SoA SIMD-8 `f32` rest state
//!   `[pos.x, pos.y, pos.z, frame_quat.x, frame_quat.y, frame_quat.z, frame_quat.w,
//!   inv_mass, voronoi_area]`.
//! * `+0x270`/`+0x278`: `u32 count` + `ptr` to SwissTable named vertex selection
//!   sets (`0x89ddc1f5` = corner/anchor vertex indices).
//! * `+0x298`/`+0x29A`/`+0x29C`: `u16 n_stretch`, `u16 n_shear`, `u32 n_bend`
//!   (`n_stretch + n_shear + n_bend + pad_edges == m`).
use crate::resource::Resource;
use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const TYPE_CLOTH: u8 = 2;
/// Byte `0x1A` of the box-volume resources (same tag at `0x1C` as character cloth).
pub const TYPE_VOLUMES: u8 = 5;
/// Tag at `0x1C` distinguishing character garment cloth (`SOFT_TAG`) from environment cloth (`0`).
pub const SOFT_TAG: u32 = 0x7d8f_3db3;

/// Base offset of LOD 0 inside a `TYPE_CLOTH` system page.
pub const LOD0_BASE: usize = 0x020;
/// Byte stride between LOD 0 (`0x020`) and LOD 1 (`0x2C0`).
pub const LOD_STRIDE: usize = 0x2A0;

/// Well-known per-vertex weight channel hashes (`+0x238` inside a LOD struct).
pub const CHANNEL_DEFAULT: u32 = 0xe4df_46d5; // joaat("default")
pub const CHANNEL_LEGACY: u32 = 0xe3da_9c8b; // joaat("Legacy")

/// One oriented box of a volume set.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BoxVolume {
    /// Centre (model space, Z-up metres).
    pub centre: [f32; 3],
    /// Rotation quaternion (x, y, z, w).
    pub rotation: [f32; 4],
    /// Half extents along the box's own axes.
    pub half: [f32; 3],
}

/// Box volumes stored next to cloth resources: system byte `0x1A = 5` and
/// `SOFT_TAG` at `0x1C`. Layout: `u32` count at `0x28`, `ptr` at `0x30` to
/// `count` entries of `0x90` bytes (`+0x00` vec3 centre, `+0x10` quaternion,
/// `+0x50` vec3 half extents); `u32` group count at `0x3C` and `ptr` at `0x40`
/// to a SwissTable hash map of `{u32 key, u32 0, u32 n, u32 cap, ptr u16[]}`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Volumes {
    pub boxes: Vec<BoxVolume>,
    /// `(key hash, box indices)`
    pub groups: Vec<(String, Vec<u16>)>,
}

pub fn is_volumes(sys: &[u8]) -> bool {
    sys.len() >= 0x48 && sys[0x1A] == TYPE_VOLUMES && u32::from_le_bytes(sys[0x1C..0x20].try_into().unwrap()) == SOFT_TAG
}

pub fn parse_volumes(r: &Resource) -> Result<Volumes> {
    if !is_volumes(&r.sys) {
        bail!("not a volume resource");
    }
    let n = r.u32(0x28) as usize;
    let Some(arr) = r.sys_off(r.u64(0x30)) else { bail!("box array pointer outside the system page") };
    if n == 0 || n > 4096 || arr + 0x90 * n > r.sys.len() {
        bail!("bad box count {n}");
    }
    let f3 = |o: usize| [r.f32(o), r.f32(o + 4), r.f32(o + 8)];
    let boxes: Vec<BoxVolume> = (0..n)
        .map(|i| {
            let e = arr + 0x90 * i;
            BoxVolume { centre: f3(e), rotation: [r.f32(e + 0x10), r.f32(e + 0x14), r.f32(e + 0x18), r.f32(e + 0x1C)], half: f3(e + 0x50) }
        })
        .collect();
    if boxes.iter().any(|b| {
        let q = b.rotation.iter().map(|x| x * x).sum::<f32>();
        (q - 1.0).abs() > 1e-2 || !b.centre.iter().chain(&b.half).all(|v| v.is_finite() && v.abs() < 1e4)
    }) {
        bail!("box not a unit rotation / finite size");
    }
    let mut groups = Vec::new();
    if let Some(m) = r.sys_off(r.u64(0x40)) {
        for k in 0..(r.u32(0x3C) as usize).min(1024) {
            let e = m + 16 + 24 * k;
            if e + 24 > r.sys.len() {
                break;
            }
            let cnt = r.u32(e + 8) as usize;
            let idx: Vec<u16> = match r.sys_off(r.u64(e + 16)) {
                Some(l) if l + 2 * cnt <= r.sys.len() && cnt <= n => (0..cnt).map(|j| r.u16(l + 2 * j)).collect(),
                _ => Vec::new(),
            };
            groups.push((format!("{:08x}", r.u32(e)), idx));
        }
    }
    Ok(Volumes { boxes, groups })
}

impl Volumes {
    /// Wireframe GLB: the 12 edges of every box.
    pub fn glb(&self, name: &str, extras: serde_json::Value) -> Vec<u8> {
        let mut pos = Vec::new();
        let mut seg = Vec::new();
        for b in &self.boxes {
            let [x, y, z, w] = b.rotation;
            let rot = |v: [f32; 3]| {
                let q = [x, y, z];
                let c = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                let t = c(q, v).map(|k| 2.0 * k);
                let u = c(q, t);
                [0, 1, 2].map(|k| v[k] + w * t[k] + u[k])
            };
            let base = pos.len() as u32;
            for i in 0..8u32 {
                let s = |bit: u32, h: f32| if i >> bit & 1 == 1 { h } else { -h };
                let p = rot([s(0, b.half[0]), s(1, b.half[1]), s(2, b.half[2])]);
                pos.push([b.centre[0] + p[0], b.centre[1] + p[1], b.centre[2] + p[2]]);
            }
            for i in 0..8u32 {
                for bit in 0..3 {
                    if i >> bit & 1 == 0 {
                        seg.push(base + i);
                        seg.push(base + (i | 1 << bit));
                    }
                }
            }
        }
        crate::gltf::lines_glb(name, &pos, &[], &[], &seg, &[], extras)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub a: u16,
    pub b: u16,
    pub rest: f32,
    pub k: f32,
    pub flags: u32,
}

impl Edge {
    /// True for a SIMD-8 dummy padding lane (`a == 0 && b == 0 && k == 0.0`).
    pub fn is_padding(&self) -> bool {
        self.a == 0 && self.b == 0 && self.k == 0.0
    }
}

/// Up to 8 bone influences for one cloth particle (`40 B`: `8 × u32` bone hash + `8 × u8` weight).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParticleSkin {
    pub bones: [u32; 8],
    pub weights: [u8; 8],
}

/// One named per-vertex `u8` weight/pin-radius channel (`+0x238` inside a LOD struct).
#[derive(Debug, Clone, serde::Serialize)]
pub struct VertexChannel {
    pub hash: u32,
    pub name: Option<String>,
    pub values: Vec<u8>,
}

/// One named vertex selection set (`+0x278` SwissTable, e.g. `0x89ddc1f5` anchor/corner vertices).
#[derive(Debug, Clone, serde::Serialize)]
pub struct VertexSelection {
    pub hash: String,
    pub indices: Vec<u16>,
}

/// Decoded single LOD (`0x2A0`-byte `phVerletCloth` block).
pub struct Set {
    /// `[x, y, z, inv_mass]` in model space (Z-up metres).
    pub particles: Vec<[f32; 4]>,
    /// All stored edge records, including SIMD-8 padding lanes.
    pub edges: Vec<Edge>,
    /// Per-LOD 64-bit asset GUID (`+0x0F0`), 0 if absent.
    pub guid: u64,
    /// Total cloth mass in kg (`+0x120`, equals `sum(1 / inv_mass)`).
    pub total_mass_kg: f32,
    /// Exact non-padding edge partition (`+0x298..+0x29E`): stretch, shear (quad diagonals), bend.
    pub n_stretch: u16,
    pub n_shear: u16,
    pub n_bend: u32,
    /// Quad surface topology (`+0x248`): groups of 4 particle indices `[a, b, c, d]`.
    pub quads: Vec<[u16; 4]>,
    /// Per-particle tangent-frame unit quaternions `(qx, qy, qz, qw)` from SoA `+0x268` arrays `3..6`.
    pub frame_quats: Vec<[f32; 4]>,
    /// Per-particle Voronoi areas (`m²`) from SoA `+0x268` array `8`.
    pub voronoi_areas: Vec<f32>,
    /// Primary 8-bone skinning table (`+0x190`): `GM_*` garment-morph rig on character cloth.
    pub garment_bindings: Vec<ParticleSkin>,
    /// Secondary 8-bone skinning table (`+0x200`): `BM_*`/`MH_*`/`RB_*` body skeleton on character cloth.
    pub body_bindings: Vec<ParticleSkin>,
    /// Per-vertex named `u8` weight/pin-radius channels (`+0x238`).
    pub channels: Vec<VertexChannel>,
    /// Named vertex selection sets (`+0x278`, e.g. `0x89ddc1f5` corners/anchors).
    pub selections: Vec<VertexSelection>,
}

impl Set {
    /// Number of real (non-padding) constraint edges.
    pub fn real_edge_count(&self) -> usize {
        self.edges.iter().filter(|e| !e.is_padding()).count()
    }

    /// Number of SIMD-8 dummy padding lanes in the edge array.
    pub fn padding_edge_count(&self) -> usize {
        self.edges.iter().filter(|e| e.is_padding()).count()
    }

    /// Real edges whose rest length matches the stored particle distance (1 mm + 0.1 %).
    pub fn rest_matches(&self) -> usize {
        self.edges
            .iter()
            .filter(|e| !e.is_padding())
            .filter(|e| {
                let (p, q) = (self.particles[e.a as usize], self.particles[e.b as usize]);
                let d = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt();
                (d - e.rest).abs() <= 1e-3 + 1e-3 * e.rest
            })
            .count()
    }

    /// Total surface area (`m²`) summed across all decoded quads (falls back to Voronoi sum).
    pub fn surface_area_m2(&self) -> f32 {
        if !self.quads.is_empty() {
            let tri = |i: u16, j: u16, k: u16| -> f32 {
                let (a, b, c) = (self.particles[i as usize], self.particles[j as usize], self.particles[k as usize]);
                let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let cx = u[1] * v[2] - u[2] * v[1];
                let cy = u[2] * v[0] - u[0] * v[2];
                let cz = u[0] * v[1] - u[1] * v[0];
                0.5 * (cx * cx + cy * cy + cz * cz).sqrt()
            };
            self.quads.iter().map(|&[a, b, c, d]| tri(a, b, c) + tri(a, c, d)).sum()
        } else {
            self.voronoi_areas.iter().copied().sum()
        }
    }

    /// Computed areal textile density in g/m² (GSM), e.g. 200 / 250 / 300 GSM for retail fabrics.
    pub fn areal_density_gsm(&self) -> Option<f32> {
        let area = self.surface_area_m2();
        let mass = if self.total_mass_kg > 0.0 {
            self.total_mass_kg
        } else {
            self.particles.iter().filter(|p| p[3] > 0.0).map(|p| 1.0 / p[3]).sum()
        };
        (area > 1e-7 && mass > 0.0).then_some((mass / area) * 1000.0)
    }

    /// Unique bone hashes referenced with non-zero weight in a binding table.
    pub fn unique_bones(bindings: &[ParticleSkin]) -> Vec<u32> {
        let mut s = BTreeSet::new();
        for b in bindings {
            for (&h, &w) in b.bones.iter().zip(&b.weights) {
                if w > 0 && h != 0 {
                    s.insert(h);
                }
            }
        }
        s.into_iter().collect()
    }

    /// Triangulate decoded quad surface topology into triangle indices `[a, b, c, a, c, d]`,
    /// omitting degenerate second triangles where vertices coincide.
    pub fn triangles(&self, base_vertex: u32) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.quads.len() * 6);
        for &[a, b, c, d] in &self.quads {
            let (a, b, c, d) = (base_vertex + a as u32, base_vertex + b as u32, base_vertex + c as u32, base_vertex + d as u32);
            if a != b && b != c && a != c {
                out.extend_from_slice(&[a, b, c]);
            }
            if a != c && c != d && a != d {
                out.extend_from_slice(&[a, c, d]);
            }
        }
        out
    }

    /// Look up a named per-vertex channel by hash (e.g. `CHANNEL_DEFAULT`).
    pub fn channel(&self, hash: u32) -> Option<&VertexChannel> {
        self.channels.iter().find(|c| c.hash == hash)
    }
}

pub struct Cloth {
    /// True for character garment cloth (`SOFT_TAG` = `0x7d8f3db3`), false for environment cloth.
    pub soft: bool,
    pub sets: Vec<Set>,
    /// LOD 0 -> LOD 1 linear transfer weight rows (`8 × f32` per LOD 1 / LOD 0 vertex from `+0x570`/`+0x580`).
    pub lod_transfer_counts: [usize; 2],
    /// Hashes in the system page that resolve to known names (garments,
    /// tuning profiles, bones), with their offsets.
    pub names: Vec<(usize, String)>,
}

/// Cheap test on the system page alone.
pub fn is_cloth(sys: &[u8]) -> bool {
    if sys.len() < 0x48 || sys[0x1A] != TYPE_CLOTH {
        return false;
    }
    let tag = u32::from_le_bytes(sys[0x1C..0x20].try_into().unwrap());
    tag == 0 || tag == SOFT_TAG
}

fn known_channel_name(hash: u32) -> Option<&'static str> {
    match hash {
        CHANNEL_DEFAULT => Some("default"),
        CHANNEL_LEGACY => Some("Legacy"),
        _ => None,
    }
}

fn read_bindings(r: &Resource, ptr_off: usize, n: usize) -> Vec<ParticleSkin> {
    if ptr_off + 8 > r.sys.len() || n == 0 {
        return Vec::new();
    }
    let Some(off) = r.sys_off(r.u64(ptr_off)) else { return Vec::new() };
    if off + 40 * n > r.sys.len() {
        return Vec::new();
    }
    (0..n)
        .map(|i| {
            let o = off + 40 * i;
            let mut bones = [0u32; 8];
            for (k, b) in bones.iter_mut().enumerate() {
                *b = r.u32(o + 4 * k);
            }
            let mut weights = [0u8; 8];
            weights.copy_from_slice(&r.sys[o + 32..o + 40]);
            ParticleSkin { bones, weights }
        })
        .collect()
}

fn read_set(r: &Resource, base: usize, names: &HashMap<u32, String>) -> Result<Option<Set>> {
    let at = base + 0x008;
    if r.sys.len() < at + 0x1C {
        return Ok(None);
    }
    let (pp, n, ep, m) = (r.u64(at), r.u16(at + 8) as usize, r.u64(at + 0x10), r.u16(at + 0x18) as usize);
    if n == 0 {
        return Ok(None);
    }
    let (Some(po), Some(eo)) = (r.sys_off(pp), if m == 0 { Some(0) } else { r.sys_off(ep) }) else {
        bail!("particle / edge pointer outside the system page")
    };
    if po + 16 * n > r.sys.len() || eo + 16 * m > r.sys.len() {
        bail!("particle / edge array past the system page");
    }
    let particles: Vec<[f32; 4]> = (0..n).map(|i| [r.f32(po + 16 * i), r.f32(po + 16 * i + 4), r.f32(po + 16 * i + 8), r.f32(po + 16 * i + 12)]).collect();
    let edges: Vec<Edge> = (0..m)
        .map(|i| {
            let o = eo + 16 * i;
            Edge { a: r.u16(o), b: r.u16(o + 2), rest: r.f32(o + 4), k: r.f32(o + 8), flags: r.u32(o + 12) }
        })
        .collect();
    if edges.iter().any(|e| e.a as usize >= n || e.b as usize >= n) {
        bail!("edge index past the particle count");
    }
    if particles.iter().any(|p| !p[..3].iter().all(|v| v.is_finite() && v.abs() < 1e4)) {
        bail!("particle position not finite");
    }

    let has_full = base + LOD_STRIDE <= r.sys.len();
    let guid = if has_full { r.u64(base + 0x0F0) } else { 0 };
    let total_mass_kg = if has_full {
        let m_val = r.f32(base + 0x120);
        if m_val.is_finite() && m_val >= 0.0 { m_val } else { 0.0 }
    } else {
        0.0
    };
    let (n_stretch, n_shear, n_bend) = if has_full {
        (r.u16(base + 0x298), r.u16(base + 0x29A), r.u32(base + 0x29C))
    } else {
        (0, 0, 0)
    };

    // Quad surface topology (`+0x240` count, `+0x248` u16 array).
    let mut quads = Vec::new();
    if has_full {
        let qcount = r.u32(base + 0x240) as usize;
        if qcount >= 4 && qcount % 4 == 0 && qcount <= 65536 {
            if let Some(qo) = r.sys_off(r.u64(base + 0x248)) {
                if qo + 2 * qcount <= r.sys.len() {
                    let mut valid = true;
                    let mut tmp = Vec::with_capacity(qcount / 4);
                    for i in (0..qcount).step_by(4) {
                        let q = [r.u16(qo + 2 * i), r.u16(qo + 2 * (i + 1)), r.u16(qo + 2 * (i + 2)), r.u16(qo + 2 * (i + 3))];
                        if q.iter().any(|&v| v as usize >= n) {
                            valid = false;
                            break;
                        }
                        tmp.push(q);
                    }
                    if valid {
                        quads = tmp;
                    }
                }
            }
        }
    }

    // SoA SIMD-8 rest state (`+0x268`: 9 × align8(n) f32 arrays).
    let mut frame_quats = Vec::new();
    let mut voronoi_areas = Vec::new();
    if has_full {
        let a8 = (n + 7) & !7;
        if let Some(so) = r.sys_off(r.u64(base + 0x268)) {
            if so + 9 * a8 * 4 <= r.sys.len() {
                let mut qs = Vec::with_capacity(n);
                let mut areas = Vec::with_capacity(n);
                let mut ok = true;
                for i in 0..n {
                    let q = [
                        r.f32(so + (3 * a8 + i) * 4),
                        r.f32(so + (4 * a8 + i) * 4),
                        r.f32(so + (5 * a8 + i) * 4),
                        r.f32(so + (6 * a8 + i) * 4),
                    ];
                    let area = r.f32(so + (8 * a8 + i) * 4);
                    let qn = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
                    if !area.is_finite() || area < 0.0 || !qn.is_finite() || (qn - 1.0).abs() > 0.05 {
                        ok = false;
                        break;
                    }
                    qs.push(q);
                    areas.push(area);
                }
                if ok {
                    frame_quats = qs;
                    voronoi_areas = areas;
                }
            }
        }
    }

    // Dual 8-bone skinning tables (`+0x190` GM_* garment morph, `+0x200` BM_*/MH_*/RB_* body).
    let garment_bindings = if has_full { read_bindings(r, base + 0x190, n) } else { Vec::new() };
    let body_bindings = if has_full { read_bindings(r, base + 0x200, n) } else { Vec::new() };

    // Named per-vertex u8 weight/pin-radius channels (`+0x230` count, `+0x238` ptr to 24 B headers).
    let mut channels = Vec::new();
    if has_full {
        let nch = (r.u32(base + 0x230) as usize).min(64);
        if nch > 0 {
            if let Some(co) = r.sys_off(r.u64(base + 0x238)) {
                if co + 24 * nch <= r.sys.len() {
                    for i in 0..nch {
                        let e = co + 24 * i;
                        let hash = r.u32(e);
                        let cnt = r.u32(e + 8) as usize;
                        if cnt == n {
                            if let Some(vo) = r.sys_off(r.u64(e + 16)) {
                                if vo + cnt <= r.sys.len() {
                                    let name = known_channel_name(hash)
                                        .map(str::to_string)
                                        .or_else(|| names.get(&hash).cloned())
                                        .or_else(|| crate::names::lookup(hash, crate::names::Ctx::Field));
                                    channels.push(VertexChannel { hash, name, values: r.sys[vo..vo + cnt].to_vec() });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Named vertex selection sets (`+0x270` count, `+0x278` SwissTable: 16 ctrl bytes + count × 24 B).
    let mut selections = Vec::new();
    if has_full {
        let nsel = (r.u32(base + 0x270) as usize).min(64);
        if nsel > 0 {
            if let Some(so) = r.sys_off(r.u64(base + 0x278)) {
                for k in 0..nsel {
                    let e = so + 16 + 24 * k;
                    if e + 24 > r.sys.len() {
                        break;
                    }
                    let key = r.u32(e);
                    let cnt = r.u32(e + 8) as usize;
                    if cnt == 0 || cnt > n {
                        continue;
                    }
                    if let Some(lo) = r.sys_off(r.u64(e + 16)) {
                        if lo + 2 * cnt <= r.sys.len() {
                            let idxs: Vec<u16> = (0..cnt).map(|j| r.u16(lo + 2 * j)).collect();
                            if idxs.iter().all(|&v| (v as usize) < n) {
                                selections.push(VertexSelection { hash: format!("{key:08x}"), indices: idxs });
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(Some(Set {
        particles,
        edges,
        guid,
        total_mass_kg,
        n_stretch,
        n_shear,
        n_bend,
        quads,
        frame_quats,
        voronoi_areas,
        garment_bindings,
        body_bindings,
        channels,
        selections,
    }))
}

/// Decode a cloth / character soft-body resource from its system page.
pub fn parse(r: &Resource, names: &HashMap<u32, String>) -> Result<Cloth> {
    if !is_cloth(&r.sys) {
        bail!("not a cloth resource");
    }
    let mut sets = Vec::new();
    match read_set(r, LOD0_BASE, names)? {
        Some(s) => sets.push(s),
        None => bail!("no particles"),
    }
    // LOD 1 (`0x2C0`): optional, ignored when absent or malformed.
    if let Ok(Some(s)) = read_set(r, LOD0_BASE + LOD_STRIDE, names) {
        sets.push(s);
    }
    // Tail LOD transfer tables at `+0x568/+0x570` (LOD 1 count) and `+0x578/+0x580` (LOD 0 count).
    let mut lod_transfer_counts = [0usize; 2];
    if r.sys.len() >= 0x588 {
        for (slot, (cnt_off, ptr_off)) in [(0x568usize, 0x570usize), (0x578usize, 0x580usize)].into_iter().enumerate() {
            let cnt = r.u32(cnt_off) as usize;
            if cnt > 0 && cnt <= 65536 {
                if let Some(po) = r.sys_off(r.u64(ptr_off)) {
                    if po + 32 * cnt <= r.sys.len() {
                        lod_transfer_counts[slot] = cnt;
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    for o in (0..r.sys.len().saturating_sub(3)).step_by(4) {
        let h = r.u32(o);
        if h < 0x1000 || h == SOFT_TAG {
            continue;
        }
        if let Some(n) = names.get(&h).cloned().or_else(|| crate::names::lookup(h, crate::names::Ctx::Field).filter(|n| n.len() > 3)) {
            found.push((o, n));
        }
    }
    Ok(Cloth { soft: r.u32(0x1C) == SOFT_TAG, sets, lod_transfer_counts, names: found })
}

impl Cloth {
    /// Export cloth GLB: triangulated quad surface mesh (`mode 4`, LOD 0) plus
    /// real non-padding Verlet constraint edges (`mode 1`), with per-vertex
    /// `_WIDTH` carrying the normalized `"default"` (`e4df46d5`) pin/weight
    /// channel when present.
    pub fn glb(&self, name: &str, extras: serde_json::Value) -> Vec<u8> {
        let mut pos = Vec::new();
        let mut seg = Vec::new();
        let mut tris = Vec::new();
        let mut weights = Vec::new();
        let has_default_w = self.sets.first().and_then(|s| s.channel(CHANNEL_DEFAULT)).is_some();
        for (si, s) in self.sets.iter().enumerate() {
            let base = pos.len() as u32;
            pos.extend(s.particles.iter().map(|p| [p[0], p[1], p[2]]));
            if has_default_w {
                if let Some(ch) = s.channel(CHANNEL_DEFAULT) {
                    weights.extend(ch.values.iter().map(|&v| v as f32 / 255.0));
                } else {
                    weights.extend(std::iter::repeat_n(0.0f32, s.particles.len()));
                }
            }
            for e in s.edges.iter().filter(|e| !e.is_padding()) {
                seg.push(base + e.a as u32);
                seg.push(base + e.b as u32);
            }
            // Emit surface triangles for LOD 0 so both LODs don't Z-fight on top of each other.
            if si == 0 && !s.quads.is_empty() {
                tris.extend(s.triangles(base));
            }
        }
        crate::gltf::lines_glb(name, &pos, &weights, &[], &seg, &tris, extras)
    }

    pub fn bbox(&self) -> [[f32; 3]; 2] {
        let mut b = [[f32::MAX; 3], [f32::MIN; 3]];
        for p in self.sets.iter().flat_map(|s| &s.particles) {
            for a in 0..3 {
                b[0][a] = b[0][a].min(p[a]);
                b[1][a] = b[1][a].max(p[a]);
            }
        }
        b
    }
}

/// Garment collision-capsule pairing between `char_bipedbounds_<sex>_<garment>`
/// fragment entries (`layer_36` cloth collision capsules) and garment drawables.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BipedBoundsLink {
    pub bounds_id: String,
    pub bounds_name: String,
    pub sex: String,
    pub garment_name: String,
    pub garment_id: Option<String>,
}

/// Strip `char_bipedbounds_<female|male>_` from a biped-bounds fragment name,
/// returning `Some((sex, suffix))`.
pub fn parse_biped_bounds_name(name: &str) -> Option<(&'static str, &str)> {
    let rest = name.strip_prefix("char_bipedbounds_")?;
    if let Some(g) = rest.strip_prefix("female_") {
        Some(("female", g))
    } else if let Some(g) = rest.strip_prefix("male_") {
        Some(("male", g))
    } else {
        None
    }
}

/// Build a lookup from garment drawable name -> matching `char_bipedbounds_*`
/// entry ids (e.g. `apronbib_fr1_000_regular_knee_ws00_full` ->
/// `char_bipedbounds_female_apronbib_fr1_000_regular_knee_ws00_full`).
pub fn garment_biped_bounds(all: &[crate::scan::Entry]) -> Vec<BipedBoundsLink> {
    let by_name: HashMap<&str, &str> = all
        .iter()
        .filter_map(|e| {
            let n = e.name.as_deref()?;
            (!n.starts_with("char_bipedbounds_")).then_some((n, e.id.as_str()))
        })
        .collect();
    let mut out = Vec::new();
    for e in all {
        let Some(name) = e.name.as_deref() else { continue };
        let Some((sex, garment)) = parse_biped_bounds_name(name) else { continue };
        out.push(BipedBoundsLink {
            bounds_id: e.id.clone(),
            bounds_name: name.to_string(),
            sex: sex.to_string(),
            garment_name: garment.to_string(),
            garment_id: by_name.get(garment).map(|s| (*s).to_string()),
        });
    }
    out
}

/// Find the `char_bipedbounds_*` fragment entry matching a garment drawable name.
pub fn biped_bounds_for_garment<'a>(all: &'a [crate::scan::Entry], garment_name: &str) -> Option<&'a crate::scan::Entry> {
    all.iter().find(|e| {
        e.name
            .as_deref()
            .and_then(parse_biped_bounds_name)
            .is_some_and(|(_, g)| g.eq_ignore_ascii_case(garment_name))
    })
}

fn resolve_bone_list(hashes: &[u32], names: &HashMap<u32, String>) -> Vec<String> {
    hashes
        .iter()
        .map(|&h| {
            names
                .get(&h)
                .cloned()
                .or_else(|| crate::names::lookup(h, crate::names::Ctx::Field))
                .unwrap_or_else(|| format!("{h:08x}"))
        })
        .collect()
}

/// Collect garment-morph (`GM_*`) bone names from a small sample of garment
/// drawables in `all` so cloth primary skinning tables resolve alongside
/// `groom::bone_names`'s body (`BM_*`/`MH_*`/`RB_*`) skeleton bones.
fn extend_garment_bone_names(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], names: &mut HashMap<u32, String>) {
    use rayon::prelude::*;
    let sample: Vec<&crate::scan::Entry> = all
        .iter()
        .filter(|e| {
            e.rtype.as_deref() == Some("dr")
                && e.name
                    .as_deref()
                    .is_some_and(|n| (n.contains("_fr1_") || n.contains("_mr1_")) && n.contains("_ws00_") && !n.starts_with("head_"))
        })
        .take(24)
        .collect();
    let extra: Vec<Vec<String>> = sample
        .par_iter()
        .filter_map(|e| Resource::load_sys(&a.path, e).ok())
        .map(|r| crate::drawable::find_skeleton(&r).into_iter().map(|b| b.name).collect())
        .collect();
    for n in extra.into_iter().flatten() {
        names.entry(crate::meta7a::joaat(&n)).or_insert(n);
    }
}

/// Export every cloth / character soft body to `<out>/cloth/<archive>/<offset>.glb`
/// (triangulated quad surface mesh + non-padding constraint edges) plus `index.jsonl`
/// (and `biped_bounds.json` when the archive holds `char_bipedbounds_*` garment
/// collision fragments). Returns `(exported, errors)`.
pub fn export_cloth(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], only: &[u64], out: &std::path::Path, progress: crate::export::Progress) -> Result<(usize, usize)> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let mut names = crate::groom::bone_names(a, all);
    extend_garment_bone_names(a, all, &mut names);
    let cands: Vec<&crate::scan::Entry> = all.iter().filter(|e| e.name.is_none() && e.kind == crate::classify::Kind::RageObj && (only.is_empty() || only.contains(&e.off))).collect();
    let dir = out.join("cloth").join(a.id.trim_end_matches(".rpf"));
    std::fs::create_dir_all(&dir)?;
    let total = cands.len() as u64;
    let done = AtomicU64::new(0);
    let errors = AtomicUsize::new(0);
    let mut rows: Vec<(u64, String, bool)> = cands
        .par_iter()
        .filter_map(|e| {
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            if d % 256 == 0 || d == total {
                progress(&e.id, d, total);
            }
            let r = Resource::load_sys(&a.path, e).ok()?;
            if is_volumes(&r.sys) {
                let v = match parse_volumes(&r) {
                    Ok(v) => v,
                    Err(x) => {
                        errors.fetch_add(1, Ordering::Relaxed);
                        return Some((e.off, serde_json::json!({"id": e.id, "error": x.to_string()}).to_string(), false));
                    }
                };
                let info = serde_json::json!({"id": e.id, "file": format!("{:x}.glb", e.off), "kind": "box volumes", "boxes": v.boxes, "groups": v.groups});
                let extras = serde_json::json!({"source": e.id, "kind": "box volumes", "groups": v.groups,
                    "coordinate_system": "model space (Z-up metres) converted to glTF Y-up (x, z, -y)", "note": "oriented boxes drawn as their 12 edges"});
                let p = dir.join(format!("{:x}.glb", e.off));
                crate::atomic::write(&p, v.glb(&format!("volumes_{:x}", e.off), extras)).ok()?;
                return Some((e.off, info.to_string(), true));
            }
            if !is_cloth(&r.sys) {
                return None;
            }
            let c = match parse(&r, &names) {
                Ok(c) => c,
                Err(x) => {
                    errors.fetch_add(1, Ordering::Relaxed);
                    return Some((e.off, serde_json::json!({"id": e.id, "error": x.to_string()}).to_string(), false));
                }
            };
            let sets: Vec<serde_json::Value> = c
                .sets
                .iter()
                .map(|s| {
                    let (wmin, wmax) = s.particles.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[3]), b.max(p[3])));
                    let gm_bones = resolve_bone_list(&Set::unique_bones(&s.garment_bindings), &names);
                    let bm_bones = resolve_bone_list(&Set::unique_bones(&s.body_bindings), &names);
                    let ch_meta: Vec<serde_json::Value> = s
                        .channels
                        .iter()
                        .map(|ch| {
                            let (cmin, cmax) = ch.values.iter().fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
                            serde_json::json!({"hash": format!("{:08x}", ch.hash), "name": ch.name, "range": [cmin, cmax]})
                        })
                        .collect();
                    let sel_meta: BTreeMap<&str, usize> = s.selections.iter().map(|sel| (sel.hash.as_str(), sel.indices.len())).collect();
                    serde_json::json!({
                        "guid": (s.guid != 0).then(|| format!("{:016x}", s.guid)),
                        "particles": s.particles.len(),
                        "edges": s.real_edge_count(),
                        "edges_raw": s.edges.len(),
                        "padding_edges": s.padding_edge_count(),
                        "edge_counts": {"stretch": s.n_stretch, "shear": s.n_shear, "bend": s.n_bend},
                        "rest_length_matches": s.rest_matches(),
                        "quads": s.quads.len(),
                        "surface_area_m2": s.surface_area_m2(),
                        "total_mass_kg": s.total_mass_kg,
                        "areal_density_gsm": s.areal_density_gsm(),
                        "inv_mass_range": [wmin, wmax],
                        "w_range": [wmin, wmax],
                        "has_frame_quats": !s.frame_quats.is_empty(),
                        "garment_bones": gm_bones,
                        "body_bones": bm_bones,
                        "weight_channels": ch_meta,
                        "selection_sets": sel_meta,
                    })
                })
                .collect();
            let mut nm: Vec<&str> = c.names.iter().map(|(_, n)| n.as_str()).collect();
            nm.sort();
            nm.dedup();
            let info = serde_json::json!({
                "id": e.id,
                "file": format!("{:x}.glb", e.off),
                "kind": if c.soft { "character cloth" } else { "cloth" },
                "soft_body": c.soft,
                "sets": sets,
                "lod_transfer_counts": c.lod_transfer_counts,
                "bbox": c.bbox(),
                "names": nm,
            });
            let extras = serde_json::json!({
                "source": e.id,
                "kind": info["kind"],
                "sets": info["sets"],
                "lod_transfer_counts": c.lod_transfer_counts,
                "names": nm,
                "coordinate_system": "model space (Z-up metres) converted to glTF Y-up (x, z, -y)",
                "note": "LOD 0 triangulated quad surface mesh + non-padding Verlet constraint edges; _WIDTH carries the normalized default (e4df46d5) pin/weight channel when present"
            });
            let p = dir.join(format!("{:x}.glb", e.off));
            if let Err(x) = crate::atomic::write(&p, c.glb(&format!("cloth_{:x}", e.off), extras)) {
                errors.fetch_add(1, Ordering::Relaxed);
                return Some((e.off, serde_json::json!({"id": e.id, "error": x.to_string()}).to_string(), false));
            }
            Some((e.off, info.to_string(), true))
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    let ok = rows.iter().filter(|r| r.2).count();
    let mut s = String::new();
    for (_, line, _) in &rows {
        s.push_str(line);
        s.push('\n');
    }
    crate::atomic::write(dir.join("index.jsonl"), s)?;
    if only.is_empty() {
        let links = garment_biped_bounds(all);
        if !links.is_empty() {
            let exact = links.iter().filter(|l| l.garment_id.is_some()).count();
            let payload = serde_json::json!({
                "archive": a.id,
                "total": links.len(),
                "exact_garment_matches": exact,
                "links": links,
            });
            let _ = crate::atomic::write(dir.join("biped_bounds.json"), serde_json::to_vec_pretty(&payload)?);
        }
    }
    Ok((ok, errors.load(Ordering::Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(buf: &mut [u8], o: usize, v: u16) {
        buf[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u32(buf: &mut [u8], o: usize, v: u32) {
        buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], o: usize, v: u64) {
        buf[o..o + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f32(buf: &mut [u8], o: usize, v: f32) {
        buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn ptr(off: usize) -> u64 {
        0x5000_0000u64 | (off as u64)
    }

    /// Build a synthetic 2x2 quad (4-particle, 0.1m x 0.1m, 250 GSM) character cloth resource.
    fn synthetic_cloth_resource() -> Resource {
        let mut sys = vec![0u8; 0x1800];
        sys[0x1A] = TYPE_CLOTH;
        put_u32(&mut sys, 0x1C, SOFT_TAG);

        let base = LOD0_BASE;
        // 4 particles forming a 0.1 m x 0.1 m square -> area = 0.01 m^2, 250 GSM -> mass = 0.0025 kg, per-vert mass = 0.000625 kg -> inv_mass = 1600.0
        let pts_off = 0x600;
        let pts: [[f32; 4]; 4] = [
            [0.0, 0.0, 0.0, 1600.0],
            [0.1, 0.0, 0.0, 1600.0],
            [0.1, 0.1, 0.0, 1600.0],
            [0.0, 0.1, 0.0, 1600.0],
        ];
        for (i, p) in pts.iter().enumerate() {
            for (k, &v) in p.iter().enumerate() {
                put_f32(&mut sys, pts_off + i * 16 + k * 4, v);
            }
        }
        put_u64(&mut sys, base + 0x008, ptr(pts_off));
        put_u16(&mut sys, base + 0x010, 4);
        put_u16(&mut sys, base + 0x012, 4);

        // 8 edges: 4 stretch + 2 shear diagonals + 2 SIMD-8 dummy padding lanes
        let edges_off = 0x680;
        let d_diag = (0.02f32).sqrt();
        let edges: [(u16, u16, f32, f32, u32); 8] = [
            (0, 1, 0.1, 10.0, 0xfffe_0000),
            (1, 2, 0.1, 10.0, 0xfffe_0000),
            (2, 3, 0.1, 10.0, 0xfffe_0000),
            (3, 0, 0.1, 10.0, 0xfffe_0000),
            (0, 2, d_diag, 5.0, 0),
            (1, 3, d_diag, 5.0, 0),
            (0, 0, 1.0, 0.0, 0), // SIMD padding
            (0, 0, 1.0, 0.0, 0), // SIMD padding
        ];
        for (i, &(a, b, rest, k, fl)) in edges.iter().enumerate() {
            let o = edges_off + i * 16;
            put_u16(&mut sys, o, a);
            put_u16(&mut sys, o + 2, b);
            put_f32(&mut sys, o + 4, rest);
            put_f32(&mut sys, o + 8, k);
            put_u32(&mut sys, o + 12, fl);
        }
        put_u64(&mut sys, base + 0x018, ptr(edges_off));
        put_u16(&mut sys, base + 0x020, 8);
        put_u16(&mut sys, base + 0x022, 8);

        // GUID, total mass (0.0025 kg), edge partition (4 stretch, 2 shear, 0 bend)
        put_u64(&mut sys, base + 0x0F0, 0x1122_3344_5566_7788);
        put_f32(&mut sys, base + 0x120, 0.0025);
        put_u16(&mut sys, base + 0x298, 4);
        put_u16(&mut sys, base + 0x29A, 2);
        put_u32(&mut sys, base + 0x29C, 0);

        // Primary (GM_*) and secondary (BM_*) 8-bone skinning tables (4 x 40 B)
        let gm_off = 0x800;
        let bm_off = 0x900;
        let gm_hash = crate::meta7a::joaat("GM_Test_Pelvis");
        let bm_hash = crate::meta7a::joaat("BM_Pelvis");
        for i in 0..4 {
            put_u32(&mut sys, gm_off + i * 40, gm_hash);
            sys[gm_off + i * 40 + 32] = 255;
            put_u32(&mut sys, bm_off + i * 40, bm_hash);
            sys[bm_off + i * 40 + 32] = 255;
        }
        put_u64(&mut sys, base + 0x190, ptr(gm_off));
        put_u64(&mut sys, base + 0x200, ptr(bm_off));

        // Named per-vertex weight channel ("default")
        let ch_hdr = 0xA00;
        let ch_data = 0xA40;
        sys[ch_data..ch_data + 4].copy_from_slice(&[0, 64, 192, 255]);
        put_u32(&mut sys, ch_hdr, CHANNEL_DEFAULT);
        put_u32(&mut sys, ch_hdr + 8, 4);
        put_u32(&mut sys, ch_hdr + 12, 4);
        put_u64(&mut sys, ch_hdr + 16, ptr(ch_data));
        put_u32(&mut sys, base + 0x230, 1);
        put_u64(&mut sys, base + 0x238, ptr(ch_hdr));

        // Quad surface topology: 1 quad [0, 1, 2, 3]
        let quad_off = 0xA60;
        for (i, &v) in [0u16, 1, 2, 3].iter().enumerate() {
            put_u16(&mut sys, quad_off + 2 * i, v);
        }
        put_u32(&mut sys, base + 0x240, 4);
        put_u64(&mut sys, base + 0x248, ptr(quad_off));

        // SoA SIMD-8 rest state (9 x align8(4)=8 f32 arrays = 288 B)
        let soa_off = 0xB00;
        for i in 0..4 {
            put_f32(&mut sys, soa_off + (0 * 8 + i) * 4, pts[i][0]);
            put_f32(&mut sys, soa_off + (1 * 8 + i) * 4, pts[i][1]);
            put_f32(&mut sys, soa_off + (2 * 8 + i) * 4, pts[i][2]);
            put_f32(&mut sys, soa_off + (6 * 8 + i) * 4, 1.0); // identity quat w = 1
            put_f32(&mut sys, soa_off + (7 * 8 + i) * 4, 1600.0);
            put_f32(&mut sys, soa_off + (8 * 8 + i) * 4, 0.0025);
        }
        put_u64(&mut sys, base + 0x268, ptr(soa_off));

        // SwissTable vertex selection set (corners 0 and 3)
        let sel_off = 0xD00;
        let sel_idx = 0xD40;
        put_u16(&mut sys, sel_idx, 0);
        put_u16(&mut sys, sel_idx + 2, 3);
        sys[sel_off] = 0x75;
        sys[sel_off + 1..sel_off + 16].fill(0x80);
        put_u32(&mut sys, sel_off + 16, 0x89dd_c1f5);
        put_u32(&mut sys, sel_off + 24, 2);
        put_u32(&mut sys, sel_off + 28, 2);
        put_u64(&mut sys, sel_off + 32, ptr(sel_idx));
        put_u32(&mut sys, base + 0x270, 1);
        put_u64(&mut sys, base + 0x278, ptr(sel_off));

        Resource { sys, gfx: Vec::new(), gfx_base: 0 }
    }

    #[test]
    fn decodes_full_verlet_cloth_layout_and_exports_surface_glb() {
        let r = synthetic_cloth_resource();
        assert!(is_cloth(&r.sys));
        let names = HashMap::from([
            (crate::meta7a::joaat("GM_Test_Pelvis"), "GM_Test_Pelvis".into()),
            (crate::meta7a::joaat("BM_Pelvis"), "BM_Pelvis".into()),
        ]);
        let c = parse(&r, &names).unwrap();
        assert!(c.soft);
        assert_eq!(c.sets.len(), 1);
        let s = &c.sets[0];
        assert_eq!(s.guid, 0x1122_3344_5566_7788);
        assert_eq!(s.particles.len(), 4);
        assert_eq!(s.edges.len(), 8);
        assert_eq!(s.real_edge_count(), 6);
        assert_eq!(s.padding_edge_count(), 2);
        assert_eq!(s.rest_matches(), 6);
        assert_eq!((s.n_stretch, s.n_shear, s.n_bend), (4, 2, 0));
        assert_eq!(s.quads, vec![[0, 1, 2, 3]]);
        assert!((s.surface_area_m2() - 0.01).abs() < 1e-6);
        assert!((s.areal_density_gsm().unwrap() - 250.0).abs() < 1e-3);
        assert_eq!(s.frame_quats.len(), 4);
        assert_eq!(s.voronoi_areas, vec![0.0025; 4]);
        assert_eq!(resolve_bone_list(&Set::unique_bones(&s.garment_bindings), &names), vec!["GM_Test_Pelvis"]);
        assert_eq!(resolve_bone_list(&Set::unique_bones(&s.body_bindings), &names), vec!["BM_Pelvis"]);
        assert_eq!(s.channels.len(), 1);
        assert_eq!(s.channels[0].name.as_deref(), Some("default"));
        assert_eq!(s.channels[0].values, vec![0, 64, 192, 255]);
        assert_eq!(s.selections.len(), 1);
        assert_eq!(s.selections[0].hash, "89ddc1f5");
        assert_eq!(s.selections[0].indices, vec![0, 3]);

        // Exported GLB contains both lines (mode 1) and triangulated surface (mode 4)
        let glb = c.glb("cloth_test", serde_json::json!({}));
        assert_eq!(&glb[0..4], b"glTF");
        let jl = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + jl]).unwrap();
        let meshes = doc["meshes"].as_array().unwrap();
        assert_eq!(meshes.len(), 2);
        assert_eq!(meshes[0]["primitives"][0]["mode"], 1);
        assert!(meshes[0]["primitives"][0]["attributes"]["_WIDTH"].is_u64());
        assert_eq!(meshes[1]["primitives"][0]["mode"], 4);
    }

    #[test]
    fn channel_hashes_match_joaat() {
        assert_eq!(crate::meta7a::joaat("default"), CHANNEL_DEFAULT);
        assert_eq!(crate::meta7a::joaat("legacy"), CHANNEL_LEGACY);
    }

    #[test]
    fn parses_and_links_char_biped_bounds() {
        assert_eq!(parse_biped_bounds_name("char_bipedbounds_female_apron_000"), Some(("female", "apron_000")));
        assert_eq!(parse_biped_bounds_name("char_bipedbounds_male_coat_001"), Some(("male", "coat_001")));
        assert_eq!(parse_biped_bounds_name("apron_000"), None);
    }
}
