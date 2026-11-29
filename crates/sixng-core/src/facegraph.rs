//! Face compute graphs: the expression shape keys of ped heads and the
//! expression formula solvers that drive them from facial clip controls.
//!
//! Heads store no morph targets. The game deforms a face in two GPU stages run
//! by the `compute_graph_ops` shaders:
//!
//! 1. **Expression formula solver** (`ComputeScheme` TOC type 99 + `Formula`
//!    `ComputeGraph` TOC type 95 / `ComputeGraphConstants` type 114, paired by
//!    identical 64-bit TOC file id): a head's pipeline PSO (struct `051c6b17`,
//!    matched by `a280e9bd == joaat(<head>)` or `<head>_lod1`) names its
//!    primary solver scheme in field `5d3ccc68`. The `ComputeScheme` packs the
//!    clip's `facialtranslation` (1-D float and 2-D `Vector2`) controls into a
//!    flat input buffer, and the `Formula` graph (`op 0x4e`, optionally
//!    followed by `op 0x0c` Clamp `[0, 1]`) runs a Wave32 expression bytecode
//!    VM (`CS_FormulaOperation`) to compute one corrective weight per linear
//!    network input.
//! 2. **Linear blendshape network** (TOC types 95 and 114, paired by the
//!    64-bit id at graph sys+0x48 / constants sys+0x20): expression weights in,
//!    one xyz translation per driven face vertex out.
//!    `ped_standard_head_cs:CS_BlendshapeTranslationsHSSGraphOutputExtract`
//!    adds the output to the vertex (`pos = base + out[3 * gv ..]`, after the
//!    identity delta) and `CS_ReconstructBlendshapeNormals` rebuilds normals.
//!
//! Graph system page: u32 0x10 = byte length of the op records, ptr 0x18 =
//! first record (0x60). A record is u32 `stage << 8 | op` and a fixed number
//! of u32 fields per op; a header whose op byte is 0 (`0xff00`) ends the
//! list. Buffer handles end in 0x03 / 0x83; handle 3 is the output scratch
//! buffer. A constant field holds `(offset / 16) << 7 | 2` into the
//! constants' graphics page. Op ids are the exe's op enum (names by joaat):
//!
//! | op   | name             | fields used                                   |
//! |------|------------------|-----------------------------------------------|
//! | 0x0b | (input upload)   | out                                           |
//! | 0x2e | MatMul           | out, in, const, 1, K, N (fp16 K x N, no bias) |
//! | 0x2f | Transpose_MatMul | out, in, const, 1, K, N (fp16 N x K)          |
//! | 0x35 | Concat           | out, 2, 18, 1, 1, a, b                        |
//! | 0x36 | Slice_Copy       | out, in, 2, width .. offset at 14, len at 19  |
//! | 0x3c | Gather           | out, in, const (u32 indices), 2, 1, count     |
//! | 0x43 | Place            | dst, src, dst offset, src offset, len         |
//! | 0x44 | Place_Add        | the same, added                               |
//!
//! There are no activation ops and no biases, so a face network is linear in
//! its controls: control `i` at weight `w` moves the face by `w * basis[i]`,
//! which is exactly a shape key.
//!
//! The head's LOD0 mesh stream 8 (format 0x8c, 16 bytes) is not skinning on
//! heads: the high u16 of its first word is the graph vertex + 1 (0xffff =
//! not driven), the second the position id + 1 (welded across UV seams), the
//! third another vertex number + 1 (1..vertex count, not the stored order),
//! the fourth the tag 0xb600.
use anyhow::{bail, ensure, Result};
use std::collections::HashMap;

/// u32 count of each op's record, header included.
fn record_len(op: u8) -> Option<usize> {
    Some(match op {
        0x0b => 10,
        0x2e => 24,
        0x2f => 39,
        0x35 => 12,
        0x36 => 40,
        0x3c => 25,
        0x43 | 0x44 => 6,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Op {
    pub stage: u32,
    pub op: u8,
    pub f: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Graph {
    /// Pairs the graph with its constants.
    pub id: u64,
    pub inputs: usize,
    pub outputs: usize,
    pub ops: Vec<Op>,
}

impl Graph {
    /// Driven vertices (3 outputs each).
    pub fn vertices(&self) -> usize {
        self.outputs / 3
    }
}

fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn u64le(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// Parse a face graph's system page. `None` for anything else (other
/// compute graphs use ops this reader does not run).
pub fn parse(sys: &[u8]) -> Option<Graph> {
    if sys.len() < 0x60 || u64le(sys, 0x18)? != 0x5000_0060 {
        return None;
    }
    let n = u32le(sys, 0x10)? as usize;
    let end = (0x60 + n).min(sys.len());
    let mut o = 0x60;
    let mut ops = Vec::new();
    while o + 4 <= end {
        let h = u32le(sys, o)?;
        let op = (h & 0xff) as u8;
        if op == 0 {
            break;
        }
        let len = record_len(op)?;
        let f: Vec<u32> = (1..len).map(|k| u32le(sys, o + 4 * k)).collect::<Option<_>>()?;
        ops.push(Op { stage: h >> 8, op, f });
        o += 4 * len;
    }
    let gathers: Vec<&Op> = ops.iter().filter(|x| x.op == 0x3c).collect();
    if gathers.len() != 2 || !ops.iter().any(|x| matches!(x.op, 0x2e | 0x2f)) {
        return None;
    }
    let (inputs, outputs) = (gathers[0].f[5] as usize, gathers[1].f[5] as usize);
    if inputs == 0 || outputs == 0 || outputs % 3 != 0 {
        return None;
    }
    Some(Graph { id: u64le(sys, 0x48)?, inputs, outputs, ops })
}

/// The id of a constants resource (system page of 176 bytes).
pub fn constants_id(sys: &[u8]) -> Option<u64> {
    (sys.len() == 176 && u64le(sys, 0x10)? == 0x5000_0030).then(|| u64le(sys, 0x20)).flatten()
}

/// Batched row-major buffer: `rows` x `w`.
struct Buf {
    w: usize,
    d: Vec<f32>,
}

fn const_off(v: u32) -> usize {
    (v >> 7) as usize * 16
}

/// The linear map of a graph: `basis[i * outputs + k]` = output `k` for
/// control `i` at 1 and every other control at 0. `constants` is the
/// constants resource's graphics page.
pub fn basis(g: &Graph, constants: &[u8]) -> Result<Vec<f32>> {
    use rayon::prelude::*;
    let rows = g.inputs;
    let mut bufs: HashMap<u32, Buf> = HashMap::new();
    let zero = |w: usize| Buf { w, d: vec![0.0; rows * w] };
    let indices = |off: usize, n: usize| -> Result<Vec<usize>> {
        let b = constants.get(off..off + 4 * n).ok_or_else(|| anyhow::anyhow!("gather indices out of range"))?;
        Ok(b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()) as usize).collect())
    };
    let mut first_gather = true;
    let mut out_handle = None;
    for op in &g.ops {
        let f = &op.f;
        match op.op {
            0x0b => {}
            0x3c => {
                let n = f[5] as usize;
                let p = indices(const_off(f[2]), n)?;
                let src = if first_gather {
                    // the controls: identity rows
                    let mut b = zero(g.inputs);
                    for i in 0..rows {
                        b.d[i * g.inputs + i] = 1.0;
                    }
                    b
                } else {
                    bufs.remove(&f[1]).unwrap_or_else(|| zero(n))
                };
                ensure!(p.iter().all(|&i| i < src.w), "gather index past the source");
                let mut o = zero(n);
                for r in 0..rows {
                    for (k, &i) in p.iter().enumerate() {
                        o.d[r * n + k] = src.d[r * src.w + i];
                    }
                }
                if !first_gather {
                    out_handle = Some(f[0]);
                }
                first_gather = false;
                bufs.insert(f[0], o);
            }
            0x36 => {
                let (w, a, n) = (f[3] as usize, f[14] as usize, f[19] as usize);
                let src = bufs.entry(f[1]).or_insert_with(|| zero(w));
                ensure!(a + n <= src.w, "slice past the buffer");
                let mut o = zero(n);
                for r in 0..rows {
                    o.d[r * n..(r + 1) * n].copy_from_slice(&src.d[r * src.w + a..r * src.w + a + n]);
                }
                bufs.insert(f[0], o);
            }
            0x2e | 0x2f => {
                let (k, n) = (f[4] as usize, f[5] as usize);
                let off = const_off(f[2]);
                let wb = constants.get(off..off + 2 * k * n).ok_or_else(|| anyhow::anyhow!("weights out of range"))?;
                let wt: Vec<f32> = wb.chunks_exact(2).map(|c| crate::groom::f16(u16::from_le_bytes([c[0], c[1]]))).collect();
                // as K x N, row-major
                let w: Vec<f32> = if op.op == 0x2f { (0..k * n).map(|x| wt[(x % n) * k + x / n]).collect() } else { wt };
                let src = bufs.get(&f[1]).ok_or_else(|| anyhow::anyhow!("matmul input {:x} not set", f[1]))?;
                ensure!(src.w == k, "matmul width {} != {k}", src.w);
                let mut o = zero(n);
                o.d.par_chunks_mut(n).enumerate().for_each(|(r, out)| {
                    let x = &src.d[r * k..(r + 1) * k];
                    for (j, &xv) in x.iter().enumerate() {
                        if xv != 0.0 {
                            let row = &w[j * n..(j + 1) * n];
                            for (y, &wv) in out.iter_mut().zip(row) {
                                *y += xv * wv;
                            }
                        }
                    }
                });
                bufs.insert(f[0], o);
            }
            0x35 => {
                let (a, b) = (bufs.get(&f[5]).ok_or_else(|| anyhow::anyhow!("concat input"))?, bufs.get(&f[6]).ok_or_else(|| anyhow::anyhow!("concat input"))?);
                let w = a.w + b.w;
                let mut o = zero(w);
                for r in 0..rows {
                    o.d[r * w..r * w + a.w].copy_from_slice(&a.d[r * a.w..(r + 1) * a.w]);
                    o.d[r * w + a.w..(r + 1) * w].copy_from_slice(&b.d[r * b.w..(r + 1) * b.w]);
                }
                bufs.insert(f[0], o);
            }
            0x43 | 0x44 => {
                let (dsto, srco, n) = (f[2] as usize, f[3] as usize, f[4] as usize);
                let src = bufs.remove(&f[1]).ok_or_else(|| anyhow::anyhow!("place source {:x} not set", f[1]))?;
                ensure!(srco + n <= src.w, "place past the source");
                let min_w = if f[0] == 3 { g.outputs } else { dsto + n };
                let mut dst = bufs.remove(&f[0]).unwrap_or_else(|| zero(min_w));
                if dst.w < dsto + n {
                    let mut d2 = zero(dsto + n);
                    for r in 0..rows {
                        d2.d[r * d2.w..r * d2.w + dst.w].copy_from_slice(&dst.d[r * dst.w..(r + 1) * dst.w]);
                    }
                    dst = d2;
                }
                for r in 0..rows {
                    let s = &src.d[r * src.w + srco..r * src.w + srco + n];
                    let d = &mut dst.d[r * dst.w + dsto..r * dst.w + dsto + n];
                    if op.op == 0x43 {
                        d.copy_from_slice(s);
                    } else {
                        for (a, b) in d.iter_mut().zip(s) {
                            *a += b;
                        }
                    }
                }
                if f[1] != f[0] {
                    bufs.insert(f[1], src);
                }
                bufs.insert(f[0], dst);
            }
            x => bail!("op {x:#x} not supported"),
        }
    }
    let h = out_handle.ok_or_else(|| anyhow::anyhow!("no output gather"))?;
    let o = bufs.remove(&h).unwrap();
    ensure!(o.w == g.outputs, "output width {} != {}", o.w, g.outputs);
    Ok(o.d)
}

/// Graph vertex of each mesh vertex, from a head mesh's stream 8 (16 bytes
/// per vertex): `None` where the vertex is not driven.
pub fn vertex_map(stream8: &[u8], vertices: usize) -> Option<Vec<Option<u32>>> {
    let b = stream8.get(..16 * vertices)?;
    let map: Vec<Option<u32>> = b
        .chunks_exact(16)
        .map(|c| {
            let hi = u16::from_le_bytes([c[2], c[3]]);
            (hi != 0 && hi != 0xffff).then(|| hi as u32 - 1)
        })
        .collect();
    // the fourth word's high half is the tag 0xb600 on every vertex: a check
    // that this is a mapping stream and not blend indices
    let ok = b.chunks_exact(16).all(|c| u16::from_le_bytes([c[14], c[15]]) == 0xb600);
    ok.then_some(map)
}

/// A face network ready to use: its linear map and size.
pub struct FaceNet {
    /// Archive offset of the graph resource.
    pub graph: u64,
    pub inputs: usize,
    pub outputs: usize,
    /// `inputs` x `outputs`, row-major (see [`basis`]).
    pub basis: Vec<f32>,
}

impl FaceNet {
    pub fn vertices(&self) -> usize {
        self.outputs / 3
    }

    /// Offset of graph vertex `gv` for control `i` at weight 1.
    pub fn delta(&self, i: usize, gv: usize) -> [f32; 3] {
        let o = i * self.outputs + 3 * gv;
        [self.basis[o], self.basis[o + 1], self.basis[o + 2]]
    }
}

/// Name of control `i` in exports (the controls' own names are not known).
pub fn control_name(i: usize) -> String {
    format!("face_{i:03}")
}

type Ids = std::collections::HashMap<u64, Vec<u64>>;
type Small = std::collections::HashMap<u64, crate::scan::Entry>;

/// Per archive: file ids from the table of contents, and the unnamed
/// resources by offset (graphs and constants have no recovered names).
fn archive_tables(a: &crate::game::ArchiveInfo) -> Option<std::sync::Arc<(Ids, Small)>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<(Ids, Small)>>>>> = OnceLock::new();
    let mut c = CACHE.get_or_init(Default::default).lock().ok()?;
    c.entry(a.id.clone())
        .or_insert_with(|| {
            let game = crate::export::game_root(a);
            let mut cipher = crate::gamecipher::open(&game).ok()?;
            let mut f = std::fs::File::open(&a.path).ok()?;
            let ids = crate::rpf9toc::file_ids(cipher.as_mut(), &mut f).ok()?;
            let ws = crate::export::Workspace::new(game, crate::names::work_dir()?);
            let ix = ws.load_index(a).ok()?;
            let small: Small = ix.entries.into_iter().filter(|e| e.name.is_none() && e.kind == crate::classify::Kind::RageObj).map(|e| (e.off, e)).collect();
            Some(Arc::new((ids, small)))
        })
        .clone()
}

/// The face networks stored under one file name (a head drawable's own
/// name: `<head>` for LOD0, `<head>_lod1` for LOD1), with their constants.
fn nets_named(a: &crate::game::ArchiveInfo, name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static NETS: OnceLock<Mutex<HashMap<u64, Option<Arc<FaceNet>>>>> = OnceLock::new();
    let Some(t) = archive_tables(a) else { return Vec::new() };
    let (ids, small) = (&t.0, &t.1);
    let offs = ids.get(&crate::meta7a::asset_id(&name.to_ascii_lowercase())).cloned().unwrap_or_default();
    let mut graphs = Vec::new();
    let mut consts: HashMap<u64, u64> = HashMap::new();
    for o in &offs {
        let Some(e) = small.get(o) else { continue };
        let Ok(r) = crate::resource::Resource::load_sys(&a.path, e) else { continue };
        if let Some(g) = parse(&r.sys) {
            graphs.push((*o, g));
        } else if let Some(id) = constants_id(&r.sys) {
            consts.insert(id, *o);
        }
    }
    let mut out = Vec::new();
    for (go, g) in graphs {
        let mut cache = NETS.get_or_init(Default::default).lock().unwrap();
        let net = cache
            .entry(go)
            .or_insert_with(|| {
                let ce = small.get(consts.get(&g.id)?)?;
                let r = crate::resource::Resource::load(&a.path, ce).ok()?;
                let b = basis(&g, &r.gfx).ok()?;
                Some(Arc::new(FaceNet { graph: go, inputs: g.inputs, outputs: g.outputs, basis: b }))
            })
            .clone();
        out.extend(net);
    }
    out
}

/// The face networks of a head drawable (LOD0 and LOD1 graphs), smallest
/// first. Empty when the head has none (or the table of contents cannot be
/// read on this platform).
pub fn nets_for_head(a: &crate::game::ArchiveInfo, head_name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    let mut v = nets_named(a, head_name);
    v.extend(nets_named(a, &format!("{head_name}_lod1")));
    v.sort_by_key(|n| n.outputs);
    v.dedup_by_key(|n| n.graph);
    v
}

/// Morph targets for one head geometry: one per control that moves it,
/// named by [`control_name`], offsets per mesh vertex in model space.
/// `map` is [`vertex_map`] of the geometry; the network used is the
/// smallest one that covers every graph vertex the mesh names.
pub fn morph_targets(nets: &[std::sync::Arc<FaceNet>], map: &[Option<u32>]) -> Vec<(String, Vec<[f32; 3]>)> {
    let Some(top) = map.iter().flatten().max().copied() else { return Vec::new() };
    let Some(net) = nets.iter().find(|n| n.vertices() > top as usize) else { return Vec::new() };
    (0..net.inputs)
        .filter_map(|i| {
            let d: Vec<[f32; 3]> = map
                .iter()
                .map(|g| match g {
                    // below 0.01 mm: zero (keeps the sparse targets small)
                    Some(g) => net.delta(i, *g as usize).map(|x| if x.abs() < 1e-5 { 0.0 } else { x }),
                    None => [0.0; 3],
                })
                .collect();
            d.iter().any(|x| x.iter().any(|&c| c != 0.0)).then(|| (control_name(i), d))
        })
        .collect()
}

/// Pose correctives: besides its face networks, a character has one network
/// stored under its ped model's name (`player_story000_00`: 294 inputs in 8
/// groups of 36 x 7 + 42, 4,675 points). It is a body surface that bends
/// with the pose, and garments sample it: a garment mesh's stream 8 (format
/// 0x8c, 16 bytes) holds three surface points + 1 in the high halves of its
/// first three words and the tag 0xb210 or 0xb220 in the fourth (all zero
/// where the vertex does not follow the surface). A vertex moves by the mean
/// of its three points (the equal-weight mean fits the garments' own
/// neighbours best: the low halves do not work as weights). What feeds the
/// inputs (body pose rigs reading the skeleton's rotations) is not decoded,
/// so the inputs are exported as plain shape keys.
pub fn surface_map(stream8: &[u8], vertices: usize) -> Option<Vec<Option<[u32; 3]>>> {
    let b = stream8.get(..16 * vertices)?;
    let mut tagged = false;
    let mut map = Vec::with_capacity(vertices);
    for c in b.chunks_exact(16) {
        let w = |k: usize| u32::from_le_bytes(c[4 * k..4 * k + 4].try_into().unwrap());
        let hi = |k: usize| w(k) >> 16;
        match hi(3) {
            0xb210 | 0xb220 if (0..3).all(|k| hi(k) != 0) => {
                tagged = true;
                map.push(Some([hi(0) - 1, hi(1) - 1, hi(2) - 1]));
            }
            0 if (0..3).all(|k| hi(k) == 0) => map.push(None),
            _ => return None,
        }
    }
    tagged.then_some(map)
}

/// The pose network of a ped part (`<ped model>_<part>`): the networks
/// stored under the longest leading `_`-joined piece of its name that has
/// any, largest first.
pub fn nets_for_part(a: &crate::game::ArchiveInfo, part_name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    let words: Vec<&str> = part_name.split('_').collect();
    for n in (1..words.len()).rev() {
        let mut v = nets_named(a, &words[..n].join("_"));
        if !v.is_empty() {
            v.sort_by_key(|n| std::cmp::Reverse(n.outputs));
            return v;
        }
    }
    Vec::new()
}

/// Name of pose input `i` in exports.
pub fn pose_name(i: usize) -> String {
    format!("pose_{i:03}")
}

/// Shape keys of one garment geometry from its character's pose network:
/// one per input that moves it, named by [`pose_name`]. `map` is
/// [`surface_map`] of the geometry; the network used is the first that
/// covers every point the mesh names.
pub fn pose_targets(nets: &[std::sync::Arc<FaceNet>], map: &[Option<[u32; 3]>]) -> Vec<(String, Vec<[f32; 3]>)> {
    let Some(top) = map.iter().flatten().flatten().max().copied() else { return Vec::new() };
    let Some(net) = nets.iter().find(|n| n.vertices() > top as usize) else { return Vec::new() };
    (0..net.inputs)
        .filter_map(|i| {
            let d: Vec<[f32; 3]> = map
                .iter()
                .map(|p| match p {
                    Some(p) => {
                        let mut s = [0.0f32; 3];
                        for &g in p {
                            let x = net.delta(i, g as usize);
                            (0..3).for_each(|k| s[k] += x[k] / 3.0);
                        }
                        s.map(|x| if x.abs() < 1e-5 { 0.0 } else { x })
                    }
                    None => [0.0; 3],
                })
                .collect();
            d.iter().any(|x| x.iter().any(|&c| c != 0.0)).then(|| (pose_name(i), d))
        })
        .collect()
}

/// Parse the index from a [`control_name`] morph target (`"face_042"` -> `Some(42)`).
pub fn morph_index(name: &str) -> Option<usize> {
    name.strip_prefix("face_").and_then(|s| s.parse().ok())
}

// ---------------------------------------------------------------------------
// ComputeScheme (TOC resource type 99) + Formula VM (ComputeGraph op 0x4e)
// ---------------------------------------------------------------------------

/// Track hash for facial rotation controls (`joaat("facialrotation")`).
const FACIAL_ROTATION: u32 = 0xac5b_95d8;
/// Head expression pipeline PSO struct hash (`cacb19b1051c6b17`, low 32 bits).
const PSO_HEAD_PIPELINE: u32 = 0x051c_6b17;
/// Head pipeline field: `joaat(<head_name>)` (or `<head_name>_lod1`).
const FIELD_HEAD_NET: u32 = 0xa280_e9bd;
/// Head pipeline field: primary `Formula` `ComputeScheme` id hash (`+0x10`).
const FIELD_PRIMARY_FORMULA: u32 = 0x5d3c_cc68;

fn u16le(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|x| u16::from_le_bytes(x.try_into().unwrap()))
}

fn ptr_off(v: u64) -> Option<usize> {
    ((v >> 28) == 5).then_some((v & 0x0fff_ffff) as usize)
}

/// One facial control entry in a [`ComputeScheme`] input section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemeInput {
    /// Control name joaat hash (matches [`crate::facecontrols`]).
    pub hash: u32,
    /// Track type hash (`FACIAL_TRANSLATION` or `FACIAL_ROTATION`).
    pub track: u32,
    /// Flat input buffer index per component (length 1 for Float, 2 for Vector2).
    pub slots: Vec<u16>,
}

/// Decoded `ComputeScheme` resource (TOC resource type 99).
///
/// Maps named animation tracks (facial controls, bone rotations/translations,
/// and secondary auxiliary channels) onto flat input/output buffer slots of a
/// paired `ComputeGraph` (sharing the same 64-bit TOC file id).
#[derive(Clone, Debug)]
pub struct ComputeScheme {
    /// Scheme identifier hash (stored at `+0x10` and repeated at `+0x14`).
    pub id: u32,
    /// Section 1 (`+0x18`): `facialtranslation` / `facialrotation` inputs.
    pub facial_inputs: Vec<SchemeInput>,
    /// Total number of scalar input floats across all input sections.
    pub total_inputs: usize,
}

/// Parse a `ComputeScheme` resource's system page (TOC type 99).
pub fn parse_scheme(sys: &[u8]) -> Option<ComputeScheme> {
    if sys.len() < 0x1c0 || u64le(sys, 0x00)? != 0 {
        return None;
    }
    let tail = ptr_off(u64le(sys, 0x08)?)?;
    if tail >= sys.len() {
        return None;
    }
    let id = u32le(sys, 0x10)?;
    if id == 0 || u32le(sys, 0x14)? != id {
        return None;
    }
    let n_ctrl = u32le(sys, 0x18)? as usize;
    let cap_ctrl = u32le(sys, 0x1c)? as usize;
    let n_floats = u32le(sys, 0x28)? as usize;
    let n_dims = u32le(sys, 0x38)? as usize;
    if n_ctrl == 0 || n_ctrl != cap_ctrl || n_dims != n_ctrl {
        return None;
    }
    let p_keys = ptr_off(u64le(sys, 0x20)?)?;
    let p_idx = ptr_off(u64le(sys, 0x30)?)?;
    let p_dims = ptr_off(u64le(sys, 0x40)?)?;
    if p_keys + n_ctrl * 8 > sys.len() || p_idx + n_floats * 2 > sys.len() || p_dims + n_ctrl > sys.len() {
        return None;
    }
    let mut facial_inputs = Vec::with_capacity(n_ctrl);
    let mut k = 0usize;
    let mut has_facial_track = false;
    let mut max_slot = 0usize;
    for i in 0..n_ctrl {
        let hash = u32le(sys, p_keys + i * 8)?;
        let track = u32le(sys, p_keys + i * 8 + 4)?;
        if track == crate::facecontrols::FACIAL_TRANSLATION || track == FACIAL_ROTATION {
            has_facial_track = true;
        }
        let dim = sys[p_dims + i] as usize;
        if dim == 0 || k + dim > n_floats {
            return None;
        }
        let mut slots = Vec::with_capacity(dim);
        for c in 0..dim {
            let slot = u16le(sys, p_idx + (k + c) * 2)?;
            max_slot = max_slot.max(slot as usize + 1);
            slots.push(slot);
        }
        k += dim;
        facial_inputs.push(SchemeInput { hash, track, slots });
    }
    if !has_facial_track || k != n_floats {
        return None;
    }
    // Account for additional input sections (+0x68 bone rot, +0xa8 aux, +0xd8).
    let mut total_inputs = max_slot.max(n_floats);
    for off in [0x68usize, 0xa8, 0xd8] {
        let count = u32le(sys, off)? as usize;
        if count > 0 {
            if let Some(p) = ptr_off(u64le(sys, off + 8)?) {
                if p + count * 2 <= sys.len() {
                    for i in 0..count {
                        let slot = u16le(sys, p + i * 2)? as usize;
                        total_inputs = total_inputs.max(slot + 1);
                    }
                }
            }
        }
    }
    Some(ComputeScheme { id, facial_inputs, total_inputs })
}

#[derive(Clone, Copy, Debug)]
enum FormulaOp {
    StoreOut { out: u16, src: u16 },
    Unary { op: u8, dst: u16, a: u16 },
    Binary { op: u8, dst: u16, a: u16, b: u16 },
}

/// Decoded `CS_FormulaOperation` (`ComputeGraph` op `0x4e`) expression VM.
///
/// Runs a multi-pass Wave32 bytecode program over a scratch buffer initialized
/// with `[inputs[0..n_inputs], padding to 4, f16_consts[0..n_f16]]`. All 15
/// opcodes (`0..=14`) match the game's compiled `CS_FormulaOperation` shader:
/// `0/1` NOP, `2` STORE_OUT, `3` ADD, `4` SUB, `5` MUL, `6` DIV, `7` ABS,
/// `8` NEG, `9` MIN, `10` MAX, `11` SIN, `12` COS, `13` TAN, `14` SQRT.
#[derive(Clone, Debug)]
pub struct Formula {
    pub id: u64,
    pub inputs: usize,
    pub outputs: usize,
    f16_base: usize,
    f16_consts: Vec<f32>,
    scratch_len: usize,
    clamp: Option<(f32, f32)>,
    ops: Vec<FormulaOp>,
}

impl Formula {
    /// Evaluate the formula over `inputs` (missing trailing inputs default to
    /// `0.0`), returning one scalar weight per output (clamped when the graph
    /// includes op `0x0c` Clamp).
    pub fn eval(&self, inputs: &[f32]) -> Vec<f32> {
        let mut scratch = vec![0.0f32; self.scratch_len];
        let copy_n = inputs.len().min(self.inputs).min(scratch.len());
        scratch[..copy_n].copy_from_slice(&inputs[..copy_n]);
        for (i, &c) in self.f16_consts.iter().enumerate() {
            if let Some(s) = scratch.get_mut(self.f16_base + i) {
                *s = c;
            }
        }
        let mut out = vec![0.0f32; self.outputs];
        for &op in &self.ops {
            match op {
                FormulaOp::StoreOut { out: o, src } => {
                    if let (Some(dst), Some(&val)) = (out.get_mut(o as usize), scratch.get(src as usize)) {
                        *dst = val;
                    }
                }
                FormulaOp::Unary { op, dst, a } => {
                    let av = scratch.get(a as usize).copied().unwrap_or(0.0);
                    let r = match op {
                        7 => av.abs(),
                        8 => -av,
                        11 => av.sin(),
                        12 => av.cos(),
                        13 => av.tan(),
                        14 => av.max(0.0).sqrt(),
                        _ => 0.0,
                    };
                    let d = dst as usize;
                    for s in scratch.get_mut(d..d + 4).into_iter().flatten() {
                        *s = r;
                    }
                }
                FormulaOp::Binary { op, dst, a, b } => {
                    let av = scratch.get(a as usize).copied().unwrap_or(0.0);
                    let bv = scratch.get(b as usize).copied().unwrap_or(0.0);
                    let r = match op {
                        3 => av + bv,
                        4 => av - bv,
                        5 => av * bv,
                        6 => if bv != 0.0 { av / bv } else { 0.0 },
                        9 => av.min(bv),
                        10 => av.max(bv),
                        _ => 0.0,
                    };
                    let d = dst as usize;
                    for s in scratch.get_mut(d..d + 4).into_iter().flatten() {
                        *s = r;
                    }
                }
            }
        }
        if let Some((lo, hi)) = self.clamp {
            for v in &mut out {
                *v = if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
            }
        } else {
            for v in &mut out {
                if !v.is_finite() {
                    *v = 0.0;
                }
            }
        }
        out
    }

    /// Which input buffer indices each output depends on (in ascending order).
    pub fn output_input_deps(&self) -> Vec<Vec<usize>> {
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); self.scratch_len];
        for (i, d) in deps.iter_mut().enumerate().take(self.inputs) {
            d.push(i);
        }
        let mut out_deps = vec![Vec::new(); self.outputs];
        for &op in &self.ops {
            match op {
                FormulaOp::StoreOut { out, src } => {
                    if let (Some(dst), Some(s)) = (out_deps.get_mut(out as usize), deps.get(src as usize)) {
                        *dst = s.clone();
                    }
                }
                FormulaOp::Unary { dst, a, .. } => {
                    let s = deps.get(a as usize).cloned().unwrap_or_default();
                    let d = dst as usize;
                    for slot in deps.get_mut(d..d + 4).into_iter().flatten() {
                        *slot = s.clone();
                    }
                }
                FormulaOp::Binary { dst, a, b, .. } => {
                    let mut merged = deps.get(a as usize).cloned().unwrap_or_default();
                    if let Some(sb) = deps.get(b as usize) {
                        merged.extend_from_slice(sb);
                        merged.sort_unstable();
                        merged.dedup();
                    }
                    let d = dst as usize;
                    for slot in deps.get_mut(d..d + 4).into_iter().flatten() {
                        *slot = merged.clone();
                    }
                }
            }
        }
        out_deps
    }
}

fn formula_arity(op: u8) -> Option<usize> {
    Some(match op {
        0 | 1 => 0,
        2 | 3 | 4 | 5 | 6 | 9 | 10 => 2,
        7 | 8 | 11 | 12 | 13 | 14 => 1,
        _ => return None,
    })
}

/// Parse a `Formula` `ComputeGraph` (`op 0x4e` + optional `op 0x0c` Clamp)
/// together with its `ComputeGraphConstants` graphics page.
pub fn parse_formula(sys: &[u8], constants: &[u8]) -> Option<Formula> {
    if sys.len() < 0x78 || u64le(sys, 0x18)? != 0x5000_0060 {
        return None;
    }
    let n = u32le(sys, 0x10)? as usize;
    let end = (0x60 + n).min(sys.len());
    if end < 0x78 || (u32le(sys, 0x60)? & 0xff) != 0x4e {
        return None;
    }
    let id = u64le(sys, 0x48)?;
    let f16_off = const_off(u32le(sys, 0x6c)?);
    let prog_off = const_off(u32le(sys, 0x70)?);

    // Optional stage-1 Clamp op (0x0c, 6 u32s: hdr, dst, src, count, min_f32, max_f32).
    let clamp = if end >= 0x90 && (u32le(sys, 0x78)? & 0xff) == 0x0c {
        let lo = f32::from_bits(u32le(sys, 0x88)?);
        let hi = f32::from_bits(u32le(sys, 0x8c)?);
        Some((lo, hi))
    } else {
        None
    };

    let n_in = u16le(constants, prog_off)? as usize;
    let n_f16 = u16le(constants, prog_off + 2)? as usize;
    let n_lanes = u16le(constants, prog_off + 4)? as usize;
    let n_passes = u16le(constants, prog_off + 6)? as usize;
    if n_lanes == 0 || f16_off + n_f16 * 2 > constants.len() {
        return None;
    }
    let f16_consts: Vec<f32> = (0..n_f16)
        .map(|i| crate::groom::f16(u16le(constants, f16_off + i * 2).unwrap_or(0)))
        .collect();
    let f16_base = (n_in + 3) & !3;

    let prog_bytes = constants.get(prog_off..)?;
    let u16s: Vec<u16> = prog_bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    if u16s.len() < 8 + n_lanes {
        return None;
    }
    let lane_offs = &u16s[8..8 + n_lanes];
    let mut cursors: Vec<usize> = Vec::with_capacity(n_lanes);
    let mut wave_max: Vec<usize> = Vec::with_capacity(n_lanes);
    for &lo in lane_offs {
        let o = lo as usize;
        wave_max.push(*u16s.get(o)? as usize);
        cursors.push(o + 1);
    }
    let rd = |idx: usize| -> Option<u16> {
        let a = *u16s.get(idx)?;
        let b = *u16s.get(idx + 1)?;
        Some((a >> 8) | ((b & 0xff) << 8))
    };

    let mut ops = Vec::new();
    let mut max_out = 0usize;
    let mut max_scratch = f16_base + n_f16;

    for pass in 0..n_passes {
        for w in 0..n_lanes {
            if pass >= wave_max[w] {
                continue;
            }
            let mut v7 = cursors[w];
            let n_inst = *u16s.get(v7)? as usize;
            v7 += 1;
            for _ in 0..n_inst {
                v7 = (v7 + 7) & !7;
                let u0 = *u16s.get(v7)?;
                let u1 = *u16s.get(v7 + 1)?;
                let u2 = *u16s.get(v7 + 2)?;
                let op = (u0 & 0xff) as u8;
                let dst = (u0 >> 8) | ((u1 & 0xff) << 8);
                let cnt = ((u1 >> 8) | ((u2 & 0xff) << 8)) as usize;
                let ar = formula_arity(op)?;
                let base_u16 = v7 | 2;
                match op {
                    0 | 1 => {}
                    2 => {
                        for lane in 0..cnt {
                            let idx = base_u16 + 2 * lane;
                            let out_idx = rd(idx)?;
                            let src_idx = rd(idx + 1)?;
                            max_out = max_out.max(out_idx as usize + 1);
                            max_scratch = max_scratch.max(src_idx as usize + 1);
                            ops.push(FormulaOp::StoreOut { out: out_idx, src: src_idx });
                        }
                    }
                    _ if ar == 1 => {
                        for lane in 0..cnt {
                            let a = rd(base_u16 + lane)?;
                            let d = dst.checked_add((4 * lane) as u16)?;
                            max_scratch = max_scratch.max(a as usize + 1).max(d as usize + 4);
                            ops.push(FormulaOp::Unary { op, dst: d, a });
                        }
                    }
                    _ => {
                        for lane in 0..cnt {
                            let a = rd(base_u16 + 2 * lane)?;
                            let b = rd(base_u16 + 2 * lane + 1)?;
                            let d = dst.checked_add((4 * lane) as u16)?;
                            max_scratch = max_scratch.max(a as usize + 1).max(b as usize + 1).max(d as usize + 4);
                            ops.push(FormulaOp::Binary { op, dst: d, a, b });
                        }
                    }
                }
                v7 = (v7 | 3) + ar * cnt;
            }
            cursors[w] = v7;
        }
    }

    Some(Formula {
        id,
        inputs: n_in,
        outputs: max_out,
        f16_base,
        f16_consts,
        scratch_len: max_scratch,
        clamp,
        ops,
    })
}

/// Complete facial-control-to-blendshape solver for a ped head: pairs the
/// head's [`ComputeScheme`] with its [`Formula`] expression VM.
#[derive(Clone, Debug)]
pub struct FaceSolver {
    pub scheme: ComputeScheme,
    pub formula: Formula,
}

impl FaceSolver {
    /// Evaluate the head's blendshape weights (`face_000`..`face_{N-1}`) from a
    /// map of `FACIAL_TRANSLATION` control hashes to `[x, y]` values (1-D float
    /// controls use `v[0]`; 2-D `Vector2` controls use `v[0]` and `v[1]`).
    pub fn eval_controls(&self, controls: &HashMap<u32, [f32; 2]>) -> Vec<f32> {
        let len = self.formula.inputs.max(self.scheme.total_inputs);
        let mut buf = vec![0.0f32; len];
        for inp in &self.scheme.facial_inputs {
            if inp.track != crate::facecontrols::FACIAL_TRANSLATION {
                continue;
            }
            let Some(&val) = controls.get(&inp.hash) else { continue };
            for (c, &slot) in inp.slots.iter().enumerate() {
                if let (Some(dst), Some(&v)) = (buf.get_mut(slot as usize), val.get(c)) {
                    *dst = v;
                }
            }
        }
        self.formula.eval(&buf)
    }

    /// The `FACIAL_TRANSLATION` control hashes this solver reads.
    pub fn facial_control_hashes(&self) -> Vec<u32> {
        self.scheme
            .facial_inputs
            .iter()
            .filter(|i| i.track == crate::facecontrols::FACIAL_TRANSLATION)
            .map(|i| i.hash)
            .collect()
    }

    /// Short human-readable description of the facial control(s) driving each
    /// output blendshape index (`0..formula.outputs`).
    pub fn output_labels(&self) -> Vec<Option<String>> {
        let mut slot_name: HashMap<usize, String> = HashMap::new();
        for inp in &self.scheme.facial_inputs {
            let base = crate::facecontrols::label(inp.hash);
            for (c, &slot) in inp.slots.iter().enumerate() {
                let lbl = if inp.slots.len() > 1 { format!("{base}[{c}]") } else { base.clone() };
                slot_name.insert(slot as usize, lbl);
            }
        }
        self.formula
            .output_input_deps()
            .into_iter()
            .map(|deps| {
                let names: Vec<String> = deps.into_iter().filter_map(|i| slot_name.get(&i).cloned()).collect();
                if names.is_empty() {
                    None
                } else if names.len() <= 3 {
                    Some(names.join(" + "))
                } else {
                    Some(format!("{} + {} (+{} more)", names[0], names[1], names.len() - 2))
                }
            })
            .collect()
    }
}

struct SolverIndex {
    /// `joaat(<head_name>)` (or `<head_name>_lod1`) -> `ComputeScheme.id` hash.
    head_to_scheme: HashMap<u32, u32>,
    /// `ComputeScheme.id` hash -> `(scheme_off, formula_graph_off, consts_off)`.
    scheme_triples: HashMap<u32, (u64, u64, u64)>,
}

fn pso_field_u32(p: &crate::pso::Pso, def: &crate::meta7a::StructDef, base: usize, hash: u32) -> Option<u32> {
    let m = def.members.iter().find(|m| m.hash == hash)?;
    u32le(&p.res.sys, base + m.off as usize)
}

fn solver_index(a: &crate::game::ArchiveInfo) -> Option<std::sync::Arc<SolverIndex>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<SolverIndex>>>>> = OnceLock::new();
    let mut c = CACHE.get_or_init(Default::default).lock().ok()?;
    c.entry(a.id.clone())
        .or_insert_with(|| {
            let t = archive_tables(a)?;
            let (ids, small) = (&t.0, &t.1);
            let game = crate::export::game_root(a);
            let ws = crate::export::Workspace::new(game, crate::names::work_dir()?);
            let ix = ws.load_index(a).ok()?;

            // 1. Scan small PSOs for head expression pipeline structs (`051c6b17`).
            let mut head_to_scheme: HashMap<u32, u32> = HashMap::new();
            for e in &ix.entries {
                if e.kind != crate::classify::Kind::Pso || e.usize > 4096 {
                    continue;
                }
                let Ok(raw) = crate::scan::read_entry(&a.path, e) else { continue };
                let Some(p) = crate::pso::parse(&raw) else { continue };
                let Some(def) = p.structs.get(&PSO_HEAD_PIPELINE) else { continue };
                for off in p.meta().objects(PSO_HEAD_PIPELINE) {
                    let net = pso_field_u32(&p, def, off, FIELD_HEAD_NET).unwrap_or(0);
                    let scheme = pso_field_u32(&p, def, off, FIELD_PRIMARY_FORMULA).unwrap_or(0);
                    if net != 0 && scheme != 0 {
                        head_to_scheme.entry(net).or_insert(scheme);
                    }
                }
            }

            // 2. Index TOC asset_id groups holding a (ComputeScheme, Formula, Constants) triple.
            let mut scheme_triples: HashMap<u32, (u64, u64, u64)> = HashMap::new();
            for offs in ids.values() {
                if offs.len() < 3 {
                    continue;
                }
                let mut scheme_hit: Option<(u32, u64)> = None;
                let mut formula_hit: Option<(u64, u64)> = None;
                let mut consts: HashMap<u64, u64> = HashMap::new();
                for &o in offs {
                    let Some(e) = small.get(&o) else { continue };
                    let Ok(r) = crate::resource::Resource::load_sys(&a.path, e) else { continue };
                    if let Some(id) = constants_id(&r.sys) {
                        consts.insert(id, o);
                    } else if r.sys.len() >= 0x78 && u64le(&r.sys, 0x18) == Some(0x5000_0060) && (u32le(&r.sys, 0x60).unwrap_or(0) & 0xff) == 0x4e {
                        if let Some(gid) = u64le(&r.sys, 0x48) {
                            formula_hit = Some((gid, o));
                        }
                    } else if let Some(sc) = parse_scheme(&r.sys) {
                        scheme_hit = Some((sc.id, o));
                    }
                }
                if let (Some((sid, so)), Some((gid, fo))) = (scheme_hit, formula_hit) {
                    if let Some(&co) = consts.get(&gid) {
                        scheme_triples.insert(sid, (so, fo, co));
                    }
                }
            }

            Some(Arc::new(SolverIndex { head_to_scheme, scheme_triples }))
        })
        .clone()
}

/// The facial expression formula solver for a ped head drawable (LOD0 or LOD1).
/// Returns `None` when the head has no `051c6b17` pipeline PSO or `Formula`
/// solver, or when the archive TOC cannot be read on this platform.
pub fn solver_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<FaceSolver>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static SOLVERS: OnceLock<Mutex<HashMap<(String, u32), Option<Arc<FaceSolver>>>>> = OnceLock::new();
    let idx = solver_index(a)?;
    let t = archive_tables(a)?;
    let small = &t.1;
    let lo = head_name.to_ascii_lowercase();
    let scheme_id = if lod1 {
        idx.head_to_scheme
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| idx.head_to_scheme.get(&crate::meta7a::joaat(&lo)))
            .copied()?
    } else {
        *idx.head_to_scheme.get(&crate::meta7a::joaat(&lo))?
    };
    let mut cache = SOLVERS.get_or_init(Default::default).lock().ok()?;
    cache
        .entry((a.id.clone(), scheme_id))
        .or_insert_with(|| {
            let &(so, fo, co) = idx.scheme_triples.get(&scheme_id)?;
            let sr = crate::resource::Resource::load_sys(&a.path, small.get(&so)?).ok()?;
            let fr = crate::resource::Resource::load_sys(&a.path, small.get(&fo)?).ok()?;
            let cr = crate::resource::Resource::load(&a.path, small.get(&co)?).ok()?;
            let scheme = parse_scheme(&sr.sys)?;
            let formula = parse_formula(&fr.sys, &cr.gfx)?;
            Some(Arc::new(FaceSolver { scheme, formula }))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(out: &mut Vec<u32>, stage: u32, op: u8, fields: &[u32]) {
        let len = record_len(op).unwrap();
        out.push(stage << 8 | op as u32);
        let mut f = fields.to_vec();
        f.resize(len - 1, 0);
        out.extend(f);
    }

    /// Two controls, one vertex: gather [1, 0], dense 2 -> 3, place into the
    /// output, gather [2, 1, 0].
    fn tiny() -> (Vec<u8>, Vec<u8>) {
        let mut r = Vec::new();
        rec(&mut r, 0, 0x0b, &[0x103]);
        rec(&mut r, 1, 0x3c, &[0x203, 0x103, 2, 2, 1, 2]);
        rec(&mut r, 2, 0x2e, &[0x303, 0x203, (1 << 7) | 2, 1, 2, 3, 2]);
        rec(&mut r, 3, 0x43, &[3, 0x303, 0, 0, 3]);
        rec(&mut r, 4, 0x3c, &[5, 3, (2 << 7) | 2, 2, 1, 3]);
        r.push(0xff00);
        let mut sys = vec![0u8; 0x60];
        sys[0x10..0x14].copy_from_slice(&((r.len() * 4) as u32).to_le_bytes());
        sys[0x18..0x20].copy_from_slice(&0x5000_0060u64.to_le_bytes());
        sys[0x48..0x50].copy_from_slice(&0x1234u64.to_le_bytes());
        sys.extend(r.iter().flat_map(|x| x.to_le_bytes()));
        let mut c = vec![0u8; 48];
        for (k, v) in [1u32, 0].iter().enumerate() {
            c[4 * k..4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
        // fp16 1..6, K x N row-major
        for (k, h) in [0x3c00u16, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600].iter().enumerate() {
            c[16 + 2 * k..18 + 2 * k].copy_from_slice(&h.to_le_bytes());
        }
        for (k, v) in [2u32, 1, 0].iter().enumerate() {
            c[32 + 4 * k..36 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        (sys, c)
    }

    #[test]
    fn parses_and_evaluates_a_tiny_graph() {
        let (sys, c) = tiny();
        let g = parse(&sys).unwrap();
        assert_eq!((g.id, g.inputs, g.outputs, g.ops.len()), (0x1234, 2, 3, 5));
        let b = basis(&g, &c).unwrap();
        // control 0 -> gathered [0, 1] -> row 1 [4, 5, 6] -> reversed
        assert_eq!(b, vec![6.0, 5.0, 4.0, 3.0, 2.0, 1.0]);
    }

    #[test]
    fn transpose_matmul_reads_n_by_k() {
        let (mut sys, mut c) = tiny();
        // the dense record becomes Transpose_MatMul with the weights stored
        // N x K: the same map
        let at = 0x60 + 4 * 10 + 4 * 25;
        sys[at] = 0x2f;
        let rest: Vec<u8> = sys[at + 4 * 24..].to_vec();
        sys.truncate(at + 4 * 24);
        sys.extend([0u8; 4 * 15]);
        sys.extend(rest);
        let n = u32::from_le_bytes(sys[0x10..0x14].try_into().unwrap()) + 60;
        sys[0x10..0x14].copy_from_slice(&n.to_le_bytes());
        for (k, h) in [0x3c00u16, 0x4400, 0x4000, 0x4500, 0x4200, 0x4600].iter().enumerate() {
            c[16 + 2 * k..18 + 2 * k].copy_from_slice(&h.to_le_bytes());
        }
        let g = parse(&sys).unwrap();
        assert_eq!(basis(&g, &c).unwrap(), vec![6.0, 5.0, 4.0, 3.0, 2.0, 1.0]);
    }

    #[test]
    fn other_graphs_are_not_face_graphs() {
        let (mut sys, _) = tiny();
        sys[0x60 + 4 * 10] = 0x4e; // an op this reader does not run
        assert!(parse(&sys).is_none());
        assert!(parse(&[0u8; 0x40]).is_none());
    }

    #[test]
    fn vertex_map_reads_the_high_halves() {
        let mut s = Vec::new();
        for i in 0..70u16 {
            let gv: u16 = if i == 3 { 0xffff } else { i + 1 };
            for (lo, hi) in [(7u16, gv), (0, i + 1), (0, 70 - i), (0, 0xb600)] {
                s.extend(lo.to_le_bytes());
                s.extend(hi.to_le_bytes());
            }
        }
        let m = vertex_map(&s, 70).unwrap();
        assert_eq!((m[0], m[3], m[69]), (Some(0), None, Some(69)));
        // blend indices (no tag in the fourth word) are refused
        assert!(vertex_map(&vec![0u8; 16 * 70], 70).is_none());
    }

    #[test]
    fn morph_targets_pick_the_network_that_covers_the_mesh() {
        let small = std::sync::Arc::new(FaceNet { graph: 1, inputs: 1, outputs: 3, basis: vec![1.0, 0.0, 0.0] });
        let big = std::sync::Arc::new(FaceNet { graph: 2, inputs: 2, outputs: 6, basis: vec![0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1e-6] });
        let nets = vec![small, big];
        let t = morph_targets(&nets, &[Some(0), None]);
        assert_eq!(t, vec![(control_name(0), vec![[1.0, 0.0, 0.0], [0.0; 3]])]);
        // vertex 1 needs the larger network; control 1 moves under 0.01 mm: dropped
        let t = morph_targets(&nets, &[Some(1), Some(0)]);
        assert_eq!(t, vec![(control_name(0), vec![[0.0, 2.0, 0.0], [0.0; 3]])]);
    }

    fn s8(w: [u32; 4]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn surface_map_reads_three_points() {
        let mut s = s8([3 << 16 | 7, 1 << 16, 2 << 16 | 9, 0xb210 << 16 | 5]);
        s.extend(s8([0, 0, 0, 40]));
        s.extend(s8([1 << 16, 1 << 16, 1 << 16, 0xb220 << 16]));
        assert_eq!(surface_map(&s, 3).unwrap(), vec![Some([2, 0, 1]), None, Some([0, 0, 0])]);
        // nothing tagged, or a head's mapping stream: not a garment surface map
        assert!(surface_map(&s8([0, 0, 0, 40]), 1).is_none());
        assert!(surface_map(&s8([1 << 16, 0, 0, 0xb600 << 16]), 1).is_none());
    }

    #[test]
    fn pose_targets_average_the_three_points() {
        // one input, two points: point 0 moves +x by 3, point 1 not at all
        let net = std::sync::Arc::new(FaceNet { graph: 1, inputs: 1, outputs: 6, basis: vec![3.0, 0.0, 0.0, 0.0, 0.0, 0.0] });
        let t = pose_targets(&[net.clone()], &[Some([0, 0, 1]), None]);
        assert_eq!(t, vec![(pose_name(0), vec![[2.0, 0.0, 0.0], [0.0; 3]])]);
        // a point past the network: no targets
        assert!(pose_targets(&[net], &[Some([0, 0, 2])]).is_empty());
    }

    fn build_test_scheme(id: u32, ctrls: &[(u32, u8)]) -> Vec<u8> {
        let mut sys = vec![0u8; 0x240];
        let p_keys = 0x1c0usize;
        let p_idx = 0x1e0usize;
        let p_dims = 0x200usize;
        let p_tail = 0x220usize;
        let n_ctrl = ctrls.len() as u32;
        let n_floats: u32 = ctrls.iter().map(|c| c.1 as u32).sum();
        let w32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let w64 = |b: &mut [u8], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        w64(&mut sys, 0x08, 0x5000_0000 | p_tail as u64);
        w32(&mut sys, 0x10, id);
        w32(&mut sys, 0x14, id);
        w32(&mut sys, 0x18, n_ctrl);
        w32(&mut sys, 0x1c, n_ctrl);
        w64(&mut sys, 0x20, 0x5000_0000 | p_keys as u64);
        w32(&mut sys, 0x28, n_floats);
        w32(&mut sys, 0x2c, n_floats);
        w64(&mut sys, 0x30, 0x5000_0000 | p_idx as u64);
        w32(&mut sys, 0x38, n_ctrl);
        w32(&mut sys, 0x3c, n_ctrl);
        w64(&mut sys, 0x40, 0x5000_0000 | p_dims as u64);
        let mut slot = 0u16;
        for (i, &(h, dim)) in ctrls.iter().enumerate() {
            w32(&mut sys, p_keys + i * 8, h);
            w32(&mut sys, p_keys + i * 8 + 4, crate::facecontrols::FACIAL_TRANSLATION);
            sys[p_dims + i] = dim;
            for _ in 0..dim {
                sys[p_idx + slot as usize * 2..p_idx + slot as usize * 2 + 2].copy_from_slice(&slot.to_le_bytes());
                slot += 1;
            }
        }
        sys
    }

    fn encode_formula_inst(u16s: &mut Vec<u16>, op: u8, dst: u16, cnt: u16, operands: &[u16]) {
        while u16s.len() % 8 != 0 {
            u16s.push(0);
        }
        // Pack byte-aligned stream into little-endian u16 words:
        // byte 0: op, bytes 1..3: dst, bytes 3..5: cnt, bytes 5..: operands (u16 LE)
        let mut bytes = Vec::with_capacity(5 + operands.len() * 2 + 1);
        bytes.push(op);
        bytes.extend_from_slice(&dst.to_le_bytes());
        bytes.extend_from_slice(&cnt.to_le_bytes());
        for &a in operands {
            bytes.extend_from_slice(&a.to_le_bytes());
        }
        if bytes.len() % 2 != 0 {
            bytes.push(0);
        }
        for c in bytes.chunks_exact(2) {
            u16s.push(u16::from_le_bytes([c[0], c[1]]));
        }
    }

    fn build_test_formula(n_in: u16, f16_consts: &[u16], clamp: Option<(f32, f32)>, pass_insts: &[Vec<(u8, u16, u16, Vec<u16>)>]) -> (Vec<u8>, Vec<u8>) {
        // Put f16 constants at offset 0 (padded to 16 bytes), bytecode at prog_off.
        let mut cgfx = Vec::new();
        for &h in f16_consts {
            cgfx.extend_from_slice(&h.to_le_bytes());
        }
        while cgfx.len() % 16 != 0 {
            cgfx.push(0);
        }
        let prog_off = cgfx.len();
        let n_lanes = 1u16;
        let n_passes = pass_insts.len() as u16;
        let mut u16s = vec![n_in, f16_consts.len() as u16, n_lanes, n_passes, 0, 0, 0, 0];
        let lane0_off = (8 + n_lanes) as u16;
        u16s.push(lane0_off);
        u16s.push(n_passes);
        for insts in pass_insts {
            u16s.push(insts.len() as u16);
            for (op, dst, cnt, ops) in insts {
                encode_formula_inst(&mut u16s, *op, *dst, *cnt, ops);
            }
        }
        for w in u16s {
            cgfx.extend_from_slice(&w.to_le_bytes());
        }
        // Build ComputeGraph sys page: op 0x4e + optional op 0x0c Clamp.
        let mut words: Vec<u32> = vec![
            0x4e,
            3,
            0,
            2, // f16_off = 0
            (((prog_off / 16) as u32) << 7) | 2,
            0x103,
        ];
        if let Some((lo, hi)) = clamp {
            words.extend([0x10c, 3, 3, 16, lo.to_bits(), hi.to_bits()]);
        }
        words.push(0xff00);
        let mut sys = vec![0u8; 0x60];
        sys[0x10..0x14].copy_from_slice(&((words.len() * 4) as u32).to_le_bytes());
        sys[0x18..0x20].copy_from_slice(&0x5000_0060u64.to_le_bytes());
        sys[0x48..0x50].copy_from_slice(&0xfeed_faceu64.to_le_bytes());
        sys.extend(words.iter().flat_map(|w| w.to_le_bytes()));
        (sys, cgfx)
    }

    #[test]
    fn parse_scheme_reads_1d_and_2d_facial_controls() {
        let h_jaw = crate::meta7a::joaat("face_jaw");
        let h_brow = crate::meta7a::joaat("face_l_brow_in");
        let sys = build_test_scheme(0x1234_5678, &[(h_brow, 1), (h_jaw, 2)]);
        let sc = parse_scheme(&sys).unwrap();
        assert_eq!(sc.id, 0x1234_5678);
        assert_eq!(sc.total_inputs, 3);
        assert_eq!(sc.facial_inputs.len(), 2);
        assert_eq!(sc.facial_inputs[0].slots, vec![0]);
        assert_eq!(sc.facial_inputs[1].slots, vec![1, 2]);
    }

    #[test]
    fn formula_vm_evaluates_opcodes_and_clamp() {
        // Inputs: in[0] = x, in[1] = y, in[2] = z (f16_base = 4).
        // Constants: s[4] = 0.0 (0x0000), s[5] = 1.0 (0x3c00), s[6] = 2.0 (0x4000).
        // Pass 0:
        //   s[8]  = ADD(in[0], s[5])   -> x + 1
        //   s[12] = NEG(in[1])         -> -y
        //   s[16] = MUL(in[0], s[6])   -> 2*x
        //   s[20] = DIV(in[0], in[2])  -> x / z (safe 0 when z == 0)
        //   s[24] = ABS(in[1])         -> |y|
        //   s[28] = SQRT(in[2])        -> sqrt(max(z, 0))
        // Pass 1:
        //   s[32] = MAX(s[12], s[4])   -> max(-y, 0)
        //   s[36] = SUB(s[16], s[5])   -> 2*x - 1
        //   s[40] = MIN(s[8], s[5])    -> min(x + 1, 1)
        //   STORE_OUT: out[0]=s[32], out[1]=s[36], out[2]=s[40], out[3]=s[20], out[4]=s[24], out[5]=s[28]
        let p0 = vec![
            (3, 8, 1, vec![0, 5]),
            (8, 12, 1, vec![1]),
            (5, 16, 1, vec![0, 6]),
            (6, 20, 1, vec![0, 2]),
            (7, 24, 1, vec![1]),
            (14, 28, 1, vec![2]),
        ];
        let p1 = vec![
            (10, 32, 1, vec![12, 4]),
            (4, 36, 1, vec![16, 5]),
            (9, 40, 1, vec![8, 5]),
            (2, 0xffff, 6, vec![0, 32, 1, 36, 2, 40, 3, 20, 4, 24, 5, 28]),
        ];
        let (sys, cgfx) = build_test_formula(3, &[0x0000, 0x3c00, 0x4000], Some((0.0, 1.0)), &[p0, p1]);
        let f = parse_formula(&sys, &cgfx).unwrap();
        assert_eq!((f.inputs, f.outputs), (3, 6));
        // x = 0.75, y = -0.4, z = 0.0 -> div-by-zero safe 0, sqrt(0)=0
        let out = f.eval(&[0.75, -0.4, 0.0]);
        assert!((out[0] - 0.4).abs() < 1e-5);
        assert!((out[1] - 0.5).abs() < 1e-5);
        assert!((out[2] - 1.0).abs() < 1e-5);
        assert_eq!(out[3], 0.0);
        assert!((out[4] - 0.4).abs() < 1e-5);
        assert_eq!(out[5], 0.0);
        // x = 0.25, y = 2.0, z = 0.25 -> out[1] = -0.5 clamped to 0.0, out[3] = 1.0, out[4] = 2.0 clamped to 1.0, out[5] = 0.5
        let out2 = f.eval(&[0.25, 2.0, 0.25]);
        assert_eq!(out2[0], 0.0);
        assert_eq!(out2[1], 0.0);
        assert_eq!(out2[2], 1.0);
        assert!((out2[3] - 1.0).abs() < 1e-5);
        assert_eq!(out2[4], 1.0);
        assert!((out2[5] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn face_solver_packs_controls_and_labels_outputs() {
        let h_jaw = crate::meta7a::joaat("face_jaw");
        let h_brow = crate::meta7a::joaat("face_l_brow_in");
        let sc = parse_scheme(&build_test_scheme(0xabcd, &[(h_brow, 1), (h_jaw, 2)])).unwrap();
        // out[0] = in[0] (face_l_brow_in), out[1] = -in[2] (face_jaw[1])
        let p0 = vec![(8, 8, 1, vec![2])];
        let p1 = vec![(2, 0xffff, 2, vec![0, 0, 1, 8])];
        let (sys, cgfx) = build_test_formula(3, &[0x0000], Some((0.0, 1.0)), &[p0, p1]);
        let solver = FaceSolver { scheme: sc, formula: parse_formula(&sys, &cgfx).unwrap() };
        let mut ctrls = HashMap::new();
        ctrls.insert(h_brow, [0.6, 0.0]);
        ctrls.insert(h_jaw, [0.1, -0.8]);
        let w = solver.eval_controls(&ctrls);
        assert!((w[0] - 0.6).abs() < 1e-5);
        assert!((w[1] - 0.8).abs() < 1e-5);
        let labels = solver.output_labels();
        assert_eq!(labels[0].as_deref(), Some("face_l_brow_in"));
        assert_eq!(labels[1].as_deref(), Some("face_jaw[1]"));
        assert_eq!(morph_index("face_042"), Some(42));
        assert_eq!(morph_index("pose_001"), None);
    }
}
