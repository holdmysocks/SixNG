//! Strand hair in model exports: the full strand set the game grows from a
//! groom's guides (`Groom::coat`, by the game's generation arithmetic in
//! `hairgen`), written as line strips with the per-strand values Blender's
//! hair curves use: root UV, width along the strand, clump and colour
//! variant. `scripts/blender_hair_curves.py` turns such a GLB into hair
//! curves objects.
//!
//! Every point of a piece carries:
//! - `TEXCOORD_0`: the strand's root UV (the barycentric blend of its
//!   three guides' root UVs; the same for every point of the strand),
//! - `_WIDTH`: the strand's width (metres) at that point: with the game's
//!   strand tables, the width and thickness curve of the strand variant's
//!   parameter ramp (`slot_params`), as the viewer draws it; else the
//!   groom's stored width and taper,
//! - `_CLUMP`: the strand's clump (1-based; 0 = a scattered strand),
//! - `_VARIANT`: the strand's colour variant 0-3 (which of the four colour
//!   ramps of its colour set the game's strand shader takes),
//! - `COLOR_0` (when the piece's colours are known, `HairColour`): the
//!   strand's colour at that point, linear RGB.
//!
//! Before the strands are grown, the guides are settled as the viewer
//! settles them (`Groom::settle_in`: gravity, rest lengths, the pull back
//! to the stored shape), out of the body's colliders
//! (`character_colliders`: the body bound's round pieces and boxes and
//! those of the garments, as the viewer builds them) and, for scalp hair
//! under a hat, inside its crown; the strands are then grown with the
//! style pass damped near the colliders (`Groom::coat_with`).
//!
//! Each mesh's extras give `points_per_strand`, `strands`, the piece's slot,
//! placeholder, bone and groom offset, and in a character export
//! `head_mesh` and `head_uv_set`: the head mesh and which of its UV sets
//! (`TEXCOORD_n`) the root UVs are coordinates in (`root_uv_set`).
use crate::gltf::StrandPrim;
use crate::groom::{Coat, Colliders, Cuboid, Groom, Shell, Surface, Taper};
use serde_json::{json, Value};

/// How much of the hair to write.
#[derive(Debug, Clone)]
pub struct Options {
    /// Share of the strands the groom stores, 0..1.
    pub density: f32,
    /// At most this many strands per piece (0 = no cap).
    pub max_strands: usize,
    /// Points per strand, resampled along its length (0 = as stored).
    pub points: usize,
    /// Also write each piece's guide strands, as `<piece>_guides`.
    pub guides: bool,
    /// Settle the guides before growing the strands (`Groom::settle_in`),
    /// as the viewer does; false keeps the stored guides.
    pub settle: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { density: 1.0, max_strands: 0, points: 0, guides: true, settle: true }
    }
}

/// The share of `g`'s stored strands that `o` asks for.
pub fn share(g: &Groom, o: &Options) -> f32 {
    let mut s = o.density.clamp(0.0, 1.0);
    let stored = g.stored_strands();
    if o.max_strands > 0 && stored > 0 {
        s = s.min(o.max_strands as f32 / stored as f32);
    }
    s
}

/// `pts` (one strand) resampled to `k` points evenly spaced along its
/// length. The points past a strand's cut repeat its last one, so they
/// are dropped first.
pub fn resample(pts: &[[f32; 3]], k: usize) -> Vec<[f32; 3]> {
    if k < 2 || pts.len() < 2 {
        return pts.to_vec();
    }
    let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    let mut acc = vec![0.0f32];
    for w in pts.windows(2) {
        acc.push(acc.last().unwrap() + d(w[0], w[1]));
    }
    let total = *acc.last().unwrap();
    if total <= 0.0 {
        return vec![pts[0]; k];
    }
    let mut out = Vec::with_capacity(k);
    let mut seg = 0;
    for i in 0..k {
        let t = total * i as f32 / (k - 1) as f32;
        while seg + 2 < acc.len() && acc[seg + 1] < t {
            seg += 1;
        }
        let span = (acc[seg + 1] - acc[seg]).max(1e-12);
        let f = ((t - acc[seg]) / span).clamp(0.0, 1.0);
        let (a, b) = (pts[seg], pts[seg + 1]);
        out.push([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]);
    }
    out
}

/// The colours of a piece's strands, as the viewer draws them: per colour
/// variant, the colour along the strand.
pub enum HairColour {
    /// The game's colour set (`hairtone::StrandData`): four colour ramps,
    /// the atlas colour (sRGB-encoded) along the strand.
    Set(Box<[crate::hairtone::ColourRamp; 4]>),
    /// Without the strand tables: the item's colour preset per variant, its
    /// two colours from root to tip (`hairtone::ramp`, taken as linear).
    Presets(Box<[crate::hairtone::Preset; 4]>),
}

impl HairColour {
    /// Linear RGB of variant `variant` at `t` along the strand (0 root, 1 tip).
    pub fn at(&self, variant: u8, t: f32) -> [f32; 3] {
        let v = (variant & 3) as usize;
        match self {
            HairColour::Set(r) => r[v].at(t).map(|x| {
                let x = x.clamp(0.0, 1.0);
                if x < 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
            }),
            HairColour::Presets(p) => crate::hairtone::ramp(p[v].a, p[v].b, t),
        }
    }
}

/// Wardrobe item category of each strand slot, as the outfit's strand
/// colour items name it (`pedlook::Outfit::strand_colours`).
pub const SLOT_CATEGORY: [(&str, &str); 5] = [("hair", "864b03ae"), ("brows", "7c50ad43"), ("lashes", "83a664e7"), ("beard", "44d2709f"), ("body hair", "a228cc57")];

/// The colours of a strand slot of an outfit, as the viewer picks them:
/// the colour set the outfit's colour item gives the slot's category, else
/// the one the slot's item names (its hair preset), looked up in the game's
/// strand tables; without a set there, the item's own colour presets
/// (unless their flag marks them as not a hair colour). Returns the
/// colours and the set's name hash.
pub fn slot_colour(outfit: &crate::pedlook::Outfit, slot: &str, tables: Option<&crate::hairtone::StrandData>, presets: Option<&crate::hairtone::Table>) -> Option<(HairColour, u32)> {
    let hex = |h: &str| u32::from_str_radix(h, 16).ok();
    let preset = outfit.parts.iter().find(|p| p.strands && p.slot == slot).and_then(|p| p.hair_preset.as_deref()).and_then(hex);
    let cat = SLOT_CATEGORY.iter().find(|c| c.0 == slot).map(|c| c.1);
    let set = cat.and_then(|c| outfit.strand_colours.iter().find(|x| x.0 == c)).and_then(|x| hex(&x.1)).or(preset)?;
    if let Some(cs) = tables.and_then(|t| t.colour_set(set)) {
        return Some((HairColour::Set(Box::new(cs.clone())), set));
    }
    let p = preset?;
    let v = presets?.variants(p)?;
    (!v[0].flag).then(|| (HairColour::Presets(Box::new(v)), p))
}

/// Parameter set per hair slot for a piece whose hair asset names none
/// (each asset names its own, `hairsets`): the sets one character's assets
/// name.
pub const DEFAULT_PARAMSETS: [(&str, &str); 3] = [("hair", "Long_HighGloss_000"), ("brows", "Eyebrows_MidGloss_000"), ("lashes", "Eyelashes_HighGloss_002")];

/// The strand parameter set of a slot, as the viewer picks it: the one the
/// hair asset `guid` names (`hairsets`), else the slot's default
/// (`DEFAULT_PARAMSETS`). Returns the set's name hash.
pub fn slot_param_set(sets: &crate::hairsets::AssetSets, guid: Option<&str>, slot: &str) -> Option<u32> {
    let asset = guid.and_then(|g| u64::from_str_radix(g, 16).ok()).and_then(|g| sets.of(g)).map(|s| s.param).filter(|&p| p != 0);
    asset.or_else(|| DEFAULT_PARAMSETS.iter().find(|d| d.0 == slot).map(|d| crate::meta7a::joaat(&d.1.to_ascii_lowercase())))
}

/// Animal fur strand colour & parameter sets resolved from `hairsets` by the
/// fur placeholder's 64-bit asset ID (`meta7a::asset_id(placeholder)`).
pub fn animal_fur_sets<'a>(
    sets: &crate::hairsets::AssetSets,
    placeholder: &str,
    tables: Option<&'a crate::hairtone::StrandData>,
) -> (Option<(HairColour, u32)>, Option<u32>, Option<&'a [crate::hairtone::ParamRamp; 4]>) {
    let guid = crate::meta7a::asset_id(placeholder);
    let Some(s) = sets.of(guid) else {
        return (None, None, None);
    };
    let colour = (s.colour != 0)
        .then(|| tables.and_then(|t| t.colour_set(s.colour)).map(|cs| (HairColour::Set(Box::new(cs.clone())), s.colour)))
        .flatten();
    let pset = (s.param != 0).then_some(s.param);
    let params = pset.and_then(|n| tables?.param_set(n));
    (colour, pset, params)
}

/// Spatial index of an exported animal/character model's skin linear RGB
/// colours (RAGE Z-up metres), for per-strand `mix(C, C * T, groom.tint_weight)`
/// animal fur tinting matching Model Viewer.
pub struct SkinTint {
    cell: f32,
    grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3])>>,
    all: Vec<([f32; 3], [f32; 3])>,
}

impl SkinTint {
    /// Build a spatial colour index from raw `(pos_rage_zup, linear_rgb)` samples.
    pub fn new(samples: Vec<([f32; 3], [f32; 3])>) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let cell = 0.05f32;
        let mut grid: std::collections::HashMap<(i32, i32, i32), Vec<([f32; 3], [f32; 3])>> = Default::default();
        for &(p, c) in &samples {
            let key = ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32, (p[2] / cell).floor() as i32);
            grid.entry(key).or_default().push((p, c));
        }
        Some(Self { cell, grid, all: samples })
    }

    /// Sample skin vertex linear RGB colours from an exported model GLB
    /// (decoding embedded PNG base-color textures + `baseColorFactor`,
    /// skipping eye/teeth/fur meshes; positions converted to RAGE Z-up).
    pub fn from_glb(model: &[u8]) -> Option<Self> {
        let (doc, bin) = glb_parts(model)?;
        let lin = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let mut img_cache: std::collections::HashMap<usize, Option<(u32, u32, Vec<u8>)>> = Default::default();
        let skip = ["eyes", "eyecaps", "teeth", "teeth accessory", "hair", "brows", "lashes", "beard", "body hair"];
        let mut raw_prims = Vec::new();
        let mut total_verts = 0usize;
        for node in doc["nodes"].as_array()? {
            let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
            let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
            if d.contains("_fur_") || d.contains("_eyes") || d.contains("_teeth") || skip.contains(&crate::pedlook::slot_of(&d).as_str()) {
                continue;
            }
            for pr in doc["meshes"][mi as usize]["primitives"].as_array().into_iter().flatten() {
                let Some(pos) = glb_floats(&doc, bin, &pr["attributes"]["POSITION"]) else { continue };
                let n = pos.len() / 3;
                if n == 0 {
                    continue;
                }
                total_verts += n;
                let uv = glb_floats(&doc, bin, &pr["attributes"]["TEXCOORD_0"]);
                let mat_idx = pr["material"].as_u64().map(|x| x as usize);
                raw_prims.push((pos, uv, mat_idx));
            }
        }
        let step = (total_verts / 20_000).max(1);
        let mut samples = Vec::with_capacity(total_verts / step + 1);
        for (pos, uv, mat_idx) in raw_prims {
            let mat = mat_idx.and_then(|i| doc["materials"].get(i));
            let pbr = mat.and_then(|m| m.get("pbrMetallicRoughness"));
            let factor = pbr
                .and_then(|p| p["baseColorFactor"].as_array())
                .filter(|a| a.len() >= 3)
                .map(|a| [a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32])
                .unwrap_or([1.0; 3]);
            let tint_mask = mat.and_then(|m| m["extras"]["tint_mask"].as_bool()).unwrap_or(false);
            let tex_idx = pbr.and_then(|p| p["baseColorTexture"]["index"].as_u64()).map(|x| x as usize);
            let decoded = tex_idx.and_then(|ti| {
                img_cache
                    .entry(ti)
                    .or_insert_with(|| {
                        let src_idx = doc["textures"].get(ti)?["source"].as_u64()? as usize;
                        let img_obj = doc["images"].get(src_idx)?;
                        let bv_idx = img_obj["bufferView"].as_u64()? as usize;
                        let bv = doc["bufferViews"].get(bv_idx)?;
                        let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
                        let len = bv["byteLength"].as_u64()? as usize;
                        let raw = bin.get(off..off + len)?;
                        let dec = image::load_from_memory(raw).ok()?.to_rgba8();
                        let (w, h) = dec.dimensions();
                        Some((w, h, dec.into_raw()))
                    })
                    .as_ref()
                    .map(|(w, h, px)| (*w, *h, px.as_slice()))
            });
            let n = pos.len() / 3;
            for vi in (0..n).step_by(step) {
                let mut c = factor;
                if let (Some((w, h, px)), Some(uvs)) = (decoded, uv.as_deref()) {
                    if vi * 2 + 1 < uvs.len() && w > 0 && h > 0 {
                        let x = ((uvs[vi * 2].rem_euclid(1.0)) * w as f32) as usize % w as usize;
                        let y = ((uvs[vi * 2 + 1].rem_euclid(1.0)) * h as f32) as usize % h as usize;
                        let o = (y * w as usize + x) * 4;
                        if o + 2 < px.len() {
                            let rgb = if tint_mask { [px[o + 1]; 3] } else { [px[o], px[o + 1], px[o + 2]] };
                            for ch in 0..3 {
                                c[ch] *= lin(rgb[ch]);
                            }
                        }
                    }
                }
                // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
                let p = [pos[vi * 3], -pos[vi * 3 + 2], pos[vi * 3 + 1]];
                samples.push((p, c.map(|v| v.clamp(0.0, 1.0))));
            }
        }
        Self::new(samples)
    }

    /// Nearest linear RGB skin colour to RAGE Z-up position `p`.
    pub fn nearest(&self, p: [f32; 3]) -> [f32; 3] {
        let kx = (p[0] / self.cell).floor() as i32;
        let ky = (p[1] / self.cell).floor() as i32;
        let kz = (p[2] / self.cell).floor() as i32;
        let mut best_d = f32::MAX;
        let mut best_c = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = self.grid.get(&(kx + dx, ky + dy, kz + dz)) {
                        for &(q, c) in bucket {
                            let d = (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) + (q[2] - p[2]).powi(2);
                            if d < best_d {
                                best_d = d;
                                best_c = Some(c);
                            }
                        }
                    }
                }
            }
        }
        if let Some(c) = best_c {
            return c;
        }
        self.all
            .iter()
            .min_by(|a, b| {
                let da = (a.0[0] - p[0]).powi(2) + (a.0[1] - p[1]).powi(2) + (a.0[2] - p[2]).powi(2);
                let db = (b.0[0] - p[0]).powi(2) + (b.0[1] - p[1]).powi(2) + (b.0[2] - p[2]).powi(2);
                da.total_cmp(&db)
            })
            .map_or([1.0; 3], |x| x.1)
    }
}

/// Width (metres) of a strand of variant `variant` at `t` along it (0 root,
/// 1 tip) by its parameter ramp: the ramp's width times its thickness
/// curve (at least 5 %), as the viewer draws it.
pub fn ramp_width(params: &[crate::hairtone::ParamRamp; 4], variant: u8, t: f32) -> f32 {
    let r = &params[(variant & 3) as usize];
    r.width * r.at(t)[3].max(0.05)
}

/// Strands of one piece as a `StrandPrim`: `points` are n strands of `k`
/// points; `uv`, `clump` and `variant` one value per strand. With `params`
/// the width along each strand is its variant's (`ramp_width`), else the
/// groom's (`Groom::width_at`). With `skin` (animal fur), blends each strand's
/// colour with the nearest skin sample `T` under its root by `g.tint_weight`
/// (`mix(C, C * T, tint_weight)`, or `T` when `colour` is `None`).
#[allow(clippy::too_many_arguments)]
fn prim(g: &Groom, name: String, k: usize, points: &[[f32; 3]], uv: &[[f32; 2]], clump: &[u32], variant: &[u8], colour: Option<&HairColour>, skin: Option<&SkinTint>, params: Option<&[crate::hairtone::ParamRamp; 4]>, o: &Options, extras: Value) -> StrandPrim {
    let n = if k == 0 { 0 } else { points.len() / k };
    let kk = if o.points >= 2 { o.points } else { k };
    let has_colour = colour.is_some() || skin.is_some();
    let tw = g.tint_weight.clamp(0.0, 1.0);
    let mut pos = Vec::with_capacity(n * kk);
    let (mut width, mut uvs, mut cl, mut var) = (Vec::with_capacity(n * kk), Vec::with_capacity(n * kk), Vec::with_capacity(n * kk), Vec::with_capacity(n * kk));
    let mut col = Vec::with_capacity(if has_colour { n * kk } else { 0 });
    for s in 0..n {
        let src = &points[s * k..s * k + k];
        if kk == k {
            pos.extend_from_slice(src);
        } else {
            pos.extend(resample(src, kk));
        }
        let skin_rgb = skin.map(|sk| sk.nearest(src[0]));
        for j in 0..kk {
            let t = j as f32 / (kk.max(2) - 1) as f32;
            width.push(match params {
                Some(p) => ramp_width(p, variant.get(s).copied().unwrap_or(0), t),
                None => g.width_at(j, kk),
            });
            uvs.push(uv.get(s).copied().unwrap_or([0.0, 0.0]));
            cl.push(clump.get(s).copied().unwrap_or(0) as f32);
            var.push(variant.get(s).copied().unwrap_or(0) as f32);
            if has_colour {
                let v = match (colour, skin_rgb) {
                    (Some(c), Some(st)) => {
                        let base = c.at(variant.get(s).copied().unwrap_or(0), t);
                        [0, 1, 2].map(|ch| base[ch] * (1.0 - tw + tw * st[ch]))
                    }
                    (Some(c), None) => c.at(variant.get(s).copied().unwrap_or(0), t),
                    (None, Some(st)) => st,
                    (None, None) => [1.0; 3],
                };
                col.push([v[0], v[1], v[2], 1.0]);
            }
        }
    }
    let mut extras = extras;
    extras["points_per_strand"] = json!(kk);
    extras["strands"] = json!(n);
    StrandPrim { name, k: kk, positions: pos, uv: uvs, colour: col, attrs: vec![("_WIDTH".into(), width), ("_CLUMP".into(), cl), ("_VARIANT".into(), var)], transform: None, extras }
}

/// `extras` with `head_mesh`, `head_uv_set` and `head_uv_error` when the
/// groom's root UVs match one of the head's UV sets (`root_uv_set`).
/// Returns the set.
pub fn tag_uv_set(g: &Groom, head: Option<&HeadUvs>, extras: &mut Value) -> Option<usize> {
    let h = head?;
    let (set, err) = root_uv_set(g, h)?;
    if !h.name.is_empty() {
        extras["head_mesh"] = json!(h.name);
    }
    extras["head_uv_set"] = json!(set);
    extras["head_uv_error"] = json!(err);
    Some(set)
}

/// Root UV of every coat strand (blended from its guides).
pub fn coat_uvs(g: &Groom, c: &Coat) -> Vec<[f32; 2]> {
    c.guides
        .iter()
        .map(|(t, w)| {
            let at = |i: u32| g.root_uv.get(i as usize).copied().unwrap_or([0.0, 0.0]);
            let (a, b, d) = (at(t[0]), at(t[1]), at(t[2]));
            [a[0] * w[0] + b[0] * w[1] + d[0] * w[2], a[1] * w[0] + b[1] * w[1] + d[1] * w[2]]
        })
        .collect()
}

/// The strands of one groom for `strands_glb`: the grown coat (or the
/// guides when the groom stores nothing to grow), then the guides when
/// `o.guides`. `extras` goes on every mesh; `colour` colours the grown
/// strands (COLOR_0). With `hat` the strands are pressed under it as the
/// viewer does (`Shell::press_strands`, 3 mm under its lining, checked
/// against the hat's triangles): the guides before the strands are grown,
/// the grown strands again after (noise, curl and clumps move them off the
/// guides). Returns the pieces and a summary
/// (strands written, stored, guides, points pressed).
pub fn piece(g: &Groom, name: &str, o: &Options, colour: Option<&HairColour>, hat: Option<&Shell>, extras: Value) -> (Vec<StrandPrim>, Value) {
    piece_with(g, name, o, colour, None, None, hat, extras)
}

/// `piece`, with the grown strands' widths from the parameter ramps of
/// their variants (`ramp_width`) when `params` is given, and the guides
/// settled out of `colliders` and the strands' style pass damped near them
/// (`Groom::settle_in`, `Groom::coat_with`; with `o.settle`).
#[allow(clippy::too_many_arguments)]
pub fn piece_with(g: &Groom, name: &str, o: &Options, colour: Option<&HairColour>, params: Option<&[crate::hairtone::ParamRamp; 4]>, colliders: Option<&Colliders>, hat: Option<&Shell>, extras: Value) -> (Vec<StrandPrim>, Value) {
    piece_with_skin(g, name, o, colour, None, params, colliders, hat, extras)
}

/// Like [`piece_with`], also tinting each strand by the nearest animal skin
/// sample `skin` weighted by `g.tint_weight` (`mix(C, C * T, tint_weight)`).
#[allow(clippy::too_many_arguments)]
pub fn piece_with_skin(
    g: &Groom,
    name: &str,
    o: &Options,
    colour: Option<&HairColour>,
    skin: Option<&SkinTint>,
    params: Option<&[crate::hairtone::ParamRamp; 4]>,
    colliders: Option<&Colliders>,
    hat: Option<&Shell>,
    extras: Value,
) -> (Vec<StrandPrim>, Value) {
    let k = g.points_per_strand;
    let mut out = Vec::new();
    let mut pressed = 0;
    let mut lifted = 0;
    let mut settled = false;
    let under;
    let g = if o.settle || hat.is_some() {
        let mut c = g.clone();
        // the guides as the viewer settles them: scalp hair under a hat inside its crown
        if o.settle {
            settled = c.settle_in(colliders, hat.and_then(|h| h.crown.as_ref()));
        }
        if let Some(h) = hat {
            pressed += h.press_strands(&mut c.points, k, 0.003);
        }
        if let Some(s) = colliders.and_then(|c| c.surface.as_ref()).filter(|_| o.settle) {
            lifted += s.clear(&mut c.points, k);
        }
        under = c;
        &under
    } else {
        g
    };
    let sh = share(g, o);
    let mut coat = g.coat_with(sh, colliders);
    if let Some(h) = hat {
        pressed += h.press_strands(&mut coat.points, k, 0.003);
    }
    if let Some(s) = colliders.and_then(|c| c.surface.as_ref()).filter(|_| o.settle) {
        lifted += s.clear(&mut coat.points, k);
    }
    let grown = !coat.guides.is_empty();
    let mut ex = extras.clone();
    ex["grown"] = json!(grown);
    if grown {
        ex["share"] = json!(sh);
        out.push(prim(g, name.to_string(), k, &coat.points, &coat_uvs(g, &coat), &coat.clumps, &coat.variants, colour, skin, params, o, ex));
    } else {
        // nothing stored to grow from: the guides are the hair
        out.push(prim(g, name.to_string(), k, &g.points, &g.root_uv, &[], &[], colour, skin, params, o, ex));
    }
    if o.guides && grown {
        let mut ex = extras;
        ex["guides"] = json!(true);
        out.push(prim(g, format!("{name}_guides"), k, &g.points, &g.root_uv, &[], &[], None, None, params, o, ex));
    }
    let summary = json!({"name": name, "written": if grown { coat.guides.len() } else { g.strands }, "stored": g.stored_strands(), "guides": g.strands,
        "points_per_strand": if o.points >= 2 { o.points } else { k }, "grown": grown, "settled": settled, "colliders": colliders.is_some(), "hat_pressed": hat.map(|_| pressed), "lifted_out_of_body": lifted});
    (out, summary)
}

/// The fur groom pieces of an animal root (e.g. `crm_bear_blackamerican_m_00`,
/// `crm_deer_whitetailed_m_00`, `crb_eagle_bald_m_00`): resolves the animal's
/// default `body` and `head` fur variants via [`crate::furlink::for_animal`],
/// filtered by `slots` (`"body"` / `"fur body"`, `"head"` / `"fur head"`, or
/// all when empty). Returns `(slot_label, placeholder_name, groom_offsets, confidence)`.
pub fn animal_grooms(
    work: &std::path::Path,
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    root: &str,
    skin_entries: &[&crate::scan::Entry],
    slots: &[String],
) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let skin: Vec<(String, Vec<[f32; 3]>)> = skin_entries
        .iter()
        .filter_map(|e| Some((e.name.as_deref()?.to_string(), crate::pedlook::mesh_points(a, e)?)))
        .collect();
    let link = crate::furlink::for_animal(work, a, all, root, &skin).map_err(|e| format!("{e:#}"))?;
    let mut out = Vec::new();
    for slot in ["body", "head"] {
        let label = format!("fur {slot}");
        let want = slots.is_empty()
            || slots.iter().any(|s| {
                let sl = s.to_ascii_lowercase();
                sl == slot || sl == label || sl == "fur" || sl == "hair"
            });
        if !want {
            continue;
        }
        if let Some(v) = link.default_variant(slot).filter(|v| !v.grooms.is_empty()) {
            out.push((label, v.name.clone(), v.grooms.clone(), if v.exact { 1.0 } else { 0.85 }));
        }
    }
    Ok(out)
}

/// The groom pieces of a character's outfit: per strand part of outfit
/// `outfit` of `look` whose slot is in `slots` (all when empty), its slot,
/// the placeholder the grooms are placed under, and the densest groom of
/// every piece. Resolved as the viewer does: by the item's hair asset (for
/// the head's fit), else by the placeholder name.
pub fn character_grooms(work: &std::path::Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], look: &crate::pedlook::Look, outfit: usize, slots: &[String]) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let t = crate::hairlink::get(work, a, all)?;
    let o = look.outfits.get(outfit).ok_or_else(|| format!("{} has {} outfits", look.model, look.outfits.len()))?;
    let mut v = Vec::new();
    for p in o.parts.iter().filter(|p| p.strands && (slots.is_empty() || slots.iter().any(|s| s.eq_ignore_ascii_case(&p.slot)))) {
        let guid = p.guid.as_deref().unwrap_or("");
        let l = u64::from_str_radix(guid, 16).ok().and_then(|g| t.resolve(g, look.fit.as_deref())).or_else(|| t.by_placeholder(&p.drawable));
        if let Some(l) = l {
            v.push((p.slot.clone(), l.placeholder.clone(), t.uncontested(l), l.confidence));
        }
    }
    Ok(v)
}

/// The grooms placed under placeholders matching `re` (other hair styles
/// and beards of a character), the most probable placement of each.
pub fn placeholder_grooms(work: &std::path::Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry], re: &regex::Regex) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    let t = crate::hairlink::get(work, a, all)?;
    let mut seen = std::collections::BTreeMap::new();
    for l in t.links.values().flatten().filter(|l| !l.grooms.is_empty() && re.is_match(&l.placeholder)) {
        let e = seen.entry(l.placeholder.clone()).or_insert(l);
        if l.confidence > e.confidence {
            *e = l;
        }
    }
    Ok(seen.into_values().map(|l| (crate::pedlook::slot_of(&l.placeholder), l.placeholder.clone(), t.uncontested(l), l.confidence)).collect())
}

/// Resolve any selected `--parts` drawable names that are strand placeholders
/// in `hairlink` (filtered by `slots` when non-empty).
pub fn parts_grooms(
    work: &std::path::Path,
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    part_names: &[String],
    slots: &[String],
) -> Result<Vec<(String, String, Vec<u64>, f32)>, String> {
    if part_names.is_empty() {
        return Ok(Vec::new());
    }
    let t = crate::hairlink::get(work, a, all)?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in part_names {
        let name = raw.to_ascii_lowercase();
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(l) = t.by_placeholder(&name).filter(|l| !l.grooms.is_empty()) else {
            continue;
        };
        let slot = crate::pedlook::slot_of(&l.placeholder);
        if !slots.is_empty() && !slots.iter().any(|s| s.eq_ignore_ascii_case(&slot)) {
            continue;
        }
        out.push((slot, l.placeholder.clone(), t.uncontested(l), l.confidence));
    }
    Ok(out)
}

/// Replace any pieces in `base` whose slot (case-insensitive) appears in
/// `overrides`, then append `overrides`. Keeps non-overridden slots (such as
/// `brows` and `lashes`) intact when overriding `hair` or `beard`.
pub fn merge_slot_overrides(
    mut base: Vec<(String, String, Vec<u64>, f32)>,
    overrides: Vec<(String, String, Vec<u64>, f32)>,
) -> Vec<(String, String, Vec<u64>, f32)> {
    if overrides.is_empty() {
        return base;
    }
    let slots: Vec<String> = overrides.iter().map(|p| p.0.to_ascii_lowercase()).collect();
    base.retain(|p| !slots.iter().any(|s| s == &p.0.to_ascii_lowercase()));
    base.extend(overrides);
    base
}

/// Compute a generic `.abc` centimetre translation offset in `space` from an
/// exported model GLB for `--abc-origin`:
/// - `"model"`: `[0, 0, 0]` (character model space, matching the exported GLB).
/// - `"floor"`: shifts the groom upward so the exported model's lowest vertex
///   sits on the ground plane (`Z = 0` in `Ue`, `Y = 0` in `Maya`).
/// - `"head"`: shifts the groom so the model's `SKEL_Head` / `BM_Head` bone
///   (or head mesh centroid fallback) sits at the origin `(0, 0, 0)`.
pub fn glb_origin_offset_cm(
    model: &[u8],
    origin: &str,
    space: crate::alembic::AbcSpace,
) -> Result<[f32; 3], String> {
    match origin.trim().to_ascii_lowercase().as_str() {
        "" | "model" | "none" => Ok([0.0; 3]),
        "floor" | "ground" | "feet" => {
            let Some((doc, bin)) = glb_parts(model) else {
                return Ok([0.0; 3]);
            };
            let mut min_y = f32::INFINITY;
            for node in doc["nodes"].as_array().into_iter().flatten() {
                let Some(mi) = node["mesh"].as_u64() else { continue };
                for pr in doc["meshes"][mi as usize]["primitives"].as_array().into_iter().flatten() {
                    let Some(pos) = glb_floats(&doc, bin, &pr["attributes"]["POSITION"]) else { continue };
                    for c in pos.chunks_exact(3) {
                        if c[1].is_finite() && c[1] < min_y {
                            min_y = c[1];
                        }
                    }
                }
            }
            if !min_y.is_finite() {
                return Ok([0.0; 3]);
            }
            let shift_yup_cm = [0.0, -min_y * crate::alembic::METRES_TO_CM, 0.0];
            Ok(space.from_yup(shift_yup_cm))
        }
        "head" => {
            // Prefer SKEL_Head (or BM_Head) bind/world translation from the GLB skeleton;
            // fall back to head mesh centroid if the GLB has no skeleton.
            let head_yup_m = glb_joints(model)
                .into_iter()
                .find(|(n, _)| n.eq_ignore_ascii_case("SKEL_Head"))
                .or_else(|| {
                    glb_joints(model)
                        .into_iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case("BM_Head"))
                })
                .map(|(_, ibm)| {
                    let world = glam::Mat4::from_cols_array(&ibm).inverse();
                    world.w_axis.truncate().to_array()
                })
                .or_else(|| {
                    let h = head_from_glb(model)?;
                    if h.pos.is_empty() {
                        return None;
                    }
                    let mut sum = [0.0f64; 3];
                    for p in &h.pos {
                        sum[0] += p[0] as f64;
                        sum[1] += p[1] as f64;
                        sum[2] += p[2] as f64;
                    }
                    let n = h.pos.len() as f64;
                    Some([(sum[0] / n) as f32, (sum[1] / n) as f32, (sum[2] / n) as f32])
                });
            let Some(h) = head_yup_m else {
                return Ok([0.0; 3]);
            };
            let neg_yup_cm = [
                -h[0] * crate::alembic::METRES_TO_CM,
                -h[1] * crate::alembic::METRES_TO_CM,
                -h[2] * crate::alembic::METRES_TO_CM,
            ];
            Ok(space.from_yup(neg_yup_cm))
        }
        other => Err(format!("unknown --abc-origin {other:?} (expected `model`, `floor`, or `head`)")),
    }
}

/// A character's head mesh read back from its model GLB: the vertex
/// positions (glTF space) and every UV set (`TEXCOORD_n`).
pub struct HeadUvs {
    /// The head's node name (the Blender object name after import); empty
    /// when the file has no head-named mesh.
    pub name: String,
    pub pos: Vec<[f32; 3]>,
    pub sets: Vec<Vec<[f32; 2]>>,
}

/// The head mesh of a model GLB: the largest mesh named like a head
/// drawable (`…_head_…` or `head_…`, not its eyes), or in a file with no
/// such name (a head drawable exported on its own) its largest mesh. None
/// when there is none.
pub fn head_from_glb(b: &[u8]) -> Option<HeadUvs> {
    if b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    let bin = b.get(bo + 8..bo + 8 + bl)?;
    // float accessor `i` as rows of `w` values
    let floats = |i: &Value, w: usize| -> Option<Vec<f32>> {
        let a = &doc["accessors"][i.as_u64()? as usize];
        if a["componentType"].as_u64()? != 5126 {
            return None;
        }
        let v = &doc["bufferViews"][a["bufferView"].as_u64()? as usize];
        let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
        let n = a["count"].as_u64()? as usize * w;
        let raw = bin.get(off..off + n * 4)?;
        Some(raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    };
    let is_head = |n: &str| (n.contains("_head_") || n.starts_with("head_")) && !n.contains("eyes");
    let named = doc["nodes"].as_array()?.iter().any(|n| n["mesh"].is_u64() && n["name"].as_str().is_some_and(is_head));
    let mut best: Option<HeadUvs> = None;
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        if named && !is_head(name) {
            continue;
        }
        let Some(prim) = doc["meshes"][mi as usize]["primitives"].get(0) else { continue };
        let at = &prim["attributes"];
        let Some(p) = floats(&at["POSITION"], 3) else { continue };
        let pos: Vec<[f32; 3]> = p.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
        let mut sets = Vec::new();
        while let Some(u) = at.get(format!("TEXCOORD_{}", sets.len())).and_then(|i| floats(i, 2)) {
            sets.push(u.chunks_exact(2).map(|c| [c[0], c[1]]).collect::<Vec<[f32; 2]>>());
        }
        if best.as_ref().is_none_or(|h| pos.len() > h.pos.len()) {
            // a head drawable on its own has generic mesh names: no name to give
            best = Some(HeadUvs { name: if named { name.to_string() } else { String::new() }, pos, sets });
        }
    }
    best
}

/// The hat of a model GLB the exporters wrote, as the viewer builds it for
/// pressing the scalp hair (`groom::Shell`, with the hat's triangles as its
/// lining): the meshes of the drawables `hats` (lower case; nodes are named
/// `<drawable>/<geometry>`), seen from 10 cm under the crown, in the middle
/// of the top 12 cm of the head. None without a hat or a head in the file.
pub fn hat_shell(b: &[u8], hats: &[String]) -> Option<Shell> {
    if hats.is_empty() || b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    let bin = b.get(bo + 8..bo + 8 + bl)?;
    let is_head = |n: &str| n.contains("_head_") || n.starts_with("head_");
    let (mut hat, mut head, mut tris) = (Vec::new(), Vec::new(), Vec::new());
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        let drawable = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
        let is_hat = hats.contains(&drawable);
        if !is_hat && !is_head(&drawable) {
            continue;
        }
        let Some(prim) = doc["meshes"][mi as usize]["primitives"].get(0) else { continue };
        let Some(i) = prim["attributes"]["POSITION"].as_u64() else { continue };
        let a = &doc["accessors"][i as usize];
        if a["componentType"].as_u64() != Some(5126) {
            continue;
        }
        let v = &doc["bufferViews"][a["bufferView"].as_u64().unwrap_or(0) as usize];
        let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
        let n = a["count"].as_u64().unwrap_or(0) as usize;
        let Some(raw) = bin.get(off..off + n * 12) else { continue };
        // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
        let pts: Vec<[f32; 3]> = raw
            .chunks_exact(12)
            .map(|c| {
                let f = |j: usize| f32::from_le_bytes([c[j], c[j + 1], c[j + 2], c[j + 3]]);
                [f(0), -f(8), f(4)]
            })
            .collect();
        if !is_hat {
            head.extend(pts);
            continue;
        }
        // the hat's triangles (u16 or u32 indices)
        if let Some(ia) = prim["indices"].as_u64().map(|i| &doc["accessors"][i as usize]) {
            let iv = &doc["bufferViews"][ia["bufferView"].as_u64().unwrap_or(0) as usize];
            let io = (iv["byteOffset"].as_u64().unwrap_or(0) + ia["byteOffset"].as_u64().unwrap_or(0)) as usize;
            let n = ia["count"].as_u64().unwrap_or(0) as usize;
            let idx: Vec<usize> = match ia["componentType"].as_u64() {
                Some(5125) => bin.get(io..io + n * 4).map(|r| r.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize).collect()),
                Some(5123) => bin.get(io..io + n * 2).map(|r| r.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as usize).collect()),
                _ => None,
            }
            .unwrap_or_default();
            tris.extend(idx.chunks_exact(3).filter_map(|t| Some([*pts.get(t[0])?, *pts.get(t[1])?, *pts.get(t[2])?])));
        }
        hat.extend(pts);
    }
    if hat.is_empty() || head.is_empty() {
        return None;
    }
    let top = head.iter().map(|p| p[2]).fold(f32::MIN, f32::max);
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in head.iter().filter(|p| p[2] > top - 0.12) {
        for a in 0..2 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    Some(Shell::new([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, top - 0.10], &hat, &head).with_lining(tris).with_crown(&hat))
}

/// A GLB's JSON and binary chunk.
fn glb_parts(b: &[u8]) -> Option<(Value, &[u8])> {
    if b.len() < 20 || &b[0..4] != b"glTF" {
        return None;
    }
    let jl = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    let doc: Value = serde_json::from_slice(b.get(20..20 + jl)?).ok()?;
    let bo = 20 + jl;
    let bl = u32::from_le_bytes(b.get(bo..bo + 4)?.try_into().ok()?) as usize;
    Some((doc, b.get(bo + 8..bo + 8 + bl)?))
}

/// Float accessor `i` of a GLB as its values in order.
fn glb_floats(doc: &Value, bin: &[u8], i: &Value) -> Option<Vec<f32>> {
    let a = &doc["accessors"][i.as_u64()? as usize];
    if a["componentType"].as_u64()? != 5126 {
        return None;
    }
    let w = match a["type"].as_str()? {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        _ => return None,
    };
    let v = &doc["bufferViews"][a["bufferView"].as_u64()? as usize];
    let off = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0)) as usize;
    let n = a["count"].as_u64()? as usize * w;
    let raw = bin.get(off..off + n * 4)?;
    Some(raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// The joints of a model GLB the exporters wrote: per joint of its first
/// skin, its node name and inverse bind matrix (glTF space, column-major).
pub fn glb_joints(b: &[u8]) -> Vec<(String, [f32; 16])> {
    let Some((doc, bin)) = glb_parts(b) else { return Vec::new() };
    let skin = &doc["skins"][0];
    let Some(joints) = skin["joints"].as_array() else { return Vec::new() };
    let ibm = glb_floats(&doc, bin, &skin["inverseBindMatrices"]).unwrap_or_default();
    joints
        .iter()
        .enumerate()
        .filter_map(|(i, j)| {
            let name = doc["nodes"][j.as_u64()? as usize]["name"].as_str()?.to_string();
            let m: [f32; 16] = ibm.get(i * 16..i * 16 + 16).and_then(|s| s.try_into().ok()).unwrap_or([1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
            Some((name, m))
        })
        .collect()
}

/// Skinning matrix (`world_posed * inverseBindMatrix`, column-major glTF Y-up)
/// for every joint of a model GLB's first skin. For body-shaped or posed models,
/// bones whose node hierarchy moves or scales them away from neutral bind pose
/// (such as `BM_Head` under a character's game body-shape preset) carry their
/// exact bind-to-posed transform here.
pub fn glb_joint_skins(b: &[u8]) -> std::collections::HashMap<String, [f32; 16]> {
    use glam::{Mat4, Quat, Vec3};
    let Some((doc, bin)) = glb_parts(b) else { return Default::default() };
    let Some(nodes) = doc["nodes"].as_array() else { return Default::default() };
    let skin = &doc["skins"][0];
    let Some(joints) = skin["joints"].as_array() else { return Default::default() };
    let ibm = glb_floats(&doc, bin, &skin["inverseBindMatrices"]).unwrap_or_default();

    let n = nodes.len();
    let mut parent = vec![None::<usize>; n];
    for (pi, node) in nodes.iter().enumerate() {
        for c in node["children"].as_array().into_iter().flatten() {
            if let Some(ci) = c.as_u64().map(|x| x as usize).filter(|&ci| ci < n) {
                parent[ci] = Some(pi);
            }
        }
    }
    let locals: Vec<Mat4> = nodes
        .iter()
        .map(|node| {
            if let Some(arr) = node["matrix"].as_array().filter(|a| a.len() == 16) {
                let mut m = [0.0f32; 16];
                for (dst, v) in m.iter_mut().zip(arr) {
                    *dst = v.as_f64().unwrap_or(0.0) as f32;
                }
                return Mat4::from_cols_array(&m);
            }
            let t = node["translation"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32))
                .unwrap_or(Vec3::ZERO);
            let r = node["rotation"]
                .as_array()
                .filter(|a| a.len() == 4)
                .map(|a| Quat::from_xyzw(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32, a[3].as_f64().unwrap_or(1.0) as f32).normalize())
                .unwrap_or(Quat::IDENTITY);
            let s = node["scale"]
                .as_array()
                .filter(|a| a.len() == 3)
                .map(|a| Vec3::new(a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32))
                .unwrap_or(Vec3::ONE);
            Mat4::from_scale_rotation_translation(s, r, t)
        })
        .collect();

    let mut worlds: Vec<Option<Mat4>> = vec![None; n];
    let mut visiting = vec![false; n];
    fn world_of(i: usize, parent: &[Option<usize>], locals: &[Mat4], worlds: &mut [Option<Mat4>], visiting: &mut [bool]) -> Mat4 {
        if let Some(w) = worlds[i] {
            return w;
        }
        if visiting[i] {
            return locals[i];
        }
        visiting[i] = true;
        let w = match parent[i] {
            Some(p) => world_of(p, parent, locals, worlds, visiting) * locals[i],
            None => locals[i],
        };
        visiting[i] = false;
        worlds[i] = Some(w);
        w
    }

    let mut out = std::collections::HashMap::with_capacity(joints.len());
    for (i, j) in joints.iter().enumerate() {
        let Some(ni) = j.as_u64().map(|x| x as usize).filter(|&ni| ni < n) else { continue };
        let Some(name) = nodes[ni]["name"].as_str() else { continue };
        let ibm_m = ibm
            .get(i * 16..i * 16 + 16)
            .and_then(|s| <[f32; 16]>::try_from(s).ok())
            .map(|a| Mat4::from_cols_array(&a))
            .unwrap_or(Mat4::IDENTITY);
        let skin_m = world_of(ni, &parent, &locals, &mut worlds, &mut visiting) * ibm_m;
        if skin_m.is_finite() {
            out.insert(name.to_string(), skin_m.to_cols_array());
        }
    }
    out
}

/// Select the attachment bone skinning matrix (column-major glTF Y-up) for a
/// strand piece given its `slot`, groom `bones`, and the model's joint skin
/// matrices (`glb_joint_skins`). Applies `BM_Head` (or a `*_head` bone) for
/// head/facial hair, or the sole bone of a single-bone groom; skips multi-bone
/// full-body/limb grooms (e.g. `body hair`, `leghairfull`) that cannot be
/// represented by one rigid bone transform. Returns `None` when no matching
/// bone is posed away from its neutral bind pose (within `1e-4`).
pub fn piece_skin_transform(
    slot: &str,
    bones: &[String],
    skins: &std::collections::HashMap<String, [f32; 16]>,
) -> Option<[f32; 16]> {
    let slot_lc = slot.to_ascii_lowercase();
    let is_head_slot = matches!(slot_lc.as_str(), "hair" | "brows" | "lashes" | "beard");
    let has_head_bone = bones.iter().any(|b| b.to_ascii_lowercase().ends_with("_head"));
    let chosen = if (is_head_slot || has_head_bone) && skins.contains_key("BM_Head") {
        Some("BM_Head")
    } else if is_head_slot || has_head_bone {
        bones
            .iter()
            .find(|b| b.to_ascii_lowercase().ends_with("_head") && skins.contains_key(b.as_str()))
            .map(String::as_str)
    } else if bones.len() == 1 {
        bones.first().filter(|b| skins.contains_key(b.as_str())).map(String::as_str)
    } else {
        None
    }?;
    let m = *skins.get(chosen)?;
    let mat = glam::Mat4::from_cols_array(&m);
    (mat.is_finite() && !mat.abs_diff_eq(glam::Mat4::IDENTITY, 1e-4)).then_some(m)
}

/// One bone-attached body/garment/animal collision piece (`fragphys::body_pieces`)
/// ready to be placed in any animated skeleton pose in RAGE model space (Z-up).
#[derive(Debug, Clone)]
pub struct BoneBoundPiece {
    /// Index into the character/animal skeleton's `joints` array.
    pub joint: usize,
    /// Bind-pose transform of this piece in RAGE model space (`bind_bone * local`).
    /// For any live skinning matrix `skin_rage[joint]` (bind -> posed in RAGE Z-up),
    /// the live world transform is `skin_rage[joint] * bind_world`.
    pub bind_world: [f32; 16],
    /// `3` = cuboid (`bbox`), other = tapered capsule (`length`, `r_pos`, `r_neg`).
    pub kind: u8,
    pub length: f32,
    pub r_pos: f32,
    pub r_neg: f32,
    pub bbox: [[f32; 3]; 2],
}

impl BoneBoundPiece {
    /// Evaluate this piece under `skin_rage` (bind -> posed in RAGE Z-up).
    pub fn evaluate(&self, skin_rage: glam::Mat4) -> (Option<Taper>, Option<Cuboid>) {
        use glam::{Mat4, Vec3};
        let m = skin_rage * Mat4::from_cols_array(&self.bind_world);
        if self.kind == 3 {
            let [lo, hi] = self.bbox.map(Vec3::from);
            let axes = [m.x_axis, m.y_axis, m.z_axis].map(|v| v.truncate());
            let half: [f32; 3] = std::array::from_fn(|i| (hi[i] - lo[i]) / 2.0 * axes[i].length());
            (None, Some(Cuboid { centre: m.transform_point3((lo + hi) / 2.0).into(), axes: axes.map(|v| v.normalize_or_zero().into()), half }))
        } else {
            let h = self.length / 2.0;
            (Some(Taper { a: m.transform_point3(Vec3::new(0.0, h, 0.0)).into(), b: m.transform_point3(Vec3::new(0.0, -h, 0.0)).into(), ra: self.r_pos, rb: self.r_neg }), None)
        }
    }
}

/// Bone-attached round pieces and boxes of the fragment bound `name` (human
/// `defaultfemale_fr1_000_bounds`, garment `char_bipedbounds_*`, or animal root
/// fragment `crm_*` / `crb_*` — 262/302 retail animals carry `fragphys` pieces).
pub fn body_bound_pieces(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], name: &str, joints: &[(String, [f32; 16])]) -> Vec<BoneBoundPiece> {
    use glam::Mat4;
    let Some(e) = entries.iter().find(|e| e.rtype.as_deref() == Some("ft") && e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))) else {
        return Vec::new();
    };
    let Ok(r) = crate::resource::Resource::load(&a.path, e) else { return Vec::new() };
    let c = Mat4::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    let bone: std::collections::HashMap<u32, (usize, Mat4)> = joints
        .iter()
        .enumerate()
        .map(|(i, (n, ibm))| (crate::meta7a::joaat(n), (i, c.transpose() * Mat4::from_cols_array(ibm).inverse() * c)))
        .collect();
    let mut out = Vec::new();
    for p in crate::fragphys::body_pieces(&r) {
        let Some(&(joint, b)) = bone.get(&p.bone_hash) else { continue };
        let m = b * Mat4::from_cols_array(&p.local);
        out.push(BoneBoundPiece {
            joint,
            bind_world: m.to_cols_array(),
            kind: p.kind,
            length: p.length,
            r_pos: p.r_pos,
            r_neg: p.r_neg,
            bbox: p.bbox,
        });
    }
    out
}

/// The round pieces and boxes of the body bound `name` (`fragphys::body_pieces`)
/// placed on the bind pose of `joints` (`glb_joints`: names and inverse
/// bind matrices in glTF space), in RAGE model space (Z-up): the game frame
/// of a joint is C^T W C, C the turn from Z-up to Y-up. Empty when there is
/// no such bound.
pub fn body_bound(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], name: &str, joints: &[(String, [f32; 16])]) -> (Vec<Taper>, Vec<Cuboid>) {
    let (mut tapers, mut boxes) = (Vec::new(), Vec::new());
    for p in body_bound_pieces(a, entries, name, joints) {
        let (t, b) = p.evaluate(glam::Mat4::IDENTITY);
        if let Some(t) = t { tapers.push(t); }
        if let Some(b) = b { boxes.push(b); }
    }
    (tapers, boxes)
}

/// The colliders a character's strand hair settles against, as the viewer
/// builds them from a model GLB the exporters wrote (nodes named
/// `<drawable>/<geometry>`): the round pieces and boxes of the body bound
/// of its rig (`defaultfemale_fr1_000_bounds` for `_fr1_` parts,
/// `defaultmale_mr1_000_bounds` for `_mr1_`) and of each worn drawable's
/// own bound (`char_bipedbounds_<sex>_<drawable>`); without a body bound,
/// the vertices of its meshes other than hair, eyes, teeth and the hats
/// `hats` (lower case). Returns the colliders and a note of what they are.
pub fn character_colliders(a: &crate::game::ArchiveInfo, entries: &[crate::scan::Entry], model: &[u8], hats: &[String]) -> Option<(Colliders, String)> {
    let (doc, bin) = glb_parts(model)?;
    let mut drawables: Vec<String> = Vec::new();
    for n in doc["nodes"].as_array()?.iter().filter(|n| n["mesh"].is_u64()).filter_map(|n| n["name"].as_str()) {
        let d = n.split('/').next().unwrap_or(n).to_ascii_lowercase();
        if !drawables.contains(&d) {
            drawables.push(d);
        }
    }
    let rig = |k: &str| drawables.iter().any(|n| n.contains(k));
    let bound = if rig("_fr1_") { Some(("defaultfemale_fr1_000_bounds", "female")) } else if rig("_mr1_") { Some(("defaultmale_mr1_000_bounds", "male")) } else { None };
    let joints = glb_joints(model);
    let (mut shapes, mut boxes) = bound.map(|(b, _)| body_bound(a, entries, b, &joints)).unwrap_or_default();
    let mut bound_label: String = bound.map(|b| b.0.to_string()).unwrap_or_default();
    let mut worn = 0;
    if let (Some((_, sex)), false) = (bound, shapes.is_empty()) {
        for n in &drawables {
            let (t, bx) = body_bound(a, entries, &format!("char_bipedbounds_{sex}_{n}"), &joints);
            worn += usize::from(!t.is_empty() || !bx.is_empty());
            shapes.extend(t);
            boxes.extend(bx);
        }
    }
    // Animals (`crm_*`, `crb_*`, `crr_*`, `crf_*`, `cra_*`): load the animal
    // root fragment's `fragphys` capsule & box colliders (262/302 retail animals).
    if bound.is_none() && shapes.is_empty() {
        if let Some(root) = animal_root_from_drawables(&drawables, entries) {
            let (t, bx) = body_bound(a, entries, &root, &joints);
            if !t.is_empty() || !bx.is_empty() {
                shapes = t;
                boxes = bx;
                bound_label = root;
            }
        }
    }
    if !shapes.is_empty() || !boxes.is_empty() {
        let mut note = if bound.is_some() {
            format!("{} round pieces and {} boxes of the body bound {} and of {worn} garment bounds", shapes.len(), boxes.len(), bound_label)
        } else {
            format!("{} round pieces and {} boxes of the animal fragment bound {}", shapes.len(), boxes.len(), bound_label)
        };
        let mut c = Colliders::shapes(shapes).with_boxes(boxes);
        if let Some((sf, n)) = character_surface(&doc, bin, hats) {
            c = c.with_surface(sf);
            note += &format!("; hair kept outside the {n} body and garment meshes");
        }
        return Some((c, note));
    }
    let hairy = ["hair", "brows", "beard", "lashes", "body hair", "eyes", "eyecaps", "teeth", "teeth accessory"];
    let mut pts: Vec<[f32; 3]> = Vec::new();
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
        if hats.contains(&d) || hairy.contains(&crate::pedlook::slot_of(&d).as_str()) {
            continue;
        }
        let Some(p) = doc["meshes"][mi as usize]["primitives"].get(0).and_then(|p| glb_floats(&doc, bin, &p["attributes"]["POSITION"])) else { continue };
        // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
        pts.extend(p.chunks_exact(3).map(|c| [c[0], -c[2], c[1]]));
    }
    (!pts.is_empty()).then(|| (Colliders::new(&pts), format!("the vertices of the model's {} meshes other than hair, eyes, teeth and hats (no body bound)", drawables.len())))
}

/// Find the animal root fragment (`.ft`) name whose drawables appear in `drawables`
/// (e.g. `crm_bear_blackamerican_m_00_body_00` -> `crm_bear_blackamerican_m_00`).
fn animal_root_from_drawables(drawables: &[String], entries: &[crate::scan::Entry]) -> Option<String> {
    if !drawables.iter().any(|d| crate::outfit::is_animal(d)) {
        return None;
    }
    // Prefer the longest matching animal `.ft` name so sub-variants don't collide.
    entries
        .iter()
        .filter(|e| e.rtype.as_deref() == Some("ft"))
        .filter_map(|e| e.name.as_deref())
        .filter(|n| crate::outfit::is_animal(n))
        .filter(|n| {
            let nl = n.to_ascii_lowercase();
            let pfx = format!("{nl}_");
            drawables.iter().any(|d| *d == nl || d.starts_with(&pfx))
        })
        .max_by_key(|n| n.len())
        .map(|n| n.to_ascii_lowercase())
}

/// The body and garment surfaces of a model GLB (`Surface`): the vertices
/// and normals of its meshes other than the head, hair, eyes, teeth and the
/// hats `hats`, in RAGE model space. Also the number of meshes.
fn character_surface(doc: &Value, bin: &[u8], hats: &[String]) -> Option<(Surface, usize)> {
    let skip = ["head", "hair", "brows", "beard", "lashes", "body hair", "eyes", "eyecaps", "teeth", "teeth accessory"];
    let mut meshes: Vec<(Vec<[f32; 3]>, Vec<[f32; 3]>)> = Vec::new();
    for node in doc["nodes"].as_array()? {
        let (Some(name), Some(mi)) = (node["name"].as_str(), node["mesh"].as_u64()) else { continue };
        let d = name.split('/').next().unwrap_or(name).to_ascii_lowercase();
        if hats.contains(&d) || skip.contains(&crate::pedlook::slot_of(&d).as_str()) {
            continue;
        }
        let Some(pr) = doc["meshes"][mi as usize]["primitives"].get(0) else { continue };
        let (Some(p), Some(n)) = (glb_floats(doc, bin, &pr["attributes"]["POSITION"]), glb_floats(doc, bin, &pr["attributes"]["NORMAL"])) else { continue };
        if p.len() != n.len() {
            continue;
        }
        // glTF Y-up back to RAGE Z-up: (x, y, z) -> (x, -z, y)
        let turn = |v: &[f32]| v.chunks_exact(3).map(|c| [c[0], -c[2], c[1]]).collect::<Vec<_>>();
        meshes.push((turn(&p), turn(&n)));
    }
    (!meshes.is_empty()).then(|| (Surface::new(&meshes), meshes.len()))
}

/// Which of the head's UV sets a groom's root UVs belong to: at every guide
/// root, the UV of the nearest head vertex in each set against the root's
/// stored UV; the set with the smallest median distance wins when that is
/// under 0.05 (UV units) and under half the next set's. Returns (set,
/// median distance). On the player
/// heads checked, scalp hair matched set 3 and brows, lashes and beards set
/// 2, to within 0.01; which set a groom uses is not found in the groom
/// itself, hence the match.
pub fn root_uv_set(g: &Groom, head: &HeadUvs) -> Option<(usize, f32)> {
    let k = g.points_per_strand.max(1);
    if g.root_uv.len() != g.strands || head.pos.is_empty() || head.sets.is_empty() {
        return None;
    }
    // the nearest head vertex to each guide root (glTF space, as the head)
    let near: Vec<usize> = (0..g.strands)
        .map(|s| {
            let r = g.points[s * k];
            let q = [r[0], r[2], -r[1]];
            let d = |p: &[f32; 3]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
            (0..head.pos.len()).min_by(|&a, &b| d(&head.pos[a]).total_cmp(&d(&head.pos[b]))).unwrap_or(0)
        })
        .collect();
    let mut med: Vec<(usize, f32)> = head
        .sets
        .iter()
        .enumerate()
        .map(|(si, set)| {
            let mut e: Vec<f32> = near.iter().zip(&g.root_uv).map(|(&v, uv)| ((set[v][0] - uv[0]).powi(2) + (set[v][1] - uv[1]).powi(2)).sqrt()).collect();
            e.sort_by(f32::total_cmp);
            (si, e[e.len() / 2])
        })
        .collect();
    med.sort_by(|a, b| a.1.total_cmp(&b.1));
    let next = med.get(1).map_or(f32::MAX, |m| m.1);
    med.first().copied().filter(|b| b.1 < 0.05 && b.1 < next * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_uvs_find_their_head_uv_set() {
        // a head of three vertices whose UV set 1 is the groom's root UV
        let head = HeadUvs { name: "h".into(), pos: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], sets: vec![vec![[0.9, 0.9], [0.1, 0.5], [0.5, 0.1]], vec![[0.2, 0.3], [0.4, 0.3], [0.2, 0.6]]] };
        // guide roots in RAGE space: glTF (x, y, z) is RAGE (x, -z, y)
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 0.0, 1.0], [0.0, 0.0, 1.1]];
        let g = Groom { tint_weight: 1.0, strands: 3, points_per_strand: 2, points: pts, w: vec![0.0; 6], roots: vec![[0, 1, 2]], lengths: vec![], root_uv: vec![[0.2, 0.3], [0.4, 0.3], [0.2, 0.6]], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, curl: Default::default(), sim: None };
        assert_eq!(root_uv_set(&g, &head), Some((1, 0.0)));
        // no set close enough
        let far = Groom { root_uv: vec![[0.7, 0.7]; 3], ..g.clone() };
        assert_eq!(root_uv_set(&far, &head), None);
    }

    #[test]
    fn resampled_strand_keeps_its_ends_and_spacing() {
        let pts = [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 3.0], [0.0, 0.0, 3.0]];
        let r = resample(&pts, 4);
        assert_eq!(r.len(), 4);
        assert!((r[1][2] - 1.0).abs() < 1e-6 && (r[2][2] - 2.0).abs() < 1e-6 && (r[3][2] - 3.0).abs() < 1e-6, "{r:?}");
        assert_eq!(resample(&pts, 0), pts.to_vec());
    }

    #[test]
    fn piece_writes_grown_strands_with_their_attributes() {
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 1.0, 0.0], [0.0, 1.0, 0.1]];
        let g = Groom { tint_weight: 1.0, strands: 3, points_per_strand: 2, points: pts, w: vec![0.0; 6], roots: vec![[0, 1, 2]], lengths: vec![], root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], bones: vec![], skin_bones: vec![], skin_weights: vec![], root_box: [[0.0; 3]; 2], group_box: None, tri_counts: vec![[40, 10, 2, 0]], width: 0.0003, taper: [255; 16], pick_steps: vec![], seed: 0, length_var: [0.0, 1.0], head: vec![], corners: vec![], clump_scale: [1.0; 2], styles: vec![], clump_type: 0, guide_tri: vec![], twist: vec![], style_steps: vec![], cull_groups: vec![], driver_bones: [0; 4], context_preset: 0, lod_preset: 0, curl: Default::default(), sim: None };
        let (p, s) = piece(&g, "t", &Options { points: 3, ..Default::default() }, None, None, json!({}));
        assert_eq!(p.len(), 2);
        assert_eq!((s["written"].as_u64(), s["guides"].as_u64()), (Some(50), Some(3)));
        let c = &p[0];
        assert_eq!((c.k, c.positions.len(), c.uv.len()), (3, 150, 150));
        let clump = &c.attrs.iter().find(|a| a.0 == "_CLUMP").unwrap().1;
        // 40 scattered strands and 10 in two clumps (shuffled together), 3 points each
        assert_eq!(clump.iter().filter(|&&x| x == 0.0).count(), 120);
        assert_eq!(clump.iter().filter(|&&x| x == 1.0 || x == 2.0).count(), 30);
        assert!(clump.contains(&2.0));
        // the cap
        let (p, s) = piece(&g, "t", &Options { max_strands: 10, guides: false, ..Default::default() }, None, None, json!({}));
        assert!(p[0].colour.is_empty());
        // with colours: one per point, root to tip of the strand's variant
        let pr = |a: [u8; 3], b: [u8; 3]| crate::hairtone::Preset { a, b, texture: 0, flag: false, values: Default::default() };
        let hc = HairColour::Presets(Box::new([pr([255, 0, 0], [0, 0, 255]), pr([0, 255, 0], [0, 255, 0]), pr([0, 255, 0], [0, 255, 0]), pr([0, 255, 0], [0, 255, 0])]));
        let (p, _) = piece(&g, "t", &Options { points: 3, guides: false, ..Default::default() }, Some(&hc), None, json!({}));
        let c = &p[0];
        assert_eq!(c.colour.len(), c.positions.len());
        let var = &c.attrs.iter().find(|a| a.0 == "_VARIANT").unwrap().1;
        let s0 = (0..c.positions.len() / 3).find(|&s| var[s * 3] == 0.0).unwrap();
        assert_eq!(c.colour[s0 * 3], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(c.colour[s0 * 3 + 2], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(p.len(), 1);
        assert!(s["written"].as_u64().unwrap() <= 11);
        // with a parameter set: each strand's width along it from its variant's ramp
        let flat = [0.0, 1.0, 0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        let taper = [0.0, 1.0, 0.33, 1.0, 0.66, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0];
        let ramp = |w: f32, a: [f32; 20]| crate::hairtone::ParamRamp { width: w, mul: [1.0; 3], curves: [a, flat, flat, flat] };
        let ps = [ramp(0.0002, taper), ramp(0.0001, flat), ramp(0.0001, flat), ramp(0.0001, flat)];
        let (p, _) = piece_with(&g, "t", &Options { points: 3, guides: false, ..Default::default() }, None, Some(&ps), None, None, json!({}));
        let (var, wid) = (&p[0].attrs.iter().find(|a| a.0 == "_VARIANT").unwrap().1, &p[0].attrs.iter().find(|a| a.0 == "_WIDTH").unwrap().1);
        let s0 = (0..wid.len() / 3).find(|&s| var[s * 3] == 0.0).unwrap();
        assert!((wid[s0 * 3] - 0.0002).abs() < 1e-7 && wid[s0 * 3 + 2] < 0.00002, "{:?}", &wid[s0 * 3..s0 * 3 + 3]);
        let s1 = (0..wid.len() / 3).find(|&s| var[s * 3] != 0.0).unwrap();
        assert!((wid[s1 * 3 + 2] - 0.0001).abs() < 1e-7);
        let glb = crate::gltf::strands_glb("t", &p, json!({}));
        assert_eq!(&glb[0..4], b"glTF");
        // under a hat (a dome of 5 cm): every point above its rim, guide or
        // grown, ends up under its lining
        let mut dome = Vec::new();
        for i in 0..30 {
            for j in 0..120 {
                let (lat, lon) = ((i as f32 * 3.0).to_radians(), (j as f32 * 3.0).to_radians());
                dome.push([0.5 + 0.05 * lat.cos() * lon.cos(), 0.5 + 0.05 * lat.cos() * lon.sin(), 0.05 * lat.sin()]);
            }
        }
        let hat = Shell::new([0.5, 0.5, 0.0], &dome, &[]);
        let (p, s) = piece(&g, "t", &Options { points: 3, ..Default::default() }, None, Some(&hat), json!({}));
        assert!(s["hat_pressed"].as_u64().unwrap() > 0);
        for c in &p {
            for q in c.positions.iter().filter(|q| q[2] > 0.01) {
                let r = ((q[0] - 0.5).powi(2) + (q[1] - 0.5).powi(2) + q[2].powi(2)).sqrt();
                assert!(r < 0.05, "{} {q:?} {r}", c.name);
            }
        }
    }

    #[test]
    fn skin_tint_blends_animal_fur_colours_by_tint_weight() {
        let pts = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.1], [1.0, 0.0, 0.0], [1.0, 0.0, 0.1], [0.0, 1.0, 0.0], [0.0, 1.0, 0.1]];
        let g = Groom {
            tint_weight: 0.5,
            strands: 3,
            points_per_strand: 2,
            points: pts,
            w: vec![0.0; 6],
            roots: vec![[0, 1, 2]],
            lengths: vec![],
            root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[10, 0, 0, 0]],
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
            curl: Default::default(),
            sim: None,
        };
        let skin = SkinTint::new(vec![([0.0, 0.0, 0.0], [0.2, 0.4, 0.6]), ([1.0, 0.0, 0.0], [0.2, 0.4, 0.6])]).unwrap();
        let pr = crate::hairtone::Preset { a: [255, 255, 255], b: [255, 255, 255], texture: 0, flag: false, values: Default::default() };
        let hc = HairColour::Presets(Box::new([pr.clone(), pr.clone(), pr.clone(), pr]));
        let (p, _) = piece_with_skin(&g, "fur", &Options { guides: false, settle: false, ..Default::default() }, Some(&hc), Some(&skin), None, None, None, json!({}));
        assert!(!p[0].colour.is_empty());
        // With base = [1, 1, 1], skin = [0.2, 0.4, 0.6], tint_weight = 0.5 -> mix(1, skin, 0.5) = [0.6, 0.7, 0.8]
        let c = p[0].colour[0];
        assert!((c[0] - 0.6).abs() < 1e-5 && (c[1] - 0.7).abs() < 1e-5 && (c[2] - 0.8).abs() < 1e-5, "{c:?}");

        // Skin-only fallback (no colour set): takes skin colour directly
        let (p2, _) = piece_with_skin(&g, "fur", &Options { guides: false, settle: false, ..Default::default() }, None, Some(&skin), None, None, None, json!({}));
        let c2 = p2[0].colour[0];
        assert!((c2[0] - 0.2).abs() < 1e-5 && (c2[1] - 0.4).abs() < 1e-5 && (c2[2] - 0.6).abs() < 1e-5, "{c2:?}");
    }

    #[test]
    fn glb_joint_skins_and_piece_skin_transform_match_body_shape() {
        use crate::gltf::{mesh_glb_with, GlbOptions, Joint};
        use glam::{Mat4, Quat, Vec3};
        // RAGE Z-up skeleton: SKEL_Spine3 -> SKEL_Head (z = 1.55) -> BM_Head (z = 1.55, posed scale 1.08)
        let spine_bind = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.20)).to_cols_array();
        let head_bind = Mat4::from_translation(Vec3::new(0.0, 0.0, 1.55)).to_cols_array();
        let bm_head_pose = Mat4::from_scale_rotation_translation(
            Vec3::splat(1.08),
            Quat::IDENTITY,
            Vec3::new(0.0, 0.0, 1.55),
        )
        .to_cols_array();
        let joints = vec![
            Joint { name: "SKEL_Spine3".into(), parent: None, bind: spine_bind, pose: None },
            Joint { name: "SKEL_Head".into(), parent: Some(0), bind: head_bind, pose: None },
            Joint { name: "BM_Head".into(), parent: Some(1), bind: head_bind, pose: Some(bm_head_pose) },
        ];
        let glb = mesh_glb_with("char", &[], &[], &joints, json!({}), &GlbOptions { trs_joints: true, ..Default::default() });
        let skins = glb_joint_skins(&glb);
        assert!(skins.contains_key("BM_Head") && skins.contains_key("SKEL_Head") && skins.contains_key("SKEL_Spine3"));

        // BM_Head skinning matrix in glTF Y-up: scale 1.08 about y = 1.55 -> translation y = 1.55 * (1 - 1.08) = -0.124
        let bm = Mat4::from_cols_array(skins.get("BM_Head").unwrap());
        let (sc, _, tr) = bm.to_scale_rotation_translation();
        assert!((sc.x - 1.08).abs() < 1e-4 && (sc.y - 1.08).abs() < 1e-4 && (sc.z - 1.08).abs() < 1e-4, "{sc:?}");
        assert!(tr.x.abs() < 1e-4 && (tr.y + 0.124).abs() < 1e-4 && tr.z.abs() < 1e-4, "{tr:?}");

        // Head-slot piece with only EarRig/SKEL_Head still selects BM_Head's body-shape skin matrix
        let got = piece_skin_transform("hair", &["SKEL_Head".into()], &skins).expect("BM_Head skin");
        assert!(Mat4::from_cols_array(&got).abs_diff_eq(bm, 1e-5));
        let got_ear = piece_skin_transform("brows", &["EarRig_L_Top".into()], &skins).expect("head slot -> BM_Head");
        assert!(Mat4::from_cols_array(&got_ear).abs_diff_eq(bm, 1e-5));
        // Non-head body hair on neutral SKEL_Spine3 gets None (no head scale applied)
        assert!(piece_skin_transform("body hair", &["SKEL_Spine3".into()], &skins).is_none());
        // Multi-bone full-body / limb hair never scales the whole body by a single limb bone
        let mut limb_skins = skins.clone();
        limb_skins.insert("BM_L_Forearm".into(), bm.to_cols_array());
        assert!(piece_skin_transform("body hair", &["BM_L_Forearm".into(), "SKEL_Spine3".into()], &limb_skins).is_none());
    }

    #[test]
    fn merge_slot_overrides_replaces_matching_slots_and_preserves_others() {
        let base = vec![
            ("hair".into(), "default_ponytail".into(), vec![0x10], 1.0),
            ("brows".into(), "default_brows".into(), vec![0x20], 1.0),
            ("lashes".into(), "default_lashes".into(), vec![0x30], 1.0),
        ];
        let overrides = vec![("hair".into(), "custom_bob".into(), vec![0x40], 1.0)];
        let merged = merge_slot_overrides(base, overrides);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|p| p.0 == "brows" && p.1 == "default_brows"));
        assert!(merged.iter().any(|p| p.0 == "lashes" && p.1 == "default_lashes"));
        assert!(merged.iter().any(|p| p.0 == "hair" && p.1 == "custom_bob"));
        assert!(!merged.iter().any(|p| p.1 == "default_ponytail"));
    }

    #[test]
    fn glb_origin_offset_cm_computes_floor_and_head_in_ue_and_maya_spaces() {
        use crate::alembic::AbcSpace;
        use crate::gltf::{mesh_glb_with, GlbOptions, Joint, NodeGroup, TriPrim};
        use glam::{Mat4, Vec3};

        // Mesh with feet at RAGE z = -0.89 m (glTF y = -0.89 m) and SKEL_Head at RAGE (0.0, -0.02, 0.66) m
        let prim = TriPrim {
            name: "body".into(),
            positions: vec![[0.0, 0.0, -0.89], [0.1, 0.0, -0.89], [0.0, 0.0, 0.70]],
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
            morphs: vec![],
        };
        let head_bind = Mat4::from_translation(Vec3::new(0.0, -0.02, 0.66)).to_cols_array();
        let joints = vec![Joint { name: "SKEL_Head".into(), parent: None, bind: head_bind, pose: None }];
        let groups = [NodeGroup { name: "body".into(), prims: vec![prim] }];
        let glb = mesh_glb_with("char", &groups, &[], &joints, json!({}), &GlbOptions::default());

        assert_eq!(glb_origin_offset_cm(&glb, "model", AbcSpace::Ue).unwrap(), [0.0, 0.0, 0.0]);

        let floor_ue = glb_origin_offset_cm(&glb, "floor", AbcSpace::Ue).unwrap();
        assert!((floor_ue[0]).abs() < 1e-4 && (floor_ue[1]).abs() < 1e-4 && (floor_ue[2] - 89.0).abs() < 1e-3, "{floor_ue:?}");
        let floor_maya = glb_origin_offset_cm(&glb, "floor", AbcSpace::Maya).unwrap();
        assert!((floor_maya[0]).abs() < 1e-4 && (floor_maya[1] - 89.0).abs() < 1e-3 && (floor_maya[2]).abs() < 1e-4, "{floor_maya:?}");

        // RAGE SKEL_Head (0, -0.02, 0.66) m -> glTF/Maya (0, 0.66, +0.02) m -> UE (0, +2.0, +66.0) cm -> negated (0, -2.0, -66.0) cm
        let head_ue = glb_origin_offset_cm(&glb, "head", AbcSpace::Ue).unwrap();
        assert!((head_ue[0]).abs() < 1e-4 && (head_ue[1] + 2.0).abs() < 1e-3 && (head_ue[2] + 66.0).abs() < 1e-3, "{head_ue:?}");
        assert!(glb_origin_offset_cm(&glb, "bogus", AbcSpace::Ue).is_err());
    }
}
