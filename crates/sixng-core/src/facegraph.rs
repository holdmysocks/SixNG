//! Face compute graphs: the expression shape keys of ped heads, the expression
//! formula solvers that drive them from facial clip controls, and the neural
//! graph-MLP facial deformers used on protagonist hero heads.
//!
//! Heads store no morph targets. The game deforms a face on the GPU via the
//! `compute_graph_ops` shaders in one of two pipelines described by each head's
//! pipeline PSO (struct `051c6b17`, matched by `a280e9bd == joaat(<head>)` or
//! `<head>_lod1`):
//!
//! 1. **Two-stage linear blendshape pipeline** (all human heads):
//!    - **Expression formula solver** (`ComputeScheme` TOC type 99 + `Formula`
//!      `ComputeGraph` TOC type 95 / `ComputeGraphConstants` type 114, paired by
//!      identical 64-bit TOC file id): `5d3ccc68` names the primary solver
//!      scheme (`e61e77fb` names a secondary 78-input solver used on `*_full`
//!      294/275-input networks). The `ComputeScheme` packs `facialtranslation`
//!      controls into a flat input buffer, and the `Formula` graph (`op 0x4e`,
//!      optionally followed by `op 0x0c` Clamp `[0, 1]`) runs a Wave32 bytecode
//!      VM (`CS_FormulaOperation`) to compute one weight per linear basis input.
//!    - **Linear blendshape network** (TOC types 95 and 114, paired by the
//!      64-bit id at graph sys+0x48 / constants sys+0x20): expression weights in,
//!      one xyz translation per driven face vertex out.
//!      `ped_standard_head_cs:CS_BlendshapeTranslationsHSSGraphOutputExtract`
//!      adds the output to the vertex (`pos = base + out[3 * gv ..]`, after the
//!      identity delta) and `CS_ReconstructBlendshapeNormals` rebuilds normals.
//! 2. **Single-stage neural graph-MLP deformer** (`051c6b17.c88c1a0e`, on
//!    protagonist hero head variants at LOD0 = 5,154 verts / LOD1 = 1,287
//!    verts): a 40-stage, 110-op FP16 hierarchical 11-region spatial graph-MLP
//!    (`MatMul 0x2e`, `AddBroadcast 0x19`, `SiLU 0x0a`, `Gather 0x3c`,
//!    `Mul 0x13`, `Add 0x11`, `Scatter 0x3d`, `Concat 0x35`) mapping the 158
//!    facial rig controls directly to per-vertex xyz displacements.
//!
//! Graph system page: u32 0x10 = byte length of the op records, ptr 0x18 =
//! first record (0x60). A record is u32 `stage << 8 | op` and a fixed number
//! of u32 fields per op; a header whose op byte is 0 (`0xff00`) ends the
//! list. Buffer handles encode storage kind in the low 3 bits (`0` = input,
//! `2` = constants, `3` = scratch/work, `5` = output) and byte offset in
//! `handle >> 3` (16-byte aligned constants satisfy `(offset / 16) << 7 | 2`).
//! Op ids are the engine's compute-graph op enum:
//!
//! | op   | name             | fields used                                          |
//! |------|------------------|------------------------------------------------------|
//! | 0x01 | Zero             | dst, src, count (follows 0x0b Clamp on linear nets)  |
//! | 0x08 | ReLU             | dst, src, count (used in spline/remapper graphs)     |
//! | 0x0a | SiLU             | dst, src, count (`x / (1 + exp(-x))`)                |
//! | 0x0b | Clamp (fp16)     | dst, src, count, min_f32, max_f32                    |
//! | 0x0c | Clamp (fp32)     | dst, src, count, min_f32, max_f32                    |
//! | 0x11 | Add              | dst, a, b, count                                     |
//! | 0x13 | Mul              | dst, a, b, count                                     |
//! | 0x19 | AddBroadcast     | dst, a `[rows, cols]`, b `[1, cols]`, rows, cols     |
//! | 0x2e | MatMul           | dst, a, b, M, K, N (fp16 row-major K x N, no bias)   |
//! | 0x2f | Transpose_MatMul | dst, a, b, M, K, N (fp16 N x K)                      |
//! | 0x35 | Concat           | dst, .. a, b (row concatenation)                     |
//! | 0x36 | Slice_Copy       | dst, src, 2, width .. offset at 14, len at 19        |
//! | 0x3c | Gather           | dst, src, const (u32 indices), shapes, total, row_w  |
//! | 0x3d | Scatter          | dst, base, const (u32 row indices), val, shapes      |
//! | 0x43 | Place            | dst, src, dst offset, src offset, len                |
//! | 0x44 | Place_Add        | the same, added                                      |
//! | 0x4e | Formula          | Wave32 expression bytecode VM                        |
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
    if std::env::var_os("SIXNG_NO_TOC").is_some() {
        return None;
    }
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

/// The face networks stored under one TOC 64-bit `asset_id`, with their constants.
fn nets_by_aid(a: &crate::game::ArchiveInfo, aid: u64) -> Vec<std::sync::Arc<FaceNet>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static NETS: OnceLock<Mutex<HashMap<u64, Option<Arc<FaceNet>>>>> = OnceLock::new();
    let Some(t) = archive_tables(a) else { return Vec::new() };
    let (ids, small) = (&t.0, &t.1);
    let offs = ids.get(&aid).cloned().unwrap_or_default();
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

/// The face networks stored under one file name (a head drawable's own
/// name: `<head>` for LOD0, `<head>_lod1` for LOD1), with their constants.
fn nets_named(a: &crate::game::ArchiveInfo, name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    nets_by_aid(a, crate::meta7a::asset_id(&name.to_ascii_lowercase()))
}

/// The face networks of a head drawable (LOD0 and LOD1 graphs), smallest
/// first. Empty when the head has none (or the table of contents cannot be
/// read on this platform).
///
/// Direct-named hero/story heads store their networks under `<head_name>` /
/// `<head_name>_lod1`. Generic-named NPC and class base heads (e.g.
/// `head_fr1_cau_150_y_full`) carry a `051c6b17` head expression pipeline PSO
/// under their own TOC `asset_id`, which maps either to a ped-prefixed bespoke
/// network (`<ped_model>_<head_name>`) or to the shared 437-input female/male
/// base network.
pub fn nets_for_head(a: &crate::game::ArchiveInfo, head_name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    let mut v = nets_named(a, head_name);
    v.extend(nets_named(a, &format!("{head_name}_lod1")));
    if v.is_empty() {
        if let Some(resolved) = resolve_head_pipeline(a, head_name) {
            match resolved {
                ResolvedHead::Bespoke { lod0_name, lod1_name, .. } => {
                    if let Some(n0) = lod0_name {
                        v.extend(nets_named(a, &n0));
                    }
                    if let Some(n1) = lod1_name {
                        v.extend(nets_named(a, &n1));
                    }
                }
                ResolvedHead::Base { female, .. } => {
                    let (aid0, aid1) = if female {
                        (BASE_FEMALE_AID_LOD0, BASE_FEMALE_AID_LOD1)
                    } else {
                        (BASE_MALE_AID_LOD0, BASE_MALE_AID_LOD1)
                    };
                    v.extend(nets_by_aid(a, aid0));
                    v.extend(nets_by_aid(a, aid1));
                }
            }
        }
    }
    if v.is_empty() && archive_tables(a).is_none() {
        v = nontoc_nets_for_head(a, head_name);
    }
    v.sort_by_key(|n| n.outputs);
    v.dedup_by_key(|n| n.graph);
    v
}

/// Morph targets for one head geometry: one per control that moves it,
/// named by [`control_name`], offsets per mesh vertex in model space.
/// `map` is [`vertex_map`] of the geometry; the network used is the
/// smallest one that covers every graph vertex the mesh names.
pub fn morph_targets(nets: &[std::sync::Arc<FaceNet>], map: &[Option<u32>]) -> Vec<(String, Vec<[f32; 3]>)> {
    morph_targets_named(nets, map, None)
}

/// Like [`morph_targets`], using solver-derived human-readable names when
/// `names` is supplied (falling back to [`control_name`] for any out-of-range
/// index).
pub fn morph_targets_named(
    nets: &[std::sync::Arc<FaceNet>],
    map: &[Option<u32>],
    names: Option<&[String]>,
) -> Vec<(String, Vec<[f32; 3]>)> {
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
            let name = names
                .and_then(|ns| ns.get(i))
                .cloned()
                .unwrap_or_else(|| control_name(i));
            d.iter().any(|x| x.iter().any(|&c| c != 0.0)).then_some((name, d))
        })
        .collect()
}

/// Whether `head_name` is a human face head drawable (not eyes, eyecap, hair,
/// teeth, tongue, brows, lashes, beard, or head accessory) whose rig gender can
/// be resolved to the shared female (`fr1`) or male (`mr1`) base head.
fn base_head_face_gender(head_name: &str) -> Option<bool> {
    let lo = head_name.to_ascii_lowercase();
    if [
        "_eyes",
        "_eyecap",
        "_eyelash",
        "_hair",
        "_beard",
        "_brow",
        "_lash",
        "_teeth",
        "_tongue",
        "_hat",
        "_glass",
        "_mask",
        "_stubble",
        "_sideburn",
        "_goatee",
        "_mustache",
        "_tattooprojection",
    ]
    .iter()
    .any(|bad| lo.contains(bad))
    {
        return None;
    }
    base_head_gender(&lo)
}

#[derive(Clone)]
struct BaseHeadLod {
    positions: Vec<[f32; 3]>,
    vmap: Vec<Option<u32>>,
    has_uv2: bool,
    by_uv: HashMap<(i32, i32, i32, i32), Vec<usize>>,
}

impl BaseHeadLod {
    fn from_mesh(m: &crate::drawable::Mesh, vmap: Vec<Option<u32>>) -> Option<Self> {
        let uv0 = m.uvs.iter().find(|(s, _)| *s == 3).map(|(_, u)| u.as_slice())?;
        if uv0.len() != m.positions.len() || vmap.len() != m.positions.len() {
            return None;
        }
        let uv2 = m.uvs.iter().find(|(s, _)| *s == 14).map(|(_, u)| u.as_slice()).filter(|u| u.len() == m.positions.len());
        let mut by_uv: HashMap<(i32, i32, i32, i32), Vec<usize>> = HashMap::with_capacity(m.positions.len());
        for i in 0..m.positions.len() {
            let key = uv_pair_key(uv0[i], uv2.map(|u| u[i]));
            by_uv.entry(key).or_default().push(i);
        }
        Some(Self {
            positions: m.positions.clone(),
            vmap,
            has_uv2: uv2.is_some(),
            by_uv,
        })
    }

    /// Transfer the base head's stream-8 `FaceNet` vertex map onto a sculpted
    /// head mesh sharing the canonical `(UV0, UV2)` vertex layout.
    ///
    /// Returns `None` if the vertex count differs by >15%, if fewer than 90%
    /// of target vertices match a canonical UV key, or if fewer than 50% of
    /// matched vertices map onto valid `FaceNet` graph slots (preventing
    /// transfer onto non-canonical crowd meshes or sub-geometries).
    fn transfer_vertex_map(&self, m: &crate::drawable::Mesh) -> Option<Vec<Option<u32>>> {
        let n = m.positions.len();
        let bn = self.positions.len();
        if n == 0 || bn == 0 || n * 100 < bn * 85 || n * 100 > bn * 115 {
            return None;
        }
        let uv0 = m.uvs.iter().find(|(s, _)| *s == 3).map(|(_, u)| u.as_slice())?;
        if uv0.len() != n {
            return None;
        }
        let uv2 = if self.has_uv2 {
            let u = m.uvs.iter().find(|(s, _)| *s == 14).map(|(_, u)| u.as_slice())?;
            if u.len() != n {
                return None;
            }
            Some(u)
        } else {
            None
        };
        let mut out = vec![None; n];
        let mut matched = 0usize;
        let mut mapped = 0usize;
        for i in 0..n {
            let key = uv_pair_key(uv0[i], uv2.map(|u| u[i]));
            let Some(cands) = self.by_uv.get(&key) else { continue };
            let hp = m.positions[i];
            let &bi = if cands.len() == 1 {
                &cands[0]
            } else {
                cands.iter().min_by(|&&a, &&b| {
                    let da = (0..3).map(|k| (self.positions[a][k] - hp[k]).powi(2)).sum::<f32>();
                    let db = (0..3).map(|k| (self.positions[b][k] - hp[k]).powi(2)).sum::<f32>();
                    da.total_cmp(&db)
                })?
            };
            matched += 1;
            if let Some(g) = self.vmap[bi] {
                out[i] = Some(g);
                mapped += 1;
            }
        }
        if matched * 100 < n * 90 || mapped * 2 < matched {
            return None;
        }
        Some(out)
    }
}

fn uv_pair_key(uv0: [f32; 2], uv2: Option<[f32; 2]>) -> (i32, i32, i32, i32) {
    let q = |u: [f32; 2]| ((u[0] * 1e4).round() as i32, (u[1] * 1e4).round() as i32);
    let (a0, a1) = q(uv0);
    let (b0, b1) = uv2.map_or((0, 0), q);
    (a0, a1, b0, b1)
}

struct BaseHeadTemplate {
    lods: Vec<BaseHeadLod>,
    nets: Vec<std::sync::Arc<FaceNet>>,
    names: Vec<String>,
}

fn base_head_template(a: &crate::game::ArchiveInfo, female: bool) -> Option<std::sync::Arc<BaseHeadTemplate>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(String, bool), Option<Arc<BaseHeadTemplate>>>>> = OnceLock::new();
    let mut guard = CACHE.get_or_init(Default::default).lock().ok()?;
    guard
        .entry((a.id.clone(), female))
        .or_insert_with(|| {
            let base_name = if female { "head_fr1_base_000_m_full" } else { "head_mr1_base_000_m_full" };
            let nets = nets_for_head(a, base_name);
            if nets.is_empty() {
                return None;
            }
            let names = solver_for_head(a, base_name, false)
                .or_else(|| solver_for_head(a, base_name, true))
                .map(|s| s.morph_names())
                .unwrap_or_default();
            let game = crate::export::game_root(a);
            let work = crate::names::work_dir()?;
            let ws = crate::export::Workspace::new(game, work);
            let ix = ws.load_index(a).ok()?;
            let mut lods: Vec<BaseHeadLod> = Vec::new();
            for e in ix
                .entries
                .iter()
                .filter(|e| e.rtype.as_deref() == Some("dr") && e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(base_name)))
            {
                let Ok(r) = crate::resource::Resource::load(&a.path, e) else { continue };
                let bufs = crate::drawable::find_buffers(&r);
                let geoms = crate::drawable::find_geometries(&r, &bufs);
                for g in &geoms {
                    let Some(h) = bufs[g.vertex_buffer].mesh_blob.as_ref() else { continue };
                    let b = &bufs[g.vertex_buffer];
                    let end = (b.gfx_off + b.bytes).min(r.gfx.len() as u64) as usize;
                    let vslice = &r.gfx[(b.gfx_off as usize).min(end)..end];
                    let ib = &bufs[g.index_buffer];
                    let iend = (ib.gfx_off + ib.bytes).min(r.gfx.len() as u64) as usize;
                    let islice = &r.gfx[(ib.gfx_off as usize).min(iend)..iend];
                    let m = crate::drawable::decode_mesh(vslice, h, islice);
                    let Some(s8) = h
                        .sections
                        .iter()
                        .find(|s| s.0 == 8 && s.2 == 0x8c)
                        .and_then(|s| vslice.get(s.1 as usize..))
                        .and_then(|raw| vertex_map(raw, m.positions.len()))
                    else {
                        continue;
                    };
                    if let Some(lod) = BaseHeadLod::from_mesh(&m, s8) {
                        if !lods.iter().any(|l| l.positions.len() == lod.positions.len()) {
                            lods.push(lod);
                        }
                    }
                }
            }
            if lods.is_empty() {
                return None;
            }
            lods.sort_by_key(|l| std::cmp::Reverse(l.positions.len()));
            Some(Arc::new(BaseHeadTemplate { lods, nets, names }))
        })
        .clone()
}

/// Transfer the canonical rig base head's 437 named [`FaceNet`] shape keys
/// onto a bone-only / ambient NPC head drawable that has no native `FaceNet`
/// or stream-8 vertex map, matching vertices by their canonical `(UV0, UV2)`
/// topology.
///
/// Returns an empty vector for non-human heads, sub-geometries (eyes, hair,
/// teeth), or non-canonical head topologies (<90% UV correspondence).
pub fn base_head_morph_targets(
    a: &crate::game::ArchiveInfo,
    head_name: &str,
    m: &crate::drawable::Mesh,
) -> Vec<(String, Vec<[f32; 3]>)> {
    let Some(female) = base_head_face_gender(head_name) else {
        return Vec::new();
    };
    let Some(tpl) = base_head_template(a, female) else {
        return Vec::new();
    };
    let Some(vmap) = tpl.lods.iter().find_map(|lod| lod.transfer_vertex_map(m)) else {
        return Vec::new();
    };
    let names = (!tpl.names.is_empty()).then_some(tpl.names.as_slice());
    morph_targets_named(&tpl.nets, &vmap, names)
}

/// Canonical female/male base-head [`FaceSolver`] fallback for ambient / NPC
/// heads whose morph targets were transferred via [`base_head_morph_targets`].
pub fn base_solver_for_head(
    a: &crate::game::ArchiveInfo,
    head_name: &str,
    lod1: bool,
) -> Option<std::sync::Arc<FaceSolver>> {
    let female = base_head_face_gender(head_name)?;
    let base_name = if female { "head_fr1_base_000_m_full" } else { "head_mr1_base_000_m_full" };
    solver_for_head(a, base_name, lod1)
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

/// Parse the blendshape index from a face morph target name (`"face_042"` or
/// `"face_042_r_lipcorner_depressor"` -> `Some(42)`).
pub fn morph_index(name: &str) -> Option<usize> {
    let rest = name
        .strip_prefix("face_")
        .or_else(|| (name.len() > 5 && name[..5].eq_ignore_ascii_case("face_")).then(|| &name[5..]))?;
    let digits = rest.split('_').next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Whether an expression weight query (e.g. `--expr face_039=1` or
/// `--expr face_039_jaw_open=1`) matches a mesh morph target name.
///
/// Matches exact names case-insensitively, and also matches bare numeric
/// shorthands (`"face_039"`) against named targets (`"face_039_jaw_open"`)
/// and vice versa by [`morph_index`].
pub fn morph_name_matches(query: &str, target: &str) -> bool {
    if query.eq_ignore_ascii_case(target) {
        return true;
    }
    let is_bare = |s: &str| {
        s.len() > 5
            && s[..5].eq_ignore_ascii_case("face_")
            && s[5..].bytes().all(|b| b.is_ascii_digit())
    };
    if is_bare(query) || is_bare(target) {
        if let (Some(a), Some(b)) = (morph_index(query), morph_index(target)) {
            return a == b;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// ComputeScheme (TOC resource type 99) + Formula VM (ComputeGraph op 0x4e)
// ---------------------------------------------------------------------------

/// Track hash for facial rotation controls (`joaat("facialrotation")`).
const FACIAL_ROTATION: u32 = 0xac5b_95d8;
/// Head expression pipeline PSO struct hash (`cacb19b1051c6b17`, low 32 bits).
const PSO_HEAD_PIPELINE: u32 = 0x051c_6b17;
/// Animal expression pipeline PSO struct hash (`ed4d1acbd96e7b60`, low 32 bits).
const PSO_ANIMAL_PIPELINE: u32 = 0xd96e_7b60;
/// Head pipeline field: `joaat(<head_name>)` (or `<head_name>_lod1`).
const FIELD_HEAD_NET: u32 = 0xa280_e9bd;
/// Head / animal pipeline field: primary `ComputeScheme` id hash (`+0x10`).
const FIELD_PRIMARY_FORMULA: u32 = 0x5d3c_cc68;
/// Head pipeline field: secondary 78-input `Formula` `ComputeScheme` id hash
/// (`0x339174cf` -> 294 outputs, `0x45dc9969` -> 275 outputs, `0x22e1f477` ->
/// 265 outputs, `0xdc4bc645` -> 267 outputs), driving the `*_full` networks.
const FIELD_SECONDARY_FORMULA: u32 = 0xe61e_77fb;
/// Head pipeline field: protagonist neural graph-MLP `ComputeScheme` id hash.
const FIELD_NEURAL_MLP: u32 = 0xc88c_1a0e;

/// One bone channel entry in a [`ComputeScheme`] bone input (`+0x58`) or bone
/// output (`+0x128`) section.
///
/// `mask` bits `0..=2` select the active `(X, Y, Z)` axes; bit 7 (`0x80`)
/// indicates an additive/relative delta against the bone's rest pose.
/// `bonetranslation` values are in metres, `bonerotation` in Euler degrees,
/// and `bonescale` as additive scale deltas (`1.0 + delta`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemeBoneChannel {
    /// Bone name joaat hash.
    pub hash: u32,
    /// Track type hash (`BONE_TRANSLATION`, `BONE_ROTATION`, or `BONE_SCALE`).
    pub track: u32,
    /// Axis bitmask (bits 0..2 = X, Y, Z) + bit 7 (`0x80`) = additive delta.
    pub mask: u8,
    /// Flat buffer slot index for `[X, Y, Z]`, `None` when that axis bit is clear.
    pub slots: [Option<u16>; 3],
}

fn parse_bone_section(sys: &[u8], base: usize) -> Option<(Vec<SchemeBoneChannel>, usize)> {
    let n = u32le(sys, base)? as usize;
    if n == 0 {
        return Some((Vec::new(), 0));
    }
    let nf = u32le(sys, base + 0x10)? as usize;
    let no = u32le(sys, base + 0x20)? as usize;
    let nd = u32le(sys, base + 0x30)? as usize;
    if no != n || nd != n {
        return None;
    }
    let pk = ptr_off(u64le(sys, base + 0x08)?)?;
    let pi = ptr_off(u64le(sys, base + 0x18)?)?;
    let po = ptr_off(u64le(sys, base + 0x28)?)?;
    let pd = ptr_off(u64le(sys, base + 0x38)?)?;
    if pk + n * 8 > sys.len() || pi + nf * 2 > sys.len() || po + n * 2 > sys.len() || pd + n > sys.len() {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    let mut max_slot = 0usize;
    for i in 0..n {
        let hash = u32le(sys, pk + i * 8)?;
        let track = u32le(sys, pk + i * 8 + 4)?;
        let off = u16le(sys, po + i * 2)? as usize;
        let mask = sys[pd + i];
        let mut slots = [None; 3];
        let mut c = 0usize;
        for (ax, dst) in slots.iter_mut().enumerate() {
            if (mask & (1 << ax)) != 0 {
                if off + c >= nf {
                    return None;
                }
                let s = u16le(sys, pi + (off + c) * 2)?;
                max_slot = max_slot.max(s as usize + 1);
                *dst = Some(s);
                c += 1;
            }
        }
        out.push(SchemeBoneChannel { hash, track, mask, slots });
    }
    Some((out, max_slot))
}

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

/// One auxiliary scalar input entry in `ComputeScheme` section 3 (`+0x98`).
///
/// Human head schemes store 75–77 runtime scalar parameters here (track hash
/// `0x833288fb`, value tag `5`) driving character/injury/tweak blendshapes and
/// expression modulation weights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchemeAuxInput {
    /// Parameter name joaat hash.
    pub hash: u32,
    /// Track / channel kind hash (observed `0x833288fb`).
    pub track: u32,
    /// Flat input buffer slot index.
    pub slot: u16,
    /// Element kind byte (observed `5`).
    pub kind: u8,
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
    /// Section 2 (`+0x58`): input bone tracks (e.g. `CTRL_analog_*` on animal rigs).
    pub bone_inputs: Vec<SchemeBoneChannel>,
    /// Section 3 (`+0x98`): auxiliary runtime float inputs (e.g. character/injury/modulation).
    pub aux_inputs: Vec<SchemeAuxInput>,
    /// Output bone section (`+0x128`): driven facial bones (e.g. `FACIAL_*` on animal rigs).
    pub bone_outputs: Vec<SchemeBoneChannel>,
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
    // Parse input bone section (`+0x58`), auxiliary float section (`+0x98`),
    // and output bone section (`+0x128`).
    let (bone_inputs, bone_in_max) = parse_bone_section(sys, 0x58).unwrap_or_default();
    let (bone_outputs, _) = parse_bone_section(sys, 0x128).unwrap_or_default();
    let mut aux_inputs = Vec::new();
    let mut aux_max = 0usize;
    {
        let n_aux = u32le(sys, 0x98)? as usize;
        let n_slots = u32le(sys, 0xa8)? as usize;
        let n_kinds = u32le(sys, 0xb8)? as usize;
        if n_aux > 0 && n_aux == n_slots {
            if let (Some(pk), Some(pi)) = (u64le(sys, 0xa0).and_then(ptr_off), u64le(sys, 0xb0).and_then(ptr_off)) {
                let pd = u64le(sys, 0xc0).and_then(ptr_off);
                if pk + n_aux * 8 <= sys.len() && pi + n_aux * 2 <= sys.len() {
                    aux_inputs.reserve(n_aux);
                    for i in 0..n_aux {
                        let hash = u32le(sys, pk + i * 8)?;
                        let track = u32le(sys, pk + i * 8 + 4)?;
                        let slot = u16le(sys, pi + i * 2)?;
                        let kind = pd.filter(|_| i < n_kinds).and_then(|p| sys.get(p + i).copied()).unwrap_or(0);
                        aux_max = aux_max.max(slot as usize + 1);
                        aux_inputs.push(SchemeAuxInput { hash, track, slot, kind });
                    }
                }
            }
        }
    }
    // Account for additional input sections (+0x68 bone rot, +0xa8 aux, +0xd8).
    let mut total_inputs = max_slot.max(n_floats).max(bone_in_max).max(aux_max);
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
    Some(ComputeScheme { id, facial_inputs, bone_inputs, aux_inputs, bone_outputs, total_inputs })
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

    /// Unique, Blender-friendly (`<= 63` ASCII bytes) human-readable morph
    /// target names for each output (`0..formula.outputs`), derived directly
    /// from the paired [`ComputeScheme`] and [`Formula`] VM.
    ///
    /// Every name retains the `face_{i:03}` prefix (guaranteeing uniqueness,
    /// numeric ordering, and [`morph_index`] compatibility), followed by a
    /// signed anatomical suffix when the formula identifies its driving
    /// control(s):
    /// - Primary single-control keys (e.g. `face_039_jaw_open`,
    ///   `face_020_l_eyelid_close`, `face_036_jaw_open_half`)
    /// - Auxiliary runtime parameter keys from `ComputeScheme` section 3
    ///   (e.g. `face_104_aux_1e1e4aa9`)
    /// - Multi-control corrective combos (e.g.
    ///   `face_149_l_innerbrow_raise_x_l_outerbrow_raiser`)
    pub fn morph_names(&self) -> Vec<String> {
        // Map each input slot to its (control_name, axis, dim) or aux hash.
        let mut facial_slot: HashMap<usize, (String, usize, usize)> = HashMap::new();
        for inp in &self.scheme.facial_inputs {
            let base = crate::facecontrols::label(inp.hash);
            let dim = inp.slots.len();
            for (c, &slot) in inp.slots.iter().enumerate() {
                facial_slot.insert(slot as usize, (base.clone(), c, dim));
            }
        }
        let mut aux_slot: HashMap<usize, u32> = HashMap::new();
        for aux in &self.scheme.aux_inputs {
            aux_slot.insert(aux.slot as usize, aux.hash);
        }

        let n_in = self.formula.inputs.max(self.scheme.total_inputs);
        let n_out = self.formula.outputs;
        let zero = self.formula.eval(&vec![0.0; n_in]);

        // Single-input probes at +/-1.0 and +/-0.5 to detect direct primary
        // drivers, bipolar signs, and mid-range peaks (like half-open jaw).
        #[derive(Clone, Copy)]
        struct SingleHit {
            slot: usize,
            sign: f32,
            peak_half: bool,
            mag: f32,
        }
        let mut single_hits: Vec<Vec<SingleHit>> = vec![Vec::new(); n_out];
        let mut probe_buf = vec![0.0f32; n_in];
        for slot in 0..n_in {
            if !facial_slot.contains_key(&slot) && !aux_slot.contains_key(&slot) {
                continue;
            }
            for sign in [1.0f32, -1.0] {
                probe_buf[slot] = sign;
                let out_full = self.formula.eval(&probe_buf);
                probe_buf[slot] = sign * 0.5;
                let out_half = self.formula.eval(&probe_buf);
                probe_buf[slot] = 0.0;
                for oi in 0..n_out {
                    let df = (out_full[oi] - zero[oi]).abs();
                    let dh = (out_half[oi] - zero[oi]).abs();
                    if df > 0.01 || dh > 0.01 {
                        let peak_half = dh > df + 0.05 && df < 0.1;
                        single_hits[oi].push(SingleHit { slot, sign, peak_half, mag: df.max(dh) });
                    }
                }
            }
        }

        let deps = self.formula.output_input_deps();
        let mut out_names = Vec::with_capacity(n_out);

        for oi in 0..n_out {
            let prefix = control_name(oi);
            let f_hits: Vec<SingleHit> = single_hits[oi]
                .iter()
                .copied()
                .filter(|h| facial_slot.contains_key(&h.slot))
                .collect();
            let a_hits: Vec<SingleHit> = single_hits[oi]
                .iter()
                .copied()
                .filter(|h| aux_slot.contains_key(&h.slot))
                .collect();

            let suffix: Option<String> = if f_hits.len() == 1 {
                let h = f_hits[0];
                let (ref base, axis, dim) = facial_slot[&h.slot];
                Some(semantic_control_label(base, axis, dim, Some(h.sign), h.peak_half))
            } else if f_hits.len() == 2 && f_hits[0].slot == f_hits[1].slot {
                // Same single facial control fires on both + and - (symmetric)
                let h = if f_hits[0].mag >= f_hits[1].mag { f_hits[0] } else { f_hits[1] };
                let (ref base, axis, dim) = facial_slot[&h.slot];
                Some(semantic_control_label(base, axis, dim, None, h.peak_half))
            } else if !f_hits.is_empty() {
                // Multiple single facial controls individually drive this key
                let mut parts: Vec<String> = Vec::new();
                for h in &f_hits {
                    let (ref base, axis, dim) = facial_slot[&h.slot];
                    let lbl = semantic_control_label(base, axis, dim, Some(h.sign), h.peak_half);
                    if !parts.contains(&lbl) {
                        parts.push(lbl);
                    }
                }
                Some(join_combo_labels(&parts, true))
            } else if f_hits.is_empty() && a_hits.len() == 1 && deps[oi].iter().all(|s| !facial_slot.contains_key(s)) {
                // Pure single aux runtime parameter (e.g. character/injury/tweak)
                let h = a_hits[0];
                let hash = aux_slot[&h.slot];
                if h.sign < 0.0 {
                    Some(format!("aux_{hash:08x}_neg"))
                } else {
                    Some(format!("aux_{hash:08x}"))
                }
            } else {
                // Multi-control corrective / combo key: inspect facial deps first
                let f_deps: Vec<usize> = deps[oi]
                    .iter()
                    .copied()
                    .filter(|s| facial_slot.contains_key(s))
                    .collect();
                if !f_deps.is_empty() {
                    // For 2..=3 facial deps, probe sign combinations (and
                    // aux-gated combos if needed) to recover the exact polarity
                    // of each required driving control, dropping mask-only
                    // inhibitors (like `1 - jaw_open`) from the label.
                    let a_deps: Vec<usize> = deps[oi]
                        .iter()
                        .copied()
                        .filter(|s| aux_slot.contains_key(s))
                        .collect();
                    let signed = if f_deps.len() <= 3 {
                        probe_combo_signs(&self.formula, &zero, n_in, oi, &f_deps, &a_deps)
                    } else {
                        None
                    };
                    let parts: Vec<String> = if let Some(active) = signed {
                        active
                            .into_iter()
                            .map(|(s, sg)| {
                                let (ref base, axis, dim) = facial_slot[&s];
                                semantic_control_label(base, axis, dim, Some(sg), false)
                            })
                            .collect()
                    } else {
                        f_deps
                            .iter()
                            .map(|&s| {
                                let (ref base, axis, dim) = facial_slot[&s];
                                semantic_control_label(base, axis, dim, None, false)
                            })
                            .collect()
                    };
                    Some(join_combo_labels(&parts, false))
                } else {
                    let a_deps: Vec<u32> = deps[oi]
                        .iter()
                        .filter_map(|s| aux_slot.get(s).copied())
                        .collect();
                    if a_deps.len() == 1 {
                        Some(format!("aux_{:08x}", a_deps[0]))
                    } else if !a_deps.is_empty() {
                        Some(format!("aux_{:08x}_x_{}", a_deps[0], a_deps.len()))
                    } else {
                        None
                    }
                }
            };

            let full = match suffix {
                Some(suf) if !suf.is_empty() => format_morph_name(&prefix, &suf),
                _ => prefix,
            };
            out_names.push(full);
        }
        out_names
    }
}

/// Probe `2^k` sign combinations (`+1.0` / `-1.0`, falling back to `±0.5`, and
/// retrying with `aux_slots = 1.0` for aux-gated combos) for a small (`k <= 3`)
/// corrective combo. Returns only the `(slot, sign)` pairs that are actually
/// required to drive output `oi` (filtering out mask-only inhibitors that
/// remain active when zero).
fn probe_combo_signs(
    formula: &Formula,
    zero: &[f32],
    n_in: usize,
    oi: usize,
    slots: &[usize],
    aux_slots: &[usize],
) -> Option<Vec<(usize, f32)>> {
    let k = slots.len();
    if k == 0 || k > 3 {
        return None;
    }
    let mut buf = vec![0.0f32; n_in];
    let aux_modes: &[f32] = if aux_slots.is_empty() { &[0.0] } else { &[0.0, 1.0] };
    let mut best: Option<(f32, f32, f32, Vec<f32>)> = None; // (delta, scale, aux_val, signs)
    for &aux_val in aux_modes {
        for &a in aux_slots {
            buf[a] = aux_val;
        }
        let base_val = if aux_val == 0.0 { zero[oi] } else { formula.eval(&buf)[oi] };
        for scale in [1.0f32, 0.5] {
            for mask in 0..(1usize << k) {
                let mut signs = Vec::with_capacity(k);
                for (bit, &sl) in slots.iter().enumerate() {
                    let sg = if (mask & (1 << bit)) == 0 { 1.0 } else { -1.0 };
                    buf[sl] = sg * scale;
                    signs.push(sg);
                }
                let out = formula.eval(&buf);
                for &sl in slots {
                    buf[sl] = 0.0;
                }
                let d = (out[oi] - base_val).abs();
                if d > 0.01 && best.as_ref().is_none_or(|(bm, _, _, _)| d > *bm) {
                    best = Some((d, scale, aux_val, signs));
                }
            }
            if best.is_some() {
                break;
            }
        }
        for &a in aux_slots {
            buf[a] = 0.0;
        }
        if best.is_some() {
            break;
        }
    }
    let (best_d, scale, aux_val, signs) = best?;
    // Prune non-required mask/inhibitor inputs (e.g. `1 - jaw_open` staying at
    // full output when `jaw = 0.0`).
    for &a in aux_slots {
        buf[a] = aux_val;
    }
    let base_val = if aux_val == 0.0 { zero[oi] } else { formula.eval(&buf)[oi] };
    let mut required = vec![true; k];
    for drop_i in 0..k {
        for (j, (&sl, &sg)) in slots.iter().zip(&signs).enumerate() {
            buf[sl] = if j != drop_i && required[j] { sg * scale } else { 0.0 };
        }
        let d = (formula.eval(&buf)[oi] - base_val).abs();
        if d >= best_d * 0.5 {
            required[drop_i] = false;
        }
    }
    let mut active: Vec<(usize, f32)> = slots
        .iter()
        .zip(&signs)
        .enumerate()
        .filter(|(i, _)| required[*i])
        .map(|(_, (&sl, &sg))| (sl, sg))
        .collect();
    if active.is_empty() {
        active = slots.iter().copied().zip(signs).collect();
    }
    Some(active)
}

/// Convert a retail facial control name + axis + polarity into a concise,
/// anatomical morph suffix (stripping the redundant leading `"face_"` prefix).
fn semantic_control_label(base: &str, axis: usize, dim: usize, sign: Option<f32>, peak_half: bool) -> String {
    let stem = base.strip_prefix("face_").unwrap_or(base);
    let (side, body) = if let Some(rest) = stem.strip_prefix("l_") {
        ("l_", rest)
    } else if let Some(rest) = stem.strip_prefix("r_") {
        ("r_", rest)
    } else {
        ("", stem)
    };
    let core = match (body, axis, dim, sign) {
        ("innerbrow_raiserlowerer", _, _, Some(s)) => {
            if s > 0.0 { format!("{side}innerbrow_raise") } else { format!("{side}innerbrow_lower") }
        }
        ("mouth_suckpuff", _, _, Some(s)) => {
            if s > 0.0 { format!("{side}cheek_puff") } else { format!("{side}cheek_suck") }
        }
        ("eyelid", _, _, Some(s)) => {
            if s < 0.0 { format!("{side}eyelid_close") } else { format!("{side}eyelid_wide") }
        }
        ("eye", 0, 2, Some(s)) => {
            // +X moves left in character space (out for L eye, in for R eye)
            let dir = match (side, s > 0.0) {
                ("l_", true) | ("r_", false) => "out",
                _ => "in",
            };
            format!("{side}eye_look_{dir}")
        }
        ("eye", 1, 2, Some(s)) => {
            if s > 0.0 { format!("{side}eye_look_up") } else { format!("{side}eye_look_down") }
        }
        ("eye", 0, 2, None) => format!("{side}eye_look_lr"),
        ("eye", 1, 2, None) => format!("{side}eye_look_ud"),
        ("jaw", 0, 2, Some(s)) => {
            if s > 0.0 { "jaw_left".into() } else { "jaw_right".into() }
        }
        ("jaw", 1, 2, Some(s)) => {
            if s < 0.0 { "jaw_open".into() } else { "jaw_close".into() }
        }
        ("jaw", 0, 2, None) => "jaw_lr".into(),
        ("jaw", 1, 2, None) => "jaw_open_close".into(),
        ("jaw_forwardback", _, _, Some(s)) => {
            if s > 0.0 { "jaw_forward".into() } else { "jaw_back".into() }
        }
        ("mouth", 0, 2, Some(s)) => {
            if s > 0.0 { "mouth_left".into() } else { "mouth_right".into() }
        }
        ("mouth", 1, 2, Some(s)) => {
            if s > 0.0 { "mouth_up".into() } else { "mouth_down".into() }
        }
        ("mouth", 0, 2, None) => "mouth_lr".into(),
        ("mouth", 1, 2, None) => "mouth_ud".into(),
        ("nose_dilatorcompressor", _, _, Some(s)) => {
            if s > 0.0 { format!("{side}nose_dilate") } else { format!("{side}nose_compress") }
        }
        (b, _, _, Some(s)) if b.ends_with("_together_part") => {
            let p = b.trim_end_matches("_together_part");
            if s > 0.0 { format!("{side}{p}_together") } else { format!("{side}{p}_part") }
        }
        (b, _, _, Some(s)) if b.ends_with("_suckblow") => {
            let p = b.trim_end_matches("_suckblow");
            if s > 0.0 { format!("{side}{p}_blow") } else { format!("{side}{p}_suck") }
        }
        (_, a, d, _) if d > 1 => format!("{stem}_{a}"),
        _ => stem.to_string(),
    };
    if peak_half {
        format!("{core}_mid")
    } else {
        core
    }
}

/// Join multiple contributing control labels into a concise combo suffix.
/// Factors out a shared `l_`/`r_` side prefix when all controls belong to the
/// same side (e.g. `l_innerbrow_raise_x_outerbrow_raiser`) to save space.
fn join_combo_labels(parts: &[String], additive: bool) -> String {
    if parts.is_empty() {
        return String::new();
    }
    if parts.len() == 1 {
        return parts[0].clone();
    }
    let common_side = if parts.iter().all(|p| p.starts_with("l_")) {
        Some("l_")
    } else if parts.iter().all(|p| p.starts_with("r_")) {
        Some("r_")
    } else {
        None
    };
    let strip = |p: &String| -> String {
        if let Some(side) = common_side {
            p.strip_prefix(side).unwrap_or(p).to_string()
        } else {
            p.clone()
        }
    };
    let sep = if additive { "_or_" } else { "_x_" };
    let body = if parts.len() <= 2 {
        format!("{}{sep}{}", strip(&parts[0]), strip(&parts[1]))
    } else if parts.len() == 3 {
        format!("{}{sep}{}{sep}{}", strip(&parts[0]), strip(&parts[1]), strip(&parts[2]))
    } else {
        format!("{}{sep}{}_plus{}", strip(&parts[0]), strip(&parts[1]), parts.len() - 2)
    };
    match common_side {
        Some(side) => format!("{side}{body}"),
        None => body,
    }
}

/// Combine `face_{i:03}` with a suffix while keeping the total length `<= 63`
/// ASCII bytes so Blender's 63-byte `ShapeKey.name` limit never truncates it.
fn format_morph_name(prefix: &str, suffix: &str) -> String {
    const MAX_LEN: usize = 63;
    let full = format!("{prefix}_{suffix}");
    if full.len() <= MAX_LEN {
        return full;
    }
    // Shorten verbose anatomical stems before falling back to hard truncation.
    let short = suffix
        .replace("innerbrow", "ibrow")
        .replace("outerbrow", "obrow")
        .replace("lipcorner", "corner")
        .replace("lowerlipchin", "llipchin")
        .replace("upperlipchin", "ulipchin")
        .replace("lowerlip", "llip")
        .replace("upperlip", "ulip")
        .replace("nasolabial_crease", "nasolab")
        .replace("depressor", "depr")
        .replace("stretcher", "stretch")
        .replace("tightener", "tight")
        .replace("sharppuller", "shpull")
        .replace("raiserlowerer", "rslw")
        .replace("dilatorcompressor", "dilcmp")
        .replace("wrinkler", "wrink")
        .replace("together_part", "togprt")
        .replace("together", "tog")
        .replace("suckpuff", "skpf")
        .replace("suckblow", "skbl");
    let compact = format!("{prefix}_{short}");
    if compact.len() <= MAX_LEN {
        return compact;
    }
    let mut cut = MAX_LEN;
    while cut > prefix.len() + 1 && !compact.is_char_boundary(cut) {
        cut -= 1;
    }
    compact[..cut].trim_end_matches('_').to_string()
}

// ---------------------------------------------------------------------------
// Neural graph-MLP facial deformer (051c6b17.c88c1a0e, ComputeGraph op 0x2e)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MlpLoc {
    Input(usize),
    Const(usize),
    Work(usize),
    Output(usize),
}

impl MlpLoc {
    fn parse(handle: u32) -> Option<Self> {
        let byte_off = (handle >> 3) as usize;
        if byte_off % 2 != 0 {
            return None;
        }
        let elem = byte_off / 2;
        match handle & 7 {
            0 => Some(Self::Input(elem)),
            2 => Some(Self::Const(elem)),
            3 => Some(Self::Work(elem)),
            5 => Some(Self::Output(elem)),
            _ => None,
        }
    }

    fn check_read(self, count: usize, in_len: usize, const_len: usize, work_len: usize, out_len: usize) -> Option<()> {
        let end = match self {
            Self::Input(o) => o.checked_add(count)? <= in_len,
            Self::Const(o) => o.checked_add(count)? <= const_len,
            Self::Work(o) => o.checked_add(count)? <= work_len,
            Self::Output(o) => o.checked_add(count)? <= out_len,
        };
        end.then_some(())
    }

    fn check_write(self, count: usize, work_len: usize, out_len: usize) -> Option<()> {
        let ok = match self {
            Self::Work(o) => o.checked_add(count)? <= work_len,
            Self::Output(o) => o.checked_add(count)? <= out_len,
            Self::Input(_) | Self::Const(_) => false,
        };
        ok.then_some(())
    }
}

#[derive(Clone, Debug)]
enum MlpOp {
    Silu { dst: MlpLoc, src: MlpLoc, count: usize },
    Add { dst: MlpLoc, a: MlpLoc, b: MlpLoc, count: usize },
    Mul { dst: MlpLoc, a: MlpLoc, b: MlpLoc, count: usize },
    AddBroadcast { dst: MlpLoc, a: MlpLoc, b: MlpLoc, rows: usize, cols: usize },
    MatMul { dst: MlpLoc, a: MlpLoc, b: MlpLoc, m: usize, k: usize, n: usize },
    Concat { dst: MlpLoc, a: MlpLoc, b: MlpLoc, a_elems: usize, b_elems: usize },
    Gather { dst: MlpLoc, src: MlpLoc, indices: Vec<u32>, row_w: usize },
    Scatter { dst: MlpLoc, base: MlpLoc, indices: Vec<u32>, val: MlpLoc, dst_rows: usize, row_w: usize },
}

fn mlp_record_len(op: u8) -> Option<usize> {
    Some(match op {
        0x0a => 4,
        0x11 | 0x13 => 5,
        0x19 => 15,
        0x2e => 24,
        0x35 => 12,
        0x3c => 25,
        0x3d => 20,
        _ => return None,
    })
}

/// Decoded neural graph-MLP facial deformer (`051c6b17.c88c1a0e`).
///
/// Evaluates the 40-stage, 110-op FP16 hierarchical 11-region spatial graph-MLP
/// used on protagonist hero head variants (`5,154` vertices at LOD0, `1,287` at
/// LOD1), mapping facial rig controls directly to per-vertex xyz displacements.
#[derive(Clone, Debug)]
pub struct FaceMlp {
    /// Pairs the graph with its constants resource (`sys+0x48` / `consts+0x20`).
    pub id: u64,
    /// Number of scalar input slots read by the network (e.g. `158`).
    pub inputs: usize,
    /// Number of output vertices (`outputs / 3`, e.g. `5,154` LOD0 or `1,287` LOD1).
    pub vertices: usize,
    /// Scratch/work buffer size in `f32` elements.
    work_elems: usize,
    /// Pre-decoded FP16 constants graphics page as `f32`s (indexed by `byte_off / 2`).
    const_f32: Vec<f32>,
    ops: Vec<MlpOp>,
}

/// Paired [`ComputeScheme`] + [`FaceMlp`] neural facial deformer for one head.
#[derive(Clone, Debug)]
pub struct MlpSolver {
    pub scheme: ComputeScheme,
    pub mlp: FaceMlp,
}

impl MlpSolver {
    /// Pack clip `facialtranslation` controls into the neural MLP input buffer
    /// and evaluate per-vertex 3D xyz displacements (`[f32; 3]` per vertex).
    pub fn eval_controls(&self, controls: &HashMap<u32, [f32; 2]>) -> Vec<[f32; 3]> {
        let mut buf = vec![0.0f32; self.scheme.total_inputs.max(self.mlp.inputs)];
        for inp in &self.scheme.facial_inputs {
            if inp.track != crate::facecontrols::FACIAL_TRANSLATION {
                continue;
            }
            let Some(&vals) = controls.get(&inp.hash) else { continue };
            for (c, &slot) in inp.slots.iter().enumerate() {
                if let (Some(&v), Some(dst)) = (vals.get(c), buf.get_mut(slot as usize)) {
                    *dst = v;
                }
            }
        }
        self.mlp.eval(&buf[..self.mlp.inputs])
    }
}

/// Parse a neural graph-MLP `ComputeGraph` (starting with `op 0x2e`) together
/// with its `ComputeGraphConstants` graphics page.
pub fn parse_mlp(sys: &[u8], constants: &[u8]) -> Option<FaceMlp> {
    if sys.len() < 0xc0 || u64le(sys, 0x18)? != 0x5000_0060 {
        return None;
    }
    let n_bytes = u32le(sys, 0x10)? as usize;
    let end = (0x60 + n_bytes).min(sys.len());
    if end < 0xc0 || (u32le(sys, 0x60)? & 0xff) != 0x2e {
        return None;
    }
    let id = u64le(sys, 0x48)?;
    let work_bytes = u32le(sys, 0x34)? as usize;
    let in_bytes = u32le(sys, 0x38)? as usize;
    let out_bytes = u32le(sys, 0x40)? as usize;
    if in_bytes == 0 || in_bytes % 2 != 0 || out_bytes == 0 || out_bytes % 6 != 0 {
        return None;
    }
    let inputs = in_bytes / 2;
    let out_elems = out_bytes / 2;
    let vertices = out_elems / 3;
    let const_elems = constants.len() / 2;

    // First pass: decode op records and compute required work buffer length.
    let n_words = (end - 0x60) / 4;
    let mut words = Vec::with_capacity(n_words);
    for k in 0..n_words {
        words.push(u32le(sys, 0x60 + 4 * k)?);
    }

    let mut work_elems = work_bytes / 2;
    let mut raw_ops: Vec<(u8, &[u32])> = Vec::new();
    let mut i = 0usize;
    while i < words.len() {
        let op = (words[i] & 0xff) as u8;
        if op == 0 {
            break;
        }
        let len = mlp_record_len(op)?;
        if i + len > words.len() {
            return None;
        }
        raw_ops.push((op, &words[i..i + len]));
        i += len;
    }
    if raw_ops.is_empty() {
        return None;
    }

    let read_u32s = |handle: u32, count: usize| -> Option<Vec<u32>> {
        if (handle & 7) != 2 {
            return None;
        }
        let off = (handle >> 3) as usize;
        let bytes = constants.get(off..off.checked_add(count.checked_mul(4)?)?)?;
        Some(bytes.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect())
    };

    // Grow work_elems if any op references a slightly padded tail element (e.g. aligned Mul/Add).
    let bump_work = |loc: MlpLoc, cnt: usize, work_elems: &mut usize| -> Option<()> {
        if let MlpLoc::Work(o) = loc {
            *work_elems = (*work_elems).max(o.checked_add(cnt)?);
        }
        Some(())
    };

    // First scan to finalize work_elems, then build & bounds-check every MlpOp.
    for &(op, w) in &raw_ops {
        match op {
            0x0a => {
                let cnt = w[3] as usize;
                bump_work(MlpLoc::parse(w[1])?, cnt, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, cnt, &mut work_elems)?;
            }
            0x11 | 0x13 => {
                let cnt = w[4] as usize;
                bump_work(MlpLoc::parse(w[1])?, cnt, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, cnt, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[3])?, cnt, &mut work_elems)?;
            }
            0x19 => {
                let rows = (w[13] >> 16) as usize;
                let cols = w[14] as usize;
                let tot = rows.checked_mul(cols)?;
                bump_work(MlpLoc::parse(w[1])?, tot, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, tot, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[3])?, cols, &mut work_elems)?;
            }
            0x2e => {
                let (m, k, n) = (w[4] as usize, w[5] as usize, w[6] as usize);
                bump_work(MlpLoc::parse(w[1])?, m.checked_mul(n)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, m.checked_mul(k)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[3])?, k.checked_mul(n)?, &mut work_elems)?;
            }
            0x35 => {
                let (rw, r0, r1) = (w[9] as usize, w[10] as usize, w[11] as usize);
                let (ae, be) = (r0.checked_mul(rw)?, r1.checked_mul(rw)?);
                bump_work(MlpLoc::parse(w[1])?, ae.checked_add(be)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[6])?, ae, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[7])?, be, &mut work_elems)?;
            }
            0x3c => {
                let (sr, dr, rw) = (w[5] as usize, w[11] as usize, w[24] as usize);
                bump_work(MlpLoc::parse(w[1])?, dr.checked_mul(rw)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, sr.checked_mul(rw)?, &mut work_elems)?;
            }
            0x3d => {
                let (dr, rw, vt) = (w[6] as usize, w[7] as usize, w[18] as usize);
                bump_work(MlpLoc::parse(w[1])?, dr.checked_mul(rw)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[2])?, dr.checked_mul(rw)?, &mut work_elems)?;
                bump_work(MlpLoc::parse(w[4])?, vt, &mut work_elems)?;
            }
            _ => return None,
        }
    }

    // Cap scratch allocation defensively against corrupted headers.
    if work_elems > 4 * 1024 * 1024 {
        return None;
    }

    let mut ops = Vec::with_capacity(raw_ops.len());
    for &(op, w) in &raw_ops {
        match op {
            0x0a => {
                let (dst, src, count) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, w[3] as usize);
                dst.check_write(count, work_elems, out_elems)?;
                src.check_read(count, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Silu { dst, src, count });
            }
            0x11 => {
                let (dst, a, b, count) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, MlpLoc::parse(w[3])?, w[4] as usize);
                dst.check_write(count, work_elems, out_elems)?;
                a.check_read(count, inputs, const_elems, work_elems, out_elems)?;
                b.check_read(count, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Add { dst, a, b, count });
            }
            0x13 => {
                let (dst, a, b, count) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, MlpLoc::parse(w[3])?, w[4] as usize);
                dst.check_write(count, work_elems, out_elems)?;
                a.check_read(count, inputs, const_elems, work_elems, out_elems)?;
                b.check_read(count, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Mul { dst, a, b, count });
            }
            0x19 => {
                let (dst, a, b) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, MlpLoc::parse(w[3])?);
                let rows = (w[13] >> 16) as usize;
                let cols = w[14] as usize;
                let tot = rows.checked_mul(cols)?;
                if tot == 0 {
                    return None;
                }
                dst.check_write(tot, work_elems, out_elems)?;
                a.check_read(tot, inputs, const_elems, work_elems, out_elems)?;
                b.check_read(cols, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::AddBroadcast { dst, a, b, rows, cols });
            }
            0x2e => {
                let (dst, a, b) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, MlpLoc::parse(w[3])?);
                let (m, k, n) = (w[4] as usize, w[5] as usize, w[6] as usize);
                if m == 0 || k == 0 || n == 0 {
                    return None;
                }
                dst.check_write(m.checked_mul(n)?, work_elems, out_elems)?;
                a.check_read(m.checked_mul(k)?, inputs, const_elems, work_elems, out_elems)?;
                b.check_read(k.checked_mul(n)?, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::MatMul { dst, a, b, m, k, n });
            }
            0x35 => {
                let (dst, a, b) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[6])?, MlpLoc::parse(w[7])?);
                let (rw, r0, r1) = (w[9] as usize, w[10] as usize, w[11] as usize);
                let (a_elems, b_elems) = (r0.checked_mul(rw)?, r1.checked_mul(rw)?);
                dst.check_write(a_elems.checked_add(b_elems)?, work_elems, out_elems)?;
                a.check_read(a_elems, inputs, const_elems, work_elems, out_elems)?;
                b.check_read(b_elems, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Concat { dst, a, b, a_elems, b_elems });
            }
            0x3c => {
                let (dst, src) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?);
                let (src_rows, dst_rows, row_w) = (w[5] as usize, w[11] as usize, w[24] as usize);
                if row_w == 0 {
                    return None;
                }
                let indices = read_u32s(w[3], dst_rows)?;
                if indices.iter().any(|&idx| idx as usize >= src_rows) {
                    return None;
                }
                dst.check_write(dst_rows.checked_mul(row_w)?, work_elems, out_elems)?;
                src.check_read(src_rows.checked_mul(row_w)?, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Gather { dst, src, indices, row_w });
            }
            0x3d => {
                let (dst, base, val) = (MlpLoc::parse(w[1])?, MlpLoc::parse(w[2])?, MlpLoc::parse(w[4])?);
                let (dst_rows, row_w, val_tot) = (w[6] as usize, w[7] as usize, w[18] as usize);
                if row_w == 0 || val_tot % row_w != 0 {
                    return None;
                }
                let indices = read_u32s(w[3], val_tot)?;
                if indices.iter().any(|&idx| idx as usize >= dst_rows) {
                    return None;
                }
                let dst_elems = dst_rows.checked_mul(row_w)?;
                dst.check_write(dst_elems, work_elems, out_elems)?;
                base.check_read(dst_elems, inputs, const_elems, work_elems, out_elems)?;
                val.check_read(val_tot, inputs, const_elems, work_elems, out_elems)?;
                ops.push(MlpOp::Scatter { dst, base, indices, val, dst_rows, row_w });
            }
            _ => return None,
        }
    }

    let const_f32: Vec<f32> = constants
        .chunks_exact(2)
        .map(|c| crate::groom::f16(u16::from_le_bytes([c[0], c[1]])))
        .collect();

    Some(FaceMlp { id, inputs, vertices, work_elems, const_f32, ops })
}

impl FaceMlp {
    /// Evaluate the neural graph-MLP on a flat input slice (`inputs` floats)
    /// and return per-vertex 3D xyz displacements (`vertices` entries).
    pub fn eval(&self, inputs: &[f32]) -> Vec<[f32; 3]> {
        let mut inp = vec![0.0f32; self.inputs];
        let copy_n = inputs.len().min(self.inputs);
        inp[..copy_n].copy_from_slice(&inputs[..copy_n]);
        let mut work = vec![0.0f32; self.work_elems];
        let mut out = vec![0.0f32; self.vertices * 3];
        let mut tmp: Vec<f32> = Vec::new();

        fn read_slice<'a>(loc: MlpLoc, len: usize, inp: &'a [f32], c: &'a [f32], w: &'a [f32], o: &'a [f32]) -> &'a [f32] {
            match loc {
                MlpLoc::Input(off) => &inp[off..off + len],
                MlpLoc::Const(off) => &c[off..off + len],
                MlpLoc::Work(off) => &w[off..off + len],
                MlpLoc::Output(off) => &o[off..off + len],
            }
        }
        fn write_slice(loc: MlpLoc, src: &[f32], w: &mut [f32], o: &mut [f32]) {
            match loc {
                MlpLoc::Work(off) => w[off..off + src.len()].copy_from_slice(src),
                MlpLoc::Output(off) => o[off..off + src.len()].copy_from_slice(src),
                MlpLoc::Input(_) | MlpLoc::Const(_) => {}
            }
        }

        for op in &self.ops {
            match op {
                MlpOp::Silu { dst, src, count } => {
                    tmp.clear();
                    tmp.extend(
                        read_slice(*src, *count, &inp, &self.const_f32, &work, &out)
                            .iter()
                            .map(|&x| {
                                let xc = x.clamp(-20.0, 20.0);
                                x / (1.0 + (-xc).exp())
                            }),
                    );
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::Add { dst, a, b, count } => {
                    let sa = read_slice(*a, *count, &inp, &self.const_f32, &work, &out);
                    let sb = read_slice(*b, *count, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.extend(sa.iter().zip(sb.iter()).map(|(&x, &y)| x + y));
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::Mul { dst, a, b, count } => {
                    let sa = read_slice(*a, *count, &inp, &self.const_f32, &work, &out);
                    let sb = read_slice(*b, *count, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.extend(sa.iter().zip(sb.iter()).map(|(&x, &y)| x * y));
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::AddBroadcast { dst, a, b, rows, cols } => {
                    let sa = read_slice(*a, rows * cols, &inp, &self.const_f32, &work, &out);
                    let sb = read_slice(*b, *cols, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.reserve(rows * cols);
                    for row in sa.chunks_exact(*cols) {
                        for (&x, &y) in row.iter().zip(sb.iter()) {
                            tmp.push(x + y);
                        }
                    }
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::MatMul { dst, a, b, m, k, n } => {
                    let sa = read_slice(*a, m * k, &inp, &self.const_f32, &work, &out);
                    let sb = read_slice(*b, k * n, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.resize(m * n, 0.0);
                    for row in 0..*m {
                        let a_row = &sa[row * k..(row + 1) * k];
                        let c_row = &mut tmp[row * n..(row + 1) * n];
                        for (kk, &av) in a_row.iter().enumerate() {
                            if av == 0.0 {
                                continue;
                            }
                            let b_row = &sb[kk * n..(kk + 1) * n];
                            for (dst_v, &bv) in c_row.iter_mut().zip(b_row.iter()) {
                                *dst_v += av * bv;
                            }
                        }
                    }
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::Concat { dst, a, b, a_elems, b_elems } => {
                    let sa = read_slice(*a, *a_elems, &inp, &self.const_f32, &work, &out);
                    let sb = read_slice(*b, *b_elems, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.reserve(a_elems + b_elems);
                    tmp.extend_from_slice(sa);
                    tmp.extend_from_slice(sb);
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::Gather { dst, src, indices, row_w } => {
                    let max_src = indices.iter().map(|&i| i as usize + 1).max().unwrap_or(0) * row_w;
                    let ss = read_slice(*src, max_src, &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.reserve(indices.len() * row_w);
                    for &idx in indices {
                        let base = idx as usize * row_w;
                        tmp.extend_from_slice(&ss[base..base + row_w]);
                    }
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
                MlpOp::Scatter { dst, base, indices, val, dst_rows, row_w } => {
                    let sb = read_slice(*base, dst_rows * row_w, &inp, &self.const_f32, &work, &out);
                    let sv = read_slice(*val, indices.len(), &inp, &self.const_f32, &work, &out);
                    tmp.clear();
                    tmp.extend_from_slice(sb);
                    for (e, (&row_idx, &v)) in indices.iter().zip(sv.iter()).enumerate() {
                        let col = e % row_w;
                        tmp[row_idx as usize * row_w + col] = v;
                    }
                    write_slice(*dst, &tmp, &mut work, &mut out);
                }
            }
        }

        out.chunks_exact(3)
            .map(|c| {
                let f = |v: f32| if v.is_finite() { v } else { 0.0 };
                [f(c[0]), f(c[1]), f(c[2])]
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Animal facial expression ComputeGraph (ed4d1acbd96e7b60, op 0x5c -> 0x5a)
// ---------------------------------------------------------------------------

/// The id of a single-stream inline constants resource (used by animal `Op 0x5c`
/// graphs, where constants live directly in the system page at `+0x30` with byte
/// length at `+0x28`, rather than in a separate graphics page).
pub fn inline_constants_id(sys: &[u8]) -> Option<u64> {
    if sys.len() < 0x30 || u64le(sys, 0x10)? != 0 || u64le(sys, 0x18)? != 0x5000_0030 {
        return None;
    }
    let id = u64le(sys, 0x20)?;
    let len = u64le(sys, 0x28)? as usize;
    (id != 0 && len > 0 && 0x30 + len <= sys.len()).then_some(id)
}

/// Byte slice of an inline constants resource (`sys[0x30..0x30+len]`).
pub fn inline_constants_data(sys: &[u8]) -> Option<&[u8]> {
    inline_constants_id(sys)?;
    let len = u64le(sys, 0x28)? as usize;
    sys.get(0x30..0x30 + len)
}

/// Decoded 5-stage animal facial expression `ComputeGraph` (`op 0x5c` ->
/// `0x5b` -> `0x5f` -> `0x5d` -> `0x5a`).
///
/// Drives animal `FACIAL_*` bone translation (metres), rotation (Euler
/// degrees), and scale deltas from `FACIAL_TRANSLATION` controls and
/// `CTRL_analog_*` input bone tracks:
/// 1. `0x5c`: product of input subsets (single pass-through terms + multi-input
///    combo/corrective products).
/// 2. `0x5b`: gather term values into flat segment scratch buffer.
/// 3. `0x5f`: multiply each segment by an `f16` slope.
/// 4. `0x5d`: add an `f16` bias (for multi-segment piecewise-linear curves).
/// 5. `0x5a`: range-gated sum (`y` contributes when `lo <= y <= hi`, deduplicated
///    per term at shared knot boundaries) per output channel.
#[derive(Clone, Debug)]
pub struct AnimalFaceGraph {
    pub id: u64,
    pub inputs: usize,
    pub outputs: usize,
    /// Per term `i`: `(out_term_idx, input_indices)` for `0x5c` product.
    terms: Vec<(usize, Vec<usize>)>,
    /// Per output channel `c`: `(out_slot, seg_start, seg_count)`.
    channels: Vec<(usize, usize, usize)>,
    /// Per segment `k`: `(term_idx, slope, bias, lo, hi)`.
    segments: Vec<(usize, f32, f32, f32, f32)>,
}

impl AnimalFaceGraph {
    /// Evaluate the 5-stage graph over `inputs`, returning `self.outputs`
    /// scalar bone-channel outputs.
    pub fn eval(&self, inputs: &[f32]) -> Vec<f32> {
        let n_terms = self.terms.iter().map(|(o, _)| o + 1).max().unwrap_or(0);
        let mut tvals = vec![0.0f32; n_terms];
        for (out_idx, idxs) in &self.terms {
            if idxs.is_empty() {
                continue;
            }
            let mut p = 1.0f32;
            for &ii in idxs {
                p *= inputs.get(ii).copied().unwrap_or(0.0);
            }
            tvals[*out_idx] = p;
        }
        let mut out = vec![0.0f32; self.outputs];
        for &(out_slot, start, cnt) in &self.channels {
            let mut sum = 0.0f32;
            // Avoid double-counting a piecewise-linear curve when `y` lands
            // directly on a shared knot between two consecutive segments of
            // the same term.
            let mut last_hit_term: Option<usize> = None;
            for &(term, slope, bias, lo, hi) in self.segments.get(start..start + cnt).into_iter().flatten() {
                let x = tvals.get(term).copied().unwrap_or(0.0);
                let y = x * slope + bias;
                if y >= lo && y <= hi {
                    if last_hit_term == Some(term) && y != 0.0 {
                        continue;
                    }
                    sum += y;
                    last_hit_term = Some(term);
                }
            }
            if let Some(dst) = out.get_mut(out_slot) {
                *dst = if sum.is_finite() { sum } else { 0.0 };
            }
        }
        out
    }
}

/// Parse an animal `Op 0x5c` `ComputeGraph` (system page) paired with its
/// inline constants slice (`inline_constants_data`).
pub fn parse_animal_graph(sys: &[u8], constants: &[u8]) -> Option<AnimalFaceGraph> {
    if sys.len() < 0x100 || u64le(sys, 0x18)? != 0x5000_0060 {
        return None;
    }
    let op_bytes = u32le(sys, 0x10)? as usize;
    if op_bytes < 160 || 0x60 + op_bytes > sys.len() {
        return None;
    }
    let w = |i: usize| u32le(sys, 0x60 + 4 * i);
    // Expected 5-op chain: 0x5c (9), 0x5b (9), 0x5f (5), 0x5d (5), 0x5a (11), 0xff00 (1)
    if (w(0)? & 0xff) != 0x5c
        || (w(9)? & 0xff) != 0x5b
        || (w(18)? & 0xff) != 0x5f
        || (w(23)? & 0xff) != 0x5d
        || (w(28)? & 0xff) != 0x5a
    {
        return None;
    }
    let id = u64le(sys, 0x48)?;
    let n_terms = w(8)? as usize;
    let n_ch = w(17)? as usize;
    let n_seg = w(22)? as usize;
    if n_terms == 0 || n_ch == 0 || n_seg == 0 || w(27)? as usize != n_seg || w(38)? as usize != n_ch {
        return None;
    }
    let ru32 = |base: usize, i: usize| u32le(constants, base + 4 * i);
    let rf16 = |base: usize, i: usize| u16le(constants, base + 2 * i).map(crate::groom::f16);

    let o5c_out = const_off(w(2)?);
    let o5c_in = const_off(w(5)?);
    let o5c_off = const_off(w(6)?);
    let o5c_cnt = const_off(w(7)?);
    let mut terms = Vec::with_capacity(n_terms);
    let mut max_in = 0usize;
    for i in 0..n_terms {
        let out_idx = ru32(o5c_out, i)? as usize;
        let off = ru32(o5c_off, i)? as usize;
        let cnt = ru32(o5c_cnt, i)? as usize;
        let mut idxs = Vec::with_capacity(cnt);
        for k in 0..cnt {
            let ii = ru32(o5c_in, off + k)? as usize;
            max_in = max_in.max(ii + 1);
            idxs.push(ii);
        }
        terms.push((out_idx, idxs));
    }

    let o5b_idx = const_off(w(14)?);
    let o5f_slp = const_off(w(21)?);
    let o5d_bia = const_off(w(26)?);
    let o5a_out = const_off(w(30)?);
    let o5a_off = const_off(w(32)?);
    let o5a_lo = const_off(w(33)?);
    let o5a_hi = const_off(w(35)?);
    let o5a_cnt = const_off(w(37)?);

    let mut channels = Vec::with_capacity(n_ch);
    let mut max_out = 0usize;
    let mut used_seg = 0usize;
    for c in 0..n_ch {
        let out_slot = ru32(o5a_out, c)? as usize;
        let off = ru32(o5a_off, c)? as usize;
        let cnt = ru32(o5a_cnt, c)? as usize;
        max_out = max_out.max(out_slot + 1);
        used_seg = used_seg.max(off + cnt);
        channels.push((out_slot, off, cnt));
    }
    if used_seg > n_seg {
        return None;
    }
    let mut segments = Vec::with_capacity(used_seg);
    for k in 0..used_seg {
        let term = ru32(o5b_idx, k)? as usize;
        let slope = rf16(o5f_slp, k)?;
        let bias = rf16(o5d_bia, k)?;
        let lo = rf16(o5a_lo, k)?;
        let hi = rf16(o5a_hi, k)?;
        segments.push((term, slope, bias, lo, hi));
    }
    Some(AnimalFaceGraph { id, inputs: max_in, outputs: max_out, terms, channels, segments })
}

/// Complete facial-control-to-bone expression solver for an animal (`crm_*`):
/// pairs the species' [`ComputeScheme`] with its 5-stage [`AnimalFaceGraph`].
#[derive(Clone, Debug)]
pub struct AnimalFaceSolver {
    pub scheme: ComputeScheme,
    pub graph: AnimalFaceGraph,
}

impl AnimalFaceSolver {
    /// Evaluate driven bone channels from `FACIAL_TRANSLATION` controls and
    /// input bone deltas (`bone_hash -> (translation_delta_m, euler_xyz_deg)`).
    /// Returns `(bone_hash, track_hash, mask, [x, y, z])` for every output
    /// bone channel in `self.scheme.bone_outputs`.
    pub fn eval_bones(
        &self,
        controls: &HashMap<u32, [f32; 2]>,
        bone_inputs: &HashMap<u32, ([f32; 3], [f32; 3])>,
    ) -> Vec<(u32, u32, u8, [f32; 3])> {
        let len = self.graph.inputs.max(self.scheme.total_inputs);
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
        for b in &self.scheme.bone_inputs {
            let Some(&(dt, dr)) = bone_inputs.get(&b.hash) else { continue };
            let src = match b.track {
                crate::facecontrols::BONE_TRANSLATION => dt,
                crate::facecontrols::BONE_ROTATION => dr,
                _ => continue,
            };
            for (ax, slot) in b.slots.iter().enumerate() {
                if let Some(s) = slot {
                    if let Some(dst) = buf.get_mut(*s as usize) {
                        *dst = src[ax];
                    }
                }
            }
        }
        let raw = self.graph.eval(&buf);
        self.scheme
            .bone_outputs
            .iter()
            .map(|b| {
                let mut v = [0.0f32; 3];
                for (ax, slot) in b.slots.iter().enumerate() {
                    if let Some(s) = slot {
                        v[ax] = raw.get(*s as usize).copied().unwrap_or(0.0);
                    }
                }
                (b.hash, b.track, b.mask, v)
            })
            .collect()
    }

    /// `FACIAL_TRANSLATION` control hashes read by this animal solver.
    pub fn facial_control_hashes(&self) -> Vec<u32> {
        self.scheme
            .facial_inputs
            .iter()
            .filter(|i| i.track == crate::facecontrols::FACIAL_TRANSLATION)
            .map(|i| i.hash)
            .collect()
    }

    /// Input bone hashes (e.g. `CTRL_analog_*`) read by this animal solver.
    pub fn input_bone_hashes(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.scheme.bone_inputs.iter().map(|b| b.hash).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// Shared 437-input base human head `FaceNet` hashes (`FIELD_HEAD_NET` in
/// `051c6b17` PSOs) and their corresponding TOC 64-bit `asset_id`s + formula
/// scheme IDs (`157 -> 437`) for female (`head_f*`) and male (`head_m*`) base
/// heads (`5,154` verts LOD0, `1,287` verts LOD1).
const BASE_FEMALE_NET_LOD0: u32 = 0xb2dd_5c49;
const BASE_FEMALE_NET_LOD1: u32 = 0x4e31_c9e5;
const BASE_MALE_NET_LOD0: u32 = 0x264d_9057;
const BASE_MALE_NET_LOD1: u32 = 0x1a55_6ee2;

const BASE_FEMALE_AID_LOD0: u64 = 0xb2a7_a145_2715_bb91;
const BASE_FEMALE_AID_LOD1: u64 = 0x839d_3f5c_e168_df4d;
const BASE_MALE_AID_LOD0: u64 = 0x6937_777a_ae91_877d;
const BASE_MALE_AID_LOD1: u64 = 0x40fe_3bd8_5d7d_8c5b;

const BASE_FORMULA_LOD0: u32 = 0x52be_2943;
const BASE_FORMULA_LOD1: u32 = 0xd6dc_cab4;

/// One LOD entry of a `051c6b17` head expression pipeline PSO.
#[derive(Clone, Copy, Debug, Default)]
struct HeadPipelineLod {
    net: u32,
    pri: u32,
    sec: u32,
    mlp: u32,
}

/// LOD0 and optional LOD1 entries from a `051c6b17` head pipeline PSO indexed
/// by the head drawable's TOC 64-bit `asset_id`.
#[derive(Clone, Copy, Debug, Default)]
struct HeadPipeline {
    lod0: HeadPipelineLod,
    lod1: Option<HeadPipelineLod>,
}

impl HeadPipeline {
    fn for_lod(self, lod1: bool) -> HeadPipelineLod {
        if lod1 { self.lod1.unwrap_or(self.lod0) } else { self.lod0 }
    }
}

/// Result of resolving a generic-named head drawable's `051c6b17` pipeline PSO.
enum ResolvedHead {
    /// `FIELD_HEAD_NET` resolved to a ped-prefixed bespoke `<ped>_<head>`
    /// network that exists in the archive TOC.
    Bespoke {
        pipe: HeadPipeline,
        lod0_name: Option<String>,
        lod1_name: Option<String>,
    },
    /// Head uses (or falls back to) the shared 437-input female/male base
    /// `FaceNet` and matching `BASE_FORMULA_LOD0` / `BASE_FORMULA_LOD1` solver.
    Base {
        pipe: HeadPipeline,
        female: bool,
    },
}

struct SolverIndex {
    /// `joaat(<head_name>)` (or `<head_name>_lod1`) -> primary `5d3ccc68` `ComputeScheme.id`.
    head_to_scheme: HashMap<u32, u32>,
    /// `joaat(<head_name>)` -> secondary `e61e77fb` `ComputeScheme.id` (78-in `Formula`).
    head_to_secondary: HashMap<u32, u32>,
    /// `joaat(<head_name>)` -> neural graph-MLP `c88c1a0e` `ComputeScheme.id`.
    head_to_mlp: HashMap<u32, u32>,
    /// Head drawable TOC 64-bit `asset_id` -> its `051c6b17` LOD0/LOD1 pipeline.
    pso_by_aid: HashMap<u64, HeadPipeline>,
    /// Candidate ped model prefixes extracted from archive entry names (e.g. `cs_mandy`).
    packs_prefixes: Vec<String>,
    /// `ComputeScheme.id` hash -> `(scheme_off, formula_graph_off, consts_off)`.
    scheme_triples: HashMap<u32, (u64, u64, u64)>,
    /// `ComputeScheme.id` hash -> `(scheme_off, mlp_graph_off, consts_off)`.
    mlp_triples: HashMap<u32, (u64, u64, u64)>,
    /// Animal model TOC `asset_id` -> `ComputeScheme.id` hash (from `ed4d1acbd96e7b60` PSOs).
    animal_asset_to_scheme: HashMap<u64, u32>,
    /// Animal `ComputeScheme.id` hash -> `(scheme_off, op5c_graph_off, inline_consts_off)`.
    animal_triples: HashMap<u32, (u64, u64, u64)>,
}

/// Infer gender (`Some(true)` = female, `Some(false)` = male) from a generic
/// human ped head drawable name (`head_f*` / `*_head_f*` vs `head_m*` / `*_head_m*`).
fn base_head_gender(head_lo: &str) -> Option<bool> {
    let tail = head_lo
        .strip_prefix("head_")
        .or_else(|| head_lo.split_once("_head_").map(|(_, r)| r))?;
    let tail = tail.strip_prefix("base_").unwrap_or(tail);
    match tail.as_bytes().first().copied() {
        Some(b'f') => Some(true),
        Some(b'm') => Some(false),
        _ => None,
    }
}

/// Match a `051c6b17` `FIELD_HEAD_NET` `joaat` hash against `<prefix>_<head>`
/// (and `<prefix>_<head>_lod1`, with or without a trailing `_full`).
fn resolve_prefixed_head_net(
    prefixes: &[String],
    head_lo: &str,
    target_hash: u32,
    lod1: bool,
) -> Option<String> {
    if target_hash == 0 {
        return None;
    }
    let stem = head_lo.strip_suffix("_full");
    for p in prefixes {
        let cand = if lod1 { format!("{p}_{head_lo}_lod1") } else { format!("{p}_{head_lo}") };
        if crate::meta7a::joaat(&cand) == target_hash {
            return Some(cand);
        }
        if let Some(s) = stem {
            let cand2 = if lod1 { format!("{p}_{s}_lod1") } else { format!("{p}_{s}") };
            if crate::meta7a::joaat(&cand2) == target_hash {
                return Some(cand2);
            }
        }
    }
    None
}

/// Read recovered ped model names from `<work>/index/ped_model_names.json` when
/// that cache file already exists on disk (never triggering a slow `data.rpf`
/// scan). Cached by `(path, len, mtime)` so newly built caches are picked up.
fn cached_model_name_prefixes() -> Vec<String> {
    use std::sync::{Mutex, OnceLock};
    #[derive(serde::Deserialize)]
    struct CachedNames {
        #[serde(default)]
        names: HashMap<String, String>,
    }
    type Stamp = (std::path::PathBuf, u64, Option<std::time::SystemTime>);
    static CACHE: OnceLock<Mutex<Option<(Stamp, Vec<String>)>>> = OnceLock::new();
    let Some(work) = crate::names::work_dir() else { return Vec::new() };
    let path = work.join("index").join("ped_model_names.json");
    let Ok(meta) = std::fs::metadata(&path) else { return Vec::new() };
    let stamp: Stamp = (path.clone(), meta.len(), meta.modified().ok());
    let mut guard = match CACHE.get_or_init(Default::default).lock() {
        Ok(g) => g,
        Err(_) => return Vec::new(),
    };
    if let Some((ref s, ref v)) = *guard {
        if *s == stamp {
            return v.clone();
        }
    }
    let Ok(bytes) = std::fs::read(&path) else { return Vec::new() };
    let Ok(parsed) = serde_json::from_slice::<CachedNames>(&bytes) else { return Vec::new() };
    let mut out: Vec<String> = parsed.names.into_values().map(|s| s.to_ascii_lowercase()).collect();
    out.sort_unstable();
    out.dedup();
    *guard = Some((stamp, out.clone()));
    out
}

/// Collect candidate ped model prefixes from archive entry names (e.g.
/// `cs_mandy` from `cs_mandy_*` drawables or `<prefix>_head_*` names).
fn collect_packs_prefixes(entries: &[crate::scan::Entry]) -> Vec<String> {
    let mut set: std::collections::HashSet<String> = std::collections::HashSet::new();
    for e in entries {
        let Some(nm) = e.name.as_deref() else { continue };
        let lo = nm.to_ascii_lowercase();
        if let Some((prefix, _)) = lo.split_once("_head_") {
            if !prefix.is_empty() {
                set.insert(prefix.to_string());
            }
        }
        if ["cs_", "csb_", "hc_", "ig_", "mp_", "player_", "sc_", "u_", "s_"]
            .iter()
            .any(|p| lo.starts_with(p))
        {
            let words: Vec<&str> = lo.split('_').collect();
            for n in 2..=words.len().min(4) {
                set.insert(words[..n].join("_"));
            }
        }
    }
    let mut v: Vec<String> = set.into_iter().collect();
    v.sort_unstable();
    v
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

            // Reverse lookup: entry offset -> TOC 64-bit asset_id (used to map
            // `051c6b17` human head and `ed4d1acbd96e7b60` animal pipeline PSOs
            // to their drawable asset).
            let mut off_to_asset: HashMap<u64, u64> = HashMap::new();
            for (&aid, offs) in ids {
                for &o in offs {
                    off_to_asset.entry(o).or_insert(aid);
                }
            }

            let packs_prefixes = collect_packs_prefixes(&ix.entries);

            // 1. Scan small PSOs for human head (`051c6b17`) and animal (`d96e7b60`) pipelines.
            let mut head_to_scheme: HashMap<u32, u32> = HashMap::new();
            let mut head_to_secondary: HashMap<u32, u32> = HashMap::new();
            let mut head_to_mlp: HashMap<u32, u32> = HashMap::new();
            let mut pso_by_aid: HashMap<u64, HeadPipeline> = HashMap::new();
            let mut animal_asset_to_scheme: HashMap<u64, u32> = HashMap::new();
            for e in &ix.entries {
                if e.kind != crate::classify::Kind::Pso || e.usize > 4096 {
                    continue;
                }
                let Ok(raw) = crate::scan::read_entry(&a.path, e) else { continue };
                let Some(p) = crate::pso::parse(&raw) else { continue };
                if let Some(def) = p.structs.get(&PSO_HEAD_PIPELINE) {
                    let pso_aid = off_to_asset.get(&e.off).copied();
                    let mut lods: Vec<HeadPipelineLod> = Vec::new();
                    for off in p.meta().objects(PSO_HEAD_PIPELINE) {
                        let net = pso_field_u32(&p, def, off, FIELD_HEAD_NET).unwrap_or(0);
                        if net == 0 {
                            continue;
                        }
                        let scheme = pso_field_u32(&p, def, off, FIELD_PRIMARY_FORMULA).unwrap_or(0);
                        if scheme != 0 {
                            head_to_scheme.entry(net).or_insert(scheme);
                        }
                        let sec = pso_field_u32(&p, def, off, FIELD_SECONDARY_FORMULA).unwrap_or(0);
                        if sec != 0 {
                            head_to_secondary.entry(net).or_insert(sec);
                        }
                        let mlp = pso_field_u32(&p, def, off, FIELD_NEURAL_MLP).unwrap_or(0);
                        if mlp != 0 {
                            head_to_mlp.entry(net).or_insert(mlp);
                        }
                        lods.push(HeadPipelineLod { net, pri: scheme, sec, mlp });
                    }
                    if let (Some(aid), Some(&lod0)) = (pso_aid, lods.first()) {
                        pso_by_aid.entry(aid).or_insert(HeadPipeline {
                            lod0,
                            lod1: lods.get(1).copied(),
                        });
                    }
                }
                if let Some(def) = p.structs.get(&PSO_ANIMAL_PIPELINE) {
                    if let Some(&aid) = off_to_asset.get(&e.off) {
                        for off in p.meta().objects(PSO_ANIMAL_PIPELINE) {
                            let scheme = pso_field_u32(&p, def, off, FIELD_PRIMARY_FORMULA).unwrap_or(0);
                            if scheme != 0 {
                                animal_asset_to_scheme.entry(aid).or_insert(scheme);
                            }
                        }
                    }
                }
            }

            // 2. Index TOC asset_id groups holding (ComputeScheme, Formula|MLP|Op5c, Constants) triples.
            let mut scheme_triples: HashMap<u32, (u64, u64, u64)> = HashMap::new();
            let mut mlp_triples: HashMap<u32, (u64, u64, u64)> = HashMap::new();
            let mut animal_triples: HashMap<u32, (u64, u64, u64)> = HashMap::new();
            for offs in ids.values() {
                if offs.len() < 3 {
                    continue;
                }
                let mut scheme_hit: Option<(u32, u64)> = None;
                let mut formula_hit: Option<(u64, u64)> = None;
                let mut mlp_hit: Option<(u64, u64)> = None;
                let mut animal_hit: Option<(u64, u64)> = None;
                let mut consts: HashMap<u64, u64> = HashMap::new();
                let mut inline_consts: HashMap<u64, u64> = HashMap::new();
                for &o in offs {
                    let Some(e) = small.get(&o) else { continue };
                    let Ok(r) = crate::resource::Resource::load_sys(&a.path, e) else { continue };
                    if let Some(id) = constants_id(&r.sys) {
                        consts.insert(id, o);
                    } else if let Some(id) = inline_constants_id(&r.sys) {
                        inline_consts.insert(id, o);
                    } else if r.sys.len() >= 0x78 && u64le(&r.sys, 0x18) == Some(0x5000_0060) {
                        let op0 = (u32le(&r.sys, 0x60).unwrap_or(0) & 0xff) as u8;
                        if op0 == 0x4e {
                            if let Some(gid) = u64le(&r.sys, 0x48) {
                                formula_hit = Some((gid, o));
                            }
                        } else if op0 == 0x2e {
                            if let Some(gid) = u64le(&r.sys, 0x48) {
                                mlp_hit = Some((gid, o));
                            }
                        } else if op0 == 0x5c {
                            if let Some(gid) = u64le(&r.sys, 0x48) {
                                animal_hit = Some((gid, o));
                            }
                        }
                    } else if let Some(sc) = parse_scheme(&r.sys) {
                        scheme_hit = Some((sc.id, o));
                    }
                }
                if let Some((sid, so)) = scheme_hit {
                    if let Some((gid, fo)) = formula_hit {
                        if let Some(&co) = consts.get(&gid) {
                            scheme_triples.insert(sid, (so, fo, co));
                        }
                    }
                    if let Some((gid, mo)) = mlp_hit {
                        if let Some(&co) = consts.get(&gid) {
                            mlp_triples.insert(sid, (so, mo, co));
                        }
                    }
                    if let Some((gid, go)) = animal_hit {
                        if let Some(&co) = inline_consts.get(&gid) {
                            animal_triples.insert(sid, (so, go, co));
                        }
                    }
                }
            }

            Some(Arc::new(SolverIndex {
                head_to_scheme,
                head_to_secondary,
                head_to_mlp,
                pso_by_aid,
                packs_prefixes,
                scheme_triples,
                mlp_triples,
                animal_asset_to_scheme,
                animal_triples,
            }))
        })
        .clone()
}

/// Resolve a generic-named ped head drawable via its `051c6b17` PSO (stored
/// under `asset_id(head_name)`), ensuring `nets_for_head` and `solver_for_head`
/// always agree on bespoke vs shared-base networks.
fn resolve_head_pipeline(a: &crate::game::ArchiveInfo, head_name: &str) -> Option<ResolvedHead> {
    let idx = solver_index(a)?;
    let t = archive_tables(a)?;
    let ids = &t.0;
    let lo = head_name.to_ascii_lowercase();
    let pipe = idx
        .pso_by_aid
        .get(&crate::meta7a::asset_id(&lo))
        .or_else(|| lo.strip_suffix("_full").and_then(|s| idx.pso_by_aid.get(&crate::meta7a::asset_id(s))))
        .copied()?;

    // Class base heads point directly at the shared 437-input female/male base nets.
    if pipe.lod0.net == BASE_FEMALE_NET_LOD0
        || pipe.lod1.is_some_and(|l| l.net == BASE_FEMALE_NET_LOD1)
    {
        return Some(ResolvedHead::Base { pipe, female: true });
    }
    if pipe.lod0.net == BASE_MALE_NET_LOD0
        || pipe.lod1.is_some_and(|l| l.net == BASE_MALE_NET_LOD1)
    {
        return Some(ResolvedHead::Base { pipe, female: false });
    }

    // Try resolving bespoke `<ped_model>_<head_name>` networks from packs.rpf
    // prefixes first, then cached `ped_model_names.json` if present.
    let resolve_in = |prefixes: &[String]| -> (Option<String>, Option<String>) {
        let n0 = resolve_prefixed_head_net(prefixes, &lo, pipe.lod0.net, false)
            .filter(|n| ids.contains_key(&crate::meta7a::asset_id(n)));
        let n1 = pipe.lod1.and_then(|l| {
            resolve_prefixed_head_net(prefixes, &lo, l.net, true)
                .filter(|n| ids.contains_key(&crate::meta7a::asset_id(n)))
        });
        (n0, n1)
    };
    let (mut lod0_name, mut lod1_name) = resolve_in(&idx.packs_prefixes);
    if lod0_name.is_none() || (pipe.lod1.is_some() && lod1_name.is_none()) {
        let model_prefixes = cached_model_name_prefixes();
        if !model_prefixes.is_empty() {
            let (m0, m1) = resolve_in(&model_prefixes);
            if lod0_name.is_none() {
                lod0_name = m0;
            }
            if lod1_name.is_none() {
                lod1_name = m1;
            }
        }
    }
    if lod0_name.is_some() || lod1_name.is_some() {
        return Some(ResolvedHead::Bespoke { pipe, lod0_name, lod1_name });
    }

    // Generic-named NPC head with a `051c6b17` PSO whose ped prefix is not yet
    // in the name table: fall back to the shared 437-input female/male base net
    // paired with its matching 437-output formula.
    base_head_gender(&lo).map(|female| ResolvedHead::Base { pipe, female })
}

/// The facial expression bone solver for an animal model (`crm_*`, e.g.
/// `crm_bear_blackamerican_m_00` or any of its part drawables).
/// Looks up the model's `ed4d1acbd96e7b60` pipeline PSO (80 animal variants ->
/// 16 `Op 0x5c` species graphs), falling back to a direct `ComputeScheme` id
/// match by `joaat(model_name)`.
pub fn animal_solver_for(a: &crate::game::ArchiveInfo, model_name: &str) -> Option<std::sync::Arc<AnimalFaceSolver>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static SOLVERS: OnceLock<Mutex<HashMap<(String, u32), Option<Arc<AnimalFaceSolver>>>>> = OnceLock::new();
    let idx = solver_index(a)?;
    let t = archive_tables(a)?;
    let small = &t.1;
    let lo = model_name.to_ascii_lowercase();
    let root = crate::partskin::animal_root(&lo);
    let head0 = format!("{lo}_head_00");
    let root_head0 = root.as_deref().map(|r| format!("{r}_head_00"));
    let mut candidates = vec![lo.as_str(), head0.as_str()];
    if let Some(r) = root.as_deref() {
        if r != lo.as_str() {
            candidates.push(r);
        }
    }
    if let Some(rh) = root_head0.as_deref() {
        if rh != head0.as_str() {
            candidates.push(rh);
        }
    }
    let scheme_id = candidates
        .iter()
        .find_map(|c| {
            idx.animal_asset_to_scheme
                .get(&crate::meta7a::asset_id(c))
                .copied()
                .or_else(|| {
                    let h = crate::meta7a::joaat(c);
                    idx.animal_triples.contains_key(&h).then_some(h)
                })
        })?;
    let mut cache = SOLVERS.get_or_init(Default::default).lock().ok()?;
    cache
        .entry((a.id.clone(), scheme_id))
        .or_insert_with(|| {
            let &(so, go, co) = idx.animal_triples.get(&scheme_id)?;
            let sr = crate::resource::Resource::load_sys(&a.path, small.get(&so)?).ok()?;
            let gr = crate::resource::Resource::load_sys(&a.path, small.get(&go)?).ok()?;
            let cr = crate::resource::Resource::load_sys(&a.path, small.get(&co)?).ok()?;
            let scheme = parse_scheme(&sr.sys)?;
            let cdata = inline_constants_data(&cr.sys)?;
            let graph = parse_animal_graph(&gr.sys, cdata)?;
            Some(Arc::new(AnimalFaceSolver { scheme, graph }))
        })
        .clone()
}

fn load_formula_solver(a: &crate::game::ArchiveInfo, scheme_id: u32) -> Option<std::sync::Arc<FaceSolver>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static SOLVERS: OnceLock<Mutex<HashMap<(String, u32), Option<Arc<FaceSolver>>>>> = OnceLock::new();
    let idx = solver_index(a)?;
    let t = archive_tables(a)?;
    let small = &t.1;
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

/// The primary facial expression formula solver (`051c6b17.5d3ccc68`) for a ped
/// head drawable (LOD0 or LOD1).
pub fn solver_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<FaceSolver>> {
    let Some(idx) = solver_index(a) else {
        return nontoc_solver_for_head(a, head_name, lod1);
    };
    let lo = head_name.to_ascii_lowercase();
    let direct = if lod1 {
        idx.head_to_scheme
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| idx.head_to_scheme.get(&crate::meta7a::joaat(&lo)))
            .copied()
    } else {
        idx.head_to_scheme.get(&crate::meta7a::joaat(&lo)).copied()
    };
    let scheme_id = match direct {
        Some(id) => id,
        None => match resolve_head_pipeline(a, head_name)? {
            ResolvedHead::Bespoke { pipe, .. } => {
                let id = pipe.for_lod(lod1).pri;
                (id != 0).then_some(id)?
            }
            ResolvedHead::Base { .. } => {
                if lod1 { BASE_FORMULA_LOD1 } else { BASE_FORMULA_LOD0 }
            }
        },
    };
    load_formula_solver(a, scheme_id)
}

/// The secondary 78-input facial formula solver (`051c6b17.e61e77fb`, e.g.
/// `0x339174cf` 294-out / `0x45dc9969` 275-out) for a ped head drawable.
pub fn secondary_solver_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<FaceSolver>> {
    let Some(idx) = solver_index(a) else {
        return nontoc_secondary_solver_for_head(a, head_name, lod1);
    };
    let lo = head_name.to_ascii_lowercase();
    let direct = if lod1 {
        idx.head_to_secondary
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| idx.head_to_secondary.get(&crate::meta7a::joaat(&lo)))
            .copied()
    } else {
        idx.head_to_secondary.get(&crate::meta7a::joaat(&lo)).copied()
    };
    let scheme_id = match direct {
        Some(id) => id,
        None => {
            let pipe = match resolve_head_pipeline(a, head_name)? {
                ResolvedHead::Bespoke { pipe, .. } | ResolvedHead::Base { pipe, .. } => pipe,
            };
            let id = pipe.for_lod(lod1).sec;
            (id != 0).then_some(id)?
        }
    };
    load_formula_solver(a, scheme_id)
}

/// Load a neural graph-MLP facial deformer by its `ComputeScheme.id` hash
/// (`051c6b17.c88c1a0e`, e.g. `0x017fd0aa`, `0x9fd7fa79`, `0x8169507b`,
/// `0xacae8ce2`).
pub fn mlp_by_scheme_id(a: &crate::game::ArchiveInfo, scheme_id: u32) -> Option<std::sync::Arc<MlpSolver>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static MLPS: OnceLock<Mutex<HashMap<(String, u32), Option<Arc<MlpSolver>>>>> = OnceLock::new();
    let idx = solver_index(a)?;
    let t = archive_tables(a)?;
    let small = &t.1;
    let mut cache = MLPS.get_or_init(Default::default).lock().ok()?;
    cache
        .entry((a.id.clone(), scheme_id))
        .or_insert_with(|| {
            let &(so, mo, co) = idx.mlp_triples.get(&scheme_id)?;
            let sr = crate::resource::Resource::load_sys(&a.path, small.get(&so)?).ok()?;
            let mr = crate::resource::Resource::load_sys(&a.path, small.get(&mo)?).ok()?;
            let cr = crate::resource::Resource::load(&a.path, small.get(&co)?).ok()?;
            let scheme = parse_scheme(&sr.sys)?;
            let mlp = parse_mlp(&mr.sys, &cr.gfx)?;
            Some(Arc::new(MlpSolver { scheme, mlp }))
        })
        .clone()
}

/// The neural graph-MLP facial deformer (`051c6b17.c88c1a0e`) for a hero head
/// drawable (LOD0 or LOD1), when one is attached in its `051c6b17` PSO.
pub fn mlp_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<MlpSolver>> {
    let idx = solver_index(a)?;
    let lo = head_name.to_ascii_lowercase();
    let direct = if lod1 {
        idx.head_to_mlp
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| idx.head_to_mlp.get(&crate::meta7a::joaat(&lo)))
            .copied()
    } else {
        idx.head_to_mlp.get(&crate::meta7a::joaat(&lo)).copied()
    };
    let scheme_id = match direct {
        Some(id) => id,
        None => {
            let pipe = match resolve_head_pipeline(a, head_name)? {
                ResolvedHead::Bespoke { pipe, .. } | ResolvedHead::Base { pipe, .. } => pipe,
            };
            let id = pipe.for_lod(lod1).mlp;
            (id != 0).then_some(id)?
        }
    };
    mlp_by_scheme_id(a, scheme_id)
}

// ============================================================================
// Dynamic Non-TOC Fallback (Linux, macOS, and non-TOC Windows installs)
// ============================================================================
//
// When the archive TOC cannot be decrypted (`archive_tables(a)` is `None`),
// every `FaceNet`, `ComputeGraphConstants`, `ComputeScheme`, `Formula`, and
// `051c6b17` head-pipeline PSO is still stored as an unencrypted carved entry
// in the archive index. We discover and pair them dynamically by resource
// header + 64-bit graph/constants ID + monotonic archive order + `051c6b17`
// reference counts, caching the small catalog under `<work>/index/` so repeat
// runs load in milliseconds. Zero retail file IDs, hashes, or character names
// are hardcoded.

const NONTOC_CATALOG_VERSION: u32 = 1;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct NonTocNet {
    idx: usize,
    off: u64,
    const_off: u64,
    inputs: usize,
    vertices: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct NonTocSchemeTriple {
    scheme_id: u32,
    scheme_off: u64,
    formula_off: u64,
    const_off: u64,
    outputs: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct NonTocCatalog {
    version: u32,
    archive_size: u64,
    archive_mtime: u64,
    nets: Vec<NonTocNet>,
    triples: Vec<NonTocSchemeTriple>,
    head_to_scheme: HashMap<u32, u32>,
    head_to_secondary: HashMap<u32, u32>,
    lod0_scheme_refs: HashMap<u32, u32>,
    lod1_scheme_refs: HashMap<u32, u32>,
}

struct NonTocArchive {
    catalog: NonTocCatalog,
    small: Small,
}

#[derive(Clone, Copy, Debug)]
struct ScannedScheme {
    idx: usize,
    off: u64,
    id: u32,
    total_inputs: usize,
}

#[derive(Clone, Copy, Debug)]
struct ScannedFormula {
    idx: usize,
    off: u64,
    const_off: u64,
    n_in: usize,
    outputs: usize,
}

/// Pair human formula `ComputeScheme` entries with `(Formula, Constants)` entries
/// in monotonic archive order without needing TOC file IDs.
///
/// Both lists must be sorted ascending by archive entry index (`idx`). When the
/// two lists have equal length they pair 1-to-1; otherwise a monotone dynamic
/// program maximizes matched pairs while preferring exact `total_inputs == n_in`
/// matches and tight clustering around the median block stride `(scheme.idx - formula.idx)`.
fn pair_nontoc_schemes_and_formulas(
    schemes: &[ScannedScheme],
    formulas: &[ScannedFormula],
) -> Vec<NonTocSchemeTriple> {
    let n = schemes.len();
    let m = formulas.len();
    if n == 0 || m == 0 {
        return Vec::new();
    }
    if n == m {
        return schemes
            .iter()
            .zip(formulas.iter())
            .map(|(s, f)| NonTocSchemeTriple {
                scheme_id: s.id,
                scheme_off: s.off,
                formula_off: f.off,
                const_off: f.const_off,
                outputs: f.outputs,
            })
            .collect();
    }

    // Estimate the archive block stride between schemes and formulas from exact
    // input-count matches (or coarse proportional index differences as fallback).
    let mut deltas: Vec<i64> = Vec::new();
    for s in schemes {
        for f in formulas {
            if s.total_inputs == f.n_in {
                deltas.push(s.idx as i64 - f.idx as i64);
            }
        }
    }
    if deltas.is_empty() {
        for (i, s) in schemes.iter().enumerate() {
            let j = (i * m) / n;
            deltas.push(s.idx as i64 - formulas[j].idx as i64);
        }
    }
    deltas.sort_unstable();
    let median_delta = deltas[deltas.len() / 2];

    // Monotone DP: dp[i][j] = best score aligning schemes[0..i] with formulas[0..j].
    // Base reward per matched pair dominates so we always achieve max cardinality;
    // input-count agreement and stride proximity break ties cleanly.
    let stride_cols = m + 1;
    let mut dp = vec![i64::MIN / 4; (n + 1) * stride_cols];
    let mut choice = vec![0u8; (n + 1) * stride_cols]; // 1 = skip scheme, 2 = skip formula, 3 = match
    for i in 0..=n {
        dp[i * stride_cols] = 0;
    }
    for j in 0..=m {
        dp[j] = 0;
    }
    for i in 1..=n {
        let s = schemes[i - 1];
        for j in 1..=m {
            let f = formulas[j - 1];
            let mut best = dp[(i - 1) * stride_cols + j];
            let mut act = 1u8;
            let skip_f = dp[i * stride_cols + (j - 1)];
            if skip_f > best {
                best = skip_f;
                act = 2;
            }
            let diff = ((s.idx as i64 - f.idx as i64) - median_delta).abs().min(100_000);
            let in_bonus = if s.total_inputs == f.n_in { 5_000 } else { 0 };
            let pair_score = 1_000_000 + in_bonus - diff * 10;
            let matched = dp[(i - 1) * stride_cols + (j - 1)] + pair_score;
            if matched > best {
                best = matched;
                act = 3;
            }
            dp[i * stride_cols + j] = best;
            choice[i * stride_cols + j] = act;
        }
    }

    let mut out = Vec::with_capacity(n.min(m));
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        match choice[i * stride_cols + j] {
            3 => {
                let s = schemes[i - 1];
                let f = formulas[j - 1];
                out.push(NonTocSchemeTriple {
                    scheme_id: s.id,
                    scheme_off: s.off,
                    formula_off: f.off,
                    const_off: f.const_off,
                    outputs: f.outputs,
                });
                i -= 1;
                j -= 1;
            }
            1 => i -= 1,
            _ => j -= 1,
        }
    }
    out.reverse();
    out
}

/// Select the canonical shared human formula triple from a `NonTocCatalog`
/// dynamically (highest `051c6b17` reference count among triples whose output
/// count matches at least one discovered `FaceNet`).
fn nontoc_canonical_base_triple(cat: &NonTocCatalog, lod1: bool) -> Option<&NonTocSchemeTriple> {
    let refs = if lod1 && !cat.lod1_scheme_refs.is_empty() {
        &cat.lod1_scheme_refs
    } else {
        &cat.lod0_scheme_refs
    };
    cat.triples
        .iter()
        .filter(|t| cat.nets.iter().any(|n| n.inputs == t.outputs))
        .max_by_key(|t| {
            let r = refs.get(&t.scheme_id).copied().unwrap_or(0);
            let r_any = cat.lod0_scheme_refs.get(&t.scheme_id).copied().unwrap_or(0)
                + cat.lod1_scheme_refs.get(&t.scheme_id).copied().unwrap_or(0);
            (r, r_any, t.outputs)
        })
}

/// Select one representative `(graph_off, const_off)` per distinct vertex count
/// from `cat.nets` matching `want_inputs`, sorted ascending by `vertices`.
fn nontoc_select_nets_for_inputs(cat: &NonTocCatalog, want_inputs: usize) -> Vec<(u64, u64)> {
    let mut by_verts: std::collections::BTreeMap<usize, (u64, u64)> = std::collections::BTreeMap::new();
    for n in &cat.nets {
        if n.inputs == want_inputs {
            by_verts.entry(n.vertices).or_insert((n.off, n.const_off));
        }
    }
    by_verts.into_values().collect()
}

/// Resolve the target `(scheme_id, net_inputs)` for a head drawable using only
/// the dynamic non-TOC catalog.
///
/// Matches direct `051c6b17` `head_to_scheme` entries (hero/story heads with
/// their own stream-8 vertex map) and canonical class base heads (`*_base_*`,
/// used by [`base_head_template`] and [`base_solver_for_head`]). Generic NPC
/// heads return `None` here so `export.rs` falls through to
/// [`base_head_morph_targets`] `(UV0, UV2)` transfer, which works uniformly
/// whether or not the NPC head carries a stream-8 vertex map.
fn nontoc_resolve_head(cat: &NonTocCatalog, head_name: &str, lod1: bool) -> Option<(u32, usize)> {
    let lo = head_name.to_ascii_lowercase();
    let direct_id = if lod1 {
        cat.head_to_scheme
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| cat.head_to_scheme.get(&crate::meta7a::joaat(&lo)))
            .copied()
    } else {
        cat.head_to_scheme.get(&crate::meta7a::joaat(&lo)).copied()
    };
    if let Some(sid) = direct_id {
        if let Some(t) = cat.triples.iter().find(|t| t.scheme_id == sid) {
            return Some((t.scheme_id, t.outputs));
        }
    }
    if lo.contains("_base_") && base_head_face_gender(head_name).is_some() {
        if let Some(t) = nontoc_canonical_base_triple(cat, lod1) {
            return Some((t.scheme_id, t.outputs));
        }
    }
    None
}

fn scan_nontoc_catalog(a: &crate::game::ArchiveInfo, ix: &crate::scan::ArchiveIndex) -> NonTocCatalog {
    use rayon::prelude::*;
    use std::collections::HashSet;

    // 1. Scan small `051c6b17` head pipeline PSOs (all unencrypted, ~300 entries).
    let mut head_to_scheme: HashMap<u32, u32> = HashMap::new();
    let mut head_to_secondary: HashMap<u32, u32> = HashMap::new();
    let mut mlp_scheme_ids: HashSet<u32> = HashSet::new();
    let mut lod0_scheme_refs: HashMap<u32, u32> = HashMap::new();
    let mut lod1_scheme_refs: HashMap<u32, u32> = HashMap::new();
    for e in &ix.entries {
        if e.kind != crate::classify::Kind::Pso || e.usize > 4096 {
            continue;
        }
        let Ok(raw) = crate::scan::read_entry(&a.path, e) else { continue };
        let Some(p) = crate::pso::parse(&raw) else { continue };
        let Some(def) = p.structs.get(&PSO_HEAD_PIPELINE) else { continue };
        let mut lod_idx = 0usize;
        for off in p.meta().objects(PSO_HEAD_PIPELINE) {
            let net = pso_field_u32(&p, def, off, FIELD_HEAD_NET).unwrap_or(0);
            let pri = pso_field_u32(&p, def, off, FIELD_PRIMARY_FORMULA).unwrap_or(0);
            let sec = pso_field_u32(&p, def, off, FIELD_SECONDARY_FORMULA).unwrap_or(0);
            let mlp = pso_field_u32(&p, def, off, FIELD_NEURAL_MLP).unwrap_or(0);
            if net != 0 {
                if pri != 0 {
                    head_to_scheme.entry(net).or_insert(pri);
                }
                if sec != 0 {
                    head_to_secondary.entry(net).or_insert(sec);
                }
            }
            if pri != 0 {
                if lod_idx == 0 {
                    *lod0_scheme_refs.entry(pri).or_default() += 1;
                } else {
                    *lod1_scheme_refs.entry(pri).or_default() += 1;
                }
            }
            if mlp != 0 {
                mlp_scheme_ids.insert(mlp);
            }
            lod_idx += 1;
        }
    }

    // 2. Parallel header scan of unnamed `RageObj` entries filtered by system-page size.
    enum Hit {
        Const(u64, u64),
        Net(usize, u64, u64, usize, usize),
        Formula(usize, u64, u64),
        Scheme(usize, u64, u32, usize, bool),
    }
    let hits: Vec<Hit> = ix
        .entries
        .par_iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            if e.name.is_some() || e.kind != crate::classify::Kind::RageObj {
                return None;
            }
            let sys_sz = e.streams.first().map(|s| s[2]).unwrap_or(0);
            let maybe_const = sys_sz == 176;
            let maybe_graph_or_scheme = e.streams.len() == 1 && (0x78..=65536).contains(&sys_sz);
            if !maybe_const && !maybe_graph_or_scheme {
                return None;
            }
            let r = crate::resource::Resource::load_sys(&a.path, e).ok()?;
            if maybe_const {
                if let Some(id) = constants_id(&r.sys) {
                    return Some(Hit::Const(id, e.off));
                }
            }
            if maybe_graph_or_scheme {
                if r.sys.len() >= 0x60 && u64le(&r.sys, 0x18) == Some(0x5000_0060) {
                    if let Some(g) = parse(&r.sys) {
                        return Some(Hit::Net(idx, e.off, g.id, g.inputs, g.vertices()));
                    } else if r.sys.len() >= 0x78 && (u32le(&r.sys, 0x60).unwrap_or(0) & 0xff) == 0x4e {
                        if let Some(gid) = u64le(&r.sys, 0x48) {
                            return Some(Hit::Formula(idx, e.off, gid));
                        }
                    }
                } else if let Some(sc) = parse_scheme(&r.sys) {
                    return Some(Hit::Scheme(idx, e.off, sc.id, sc.total_inputs, sc.bone_outputs.is_empty()));
                }
            }
            None
        })
        .collect();

    let mut consts: HashMap<u64, u64> = HashMap::new();
    let mut raw_nets: Vec<(usize, u64, u64, usize, usize)> = Vec::new();
    let mut raw_formulas: Vec<(usize, u64, u64)> = Vec::new();
    let mut raw_schemes: Vec<ScannedScheme> = Vec::new();
    for h in hits {
        match h {
            Hit::Const(id, off) => {
                consts.insert(id, off);
            }
            Hit::Net(idx, off, gid, inputs, vertices) => {
                raw_nets.push((idx, off, gid, inputs, vertices));
            }
            Hit::Formula(idx, off, gid) => {
                raw_formulas.push((idx, off, gid));
            }
            Hit::Scheme(idx, off, id, total_inputs, no_bone_out) => {
                if no_bone_out && !mlp_scheme_ids.contains(&id) {
                    raw_schemes.push(ScannedScheme { idx, off, id, total_inputs });
                }
            }
        }
    }
    raw_nets.sort_by_key(|x| x.0);
    raw_formulas.sort_by_key(|x| x.0);
    raw_schemes.sort_by_key(|x| x.idx);

    let nets: Vec<NonTocNet> = raw_nets
        .into_iter()
        .filter_map(|(idx, off, gid, inputs, vertices)| {
            let &const_off = consts.get(&gid)?;
            Some(NonTocNet { idx, off, const_off, inputs, vertices })
        })
        .collect();

    let by_off: HashMap<u64, &crate::scan::Entry> = ix.entries.iter().map(|e| (e.off, e)).collect();
    let scanned_formulas: Vec<ScannedFormula> = raw_formulas
        .into_iter()
        .filter_map(|(idx, foff, gid)| {
            let &coff = consts.get(&gid)?;
            let fr = crate::resource::Resource::load_sys(&a.path, *by_off.get(&foff)?).ok()?;
            let cr = crate::resource::Resource::load(&a.path, *by_off.get(&coff)?).ok()?;
            let prog_off = const_off(u32le(&fr.sys, 0x70)?);
            let n_in = u16le(&cr.gfx, prog_off)? as usize;
            let form = parse_formula(&fr.sys, &cr.gfx)?;
            Some(ScannedFormula { idx, off: foff, const_off: coff, n_in, outputs: form.outputs })
        })
        .collect();

    let triples = pair_nontoc_schemes_and_formulas(&raw_schemes, &scanned_formulas);

    NonTocCatalog {
        version: NONTOC_CATALOG_VERSION,
        archive_size: ix.size,
        archive_mtime: ix.mtime,
        nets,
        triples,
        head_to_scheme,
        head_to_secondary,
        lod0_scheme_refs,
        lod1_scheme_refs,
    }
}

fn nontoc_archive(a: &crate::game::ArchiveInfo) -> Option<std::sync::Arc<NonTocArchive>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(String, u64), Option<Arc<NonTocArchive>>>>> = OnceLock::new();
    let gen = crate::names::work_dir_gen();
    let mut guard = CACHE.get_or_init(Default::default).lock().ok()?;
    guard
        .entry((a.id.clone(), gen))
        .or_insert_with(|| {
            let game = crate::export::game_root(a);
            let work = crate::names::work_dir()?;
            let ws = crate::export::Workspace::new(game, work.clone());
            let ix = ws.load_index(a).ok()?;
            let cache_path = work
                .join("index")
                .join(format!("facegraph_nontoc_{}.json", crate::game::index_stem(&a.id)));
            let catalog = std::fs::read(&cache_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<NonTocCatalog>(&b).ok())
                .filter(|c| {
                    c.version == NONTOC_CATALOG_VERSION
                        && c.archive_size == ix.size
                        && c.archive_mtime == ix.mtime
                })
                .unwrap_or_else(|| {
                    let built = scan_nontoc_catalog(a, &ix);
                    if let Ok(bytes) = serde_json::to_vec(&built) {
                        let _ = crate::atomic::write(&cache_path, &bytes);
                    }
                    built
                });
            let small: Small = ix
                .entries
                .into_iter()
                .filter(|e| e.name.is_none() && e.kind == crate::classify::Kind::RageObj)
                .map(|e| (e.off, e))
                .collect();
            Some(Arc::new(NonTocArchive { catalog, small }))
        })
        .clone()
}

fn load_nontoc_net(a: &crate::game::ArchiveInfo, small: &Small, go: u64, co: u64) -> Option<std::sync::Arc<FaceNet>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static NETS: OnceLock<Mutex<HashMap<(String, u64), Option<Arc<FaceNet>>>>> = OnceLock::new();
    let mut cache = NETS.get_or_init(Default::default).lock().ok()?;
    cache
        .entry((a.id.clone(), go))
        .or_insert_with(|| {
            let ge = small.get(&go)?;
            let ce = small.get(&co)?;
            let gr = crate::resource::Resource::load_sys(&a.path, ge).ok()?;
            let g = parse(&gr.sys)?;
            let cr = crate::resource::Resource::load(&a.path, ce).ok()?;
            let b = basis(&g, &cr.gfx).ok()?;
            Some(Arc::new(FaceNet { graph: go, inputs: g.inputs, outputs: g.outputs, basis: b }))
        })
        .clone()
}

fn load_nontoc_solver(a: &crate::game::ArchiveInfo, small: &Small, t: &NonTocSchemeTriple) -> Option<std::sync::Arc<FaceSolver>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static SOLVERS: OnceLock<Mutex<HashMap<(String, u32), Option<Arc<FaceSolver>>>>> = OnceLock::new();
    let mut cache = SOLVERS.get_or_init(Default::default).lock().ok()?;
    cache
        .entry((a.id.clone(), t.scheme_id))
        .or_insert_with(|| {
            let sr = crate::resource::Resource::load_sys(&a.path, small.get(&t.scheme_off)?).ok()?;
            let fr = crate::resource::Resource::load_sys(&a.path, small.get(&t.formula_off)?).ok()?;
            let cr = crate::resource::Resource::load(&a.path, small.get(&t.const_off)?).ok()?;
            let scheme = parse_scheme(&sr.sys)?;
            let formula = parse_formula(&fr.sys, &cr.gfx)?;
            Some(Arc::new(FaceSolver { scheme, formula }))
        })
        .clone()
}

fn nontoc_nets_for_head(a: &crate::game::ArchiveInfo, head_name: &str) -> Vec<std::sync::Arc<FaceNet>> {
    let Some(nt) = nontoc_archive(a) else { return Vec::new() };
    let Some((_, want_inputs)) = nontoc_resolve_head(&nt.catalog, head_name, false) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (go, co) in nontoc_select_nets_for_inputs(&nt.catalog, want_inputs) {
        if let Some(net) = load_nontoc_net(a, &nt.small, go, co) {
            out.push(net);
        }
    }
    out
}

fn nontoc_solver_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<FaceSolver>> {
    let nt = nontoc_archive(a)?;
    let (sid, _) = nontoc_resolve_head(&nt.catalog, head_name, lod1)?;
    let triple = nt.catalog.triples.iter().find(|t| t.scheme_id == sid)?;
    load_nontoc_solver(a, &nt.small, triple)
}

fn nontoc_secondary_solver_for_head(a: &crate::game::ArchiveInfo, head_name: &str, lod1: bool) -> Option<std::sync::Arc<FaceSolver>> {
    let nt = nontoc_archive(a)?;
    let lo = head_name.to_ascii_lowercase();
    let sid = if lod1 {
        nt.catalog
            .head_to_secondary
            .get(&crate::meta7a::joaat(&format!("{lo}_lod1")))
            .or_else(|| nt.catalog.head_to_secondary.get(&crate::meta7a::joaat(&lo)))
            .copied()?
    } else {
        nt.catalog.head_to_secondary.get(&crate::meta7a::joaat(&lo)).copied()?
    };
    let triple = nt.catalog.triples.iter().find(|t| t.scheme_id == sid)?;
    load_nontoc_solver(a, &nt.small, triple)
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

    fn mlp_rec(out: &mut Vec<u32>, stage: u32, op: u8, fields: &[u32]) {
        let len = mlp_record_len(op).unwrap();
        out.push(stage << 8 | op as u32);
        let mut f = fields.to_vec();
        f.resize(len - 1, 0);
        out.extend(f);
    }

    fn build_test_mlp() -> (Vec<u8>, Vec<u8>) {
        // Constants layout (all 16-byte aligned byte offsets, encoded as (off << 3) | 2):
        //   0x00: W0 [2x3] fp16 = [[1, 0, 0], [0, 2, 0]] (row-major: 1,0,0, 0,2,0)
        //   0x10: bias_bcast [2x3] fp16 = [[0, 0, 1], [1, 0, 0]]
        //   0x20: scale_mul [2x3] fp16 = [[2, 2, 2], [2, 2, 2]]
        //   0x30: add_const [2x3] fp16 = [[0, 0, 0], [0, 0, 0.5]]
        //   0x40: gather_idx [2] u32 = [1, 0] (swap rows 0 and 1)
        //   0x50: scatter_base [2x3] fp16 = all zeros
        //   0x60: scatter_idx [6] u32 = [1, 1, 1, 0, 0, 0] (scatter row 0->1, row 1->0)
        //   0x80: zero_row [1x3] fp16 = [0, 0, 0]
        //   0x90: final_gather_idx [2] u32 = [0, 1] (pick zero row + scattered row 0)
        let mut c = vec![0u8; 0xa0];
        let put_f16 = |buf: &mut [u8], off: usize, vals: &[u16]| {
            for (i, &h) in vals.iter().enumerate() {
                buf[off + 2 * i..off + 2 * i + 2].copy_from_slice(&h.to_le_bytes());
            }
        };
        let put_u32 = |buf: &mut [u8], off: usize, vals: &[u32]| {
            for (i, &v) in vals.iter().enumerate() {
                buf[off + 4 * i..off + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
        };
        // fp16: 0.0=0x0000, 0.5=0x3800, 1.0=0x3c00, 2.0=0x4000
        put_f16(&mut c, 0x00, &[0x3c00, 0x0000, 0x0000, 0x0000, 0x4000, 0x0000]);
        put_f16(&mut c, 0x10, &[0x0000, 0x0000, 0x3c00, 0x3c00, 0x0000, 0x0000]);
        put_f16(&mut c, 0x20, &[0x4000; 6]);
        put_f16(&mut c, 0x30, &[0x0000, 0x0000, 0x0000, 0x0000, 0x0000, 0x3800]);
        put_u32(&mut c, 0x40, &[1, 0]);
        put_f16(&mut c, 0x50, &[0x0000; 6]);
        put_u32(&mut c, 0x60, &[1, 1, 1, 0, 0, 0]);
        put_f16(&mut c, 0x80, &[0x0000; 3]);
        put_u32(&mut c, 0x90, &[0, 1]);

        let hc = |off: u32| (off << 3) | 2;
        let hw = |off: u32| (off << 3) | 3;

        let mut ops = Vec::new();
        // Stage 0: MatMul(1, 2, 3) -> work[0x00] = [in0, 2*in1, 0]
        mlp_rec(&mut ops, 0, 0x2e, &[hw(0x00), 0, hc(0x00), 1, 2, 3, 2]);
        // Stage 1: AddBroadcast [2, 3] = bias_bcast + work[0x00] -> work[0x10]
        mlp_rec(&mut ops, 1, 0x19, &[hw(0x10), hc(0x10), hw(0x00), 0, 0, 0, 3, 0, 0, 0, 0, 0x1_0001, (2 << 16) | 1, 3]);
        // Stage 2: SiLU in-place on work[0x10] (6 elems)
        mlp_rec(&mut ops, 2, 0x0a, &[hw(0x10), hw(0x10), 6]);
        // Stage 3: Gather swap rows [1, 0] -> work[0x20]
        mlp_rec(&mut ops, 3, 0x3c, &[hw(0x20), hw(0x10), hc(0x40), 2, 2, 3, 0, 0, 0, 1, 2, 0, 0, 0, 0, 2, 2, 3, 0, 0, 0, 0, 6, 3]);
        // Stage 4: Mul by 2.0 -> work[0x20]
        mlp_rec(&mut ops, 4, 0x13, &[hw(0x20), hw(0x20), hc(0x20), 6]);
        // Stage 5: Add add_const -> work[0x20]
        mlp_rec(&mut ops, 5, 0x11, &[hw(0x20), hw(0x20), hc(0x30), 6]);
        // Stage 6: Scatter row 0->1, row 1->0 into work[0x30] (2x3)
        mlp_rec(&mut ops, 6, 0x3d, &[hw(0x30), hc(0x50), hc(0x60), hw(0x20), 2, 2, 3, 0, 0, 0, 2, 2, 3, 0, 0, 0, 0, 6, 6]);
        // Stage 7: Concat zero_row (1x3) + work[0x30] (2x3) -> work[0x40] (3x3)
        mlp_rec(&mut ops, 7, 0x35, &[hw(0x40), 2, 2, 3, 1, hc(0x80), hw(0x30), 3, 3, 1, 2]);
        // Stage 8: Final Gather [0, 1] -> output (handle 5, 2x3 = 2 vertices)
        mlp_rec(&mut ops, 8, 0x3c, &[5, hw(0x40), hc(0x90), 2, 3, 3, 0, 0, 0, 1, 2, 0, 0, 0, 0, 2, 2, 3, 0, 0, 0, 0, 6, 3]);
        ops.push(0xff00);

        let mut sys = vec![0u8; 0x60];
        sys[0x10..0x14].copy_from_slice(&((ops.len() * 4) as u32).to_le_bytes());
        sys[0x18..0x20].copy_from_slice(&0x5000_0060u64.to_le_bytes());
        sys[0x34..0x38].copy_from_slice(&0x80u32.to_le_bytes()); // work_bytes
        sys[0x38..0x3c].copy_from_slice(&4u32.to_le_bytes()); // 2 inputs * 2B
        sys[0x40..0x44].copy_from_slice(&12u32.to_le_bytes()); // 2 verts * 3 * 2B
        sys[0x48..0x50].copy_from_slice(&0xdead_beefu64.to_le_bytes());
        sys.extend(ops.iter().flat_map(|w| w.to_le_bytes()));
        (sys, c)
    }

    #[test]
    fn parse_and_eval_mlp_exercises_all_8_ops() {
        let (sys, c) = build_test_mlp();
        let mlp = parse_mlp(&sys, &c).unwrap();
        assert_eq!((mlp.id, mlp.inputs, mlp.vertices), (0xdead_beef, 2, 2));
        // Input [1.0, 0.5]:
        //   MatMul -> [1.0, 1.0, 0.0]
        //   AddBroadcast -> row0=[1, 1, 1], row1=[2, 1, 0]
        //   SiLU -> row0=[s1, s1, s1], row1=[s2, s1, 0]
        //   Gather [1,0] -> row0=[s2, s1, 0], row1=[s1, s1, s1]
        //   Mul 2 + Add [0,0,0; 0,0,0.5] -> row0=[2*s2, 2*s1, 0], row1=[2*s1, 2*s1, 2*s1+0.5]
        //   Scatter [1,0] swaps back -> row0=[2*s1, 2*s1, 2*s1+0.5], row1=[2*s2, 2*s1, 0]
        //   Concat zero + Gather [0, 1] -> vert0=[0,0,0], vert1=[2*s1, 2*s1, 2*s1+0.5]
        let silu = |x: f32| x / (1.0 + (-x).exp());
        let s1 = silu(1.0);
        let out = mlp.eval(&[1.0, 0.5]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], [0.0, 0.0, 0.0]);
        assert!((out[1][0] - 2.0 * s1).abs() < 1e-5);
        assert!((out[1][1] - 2.0 * s1).abs() < 1e-5);
        assert!((out[1][2] - (2.0 * s1 + 0.5)).abs() < 1e-5);
    }

    #[test]
    fn mlp_solver_packs_facial_controls_into_mlp_inputs() {
        let (sys, c) = build_test_mlp();
        let mlp = parse_mlp(&sys, &c).unwrap();
        let h_jaw = crate::meta7a::joaat("face_jaw");
        let sc = parse_scheme(&build_test_scheme(0x017f_d0aa, &[(h_jaw, 2)])).unwrap();
        let solver = MlpSolver { scheme: sc, mlp };
        let mut ctrls = HashMap::new();
        ctrls.insert(h_jaw, [1.0, 0.5]);
        let out = solver.eval_controls(&ctrls);
        let s1 = 1.0f32 / (1.0 + (-1.0f32).exp());
        assert_eq!(out[0], [0.0, 0.0, 0.0]);
        assert!((out[1][2] - (2.0 * s1 + 0.5)).abs() < 1e-5);
    }

    #[test]
    fn parse_mlp_rejects_non_mlp_graphs_and_oob_indices() {
        let (sys, mut c) = build_test_mlp();
        // Non-0x2e first op rejected
        let mut bad_sys = sys.clone();
        bad_sys[0x60] = 0x4e;
        assert!(parse_mlp(&bad_sys, &c).is_none());
        // Out-of-bounds Gather index rejected (src_rows == 2, index 5 invalid)
        c[0x40..0x44].copy_from_slice(&5u32.to_le_bytes());
        assert!(parse_mlp(&sys, &c).is_none());
    }

    #[test]
    #[ignore = "requires retail game archives via SIXNG_GAME and SIXNG_WORK env vars"]
    fn retail_protagonist_mlps_and_secondary_solvers_evaluate_cleanly() {
        let game = std::path::PathBuf::from(std::env::var("SIXNG_GAME").expect("set SIXNG_GAME"));
        let work = std::path::PathBuf::from(std::env::var("SIXNG_WORK").expect("set SIXNG_WORK"));
        crate::names::set_work_dir(&work);
        let archives = crate::game::discover(&game);
        let packs = archives
            .iter()
            .find(|a| a.path.file_name().and_then(|s| s.to_str()) == Some("packs.rpf"))
            .expect("packs.rpf archive");

        for (sid, expected_verts) in [
            (0x017f_d0aa, 5154usize),
            (0x9fd7_fa79, 1287),
            (0x8169_507b, 5154),
            (0xacae_8ce2, 1287),
        ] {
            let t0 = std::time::Instant::now();
            let solver = mlp_by_scheme_id(packs, sid).unwrap_or_else(|| panic!("MLP 0x{sid:08x} missing"));
            assert_eq!(solver.mlp.inputs, 158);
            assert_eq!(solver.mlp.vertices, expected_verts);
            let neutral = solver.mlp.eval(&vec![0.0; 158]);
            assert_eq!(neutral.len(), expected_verts);
            let rms = (neutral.iter().map(|v| v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sum::<f32>() / expected_verts as f32).sqrt();
            assert!(rms < 1e-4, "MLP 0x{sid:08x} neutral rms {rms}");
            let mut active = vec![0.0f32; 158];
            for idx in [14, 20, 29, 33, 36, 41, 42, 44] {
                active[idx] = 0.7;
            }
            let posed = solver.mlp.eval(&active);
            let max_d = posed
                .iter()
                .map(|v| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt())
                .fold(0.0f32, f32::max);
            assert!(max_d > 0.005 && max_d < 0.1, "MLP 0x{sid:08x} unexpected max displacement {max_d}");
            eprintln!("MLP 0x{sid:08x}: verts={expected_verts} neutral_rms={rms:.6}m posed_max={:.2}mm elapsed={:?}", max_d * 1000.0, t0.elapsed());
        }

        let sec = secondary_solver_for_head(packs, "player_story000_00_head_fr1_lat_000_m", false)
            .expect("secondary e61e77fb solver for player_story000_00");
        assert_eq!((sec.scheme.id, sec.formula.inputs, sec.formula.outputs), (0x3391_74cf, 78, 294));
        let sec2 = secondary_solver_for_head(packs, "player_story000_01_head_mr1_cau_000_m", false)
            .expect("secondary e61e77fb solver for player_story000_01");
        assert_eq!((sec2.scheme.id, sec2.formula.inputs, sec2.formula.outputs), (0x3391_74cf, 78, 294));
    }

    #[test]
    fn animal_face_graph_evaluates_5_stage_pipeline_and_piecewise_segments() {
        // Build a minimal 5-stage Op 0x5c -> 0x5b -> 0x5f -> 0x5d -> 0x5a graph:
        // Inputs: x0, x1, x2 (combo switch).
        // Terms (3):
        //   t[0] = x0
        //   t[1] = x1
        //   t[2] = x2 * x0 * x1  (combo product)
        // Outputs (2):
        //   out[0] = piecewise-linear curve on t[0] (2 segments: [0,0.5]->[0,1], [0.5,1]->[1,0]) + combo 2*t[2] in [0, 2]
        //   out[1] = two-sided curve on t[1] (neg slope +3 in [-3,0], pos slope -4 in [-4,0])
        let f16b = |v: f32| -> u16 {
            // Simple exact half encoder for test numbers (small integers & halves)
            let bits = v.to_bits();
            let sign = ((bits >> 16) & 0x8000) as u16;
            let exp = ((bits >> 23) & 0xff) as i32 - 127;
            let mant = bits & 0x7f_ffff;
            if v == 0.0 {
                return sign;
            }
            let hexp = (exp + 15) as u16;
            sign | (hexp << 10) | ((mant >> 13) as u16)
        };
        let mut cdata = Vec::new();
        let align16 = |buf: &mut Vec<u8>| {
            while buf.len() % 16 != 0 {
                buf.push(0);
            }
            ((buf.len() / 16) as u32) << 7 | 2
        };
        let push_u32s = |buf: &mut Vec<u8>, xs: &[u32]| {
            let h = align16(buf);
            for &x in xs {
                buf.extend_from_slice(&x.to_le_bytes());
            }
            h
        };
        let push_f16s = |buf: &mut Vec<u8>, xs: &[f32]| {
            let h = align16(buf);
            for &x in xs {
                buf.extend_from_slice(&f16b(x).to_le_bytes());
            }
            h
        };
        let h_5c_off = push_u32s(&mut cdata, &[0, 1, 2]);
        let h_5c_in = push_u32s(&mut cdata, &[0, 1, 2, 0, 1]);
        let h_5c_out = push_u32s(&mut cdata, &[0, 1, 2]);
        let h_5c_cnt = push_u32s(&mut cdata, &[1, 1, 3]);

        // 5 segments total: out[0] has segs 0..3, out[1] has segs 3..5
        let h_5b_idx = push_u32s(&mut cdata, &[0, 0, 2, 1, 1]);
        let h_5b_off = push_u32s(&mut cdata, &[0, 3]);
        let h_5b_cnt = push_u32s(&mut cdata, &[3, 2]);
        let h_5f_slp = push_f16s(&mut cdata, &[2.0, -2.0, 2.0, 3.0, -4.0]);
        let h_5d_bia = push_f16s(&mut cdata, &[0.0, 2.0, 0.0, 0.0, 0.0]);
        let h_5a_out = push_u32s(&mut cdata, &[0, 1]);
        let h_5a_lo = push_f16s(&mut cdata, &[0.0, 0.0, 0.0, -3.0, -4.0]);
        let h_5a_hi = push_f16s(&mut cdata, &[1.0, 1.0, 2.0, 0.0, 0.0]);

        let mut sys = vec![0u8; 0x100];
        sys[0x10..0x14].copy_from_slice(&160u32.to_le_bytes());
        sys[0x18..0x20].copy_from_slice(&0x5000_0060u64.to_le_bytes());
        sys[0x48..0x50].copy_from_slice(&0x1234_5678_9abc_def0u64.to_le_bytes());
        let ops: [u32; 40] = [
            0x5c, 0x3, h_5c_out, 0, 0x2, h_5c_in, h_5c_off, h_5c_cnt, 3,
            0x15b, 0xb03, h_5b_off, 0x3, h_5c_out, h_5b_idx, h_5b_off, h_5b_cnt, 2,
            0x25f, 0xb03, 0xb03, h_5f_slp, 5,
            0x35d, 0xb03, 0xb03, h_5d_bia, 5,
            0x45a, 0x5, h_5a_out, 0xb03, h_5b_off, h_5a_lo, h_5b_off, h_5a_hi, h_5b_off, h_5b_cnt, 2,
            0xff00,
        ];
        for (i, &w) in ops.iter().enumerate() {
            sys[0x60 + 4 * i..0x64 + 4 * i].copy_from_slice(&w.to_le_bytes());
        }

        let g = parse_animal_graph(&sys, &cdata).unwrap();
        assert_eq!((g.inputs, g.outputs), (3, 2));
        // x0 = 0.25 -> seg0 = 0.5, seg1 = 1.5 (out of [0,1]); x1 = -0.5 -> seg3 = -1.5, seg4 = +2.0 (out of [-4,0]); x2 = 0 -> combo = 0
        let r0 = g.eval(&[0.25, -0.5, 0.0]);
        assert!((r0[0] - 0.5).abs() < 1e-4 && (r0[1] + 1.5).abs() < 1e-4, "{r0:?}");
        // x0 = 0.5 (exact knot between seg0 and seg1!) -> must NOT double-count (1.0, not 2.0)
        // x1 = 0.5, x2 = 1.0 -> combo = 2 * (1.0 * 0.5 * 0.5) = 0.5 -> out[0] = 1.0 + 0.5 = 1.5; out[1] = -2.0
        let r1 = g.eval(&[0.5, 0.5, 1.0]);
        assert!((r1[0] - 1.5).abs() < 1e-4 && (r1[1] + 2.0).abs() < 1e-4, "{r1:?}");
        // x0 = 0.75 -> seg1 = 0.5
        let r2 = g.eval(&[0.75, 0.0, 0.0]);
        assert!((r2[0] - 0.5).abs() < 1e-4 && r2[1].abs() < 1e-5, "{r2:?}");
    }

    #[test]
    #[ignore = "requires retail game archives via SIXNG_GAME and SIXNG_WORK env vars"]
    fn retail_animal_expression_solvers() {
        let (Some(game), Some(work)) = (std::env::var_os("SIXNG_GAME"), std::env::var_os("SIXNG_WORK")) else { return };
        crate::names::set_work_dir(std::path::Path::new(&work));
        let ws = crate::export::Workspace::new(&game, &work);
        let a = ws.resolve("packs").unwrap();
        let idx = solver_index(&a).expect("solver_index");
        assert_eq!(idx.animal_triples.len(), 16);
        assert_eq!(idx.animal_asset_to_scheme.len(), 80);

        let ix = ws.load_index(&a).unwrap();
        let mut matched = 0usize;
        for e in &ix.entries {
            let Some(nm) = e.name.as_deref() else { continue };
            let aid = crate::meta7a::asset_id(&nm.to_ascii_lowercase());
            if idx.animal_asset_to_scheme.contains_key(&aid) {
                matched += 1;
            }
        }
        assert!(matched >= 80, "expected all 80 animal PSOs to match retail drawables, got {matched}");
    }

    #[test]
    fn resolves_prefixed_npc_head_net_hashes_and_base_gender() {
        let prefixes = vec!["cs_mandy".to_string(), "cs_other".to_string()];
        let h_lod0 = crate::meta7a::joaat("cs_mandy_head_fr1_cau_150_y_full");
        let h_lod1 = crate::meta7a::joaat("cs_mandy_head_fr1_cau_150_y_full_lod1");
        let h_stem = crate::meta7a::joaat("cs_other_head_mr1_cau_028_m");
        assert_eq!(
            resolve_prefixed_head_net(&prefixes, "head_fr1_cau_150_y_full", h_lod0, false).as_deref(),
            Some("cs_mandy_head_fr1_cau_150_y_full")
        );
        assert_eq!(
            resolve_prefixed_head_net(&prefixes, "head_fr1_cau_150_y_full", h_lod1, true).as_deref(),
            Some("cs_mandy_head_fr1_cau_150_y_full_lod1")
        );
        assert_eq!(
            resolve_prefixed_head_net(&prefixes, "head_mr1_cau_028_m_full", h_stem, false).as_deref(),
            Some("cs_other_head_mr1_cau_028_m")
        );
        assert_eq!(resolve_prefixed_head_net(&prefixes, "head_fr1_cau_150_y_full", 0, false), None);
        assert_eq!(resolve_prefixed_head_net(&prefixes, "head_fr1_cau_150_y_full", 0xdead_beef, false), None);

        assert_eq!(base_head_gender("head_fr1_cau_150_y_full"), Some(true));
        assert_eq!(base_head_gender("head_fb1_base_000_m_full"), Some(true));
        assert_eq!(base_head_gender("a_head_base_fr1_cau_000_m"), Some(true));
        assert_eq!(base_head_gender("head_mr1_afr_017_m_full"), Some(false));
        assert_eq!(base_head_gender("head_mk1_base_000_k_full"), Some(false));
        assert_eq!(base_head_gender("crm_bear_head_00"), None);
        assert_eq!(base_head_gender("hair_fr1_000_full"), None);
    }

    #[test]
    #[ignore = "requires retail game archives via SIXNG_GAME and SIXNG_WORK env vars"]
    fn retail_npc_and_base_head_shapekeys_and_solvers() {
        let (Some(game), Some(work)) = (std::env::var_os("SIXNG_GAME"), std::env::var_os("SIXNG_WORK")) else { return };
        crate::names::set_work_dir(std::path::Path::new(&work));
        let ws = crate::export::Workspace::new(&game, &work);
        let a = ws.resolve("packs").unwrap();

        // Generic-named cutscene NPC head (cs_mandy) resolves bespoke 445-in LOD0 + LOD1 nets and matching solver.
        let mandy_nets = nets_for_head(&a, "head_fr1_cau_150_y_full");
        assert_eq!(mandy_nets.len(), 2, "expected LOD1 + LOD0 FaceNets for head_fr1_cau_150_y_full");
        assert_eq!((mandy_nets[0].inputs, mandy_nets[0].vertices()), (445, 1287));
        assert_eq!((mandy_nets[1].inputs, mandy_nets[1].vertices()), (445, 5154));
        let mandy_s0 = solver_for_head(&a, "head_fr1_cau_150_y_full", false).expect("mandy LOD0 solver");
        let mandy_s1 = solver_for_head(&a, "head_fr1_cau_150_y_full", true).expect("mandy LOD1 solver");
        assert_eq!(mandy_s0.formula.outputs, mandy_nets[1].inputs);
        assert_eq!(mandy_s1.formula.outputs, mandy_nets[0].inputs);
        assert_eq!(mandy_s0.scheme.aux_inputs.len(), 75);
        let mandy_names = mandy_s0.morph_names();
        assert_eq!(mandy_names.len(), 445);
        assert_eq!(mandy_names.iter().collect::<std::collections::HashSet<_>>().len(), 445);
        assert!(mandy_names.iter().all(|n| n.len() <= 63));
        assert_eq!(mandy_names[0], "face_000_l_innerbrow_raise");
        assert_eq!(mandy_names[20], "face_020_l_eyelid_close");
        assert_eq!(mandy_names[36], "face_036_jaw_open_mid");
        assert_eq!(mandy_names[39], "face_039_jaw_open");
        assert_eq!(mandy_names[75], "face_075_l_lipcorner_sharppuller");
        assert_eq!(mandy_names[79], "face_079_l_lipcorner_puller");
        assert_eq!(mandy_names[88], "face_088_l_nose_wrinkler");
        assert_eq!(mandy_names[94], "face_094_neck_swallow_mid");

        // Class base female & male heads resolve shared 437-in nets and matching 437-out solver + MLP.
        for (nm, expected_mlp) in [("head_fr1_base_000_m_full", 0x017f_d0aa), ("head_mr1_base_000_m_full", 0x8169_507b)] {
            let nets = nets_for_head(&a, nm);
            assert_eq!(nets.len(), 2, "expected LOD1 + LOD0 base FaceNets for {nm}");
            assert_eq!((nets[0].inputs, nets[0].vertices()), (437, 1287));
            assert_eq!((nets[1].inputs, nets[1].vertices()), (437, 5154));
            let s0 = solver_for_head(&a, nm, false).unwrap_or_else(|| panic!("LOD0 solver for {nm}"));
            assert_eq!(s0.formula.outputs, 437);
            assert_eq!(s0.scheme.aux_inputs.len(), 77);
            let names = s0.morph_names();
            assert_eq!(names.len(), 437);
            assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), 437);
            assert!(names.iter().all(|n| n.len() <= 63));
            assert_eq!(names[39], "face_039_jaw_open");
            assert_eq!(names[104], "face_104_aux_4c888511");
            let mlp = mlp_for_head(&a, nm, false).unwrap_or_else(|| panic!("LOD0 MLP for {nm}"));
            assert_eq!(mlp.scheme.id, expected_mlp);
        }

        // Lightweight ambient crowd head without a 051c6b17 PSO keeps native lookup empty,
        // while base_head_morph_targets transfers the canonical base head's 437 named keys.
        assert!(nets_for_head(&a, "head_fr1_cau_000_m_full").is_empty());
        assert!(solver_for_head(&a, "head_fr1_cau_000_m_full", false).is_none());
        assert!(base_solver_for_head(&a, "head_fr1_cau_000_m_full", false).is_some());
        let ix = ws.load_index(&a).unwrap();
        for head in [
            "head_fr1_cau_000_m_full",
            "head_fb1_cau_002_y_full",
            "head_mr1_cau_000_m_full",
            "head_mo1_cau_000_m_full",
        ] {
            let e = ix
                .entries
                .iter()
                .filter(|e| e.rtype.as_deref() == Some("dr") && e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(head)))
                .max_by_key(|e| e.usize)
                .unwrap_or_else(|| panic!("missing drawable {head}"));
            let r = crate::resource::Resource::load(&a.path, e).unwrap();
            let bufs = crate::drawable::find_buffers(&r);
            let geoms = crate::drawable::find_geometries(&r, &bufs);
            let g = &geoms[0];
            let h = bufs[g.vertex_buffer].mesh_blob.as_ref().unwrap();
            let vb = &bufs[g.vertex_buffer];
            let vslice = &r.gfx[vb.gfx_off as usize..(vb.gfx_off + vb.bytes).min(r.gfx.len() as u64) as usize];
            let ib = &bufs[g.index_buffer];
            let islice = &r.gfx[ib.gfx_off as usize..(ib.gfx_off + ib.bytes).min(r.gfx.len() as u64) as usize];
            let m = crate::drawable::decode_mesh(vslice, h, islice);
            let morphs = base_head_morph_targets(&a, head, &m);
            assert!(morphs.len() > 400, "{head}: expected >400 transferred shape keys, got {}", morphs.len());
            assert!(morphs.iter().any(|(n, _)| n == "face_020_l_eyelid_close"), "{head}: missing blink key");
            assert!(morphs.iter().any(|(n, _)| n == "face_039_jaw_open"), "{head}: missing jaw_open key");
            assert!(morphs.iter().any(|(n, _)| n == "face_079_l_lipcorner_puller"), "{head}: missing smile key");
            assert!(morphs.iter().all(|(n, d)| n.len() <= 63 && d.len() == m.positions.len()));
        }
    }

    #[test]
    fn base_head_uv_transfer_maps_and_rejects_mismatched_meshes() {
        assert_eq!(base_head_face_gender("head_fr1_cau_000_m_full"), Some(true));
        assert_eq!(base_head_face_gender("head_fb1_cau_002_y_full"), Some(true));
        assert_eq!(base_head_face_gender("head_mo1_cau_000_m_full"), Some(false));
        assert_eq!(base_head_face_gender("head_fr1_cau_000_m_eyes_full"), None);
        assert_eq!(base_head_face_gender("head_mr1_cau_000_m_eyecap_full"), None);
        assert_eq!(base_head_face_gender("crm_bear_head_00"), None);

        let mk_mesh = |positions: Vec<[f32; 3]>, uv0: Vec<[f32; 2]>, uv2: Option<Vec<[f32; 2]>>| {
            let mut uvs = vec![(3u32, uv0)];
            if let Some(u2) = uv2 {
                uvs.push((14u32, u2));
            }
            crate::drawable::Mesh {
                positions,
                normals: None,
                tangents: None,
                uvs,
                colors: None,
                colors1: None,
                regions: None,
                indices: vec![0, 1, 2],
                flipped: 0,
                dropped: 0,
                rebuilt_normals: 0,
                axis_order: [0, 1, 2],
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                joint_format: None,
            }
        };
        // 4 base verts (2 share UV0/UV2 seam and are separated by position)
        let base_m = mk_mesh(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            vec![[0.1, 0.2], [0.1, 0.2], [0.5, 0.5], [0.8, 0.9]],
            Some(vec![[0.2, 0.3], [0.2, 0.3], [0.6, 0.6], [0.7, 0.8]]),
        );
        let lod = BaseHeadLod::from_mesh(&base_m, vec![Some(10), Some(20), Some(30), None]).unwrap();

        // Sculpted + reordered target mesh with slight offsets recovers exact graph ids
        let target_m = mk_mesh(
            vec![[0.01, 1.02, 0.0], [1.01, 0.02, 0.0], [-0.01, 0.01, 0.0], [0.0, 0.0, 1.01]],
            vec![[0.5, 0.5], [0.1, 0.2], [0.1, 0.2], [0.8, 0.9]],
            Some(vec![[0.6, 0.6], [0.2, 0.3], [0.2, 0.3], [0.7, 0.8]]),
        );
        assert_eq!(lod.transfer_vertex_map(&target_m), Some(vec![Some(30), Some(20), Some(10), None]));

        // Non-matching UVs are cleanly rejected
        let bad_uv = mk_mesh(
            vec![[0.0, 0.0, 0.0]; 4],
            vec![[0.99, 0.99]; 4],
            Some(vec![[0.99, 0.99]; 4]),
        );
        assert_eq!(lod.transfer_vertex_map(&bad_uv), None);

        // Non-matching vertex count (>15% diff) is cleanly rejected
        let bad_cnt = mk_mesh(vec![[0.0, 0.0, 0.0]; 2], vec![[0.1, 0.2]; 2], Some(vec![[0.2, 0.3]; 2]));
        assert_eq!(lod.transfer_vertex_map(&bad_cnt), None);
    }

    #[test]
    fn morph_names_derives_signed_primary_mid_combo_inhibitor_and_aux_labels() {
        assert_eq!(morph_index("face_042"), Some(42));
        assert_eq!(morph_index("face_042_r_lipcorner_depressor"), Some(42));
        assert_eq!(morph_index("FACE_039_jaw_open"), Some(39));
        assert_eq!(morph_index("face_abc"), None);
        assert_eq!(morph_index("pose_001"), None);

        assert!(morph_name_matches("face_039", "face_039_jaw_open"));
        assert!(morph_name_matches("face_039_jaw_open", "face_039"));
        assert!(morph_name_matches("FACE_039_JAW_OPEN", "face_039_jaw_open"));
        assert!(!morph_name_matches("face_038", "face_039_jaw_open"));
        assert!(!morph_name_matches("face_039_other", "face_039_jaw_open"));

        // Synthetic solver with 6 scalar inputs:
        //  0: face_l_innerbrow_raiserlowerer (bipolar)
        //  1: face_l_outerbrow_raiser
        //  2: face_jaw[0]
        //  3: face_jaw[1] (open < 0, close > 0)
        //  4: face_l_upperlip_pucker
        //  5: aux 0x1e1e4aa9
        // and 7 outputs:
        //  0: max(0, in0)                                 -> face_000_l_innerbrow_raise
        //  1: max(0, -in0)                                -> face_001_l_innerbrow_lower
        //  2: max(0, -in3)                                -> face_002_jaw_open
        //  3: max(0, 1 - abs((-in3)*2 - 1)) [mid peak]    -> face_003_jaw_open_mid
        //  4: max(0, in0) * max(0, in1)                   -> face_004_l_innerbrow_raise_x_outerbrow_raiser
        //  5: max(0, in1) * max(0, in4) * (1 - max(0,-in3)) (in3 is inhibitor only!)
        //                                                 -> face_005_l_outerbrow_raiser_x_upperlip_pucker
        //  6: max(0, in5)                                 -> face_006_aux_1e1e4aa9
        let scheme = ComputeScheme {
            id: 0x1234_5678,
            facial_inputs: vec![
                SchemeInput {
                    hash: crate::meta7a::joaat("face_l_innerbrow_raiserlowerer"),
                    track: crate::facecontrols::FACIAL_TRANSLATION,
                    slots: vec![0],
                },
                SchemeInput {
                    hash: crate::meta7a::joaat("face_l_outerbrow_raiser"),
                    track: crate::facecontrols::FACIAL_TRANSLATION,
                    slots: vec![1],
                },
                SchemeInput {
                    hash: crate::meta7a::joaat("face_jaw"),
                    track: crate::facecontrols::FACIAL_TRANSLATION,
                    slots: vec![2, 3],
                },
                SchemeInput {
                    hash: crate::meta7a::joaat("face_l_upperlip_pucker"),
                    track: crate::facecontrols::FACIAL_TRANSLATION,
                    slots: vec![4],
                },
            ],
            bone_inputs: Vec::new(),
            aux_inputs: vec![SchemeAuxInput {
                hash: 0x1e1e_4aa9,
                track: 0x8332_88fb,
                slot: 5,
                kind: 5,
            }],
            bone_outputs: Vec::new(),
            total_inputs: 6,
        };
        // Scratch layout: [in0..in5 (0..6), pad (6..8), f16_consts: 0.0(8), 1.0(9), 2.0(10), work 11..30]
        let formula = Formula {
            id: 1,
            inputs: 6,
            outputs: 7,
            f16_base: 8,
            f16_consts: vec![0.0, 1.0, 2.0],
            scratch_len: 32,
            clamp: Some((0.0, 1.0)),
            ops: vec![
                // out 0 = max(0, in0)
                FormulaOp::Binary { op: 10, dst: 11, a: 0, b: 8 },
                FormulaOp::StoreOut { out: 0, src: 11 },
                // out 1 = max(0, -in0)
                FormulaOp::Unary { op: 8, dst: 12, a: 0 },
                FormulaOp::Binary { op: 10, dst: 13, a: 12, b: 8 },
                FormulaOp::StoreOut { out: 1, src: 13 },
                // out 2 = max(0, -in3)
                FormulaOp::Unary { op: 8, dst: 14, a: 3 },
                FormulaOp::Binary { op: 10, dst: 15, a: 14, b: 8 },
                FormulaOp::StoreOut { out: 2, src: 15 },
                // out 3 = max(0, 1 - abs(2 * max(0,-in3) - 1))
                FormulaOp::Binary { op: 5, dst: 16, a: 15, b: 10 },
                FormulaOp::Binary { op: 4, dst: 17, a: 16, b: 9 },
                FormulaOp::Unary { op: 7, dst: 18, a: 17 },
                FormulaOp::Binary { op: 4, dst: 19, a: 9, b: 18 },
                FormulaOp::Binary { op: 10, dst: 20, a: 19, b: 8 },
                FormulaOp::StoreOut { out: 3, src: 20 },
                // out 4 = max(0, in0) * max(0, in1)
                FormulaOp::Binary { op: 10, dst: 21, a: 1, b: 8 },
                FormulaOp::Binary { op: 5, dst: 22, a: 11, b: 21 },
                FormulaOp::StoreOut { out: 4, src: 22 },
                // out 5 = max(0, in1) * max(0, in4) * (1 - max(0, -in3))
                FormulaOp::Binary { op: 10, dst: 23, a: 4, b: 8 },
                FormulaOp::Binary { op: 5, dst: 24, a: 21, b: 23 },
                FormulaOp::Binary { op: 4, dst: 25, a: 9, b: 15 },
                FormulaOp::Binary { op: 5, dst: 26, a: 24, b: 25 },
                FormulaOp::StoreOut { out: 5, src: 26 },
                // out 6 = max(0, in5)
                FormulaOp::Binary { op: 10, dst: 27, a: 5, b: 8 },
                FormulaOp::StoreOut { out: 6, src: 27 },
            ],
        };
        let solver = FaceSolver { scheme, formula };
        let names = solver.morph_names();
        assert_eq!(
            names,
            vec![
                "face_000_l_innerbrow_raise",
                "face_001_l_innerbrow_lower",
                "face_002_jaw_open",
                "face_003_jaw_open_mid",
                "face_004_l_innerbrow_raise_x_outerbrow_raiser",
                "face_005_l_outerbrow_raiser_x_upperlip_pucker",
                "face_006_aux_1e1e4aa9",
            ]
        );
        // Verify Blender 63-byte cap on long corrective names
        let long = format_morph_name(
            "face_399",
            "jaw_close_x_l_lowerlipchin_raiser_x_l_upperlipchin_raiser_x_l_nasolabial_crease",
        );
        assert!(long.len() <= 63, "len={} for {long}", long.len());
        assert!(long.starts_with("face_399_"));
    }

    #[test]
    fn nontoc_scheme_formula_pairing_aligns_monotonically_and_skips_unmatched() {
        let schemes = vec![
            ScannedScheme { idx: 200, off: 0x2000, id: 0x1111, total_inputs: 100 },
            ScannedScheme { idx: 201, off: 0x2100, id: 0x9999, total_inputs: 77 }, // extra unmatched scheme
            ScannedScheme { idx: 202, off: 0x2200, id: 0x2222, total_inputs: 157 },
            ScannedScheme { idx: 203, off: 0x2300, id: 0x3333, total_inputs: 157 },
        ];
        let formulas = vec![
            ScannedFormula { idx: 10, off: 0x100, const_off: 0x500, n_in: 100, outputs: 422 },
            ScannedFormula { idx: 12, off: 0x200, const_off: 0x600, n_in: 157, outputs: 437 },
            ScannedFormula { idx: 13, off: 0x300, const_off: 0x700, n_in: 157, outputs: 437 },
        ];
        let paired = pair_nontoc_schemes_and_formulas(&schemes, &formulas);
        assert_eq!(paired.len(), 3);
        assert_eq!((paired[0].scheme_id, paired[0].formula_off, paired[0].outputs), (0x1111, 0x100, 422));
        assert_eq!((paired[1].scheme_id, paired[1].formula_off, paired[1].outputs), (0x2222, 0x200, 437));
        assert_eq!((paired[2].scheme_id, paired[2].formula_off, paired[2].outputs), (0x3333, 0x300, 437));
    }

    #[test]
    fn nontoc_catalog_selects_direct_and_canonical_base_nets_and_solvers() {
        let hero_name = "demo_hero_head_mr1_cau_000_m_full";
        let base_name = "head_fr1_base_000_m_full";
        let ambient_npc = "head_fr1_demo_000_y_full";
        let cat = NonTocCatalog {
            version: NONTOC_CATALOG_VERSION,
            archive_size: 1024,
            archive_mtime: 1,
            nets: vec![
                NonTocNet { idx: 10, off: 0x1000, const_off: 0x9000, inputs: 445, vertices: 5154 },
                NonTocNet { idx: 11, off: 0x1100, const_off: 0x9100, inputs: 445, vertices: 1287 },
                NonTocNet { idx: 20, off: 0x2000, const_off: 0xa000, inputs: 437, vertices: 5154 },
                NonTocNet { idx: 21, off: 0x2100, const_off: 0xa100, inputs: 437, vertices: 1287 },
                NonTocNet { idx: 22, off: 0x2200, const_off: 0xa200, inputs: 437, vertices: 5154 },
            ],
            triples: vec![
                NonTocSchemeTriple { scheme_id: 0xaaaa, scheme_off: 0x300, formula_off: 0x100, const_off: 0x200, outputs: 445 },
                NonTocSchemeTriple { scheme_id: 0xbbbb, scheme_off: 0x310, formula_off: 0x110, const_off: 0x210, outputs: 437 },
                NonTocSchemeTriple { scheme_id: 0xcccc, scheme_off: 0x320, formula_off: 0x120, const_off: 0x220, outputs: 437 },
            ],
            head_to_scheme: HashMap::from([(crate::meta7a::joaat(hero_name), 0xaaaa)]),
            head_to_secondary: HashMap::new(),
            lod0_scheme_refs: HashMap::from([(0xaaaa, 2), (0xbbbb, 80)]),
            lod1_scheme_refs: HashMap::from([(0xaaaa, 2), (0xcccc, 80)]),
        };
        // Direct hero head resolves its exact 445-output scheme + both LOD1 & LOD0 nets
        assert_eq!(nontoc_resolve_head(&cat, hero_name, false), Some((0xaaaa, 445)));
        let hero_nets = nontoc_select_nets_for_inputs(&cat, 445);
        assert_eq!(hero_nets, vec![(0x1100, 0x9100), (0x1000, 0x9000)]);
        // Class base head resolves canonical base scheme (most referenced: 0xbbbb LOD0 / 0xcccc LOD1)
        assert_eq!(nontoc_resolve_head(&cat, base_name, false), Some((0xbbbb, 437)));
        assert_eq!(nontoc_resolve_head(&cat, base_name, true), Some((0xcccc, 437)));
        let base_nets = nontoc_select_nets_for_inputs(&cat, 437);
        assert_eq!(base_nets, vec![(0x2100, 0xa100), (0x2000, 0xa000)]);
        // Ambient NPC head defers to `base_head_morph_targets` `(UV0, UV2)` transfer
        assert_eq!(nontoc_resolve_head(&cat, ambient_npc, false), None);
        // Non-face sub-geometries (eyes, hair, animals) must not resolve any head net
        assert_eq!(nontoc_resolve_head(&cat, "head_fr1_base_000_m_eyes_full", false), None);
        assert_eq!(nontoc_resolve_head(&cat, "crm_demo_head_00", false), None);
    }
}
