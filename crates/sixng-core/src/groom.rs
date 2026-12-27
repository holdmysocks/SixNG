//! Strand hair grooms: unnamed `packs.rpf` resources (hair, beards, brows,
//! lashes, stubble, animal fur) holding guide strands.
//!
//! System page: byte 0x1A = 3 (type), u32 0x1C = 0x7d8f3db3; vec4 0x30 /
//! 0x40 = root bounding box (min / max); vec4 0x50 / 0x60 = a second box
//! (shared by the LODs of one groom); ptr 0x70 = buffer descriptor (+0x18
//! graphics pointer); u32 0x98 = bone count, ptr 0xA0 = u32 bone joaat hashes.
//!
//! Graphics buffer: u32[8] section offsets A0-A7 at 0x00 and B0-B7 at 0x30
//! (from the buffer start); u16 S (strands) at 0x58, u16 T (root triangles)
//! at 0x5A, u32 K (points per strand) at 0x5C. B5 = S x K points of 4 x f16
//! (x, y, z, w), strand-major, model space, Z-up metres; B4 = T x 3 u16
//! strand indices (triangles between strand roots); B0 = S x f16 strand
//! length; A2 = S x 2 f16, the strand's root UV (inferred: in 0..1 and
//! following the root position); A4 = S x 8 u8 bone indices (into `bones`)
//! and A5 = S x 8 u8 weights (summing to ~255, normalized by sum), root
//! skinning per guide strand. The point w is rest length / 10 (simulation).
//! The other sections (A6-A7, B7, Q0-Q3, the tail weights) are not decoded.
//!
//! Which grooms belong to a hair asset is stored through name ids (the
//! asset's placeholder name, the piece table, the file ids of the table of
//! contents): see `hairlink`. Grooms come in LOD chains (consecutive
//! resources with the same bones and fewer strands each time).
use crate::resource::Resource;
use anyhow::{anyhow, bail, Result};

pub const TYPE_GROOM: u8 = 3;
pub const GROOM_TAG: u32 = 0x7d8f_3db3;

#[derive(Clone)]
pub struct Groom {
    pub strands: usize,
    pub points_per_strand: usize,
    /// S x K points, strand-major (RAGE space, Z-up metres).
    pub points: Vec<[f32; 3]>,
    /// Per-point w (non-zero at the root; thickness or mass, unknown).
    pub w: Vec<f32>,
    /// Root triangles (strand indices).
    pub roots: Vec<[u32; 3]>,
    /// Stored strand lengths.
    pub lengths: Vec<f32>,
    /// Root UV per strand (A2; inferred), empty when absent.
    pub root_uv: Vec<[f32; 2]>,
    pub bones: Vec<u32>,
    /// A4 (`gfx +0x10`): 8 bone indices per guide strand into `bones`
    /// (verified across all 20,010 grooms: 0 out-of-bounds indices with
    /// non-zero weight). Empty when absent.
    pub skin_bones: Vec<[u8; 8]>,
    /// A5 (`gfx +0x14`): 8 skinning weights per guide strand summing to ~255
    /// (normalized by sum). Empty when absent.
    pub skin_weights: Vec<[u8; 8]>,
    pub root_box: [[f32; 3]; 2],
    /// Second box (None when empty); equal across one groom's LODs.
    pub group_box: Option<[[f32; 3]; 2]>,
    /// B6, one entry per root triangle (same order as `roots`): c0 = strands
    /// the game grows in the triangle, c1 = strands in clumps (inferred),
    /// c2 = clumps, c3 unknown. Empty when the section is absent. The sum
    /// of c0 equals system +0xD0 on most densest LODs; lower LODs saturate
    /// at 255.
    pub tri_counts: Vec<[u8; 4]>,
    /// System +0xF0 (f16): strand width in metres (0.2-0.5 mm; inferred),
    /// 0 when not stored.
    pub width: f32,
    /// System +0x110: 16 width steps from root to tip (/ 255; inferred).
    pub taper: [u8; 16],
    /// Three threshold bytes per guide strand (graphics header +0x0C; a
    /// fourth byte is not read): the game draws one random value per
    /// generated strand against them (blended over its guides) to get the
    /// strand's 2-bit variant, which its strand shader uses to choose among
    /// four colour ramps (`hairgen`). Most grooms store 64, 128, 191, so
    /// the four variants are equally likely. Empty when not stored.
    /// System +0x12C (byte / 255): how far the strand colour is multiplied
    /// by the tint read at the strand's root (the body's colour under it):
    /// colour = mix(C, C x T, weight x the tint's alpha). Read from the
    /// game's code by the shader archive work; 1 on most grooms.
    pub tint_weight: f32,
    pub pick_steps: Vec<[u8; 4]>,
    /// Graphics header +0x7C: the groom's seed for strand generation.
    pub seed: u32,
    /// Graphics header +0x60 (two half floats): how much a generated
    /// strand's length varies, and the lowest factor it can get.
    pub length_var: [f32; 2],
    /// System +0xF8 and +0x104: two groups of six half floats each (an
    /// unread word, fade-in length, noise amplitude, curl radius, noise and
    /// curl frequency; `hairgen::Style`). The game copies both into the
    /// per-instance record (+0xC8 and +0xD4): the 8 generator programs for
    /// scattered strands with noise and curl read the first group, the 32
    /// for clumped strands the second.
    pub curl: [crate::hairgen::Style; 2],
    /// Graphics header bytes 0x00-0xBF as stored (clump settings live here).
    pub head: Vec<u8>,
    /// A0, one dword per guide strand: byte 0 density, byte 1 clump radius
    /// in mm (shader archive reading). Empty when not stored.
    pub corners: Vec<[u8; 4]>,
    /// System +0x12A / +0x12B (byte / 255): how far a clump member's offset
    /// reaches along the clump's two axes (heading, sideways). The game
    /// copies them into its per-draw record; hair modifiers can change
    /// them at run time.
    pub clump_scale: [f32; 2],
    /// Strand styles (graphics header +0x20, a byte offset; 0 = none): the
    /// shape the game's style pass gives every generated strand. Empty for
    /// most pieces.
    pub styles: Vec<Style>,
    /// System +0x12D: how the game places its clumped strands (shader
    /// archive reading): 0 = hashed clump centres in the root triangle
    /// (mode 2), 1 = single-guide clump transport around a guide strand's root
    /// (mode 16, `smh_gen_16`), 2 = clump centre at the triangle's centroid
    /// (mode 4), other = no clumping.
    pub clump_type: u8,
    /// A1, per guide strand (low 16 bits): a root triangle (index into
    /// `roots`) with the guide as a corner. Empty when absent.
    pub guide_tri: Vec<u32>,
    /// Per guide: four angles (byte x 2 pi / 255 - pi) at 0, 1/3, 2/3 and 1
    /// of the strand, by which the style pass's frame is turned about the
    /// strand (graphics header +0x24, a byte offset; 0 = none). Read from
    /// the game's strand generator.
    pub twist: Vec<[u8; 4]>,
    /// Per guide: four cumulative threshold bytes (graphics header +0x28,
    /// paired 1:1 with `styles` at +0x20 and `twist` at +0x24) selecting which
    /// style record a generated strand uses (mirroring `pick_steps` at A3).
    pub style_steps: Vec<[u8; 4]>,
    /// B7 (`gfx +0x4C`): 1-byte cull/region group ID per root triangle.
    pub cull_groups: Vec<u8>,
    /// System +0xB8..+0xC7: four primary driver/collider skeleton bone hashes.
    pub driver_bones: [u32; 4],
    /// System +0xC8: `HairContextSetupPresetDatabase` (or `HairContextSetupDatabase`)
    /// preset hash (joaat of lowercase preset name; 0 when absent).
    pub context_preset: u32,
    /// System +0xCC: `HairLODPresetDatabase` preset hash (joaat of lowercase
    /// LOD preset name, e.g. `Groom_Long_Main`, `Fur_Whiskers_Main`; 0 when absent).
    pub lod_preset: u32,
    /// System +0x78: 64-bit `ttpf` texture hash of the groom's root-tint /
    /// coat albedo map (populated on animal fur grooms; 0 when absent).
    pub tint_map: u64,
    /// System +0x80: 64-bit `ttpf` texture hash of the groom's length map
    /// (0 when absent).
    pub length_map: u64,
    /// System +0x88: 64-bit `ttpf` texture hash of the groom's `MatMap`
    /// (4-channel RGBA strand variant weight map sampled at `root_uv` in
    /// `CS_InterpolateStrands` to override per-guide `pick_steps`; 0 when absent).
    pub mat_map: u64,
    /// How long the generated strands may be at most (`LengthLimit`).
    pub limit: LengthLimit,
    /// The game's strand simulation inputs (`SimData`), None when the
    /// groom stores none.
    pub sim: Option<SimData>,
}

/// The longest a generated strand may be: system +0xEC and +0xEE (two half
/// floats, metres), blended by the green of the length map (+0x80) at the
/// strand's root; without a map the second. +0xEA holds the longest guide, and
/// +0xEE is a round share of it (0.1 to 1). The generator programs take the
/// lesser of this and the guides' blend before the length varies, so a stubble
/// grown from long guides is cut short here.
#[derive(Clone, Debug)]
pub struct LengthLimit {
    pub lo: f32,
    pub hi: f32,
    pub map: Option<std::sync::Arc<MatMap>>,
}

impl Default for LengthLimit {
    fn default() -> Self {
        LengthLimit { lo: 0.0, hi: f32::MAX, map: None }
    }
}

impl LengthLimit {
    /// The limit at a root UV.
    pub fn at(&self, uv: Option<[f32; 2]>) -> f32 {
        match (&self.map, uv) {
            (Some(m), Some([u, v])) if self.hi < f32::MAX => self.lo + (self.hi - self.lo) * m.sample_rgba(u, v)[1],
            _ => self.hi,
        }
    }
}

/// Decoded 4-channel RGBA strand variant weight map (`MatMap`), sourced either
/// from a groom resource header (`sys+0x88`) or a wardrobe `MaterialMapPreset`
/// tag (`0x2cd31b46` -> `hair_tables.json` `material_map_presets`).
///
/// In the game's strand generation compute shader (`CS_InterpolateStrands`,
/// feature bit 64), the `MatMap` is sampled at each generated strand's
/// barycentrically blended `root_uv = (u, v)` with bilinear filtering, wrap
/// addressing, and mip 0 (no V-flip). Its RGBA channels encode the relative
/// weights of the 4 colour/parameter variants `(v0, v1, v2, v3)`, producing
/// cumulative thresholds `[r/sum, (r+g)/sum, (r+g+b)/sum]` that override
/// per-guide `pick_steps`.
#[derive(Clone, Debug)]
pub struct MatMap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl MatMap {
    /// Wrap a decoded RGBA8 image (`width * height * 4` bytes, row-major top-to-bottom).
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let need = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (width > 0 && height > 0 && rgba.len() >= need).then_some(Self { width, height, rgba })
    }

    /// Load and decode mip 0 of a `MatMap` texture from the game's `ttpf`
    /// stores by its 64-bit texture hash (`0` returns `None`).
    pub fn load(game_root: &std::path::Path, hash: u64) -> Option<Self> {
        if hash == 0 {
            return None;
        }
        let (store, tex) = crate::ttpf::global(game_root).get(hash)?;
        let data = store.data(tex).ok()?;
        let (rgba, width, height) = crate::ttpf::decode_rgba(tex, &data, 0).ok()?;
        Self::new(width, height, rgba)
    }

    /// Bilinear wrap sample at `(u, v)` (no V-flip), returning normalized `[r, g, b, a]` in `0..=1`.
    pub fn sample_rgba(&self, u: f32, v: f32) -> [f32; 4] {
        let (w, h) = (self.width as usize, self.height as usize);
        let fx = u.rem_euclid(1.0) * w as f32 - 0.5;
        let fy = v.rem_euclid(1.0) * h as f32 - 0.5;
        let flx = fx.floor();
        let fly = fy.floor();
        let x0 = (flx as isize).rem_euclid(w as isize) as usize;
        let y0 = (fly as isize).rem_euclid(h as isize) as usize;
        let x1 = (x0 + 1) % w;
        let y1 = (y0 + 1) % h;
        let tx = fx - flx;
        let ty = fy - fly;
        let px = |x: usize, y: usize| -> [f32; 4] {
            let o = (y * w + x) * 4;
            [
                self.rgba[o] as f32 / 255.0,
                self.rgba[o + 1] as f32 / 255.0,
                self.rgba[o + 2] as f32 / 255.0,
                self.rgba[o + 3] as f32 / 255.0,
            ]
        };
        let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        let (w00, w10, w01, w11) = ((1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty);
        [0, 1, 2, 3].map(|i| c00[i] * w00 + c10[i] * w10 + c01[i] * w01 + c11[i] * w11)
    }

    /// Cumulative 2-bit variant thresholds `[r/sum, (r+g)/sum, (r+g+b)/sum]`
    /// matching the game's `CS_InterpolateStrands` `MatMap` path.
    pub fn sample_steps(&self, u: f32, v: f32) -> [f32; 3] {
        let [r, g, b, a] = self.sample_rgba(u, v);
        let sum = r + g + b + a + 1.192_092_9e-7;
        [r / sum, (r + g) / sum, (r + g + b) / sum]
    }
}

/// What the game's strand simulation (`smh_sim`) reads from a groom, per
/// guide point (strand-major, like `Groom::points`).
#[derive(Debug, Clone, PartialEq)]
pub struct SimData {
    /// Graphics header +0x34 (B1), low half float: the compliance c of the
    /// pull toward the posed guide (0 at the root, rising to the tip).
    pub c: Vec<f32>,
    /// B1's high half float: the compliance of the bend constraint that
    /// keeps each segment's angle to the one before (high at the root,
    /// low at the tip).
    pub bend: Vec<f32>,
    /// Graphics header +0x50 bit 7: the bend constraint is on.
    pub bend_on: bool,
    /// Graphics header +0x38 (B2): the rest length of the segment ending at
    /// each point; at the root the strand's whole length.
    pub rest: Vec<f32>,
    /// System +0xF4 (half float): maximum point velocity clamp in m/s
    /// (`0x7bff` / `65504.0` = uncapped on most grooms; `3..10` m/s when set).
    pub velocity_clamping: f32,
    /// System +0xF6 (half float): the velocity damping rate per second; the
    /// game damps by clamp(1 - dt x rate, 1e-6, 1) per step.
    pub damping: f32,
    /// The leash radius R per point: the length of the point's rest offset
    /// in graphics header +0x3c (B3; 4 bytes per segment, the fourth byte /
    /// 600 m), 0 at the roots. Empty when the groom stores no B3; the game
    /// then uses 4 a c.
    pub leash: Vec<f32>,
    /// Graphics header +0x70 byte 2 (E): the leash exponent is 3 E / 255
    /// (0: no leash), and E sets the range of the pull's time scale.
    pub leash_e: u8,
}

/// One strand style record: 2D offsets across the strand along its length.
/// Stored as two half-float pairs (the x, y range) and samples of
/// x (10 bits), y (10 bits) and the arc-length position z (12 bits), all
/// unsigned fractions. Read from the game's style pass by the shader
/// archive work (medium confidence).
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub lo: [f32; 2],
    pub hi: [f32; 2],
    pub samples: Vec<u32>,
}

impl Style {
    /// (x, y, z) at `u` (0 root .. 1 tip): x, y in metres, z a fraction of
    /// the strand's length.
    pub fn at(&self, u: f32) -> [f32; 3] {
        let n = self.samples.len();
        if n == 0 {
            return [0.0, 0.0, u];
        }
        let d = |v: u32| [(v & 1023) as f32 / 1023.0, ((v >> 10) & 1023) as f32 / 1023.0, (v >> 20) as f32 / 4095.0];
        let x = u.clamp(0.0, 1.0) * (n - 1) as f32;
        let i = (x as usize).min(n.saturating_sub(2));
        let (a, b) = (d(self.samples[i]), d(self.samples[(i + 1).min(n - 1)]));
        let f = (x - i as f32).clamp(0.0, 1.0);
        let m = |q: usize| a[q] + (b[q] - a[q]) * f;
        [self.lo[0] + (self.hi[0] - self.lo[0]) * m(0), self.lo[1] + (self.hi[1] - self.lo[1]) * m(1), m(2)]
    }

    /// Re-shape one strand (its points in order, root first): point j goes
    /// to the strand's point at arc length z(u) L, u = j / (K - 1), plus the
    /// style offset x along the frame axis `up(z)` (made square to the
    /// strand) and y along axis x tangent (`swap` exchanges them). The
    /// offset's length is 0.8 mm + k (|d| - 0.8 mm), capped at |d|: the
    /// game's k is a per-point weight from the collider damping, capped by
    /// the per-instance style strength (`k` of the point's place on the
    /// strand before the re-shape).
    pub fn apply(&self, pts: &mut [[f32; 3]], up: &dyn Fn(f32) -> [f32; 3], swap: bool, k: &dyn Fn([f32; 3]) -> f32) {
        let out = self.shaped(pts, pts.len(), up, swap, false, k);
        pts.copy_from_slice(&out);
    }

    /// `apply` onto a new strand of `n` points: the game's style pass
    /// (`CS_InterpolateStrandStyle`) writes strands with a point count of
    /// their own, so a shape with more steps than the strand has points
    /// keeps its bends.
    /// `mirrored` turns the shape over along `up` (bit 4 of a strand's first
    /// point).
    pub fn shaped(&self, src: &[[f32; 3]], n: usize, up: &dyn Fn(f32) -> [f32; 3], swap: bool, mirrored: bool, k: &dyn Fn([f32; 3]) -> f32) -> Vec<[f32; 3]> {
        let k_strength = k;
        let k = src.len();
        let plain = || -> Vec<[f32; 3]> { (0..n).map(|j| src[(j * k / n.max(1)).min(k - 1)]).collect() };
        if k == 0 {
            return Vec::new();
        }
        if k < 2 || n < 2 || self.samples.is_empty() {
            return plain();
        }
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let mut arc = vec![0.0f32; k];
        for j in 1..k {
            let e = sub(src[j], src[j - 1]);
            arc[j] = arc[j - 1] + dot(e, e).sqrt();
        }
        let total = arc[k - 1];
        if total <= 1e-6 {
            return plain();
        }
        let mut pts = vec![[0.0f32; 3]; n];
        for j in 0..n {
            let [x, y, z] = self.at(j as f32 / (n - 1) as f32);
            let s = z.clamp(0.0, 1.0) * total;
            let i = arc.partition_point(|&a| a <= s).clamp(1, k - 1);
            let seg = (arc[i] - arc[i - 1]).max(1e-9);
            let f = ((s - arc[i - 1]) / seg).clamp(0.0, 1.0);
            let e = sub(src[i], src[i - 1]);
            let base = [src[i - 1][0] + e[0] * f, src[i - 1][1] + e[1] * f, src[i - 1][2] + e[2] * f];
            let len = (x * x + y * y).sqrt();
            let f = if len > 1e-9 { ((0.0008 + k_strength(base) * (len - 0.0008)) / len).clamp(0.0, 1.0) } else { 0.0 };
            let (x, y) = (x * f, y * f);
            let l = dot(e, e).sqrt().max(1e-9);
            let t = [e[0] / l, e[1] / l, e[2] / l];
            let up = up(z.clamp(0.0, 1.0));
            let d = dot(up, t);
            let nn = [up[0] - t[0] * d, up[1] - t[1] * d, up[2] - t[2] * d];
            let nl = dot(nn, nn).sqrt();
            if nl < 1e-6 {
                pts[j] = base;
                continue;
            }
            let n = [nn[0] / nl, nn[1] / nl, nn[2] / nl];
            let bv = [n[1] * t[2] - n[2] * t[1], n[2] * t[0] - n[0] * t[2], n[0] * t[1] - n[1] * t[0]];
            let (a, b) = if swap { (y, x) } else { (x, y) };
            let a = if mirrored { -a } else { a };
            pts[j] = [base[0] + n[0] * a + bv[0] * b, base[1] + n[1] * a + bv[1] * b, base[2] + n[2] * a + bv[2] * b];
        }
        pts
    }
}

/// What the style pass damps against: the game's colliders are capsules,
/// spheres and boxes built on the CPU from the character's body bound (its
/// ragdoll pieces on the head, neck, shoulders and chest) and hats, not
/// stored with the groom. `Colliders::shapes` takes the body bound's round
/// pieces (`Taper`), and `with_boxes` its boxes (`Cuboid`); without a body bound, `Colliders::new` stands in with
/// the character's own surface points (head, body and garments). `damp` is
/// the game's d = sat(1 - dist / falloff), dist to the nearest surface.
pub struct Colliders {
    cell: f32,
    grid: std::collections::HashMap<(i32, i32, i32), Vec<[f32; 3]>>,
    shapes: Vec<Taper>,
    boxes: Vec<Cuboid>,
    /// Changes with the points or shapes (cache key).
    pub id: u64,
    /// The character's own body and garment surfaces, which hair is kept
    /// just outside of after the settle (`Surface::clear`).
    pub surface: Option<Surface>,
}

/// A character's body and garment surfaces as vertices with their normals,
/// binned for lookups. The game's colliders lie a few millimetres inside
/// the cloth and skin (Mandy's tank top: 3 to 6 mm, up to 2 cm), so hair
/// settled onto them ends under the garment it rests on. A display rule,
/// not the game's: points at most `DEPTH` under the surface of the nearest
/// vertex (within `REACH` of it) are moved out to `GAP` above it.
pub struct Surface {
    /// Per bin: vertex, unit normal and mesh.
    grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3], u32)>>,
}

impl Surface {
    /// Bin size and the farthest a vertex is looked for (metres).
    pub const REACH: f32 = 0.03;
    /// The deepest a point may lie under the surface and be moved out.
    pub const DEPTH: f32 = 0.025;
    /// How far outside the surface a moved point is put.
    pub const GAP: f32 = 0.002;

    /// From meshes of vertices and their normals (same order, model space).
    pub fn new(meshes: &[(Vec<[f32; 3]>, Vec<[f32; 3]>)]) -> Surface {
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3], u32)>> = Default::default();
        for (m, (points, normals)) in meshes.iter().enumerate() {
            for (p, n) in points.iter().zip(normals) {
                let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                if l > 1e-6 {
                    grid.entry(Colliders::key(Self::REACH, *p)).or_default().push((*p, [n[0] / l, n[1] / l, n[2] / l], m as u32));
                }
            }
        }
        Surface { grid }
    }

    /// The point moved out of the surfaces, or None when it is outside
    /// them. Each mesh is tested on its own nearest vertex (a garment over
    /// skin: the skin's vertex may be nearer); the point goes out along the
    /// normal of the mesh it lies deepest in, a few rounds.
    pub fn lift(&self, mut p: [f32; 3]) -> Option<[f32; 3]> {
        let mut moved = false;
        for _ in 0..3 {
            let (x, y, z) = Colliders::key(Self::REACH, p);
            let mut near: std::collections::HashMap<u32, (f32, [f32; 3], [f32; 3])> = Default::default();
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        for (v, n, m) in self.grid.get(&(x + dx, y + dy, z + dz)).into_iter().flatten() {
                            let d = (v[0] - p[0]).powi(2) + (v[1] - p[1]).powi(2) + (v[2] - p[2]).powi(2);
                            if d < Self::REACH * Self::REACH && near.get(m).is_none_or(|b| d < b.0) {
                                near.insert(*m, (d, *v, *n));
                            }
                        }
                    }
                }
            }
            let worst = near
                .values()
                .map(|(_, v, n)| ((p[0] - v[0]) * n[0] + (p[1] - v[1]) * n[1] + (p[2] - v[2]) * n[2], *n))
                .filter(|(s, _)| *s < Self::GAP && *s > -Self::DEPTH)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((s, n)) = worst else { break };
            p = [0, 1, 2].map(|i| p[i] + (Self::GAP - s) * n[i]);
            moved = true;
        }
        moved.then_some(p)
    }

    /// Moves the points of strands of `k` points (roots left as they are)
    /// out of the surface; returns how many moved.
    pub fn clear(&self, pts: &mut [[f32; 3]], k: usize) -> usize {
        let mut moved = 0;
        for (i, p) in pts.iter_mut().enumerate() {
            if k > 0 && i % k == 0 {
                continue;
            }
            if let Some(q) = self.lift(*p) {
                *p = q;
                moved += 1;
            }
        }
        moved
    }
}

/// A tapered capsule (a sphere when `a == b`): radius `ra` at `a`, `rb`
/// at `b`, model space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Taper {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub ra: f32,
    pub rb: f32,
}

impl Taper {
    /// Distance from `p` to the surface (negative inside): to the nearest
    /// point of the axis, less the radius there.
    pub fn dist(&self, p: [f32; 3]) -> f32 {
        let ab = [self.b[0] - self.a[0], self.b[1] - self.a[1], self.b[2] - self.a[2]];
        let ap = [p[0] - self.a[0], p[1] - self.a[1], p[2] - self.a[2]];
        let ll = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
        let t = if ll > 0.0 { ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / ll).clamp(0.0, 1.0) } else { 0.0 };
        let d = [ap[0] - t * ab[0], ap[1] - t * ab[1], ap[2] - t * ab[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() - (self.ra + t * (self.rb - self.ra))
    }
}

/// A box: centre, unit axes and half extents along them, model space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cuboid {
    pub centre: [f32; 3],
    pub axes: [[f32; 3]; 3],
    pub half: [f32; 3],
}

impl Cuboid {
    /// Distance from `p` to the surface (negative inside).
    pub fn dist(&self, p: [f32; 3]) -> f32 {
        let d = [p[0] - self.centre[0], p[1] - self.centre[1], p[2] - self.centre[2]];
        let q: [f32; 3] = std::array::from_fn(|i| (d[0] * self.axes[i][0] + d[1] * self.axes[i][1] + d[2] * self.axes[i][2]).abs() - self.half[i]);
        let out = q.iter().map(|v| v.max(0.0).powi(2)).sum::<f32>().sqrt();
        out + q[0].max(q[1]).max(q[2]).min(0.0)
    }
}

impl Colliders {
    /// Distance at which a collider stops damping (metres).
    pub const FALLOFF: f32 = 0.03;

    pub fn new(points: &[[f32; 3]]) -> Colliders {
        let cell = Self::FALLOFF;
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<[f32; 3]>> = Default::default();
        let mut id = 0xcbf2_9ce4_8422_2325u64;
        for p in points {
            grid.entry(Self::key(cell, *p)).or_default().push(*p);
            id = (id ^ (p[0].to_bits() as u64) << 1 ^ p[2].to_bits() as u64).wrapping_mul(0x100_0000_01b3);
        }
        Colliders { cell, grid, shapes: Vec::new(), boxes: Vec::new(), id, surface: None }
    }

    /// Colliders from the body bound's round pieces.
    pub fn shapes(shapes: Vec<Taper>) -> Colliders {
        let mut id = 0x84222325_cbf29ce4u64;
        for t in &shapes {
            for v in [t.a[0], t.a[1], t.a[2], t.b[0], t.b[1], t.b[2], t.ra, t.rb] {
                id = (id ^ v.to_bits() as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        Colliders { cell: Self::FALLOFF, grid: Default::default(), shapes, boxes: Vec::new(), id, surface: None }
    }

    /// Adds the character's body and garment surfaces (`Surface`).
    pub fn with_surface(mut self, surface: Surface) -> Colliders {
        self.surface = Some(surface);
        self
    }

    /// Adds the bound's boxes to the shapes.
    pub fn with_boxes(mut self, boxes: Vec<Cuboid>) -> Colliders {
        for b in &boxes {
            for v in b.centre.iter().chain(b.axes.iter().flatten()).chain(&b.half) {
                self.id = (self.id ^ v.to_bits() as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        self.boxes = boxes;
        self
    }

    fn key(cell: f32, p: [f32; 3]) -> (i32, i32, i32) {
        ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32, (p[2] / cell).floor() as i32)
    }

    /// 0 at `FALLOFF` or more from every point (shape surface), 1 on a
    /// point (on or inside a shape).
    pub fn damp(&self, p: [f32; 3]) -> f32 {
        if !self.shapes.is_empty() || !self.boxes.is_empty() {
            let d = self.shapes.iter().map(|t| t.dist(p)).chain(self.boxes.iter().map(|b| b.dist(p))).fold(f32::MAX, f32::min);
            return (1.0 - d / Self::FALLOFF).clamp(0.0, 1.0);
        }
        let (x, y, z) = Self::key(self.cell, p);
        let mut best = Self::FALLOFF * Self::FALLOFF;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    for q in self.grid.get(&(x + dx, y + dy, z + dz)).into_iter().flatten() {
                        best = best.min((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2));
                    }
                }
            }
        }
        (1.0 - best.sqrt() / Self::FALLOFF).clamp(0.0, 1.0)
    }

    /// The point pushed out of the body bound's shapes and boxes onto their
    /// surface (unchanged outside them, or with only surface points).
    pub fn push_out(&self, p: [f32; 3]) -> [f32; 3] {
        self.push_out_to(p, 0.0)
    }

    /// Distance from `p` to the nearest shape or box surface (negative
    /// inside; `f32::MAX` with only surface points).
    pub fn dist(&self, p: [f32; 3]) -> f32 {
        self.shapes.iter().map(|t| t.dist(p)).chain(self.boxes.iter().map(|b| b.dist(p))).fold(f32::MAX, f32::min)
    }

    /// `push_out`, but only until the point is `floor` (<= 0) from the
    /// surface: a point may stay that deep inside.
    pub fn push_out_to(&self, p: [f32; 3], floor: f32) -> [f32; 3] {
        self.push_out_margin(p, floor.min(0.0))
    }

    /// Push `p` out until its signed distance to every collider shape/box is
    /// at least `margin` (positive = clearance outside; negative = allowed depth inside).
    pub fn push_out_margin(&self, mut p: [f32; 3], margin: f32) -> [f32; 3] {
        if self.shapes.is_empty() && self.boxes.is_empty() {
            return p;
        }
        let dist = |q: [f32; 3]| self.dist(q);
        // a few rounds: a point pushed out of one shape can end in another
        for _ in 0..4 {
            let d = dist(p) - margin;
            if d >= 0.0 {
                break;
            }
            let e = 1.0e-4;
            let n = [0, 1, 2].map(|i| {
                let (mut a, mut b) = (p, p);
                a[i] += e;
                b[i] -= e;
                (dist(a) - dist(b)) / (2.0 * e)
            });
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if l < 1.0e-6 {
                break;
            }
            p = [0, 1, 2].map(|i| p[i] - d * n[i] / l);
        }
        p
    }

    /// The style weight at `p` for the instance strength `strength`: the
    /// game rounds the damping to thirds, k = min(1 - round(3 d) / 3, strength).
    pub fn weight(&self, p: [f32; 3], strength: f32) -> f32 {
        (1.0 - (3.0 * self.damp(p)).round() / 3.0).min(strength)
    }
}

/// A hat seen from a point inside the head: per direction, the distance to
/// the nearest point of the hat (its lining). Strand points that lie
/// farther out are pulled in under it (`Shell::press`), so hair does not
/// come through a hat. A display rule: the game's own handling of hair
/// under a hat is not in the data read so far (no hair asset has a hat
/// variant, and a hat item names no hair region).
pub struct Shell {
    pub centre: [f32; 3],
    /// `Shell::W` x `Shell::H` distances by longitude and latitude,
    /// infinite where no hat lies in that direction.
    r: Vec<f32>,
    /// Changes with the hat (cache key).
    pub id: u64,
    /// The hat's own triangles, when known (`Shell::with_lining`).
    lining: Option<Lining>,
    /// Per cell: the outermost head point in that direction (0: none).
    scalp: Vec<f32>,
    /// The hat's crown as a containment volume for the settle
    /// (`Shell::with_crown`).
    pub crown: Option<Crown>,
}

/// A hat's triangles, binned by their direction from the shell's centre
/// (`Lining::W` x `Lining::H` cells of one degree), for crossing tests.
struct Lining {
    tris: Vec<[[f32; 3]; 3]>,
    cells: Vec<Vec<u32>>,
}

impl Lining {
    const W: usize = 360;
    const H: usize = 180;

    /// Cell coordinates (fractional) of direction `d` from the centre.
    fn at(d: [f32; 3]) -> (f32, f32) {
        let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-9);
        let x = (d[1].atan2(d[0]) / std::f32::consts::TAU + 0.5) * Self::W as f32;
        let y = ((d[2] / l).clamp(-1.0, 1.0).asin() / std::f32::consts::PI + 0.5) * Self::H as f32;
        (x, y)
    }

    /// Cell ranges (x may run past `W`: it wraps) covering the directions
    /// `c`, with a margin of one cell; every longitude near the poles.
    /// `c` should hold points inside the shape too (a segment or triangle
    /// near a pole reaches higher than its corners).
    fn span(c: &[(f32, f32)]) -> ((i64, i64), (usize, usize)) {
        let w = Self::W as f32;
        let (y0, y1) = c.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q.1), b.max(q.1)));
        let (mut x0, mut x1) = c.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q.0), b.max(q.0)));
        if x1 - x0 > w / 2.0 {
            // across the longitude seam: count the western ones a turn on
            let xs: Vec<f32> = c.iter().map(|q| if q.0 < w / 2.0 { q.0 + w } else { q.0 }).collect();
            x0 = xs.iter().copied().fold(f32::MAX, f32::min);
            x1 = xs.iter().copied().fold(f32::MIN, f32::max);
        }
        let ya = (y0.floor() as i64 - 1).max(0) as usize;
        let yb = (y1.floor() as i64 + 1).min(Self::H as i64 - 1) as usize;
        let all = ya < 6 || yb + 6 >= Self::H || x1 - x0 > w / 2.0;
        let xs = if all { (0, Self::W as i64 - 1) } else { (x0.floor() as i64 - 1, x1.floor() as i64 + 1) };
        (xs, (ya, yb))
    }

    fn new(centre: [f32; 3], tris: Vec<[[f32; 3]; 3]>) -> Lining {
        let mut cells = vec![Vec::new(); Self::W * Self::H];
        for (i, t) in tris.iter().enumerate() {
            // corners, edge midpoints and centre
            let mid = |p: [f32; 3], q: [f32; 3]| [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0, (p[2] + q[2]) / 2.0];
            let g = [(t[0][0] + t[1][0] + t[2][0]) / 3.0, (t[0][1] + t[1][1] + t[2][1]) / 3.0, (t[0][2] + t[1][2] + t[2][2]) / 3.0];
            let pts = [t[0], t[1], t[2], mid(t[0], t[1]), mid(t[1], t[2]), mid(t[2], t[0]), g];
            let c: Vec<(f32, f32)> = pts.iter().map(|p| Self::at([p[0] - centre[0], p[1] - centre[1], p[2] - centre[2]])).collect();
            let ((xa, xb), (ya, yb)) = Self::span(&c);
            for y in ya..=yb {
                for x in xa..=xb {
                    cells[y * Self::W + x.rem_euclid(Self::W as i64) as usize].push(i as u32);
                }
            }
        }
        Lining { tris, cells }
    }

    /// The first crossing of segment `a`-`b` with the hat: its share of
    /// the way from `a`. Only triangles binned in the cells the segment
    /// spans (seen from `centre`) are tested (Moller-Trumbore).
    fn first_hit(&self, centre: [f32; 3], a: [f32; 3], b: [f32; 3]) -> Option<f32> {
        let sub = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        let cross = |p: [f32; 3], q: [f32; 3]| [p[1] * q[2] - p[2] * q[1], p[2] * q[0] - p[0] * q[2], p[0] * q[1] - p[1] * q[0]];
        let dot = |p: [f32; 3], q: [f32; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
        // the directions along the segment (from the centre itself every
        // direction is possible: those of the rest)
        let ends: Vec<(f32, f32)> = (0..=8)
            .map(|i| {
                let f = i as f32 / 8.0;
                [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
            })
            .filter(|p| dot(sub(*p, centre), sub(*p, centre)) > 1e-10)
            .map(|p| Self::at(sub(p, centre)))
            .collect();
        let ((xa, xb), (ya, yb)) = Self::span(&ends);
        let mut ids = Vec::new();
        for y in ya..=yb {
            for x in xa..=xb {
                ids.extend_from_slice(&self.cells[y * Self::W + x.rem_euclid(Self::W as i64) as usize]);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let d = sub(b, a);
        let mut best: Option<f32> = None;
        for i in ids {
            let [v0, v1, v2] = self.tris[i as usize];
            let (e1, e2) = (sub(v1, v0), sub(v2, v0));
            let p = cross(d, e2);
            let det = dot(e1, p);
            if det.abs() < 1e-14 {
                continue;
            }
            let s = sub(a, v0);
            let u = dot(s, p) / det;
            if !(0.0..=1.0).contains(&u) {
                continue;
            }
            let q = cross(s, e1);
            let v = dot(d, q) / det;
            if v < 0.0 || u + v > 1.0 {
                continue;
            }
            let t = dot(e2, q) / det;
            if (0.0..=1.0).contains(&t) && best.is_none_or(|x| t < x) {
                best = Some(t);
            }
        }
        best
    }
}

impl Shell {
    const W: usize = 72;
    const H: usize = 36;
    /// How far hair may stand out of an opening the hat encloses (m).
    const OPENING_BULGE: f32 = 0.01;

    fn cell(d: [f32; 3], r: f32) -> usize {
        let lon = d[1].atan2(d[0]);
        let lat = (d[2] / r).clamp(-1.0, 1.0).asin();
        let x = (((lon / std::f32::consts::TAU + 0.5) * Self::W as f32) as usize).min(Self::W - 1);
        let y = (((lat / std::f32::consts::PI + 0.5) * Self::H as f32) as usize).min(Self::H - 1);
        y * Self::W + x
    }

    /// From surface points of the hat and of the head (RAGE space). Cells
    /// between two covered neighbours are filled, so a coarse mesh leaves
    /// no holes.
    pub fn new(centre: [f32; 3], hat: &[[f32; 3]], head: &[[f32; 3]]) -> Shell {
        let mut r = vec![f32::INFINITY; Self::W * Self::H];
        let mut id = 0u64;
        for p in hat {
            let d = [p[0] - centre[0], p[1] - centre[1], p[2] - centre[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if l < 1e-4 {
                continue;
            }
            let c = Self::cell(d, l);
            r[c] = r[c].min(l);
            id = id.wrapping_mul(0x100_0000_01b3).wrapping_add(l.to_bits() as u64 ^ c as u64);
        }
        let seen = r.clone();
        for y in 0..Self::H {
            for x in 0..Self::W {
                if seen[y * Self::W + x].is_finite() {
                    continue;
                }
                let at = |dx: usize, dy: usize| seen[((y + dy).clamp(1, Self::H) - 1) * Self::W + (x + dx + Self::W - 1) % Self::W];
                // opposite neighbours both covered: a gap in the sampling
                for (a, b) in [(at(0, 1), at(2, 1)), (at(1, 0), at(1, 2)), (at(0, 0), at(2, 2)), (at(2, 0), at(0, 2))] {
                    if a.is_finite() && b.is_finite() {
                        r[y * Self::W + x] = r[y * Self::W + x].min((a + b) / 2.0);
                    }
                }
            }
        }
        // An opening the hat encloses (the gap over a cap's strap) is
        // closed: open is what connects to straight down, where the head is.
        let mut scalp = vec![0.0f32; r.len()];
        for p in head {
            let d = [p[0] - centre[0], p[1] - centre[1], p[2] - centre[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if l > 1e-4 {
                let c = Self::cell(d, l);
                scalp[c] = scalp[c].max(l);
            }
        }
        let mut open = vec![false; r.len()];
        let mut todo: Vec<usize> = (0..Self::W).filter(|&x| !r[x].is_finite()).collect();
        todo.iter().for_each(|&c| open[c] = true);
        while let Some(c) = todo.pop() {
            let (x, y) = (c % Self::W, c / Self::W);
            let mut next = vec![y * Self::W + (x + 1) % Self::W, y * Self::W + (x + Self::W - 1) % Self::W];
            if y > 0 {
                next.push(c - Self::W);
            }
            if y + 1 < Self::H {
                next.push(c + Self::W);
            }
            for n in next {
                if !r[n].is_finite() && !open[n] {
                    open[n] = true;
                    todo.push(n);
                }
            }
        }
        loop {
            let seen = r.clone();
            let mut left = false;
            for c in (0..r.len()).filter(|&c| !seen[c].is_finite() && !open[c]) {
                let (x, y) = (c % Self::W, c / Self::W);
                let near = [(y > 0).then(|| c - Self::W), (y + 1 < Self::H).then(|| c + Self::W), Some(y * Self::W + (x + 1) % Self::W), Some(y * Self::W + (x + Self::W - 1) % Self::W)];
                let v: Vec<f32> = near.iter().flatten().map(|&n| seen[n]).filter(|v| v.is_finite()).collect();
                if v.is_empty() {
                    left = true;
                } else {
                    // no cloth here: the hair fills the opening and stands up to
                    // `OPENING_BULGE` out of it, as hair does through a cap's strap gap
                    r[c] = (v.iter().sum::<f32>() / v.len() as f32 + Self::OPENING_BULGE).max(scalp[c] + 0.006);
                }
            }
            if !left {
                break;
            }
        }
        Shell { centre, r, id, lining: None, scalp, crown: None }
    }

    /// The same shell with the hat's own triangles (RAGE space), for
    /// `press_strands`.
    pub fn with_lining(mut self, tris: Vec<[[f32; 3]; 3]>) -> Shell {
        self.lining = (!tris.is_empty()).then(|| Lining::new(self.centre, tris));
        self
    }

    /// The same shell with the hat's crown fitted as a containment volume
    /// (`Crown::fit`, 6 mm inside the hat's points) for `Groom::settle_in`.
    pub fn with_crown(mut self, hat: &[[f32; 3]]) -> Shell {
        self.crown = Crown::fit(hat, [self.centre[0], self.centre[1]], 0.006);
        self
    }

    /// `press` for strands of `k` points each (strand-major), then, with
    /// the hat's triangles (`with_lining`), a check of every strand from
    /// its root: where a segment crosses the hat, its far point goes back
    /// under the hat, `gap` inside it on the line from the centre (or,
    /// where the segment would still cross, `gap` short of the crossing
    /// along the segment; a point below the hat's edge is tucked in toward
    /// the head instead, `tuck`). The shell alone is coarse (5 degree cells,
    /// blended out toward the hat's edges) and lets a few points through.
    /// Returns how many points moved.
    pub fn press_strands(&self, points: &mut [[f32; 3]], k: usize, gap: f32) -> usize {
        let before = points.to_vec();
        self.press(points, gap);
        if let (Some(l), true) = (&self.lining, k >= 2) {
            let c = self.centre;
            for s in points.chunks_exact_mut(k) {
                for j in 1..k {
                    let (a, b) = (s[j - 1], s[j]);
                    let Some(t) = l.first_hit(c, a, b) else { continue };
                    let under = l.first_hit(c, c, b).and_then(|h| {
                        let len = ((b[0] - c[0]).powi(2) + (b[1] - c[1]).powi(2) + (b[2] - c[2]).powi(2)).sqrt().max(1e-9);
                        let f = (h - gap / len).max(0.0);
                        let q = [c[0] + (b[0] - c[0]) * f, c[1] + (b[1] - c[1]) * f, c[2] + (b[2] - c[2]) * f];
                        l.first_hit(c, a, q).is_none().then_some(q)
                    });
                    // a point below the hat's edge (no hat behind it) that the
                    // way to it from under the hat would cross: tucked in toward
                    // the head until that way is clear, so the rest of the strand
                    // still hangs below the edge instead of being pulled under
                    let under = under.or_else(|| self.tuck(l, a, b, gap));
                    s[j] = under.unwrap_or_else(|| {
                        let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt().max(1e-9);
                        let f = (t - gap / len).max(0.0);
                        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
                    });
                }
            }
        }
        before.iter().zip(points.iter()).filter(|(a, b)| a != b).count()
    }

    /// For `press_strands`: `b` on the line from the centre, as far out as
    /// the segment from `a` to it does not cross the hat, and at least `gap`
    /// over the head there. None where `b` lies behind the hat, the head is
    /// not known in that direction, or no such point is found.
    fn tuck(&self, l: &Lining, a: [f32; 3], b: [f32; 3], gap: f32) -> Option<[f32; 3]> {
        let c = self.centre;
        if l.first_hit(c, c, b).is_some() {
            return None;
        }
        let d = [b[0] - c[0], b[1] - c[1], b[2] - c[2]];
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        let head = self.scalp[Self::cell(d, len.max(1e-9))];
        if head <= 0.0 || len <= head + gap {
            return None;
        }
        let lo = (head + gap) / len;
        (1..=16).map(|i| 1.0 - (1.0 - lo) * i as f32 / 16.0).map(|f| [c[0] + d[0] * f, c[1] + d[1] * f, c[2] + d[2] * f]).find(|q| l.first_hit(c, a, *q).is_none())
    }

    /// Pull the points that lie beyond the hat to `gap` under it. Returns
    /// how many moved.
    pub fn press(&self, points: &mut [[f32; 3]], gap: f32) -> usize {
        let mut n = 0;
        for p in points {
            let d = [p[0] - self.centre[0], p[1] - self.centre[1], p[2] - self.centre[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if l < 1e-4 {
                continue;
            }
            // blend the four cells around the direction; a cell with no
            // hat leaves the point where it is, so the pull fades out at
            // the hat's edge instead of stepping
            let fx = (d[1].atan2(d[0]) / std::f32::consts::TAU + 0.5) * Self::W as f32 - 0.5;
            let fy = ((d[2] / l).clamp(-1.0, 1.0).asin() / std::f32::consts::PI + 0.5) * Self::H as f32 - 0.5;
            let (x0, y0) = (fx.floor(), fy.floor());
            let (tx, ty) = (fx - x0, fy - y0);
            let mut to = 0.0;
            for (dx, dy, w) in [(0, 0, (1.0 - tx) * (1.0 - ty)), (1, 0, tx * (1.0 - ty)), (0, 1, (1.0 - tx) * ty), (1, 1, tx * ty)] {
                let x = (x0 as i64 + dx).rem_euclid(Self::W as i64) as usize;
                let y = (y0 as i64 + dy).clamp(0, Self::H as i64 - 1) as usize;
                to += w * l.min((self.r[y * Self::W + x] - gap).max(0.0));
            }
            if to < l - 1e-5 {
                let k = to / l;
                *p = [self.centre[0] + d[0] * k, self.centre[1] + d[1] * k, self.centre[2] + d[2] * k];
                n += 1;
            }
        }
        n
    }
}

/// Strands interpolated between the guides (`Groom::coat`).
pub struct Coat {
    /// Points per strand.
    pub k: usize,
    /// n x k points, strand-major (RAGE space).
    pub points: Vec<[f32; 3]>,
    /// Per strand: its three guide strands and their weights.
    pub guides: Vec<([u32; 3], [f32; 3])>,
    /// Per strand: unit normal of its root triangle.
    pub normals: Vec<[f32; 3]>,
    /// Per strand: its 2-bit variant (which of four colour ramps the game's
    /// strand shader takes for it).
    pub variants: Vec<u8>,
    /// Per strand: its clump (1-based, numbered in the order grown; 0 for a
    /// scattered strand). In mode 16 the clump is the guide strand + 1.
    pub clumps: Vec<u32>,
    /// Strands the groom stores for the whole piece (sum of c0 + c1).
    pub stored: usize,
}

impl Coat {
    /// The strands in a fixed shuffled order. The viewer draws the first share of a piece's strands at a
    /// distance (the game's strand count rule), and the ray-traced passes keep the first n. The clump
    /// members are grown root triangle by root triangle, so a cut list left whole areas of the scalp bare
    /// (on short hair the crown, where the strands are mostly clump members). Shuffled, every cut keeps an
    /// even spread. The order is the same for every build of the same piece.
    fn interleaved(mut self) -> Coat {
        let (n, k) = (self.guides.len(), self.k);
        if n < 2 || self.points.len() != n * k || [self.normals.len(), self.variants.len(), self.clumps.len()] != [n; 3] {
            return self;
        }
        let hash = |i: u32| {
            let mut x = i.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
            x ^= x >> 16;
            x = x.wrapping_mul(0x7feb_352d);
            x ^= x >> 15;
            x = x.wrapping_mul(0x846c_a68b);
            x ^ (x >> 16)
        };
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| (hash(i as u32), i));
        self.points = order.iter().flat_map(|&i| self.points[i * k..i * k + k].iter().copied()).collect();
        self.guides = order.iter().map(|&i| self.guides[i]).collect();
        self.normals = order.iter().map(|&i| self.normals[i]).collect();
        self.variants = order.iter().map(|&i| self.variants[i]).collect();
        self.clumps = order.iter().map(|&i| self.clumps[i]).collect();
        self
    }
}

/// Cheap test on the system page alone.
pub fn is_groom(sys: &[u8]) -> bool {
    sys.len() >= 0xE0 && sys[0x1A] == TYPE_GROOM && sys.get(0x1C..0x20) == Some(&GROOM_TAG.to_le_bytes()[..])
}

pub fn f16(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1F) as i32;
    let m = (h & 0x3FF) as f32;
    s * match e {
        0 => m / 1024.0 * 2f32.powi(-14),
        31 => f32::INFINITY,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

fn v3(r: &Resource, o: usize) -> [f32; 3] {
    [r.f32(o), r.f32(o + 4), r.f32(o + 8)]
}

/// A hat's crown as a containment volume for the strand settle: the
/// game's containment kind 16 (an ellipsoid, sizes less the point radius,
/// with a cut plane across the up axis), fitted to the hat. Points above
/// the floor plane that lie outside the ellipsoid are pulled back onto it;
/// below the floor (the brim) the hair is free. The game gives hats no
/// such volume (it swaps the hair for a hat variant where the hair item has
/// one); the fit is the viewer's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crown {
    /// The ellipsoid's centre, on the floor plane.
    pub centre: [f32; 3],
    /// Its semi-axes along x, y and z.
    pub axes: [f32; 3],
    /// The floor plane's height (z).
    pub floor: f32,
}

impl Crown {
    /// The crown of a hat (its points, RAGE space, z up) worn over a head
    /// whose top is at `centre` (x, y): the floor is where the hat reaches
    /// out furthest (the brim, or a brimless hat's lower edge), and the
    /// ellipsoid spans the hat's points above it, `gap` inside them. None
    /// for too few points or a crown under 2 cm.
    pub fn fit(hat: &[[f32; 3]], centre: [f32; 2], gap: f32) -> Option<Crown> {
        if hat.len() < 16 {
            return None;
        }
        let out = |p: &[f32; 3]| ((p[0] - centre[0]).powi(2) + (p[1] - centre[1]).powi(2)).sqrt();
        let far = hat.iter().map(out).fold(0.0f32, f32::max);
        // the brim: the points within 15 % of the furthest reach; its height their median
        let mut rim: Vec<f32> = hat.iter().filter(|p| out(p) >= 0.85 * far).map(|p| p[2]).collect();
        rim.sort_by(f32::total_cmp);
        let floor = *rim.get(rim.len() / 2)?;
        // the crown: the points 1 cm and more above the brim
        let crown: Vec<&[f32; 3]> = hat.iter().filter(|p| p[2] > floor + 0.01).collect();
        if crown.len() < 8 {
            return None;
        }
        let ax = crown.iter().map(|p| (p[0] - centre[0]).abs()).fold(0.0f32, f32::max) - gap;
        let ay = crown.iter().map(|p| (p[1] - centre[1]).abs()).fold(0.0f32, f32::max) - gap;
        let az = crown.iter().map(|p| p[2]).fold(f32::MIN, f32::max) - floor - gap;
        (ax > 0.02 && ay > 0.02 && az > 0.02).then_some(Crown { centre: [centre[0], centre[1], floor], axes: [ax, ay, az], floor })
    }

    /// `p` pulled back onto the ellipsoid when it lies above the floor and
    /// outside it (the game's containment: p = c + (p - c) / rho).
    pub fn contain(&self, p: [f32; 3]) -> [f32; 3] {
        if p[2] <= self.floor {
            return p;
        }
        let d = [p[0] - self.centre[0], p[1] - self.centre[1], p[2] - self.centre[2]];
        let rho = (0..3).map(|i| (d[i] / self.axes[i]).powi(2)).sum::<f32>().sqrt();
        if rho <= 1.0 {
            return p;
        }
        [0, 1, 2].map(|i| self.centre[i] + d[i] / rho)
    }
}

/// Decode a groom from a loaded resource (system page and graphics pages).
pub fn parse(r: &Resource) -> Result<Groom> {
    if !is_groom(&r.sys) {
        bail!("not a groom resource");
    }
    let desc = r.sys_off(r.u64(0x70)).ok_or_else(|| anyhow!("no buffer descriptor"))?;
    let base = r.gfx_off(r.u64(desc + 0x18)).ok_or_else(|| anyhow!("no graphics buffer"))?;
    let g = r.gfx.get(base..).ok_or_else(|| anyhow!("graphics buffer outside the pages"))?;
    let gu16 = |o: usize| g.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).unwrap_or(0);
    let gu32 = |o: usize| g.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
    let s = gu16(0x58) as usize;
    let t = gu16(0x5A) as usize;
    let k = gu32(0x5C) as usize;
    if s == 0 || k == 0 || k > 1024 {
        bail!("unexpected groom header (S {s}, K {k})");
    }
    let b = |i: usize| gu32(0x30 + 4 * i) as usize;
    let (b0, b4, b5) = (b(0), b(4), b(5));
    let pts = g.get(b5..b5 + s * k * 8).ok_or_else(|| anyhow!("point section outside the buffer"))?;
    let mut points = Vec::with_capacity(s * k);
    let mut w = Vec::with_capacity(s * k);
    for p in pts.chunks_exact(8) {
        let h = |i: usize| f16(u16::from_le_bytes([p[2 * i], p[2 * i + 1]]));
        points.push([h(0), h(1), h(2)]);
        w.push(h(3));
    }
    let mut roots = Vec::with_capacity(t);
    let mut tri_counts = Vec::new();
    if t > 0 && b4 > 0 {
        let tri = g.get(b4..b4 + t * 6).ok_or_else(|| anyhow!("root triangles outside the buffer"))?;
        let b6 = b(6);
        let counts = if b6 > 0 { g.get(b6..b6 + t * 4) } else { None };
        for (n, c) in tri.chunks_exact(6).enumerate() {
            let i = |j: usize| u16::from_le_bytes([c[2 * j], c[2 * j + 1]]) as u32;
            let v = [i(0), i(1), i(2)];
            if v.iter().all(|&x| (x as usize) < s) {
                roots.push(v);
                if let Some(q) = counts {
                    tri_counts.push([q[4 * n], q[4 * n + 1], q[4 * n + 2], q[4 * n + 3]]);
                }
            }
        }
    }
    let a2 = gu32(0x08) as usize;
    let root_uv = match g.get(a2..a2 + s * 4) {
        Some(u) if a2 > 0 => u.chunks_exact(4).map(|c| [f16(u16::from_le_bytes([c[0], c[1]])), f16(u16::from_le_bytes([c[2], c[3]]))]).collect(),
        _ => Vec::new(),
    };
    let lengths = match g.get(b0..b0 + s * 2) {
        Some(l) if b0 > 0 => l.chunks_exact(2).map(|c| f16(u16::from_le_bytes([c[0], c[1]]))).collect(),
        _ => Vec::new(),
    };
    let nb = r.u32(0x98) as usize;
    let bones = match r.sys_off(r.u64(0xA0)) {
        Some(o) if nb <= 4096 => (0..nb).map(|i| r.u32(o + 4 * i)).collect(),
        _ => Vec::new(),
    };
    let root_box = [v3(r, 0x30), v3(r, 0x40)];
    let gb = [v3(r, 0x50), v3(r, 0x60)];
    let group_box = (gb[0][0] <= gb[1][0] && gb[0][0].is_finite() && gb[1][0].is_finite() && gb[0][0].abs() < 1e30).then_some(gb);
    let width = Some(f16(r.u16(0xF0))).filter(|w| w.is_finite() && *w > 0.0 && *w < 0.01).unwrap_or(0.0);
    let taper: [u8; 16] = r.sys.get(0x110..0x120).and_then(|b| b.try_into().ok()).unwrap_or([255; 16]);
    // strand styles: records of 8 + 4N bytes from graphics header +0x20.
    // System page +0x130 stores `style_samples` (N, u8) and +0x131 stores
    // `style_count` (u8). Coiled/dreadlock style curves intentionally loop
    // backward along arc fraction z, so we prefer the stored dimensions over
    // a monotonic-z scan (keeping the monotonic heuristic only as fallback
    // when the system page lacks those bytes).
    let st = gu32(0x20) as usize;
    let mut styles = Vec::new();
    if st > 0 {
        let end = (0..0x50).step_by(4).map(|o| gu32(o) as usize).filter(|&o| o > st).min().unwrap_or(g.len()).min(g.len());
        let sys_samples = r.sys.get(0x130).copied().unwrap_or(0) as usize;
        let sys_count = r.sys.get(0x131).copied().unwrap_or(0) as usize;
        let stride = 8usize.saturating_add(4usize.saturating_mul(sys_samples));
        if sys_samples >= 2 && sys_count > 0 && st.saturating_add(stride.saturating_mul(sys_count)) <= end {
            for idx in 0..sys_count {
                let o = st + idx * stride;
                let lo = [f16(gu16(o)), f16(gu16(o + 2))];
                let hi = [f16(gu16(o + 4)), f16(gu16(o + 6))];
                if !lo.iter().chain(&hi).all(|x| x.is_finite()) {
                    styles.clear();
                    break;
                }
                let samples = (0..sys_samples).map(|i| gu32(o + 8 + 4 * i)).collect();
                styles.push(Style { lo, hi, samples });
            }
        }
        if styles.is_empty() {
            let mut o = st;
            while o + 12 <= end && styles.len() < 4 {
                let lo = [f16(gu16(o)), f16(gu16(o + 2))];
                let hi = [f16(gu16(o + 4)), f16(gu16(o + 6))];
                let mut samples = Vec::new();
                let mut q = o + 8;
                while q + 4 <= end {
                    let v = gu32(q);
                    if !samples.is_empty() && (v >> 20) < (samples[samples.len() - 1] >> 20) {
                        break;
                    }
                    samples.push(v);
                    q += 4;
                }
                if !(lo.iter().chain(&hi).all(|x| x.is_finite())) || samples.len() < 2 {
                    break;
                }
                // every record of a piece has the same sample count
                if styles.first().is_some_and(|f: &Style| f.samples.len() != samples.len()) {
                    break;
                }
                styles.push(Style { lo, hi, samples });
                o = q;
            }
        }
    }
    let a0 = gu32(0x00) as usize;
    let corners = match g.get(a0..a0 + s * 4) {
        Some(p) if a0 > 0 => p.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(),
        _ => Vec::new(),
    };
    let a1 = gu32(0x04) as usize;
    let guide_tri = match g.get(a1..a1 + s * 4) {
        Some(p) if a1 > 0 => p.chunks_exact(4).map(|c| u16::from_le_bytes([c[0], c[1]]) as u32).collect(),
        _ => Vec::new(),
    };
    let a3 = gu32(0x0C) as usize;
    let pick_steps = match g.get(a3..a3 + s * 4) {
        Some(p) if a3 > 0 => p.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(),
        _ => Vec::new(),
    };
    let a4 = gu32(0x10) as usize;
    let a5 = gu32(0x14) as usize;
    let (skin_bones, skin_weights) = match (g.get(a4..a4 + s * 8), g.get(a5..a5 + s * 8)) {
        (Some(bi), Some(bw)) if a4 > 0 && a5 > 0 => (
            bi.chunks_exact(8).map(|c| c.try_into().unwrap()).collect(),
            bw.chunks_exact(8).map(|c| c.try_into().unwrap()).collect(),
        ),
        _ => (Vec::new(), Vec::new()),
    };
    // style frame angles (+0x24) and style-pick thresholds (+0x28): 4 bytes per guide
    let tw = gu32(0x24) as usize;
    let twist: Vec<[u8; 4]> = if tw > 0 { g.get(tw..tw + s * 4).map_or(Vec::new(), |b| b.chunks_exact(4).map(|q| [q[0], q[1], q[2], q[3]]).collect()) } else { Vec::new() };
    let st_pick = gu32(0x28) as usize;
    let style_steps: Vec<[u8; 4]> = if st_pick > 0 { g.get(st_pick..st_pick + s * 4).map_or(Vec::new(), |b| b.chunks_exact(4).map(|q| [q[0], q[1], q[2], q[3]]).collect()) } else { Vec::new() };
    let b7 = b(7);
    let cull_groups: Vec<u8> = if b7 > 0 && t > 0 { g.get(b7..b7 + t).map_or(Vec::new(), |b| b.to_vec()) } else { Vec::new() };
    let style_at = |o: usize| {
        let v = |i: usize| Some(f16(r.u16(o + 2 * i))).filter(|x| x.is_finite() && x.abs() < 1e4).unwrap_or(0.0);
        crate::hairgen::Style { bend: v(0), fade: v(1), noise: v(2), curl: v(3), noise_freq: v(4), curl_freq: v(5) }
    };
    let style = if r.sys.len() >= 0x110 { [style_at(0xF8), style_at(0x104)] } else { Default::default() };
    // the strand simulation's inputs: B1 (4 bytes per point, the low half float is c) and B2 (a half
    // float per point, the rest length); a groom without them is not simulated
    let (b1, b2) = (b(1), b(2));
    let sim = match (g.get(b1..b1 + s * k * 4), g.get(b2..b2 + s * k * 2)) {
        (Some(cb), Some(lb)) if b1 > 0 && b2 > 0 => {
            let c: Vec<f32> = cb.chunks_exact(4).map(|q| f16(u16::from_le_bytes([q[0], q[1]]))).collect();
            let bend: Vec<f32> = cb.chunks_exact(4).map(|q| f16(u16::from_le_bytes([q[2], q[3]]))).collect();
            let rest: Vec<f32> = lb.chunks_exact(2).map(|q| f16(u16::from_le_bytes([q[0], q[1]]))).collect();
            let ok = c.iter().chain(&rest).all(|x| x.is_finite() && *x >= 0.0 && *x < 1.0e4) && bend.iter().all(|x| x.is_finite());
            // B3: per segment (strand-major, K - 1 per strand) a direction in bytes 0..2 and the offset's
            // length in byte 3 (/600 m); with the character in its bind pose the leash radius is that length
            let b3 = b(3);
            let leash = match g.get(b3..b3 + s * (k - 1) * 4) {
                Some(lb) if b3 > 0 && k > 1 => (0..s * k).map(|i| if i % k == 0 { 0.0 } else { lb[4 * (i / k * (k - 1) + i % k - 1) + 3] as f32 / 600.0 }).collect(),
                _ => Vec::new(),
            };
            let leash_e = (gu32(0x70) >> 16) as u8;
            let velocity_clamping = Some(f16(r.u16(0xF4))).filter(|x| x.is_finite() && *x > 0.0).unwrap_or(65504.0);
            let damping = Some(f16(r.u16(0xF6))).filter(|x| x.is_finite() && *x >= 0.0).unwrap_or(0.0);
            ok.then(|| SimData { c, bend, bend_on: gu32(0x50) & 0x80 != 0, rest, velocity_clamping, damping, leash, leash_e })
        }
        _ => None,
    };
    let driver_bones = if r.sys.len() >= 0xC8 { [0xB8, 0xBC, 0xC0, 0xC4].map(|o| r.u32(o)) } else { [0; 4] };
    let context_preset = if r.sys.len() >= 0xCC { r.u32(0xC8) } else { 0 };
    let lod_preset = if r.sys.len() >= 0xD0 { r.u32(0xCC) } else { 0 };
    let tint_map = if r.sys.len() >= 0x80 { r.u64(0x78) } else { 0 };
    let length_map = if r.sys.len() >= 0x88 { r.u64(0x80) } else { 0 };
    let mat_map = if r.sys.len() >= 0x90 { r.u64(0x88) } else { 0 };
    let (lo, hi) = if r.sys.len() >= 0xF0 { (f16(r.u16(0xEC)), f16(r.u16(0xEE))) } else { (0.0, 0.0) };
    let limit = if lo.is_finite() && hi.is_finite() && lo >= 0.0 && hi > 0.0 { LengthLimit { lo, hi, map: None } } else { LengthLimit::default() };
    Ok(Groom { tint_weight: r.sys.get(0x12C).map_or(1.0, |b| *b as f32 / 255.0), strands: s, points_per_strand: k, points, w, roots, lengths, root_uv, bones, skin_bones, skin_weights, root_box, group_box, tri_counts, width, taper, pick_steps, seed: gu32(0x7C), length_var: [f16(gu16(0x60)), f16(gu16(0x62))], head: g.get(..0xC0).map_or(Vec::new(), |h| h.to_vec()), corners, clump_scale: [0x12A, 0x12B].map(|o| r.sys.get(o).map_or(1.0, |b| *b as f32 / 255.0)), styles, clump_type: r.sys.get(0x12D).copied().unwrap_or(0), guide_tri, twist, style_steps, cull_groups, driver_bones, context_preset, lod_preset, tint_map, length_map, mat_map, limit, curl: style, sim })
}

impl Groom {
    /// The guides as the game's strand simulation leaves them on a still
    /// character, as its close-up variant does (`smh_sim_1`, which the
    /// game runs within the hair LOD presets' SimFeatureCutoff, 15 m on
    /// most; read from its programs by the shader archive work): each guide
    /// hangs from its root under gravity, held to its rest lengths, bent
    /// back toward its stored segment angles and pulled back toward its
    /// stored shape, and is pushed out of the body's colliders (no further
    /// than the depth its stored point has in them: viewer rule). The stored
    /// guides stand in for the game's poses A and B (the guides skinned to
    /// the current pose); the viewer draws the bind pose, so they are the
    /// same.
    ///
    /// Per point k (stored point B, c and rest length L from `SimData`,
    /// a = the point's w, which the groom stores as L / 10; g = (0, 0, -9.8)
    /// m/s^2 as the game's code sets it):
    /// - start: x_k = x_(k-1) + L_k normalize((B_k - B_(k-1)) + c a g)
    ///   (the game's start estimate), then out of the colliders;
    /// - each step: v = damp (v + g dt / 2), x += dt v; x += f (B - x) with
    ///   f = 1 / (1 + a c' / dt^2), c' = c m P the compliance scaled by the
    ///   leash: m = lo + 15 dt (hi - lo) with lo = max(0, 0.8 - 0.00235 E),
    ///   hi = min(2, 1.2 + 0.00235 E), and P = (R / |x - B|)^e with
    ///   e = 3 E / 255 (P = 1 when e = 0), r^e at most 1e6, R the point's
    ///   leash radius (4 a c without B3): a point within R of its stored
    ///   place is pulled less, one beyond it more, and a point with R = 0
    ///   stays where it is stored; out of the colliders; then from the root,
    ///   x_k = x_(k-1) + L_k normalize((x_k - x_(k-1)) + s (x_(k+1) - x_k))
    ///   with s the program's look-ahead when the next segment is
    ///   stretched; then, from the third point on when the bend constraint
    ///   is on, the segment is turned toward its stored angle to the one
    ///   before: the shortest turn q from the stored previous segment to the
    ///   current one, target = q (B_k - B_(k-1)), and
    ///   D = h (target - (x_k - x_(k-1))) goes on x_k and off x_(k-1), with
    ///   h = 0.5 / (1 + a c_b / dt^2) and c_b = B1's high half + 0.3937 x
    ///   127 d^8 (d the collider damping at the point), at least 0.001;
    ///   v from the change of position.
    ///
    /// The roots stay. Runs until no point moves 0.05 mm in a step, or 300
    /// steps, at dt = 0.06 s (the game's substeps at 30 fps; dt enters the
    /// settled shape only through m). The leash radius is the B3 offset's
    /// length after skinning, which in the bind pose is its stored length
    /// (medium confidence in which lengths the game takes). Left out: the
    /// extra velocity damping of the follow-the-leader step and the point
    /// radius against the colliders (both set per instance at run time),
    /// and wind. Returns false
    /// (guides unchanged) when the groom stores no simulation data.
    pub fn settle(&mut self, colliders: Option<&Colliders>) -> bool {
        self.settle_in(colliders, None)
    }

    /// `settle`, with the guides also kept inside a hat's crown
    /// (`Crown::contain`) after the follow-the-leader and bend steps of
    /// every iteration, as the game's containment shapes act.
    pub fn settle_in(&mut self, colliders: Option<&Colliders>, crown: Option<&Crown>) -> bool {
        let Some(sim) = self.sim.as_ref() else { return false };
        let k = self.points_per_strand;
        if k < 2 || sim.c.len() != self.points.len() || sim.rest.len() != self.points.len() || self.w.len() != self.points.len() {
            return false;
        }
        const DT: f32 = 0.06;
        const G: [f32; 3] = [0.0, 0.0, -9.8];
        if !sim.leash.is_empty() && sim.leash.len() != self.points.len() {
            return false;
        }
        // the leash: the exponent and the time scale of the pull from E
        let ex = 3.0 * sim.leash_e as f32 / 255.0;
        let (lo, hi) = ((0.8 - 0.00235 * sim.leash_e as f32).max(0.0), (1.2 + 0.00235 * sim.leash_e as f32).min(2.0));
        let m = lo + 15.0 * DT * (hi - lo);
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let damp = (1.0 - DT * sim.damping).clamp(1.0e-6, 1.0);
        let add = |a: [f32; 3], b: [f32; 3]| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let scale = |a: [f32; 3], f: f32| [a[0] * f, a[1] * f, a[2] * f];
        let len = |a: [f32; 3]| (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
        let unit = |a: [f32; 3], or: [f32; 3]| {
            let l = len(a);
            if l > 1.0e-9 { scale(a, 1.0 / l) } else { or }
        };
        let pose = self.points.clone();
        // A point is pushed out of the colliders only as far as where the
        // groom stores it: the stored guides are the look the hair is made
        // for. Scalp hair rests on the body bound's head capsule (median
        // 0.9 mm inside it over the 843 simulated scalp grooms), but face
        // pieces (sideburns, flyaways, beards) rest well inside it (median
        // 19 mm over 1,343), so pushing them onto it lifts them off the skin.
        let rest: Vec<f32> = colliders.map_or_else(Vec::new, |c| pose.iter().map(|p| c.dist(*p).min(0.0)).collect());
        let out = |i: usize, p: [f32; 3]| colliders.map_or(p, |c| c.push_out_to(p, rest[i]));
        for s in 0..self.strands {
            let at = s * k;
            let b = &pose[at..at + k];
            let a = |j: usize| self.w[at + j].max(0.0);
            let c = |j: usize| sim.c[at + j];
            let l = |j: usize| sim.rest[at + j].max(1.0e-6);
            let radius = |j: usize| if sim.leash.is_empty() { 4.0 * a(j) * c(j) } else { sim.leash[at + j] };
            // the pull toward the stored point at distance `dist`
            let f = |j: usize, dist: f32| {
                let cs = if ex > 0.0 { c(j) * m * (radius(j) / dist.max(1.0e-9)).powf(ex).min(1.0e6) } else { c(j) };
                1.0 / (1.0 + a(j) * cs / (DT * DT))
            };
            // the start estimate
            let mut x = b.to_vec();
            for j in 1..k {
                let dir = unit(add(sub(b[j], b[j - 1]), scale(G, c(j) * a(j))), [0.0, 0.0, -1.0]);
                x[j] = out(at + j, add(x[j - 1], scale(dir, l(j))));
            }
            let mut v = vec![[0.0f32; 3]; k];
            // the root's entry is the whole strand: the look-ahead fades as the remaining length runs out
            let total = l(0);
            for _ in 0..300 {
                let start = x.clone();
                for j in 1..k {
                    v[j] = scale(add(v[j], scale(G, DT * 0.5)), damp);
                    let p = add(start[j], scale(v[j], DT));
                    let p = add(p, scale(sub(b[j], p), f(j, len(sub(p, b[j])))));
                    x[j] = out(at + j, p);
                }
                let mut remaining = total;
                for j in 1..k {
                    let lj = l(j);
                    let ahead = if j + 1 < k {
                        let stretch = len(sub(x[j + 1], x[j])) / l(j + 1) - 1.0;
                        (stretch * 2.0 * (1.0 - lj / remaining.max(1.0e-6)).clamp(0.0, 1.0)).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    remaining -= lj;
                    let toward = if j + 1 < k { add(sub(x[j], x[j - 1]), scale(sub(x[j + 1], x[j]), ahead)) } else { sub(x[j], x[j - 1]) };
                    x[j] = add(x[j - 1], scale(unit(toward, sub(b[j], b[j - 1])), lj));
                    if sim.bend_on && j >= 2 {
                        // the shortest turn from the stored previous segment to the current one, applied to the stored segment
                        let u = unit(sub(b[j - 2], b[j - 1]), [0.0, 0.0, 1.0]);
                        let w = unit(sub(x[j - 2], x[j - 1]), u);
                        let (cq, axis) = (dot(u, w), cross(u, w));
                        let rest = sub(b[j], b[j - 1]);
                        let target = if cq > -0.999 { add(add(scale(rest, cq), cross(axis, rest)), scale(axis, dot(axis, rest) / (1.0 + cq))) } else { rest };
                        let d = colliders.map_or(0.0, |c| c.damp(x[j]));
                        let cb = (sim.bend[at + j].max(0.0) + 0.3937 * (127.0 * d.powi(8)).floor()).max(0.001 * (1.0 / (360.0 * DT)).min(1.0));
                        let h = 0.5 / (1.0 + a(j) * cb / (DT * DT));
                        let delta = scale(sub(target, sub(x[j], x[j - 1])), h);
                        x[j] = add(x[j], delta);
                        x[j - 1] = sub(x[j - 1], delta);
                    }
                }
                if let Some(cr) = crown {
                    for p in x.iter_mut().skip(1) {
                        *p = cr.contain(*p);
                    }
                }
                let mut moved = 0.0f32;
                for j in 1..k {
                    let d = sub(x[j], start[j]);
                    v[j] = scale(d, 1.0 / DT);
                    moved = moved.max(len(d));
                }
                if moved < 5.0e-5 {
                    break;
                }
            }
            self.points[at..at + k].copy_from_slice(&x);
        }
        true
    }

    /// Line-segment indices (pairs) along every strand.
    pub fn segments(&self) -> Vec<u32> {
        let k = self.points_per_strand as u32;
        let mut v = Vec::with_capacity(self.strands * (k as usize).saturating_sub(1) * 2);
        for s in 0..self.strands as u32 {
            for j in 0..k.saturating_sub(1) {
                v.push(s * k + j);
                v.push(s * k + j + 1);
            }
        }
        v
    }
    /// Root triangles as point indices (the first point of each strand).
    pub fn root_indices(&self) -> Vec<u32> {
        let k = self.points_per_strand as u32;
        self.roots.iter().flat_map(|t| t.map(|i| i * k)).collect()
    }
    /// Root UV of each point's strand (zeros when absent).
    pub fn point_uvs(&self) -> Vec<[f32; 2]> {
        let k = self.points_per_strand;
        (0..self.strands * k).map(|i| self.root_uv.get(i / k).copied().unwrap_or([0.0, 0.0])).collect()
    }

    /// Display mesh: two crossed ribbons along every strand (RAGE space).
    /// `half_width` (metres) at the root, tapering to 40 % at the tip; the
    /// taper is a display choice, not from the data. Returns positions,
    /// normals, root UVs and triangle indices.
    pub fn ribbons(&self, half_width: f32) -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u32>) {
        let k = self.points_per_strand;
        let n = self.strands * k * 4;
        let (mut pos, mut nrm, mut uv, mut idx) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::new());
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let norm = |a: [f32; 3]| {
            let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
            if l > 1e-9 { [a[0] / l, a[1] / l, a[2] / l] } else { [0.0, 0.0, 1.0] }
        };
        for s in 0..self.strands {
            let uvs = self.root_uv.get(s).copied().unwrap_or([0.0, 0.0]);
            let base = pos.len() as u32;
            for j in 0..k {
                let p = self.points[s * k + j];
                let t = if k < 2 { [0.0, 0.0, 1.0] } else { norm(sub(self.points[s * k + (j + 1).min(k - 1)], self.points[s * k + j.saturating_sub(1)])) };
                let up = if t[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
                let a = norm(cross(t, up));
                let b = norm(cross(t, a));
                let r = half_width * (1.0 - 0.6 * j as f32 / (k.max(2) - 1) as f32);
                for (side, nv) in [(a, b), (b, a)] {
                    for sg in [-1.0f32, 1.0] {
                        pos.push([p[0] + side[0] * r * sg, p[1] + side[1] * r * sg, p[2] + side[2] * r * sg]);
                        nrm.push(nv);
                        uv.push(uvs);
                    }
                }
            }
            for j in 0..k.saturating_sub(1) as u32 {
                for q in 0..2u32 {
                    let v0 = base + j * 4 + q * 2;
                    let v1 = v0 + 4;
                    idx.extend_from_slice(&[v0, v0 + 1, v1 + 1, v0, v1 + 1, v1]);
                }
            }
        }
        (pos, nrm, uv, idx)
    }

    /// Ribbon GLB with one plain material of colour `rgb` (linear).
    pub fn ribbon_glb(&self, name: &str, half_width: f32, rgb: [f32; 3], extras: serde_json::Value) -> Vec<u8> {
        let (positions, normals, uv, indices) = self.ribbons(half_width);
        let prim = crate::gltf::TriPrim { name: name.to_string(), positions, normals: Some(normals), tangents: None, uvs: vec![uv], colors: None, colors1: None, regions: None, tint: None, indices, material: Some(0), joints: None, weights: None, joints1: None, weights1: None, morphs: Vec::new() };
        let mat = crate::gltf::Material {
            name: "hair".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({"doubleSided": true, "pbrMetallicRoughness": {"baseColorFactor": [rgb[0], rgb[1], rgb[2], 1.0], "metallicFactor": 0.0, "roughnessFactor": 0.55}}),
            extras: serde_json::json!({"note": "display ribbons; colour chosen, not from the data"}),
        };
        crate::gltf::mesh_glb(name, &[crate::gltf::NodeGroup { name: name.to_string(), prims: vec![prim] }], &[mat], &[], extras)
    }

    /// Strands the groom stores for the piece: the sum of c0 + c1 over the
    /// root triangles (0 without B6).
    pub fn stored_strands(&self) -> usize {
        self.tri_counts.iter().map(|c| c[0] as usize).sum::<usize>() + self.stored_clumped()
    }

    /// Whether every clump follows one guide (mode 16), not a blend of three.
    fn single_guide_clumps(&self) -> bool {
        self.clump_type == 1 && self.guide_tri.len() == self.strands && self.corners.len() == self.strands && self.strands > 0
    }

    /// The clumped strands of the piece. Where clumps follow single guides
    /// their number is stored per guide (`corners` byte 0): its sum equals
    /// the game's own total (system +0xD4) on 321 of 325 pieces of the
    /// hairstyles sold, while the sum of c1 is often a third of it.
    fn stored_clumped(&self) -> usize {
        let per_guide = if self.single_guide_clumps() { self.corners.iter().map(|c| c[0] as usize).sum() } else { 0 };
        if per_guide > 0 { per_guide } else { self.tri_counts.iter().map(|c| c[1] as usize).sum() }
    }

    /// How many shape records a strand picks from (header +0x54, low byte;
    /// all of them when it holds none or does not divide them).
    fn shapes_per_set(&self) -> usize {
        let n = self.styles.len().max(1);
        match self.head.get(0x54).map(|&b| b as usize) {
            Some(b) if b > 0 && n % b == 0 => b,
            _ => n,
        }
    }

    /// Whether the style shape pass will run on generated strands (matching
    /// `coat_with_mat_map`: active when stored shapes exist and either `twist`
    /// is populated or `SIXNG_STYLE` overrides it with a positive strength).
    fn style_active(&self) -> bool {
        if self.styles.is_empty() {
            return false;
        }
        let k_style = std::env::var("SIXNG_STYLE").ok().map(|v| v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0));
        let strength = k_style.unwrap_or(1.0);
        !(strength <= 0.0 || (k_style.is_none() && self.twist.len() != self.strands))
    }

    /// How many times each strand is drawn, once per set of shapes.
    pub fn shape_sets(&self) -> usize {
        self.styles.len().max(1) / self.shapes_per_set()
    }

    /// Total strands emitted at full density: `stored_strands * shape_sets`
    /// when the style shape pass is active (accounting for multi-set shapes
    /// such as braids), or `stored_strands` otherwise.
    pub fn grown_strands(&self) -> usize {
        let sets = if self.style_active() { self.shape_sets() } else { 1 };
        self.stored_strands().saturating_mul(sets)
    }

    /// Load the groom's length limit map (`sys +0x80`) from `game_root` when
    /// one is referenced and not yet loaded.
    pub fn load_length_map(&mut self, game_root: &std::path::Path) {
        if self.length_map != 0 && self.limit.map.is_none() {
            self.limit.map = MatMap::load(game_root, self.length_map).map(std::sync::Arc::new);
        }
    }

    /// Points of a grown strand: the guides', or as many as the stored shapes
    /// have steps if that is more (when the style shape pass is active). The
    /// game's own count for shaped strands is set at run time; the shapes'
    /// steps are what it can show.
    pub fn grown_points(&self) -> usize {
        if !self.style_active() || self.points_per_strand < 2 {
            return self.points_per_strand;
        }
        let most = self.styles.iter().map(|s| s.samples.len()).max().unwrap_or(0);
        self.points_per_strand.max(most)
    }

    /// The coat the game grows from the guides, by the arithmetic of its
    /// strand generation program (`hairgen`). Two populations:
    ///
    /// - Scattered strands (c0 per triangle): strand `i` picks its root
    ///   triangle by hash, weighted by c0, takes a hashed point in it, and
    ///   is the blend of the triangle's three guides cut at its own length.
    /// - Clumped strands (c1 per triangle, in c2 clumps): each clump has a
    ///   hashed centre point in the triangle whose guide blend G(t) is the
    ///   clump's centre line. A member starts at an offset T (one of the
    ///   program's 64 table entries, `hairgen::TABLE`) of the clump radius R (per-guide byte 1,
    ///   mm) in the root triangle's plane (axes: the centre line's heading
    ///   and its cross with the normal, fixed for the whole strand), and is
    ///   walked toward G(t) + (1 - p(t)) R T with the centre line's segment
    ///   lengths, where
    ///   p is the 16-step pull profile at graphics header +0x90 (255 = on
    ///   the centre line). Read from the program's clump variant by the
    ///   shader archive work (medium confidence); the hashes and the offset
    ///   table are the viewer's own, with the same spread. The two axes
    ///   are scaled by `clump_scale` (hair modifiers that change it at run
    ///   time are not applied). With graphics header +0xA8 = 3
    ///   the game takes the root normal from a per-vertex table at +0xBC
    ///   when that offset is set; it does not change the clump shape, and
    ///   the viewer keeps the triangle's normal.
    ///
    /// A piece without the clump bytes grows its clumped strands on their
    /// centre lines. `share` of each population is grown: the game's own
    /// count is a run-time number, and so is the scale of the density byte
    /// (here the densest triangle always takes a strand). Same strands for
    /// the same groom and share. Empty without B6.
    ///
    /// Every strand then gets the game's noise and curl
    /// (`hairgen::apply_style`, the groom's first curl group) on its grown
    /// or walked points, with its own seed and length draw. Its frame axis
    /// is a direction in the root's surface plane, as in the game (the
    /// game's exact direction is not read; see `hairgen::apply_style`). The
    /// style record pass comes after it.
    pub fn coat(&self, share: f32) -> Coat {
        self.coat_with_mat_map(share, None, None)
    }

    /// `coat`, with the style pass damped against `colliders`.
    pub fn coat_with(&self, share: f32, colliders: Option<&Colliders>) -> Coat {
        self.coat_with_mat_map(share, colliders, None)
    }

    /// `coat_with`, also sampling `mat_map` (from `sys+0x88` or a wardrobe
    /// `MaterialMapPreset`) at each strand's blended `root_uv` to override
    /// per-guide `pick_steps` when assigning its 2-bit variant.
    pub fn coat_with_mat_map(&self, share: f32, colliders: Option<&Colliders>, mat_map: Option<&MatMap>) -> Coat {
        use crate::hairgen;
        let k = self.points_per_strand;
        let mut c = Coat { k: self.grown_points(), points: Vec::new(), guides: Vec::new(), normals: Vec::new(), variants: Vec::new(), clumps: Vec::new(), stored: self.grown_strands() };
        let share = share.clamp(0.0, 1.0);
        if share <= 0.0 || k == 0 || self.tri_counts.len() != self.roots.len() || self.roots.is_empty() {
            return c;
        }
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let scale = |a: [f32; 3], f: f32| [a[0] * f, a[1] * f, a[2] * f];
        let unit = |a: [f32; 3], or: [f32; 3]| {
            let l = dot(a, a).sqrt();
            if l > 1e-12 { scale(a, 1.0 / l) } else { or }
        };
        // the triangle's normal and the blended guide curve at weights w
        let normal = |t: [u32; 3]| {
            let g = t.map(|x| x as usize * k);
            unit(cross(sub(self.points[g[1]], self.points[g[0]]), sub(self.points[g[2]], self.points[g[0]])), [0.0, 0.0, 1.0])
        };
        let blend = |t: [u32; 3], w: [f32; 3], j: usize| {
            let g = t.map(|x| x as usize * k);
            let (a, b, d) = (self.points[g[0] + j], self.points[g[1] + j], self.points[g[2] + j]);
            [a[0] * w[0] + b[0] * w[1] + d[0] * w[2], a[1] * w[0] + b[1] * w[1] + d[1] * w[2], a[2] * w[0] + b[2] * w[1] + d[2] * w[2]]
        };
        let mix = |t: [u32; 3], w: [f32; 3], f: &dyn Fn(usize) -> f32| f(t[0] as usize) * w[0] + f(t[1] as usize) * w[1] + f(t[2] as usize) * w[2];
        // without stored lengths the strand is not cut
        // the longest a strand rooted at weights w may be
        let limit = |t: [u32; 3], w: [f32; 3]| self.limit.at((self.root_uv.len() == self.strands).then(|| [0usize, 1].map(|q| mix(t, w, &|s| self.root_uv[s][q]))));
        let length = |t: [u32; 3], w: [f32; 3], d: f32| if self.lengths.len() == self.strands { hairgen::length(mix(t, w, &|s| self.lengths[s]).min(limit(t, w)), d, self.length_var) } else { f32::MAX };
        let steps = |t: [u32; 3], w: [f32; 3]| -> [f32; 3] {
            if let Some(mm) = mat_map {
                if self.root_uv.len() == self.strands {
                    let a = self.root_uv[t[0] as usize];
                    let b = self.root_uv[t[1] as usize];
                    let d = self.root_uv[t[2] as usize];
                    let u = a[0] * w[0] + b[0] * w[1] + d[0] * w[2];
                    let v = a[1] * w[0] + b[1] * w[1] + d[1] * w[2];
                    return mm.sample_steps(u, v);
                }
            }
            [0usize, 1, 2].map(|q| mix(t, w, &|s| self.pick_steps.get(s).map_or([64u8, 128, 191][q], |b| b[q]) as f32) / 255.0)
        };

        // the style pass: the stored style shape laid over every generated
        // strand in a frame that turns along it. The strand's style is picked by the generator (not read); here by
        // its variant draw among the stored records. The collider damping
        // (`Colliders`) keeps the offsets small near the skin.
        let swap = std::env::var_os("SIXNG_STYLE_SWAP").is_some();
        // On by default where the piece stores its frame angles (header
        // +0x24), at the game's normal strength 1. SIXNG_STYLE=<k> sets the
        // strength (0 = off) and also applies it to pieces without the
        // table (frame: the root normal, not the game's).
        let k_style = std::env::var("SIXNG_STYLE").ok().map(|v| v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0));
        let strength = k_style.unwrap_or(1.0);
        let off = strength <= 0.0 || (k_style.is_none() && self.twist.len() != self.strands);
        // per point: damped near the colliders (none: the strength alone)
        let weight = |p: [f32; 3]| colliders.map_or(strength, |c| c.weight(p, strength));
        // the generator's noise and curl (feature 128), on the output points
        let [curl, lock_curl] = self.curl;
        // The frame axis, as the game's generator writes it into every
        // strand point: a direction in the root triangle's plane (`frame`,
        // below), kept square to the strand and turned about it by an angle
        // interpolated at 3u between four knots, each the root guides'
        // blend of their +0x24 bytes. Without the table: the root normal.
        // SIXNG_STYLE_TWIST=-1 turns the other way.
        let twist_sign = std::env::var("SIXNG_STYLE_TWIST").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0);
        // Writes the finished strand into the coat, once for every set of
        // shapes: the game draws a strand's sets side by side (a braid's
        // plaits), each set as many records as header +0x54 counts, and the
        // strand's pick chooses within the set. Returns how many it wrote.
        if off {
            c.k = k;
        }
        let (fine, per) = (c.k, self.shapes_per_set());
        let style = |out: &mut Vec<[f32; 3]>, pts: &[[f32; 3]], nr: [f32; 3], d: f32, pick: f32, guides: &[(usize, f32)], frame: Option<([f32; 3], bool)>| -> usize {
            if off || self.styles.is_empty() {
                out.extend_from_slice(pts);
                return 1;
            }
            let own = if self.style_steps.len() == self.strands {
                let steps = [0usize, 1, 2].map(|q| {
                    guides.iter().map(|&(g, w)| w * (self.style_steps[g][q] as f32 / 255.0)).sum::<f32>()
                });
                (hairgen::variant(pick, steps) as usize).min(per - 1)
            } else {
                ((pick * per as f32) as usize).min(per - 1)
            };
            let sets = self.shape_sets();
            if self.twist.len() != self.strands {
                for set in 0..sets {
                    out.extend(self.styles[set * per + own].shaped(pts, fine, &|_| nr, swap, false, &weight));
                }
                return sets;
            }
            let knots = [0usize, 1, 2, 3].map(|q| guides.iter().map(|&(g, w)| w * (self.twist[g][q] as f32 * (std::f32::consts::TAU / 255.0) - std::f32::consts::PI)).sum::<f32>());
            let e1 = unit(cross(nr, if nr[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] }), [1.0, 0.0, 0.0]);
            let e2 = cross(nr, e1);
            let phi = (d * 7919.0).fract() * std::f32::consts::TAU;
            let mirrored = frame.is_some_and(|f| f.1);
            let r0 = frame.map(|f| f.0).unwrap_or([e1[0] * phi.cos() + e2[0] * phi.sin(), e1[1] * phi.cos() + e2[1] * phi.sin(), e1[2] * phi.cos() + e2[2] * phi.sin()]);
            let tangents: Vec<[f32; 3]> = {
                let n = pts.len();
                (0..n).map(|j| unit(sub(pts[(j + 1).min(n - 1)], pts[j.saturating_sub(1)]), nr)).collect()
            };
            // squared to each point's heading from the point before, so it
            // never flips where the strand turns back on its root
            let carried: Vec<[f32; 3]> = tangents.iter().scan(r0, |n, &t| { *n = unit(sub(*n, scale(t, dot(*n, t))), unit(cross(t, nr), *n)); Some(*n) }).collect();
            let axis = |z: f32| {
                let x = z * 3.0;
                let s = (x as usize).min(2);
                let th = twist_sign * (knots[s] + (knots[s + 1] - knots[s]) * (x - s as f32));
                let at = ((z * (tangents.len() - 1) as f32).round() as usize).min(tangents.len() - 1);
                let (t, n) = (tangents[at], carried[at]);
                let b = cross(t, n);
                [n[0] * th.cos() + b[0] * th.sin(), n[1] * th.cos() + b[1] * th.sin(), n[2] * th.cos() + b[2] * th.sin()]
            };
            for set in 0..sets {
                out.extend(self.styles[set * per + own].shaped(pts, fine, &axis, swap, mirrored, &weight));
            }
            sets
        };
        // the noise and curl frame's in-plane root direction (`hairgen::apply_style`): square to the
        // strand's heading in the root triangle's plane (its first segment, else the triangle's first
        // edge), so it stays clear of the tangent where hair lies along the scalp
        let plane_axis = |pts: &[[f32; 3]], t: [u32; 3]| {
            let nr = normal(t);
            let g0 = self.points[t[0] as usize * k];
            let edge = unit(sub(self.points[t[1] as usize * k], g0), [1.0, 0.0, 0.0]);
            let head = pts.get(1).map_or([0.0; 3], |p| sub(*p, pts[0]));
            let in_plane = sub(head, scale(nr, dot(head, nr)));
            let heading = unit(if dot(in_plane, in_plane) > 1e-12 { in_plane } else { sub(edge, scale(nr, dot(edge, nr))) }, edge);
            unit(cross(nr, heading), heading)
        };
        // where a style shape's frame starts (header +0x50, low 3 bits): the
        // root triangle's edge, the strand's or clump's own axis, or a table
        // direction by the strand's (2) or the clump's (3) hash
        let frame_mode = self.head.get(0x50).map_or(2, |b| b & 7);
        // (and by the same hash's next draw, whether the shape is mirrored)
        let frame = |t: [u32; 3], own: [f32; 3], strand: u32, lock: u32| -> ([f32; 3], bool) {
            let nr = normal(t);
            let e = sub(self.points[t[1] as usize * k], self.points[t[0] as usize * k]);
            let edge = unit(sub(e, scale(nr, dot(e, nr))), [1.0, 0.0, 0.0]);
            let hash = match frame_mode { 0 => return (edge, false), 1 => return (own, false), 3 => lock, _ => strand };
            let mut d = hairgen::Draws(hairgen::pcg_bits(hash.wrapping_add(1)));
            let [x, y] = d.turn();
            let mirrored = (d.next() * 16_777_216.0) as u32 & 1 == 1;
            let side = cross(nr, edge);
            (unit([x * edge[0] + y * side[0], x * edge[1] + y * side[1], x * edge[2] + y * side[2]], edge), mirrored)
        };
        // scattered strands
        let density: Vec<u8> = self.tri_counts.iter().map(|q| q[0]).collect();
        let top = density.iter().copied().max().unwrap_or(0);
        let n = (density.iter().map(|&d| d as f32).sum::<f32>() * share).round() as usize;
        if top > 0 {
            for i in 0..n as u32 {
                let (ti, v20) = hairgen::pick(i, &density, 1.0 / top as f32);
                let t = self.roots[ti];
                let (seed, w) = hairgen::seed_bary(ti as u32, self.seed, v20);
                let mut draws = hairgen::Draws(seed);
                let (d_len, d_rec, d_var) = (draws.next(), draws.next(), draws.next());
                let mut path: Vec<[f32; 3]> = (0..k).map(|j| blend(t, w, j)).collect();
                if curl.bend != 0.0 {
                    let g = t.map(|x| self.points[x as usize * k]);
                    let e1 = unit(sub(g[1], g[0]), [1.0, 0.0, 0.0]);
                    let e = sub(g[2], g[0]);
                    let e2 = unit(sub(e, scale(e1, dot(e, e1))), cross(normal(t), e1));
                    hairgen::lean(&mut path, curl.bend, hairgen::Draws(seed).turn(), e1, e2);
                }
                let mut line = hairgen::grow(k, length(t, w, d_len), |j| path[j]);
                let ax = plane_axis(&line, t);
                hairgen::apply_style(&mut line, &curl, seed, d_len, ax);
                let copies = style(&mut c.points, &line, normal(t), d_var, d_rec, &[(t[0] as usize, w[0]), (t[1] as usize, w[1]), (t[2] as usize, w[2])], Some(frame(t, ax, seed, seed)));
                for _ in 0..copies {
                    c.normals.push(normal(t));
                    c.guides.push((t, w));
                    c.variants.push(hairgen::variant(d_var, steps(t, w)));
                    c.clumps.push(0);
                }
            }
        }

        // clumped strands
        // the four seeds a clumped strand picks its shared noise and curl from
        let seeds: [u32; 4] = std::array::from_fn(|i| self.head.get(0x80 + 4 * i..0x84 + 4 * i).map_or(i as u32, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        let profile: [f32; 16] = match self.head.get(0x90..0xA0) {
            Some(b) => std::array::from_fn(|i| b[i] as f32 / 255.0),
            None => [1.0; 16],
        };
        let pull = |f: f32| {
            let x = f.clamp(0.0, 1.0) * 15.0;
            let i = (x as usize).min(14);
            profile[i] + (profile[i + 1] - profile[i]) * (x - i as f32)
        };
        // a member: the clump's centre line cut at `len`, set aside by one
        // fixed offset that the pull profile (over the clump's length) scales
        #[allow(clippy::too_many_arguments)]
        let walk = |out: &mut Vec<[f32; 3]>, centre: &[[f32; 3]], fa: [f32; 3], fb: [f32; 3], radius: f32, tx: f32, ty: f32, len: f32, lock_len: f32| {
            let total: f32 = centre.windows(2).map(|p| { let e = sub(p[1], p[0]); dot(e, e).sqrt() }).sum::<f32>().min(lock_len).max(1e-6);
            let aside = |p: [f32; 3], f: f32| {
                let r = (1.0 - pull(f)) * radius;
                [p[0] + r * (tx * fa[0] + ty * fb[0]), p[1] + r * (tx * fa[1] + ty * fb[1]), p[2] + r * (tx * fa[2] + ty * fb[2])]
            };
            let mut p = centre[0];
            out.push(aside(p, 0.0));
            let (mut arc, mut used) = (0.0f32, 0.0f32);
            for j in 1..centre.len() {
                let e = sub(centre[j], centre[j - 1]);
                let seg = dot(e, e).sqrt();
                arc += seg;
                let to = sub(centre[j], p);
                let far = dot(to, to).sqrt();
                let step = far.min((len - used).max(0.0));
                let step = if step > 0.000_976_562_5 { step } else { 0.0 };
                used += step;
                let dir = unit(to, [0.0; 3]);
                p = [p[0] + dir[0] * step, p[1] + dir[1] * step, p[2] + dir[2] * step];
                out.push(aside(p, arc / total));
            }
        };
        // the whole clump leans by its style group's first number: every
        // segment of the centre line is pushed toward the clump's own table
        // direction, in axes squared to the line as it goes
        let lean = |centre: &mut Vec<[f32; 3]>, side: [f32; 3], tri: u32, clump: u32| {
            if lock_curl.bend == 0.0 {
                return;
            }
            let mut d = hairgen::Draws(hairgen::lock_seed(&seeds, tri, clump, 0));
            let [tx, ty] = d.turn();
            let (mut a, mut p, old) = (side, centre[0], centre.clone());
            let mut t = unit(sub(old[1.min(old.len() - 1)], old[0]), [0.0, 0.0, 1.0]);
            for j in 1..old.len() {
                let e = sub(old[j], old[j - 1]);
                let seg = dot(e, e).sqrt();
                a = unit(sub(a, scale(t, dot(a, t))), a);
                let b = cross(a, t);
                let q = seg * lock_curl.bend;
                t = unit([e[0] + q * (tx * a[0] + ty * b[0]), e[1] + q * (tx * a[1] + ty * b[1]), e[2] + q * (tx * a[2] + ty * b[2])], t);
                p = [p[0] + t[0] * seg, p[1] + t[1] * seg, p[2] + t[2] * seg];
                centre[j] = p;
            }
        };
        // the clump's axes in the root plane: across its heading, and along it
        let axes = |centre: &[[f32; 3]], t: [u32; 3]| {
            let fa = plane_axis(centre, t);
            (fa, unit(cross(fa, normal(t)), [0.0, 1.0, 0.0]))
        };
        // Project a child root onto its scalp triangle to get clamped barycentric weights for UV/colour/skin.
        let tri_bary = |t: [u32; 3], p: [f32; 3], fallback_idx: usize| -> [f32; 3] {
            let (a, b, c_pt) = (self.points[t[0] as usize * k], self.points[t[1] as usize * k], self.points[t[2] as usize * k]);
            let (v0, v1, v2) = (sub(b, a), sub(c_pt, a), sub(p, a));
            let (d00, d01, d11) = (dot(v0, v0), dot(v0, v1), dot(v1, v1));
            let denom = d00 * d11 - d01 * d01;
            if denom.abs() > 1e-12 {
                let (d20, d21) = (dot(v2, v0), dot(v2, v1));
                let v = (d11 * d20 - d01 * d21) / denom;
                let w = (d00 * d21 - d01 * d20) / denom;
                let u = 1.0 - v - w;
                let clamped = [u.max(0.0), v.max(0.0), w.max(0.0)];
                let sum = clamped[0] + clamped[1] + clamped[2];
                if sum > 1e-9 {
                    return [clamped[0] / sum, clamped[1] / sum, clamped[2] / sum];
                }
            }
            match t.iter().position(|&x| x as usize == fallback_idx) {
                Some(0) => [1.0, 0.0, 0.0],
                Some(1) => [0.0, 1.0, 0.0],
                Some(_) => [0.0, 0.0, 1.0],
                None => [1.0 / 3.0; 3],
            }
        };
        let clump_seed = self.head.get(0x80..0x84).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) ^ self.seed;
        // Lengths vary in two steps (the clump programs read header +0x64 and
        // +0x68, never the scattered strands' +0x60): the clump as a whole,
        // by its own hash, then each strand of it. The pull profile runs
        // over the clump's length.
        let var = |o: usize| match self.head.get(o..o + 4) {
            Some(b) if b != [0; 4] => [f16(u16::from_le_bytes([b[0], b[1]])), f16(u16::from_le_bytes([b[2], b[3]]))],
            _ => [0.0, 1.0],
        };
        let (lock_var, member_var) = (var(0x64), var(0x68));
        let lock_length = |blend: f32, tri: u32, clump: u32| {
            let mut d = hairgen::Draws(hairgen::lock_seed(&seeds, tri, clump, 0));
            d.next(); // the clump's frame direction
            hairgen::length(blend, d.next(), lock_var)
        };
        // the draw a clump picks its style record by, after its direction and length
        let third = |seed: u32| { let mut d = hairgen::Draws(seed); d.next(); d.next(); d.next() };
        let mode16 = self.single_guide_clumps();
        if mode16 {
            // Mode 16 (`smh_gen_16`): single-guide clump transport. Allocates `n16` strands
            // deterministically across guides in proportion to `corners[g][0]` (density byte 0,
            // falling back to uniform weight when all are 0) via largest-remainder apportionment
            // with a spatial-hash tie-breaker. Unlike random-with-replacement sampling (which
            // drops ~13-37% of unit- and low-count eyelash/eyebrow guides to zero strands), every
            // weighted guide receives its authored share cleanly.
            let total = self.stored_clumped();
            let n16 = (total as f32 * share).round() as u32;
            let sum_w: u64 = self.corners.iter().map(|q| q[0] as u64).sum();
            let den: u64 = if sum_w > 0 { sum_w } else { self.strands as u64 };
            let mut counts = vec![0u32; self.strands];
            let mut rems: Vec<(u64, u32, usize)> = Vec::with_capacity(self.strands);
            let mut assigned = 0u32;
            for g in 0..self.strands {
                let wg = if sum_w > 0 { self.corners[g][0] as u64 } else { 1 };
                if wg == 0 {
                    continue;
                }
                let num = wg * n16 as u64;
                let base = (num / den) as u32;
                let rem = num % den;
                counts[g] = base;
                assigned += base;
                if rem > 0 {
                    let mut h = clump_seed ^ (g as u32).wrapping_mul(0x9e37_79b9);
                    h ^= h >> 16;
                    h = h.wrapping_mul(0x7feb_352d);
                    h ^= h >> 15;
                    rems.push((rem, h, g));
                }
            }
            let left = n16.saturating_sub(assigned) as usize;
            if left > 0 && !rems.is_empty() {
                rems.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                for &(_, _, g) in rems.iter().take(left) {
                    counts[g] += 1;
                }
            }
            let mut m = 0u32;
            for (idx, count) in counts.into_iter().enumerate() {
                if count == 0 {
                    continue;
                }
                let Some(&t) = self.roots.get(self.guide_tri[idx] as usize) else {
                    m = m.wrapping_add(count);
                    continue;
                };
                let nr = normal(t);
                let mut centre: Vec<[f32; 3]> = self.points[idx * k..idx * k + k].to_vec();
                let (fa, fb) = axes(&centre, t);
                // (these clumps are numbered by their guide alone)
                lean(&mut centre, fa, 0, idx as u32);
                let radius = 0.001 * self.corners[idx][1] as f32;
                let lock_len = if self.lengths.len() == self.strands { lock_length(self.lengths[idx].min(self.limit.at(self.root_uv.get(idx).copied())), 0, idx as u32) } else { f32::MAX };
                for _ in 0..count {
                    let mseed = clump_seed ^ m.wrapping_mul(0x9e37_79b9).wrapping_add(0x7f4a_7c15);
                    m = m.wrapping_add(1);
                    let mut draws = hairgen::Draws(mseed);
                    let place = draws.turn();
                    let (tx, ty) = (place[0] * self.clump_scale[0], place[1] * self.clump_scale[1]);
                    let (d_len, d_var) = (draws.next(), draws.next());
                    let len = if lock_len < f32::MAX { hairgen::length(lock_len, d_len, member_var) } else { f32::MAX };
                    let mut line = Vec::with_capacity(k);
                    walk(&mut line, &centre, fa, fb, radius, tx, ty, len, lock_len);
                    let root_pt = line[0];
                    let shared = hairgen::lock_seed(&seeds, self.guide_tri[idx] as u32, idx as u32, mseed);
                    hairgen::apply_style(&mut line, &lock_curl, shared, hairgen::Draws(shared).next(), fa);
                    let whole = hairgen::lock_seed(&seeds, 0, idx as u32, 0);
                    let copies = style(&mut c.points, &line, nr, d_var, third(whole), &[(idx, 1.0)], Some(frame(t, fa, mseed, whole)));
                    // scalp triangle barycentrics at the child's root (for scalp UV/colour/skin)
                    let w = tri_bary(t, root_pt, idx);
                    for _ in 0..copies {
                        c.normals.push(nr);
                        c.guides.push((t, w));
                        c.variants.push(hairgen::variant(d_var, steps(t, w)));
                        c.clumps.push(idx as u32 + 1);
                    }
                }
            }
            return c.interleaved();
        }
        // Hashed clumps (`smh_gen_2`, `130`): the program puts a clump's root
        // by the clump's own seed, and takes strands for it in proportion to
        // the density its guides have there (corner byte 0, blended).
        let hashed = self.clump_type == 0 && self.corners.len() == self.strands;
        let root_of = |ti: usize, ck: u32| hairgen::root_bary(hairgen::lock_seed(&seeds, ti as u32, ck, 0));
        let dense = |t: [u32; 3], b: [f32; 3]| mix(t, b, &|s| self.corners[s][0] as f32);
        let all: f32 = if hashed { self.roots.iter().zip(&self.tri_counts).enumerate().map(|(ti, (&t, q))| (0..q[2] as u32).map(|ck| dense(t, root_of(ti, ck))).sum::<f32>()).sum() } else { 0.0 };
        let by_density = (all > 0.0).then(|| self.tri_counts.iter().map(|q| q[1] as f32).sum::<f32>() / all);
        let mut acc = 0.0f64;
        let mut clump_id = 0u32;
        for (ti, (&t, q)) in self.roots.iter().zip(&self.tri_counts).enumerate() {
            let (members, clumps) = (q[1] as u32, if self.clump_type == 2 { 1 } else if by_density.is_some() { q[2] as u32 } else { q[2].max(1) as u32 });
            if members == 0 && by_density.is_none() {
                continue;
            }
            let nr = normal(t);
            for ck in 0..clumps {
                clump_id += 1;
                let (cseed, hashed_b) = hairgen::seed_bary(ti as u32, clump_seed, ck.wrapping_mul(0x9e37_79b9) ^ 0x5bd1_e995);
                let b = if self.clump_type == 2 { [1.0 / 3.0; 3] } else if hashed { root_of(ti, ck) } else { hashed_b };
                // centroid clumps store their radius on the triangle
                let radius = 0.001 * if self.clump_type == 2 { q[3] as f32 } else { mix(t, b, &|s| self.corners.get(s).map_or(0.0, |c| c[1] as f32)) };
                let mut centre: Vec<[f32; 3]> = (0..k).map(|j| blend(t, b, j)).collect();
                let (fa, fb) = axes(&centre, t);
                lean(&mut centre, fa, ti as u32, ck);
                let whole = hairgen::lock_seed(&seeds, ti as u32, ck, 0);
                // how many strands of the grown share are this clump's
                acc += share as f64 * by_density.map_or((members / clumps + u32::from(ck < members % clumps)) as f64, |f| (f * dense(t, b)) as f64);
                let m = (acc + 1e-6).floor() as u32;
                acc -= m as f64;
                let lock_len = if self.lengths.len() == self.strands { lock_length(mix(t, b, &|s| self.lengths[s]).min(limit(t, b)), ti as u32, ck) } else { f32::MAX };
                for mi in 0..m {
                    let mseed = cseed.wrapping_add(mi.wrapping_mul(0x2545_f491));
                    let mut draws = hairgen::Draws(mseed);
                    let place = draws.turn();
                    let (tx, ty) = (place[0] * self.clump_scale[0], place[1] * self.clump_scale[1]);
                    let (d_len, d_var) = (draws.next(), draws.next());
                    let len = if lock_len < f32::MAX { hairgen::length(lock_len, d_len, member_var) } else { f32::MAX };
                    let mut line = Vec::with_capacity(k);
                    walk(&mut line, &centre, fa, fb, radius, tx, ty, len, lock_len);
                    let shared = hairgen::lock_seed(&seeds, ti as u32, ck, mseed);
                    hairgen::apply_style(&mut line, &lock_curl, shared, hairgen::Draws(shared).next(), fa);
                    let copies = style(&mut c.points, &line, nr, d_var, third(whole), &[(t[0] as usize, b[0]), (t[1] as usize, b[1]), (t[2] as usize, b[2])], Some(frame(t, fa, mseed, whole)));
                    for _ in 0..copies {
                        c.normals.push(nr);
                        c.guides.push((t, b));
                        c.variants.push(hairgen::variant(d_var, steps(t, b)));
                        c.clumps.push(clump_id);
                    }
                }
            }
        }
        c.interleaved()
    }

    /// Width (metres) of a strand at point `j` of `k`: the stored width
    /// (0.3 mm when the groom stores none) times the stored 16-step taper
    /// from root to tip (full width when the taper is all zero).
    pub fn width_at(&self, j: usize, k: usize) -> f32 {
        let base = if self.width > 0.0 { self.width } else { 0.0003 };
        if self.taper.iter().all(|&b| b == 0) {
            return base;
        }
        let f = j as f32 / (k.max(2) - 1) as f32;
        base * self.taper[((f * 15.0) as usize).min(15)] as f32 / 255.0
    }

    /// The full strand set as line strips, for export: the coat's points,
    /// each point's width, each strand's root UV (blended from its three
    /// guides) and the segment index pairs.
    pub fn coat_lines(&self, coat: &Coat) -> (Vec<f32>, Vec<[f32; 2]>, Vec<u32>) {
        let (k, n) = (coat.k, coat.guides.len());
        let (mut width, mut uv, mut seg) = (Vec::with_capacity(n * k), Vec::with_capacity(n * k), Vec::with_capacity(n * k.saturating_sub(1) * 2));
        for (s, (g, w)) in coat.guides.iter().enumerate() {
            let at = |i: u32| self.root_uv.get(i as usize).copied().unwrap_or([0.0, 0.0]);
            let (a, b, d) = (at(g[0]), at(g[1]), at(g[2]));
            let u = [a[0] * w[0] + b[0] * w[1] + d[0] * w[2], a[1] * w[0] + b[1] * w[1] + d[1] * w[2]];
            for j in 0..k {
                width.push(self.width_at(j, k));
                uv.push(u);
                if j + 1 < k {
                    seg.extend_from_slice(&[(s * k + j) as u32, (s * k + j + 1) as u32]);
                }
            }
        }
        (width, uv, seg)
    }

    /// What a rebuild of the full strand set needs beside the guides: the
    /// root triangles (guide strand indices) with the strands the game
    /// grows in each, the strand width and its taper.
    pub fn growth_json(&self) -> serde_json::Value {
        serde_json::json!({
            "guide_strands": self.strands,
            "points_per_strand": self.points_per_strand,
            "context_preset": (self.context_preset != 0).then(|| format!("{:08x}", self.context_preset)),
            "lod_preset": (self.lod_preset != 0).then(|| format!("{:08x}", self.lod_preset)),
            "tint_map": (self.tint_map != 0).then(|| format!("{:016x}", self.tint_map)),
            "length_map": (self.length_map != 0).then(|| format!("{:016x}", self.length_map)),
            "mat_map": (self.mat_map != 0).then(|| format!("{:016x}", self.mat_map)),
            "root_triangles": self.roots,
            "triangle_counts": self.tri_counts,
            "triangle_counts_note": "per root triangle [c0, c1, c2, c3]: c0 = strands grown in the triangle, c1 = strands in clumps (inferred), c2 = clumps (inferred), c3 unknown. Lower LODs saturate at 255",
            "stored_strands": self.stored_strands(),
            "strand_width_m": self.width,
            "taper": self.taper,
            "curl": self.curl,
            "curl_note": "system +0xF8 and +0x104: lean (bend), fade-in length, noise amplitude, curl radius, noise and curl frequency; the game's generator reads the first group for scattered strands and the second for clumped ones",
            "taper_note": "16 width steps from root to tip, each / 255 of the strand width (inferred)",
            "method": "per root triangle, c0 + c1 strands at random barycentric points; every point of a strand is the same barycentric blend of the three guide strands' points. Noise and curl from the groom's style groups, shared within a clump (frame axis: an in-plane root direction standing in for the game's); clumping is not decoded",
        })
    }

    /// GLB of a coat: one flat ribbon per strand, lying in the skin's
    /// tangent plane, `width` metres wide at the root and tapered by the
    /// stored 16 steps. `guide_rgb` (linear, one per guide strand) colours
    /// each strand by its barycentric weights (COLOR_0 on a white
    /// material); strands are white where it is short.
    pub fn coat_glb(&self, name: &str, coat: &Coat, width: f32, guide_rgb: &[[u8; 3]], extras: serde_json::Value) -> Vec<u8> {
        self.coat_glb_with(name, coat, width, &|s, _| {
            let (g, w) = coat.guides[s];
            let mut c = [255u8; 4];
            if let (Some(a), Some(b), Some(d)) = (guide_rgb.get(g[0] as usize), guide_rgb.get(g[1] as usize), guide_rgb.get(g[2] as usize)) {
                for q in 0..3 {
                    c[q] = (a[q] as f32 * w[0] + b[q] as f32 * w[1] + d[q] as f32 * w[2] + 0.5) as u8;
                }
            }
            c
        }, extras)
    }

    /// `coat_glb` with the colour (linear) of strand `s` at `t` along it
    /// (0 root, 1 tip) given by `colour`: for hair whose colour changes
    /// from root to tip.
    pub fn coat_glb_with(&self, name: &str, coat: &Coat, width: f32, colour: &dyn Fn(usize, f32) -> [u8; 4], extras: serde_json::Value) -> Vec<u8> {
        self.coat_glb_ramped(name, coat, width, colour, None, extras)
    }

    /// `coat_glb_with`, and with `params` each vertex carries what the
    /// game's strand shader reads from its parameter ramp at that point of
    /// the strand: TEXCOORD_0 = (g0, fill of the unlit side), TEXCOORD_1 =
    /// (profile scale, 1). Without it both are left out.
    pub fn coat_glb_ramped(&self, name: &str, coat: &Coat, width: f32, colour: &dyn Fn(usize, f32) -> [u8; 4], params: Option<&dyn Fn(usize, f32) -> [f32; 6]>, extras: serde_json::Value) -> Vec<u8> {
        let k = coat.k;
        let n = coat.guides.len();
        let (mut uv0, mut uv1): (Vec<[f32; 2]>, Vec<[f32; 2]>) = (Vec::new(), Vec::new());
        let mut tan: Vec<[f32; 4]> = Vec::with_capacity(coat.guides.len() * coat.k * 2);
        let (mut pos, mut nrm, mut tint, mut idx) = (Vec::with_capacity(n * k * 2), Vec::with_capacity(n * k * 2), Vec::with_capacity(n * k * 2), Vec::with_capacity(n * k.saturating_sub(1) * 6));
        let flat_taper = self.taper.iter().all(|&b| b == 0);
        for s in 0..n {
            let nr = coat.normals[s];
            let base = pos.len() as u32;
            for j in 0..k {
                let p = coat.points[s * k + j];
                let (a, b) = (coat.points[s * k + j.saturating_sub(1)], coat.points[s * k + (j + 1).min(k - 1)]);
                let t = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                // the strand's direction, for the hair lighting
                let tl = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                let dir = if tl > 1e-12 { [t[0] / tl, t[1] / tl, t[2] / tl, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
                // across the strand, in the skin's plane
                let mut side = [t[1] * nr[2] - t[2] * nr[1], t[2] * nr[0] - t[0] * nr[2], t[0] * nr[1] - t[1] * nr[0]];
                let l = (side[0] * side[0] + side[1] * side[1] + side[2] * side[2]).sqrt();
                side = if l > 1e-12 { [side[0] / l, side[1] / l, side[2] / l] } else { [1.0, 0.0, 0.0] };
                let f = j as f32 / (k.max(2) - 1) as f32;
                let tap = if flat_taper { 1.0 - 0.6 * f } else { (self.taper[((f * 15.0) as usize).min(15)] as f32 / 255.0).max(0.15) };
                let c = colour(s, f);
                let pv = params.map(|p| p(s, f));
                // with parameters: their own width at this point (metres), in place of the groom's width and taper
                let r = pv.map_or(width * 0.5 * tap, |v| v[3] * 0.5);
                for sg in [-1.0f32, 1.0] {
                    // with parameters the ribbon is left closed: the viewer opens it towards the eye, at least a pixel wide
                    let rr = if pv.is_some() { 0.0 } else { r };
                    pos.push([p[0] + side[0] * rr * sg, p[1] + side[1] * rr * sg, p[2] + side[2] * rr * sg]);
                    nrm.push(nr);
                    // w: which edge of the ribbon (-1 / +1), so the shader can round the normal across it
                    // with parameters: the magnitude carries the half width, 2 + millimetres (under 16), plus 16 x the
                    // index of the piece's minimum drawn width (the viewer's list of the LOD presets' TargetThickness)
                    tan.push([dir[0], dir[1], dir[2], match pv { Some(v) => sg * (2.0 + (r * 1000.0).min(15.9) + 16.0 * v[5]), None => sg }]);
                    if let Some(pv) = pv {
                        uv0.push([pv[0], pv[1]]);
                        // y: 1 = lit by the hair lighting; 2 + reflectance scale = by the standard lighting
                        uv1.push([pv[2], pv[4]]);
                    }
                    tint.push(c);
                }
            }
            for j in 0..k.saturating_sub(1) as u32 {
                let v0 = base + j * 2;
                idx.extend_from_slice(&[v0, v0 + 1, v0 + 3, v0, v0 + 3, v0 + 2]);
            }
        }
        let prim = crate::gltf::TriPrim { name: name.to_string(), positions: pos, normals: Some(nrm), tangents: Some(tan), uvs: if uv0.is_empty() { vec![] } else { vec![uv0, uv1] }, colors: None, colors1: None, regions: None, tint: Some(tint), indices: idx, material: Some(0), joints: None, weights: None, joints1: None, weights1: None, morphs: Vec::new() };
        let mat = crate::gltf::Material {
            name: "fur".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({"doubleSided": true, "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0], "metallicFactor": 0.0, "roughnessFactor": 0.85}}),
            extras: serde_json::json!({"classification": {"class": "hair"}, "note": "interpolated coat: the stored per-triangle strand counts, strands blended from the three guides; noise and curl from the first curl group; placement and clumping follow the game's program with the viewer's own hashes. COLOR_0 = skin colour under the root (a display choice)"}),
        };
        crate::gltf::mesh_glb(name, &[crate::gltf::NodeGroup { name: name.to_string(), prims: vec![prim] }], &[mat], &[], extras)
    }

    /// Ribbon GLB with one colour per strand (`strand_rgb`, linear RGB,
    /// written as COLOR_0 on a white material): fur coloured from the skin
    /// under each root. Strands past the list are white.
    pub fn ribbon_glb_coloured(&self, name: &str, half_width: f32, strand_rgb: &[[u8; 3]], extras: serde_json::Value) -> Vec<u8> {
        let (positions, normals, uv, indices) = self.ribbons(half_width);
        let per = self.points_per_strand * 4;
        let tint: Vec<[u8; 4]> = (0..positions.len()).map(|i| strand_rgb.get(i / per.max(1)).map_or([255; 4], |c| [c[0], c[1], c[2], 255])).collect();
        let prim = crate::gltf::TriPrim { name: name.to_string(), positions, normals: Some(normals), tangents: None, uvs: vec![uv], colors: None, colors1: None, regions: None, tint: Some(tint), indices, material: Some(0), joints: None, weights: None, joints1: None, weights1: None, morphs: Vec::new() };
        let mat = crate::gltf::Material {
            name: "fur".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: serde_json::json!({"doubleSided": true, "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0], "metallicFactor": 0.0, "roughnessFactor": 0.7}}),
            extras: serde_json::json!({"note": "display ribbons; COLOR_0 = the skin colour under each strand's root (a display choice, not from the groom)"}),
        };
        crate::gltf::mesh_glb(name, &[crate::gltf::NodeGroup { name: name.to_string(), prims: vec![prim] }], &[mat], &[], extras)
    }

    /// Share of strand roots inside the stored root box (a layout check).
    pub fn roots_in_box(&self) -> f32 {
        let k = self.points_per_strand;
        let eps = 1e-3;
        let n = (0..self.strands)
            .filter(|&s| {
                let p = self.points[s * k];
                (0..3).all(|a| p[a] >= self.root_box[0][a] - eps && p[a] <= self.root_box[1][a] + eps)
            })
            .count();
        n as f32 / self.strands.max(1) as f32
    }
    /// Strands with no segment longer than 4 x the strand's median segment.
    pub fn continuous(&self) -> f32 {
        let k = self.points_per_strand;
        if k < 3 {
            return 1.0;
        }
        let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        let n = (0..self.strands)
            .filter(|&s| {
                let mut seg: Vec<f32> = (0..k - 1).map(|j| d(self.points[s * k + j], self.points[s * k + j + 1])).collect();
                let mx = seg.iter().cloned().fold(0.0, f32::max);
                seg.sort_by(|a, b| a.partial_cmp(b).unwrap());
                mx <= 4.0 * seg[seg.len() / 2] + 1e-4
            })
            .count();
        n as f32 / self.strands.max(1) as f32
    }

    /// Quantise up to 24 accumulated `(joint, weight)` influences into the top
    /// four glTF/GPU skinning slots summing to 255. Returns `None` when total
    /// weight is zero.
    fn pack_skin(acc: &mut [(u16, f32)], len: usize) -> Option<([u16; 4], [u8; 4])> {
        if len == 0 {
            return None;
        }
        let active = &mut acc[..len];
        active.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let n = active.len().min(4);
        let sum: f32 = active[..n].iter().map(|x| x.1).sum();
        if sum <= 0.0 {
            return None;
        }
        let mut joints = [0u16; 4];
        let mut weights = [0u8; 4];
        let mut exact = [0.0f32; 4];
        let mut rem = 255u32;
        for i in 0..n {
            joints[i] = active[i].0;
            exact[i] = active[i].1 / sum * 255.0;
            let f = exact[i].floor() as u32;
            weights[i] = f as u8;
            rem -= f;
        }
        // distribute rounding remainder to the largest fractional parts
        let mut order: [usize; 4] = [0, 1, 2, 3];
        order[..n].sort_by(|&a, &b| (exact[b] - weights[b] as f32).total_cmp(&(exact[a] - weights[a] as f32)));
        for &i in &order[..n] {
            if rem == 0 {
                break;
            }
            if weights[i] < 255 {
                weights[i] += 1;
                rem -= 1;
            }
        }
        // zero out joint index on any slot whose rounded weight dropped to 0
        for i in 0..4 {
            if weights[i] == 0 {
                joints[i] = 0;
            }
        }
        Some((joints, weights))
    }

    /// Stored root skinning (A4/A5) of guide strand `guide`, mapped through
    /// `self.bones` to `joint_by_hash` (joaat of lower-case skeleton joint name
    /// -> joint index). Keeps the top four influences normalised to 255.
    pub fn guide_skin(&self, guide: usize, joint_by_hash: &std::collections::HashMap<u32, u16>) -> Option<([u16; 4], [u8; 4])> {
        let (bi, bw) = (self.skin_bones.get(guide)?, self.skin_weights.get(guide)?);
        let mut acc = [(0u16, 0.0f32); 8];
        let mut len = 0usize;
        for k in 0..8 {
            let w = bw[k] as f32;
            if w <= 0.0 {
                continue;
            }
            let Some(&bh) = self.bones.get(bi[k] as usize) else { continue };
            let Some(&j) = joint_by_hash.get(&bh) else { continue };
            if let Some(slot) = acc[..len].iter_mut().find(|x| x.0 == j) {
                slot.1 += w;
            } else {
                acc[len] = (j, w);
                len += 1;
            }
        }
        Self::pack_skin(&mut acc, len)
    }

    /// Stored root skinning (A4/A5) of a generated strand blended from its
    /// three corner `guides` with barycentric weights `bary`, mapped to
    /// `joint_by_hash`. Keeps the top four influences normalised to 255.
    pub fn strand_skin(&self, guides: [u32; 3], bary: [f32; 3], joint_by_hash: &std::collections::HashMap<u32, u16>) -> Option<([u16; 4], [u8; 4])> {
        if self.skin_bones.is_empty() || self.skin_weights.is_empty() {
            return None;
        }
        let mut acc = [(0u16, 0.0f32); 24];
        let mut len = 0usize;
        for c in 0..3 {
            let bc = bary[c];
            if bc <= 0.0 {
                continue;
            }
            let g = guides[c] as usize;
            let (Some(bi), Some(bw)) = (self.skin_bones.get(g), self.skin_weights.get(g)) else { continue };
            let gsum: f32 = bw.iter().map(|&w| w as f32).sum();
            if gsum <= 0.0 {
                continue;
            }
            let scale = bc / gsum;
            for k in 0..8 {
                let w = bw[k] as f32 * scale;
                if w <= 0.0 {
                    continue;
                }
                let Some(&bh) = self.bones.get(bi[k] as usize) else { continue };
                let Some(&j) = joint_by_hash.get(&bh) else { continue };
                if let Some(slot) = acc[..len].iter_mut().find(|x| x.0 == j) {
                    slot.1 += w;
                } else if len < acc.len() {
                    acc[len] = (j, w);
                    len += 1;
                }
            }
        }
        Self::pack_skin(&mut acc, len)
    }
}

/// Bone names (joaat of the lower-case name -> name) from the skeletons
/// of the archive's named fragments (people, animals) and a sample of head
/// drawables (facial bones).
pub fn bone_names(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> std::collections::HashMap<u32, String> {
    use rayon::prelude::*;
    let mut heads = 0;
    let src: Vec<&crate::scan::Entry> = all
        .iter()
        .filter(|e| match (e.rtype.as_deref(), e.name.as_deref()) {
            (Some("ft"), Some(_)) => true,
            (Some("dr"), Some(n)) if n.starts_with("head_") && heads < 64 => {
                heads += 1;
                true
            }
            _ => false,
        })
        .collect();
    let lists: Vec<Vec<String>> = src
        .par_iter()
        .filter_map(|e| Resource::load_sys(&a.path, e).ok())
        .map(|r| crate::drawable::find_skeleton(&r).into_iter().map(|b| b.name).collect())
        .collect();
    let mut m = std::collections::HashMap::new();
    for n in lists.into_iter().flatten() {
        m.entry(crate::meta7a::joaat(&n)).or_insert(n);
    }
    m
}

/// One groom as listed by the catalog (system page only).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GroomInfo {
    pub off: u64,
    pub id: String,
    pub strands: u32,
    pub root_triangles: u32,
    pub bones: Vec<String>,
    pub root_box: [[f32; 3]; 2],
    /// scalp / face / brows / lashes / body / animal / other, from the bones (a guess).
    pub category: String,
    /// LOD chain: consecutive grooms with the same bones and fewer strands
    /// each time (inferred); `lod` 0 is the densest. `hairlink::HairLinks::
    /// relabel` sets both from the files' names where they can be read.
    pub chain: u32,
    pub lod: u32,
}

/// Body region from the bone names (a guess for browsing).
/// Body region of a groom from its bones; head-only grooms whose roots all
/// sit low on the front of the head (beards, moustaches) count as face.
pub fn category(bones: &[String], root_box: &[[f32; 3]; 2]) -> &'static str {
    let c = category_by_bones(bones);
    if c == "scalp" && root_box[1][2] < 0.74 && root_box[1][1] < 0.0 {
        "face"
    } else {
        c
    }
}

fn category_by_bones(bones: &[String]) -> &'static str {
    let has = |f: &dyn Fn(&str) -> bool| bones.iter().any(|b| f(b));
    if has(&|b| b.starts_with("SKEL_Tail") || b.starts_with("MH_Tail") || b.contains("_Fin") || b.contains("Paw") || b.contains("Wing")) {
        "animal"
    } else if has(&|b| b.contains("Brow") || b.contains("Lid") || b.contains("Lash")) {
        "brows / lashes"
    } else if has(&|b| b.contains("Ear") || b.contains("Cheek") || b.contains("Throat") || b.contains("Chin") || b.contains("Jaw") || b.contains("Lip")) {
        "face"
    } else if has(&|b| b == "BM_Head" || b == "SKEL_Head" || b == "SKEL_HEAD" || b.contains("Occipitalis")) {
        "scalp"
    } else if has(&|b| b.contains("Pectoralis") || b.contains("Scapula") || b.contains("Spine") || b.contains("Pelvis") || b.contains("Thigh") || b.contains("Arm")) {
        "body"
    } else {
        "other"
    }
}

/// List every groom among the archive's unnamed resources from their
/// system pages (no graphics pages read), with LOD chains.
pub fn catalog(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<Vec<GroomInfo>> {
    use rayon::prelude::*;
    let names = bone_names(a, all);
    let bone_name = |h: u32| names.get(&h).cloned().or_else(|| crate::names::lookup(h, crate::names::Ctx::Field)).unwrap_or_else(|| format!("{h:08x}"));
    let cands: Vec<&crate::scan::Entry> = all.iter().filter(|e| e.name.is_none() && e.kind == crate::classify::Kind::RageObj).collect();
    let mut v: Vec<GroomInfo> = cands
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&a.path, e).ok()?;
            if !is_groom(&r.sys) {
                return None;
            }
            let nb = r.u32(0x98) as usize;
            let bones = match r.sys_off(r.u64(0xA0)) {
                Some(o) if nb <= 4096 => (0..nb).map(|i| bone_name(r.u32(o + 4 * i))).collect(),
                _ => Vec::new(),
            };
            let root_box = [v3(&r, 0x30), v3(&r, 0x40)];
            let cat = category(&bones, &root_box).to_string();
            Some(GroomInfo { off: e.off, id: e.id.clone(), strands: r.u16(0xDE) as u32, root_triangles: r.u16(0xDC) as u32, bones, root_box, category: cat, chain: 0, lod: 0 })
        })
        .collect();
    v.sort_by_key(|g| g.off);
    let mut chain = 0;
    for i in 0..v.len() {
        let cont = i > 0 && v[i].bones == v[i - 1].bones && v[i].strands < v[i - 1].strands;
        if cont {
            v[i].lod = v[i - 1].lod + 1;
        } else {
            chain += 1;
        }
        v[i].chain = chain;
    }
    Ok(v)
}

/// The catalog, cached in `<work>/index/grooms_<archive>.json`.
pub fn catalog_cached(work: &std::path::Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<Vec<GroomInfo>> {
    let p = work.join("index").join(format!("grooms_{}.json", a.id.trim_end_matches(".rpf").replace(['/', '\\'], "_")));
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(mut v) = serde_json::from_slice::<Vec<GroomInfo>>(&b) {
            // regions may be refined after the cache was written
            for g in &mut v {
                g.category = category(&g.bones, &g.root_box).to_string();
            }
            return Ok(v);
        }
    }
    let v = catalog(a, all)?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::atomic::write(&p, serde_json::to_vec(&v)?)?;
    Ok(v)
}

/// Load and decode one groom by archive offset.
pub fn load(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], off: u64) -> Result<Groom> {
    let e = all.iter().find(|e| e.off == off).ok_or_else(|| anyhow!("no entry at {off:x}"))?;
    let mut g = parse(&Resource::load(&a.path, e)?)?;
    g.load_length_map(&crate::export::game_root(a));
    Ok(g)
}

/// Export grooms to `<out>/grooms/<archive>/<offset>.glb` plus
/// `index.jsonl`: line strips (with `_WIDTH` and the root UV as
/// TEXCOORD_0), or crossed ribbons of `ribbons` half-width (metres) when
/// given. `only` limits the export to these offsets (all grooms when
/// empty). With `full` (a share of the stored strand count, 0..1) a groom
/// that stores per-triangle counts is written as the full strand set
/// grown from its guides (`Groom::coat`) instead of the guides alone, and
/// every groom gets `<offset>.growth.json` (`Groom::growth_json`). With
/// `head` (the head the grooms sit on, `hairexport::head_from_glb`) each
/// grown groom names the head UV set its root UVs are in
/// (`hairexport::tag_uv_set`).
/// Returns (grooms written, errors).
pub fn export_grooms(a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], only: &[u64], out: &std::path::Path, roots: bool, ribbons: Option<f32>, full: Option<f32>, head: Option<&crate::hairexport::HeadUvs>, progress: crate::export::Progress) -> Result<(usize, usize)> {
    export_grooms_with_abc_opts(a, all, only, out, roots, ribbons, full, head, None, progress)
}

/// Like [`export_grooms`], and when `abc` is true also writes a UE5 / MetaHuman
/// Groom v1.5 Alembic Ogawa file (`<offset>.abc`) beside each `<offset>.glb`
/// using default [`crate::alembic::AbcOptions`].
#[allow(clippy::too_many_arguments)]
pub fn export_grooms_with_abc(
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    only: &[u64],
    out: &std::path::Path,
    roots: bool,
    ribbons: Option<f32>,
    full: Option<f32>,
    head: Option<&crate::hairexport::HeadUvs>,
    abc: bool,
    progress: crate::export::Progress,
) -> Result<(usize, usize)> {
    export_grooms_with_abc_opts(a, all, only, out, roots, ribbons, full, head, abc.then(crate::alembic::AbcOptions::default), progress)
}

/// Like [`export_grooms`], and when `abc` is `Some(opts)` also writes a UE5 /
/// MetaHuman Groom v1.5 Alembic Ogawa file (`<offset>.abc`) beside each
/// `<offset>.glb` with the given coordinate space & centimetre offset.
#[allow(clippy::too_many_arguments)]
pub fn export_grooms_with_abc_opts(
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    only: &[u64],
    out: &std::path::Path,
    roots: bool,
    ribbons: Option<f32>,
    full: Option<f32>,
    head: Option<&crate::hairexport::HeadUvs>,
    abc: Option<crate::alembic::AbcOptions>,
    progress: crate::export::Progress,
) -> Result<(usize, usize)> {
    export_grooms_with_conform(a, all, only, out, roots, ribbons, full, head, abc, None, progress)
}

/// Like [`export_grooms_with_abc_opts`], with an optional per-groom hook
/// (`conform(entry_offset, &mut groom) -> bool`) applied immediately after
/// decoding (used to conform shared generic rig grooms onto sculpted character
/// heads before growing strands or exporting `.glb` / `.abc`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn export_grooms_with_conform(
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    only: &[u64],
    out: &std::path::Path,
    roots: bool,
    ribbons: Option<f32>,
    full: Option<f32>,
    head: Option<&crate::hairexport::HeadUvs>,
    abc: Option<crate::alembic::AbcOptions>,
    conform: Option<&(dyn Fn(u64, &mut Groom) -> bool + Sync)>,
    progress: crate::export::Progress,
) -> Result<(usize, usize)> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    // the cached list when there is a work folder (reading it anew takes minutes)
    let cat = match crate::names::work_dir() {
        Some(w) => catalog_cached(&w, a, all)?,
        None => catalog(a, all)?,
    };
    let sel: Vec<&GroomInfo> = cat.iter().filter(|g| only.is_empty() || only.contains(&g.off)).collect();
    let by_off: std::collections::HashMap<u64, &crate::scan::Entry> = all.iter().map(|e| (e.off, e)).collect();
    let dir = out.join("grooms").join(a.id.trim_end_matches(".rpf"));
    std::fs::create_dir_all(&dir)?;
    let total = sel.len() as u64;
    let done = AtomicU64::new(0);
    let errors = AtomicUsize::new(0);
    let mut rows: Vec<(u64, String, bool)> = sel
        .par_iter()
        .filter_map(|info| {
            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
            progress(&info.id, d, total);
            let e = by_off.get(&info.off)?;
            let mut g = match Resource::load(&a.path, e).map_err(|x| x.to_string()).and_then(|r| parse(&r).map_err(|x| x.to_string())) {
                Ok(g) => g,
                Err(msg) => {
                    errors.fetch_add(1, Ordering::Relaxed);
                    return Some((e.off, serde_json::json!({"id": info.id, "error": msg}).to_string(), false));
                }
            };
            let conformed = conform.is_some_and(|f| f(e.off, &mut g));
            let game_root = crate::export::game_root(a);
            g.load_length_map(&game_root);
            let mat_map = MatMap::load(&game_root, g.mat_map);
            let name = format!("groom_{:x}", e.off);
            let mut extras = serde_json::json!({"source": e.id, "strands": g.strands, "points_per_strand": g.points_per_strand, "bones": info.bones, "category": info.category, "chain": info.chain, "lod": info.lod,
                "coordinate_system": "model space (Z-up metres) converted to glTF Y-up (x, z, -y)"});
            if conformed {
                extras["head_conformed"] = serde_json::json!(true);
            }
            if g.mat_map != 0 {
                extras["mat_map"] = serde_json::json!(format!("{:016x}", g.mat_map));
            }
            // the full strand set, where the groom stores what to grow
            let coat = full.filter(|_| g.stored_strands() > 0).map(|share| g.coat_with_mat_map(share, None, mat_map.as_ref()));
            if let Some(c) = &coat {
                extras["full_strands"] = serde_json::json!({"written": c.guides.len(), "stored": c.stored,
                    "note": "strands grown between the guides from the stored per-triangle counts (barycentric blend of three guides); noise and curl follow the first style group; clumping is not decoded"});
            }
            if full.is_some() && crate::atomic::write(dir.join(format!("{:x}.growth.json", e.off)), g.growth_json().to_string()).is_err() {
                errors.fetch_add(1, Ordering::Relaxed);
            }
            let bytes = match (ribbons, &coat) {
                (Some(hw), Some(c)) => g.coat_glb(&name, c, hw * 2.0, &[], extras),
                // the grown strands with their root UV, width, clump and variant (`hairexport`)
                (None, Some(_)) => {
                    let o = crate::hairexport::Options { density: full.unwrap_or(1.0), guides: false, settle: false, ..Default::default() };
                    let mut ex = serde_json::json!({"source": e.id, "groom": format!("{:x}", e.off), "bones": info.bones});
                    if g.mat_map != 0 {
                        ex["mat_map"] = serde_json::json!(format!("{:016x}", g.mat_map));
                    }
                    crate::hairexport::tag_uv_set(&g, head, &mut ex);
                    let (prims, _) = crate::hairexport::piece_with_skin_and_mat_map(&g, &name, &o, None, None, None, None, None, mat_map.as_ref(), ex);
                    crate::gltf::strands_glb(&name, &prims, extras)
                }
                (Some(hw), None) => g.ribbon_glb(&name, hw, [0.08, 0.05, 0.03], extras),
                (None, None) => {
                    let tris = if roots { g.root_indices() } else { Vec::new() };
                    crate::gltf::lines_glb(&name, &g.points, &g.w, &g.point_uvs(), &g.segments(), &tris, extras)
                }
            };
            let file = dir.join(format!("{:x}.glb", e.off));
            if crate::atomic::write(&file, bytes).is_err() {
                errors.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            if let Some(abc_opts) = abc {
                let has_coat = full.is_some() && g.stored_strands() > 0;
                let o = crate::hairexport::Options {
                    density: full.unwrap_or(0.0),
                    guides: has_coat,
                    settle: false,
                    ..Default::default()
                };
                let mut ex = serde_json::json!({"source": e.id, "groom": format!("{:x}", e.off), "bones": info.bones, "slot": info.category});
                if g.mat_map != 0 {
                    ex["mat_map"] = serde_json::json!(format!("{:016x}", g.mat_map));
                }
                crate::hairexport::tag_uv_set(&g, head, &mut ex);
                let (abc_prims, _) = crate::hairexport::piece_with_skin_and_mat_map(&g, &name, &o, None, None, None, None, None, mat_map.as_ref(), ex);
                let abc_bytes = crate::alembic::strands_abc_with(&name, &abc_prims, abc_opts);
                if crate::atomic::write(dir.join(format!("{:x}.abc", e.off)), abc_bytes).is_err() {
                    errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            let len: f32 = g.lengths.iter().sum();
            Some((e.off, serde_json::json!({"id": e.id, "file": format!("{:x}.glb", e.off), "strands": g.strands, "points_per_strand": g.points_per_strand,
                "stored_strands": g.stored_strands(), "written_strands": coat.as_ref().map_or(g.strands, |c| c.guides.len()), "strand_width_m": g.width,
                "root_triangles": g.roots.len(), "total_length_m": (len * 1000.0).round() / 1000.0, "bones": info.bones, "category": info.category, "chain": info.chain, "lod": info.lod,
                "root_box": g.root_box, "roots_in_box": g.roots_in_box(), "continuous": g.continuous(), "head_uv_set": head.and_then(|h| crate::hairexport::root_uv_set(&g, h)).map(|u| u.0)}).to_string(), true))
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    let n = rows.iter().filter(|r| r.2).count();
    let mut text = String::new();
    for r in &rows {
        text.push_str(&r.1);
        text.push('\n');
    }
    crate::atomic::write(dir.join("index.jsonl"), text)?;
    Ok((n, errors.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One horizontal guide of `k` points, 2 cm apart along +x, with the
    /// simulation data the game stores (a = L / 10 in w).
    fn hanging(k: usize, c: f32, bend: f32, bend_on: bool) -> Groom {
        let l = 0.02f32;
        let points: Vec<[f32; 3]> = (0..k).map(|j| [j as f32 * l, 0.0, 0.0]).collect();
        let rest: Vec<f32> = (0..k).map(|j| if j == 0 { l * (k - 1) as f32 } else { l }).collect();
        let w: Vec<f32> = rest.iter().map(|r| r / 10.0).collect();
        let cs: Vec<f32> = (0..k).map(|j| if j == 0 { 0.0 } else { c }).collect();
        Groom { tint_weight: 1.0, strands: 1, points_per_strand: k, points, w, roots: vec![], lengths: vec![], root_uv: vec![], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![], width: 0.0, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: Some(SimData { c: cs, bend: vec![bend; k], bend_on, rest, velocity_clamping: 65504.0, damping: 0.0, leash: vec![], leash_e: 0 }) }
    }

    fn seg(g: &Groom, j: usize) -> f32 {
        let (a, b) = (g.points[j - 1], g.points[j]);
        ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt()
    }

    #[test]
    fn a_soft_guide_hangs_and_keeps_its_lengths() {
        let mut g = hanging(6, 100.0, 10.0, false);
        assert!(g.settle(None));
        assert_eq!(g.points[0], [0.0; 3]);
        // gravity pulls the free end well down; the segments keep their rest length
        assert!(g.points[5][2] < -0.05, "tip {:?}", g.points[5]);
        for j in 1..6 {
            assert!((seg(&g, j) - 0.02).abs() < 1.0e-4, "segment {j}: {}", seg(&g, j));
        }
    }

    #[test]
    fn a_guide_without_compliance_keeps_its_shape() {
        let mut g = hanging(6, 0.0, 0.0, true);
        let before = g.points.clone();
        assert!(g.settle(None));
        for (p, q) in g.points.iter().zip(&before) {
            assert!((0..3).all(|i| (p[i] - q[i]).abs() < 1.0e-4), "{p:?} against {q:?}");
        }
    }

    #[test]
    fn the_bend_constraint_holds_the_shape_against_gravity() {
        // a guide with a stored corner: four points out along +x, then four up along +z
        let cornered = |bend_on: bool| {
            let mut g = hanging(8, 100.0, 1.0, bend_on);
            for j in 4..8 {
                g.points[j] = [0.06, 0.0, (j - 3) as f32 * 0.02];
            }
            g.settle(None);
            g
        };
        // the angle in degrees between the segments before and after point 3
        let turn = |g: &Groom| {
            let (a, b, c) = (g.points[2], g.points[3], g.points[4]);
            let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - b[0], c[1] - b[1], c[2] - b[2]]);
            let d = (u[0] * v[0] + u[1] * v[1] + u[2] * v[2]) / (seg(g, 3) * seg(g, 4));
            d.clamp(-1.0, 1.0).acos().to_degrees()
        };
        let (free, bent) = (cornered(false), cornered(true));
        // gravity straightens the free guide; the bend constraint keeps the corner
        assert!(turn(&bent) > turn(&free) + 20.0, "bent {} free {}", turn(&bent), turn(&free));
    }

    #[test]
    fn the_leash_holds_points_near_their_stored_place() {
        let hang = |radius: f32| {
            let mut g = hanging(6, 100.0, 10.0, false);
            let sim = g.sim.as_mut().unwrap();
            sim.leash_e = 85;
            sim.leash = (0..6).map(|j| if j == 0 { 0.0 } else { radius }).collect();
            g.settle(None);
            g.points[5][2]
        };
        let (none, short, long) = (hang(0.0), hang(0.01), hang(0.2));
        // R = 0 keeps the guide as stored; a longer leash lets it hang further
        assert!(none.abs() < 1.0e-4, "{none}");
        assert!(short < -1.0e-3 && long < short - 0.01, "short {short} long {long}");
    }

    #[test]
    fn a_crown_holds_hair_inside_above_its_floor() {
        // a cylinder-like hat: brim ring 16 cm out at z 1.70, crown 9 cm out from 1.71 to 1.82
        let mut hat = Vec::new();
        for i in 0..36 {
            let a = (i as f32 * 10.0).to_radians();
            hat.push([0.16 * a.cos(), 0.16 * a.sin(), 1.70]);
            for z in [1.71, 1.75, 1.79, 1.82] {
                hat.push([0.09 * a.cos(), 0.09 * a.sin(), z]);
            }
        }
        let c = Crown::fit(&hat, [0.0, 0.0], 0.005).unwrap();
        assert!((c.floor - 1.70).abs() < 1.0e-4 && (c.axes[0] - 0.085).abs() < 1.0e-3 && (c.axes[2] - 0.115).abs() < 1.0e-3, "{c:?}");
        // out through the crown's side: back on the ellipsoid; under the brim: left alone
        let p = c.contain([0.2, 0.0, 1.72]);
        assert!((p[0] / 0.085).powi(2) + ((p[2] - 1.70) / 0.115).powi(2) < 1.0001 && p[0] < 0.09, "{p:?}");
        assert_eq!(c.contain([0.2, 0.0, 1.65]), [0.2, 0.0, 1.65]);
        assert_eq!(c.contain([0.02, 0.0, 1.75]), [0.02, 0.0, 1.75]);
        // a guide standing up out of the crown is settled inside it
        let mut g = hanging(6, 0.0, 0.0, false);
        g.points = (0..6).map(|j| [0.0, 0.0, 1.75 + j as f32 * 0.02]).collect();
        assert!(g.settle_in(None, Some(&c)));
        assert!(g.points.iter().all(|p| p[2] <= 1.70 + 0.115 + 1.0e-4), "{:?}", g.points);
    }

    #[test]
    fn a_guide_without_simulation_data_is_left_alone() {
        let mut g = hanging(4, 100.0, 1.0, false);
        g.sim = None;
        assert!(!g.settle(None));
    }

    /// Points shallowly under a garment go out to just above it, along the
    /// normal of the mesh they lie in, even with skin nearer underneath;
    /// points outside, too deep or far from every vertex stay; roots stay.
    #[test]
    fn surface_lifts_hair_out_of_a_garment() {
        let grid = |z: f32| (0..21).flat_map(|i| (0..21).map(move |j| [i as f32 * 0.01 - 0.1, j as f32 * 0.01 - 0.1, z])).collect::<Vec<_>>();
        let up = |n: usize| vec![[0.0, 0.0, 1.0]; n];
        let (cloth, skin) = (grid(0.004), grid(0.0));
        let sf = Surface::new(&[(skin.clone(), up(skin.len())), (cloth.clone(), up(cloth.len()))]);
        let q = sf.lift([0.003, 0.002, 0.001]).unwrap();
        assert!((q[2] - (0.004 + Surface::GAP)).abs() < 1e-5 && (q[0] - 0.003).abs() < 1e-6);
        assert_eq!(sf.lift([0.0, 0.0, 0.01]), None);
        assert_eq!(sf.lift([0.0, 0.0, -0.04]), None);
        assert_eq!(sf.lift([0.5, 0.0, 0.0]), None);
        let mut strand = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]];
        assert_eq!(sf.clear(&mut strand, 2), 1);
        assert_eq!(strand[0], [0.0, 0.0, 0.0]);
    }

    #[test]
    fn push_out_puts_a_point_on_the_shape() {
        let c = Colliders::shapes(vec![Taper { a: [0.0; 3], b: [0.0; 3], ra: 0.1, rb: 0.1 }]);
        let p = c.push_out([0.05, 0.0, 0.0]);
        assert!((p[0] - 0.1).abs() < 1.0e-3 && p[1].abs() < 1.0e-3 && p[2].abs() < 1.0e-3, "{p:?}");
        assert_eq!(c.push_out([0.2, 0.0, 0.0]), [0.2, 0.0, 0.0]);
        // with a floor, only to that depth
        let p = c.push_out_to([0.02, 0.0, 0.0], -0.03);
        assert!((p[0] - 0.07).abs() < 1.0e-3, "{p:?}");
    }

    #[test]
    fn a_guide_stored_inside_a_collider_stays_where_it_is_stored() {
        // a stiff guide lying through a sphere (as a sideburn lies inside the head capsule)
        let mut g = hanging(6, 0.001, 0.0, false);
        let c = Colliders::shapes(vec![Taper { a: [0.05, 0.0, -0.03], b: [0.05, 0.0, -0.03], ra: 0.05, rb: 0.05 }]);
        assert!(g.settle(Some(&c)));
        assert!(g.points.iter().all(|p| p[2].abs() < 0.003), "{:?}", g.points);
        // a soft one still does not fall in deeper than it is stored
        let mut g = hanging(6, 100.0, 10.0, false);
        let before = g.points.clone();
        assert!(g.settle(Some(&c)));
        for (p, b) in g.points.iter().zip(&before) {
            assert!(c.dist(*p) >= c.dist(*b).min(0.0) - 1.0e-4, "{p:?} from {b:?}");
        }
    }
    #[test]
    fn full_strand_set_follows_the_stored_counts() {
        // three guides of two points each, one root triangle that stores 5 + 2 strands
        let g = Groom { tint_weight: 1.0,
            strands: 3,
            points_per_strand: 2,
            points: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 1.0, 1.0]],
            w: vec![0.0; 6],
            roots: vec![[0, 1, 2]],
            lengths: vec![1.0; 3],
            root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[5, 2, 1, 0]],
            width: 0.0004,
            taper: [255, 255, 255, 255, 255, 255, 255, 255, 128, 128, 128, 128, 128, 128, 128, 128],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            curl: Default::default(),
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
            limit: Default::default(),
            sim: None,
        };
        let c = g.coat(1.0);
        assert_eq!(c.guides.len(), 7);
        // every strand stays inside the triangle and keeps the guides' height
        for s in 0..7 {
            let (r, t) = (c.points[s * 2], c.points[s * 2 + 1]);
            assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[1] <= 1.0 + 1e-6 && r[2] == 0.0 && (t[2] - 1.0).abs() < 1e-6);
        }
        let (w, uv, seg) = g.coat_lines(&c);
        assert_eq!((w.len(), uv.len(), seg.len()), (14, 14, 14));
        assert!((w[0] - 0.0004).abs() < 1e-9 && (w[1] - 0.0004 * 128.0 / 255.0).abs() < 1e-9);
        // the root UV is the same blend as the root position
        assert!((uv[0][0] - c.points[0][0]).abs() < 1e-6 && (uv[0][1] - c.points[0][1]).abs() < 1e-6);
        assert_eq!(g.growth_json()["stored_strands"], 7);
        assert_eq!(g.coat(0.0).guides.len(), 0);
    }

    #[test]
    fn hair_is_pressed_under_a_hat() {
        // a hat: the upper half of a 10 cm sphere, sampled every 3 degrees
        let mut hat = Vec::new();
        for i in 0..30 {
            for j in 0..120 {
                let (lat, lon) = ((i as f32 * 3.0).to_radians(), (j as f32 * 3.0).to_radians());
                hat.push([0.1 * lat.cos() * lon.cos(), 0.1 * lat.cos() * lon.sin(), 1.7 + 0.1 * lat.sin()]);
            }
        }
        let s = Shell::new([0.0, 0.0, 1.7], &hat, &[]);
        // above the hat, under it already, and below its edge
        let mut pts = [[0.02, 0.01, 1.85], [0.0, 0.05, 1.74], [0.12, 0.0, 1.6]];
        assert_eq!(s.press(&mut pts, 0.003), 1);
        let r = ((pts[0][0]).powi(2) + (pts[0][1]).powi(2) + (pts[0][2] - 1.7).powi(2)).sqrt();
        assert!((r - 0.097).abs() < 1e-3, "{r}");
        assert_eq!(pts[1], [0.0, 0.05, 1.74]);
        assert_eq!(pts[2], [0.12, 0.0, 1.6]);
        // an opening in the hat that it encloses is closed
        let holed: Vec<[f32; 3]> = hat.iter().copied().filter(|p| !(p[0] > 0.05 && p[1].abs() < 0.03 && p[2] > 1.72 && p[2] < 1.76)).collect();
        let s = Shell::new([0.0, 0.0, 1.7], &holed, &[]);
        let mut through = [[0.14, 0.0, 1.75]];
        assert_eq!(s.press(&mut through, 0.003), 1);
    }

    #[test]
    fn hair_below_the_hat_edge_keeps_hanging() {
        // a dome of triangles, radius 10 cm, from its edge (z 1.7) to its pole,
        // on a head of radius 9 cm
        let at = |i: usize, j: usize| {
            let (lat, lon) = ((i as f32 * 10.0).min(90.0).to_radians(), (j as f32 * 15.0).to_radians());
            [0.1 * lat.cos() * lon.cos(), 0.1 * lat.cos() * lon.sin(), 1.7 + 0.1 * lat.sin()]
        };
        let mut tris = Vec::new();
        for i in 0..9 {
            for j in 0..24 {
                tris.push([at(i, j), at(i, j + 1), at(i + 1, j + 1)]);
                tris.push([at(i, j), at(i + 1, j + 1), at(i + 1, j)]);
            }
        }
        let pts: Vec<[f32; 3]> = tris.iter().flatten().copied().collect();
        let head: Vec<[f32; 3]> = (0..36).flat_map(|i| (0..72).map(move |j| {
            let (lat, lon) = ((i as f32 * 5.0 - 87.5).to_radians(), (j as f32 * 5.0).to_radians());
            [0.09 * lat.cos() * lon.cos(), 0.09 * lat.cos() * lon.sin(), 1.7 + 0.09 * lat.sin()]
        })).collect();
        let s = Shell::new([0.0, 0.0, 1.7], &pts, &head).with_lining(tris.clone());
        // rooted under the hat, out through its side, then down below its edge
        let mut strand = vec![[0.07, 0.0, 1.75], [0.11, 0.0, 1.72], [0.13, 0.0, 1.66], [0.13, 0.0, 1.6]];
        s.press_strands(&mut strand, 4, 0.003);
        // the tail still hangs below the edge, where it was
        assert_eq!(strand[3], [0.13, 0.0, 1.6]);
        assert!(strand[2][2] < 1.7, "{:?}", strand[2]);
        let r = |p: [f32; 3]| (p[0] * p[0] + p[1] * p[1] + (p[2] - 1.7).powi(2)).sqrt();
        assert!(r(strand[2]) >= 0.092, "{:?}", strand[2]);
        let l = s.lining.as_ref().unwrap();
        for w in strand.windows(2) {
            assert!(l.first_hit(s.centre, w[0], w[1]).is_none(), "{w:?} crosses");
        }
    }

    #[test]
    fn lining_keeps_strands_from_crossing_the_hat() {
        // a dome of triangles, radius 10 cm, up to its pole
        let at = |i: usize, j: usize| {
            let (lat, lon) = ((i as f32 * 10.0).min(90.0).to_radians(), (j as f32 * 15.0).to_radians());
            [0.1 * lat.cos() * lon.cos(), 0.1 * lat.cos() * lon.sin(), 1.7 + 0.1 * lat.sin()]
        };
        let mut tris = Vec::new();
        for i in 0..9 {
            for j in 0..24 {
                tris.push([at(i, j), at(i, j + 1), at(i + 1, j + 1)]);
                tris.push([at(i, j), at(i + 1, j + 1), at(i + 1, j)]);
            }
        }
        let pts: Vec<[f32; 3]> = tris.iter().flatten().copied().collect();
        let s = Shell::new([0.0, 0.0, 1.7], &pts, &[]).with_lining(tris.clone());
        // strands of 4 points: out through the pole, through the side, and
        // one that stays inside
        let mut strands = vec![
            [0.0, 0.0, 1.75], [0.003, 0.0, 1.79], [0.006, 0.001, 1.83], [0.01, 0.002, 1.9],
            [0.05, 0.0, 1.72], [0.08, 0.01, 1.73], [0.12, 0.02, 1.74], [0.2, 0.03, 1.75],
            [0.0, 0.03, 1.72], [0.0, 0.04, 1.73], [0.0, 0.05, 1.74], [0.0, 0.06, 1.75],
        ];
        let inside = strands[8..].to_vec();
        assert!(s.press_strands(&mut strands, 4, 0.003) > 0);
        assert_eq!(&strands[8..], &inside[..]);
        // no segment crosses any triangle (brute force)
        let sub = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        let cross = |p: [f32; 3], q: [f32; 3]| [p[1] * q[2] - p[2] * q[1], p[2] * q[0] - p[0] * q[2], p[0] * q[1] - p[1] * q[0]];
        let dot = |p: [f32; 3], q: [f32; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
        for st in strands.chunks_exact(4) {
            for w in st.windows(2) {
                let (a, d) = (w[0], sub(w[1], w[0]));
                for [v0, v1, v2] in &tris {
                    let (e1, e2) = (sub(*v1, *v0), sub(*v2, *v0));
                    let p = cross(d, e2);
                    let det = dot(e1, p);
                    if det.abs() < 1e-14 {
                        continue;
                    }
                    let q = cross(sub(a, *v0), e1);
                    let (u, v, t) = (dot(sub(a, *v0), p) / det, dot(d, q) / det, dot(e2, q) / det);
                    assert!(!(u >= 0.0 && v >= 0.0 && u + v <= 1.0 && (0.0..=1.0).contains(&t)), "{w:?} crosses");
                }
            }
        }
    }

    #[test]
    fn style_samples_and_reshape() {
        // x 0 -> 1023 over the range -0.01 .. 0.01, y fixed at the middle, z 0 -> 4095
        let st = Style { lo: [-0.01, -0.01], hi: [0.01, 0.01], samples: vec![512 << 10, 1023 | (512 << 10) | (4095 << 20)] };
        let a = st.at(0.5);
        assert!((a[0] - 0.0).abs() < 1e-4 && a[1].abs() < 1e-4 && (a[2] - 0.5).abs() < 1e-3, "{a:?}");
        // a straight strand along -z with up = +x: the tip moves 1 cm along +x
        let mut pts = [[0.0, 0.0, 0.0], [0.0, 0.0, -0.5], [0.0, 0.0, -1.0]];
        let src = pts;
        st.apply(&mut pts, &|_| [1.0, 0.0, 0.0], false, &|_| 1.0);
        assert!((pts[2][0] - 0.01).abs() < 1e-4 && (pts[2][2] + 1.0).abs() < 1e-4 && (pts[0][0] + 0.01).abs() < 1e-4, "{pts:?}");
        // a collider on the root: the root's offset is damped to 0.8 mm, the tip's is not
        let c = Colliders::new(&[[0.0, 0.0, 0.0]]);
        assert_eq!(c.weight([0.0, 0.0, 0.0], 1.0), 0.0);
        assert_eq!(c.weight([0.0, 0.0, -0.5], 0.7), 0.7);
        let mut pts = src;
        st.apply(&mut pts, &|_| [1.0, 0.0, 0.0], false, &|p| c.weight(p, 1.0));
        assert!((pts[0][0] + 0.0008).abs() < 1e-5 && (pts[2][0] - 0.01).abs() < 1e-4, "{pts:?}");
    }

    #[test]
    fn taper_colliders() {
        // radius 0.1 at the origin, 0.05 at z = 1
        let t = Taper { a: [0.0; 3], b: [0.0, 0.0, 1.0], ra: 0.1, rb: 0.05 };
        assert!((t.dist([0.2, 0.0, 0.0]) - 0.1).abs() < 1e-6);
        assert!((t.dist([0.2, 0.0, 0.5]) - 0.125).abs() < 1e-6);
        assert!((t.dist([0.0, 0.0, 1.1]) - 0.05).abs() < 1e-6);
        assert!(t.dist([0.0, 0.0, 0.5]) < 0.0);
        let c = Colliders::shapes(vec![t]);
        // on the surface: damped fully; 1.2 cm out: d = 0.6, rounded to 2/3 -> k = 1/3
        assert_eq!(c.weight([0.1, 0.0, 0.0], 1.0), 0.0);
        assert!((c.weight([0.112, 0.0, 0.0], 1.0) - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(c.weight([0.2, 0.0, 0.0], 0.7), 0.7);
        // a box turned 90 degrees about z: half extents 0.1 along +y, 0.2 along -x, 0.3 along z
        let b = Cuboid { centre: [1.0, 0.0, 0.0], axes: [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], half: [0.1, 0.2, 0.3] };
        assert!((b.dist([1.0, 0.15, 0.0]) - 0.05).abs() < 1e-6);
        assert!((b.dist([1.25, 0.0, 0.0]) - 0.05).abs() < 1e-6);
        assert!((b.dist([1.0, 0.0, 0.0]) + 0.1).abs() < 1e-6);
        // past a corner: the distance to the corner
        assert!((b.dist([1.23, 0.14, 0.0]) - 0.05).abs() < 1e-6);
        let c = Colliders::shapes(vec![t]).with_boxes(vec![b]);
        assert_eq!(c.weight([1.0, 0.1, 0.0], 1.0), 0.0);
        assert_eq!(c.weight([0.112, 0.0, 0.0], 1.0), Colliders::shapes(vec![t]).weight([0.112, 0.0, 0.0], 1.0));
    }

    #[test]
    fn half() {
        assert_eq!(f16(0x3C00), 1.0);
        assert_eq!(f16(0xC000), -2.0);
        assert_eq!(f16(0x3555) - 0.33325195 < 1e-6, true);
    }
    #[test]
    fn segments() {
        let g = Groom { tint_weight: 1.0, strands: 2, points_per_strand: 3, points: vec![[0.0; 3]; 6], w: vec![0.0; 6], roots: vec![[0, 1, 1]], lengths: vec![], root_uv: vec![], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![], width: 0.0, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: None };
        assert_eq!(g.segments(), vec![0, 1, 1, 2, 3, 4, 4, 5]);
        assert_eq!(g.root_indices(), vec![0, 3, 3]);
    }
    #[test]
    fn coat_from_strand_counts() {
        // one root triangle of three 2-point guides, 40 + 10 stored strands
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 1.0, 0.0], [0.0, 1.0, 0.1]];
        let g = Groom { tint_weight: 1.0, strands: 3, points_per_strand: 2, points: pts, w: vec![0.0; 6], roots: vec![[0, 1, 2]], lengths: vec![], root_uv: vec![], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![[40, 10, 1, 0]], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: None };
        assert_eq!(g.stored_strands(), 50);
        let c = g.coat(1.0);
        assert_eq!((c.guides.len(), c.points.len(), c.stored), (50, 100, 50));
        // every root lies inside the triangle and every strand keeps the guides' shape
        for s in 0..50 {
            let (r, tip) = (c.points[2 * s], c.points[2 * s + 1]);
            assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[1] <= 1.0 + 1e-5 && r[2].abs() < 1e-6);
            assert!((tip[2] - 0.1).abs() < 1e-6 && (tip[0] - r[0]).abs() < 1e-6);
            assert_eq!(c.normals[s], [0.0, 0.0, 1.0]);
        }
        // same strands again; a quarter of them at share 0.25
        assert_eq!(g.coat(1.0).points, c.points);
        let q = g.coat(0.25).guides.len();
        assert!((12..=13).contains(&q), "{q}");
        // a piece of clump strands only still grows
        let clumps = Groom { tri_counts: vec![[0, 30, 4, 0]], ..g.clone() };
        assert_eq!(clumps.coat(1.0).guides.len(), 30);
        // 50 strands x 2 points x 2 vertices; coloured from the guides
        let glb = g.coat_glb("t", &c, 0.001, &[[255, 0, 0], [255, 0, 0], [255, 0, 0]], serde_json::json!({}));
        assert_eq!(&glb[0..4], b"glTF");
    }

    #[test]
    fn a_cut_coat_keeps_every_area() {
        // a strip of 20 root triangles along x, clump members only: grown triangle by triangle
        let mut pts = Vec::new();
        for i in 0..21 {
            for y in [0.0, 1.0] {
                pts.extend([[i as f32, y, 0.0], [i as f32, y, 0.1]]);
            }
        }
        let roots: Vec<[u32; 3]> = (0..20u32).map(|i| [2 * i, 2 * i + 2, 2 * i + 1]).collect();
        let g = Groom { tint_weight: 1.0, strands: 42, points_per_strand: 2, points: pts, w: vec![0.0; 84], roots, lengths: vec![], root_uv: vec![], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![[0, 20, 2, 0]; 20], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, tint_map: 0, length_map: 0, mat_map: 0,
 limit: Default::default(), curl: Default::default(), sim: None };
        let c = g.coat(1.0);
        assert_eq!(c.guides.len(), 400);
        // the first fifth (the share drawn at a distance) is spread over the strip: in the grown order it held
        // the first 4 triangles only; shuffled, 80 strands leave at most a chance gap
        let mut hit = [false; 20];
        for s in 0..80 {
            hit[(c.points[2 * s][0] as usize).min(19)] = true;
        }
        assert!(hit.iter().filter(|&&h| h).count() >= 18, "{hit:?}");
        // each strand keeps its own points, guides and normal; the order is the same every time
        for s in 0..400 {
            let (t, w) = c.guides[s];
            let x = [0, 1, 2].iter().map(|&q| w[q] * g.points[t[q] as usize * 2][0]).sum::<f32>();
            assert!((x - c.points[2 * s][0]).abs() < 1e-4);
        }
        assert_eq!(g.coat(1.0).points, c.points);
    }

    #[test]
    fn stored_skin_weights_map_and_blend_top_four() {
        let mut g = hanging(2, 0.0, 0.0, false);
        g.strands = 3;
        g.bones = vec![0x10, 0x20, 0x30, 0x40, 0x50];
        // guide 0: 5 active bones + 1 zero-weight OOB sentinel (0xFF)
        // guide 1: bone 1 (100%)
        // guide 2: bone 2 (50%) + bone 0 (50%)
        g.skin_bones = vec![
            [0, 1, 2, 3, 4, 255, 0, 0],
            [1, 0, 0, 0, 0, 0, 0, 0],
            [2, 0, 0, 0, 0, 0, 0, 0],
        ];
        g.skin_weights = vec![
            [100, 60, 50, 30, 15, 0, 0, 0],
            [255, 0, 0, 0, 0, 0, 0, 0],
            [128, 127, 0, 0, 0, 0, 0, 0],
        ];
        let map: std::collections::HashMap<u32, u16> = [(0x10, 10), (0x20, 20), (0x30, 30), (0x40, 40), (0x50, 50)].into();
        // guide 0 keeps top 4 (joints 10, 20, 30, 40) and drops the 5th (50), summing to 255
        let (j, w) = g.guide_skin(0, &map).unwrap();
        assert_eq!(j, [10, 20, 30, 40]);
        assert_eq!(w.iter().map(|&x| x as u32).sum::<u32>(), 255);
        assert!(w[0] > w[1] && w[1] > w[2] && w[2] > w[3]);
        // barycentric blend [0, 0.5, 0.5]: guide 1 (bone 20 = 0.5) + guide 2 (bone 30 = 0.25, bone 10 = 0.25)
        let (j, w) = g.strand_skin([0, 1, 2], [0.0, 0.5, 0.5], &map).unwrap();
        assert_eq!(j[0], 20);
        assert_eq!(w.iter().map(|&x| x as u32).sum::<u32>(), 255);
        assert!((w[0] as i32 - 128).abs() <= 1, "{w:?}");
        assert_eq!(w[3], 0);
        // unmapped skeleton returns None
        assert!(g.guide_skin(0, &std::collections::HashMap::new()).is_none());
        assert!(g.strand_skin([0, 1, 2], [1.0, 0.0, 0.0], &std::collections::HashMap::new()).is_none());
    }

    #[test]
    fn strands_are_cut_at_the_stored_limit() {
        let k = 5;
        let up = |x: f32, y: f32| (0..k).map(move |j| [x, y, 0.01 * j as f32]);
        let mut g = hanging(k, 0.0, 0.0, false);
        g.strands = 3;
        g.points = up(0.0, 0.0).chain(up(0.01, 0.0)).chain(up(0.0, 0.01)).collect();
        g.w = vec![0.0; 15];
        g.roots = vec![[0, 1, 2]];
        g.lengths = vec![0.04; 3];
        g.length_var = [0.0, 1.0];
        g.root_uv = vec![[0.5, 0.5]; 3];
        g.tri_counts = vec![[20, 0, 0, 0]];
        let tall = |g: &Groom| g.coat(1.0).points.iter().fold(0.0f32, |m, p| m.max(p[2]));
        assert!((tall(&g) - 0.04).abs() < 1e-5, "no limit");
        g.limit = LengthLimit { lo: 0.0, hi: 0.01, map: None };
        assert!((tall(&g) - 0.01).abs() < 1e-5, "{}", tall(&g));
        // the map's green scales the limit, not the strand
        let map = |v: u8| Some(std::sync::Arc::new(MatMap::new(1, 1, vec![0, v, 0, 255]).unwrap()));
        g.limit.map = map(51);
        assert!((tall(&g) - 0.002).abs() < 1e-5, "{}", tall(&g));
        g.limit = LengthLimit { lo: 0.0, hi: 0.08, map: map(204) };
        assert!((tall(&g) - 0.04).abs() < 1e-5, "a limit above the guides changes nothing");
    }

    #[test]
    fn clumps_take_strands_by_the_density_at_their_root() {
        let k = 3;
        let at = |x: f32, y: f32| (0..k).map(move |j| [x, y, 0.01 * j as f32]);
        let mut g = hanging(k, 0.0, 0.0, false);
        g.strands = 6;
        g.points = [(0.0, 0.0), (0.1, 0.0), (0.0, 0.1), (1.0, 0.0), (1.1, 0.0), (1.0, 0.1)].into_iter().flat_map(|(x, y)| at(x, y)).collect();
        g.w = vec![0.0; 18];
        g.roots = vec![[0, 1, 2], [3, 4, 5]];
        g.tri_counts = vec![[0, 60, 2, 0], [0, 60, 2, 0]];
        g.clump_type = 0;
        g.head = vec![0; 0xC0];
        g.corners = [200, 200, 200, 50, 50, 50].map(|d| [d, 1, 0, 0]).to_vec();
        let c = g.coat(1.0);
        let first = c.guides.iter().filter(|(t, _)| t[0] == 0).count();
        assert_eq!((c.guides.len(), first), (120, 96), "four strands in five go where it is four times as dense");
        g.corners = vec![[0, 1, 0, 0]; 6];
        assert_eq!(g.coat(1.0).guides.len(), 120, "without densities the stored counts are shared evenly");
    }

    #[test]
    fn a_mirrored_shape_is_turned_over() {
        let shape = Style { lo: [-0.01, -0.01], hi: [0.01, 0.01], samples: vec![0, u32::MAX] };
        let src = [[0.0; 3], [0.0, 0.0, 0.1]];
        let of = |m| shape.shaped(&src, 2, &|_| [1.0, 0.0, 0.0], false, m, &|_| 1.0);
        let (a, b) = (of(false), of(true));
        for j in 0..2 {
            assert!((a[j][0] + b[j][0]).abs() < 1e-6 && (a[j][1] - b[j][1]).abs() < 1e-6 && a[j][0].abs() > 0.005);
        }
    }

    #[test]
    fn mode16_keeps_one_offset_per_strand_and_weights_density() {
        // 3 guides forming a root triangle in XY plane; guide 0 bends 90 degrees (+Z then +X)
        // with high density (255) and 10mm clump radius; guides 1 and 2 have density 0.
        let mut head = vec![0u8; 0xC0];
        // four different seeds
        for i in 0..4 { head[0x80 + 4 * i] = 10 + i as u8; }
        // pull profile at 0x90..0xA0 all 0 => (1 - pull) == 1.0 along full strand
        let pts = vec![
            // guide 0: 4 CVs bending from +Z to +X
            [0.0, 0.0, 0.0], [0.0, 0.0, 0.05], [0.05, 0.0, 0.05], [0.10, 0.0, 0.05],
            // guide 1
            [0.1, 0.0, 0.0], [0.1, 0.0, 0.05], [0.15, 0.0, 0.05], [0.20, 0.0, 0.05],
            // guide 2
            [0.0, 0.1, 0.0], [0.0, 0.1, 0.05], [0.05, 0.1, 0.05], [0.10, 0.1, 0.05],
        ];
        let g = Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: 4,
            points: pts,
            w: vec![0.0; 12],
            roots: vec![[0, 1, 2]],
            lengths: vec![],
            root_uv: vec![],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[0, 60, 1, 0]],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 42,
            length_var: [0.0, 1.0],
            head,
            corners: vec![[255, 10, 0, 0], [0, 10, 0, 0], [0, 10, 0, 0]],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 1,
            guide_tri: vec![0, 0, 0],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        let c = g.coat(1.0);
        // the strands are counted per guide (255 on guide 0, none on the others), not by c1 (60)
        assert_eq!(g.stored_clumped(), 255);
        assert_eq!(c.guides.len(), 255);
        assert!(c.clumps.iter().all(|&id| id == 1), "guides 1 and 2 store no strands");
        // the offset stays the same all the way down, whatever way the guide turns
        let mut max_root_r = 0.0f32;
        let mut max_tip_dz = 0.0f32;
        for s in 0..c.clumps.len() {
            let r0 = c.points[4 * s];
            let rr = (r0[0] * r0[0] + r0[1] * r0[1]).sqrt();
            max_root_r = max_root_r.max(rr);
            let tip = c.points[4 * s + 3];
            max_tip_dz = max_tip_dz.max((tip[2] - 0.05).abs());
        }
        // the table reaches 1.386 radii from the centre
        assert!(max_root_r <= 0.0139, "offset exceeded the table's reach: {max_root_r}");
        assert!(max_tip_dz < 1e-5, "the offset does not turn with the guide: {max_tip_dz}");
        // the second style group's first number leans the whole clump, all strands alike
        let mut leaning = g.clone();
        leaning.curl[1].bend = 0.5;
        let l = leaning.coat(1.0);
        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let by = |s: usize| sub(l.points[4 * s + 3], c.points[4 * s + 3]);
        assert!(dot(by(0), by(0)).sqrt() > 0.005);
        assert!((0..c.clumps.len()).all(|s| { let e = sub(by(s), by(0)); dot(e, e).sqrt() < 1e-5 }));
        // lengths vary per clump (+0x64), not by the scattered strands' pair
        let ends = |g: &Groom| { let c = g.coat(1.0); (0..c.clumps.len()).map(|s| (0..3).map(|j| { let (a, b) = (c.points[4 * s + j], c.points[4 * s + j + 1]); (0..3).map(|x| (a[x] - b[x]).powi(2)).sum::<f32>().sqrt() }).sum::<f32>()).collect::<Vec<_>>() };
        let mut v = g.clone();
        v.lengths = vec![0.15; 3];
        v.length_var = [1.0, 0.0];
        assert!(ends(&v).iter().all(|l| (l - 0.15).abs() < 1e-3), "+0x60 is for scattered strands");
        v.head[0x64..0x68].copy_from_slice(&[0x00, 0x3c, 0x00, 0x38]); // 1.0, 0.5
        let l = ends(&v);
        assert!(l[0] < 0.149 && l.iter().all(|x| (x - l[0]).abs() < 1e-3), "one length for the whole clump");
        v.head[0x68..0x6c].copy_from_slice(&[0x00, 0x3c, 0x00, 0x38]);
        let l = ends(&v);
        assert!(l.iter().any(|x| (x - l[0]).abs() > 0.01), "then each strand its own");
        // noise and curl of clumped strands: the second style group, in at most four shared bundles
        let st = crate::hairgen::Style { curl: 0.002, curl_freq: 20.0, ..Default::default() };
        let mut first = g.clone();
        first.curl[0] = st;
        assert_eq!(first.coat(1.0).points, c.points, "the first group is for scattered strands");
        let mut second = g.clone();
        second.curl[1] = st;
        let d = second.coat(1.0);
        // (each strand's own direction turns the offset a little: 0.3 mm of slack)
        let mut moves: Vec<[f32; 2]> = Vec::new();
        for s in 0..c.clumps.len() {
            let (p, q) = (c.points[4 * s], d.points[4 * s]);
            let m = [q[0] - p[0], q[1] - p[1]];
            if !moves.iter().any(|o| ((o[0] - m[0]).powi(2) + (o[1] - m[1]).powi(2)).sqrt() < 3e-4) {
                moves.push(m);
            }
        }
        assert!((2..=4).contains(&moves.len()), "{moves:?}");
    }

    #[test]
    fn mode4_places_clump_centre_at_triangle_centroid() {
        let pts = vec![
            [0.0, 0.0, 0.0], [0.0, 0.0, 0.1],
            [0.3, 0.0, 0.0], [0.3, 0.0, 0.1],
            [0.0, 0.3, 0.0], [0.0, 0.3, 0.1],
        ];
        let g = Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: 2,
            points: pts,
            w: vec![0.0; 6],
            roots: vec![[0, 1, 2]],
            lengths: vec![],
            root_uv: vec![],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[0, 10, 4, 0]],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 7,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![[255, 0, 0, 0]; 3],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 2,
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
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        let c = g.coat(1.0);
        assert_eq!(c.guides.len(), 10);
        for s in 0..10 {
            let r = c.points[2 * s];
            assert!((r[0] - 0.1).abs() < 1e-5 && (r[1] - 0.1).abs() < 1e-5, "not at centroid: {r:?}");
        }
    }

    #[test]
    fn style_steps_selects_expected_style_curve() {
        // Two style records: style 0 shifts along root normal (+Z) by +0.05, style 1 by -0.05.
        // Strands extend along +X so tangent (+X) is perpendicular to root normal (+Z).
        let pack = |x: u32, y: u32, z: u32| (x & 1023) | ((y & 1023) << 10) | ((z & 4095) << 20);
        let st0 = Style { lo: [0.0, 0.0], hi: [0.05, 0.05], samples: vec![pack(0, 0, 0), pack(1023, 1023, 2048), pack(1023, 1023, 4095)] };
        let st1 = Style { lo: [-0.05, -0.05], hi: [0.0, 0.0], samples: vec![pack(1023, 1023, 0), pack(0, 0, 2048), pack(0, 0, 4095)] };
        let pts = vec![
            [0.0, 0.0, 0.0], [0.05, 0.0, 0.0], [0.1, 0.0, 0.0],
            [0.1, 0.0, 0.0], [0.15, 0.0, 0.0], [0.2, 0.0, 0.0],
            [0.0, 0.1, 0.0], [0.05, 0.1, 0.0], [0.1, 0.1, 0.0],
        ];
        let mut g = Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: 3,
            points: pts,
            w: vec![0.0; 9],
            roots: vec![[0, 1, 2]],
            lengths: vec![0.1; 3],
            root_uv: vec![],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[8, 0, 0, 0]],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 1,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![st0, st1],
            clump_type: 3,
            guide_tri: vec![],
            twist: vec![[128, 128, 128, 128]; 3],
            style_steps: vec![[255, 255, 255, 255]; 3], // always < 1.0 -> style 0
            cull_groups: vec![0xe4],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        let c0 = g.coat(1.0);
        g.style_steps = vec![[0, 0, 0, 255]; 3]; // always >= 0.0 -> style 1
        let c1 = g.coat(1.0);
        assert_eq!(c0.guides.len(), 8);
        assert_eq!(c1.guides.len(), 8);
        let diff: f32 = (0..8).map(|s| {
            let (p0, p1) = (c0.points[3 * s + 2], c1.points[3 * s + 2]);
            (p0[0] - p1[0]).abs() + (p0[1] - p1[1]).abs() + (p0[2] - p1[2]).abs()
        }).sum();
        assert!(diff > 0.1, "expected style_steps to switch style curves, diff={diff}");
        // shapes counted one at a time (a braid's plaits): every strand is
        // drawn once with each, whatever the thresholds say
        g.head = vec![0; 0xC0];
        g.head[0x50] = 2; // a direction of each strand's own
        let second = g.coat(1.0);
        g.style_steps = vec![[255, 255, 255, 255]; 3];
        let first = g.coat(1.0);
        g.head[0x54] = 1;
        let both = g.coat(1.0);
        assert_eq!((both.guides.len(), both.points.len()), (16, 16 * 3));
        let has = |c: &Coat, p: &[[f32; 3]]| c.points.chunks_exact(3).any(|q| q == p);
        assert!(first.points.chunks_exact(3).chain(second.points.chunks_exact(3)).all(|p| has(&both, p)));
        // a shape with more steps than the strand has points keeps them all
        g.styles[0].samples = (0..9u32).map(|i| pack((i % 2) * 1023, 0, i * 511)).collect();
        g.styles.truncate(1);
        let fine = g.coat(1.0);
        assert_eq!((fine.k, fine.guides.len(), fine.points.len()), (9, 8, 72));
        let side = |p: &[[f32; 3]], j: usize| { let e = [0, 1, 2].map(|x| p[j][x] - (p[j - 1][x] + p[j + 1][x]) * 0.5); (e[0] * e[0] + e[1] * e[1] + e[2] * e[2]).sqrt() };
        for p in fine.points.chunks_exact(9) {
            assert!((1..8).all(|j| side(p, j) > 0.02), "a bend is lost");
        }
    }

    #[test]
    fn mode16_covers_every_weighted_guide_without_poisson_dropout() {
        // 100 unit-weight eyelash guides with 1 strand per guide: deterministic
        // proportional allocation must cover 100/100 guides at share=1.0 (0 dropped)
        // and 50 distinct guides at share=0.5 (no duplicate stacking).
        let n = 100usize;
        let mut pts = Vec::with_capacity(n * 2);
        let mut roots = Vec::with_capacity(n);
        let mut tri_counts = Vec::with_capacity(n);
        let mut guide_tri = Vec::with_capacity(n);
        for i in 0..n {
            let x = i as f32 * 0.001;
            pts.push([x, 0.0, 0.0]);
            pts.push([x, -0.005, 0.002]);
            roots.push([i as u32, ((i + 1) % n) as u32, ((i + 2) % n) as u32]);
            tri_counts.push([0, 1, 1, 4]);
            guide_tri.push(i as u32);
        }
        let g = Groom {
            tint_weight: 1.0,
            strands: n,
            points_per_strand: 2,
            points: pts,
            w: vec![0.0; n * 2],
            roots,
            lengths: vec![],
            root_uv: vec![],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts,
            width: 0.0001,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 7,
            length_var: [0.0, 1.0],
            head: vec![0u8; 0xC0],
            corners: vec![[1, 4, 1, 255]; n],
            clump_scale: [0.0, 0.0],
            styles: vec![],
            clump_type: 1,
            guide_tri,
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        let full = g.coat(1.0);
        assert_eq!(full.clumps.len(), n);
        let mut uniq_full: Vec<u32> = full.clumps.clone();
        uniq_full.sort_unstable();
        uniq_full.dedup();
        assert_eq!(uniq_full.len(), n, "every weighted guide must get a strand at share=1.0");

        let half = g.coat(0.5);
        assert_eq!(half.clumps.len(), n / 2);
        let mut uniq_half: Vec<u32> = half.clumps.clone();
        uniq_half.sort_unstable();
        uniq_half.dedup();
        assert_eq!(uniq_half.len(), n / 2, "share=0.5 must sample without replacement");
    }

    #[test]
    fn mat_map_bilinear_wrap_and_variant_override() {
        // 2x2 RGBA MatMap:
        //   (x=0, y=0) = pure R (v0), (x=1, y=0) = pure G (v1),
        //   (x=0, y=1) = pure B (v2), (x=1, y=1) = pure A (v3).
        let mm = MatMap::new(2, 2, vec![
            255, 0, 0, 0,   0, 255, 0, 0,
            0, 0, 255, 0,   0, 0, 0, 255,
        ]).expect("valid 2x2 MatMap");
        // Exact texel centres (no V-flip):
        let s00 = mm.sample_steps(0.25, 0.25);
        assert!((s00[0] - 1.0).abs() < 1e-5 && (s00[1] - 1.0).abs() < 1e-5 && (s00[2] - 1.0).abs() < 1e-5);
        let s10 = mm.sample_steps(0.75, 0.25);
        assert!(s10[0].abs() < 1e-5 && (s10[1] - 1.0).abs() < 1e-5 && (s10[2] - 1.0).abs() < 1e-5);
        let s01 = mm.sample_steps(0.25, 0.75);
        assert!(s01[0].abs() < 1e-5 && s01[1].abs() < 1e-5 && (s01[2] - 1.0).abs() < 1e-5);
        let s11 = mm.sample_steps(0.75, 0.75);
        assert!(s11[0].abs() < 1e-5 && s11[1].abs() < 1e-5 && s11[2].abs() < 1e-5);
        // Wrap addressing and bilinear midpoint between R and G:
        assert_eq!(mm.sample_steps(1.25, 0.25), s00);
        assert_eq!(mm.sample_steps(0.25, -0.25), s01);
        let mid = mm.sample_steps(0.5, 0.25);
        assert!((mid[0] - 0.5).abs() < 1e-5 && (mid[1] - 1.0).abs() < 1e-5);

        // Two root triangles: tri 0 in pure R (v0), tri 1 in pure G (v1).
        // Even with uniform pick_steps [64, 128, 191, 255], MatMap must override variants
        // on both scattered (c0) and clumped (c1) strands.
        let pts = vec![
            // tri 0 (u=0.25, v=0.25 -> pure R)
            [0.0, 0.0, 0.0], [0.0, 0.0, 0.1],
            [0.1, 0.0, 0.0], [0.1, 0.0, 0.1],
            [0.0, 0.1, 0.0], [0.0, 0.1, 0.1],
            // tri 1 (u=0.75, v=0.25 -> pure G)
            [1.0, 0.0, 0.0], [1.0, 0.0, 0.1],
            [1.1, 0.0, 0.0], [1.1, 0.0, 0.1],
            [1.0, 0.1, 0.0], [1.0, 0.1, 0.1],
        ];
        let mut g = Groom {
            tint_weight: 1.0,
            strands: 6,
            points_per_strand: 2,
            points: pts,
            w: vec![0.0; 12],
            roots: vec![[0, 1, 2], [3, 4, 5]],
            lengths: vec![0.1; 6],
            root_uv: vec![[0.25, 0.25]; 3].into_iter().chain(vec![[0.75, 0.25]; 3]).collect(),
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[20, 20, 2, 0], [20, 20, 2, 0]],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![[64, 128, 191, 255]; 6],
            seed: 9,
            length_var: [0.0, 1.0],
            head: vec![0u8; 0xC0],
            // per guide, 40 in all: the same total as c1
            corners: [7, 7, 6, 7, 7, 6].map(|n| [n, 2, 0, 0]).to_vec(),
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![0, 0, 0, 1, 1, 1],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: None,
        };
        for clump_type in [0u8, 1u8] {
            g.clump_type = clump_type;
            let coat = g.coat_with_mat_map(1.0, None, Some(&mm));
            assert_eq!(coat.variants.len(), 80);
            for (s, (tri, _)) in coat.guides.iter().enumerate() {
                let expected = if tri[0] < 3 { 0u8 } else { 1u8 };
                assert_eq!(coat.variants[s], expected, "clump_type={clump_type} strand {s} tri={tri:?}");
            }
        }
    }

    #[test]
    fn parse_style_records_uses_sys_header_dimensions_for_non_monotonic_curves() {
        let pack = |x: f32, y: f32, z: f32| -> u32 {
            let qx = (x.clamp(0.0, 1.0) * 1023.0).round() as u32;
            let qy = (y.clamp(0.0, 1.0) * 1023.0).round() as u32;
            let qz = (z.clamp(0.0, 1.0) * 4095.0).round() as u32;
            qx | (qy << 10) | (qz << 20)
        };
        let to_f16 = |v: f32| -> u16 {
            let bits = v.to_bits();
            let sign = ((bits >> 16) & 0x8000) as u16;
            let exp = ((bits >> 23) & 0xff) as i32 - 127;
            let mant = bits & 0x7fffff;
            if v == 0.0 {
                return sign;
            }
            let h_exp = (exp + 15).clamp(1, 30) as u16;
            sign | (h_exp << 10) | ((mant >> 13) as u16)
        };
        let build_res = |sys_samples: u8, sys_count: u8, z_seq: &[f32]| -> Resource {
            let mut sys = vec![0u8; 0x180];
            sys[0x1A] = TYPE_GROOM;
            sys[0x1C..0x20].copy_from_slice(&GROOM_TAG.to_le_bytes());
            // buffer descriptor at sys+0x140 (virtual ptr 0x5000_0140)
            sys[0x70..0x78].copy_from_slice(&0x5000_0140u64.to_le_bytes());
            // gfx offset 0 (virtual ptr 0x6000_0000)
            sys[0x140 + 0x18..0x140 + 0x20].copy_from_slice(&0x6000_0000u64.to_le_bytes());
            sys[0x130] = sys_samples;
            sys[0x131] = sys_count;

            // Minimal gfx buffer: header (0xC0) + 1 strand x 4 points (32 bytes at 0xC0) + styles at 0xE0.
            let n_samp = z_seq.len();
            let n_recs = 2usize;
            let st_off = 0xE0usize;
            let rec_stride = 8 + 4 * n_samp;
            let mut gfx = vec![0u8; st_off + n_recs * rec_stride];
            gfx[0x20..0x24].copy_from_slice(&(st_off as u32).to_le_bytes());
            gfx[0x44..0x48].copy_from_slice(&0xC0u32.to_le_bytes()); // b5 = points
            gfx[0x58..0x5A].copy_from_slice(&1u16.to_le_bytes()); // S = 1
            gfx[0x5A..0x5C].copy_from_slice(&0u16.to_le_bytes()); // T = 0
            gfx[0x5C..0x60].copy_from_slice(&4u32.to_le_bytes()); // K = 4
            for j in 0..4usize {
                let z = to_f16(j as f32 * 0.1);
                let p = 0xC0 + j * 8;
                gfx[p + 4..p + 6].copy_from_slice(&z.to_le_bytes());
            }
            for r in 0..n_recs {
                let o = st_off + r * rec_stride;
                let lo_x = to_f16(if r == 0 { -0.01 } else { -0.015 });
                let lo_y = to_f16(-0.01);
                let hi_x = to_f16(0.01);
                let hi_y = to_f16(0.015);
                gfx[o..o + 2].copy_from_slice(&lo_x.to_le_bytes());
                gfx[o + 2..o + 4].copy_from_slice(&lo_y.to_le_bytes());
                gfx[o + 4..o + 6].copy_from_slice(&hi_x.to_le_bytes());
                gfx[o + 6..o + 8].copy_from_slice(&hi_y.to_le_bytes());
                for (i, &z) in z_seq.iter().enumerate() {
                    let v = pack(if i % 2 == 0 { 0.0 } else { 1.0 }, 0.5, z);
                    gfx[o + 8 + 4 * i..o + 12 + 4 * i].copy_from_slice(&v.to_le_bytes());
                }
            }
            Resource { sys, gfx, gfx_base: 0 }
        };

        // Non-monotonic coiled/dreadlock style curve: z dips from 0.20 -> 0.12 and 0.60 -> 0.50 before reaching 1.0.
        let coiled_z = [0.0f32, 0.20, 0.12, 0.60, 0.50, 1.0];
        let g = parse(&build_res(coiled_z.len() as u8, 2, &coiled_z)).expect("parse coiled groom");
        assert_eq!(g.styles.len(), 2, "must parse both style records via sys+0x130/0x131");
        assert_eq!(g.styles[0].samples.len(), coiled_z.len());
        assert_eq!(g.styles[1].samples.len(), coiled_z.len());
        assert!((g.styles[0].at(1.0)[2] - 1.0).abs() < 1e-3, "tip z must reach 1.0, not truncate at first coil");

        // Applying record 0 to a 0.30 m strand must preserve full 0.30 m reach instead of collapsing to 0.06 m.
        let mut strand = [[0.0f32, 0.0, 0.0], [0.0, 0.0, 0.10], [0.0, 0.0, 0.20], [0.0, 0.0, 0.30]];
        g.styles[0].apply(&mut strand, &|_| [1.0, 0.0, 0.0], false, &|_| 1.0);
        assert!((strand[3][2] - 0.30).abs() < 1e-3, "coiled dreadlock tip should stay at full length, got {:?}", strand[3]);

        // Fallback when sys+0x130/0x131 are 0: monotonic curves still parse cleanly.
        let mono_z = [0.0f32, 0.25, 0.50, 0.75, 1.0];
        let g_fb = parse(&build_res(0, 0, &mono_z)).expect("parse fallback monotonic groom");
        assert_eq!(g_fb.styles.len(), 2);
        assert_eq!(g_fb.styles[0].samples.len(), mono_z.len());
    }

    #[test]
    fn multi_set_grown_strands_and_length_map_loader() {
        let k = 4;
        let up = |x: f32, y: f32| (0..k).map(move |j| [x, y, 0.02 * j as f32]);
        let mut g = hanging(k, 0.0, 0.0, false);
        g.strands = 3;
        g.points = up(0.0, 0.0).chain(up(0.01, 0.0)).chain(up(0.0, 0.01)).collect();
        g.w = vec![0.0; 12];
        g.roots = vec![[0, 1, 2]];
        g.lengths = vec![0.06; 3];
        g.tri_counts = vec![[10, 0, 0, 0]];
        g.head = vec![0u8; 0xC0];
        g.head[0x54] = 1; // 1 shape per set -> 3 sets
        g.twist = vec![[128; 4]; 3];
        let s = Style { lo: [-0.005, -0.005], hi: [0.005, 0.005], samples: vec![0, 512 | (512 << 10) | (2048 << 20), 512 | (512 << 10) | (4095 << 20)] };
        g.styles = vec![s.clone(), s.clone(), s];
        assert_eq!(g.stored_strands(), 10);
        assert_eq!(g.shape_sets(), 3);
        assert_eq!(g.grown_strands(), 30);
        let c = g.coat(1.0);
        assert_eq!(c.stored, 30);
        assert_eq!(c.guides.len(), 30);
        // load_length_map is a no-op when length_map == 0 and preserves an existing loaded map.
        g.length_map = 0;
        g.load_length_map(std::path::Path::new("."));
        assert!(g.limit.map.is_none());
        let existing = std::sync::Arc::new(MatMap::new(1, 1, vec![0, 128, 0, 255]).unwrap());
        g.length_map = 0x1234_5678;
        g.limit.map = Some(existing.clone());
        g.load_length_map(std::path::Path::new("."));
        assert!(std::sync::Arc::ptr_eq(g.limit.map.as_ref().unwrap(), &existing));
    }
}
