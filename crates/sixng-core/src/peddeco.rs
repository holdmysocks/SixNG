//! Ped decorations: tattoos, makeup, body marks and garment prints, and how
//! they are baked into a part's colour texture.
//!
//! The catalogue is one PSO file of data.rpf. Its records (struct
//! `40e79f52`, 224 bytes) are one decoration each:
//! - `Name` (+4): the u32 hash a wardrobe item's tag `d9f1087b`
//!   (decoration presets) lists;
//! - `Category` (+108): the wardrobe item category of the part it goes on
//!   (`3817131d` body upper, `44925bfd` body lower, `378ad10c` head, and
//!   garment categories for prints);
//! - layers (`ef888d7e`, +160, array of struct `77f0121d`, 320 bytes).
//!
//! A layer holds:
//! - up to five fixed-slot decal textures (`5adaff50`, `[u64; 5]`: 0 diffuse,
//!   1 normal, 2 spec, 3 spec2, 4 fifth target), stored in
//!   `data/ttdb/peds/decorations_*`;
//! - five constant target colours (`10c4c2d8`, `[u32; 5]`, `0xAABBGGRR`
//!   sRGB for slot 0), used when the matching constant-target flag is set;
//! - three ink colours (`0d23ee2d`, `0xAAVVSSHH`);
//! - a clip quad (`207eec03`, four edges `x0 y0 x1 y1` in the part's UV);
//! - flags (`4b621302`, copied verbatim to the shader record, with only
//!   [`SKIP_UV_TRANSFORM`] ORed in by the CPU baker when a layer names its
//!   own projection mesh — none do in retail data), opacity (`c88b9e6d`),
//!   saturation, a mode (0..5);
//! - the UV transform (`8b424621`, a 3x3 matrix stored as three vec4 rows).
//!
//! Placement, from the game's bake shader (`PS_BakeDecorations`) and checked
//! on a full-body decal: the part's UV `(u, v)`, as a row vector, times the
//! matrix gives the decal UV. With `w = m02 u + m12 v + m22`, the decal UV is
//! `((m00 u + m10 v + m20) / w, (m01 u + m11 v + m21) / w)`. A part pixel
//! takes the layer only inside every edge of the clip quad: the shader drops
//! it when `(u - x0)(y1 - y0) - (v - y0)(x1 - x0) < 0` for any edge.
//!
//! The record has a matrix too (`6e8249bf`, +32, same layout). The game's
//! bake mesh shader (`MSNC_VS_BakeDecorations`) rasterises the part in the
//! record's own UV, the part UV times that matrix, and hands that UV to the
//! pixel shader, so a layer's clip quad, fold and matrix all work in it;
//! outside `0..1` the record draws nothing. Most records' matrices are the
//! identity or a uniform scale and offset that zooms into one region (arm
//! tattoos into the arm), which is why some layer matrices alone put
//! their decal somewhere else on the body.
//!
//! Colour: a decal is either full-colour art or a mask. In a mask, alpha
//! is the line art, green a flat 0.5 and red / blue the regions of a second
//! and third ink. Each ink word is hue, saturation, value and alpha bytes
//! (`0xAAVVSSHH`); the game's CPU packer turns it into three linear colour
//! stops ([`ink_stops`]) and the shader picks along them by the decal's
//! green ([`shade`]), so a mask's flat 0.5 gives the ink itself. An ink
//! with alpha 0 is off, and with ink 0 off the decal keeps its own colour.
//! The result goes on the skin by the blend the flag bits select
//! ([`Layer::blend`]), in linear light.
//!
//! Head makeup ([`Layer::is_makeup`]): before packing, the game moves such
//! an ink toward the ped's skin tone shifted in CIELAB by the layer's `p3`
//! row ([`makeup_ink`]). The skin tone is a wardrobe tag (`0d6de047`) that
//! names a record of the skin tone table in data.rpf (struct `27a7a4ef`,
//! a linear colour).
//!
//! Upper body space: body-upper decorations are not placed in the part's
//! UV0. That UV is mirrored (both arms share one UV island), so it cannot
//! hold a tattoo on one arm only. They are placed in the part's second UV
//! set, which gives each side its own islands, with `u` doubled: a space
//! two units wide ([`Space`]). The evidence is the data: a record's
//! mirrored pair of sleeves has one layer at `u` 0.37..0.60 and its mirror
//! at 1.41..1.64; a whole-sheet record's picture follows the second set's
//! island outlines (Viper's chest piece, portrait and lettering each sit
//! inside one island), and sampled at both sides of every seam of the mesh
//! it changes four to five times less than in the fourth set (mean jump
//! 0.022 against 0.097, linear RGB); over the whole catalogue, 81 % of a
//! body-upper layer's decal centre lands on the upper body in the second
//! set (78 % in the fourth, 59 % in UV0). The fourth set, UV0 at half
//! width by side, only marks a mesh as an upper body ([`is_split_layout`]).
//! The upper body is therefore baked into a texture laid out in its second
//! UV set ([`uv_layout`]), which the part's material then reads through
//! that set. The legs are not mirrored and keep their UV0 under these rules.
//!
//! UV sets: the record (+12) and each layer (`87652efd`) name a UV set,
//! 0..5. The bake mesh shader reads the mesh's UV set of the record for the
//! position it rasterises at (times the record matrix) and the layer's set
//! for the decal: the same transformed UV when the two match, else the
//! layer's set as stored. The game draws the bake not on the ped's own
//! mesh but on a projection mesh the record names (`50c3948e`, +120: the
//! [`crate::meta7a::asset_id`] of a drawable such as
//! `a_head_base_mr1_cau_000_m_tattooprojection`), which has six UV sets
//! (streams 3, 4, 14, 15, 16, 17). The head's projection mesh has the
//! head's UV0 as its first set; its third and fourth sets continue the
//! upper body projection mesh's across the neck seam (the same values at
//! the seam), so a head layer on set 3 lands on the back of the neck.
//!
//! Only male projection meshes ship (head, upper body, legs); a record's
//! second name (`772977a7`, +128) names a mesh no archive holds, so every
//! ped bakes on the male ones. Their first two sets are the ped's own UV0
//! and UV1 layouts for both sexes (the upper body's set 1 covers the same
//! texels as a female body's UV1, overlap 0.999; the legs' sets 0 and 1
//! those of a female legs mesh's UV0 and UV1, 0.998 and 0.999). So a head
//! record (set 0) is baked in the head's UV0, and an upper body or legs
//! record (set 1, every legs record) in the part's UV1 ([`LayerUv`],
//! [`Space::SecondSet`] for the legs): at a texel, the record's UV is that
//! layout's UV times the record matrix, and a layer on another set takes
//! that set from the projection mesh ([`UvMap`]). On the upper body this
//! replaces the `(2u, v)` rule below, which approximated the fifth set (two
//! units wide); on the legs it replaces UV0 times the record matrix for
//! every layer, which put layers on sets 2, 4 and 5 off the legs.
//! Records that name no projection mesh (most record-`Uv`-2 records, which
//! zoom into one region) are baked on the ped's own mesh and keep the rules
//! below.
//!
//! Flag bits verified against `PS_BakeDecorations` and the CPU bake job
//! builder: `0x2` ([`REGION_MASK`]), `0x4` ([`MASK`]), `0x8` ([`WRAP_U`]),
//! `0x10` ([`WRAP_V`]; `0x1c` is a tiling mask), `0x20` ([`SEAM_WRAP`]),
//! `0x40` ([`REGION_VERTEX`]), `0x400`/`0x800` (fold U/V), `0x0010_0000`
//! ([`CONST_DIFFUSE`]), `0x0400_0000`/`0x0800_0000`/`0x1000_0000`
//! (Multiply/Screen/Overlay), `0x2000_0000` ([`STOCHASTIC_DITHER`]),
//! `0x4000_0000` ([`SKIP_UV_TRANSFORM`]: set by CPU when a layer carries its
//! own 3D projection, skipping the 3x3 projective UV transform in the pixel
//! shader), and `0x8000_0000` ([`MASK_INVERTED`]).
//!
//! Safety skip: the CPU baker applies no runtime tint to uninked layers
//! (an ink word like `0xff00_ff00` is literal opaque black HSV, not a
//! sentinel), and nearly every uninked mask in the catalogue is a [`MASK`]
//! layer; any remaining uninked mask decal on a non-mask layer is left out
//! and counted in [`Skipped::uncoloured_masks`].

use crate::pso::Pso;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

/// The decoration record struct (low 32 bits of the PSO struct hash).
pub const RECORD: u32 = 0x40e7_9f52;
/// The layer struct.
pub const LAYER: u32 = 0x77f0_121d;
/// The decoration set struct: a name and the records it stands for
/// (`Name`, `Values`). A wardrobe item's decoration name is a record or a
/// set; a set's records each go on the part of their own category (a design
/// split over the upper body and the head, or the upper and the lower body).
pub const SET: u32 = 0x9150_1997;
/// Wardrobe tag key whose items are decoration names (`decorationpresets`).
pub const TAG: u32 = 0xd9f1_087b;
/// Decoration categories that go on skin, with the outfit slot that takes
/// them when no part has that item category.
pub const SKIN_CATEGORIES: [(u32, &str); 3] = [(0x3817_131d, "body upper"), (0x4492_5bfd, "body lower"), (0x378a_d10c, "head")];

const VERSION: u32 = 10;
/// Changes when the bake rule changes, so baked textures are made again.
pub const BAKE_RULE: u32 = 21;
/// The skin tone record struct (`data.rpf`): a name, a linear colour.
pub const SKIN_TONE: u32 = 0x27a7_a4ef;
/// Wardrobe tag key whose item names the skin tone (a skin-tone item, or
/// the kit).
pub const SKIN_TONE_TAG: u32 = 0x0d6d_e047;
/// The skin tone the game uses when a name is not in the table.
pub const DEFAULT_SKIN_TONE: u32 = 0xac23_15da;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    /// Decal texture slots in PSO order (`0` diffuse, `1` normal, `2` spec,
    /// `3` spec_aux, `4` spec2 / detail target), with trailing zeros omitted.
    pub textures: Vec<u64>,
    /// Constant diffuse colour (`10c4c2d8[0]`, `0xAABBGGRR` sRGB), used
    /// when [`CONST_DIFFUSE`] (`0x0010_0000`) is set.
    #[serde(default)]
    pub const_diffuse: u32,
    /// Constant target words for slots 1..5 (`10c4c2d8[1..5]`, `0xAABBGGRR`
    /// linear): `[normal, spec, spec_aux, spec2]`, used when [`CONST_NORMAL`],
    /// [`CONST_SPEC`], or [`CONST_SPEC2`] are set.
    #[serde(default)]
    pub const_extra: [u32; 4],
    /// Ink words, `0xAAVVSSHH` (HSV and alpha; see [`ink_stops`]).
    pub colours: [u32; 3],
    /// Clip quad: four edges `[x0, y0, x1, y1]` in the part's UV
    /// (`f32::MAX` coordinates: no clipping).
    pub clip: [[f32; 4]; 4],
    pub flags: u32,
    pub opacity: f32,
    pub saturation: f32,
    /// 0..5: the game matches it against a field of the record it bakes
    /// into (a target or slot index, not a blend mode).
    pub mode: u32,
    /// Part UV -> decal UV (rows; see the module notes).
    pub uv: [[f32; 3]; 3],
    /// Per ink: four values; a non-zero fourth marks head makeup (see
    /// [`Layer::is_makeup`]).
    #[serde(default)]
    pub p3: [[f32; 4]; 3],
    /// The record's matrix (`6e8249bf`, the same for all its layers): part
    /// UV -> the record's own UV, in which the game bakes the record and
    /// places its layers (see the module notes).
    #[serde(default = "identity")]
    pub zone: [[f32; 3]; 3],
    /// The record's UV set (+12, the same for all its layers); see the
    /// module notes.
    #[serde(default)]
    pub record_uv: u32,
    /// Under-skin melanin multiply factor (`458e0d4c`, `0.0..=1.0`, the same
    /// for all layers of a record): `0.0` for garments and opaque makeup;
    /// `0.75..=1.0` for skin tattoos, where the skin shader composites the
    /// per-record transparent overlay onto linear skin via
    /// `lerp(skin, ink * lerp(1, skin, skin_blend), alpha)`.
    #[serde(default)]
    pub skin_blend: f32,
    /// Owning decoration record's `Name` hash (`acec22be`), grouping layers of
    /// the same record into one transparent intermediate canvas when
    /// `skin_blend > 0.0`.
    #[serde(default)]
    pub record_name: u32,
}

fn identity() -> [[f32; 3]; 3] {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decoration {
    pub name: u32,
    pub category: u32,
    pub layers: Vec<Layer>,
    /// The projection mesh the game draws the record's bake on
    /// (`50c3948e`: a drawable's [`crate::meta7a::asset_id`]); 0 for none.
    #[serde(default)]
    pub projection: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Catalogue {
    pub version: u32,
    /// The data.rpf entry the records were read from.
    pub source: String,
    pub decorations: Vec<Decoration>,
    /// Skin tones: name, linear RGB (the colour head makeup starts from).
    #[serde(default)]
    pub skin_tones: Vec<(u32, [f32; 3])>,
    /// Decoration sets ([`SET`]): name, record names.
    #[serde(default)]
    pub sets: Vec<(u32, Vec<u32>)>,
    #[serde(skip)]
    by_name: HashMap<u32, usize>,
    #[serde(skip)]
    by_set: HashMap<u32, usize>,
}

fn le32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn le64(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
}
fn f32at(d: &[u8], o: usize) -> f32 {
    f32::from_bits(le32(d, o))
}

/// Byte offset of a member of a PSO struct, by its name hash.
fn member(p: &Pso, s: u32, name: u32) -> Option<usize> {
    p.structs.get(&s)?.members.iter().find(|m| m.hash == name).map(|m| m.off as usize)
}

/// An array member (`u32 count`, then at +8 a pool pointer
/// `(offset << 20) | block`): (count, byte offset of the first element).
fn array(p: &Pso, at: usize) -> Option<(usize, usize)> {
    let d = &p.res.sys;
    let n = le32(d, at) as usize;
    let ptr = le64(d, at + 8);
    let (b, off) = ((ptr & 0xf_ffff) as usize, (ptr >> 20) as usize);
    if n == 0 {
        return Some((0, 0));
    }
    let &(_, len, o) = p.blocks.get(b.checked_sub(1)?)?;
    (o != usize::MAX && off <= len as usize).then_some((n, o + off))
}

fn read_layer(p: &Pso, o: usize, m: &impl Fn(u32) -> Option<usize>) -> Option<Layer> {
    let d = &p.res.sys;
    let at = |h: u32| m(h).map(|x| o + x);
    let tex = at(0x5ada_ff50)?;
    let col = at(0x0d23_ee2d)?;
    let clip = at(0x207e_ec03)?;
    let uv = at(0x8b42_4621)?;
    let p3 = at(0x6eea_8588);
    let mut textures: Vec<u64> = (0..5).map(|i| le64(d, tex + 8 * i)).collect();
    while textures.last() == Some(&0) {
        textures.pop();
    }
    Some(Layer {
        textures,
        const_diffuse: at(0x10c4_c2d8).map_or(0, |x| le32(d, x)),
        const_extra: at(0x10c4_c2d8).map_or([0; 4], |x| std::array::from_fn(|i| le32(d, x + 4 * (i + 1)))),
        colours: std::array::from_fn(|i| le32(d, col + 4 * i)),
        clip: std::array::from_fn(|i| std::array::from_fn(|k| f32at(d, clip + 16 * i + 4 * k))),
        flags: at(0x4b62_1302).map_or(0, |x| le32(d, x)),
        opacity: at(0xc88b_9e6d).map_or(1.0, |x| f32at(d, x)),
        saturation: at(0x0d4d_d331).map_or(1.0, |x| f32at(d, x)),
        mode: at(0x8765_2efd).map_or(0, |x| le32(d, x)),
        uv: std::array::from_fn(|i| std::array::from_fn(|k| f32at(d, uv + 16 * i + 4 * k))),
        p3: p3.map_or([[0.0; 4]; 3], |p| std::array::from_fn(|i| std::array::from_fn(|k| f32at(d, p + 16 * i + 4 * k)))),
        zone: identity(),
        record_uv: 0,
        skin_blend: 0.0,
        record_name: 0,
    })
}

impl Catalogue {
    /// The decorations of a PSO file that holds the record struct.
    pub fn from_pso(p: &Pso, source: &str) -> Option<Catalogue> {
        let rm = |h: u32| member(p, RECORD, h);
        let lm = |h: u32| member(p, LAYER, h);
        let lsize = p.structs.get(&LAYER)?.size as usize;
        let (name, cat, layers) = (rm(0xacec_22be)?, rm(0xb536_67be)?, rm(0xef88_8d7e)?);
        let zone = rm(0x6e82_49bf);
        let (uv_set, projection) = (rm(0x8765_2efd), rm(0x50c3_948e));
        let skin_blend_off = rm(0x458e_0d4c);
        let d = &p.res.sys;
        let decorations: Vec<Decoration> = p
            .meta()
            .objects(RECORD)
            .into_iter()
            .map(|o| {
                let rec_name = le32(d, o + name);
                let z = zone.map_or_else(identity, |z| std::array::from_fn(|i| std::array::from_fn(|k| f32at(d, o + z + 16 * i + 4 * k))));
                let record_uv = uv_set.map_or(0, |x| le32(d, o + x));
                let skin_blend = skin_blend_off.map_or(0.0, |x| f32at(d, o + x).clamp(0.0, 1.0));
                let ls = array(p, o + layers)
                    .map(|(n, b)| {
                        (0..n)
                            .filter_map(|i| read_layer(p, b + i * lsize, &lm))
                            .map(|l| Layer { zone: z, record_uv, skin_blend, record_name: rec_name, ..l })
                            .collect()
                    })
                    .unwrap_or_default();
                Decoration { name: rec_name, category: le32(d, o + cat), layers: ls, projection: projection.map_or(0, |x| le64(d, o + x)) }
            })
            .collect();
        let sets = match (member(p, SET, 0xacec_22be), member(p, SET, 0x24b9_ad8a)) {
            (Some(name), Some(values)) => p
                .meta()
                .objects(SET)
                .into_iter()
                .map(|o| (le32(d, o + name), array(p, o + values).map(|(n, b)| (0..n).map(|i| le32(d, b + 4 * i)).collect()).unwrap_or_default()))
                .collect(),
            _ => Vec::new(),
        };
        (!decorations.is_empty()).then(|| Catalogue { version: VERSION, source: source.into(), decorations, skin_tones: Vec::new(), sets, by_name: HashMap::new(), by_set: HashMap::new() }.indexed())
    }

    fn indexed(mut self) -> Self {
        self.by_name = self.decorations.iter().enumerate().map(|(i, d)| (d.name, i)).collect();
        self.by_set = self.sets.iter().enumerate().map(|(i, s)| (s.0, i)).collect();
        self
    }

    /// The records a wardrobe decoration name stands for: the record of that
    /// name, else the records of the set of that name ([`SET`]). A set's
    /// head records mostly continue a design of its body record onto the
    /// neck, on the head projection mesh's third and fourth UV sets (see the
    /// module notes).
    pub fn records(&self, name: u32) -> Vec<&Decoration> {
        if let Some(d) = self.get(name) {
            return vec![d];
        }
        self.by_set.get(&name).map(|&i| self.sets[i].1.iter().filter_map(|&n| self.get(n)).collect()).unwrap_or_default()
    }

    pub fn get(&self, name: u32) -> Option<&Decoration> {
        self.by_name.get(&name).map(|&i| &self.decorations[i])
    }

    /// The skin tones of a PSO file that holds the skin tone struct.
    pub fn skin_tones_from_pso(p: &Pso) -> Vec<(u32, [f32; 3])> {
        let m = |h: u32| member(p, SKIN_TONE, h);
        let (Some(name), Some(col)) = (m(crate::meta7a::joaat("name")), m(0xf644_6016)) else { return Vec::new() };
        let d = &p.res.sys;
        p.meta().objects(SKIN_TONE).into_iter().map(|o| (le32(d, o + name), std::array::from_fn(|i| f32at(d, o + col + 4 * i)))).collect()
    }

    /// A skin tone's colour as the game packs it for makeup: the linear
    /// colour to sRGB bytes, `0xAABBGGRR`. A name that is not in the table
    /// takes the game's default tone; None without a table.
    pub fn skin_tone_word(&self, name: u32) -> Option<u32> {
        let c = self.skin_tones.iter().find(|t| t.0 == name).or_else(|| self.skin_tones.iter().find(|t| t.0 == DEFAULT_SKIN_TONE))?.1;
        let b = c.map(|x| (lin_to_srgb(x) * 255.0 + 0.5).clamp(0.0, 255.0) as u32);
        Some(0xff00_0000 | b[2] << 16 | b[1] << 8 | b[0])
    }

    pub fn path(ws: &crate::export::Workspace) -> std::path::PathBuf {
        ws.index_dir().join("ped_decorations.json")
    }

    pub fn load(ws: &crate::export::Workspace) -> Option<Catalogue> {
        let c: Catalogue = serde_json::from_slice(&std::fs::read(Self::path(ws)).ok()?).ok()?;
        (c.version == VERSION).then(|| c.indexed())
    }

    /// From the cache, else from data.rpf (its first PSO that holds the
    /// record struct), cached.
    pub fn load_or_build(ws: &crate::export::Workspace) -> Result<Catalogue, String> {
        if let Some(c) = Self::load(ws) {
            return Ok(c);
        }
        let a = ws.resolve("data").map_err(|e| format!("{e:#}"))?;
        let aix = ws.load_index(&a).map_err(|e| format!("data.rpf index: {e:#}; index data.rpf first"))?;
        let psos = || aix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso).filter_map(|e| Some((e, crate::pso::parse(&crate::scan::read_entry(&a.path, e).ok()?)?)));
        let mut c = psos().find_map(|(e, p)| p.structs.contains_key(&RECORD).then(|| Catalogue::from_pso(&p, &e.id)).flatten()).ok_or("no ped decoration catalogue found in data.rpf")?;
        c.skin_tones = psos().find(|(_, p)| p.structs.contains_key(&SKIN_TONE)).map(|(_, p)| Catalogue::skin_tones_from_pso(&p)).unwrap_or_default();
        if let Ok(b) = serde_json::to_vec(&c) {
            let p = Self::path(ws);
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = crate::atomic::write(p, b);
        }
        Ok(c)
    }
}

/// The catalogue of this install (built once per run; None without a work
/// folder or data.rpf index).
pub fn get(game_root: &Path) -> Option<&'static Catalogue> {
    static C: OnceLock<Option<Catalogue>> = OnceLock::new();
    C.get_or_init(|| {
        let work = crate::names::work_dir()?;
        Catalogue::load_or_build(&crate::export::Workspace::new(game_root, work)).ok()
    })
    .as_ref()
}

/// The outfit slot a skin decoration category goes on when no part has that
/// item category.
pub fn skin_slot(category: u32) -> Option<&'static str> {
    SKIN_CATEGORIES.iter().find(|c| c.0 == category).map(|c| c.1)
}

/// The body-upper category: placed in the upper body's space ([`Space`]).
pub fn is_body_upper(category: u32) -> bool {
    skin_slot(category) == Some("body upper")
}

/// Part UV -> decal UV (None where the projective divisor vanishes).
pub fn decal_uv(m: &[[f32; 3]; 3], u: f32, v: f32) -> Option<(f32, f32)> {
    let w = m[0][2] * u + m[1][2] * v + m[2][2];
    if w.abs() < 1e-8 {
        return None;
    }
    Some(((m[0][0] * u + m[1][0] * v + m[2][0]) / w, (m[0][1] * u + m[1][1] * v + m[2][1]) / w))
}

impl Layer {
    /// The part UV the decal transform reads. Flag 0x400 folds U about the
    /// middle (`0.5 - |u - 0.5|`), 0x800 folds V, so one decal lands on both
    /// sides (eye make-up on both eyes). The clip quad uses the unfolded UV.
    pub fn fold(&self, u: f32, v: f32) -> (f32, f32) {
        let f = |x: f32, bit: u32| if self.flags & bit != 0 { 0.5 - (x - 0.5).abs() } else { x };
        (f(u, 0x400), f(v, 0x800))
    }

    /// The record's UV at a part UV: the part UV times the record matrix
    /// ([`Layer::zone`]). `None` outside `0..1`, where the game draws
    /// nothing of the record (its bake covers that square only).
    pub fn zone_uv(&self, u: f32, v: f32) -> Option<(f32, f32)> {
        if self.zone == identity() {
            return Some((u, v));
        }
        let (zu, zv) = decal_uv(&self.zone, u, v)?;
        ((0.0..=1.0).contains(&zu) && (0.0..=1.0).contains(&zv)).then_some((zu, zv))
    }
}

/// Where a baked texture's UV lands in the decoration space its layers are
/// placed in (see the module notes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// The part's own UV (heads, and parts with no body layout).
    Part,
    /// The upper body, baked into a texture laid out in its second UV set:
    /// placed at `(2u, v)`.
    BodyUpper,
    /// A part baked into a texture laid out in its second UV set at its own
    /// width (the legs, for a record on their projection mesh): placed at
    /// `(u, v)`.
    SecondSet,
    /// A 2-tile horizontal UDIM garment canvas (`2W x H`) already unfolded by
    /// fabric baking (or `udim_unfold`): each `W x H` half represents wrapped
    /// `[0, 1]` UV0, so `record_uv == 0` decals place at `((2u) mod 1, v)`.
    Tiled2X,
    /// A 2-tile vertical UDIM garment canvas (`W x 2H`) already unfolded by
    /// fabric baking (or `udim_unfold`): each `W x H` half represents wrapped
    /// `[0, 1]` UV0, so `record_uv == 0` decals place at `(u, (2v) mod 1)`.
    Tiled2Y,
    /// A 2x2 UDIM garment canvas (`2W x 2H`) already unfolded by fabric baking:
    /// each `W x H` quadrant represents wrapped `[0, 1]` UV0, so `record_uv == 0`
    /// decals place at `((2u) mod 1, (2v) mod 1)`.
    Tiled2XY,
}

impl Space {
    pub fn place(self, u: f32, v: f32) -> (f32, f32) {
        match self {
            Space::Part | Space::SecondSet => (u, v),
            Space::BodyUpper => (2.0 * u, v),
            Space::Tiled2X => ((2.0 * u).rem_euclid(1.0), v),
            Space::Tiled2Y => (u, (2.0 * v).rem_euclid(1.0)),
            Space::Tiled2XY => ((2.0 * u).rem_euclid(1.0), (2.0 * v).rem_euclid(1.0)),
        }
    }
}

/// Whether a mesh's fourth UV set is its UV0 at half width, split by side
/// (`u0 / 2` or `0.5 + u0 / 2`, same `v`): the upper body's layout. `uv` is
/// (UV0, UV3) per vertex; true when nine in ten vertices follow it and some
/// of them are on each side.
pub fn is_split_layout(uv: &[([f32; 2], [f32; 2])]) -> bool {
    let (mut fit, mut lo, mut hi) = (0usize, 0usize, 0usize);
    for &(a, b) in uv {
        if (b[1] - a[1]).abs() > 2e-3 {
            continue;
        }
        if (b[0] - a[0] / 2.0).abs() < 2e-3 && a[0] > 0.01 {
            fit += 1;
            lo += 1;
        } else if (b[0] - 0.5 - a[0] / 2.0).abs() < 2e-3 {
            fit += 1;
            hi += 1;
        } else if (b[0] - a[0]).abs() < 2e-3 {
            // a strip both layouts share (the waist)
            fit += 1;
        }
    }
    !uv.is_empty() && fit * 10 >= uv.len() * 9 && lo * 20 >= uv.len() && hi * 20 >= uv.len()
}

/// The upper body's colour texture laid out in another of its UV sets (the
/// second, [`Space::BodyUpper`]): twice the width of `base` (laid out in
/// UV0), each texel the base colour at the UV0 of the surface there.
/// `tris` are the mesh's triangles, each corner (UV0, the layout's UV).
/// A texel no triangle covers (a gutter) takes the UV0 of the nearest
/// covered one, so filtering at an island's edge reads the same skin;
/// with no triangles at all, the half-width rule (`u0 = fract(2 u)`).
pub fn uv_layout(base: &Image, tris: &[[([f32; 2], [f32; 2]); 3]]) -> Image {
    uv_layout_wide(base, tris, 2)
}

/// [`uv_layout`] at `k` times the width of `base` (1 for
/// [`Space::SecondSet`]); with no triangles, `u0 = fract(k u)`.
pub fn uv_layout_wide(base: &Image, tris: &[[([f32; 2], [f32; 2]); 3]], k: usize) -> Image {
    let k = k.max(1);
    uv_layout_to(base, tris, base.w.saturating_mul(k as u32), base.h, k)
}

/// On `Space::BodyUpper` (`k == 2`), un-split waistline-cull strips share
/// `u3 ≈ u0` and overlap the split-mapped (`u3 ≈ u0/2` or `0.5 + u0/2`)
/// forearm/hand islands. Rasterize un-split triangles first so split-mapped
/// arm and hand triangles always win regardless of index order.
fn is_unsplit_waist_tri(t: &[([f32; 2], [f32; 2]); 3]) -> bool {
    t.iter().all(|&(a, b)| (b[0] - a[0]).abs() < 0.025)
        && t.iter().any(|&(a, b)| {
            let err_lo = (b[0] - a[0] * 0.5).abs();
            let err_hi = (b[0] - (0.5 + a[0] * 0.5)).abs();
            err_lo.min(err_hi) > 0.025
        })
}

/// Like [`uv_layout_wide`], sampling `base` directly into an explicit
/// `(out_w, out_h)` canvas in a single pass (avoiding a double resample when
/// baking at a higher target resolution).
pub fn uv_layout_to(base: &Image, tris: &[[([f32; 2], [f32; 2]); 3]], out_w: u32, out_h: u32, k: usize) -> Image {
    let k = k.max(1);
    let (w, h) = (out_w.max(1) as usize, out_h.max(1) as usize);
    let _high_res_guard = crate::export::high_res_bake_guard(out_w, out_h);
    let mut uv0: Vec<[f32; 2]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let u = (x as f32 + 0.5) / w as f32;
            [(k as f32 * u).fract(), (y as f32 + 0.5) / h as f32]
        })
        .collect();
    let mut covered = vec![false; w * h];
    let is_unsplit_waist = |t: &[([f32; 2], [f32; 2]); 3]| -> bool { k == 2 && is_unsplit_waist_tri(t) };
    for want_unsplit in [true, false] {
        for t in tris {
            if is_unsplit_waist(t) != want_unsplit {
                continue;
            }
            let p: [[f32; 2]; 3] = std::array::from_fn(|c| [t[c].1[0] * w as f32, t[c].1[1] * h as f32]);
            let d = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
            if d.abs() < 1e-12 {
                continue;
            }
            let x0 = p.iter().map(|q| q[0]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
            let x1 = (p.iter().map(|q| q[0]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(w);
            let y0 = p.iter().map(|q| q[1]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
            let y1 = (p.iter().map(|q| q[1]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(h);
            for y in y0..y1 {
                for x in x0..x1 {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let b1 = ((px - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (py - p[0][1])) / d;
                    let b2 = ((p[1][0] - p[0][0]) * (py - p[0][1]) - (px - p[0][0]) * (p[1][1] - p[0][1])) / d;
                    let b0 = 1.0 - b1 - b2;
                    // texel centres inside the triangle
                    if b0 < -1e-4 || b1 < -1e-4 || b2 < -1e-4 {
                        continue;
                    }
                    let a = [t[0].0, t[1].0, t[2].0];
                    uv0[y * w + x] = [b0 * a[0][0] + b1 * a[1][0] + b2 * a[2][0], b0 * a[0][1] + b1 * a[1][1] + b2 * a[2][1]];
                    covered[y * w + x] = true;
                }
            }
        }
    }
    // gutters: breadth-first from the covered texels, each taking the UV0
    // of the neighbour it was reached from
    let mut queue: std::collections::VecDeque<usize> = (0..w * h).filter(|&i| covered[i]).collect();
    while let Some(i) = queue.pop_front() {
        let (x, y) = (i % w, i / w);
        let near = [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)];
        for j in near.into_iter().flatten() {
            if !covered[j] {
                covered[j] = true;
                uv0[j] = uv0[i];
                queue.push_back(j);
            }
        }
    }
    let mut rgba = vec![0u8; w * h * 4];
    rgba.par_chunks_mut(4).zip(uv0.par_iter()).for_each(|(px, q)| {
        let c = base.sample(q[0], q[1]);
        for i in 0..4 {
            px[i] = (c[i] * 255.0).round() as u8;
        }
    });
    Image { w: w as u32, h: h as u32, rgba, srgb: base.srgb }
}

/// Inside the clip quad (every edge; see the module notes).
pub fn inside_clip(q: &[[f32; 4]; 4], u: f32, v: f32) -> bool {
    q.iter().all(|e| {
        let [x0, y0, x1, y1] = e.map(f64::from);
        (u as f64 - x0) * (y1 - y0) - (v as f64 - y0) * (x1 - x0) >= 0.0
    })
}

fn srgb_to_lin(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
fn lin_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// DXGI formats whose colour channels are sRGB-encoded: a sampler returns
/// them in linear light, which is what the bake shader sees.
pub fn dxgi_is_srgb(f: u32) -> bool {
    matches!(f, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

/// The hue ramp of the game's HSV code (`h` 0..1): RGB 0..1.
fn hue(h: f32) -> [f32; 3] {
    [(6.0 * h - 3.0).abs() - 1.0, 2.0 - (6.0 * h - 2.0).abs(), 2.0 - (6.0 * h - 4.0).abs()].map(|x| x.clamp(0.0, 1.0))
}

/// An ink word's three colour stops, as the game's CPU packer makes them
/// for the bake shader: linear RGB and alpha, each quantised to a byte and
/// returned as byte / 255. None when the ink is off (alpha byte 0).
///
/// The word is `0xAAVVSSHH`: hue, saturation, value and alpha bytes, each
/// / 255. With `ramp = hue(H)`, the stops in sRGB are
/// - stop 0 (dark): `0.1 V x lerp(1, ramp, S)`, alpha 1;
/// - stop 1 (the ink): `V x lerp(1, ramp, S)`, alpha A;
/// - stop 2 (light): `(0.45 + 0.55 V) x lerp(1, ramp, 0.55 S)`, alpha 1;
///
/// and each channel goes to linear light before it is quantised
/// (`trunc(x 255 + 0.5)`).
pub fn ink_stops(w: u32) -> Option<[[f32; 4]; 3]> {
    if w >> 24 == 0 {
        return None;
    }
    let [h, s, v, a] = w.to_le_bytes().map(|b| b as f32 / 255.0);
    let ramp = hue(h);
    let stop = |val: f32, sat: f32, alpha: f32| -> [f32; 4] {
        let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0 + 0.5).trunc() / 255.0;
        let c = ramp.map(|r| q(srgb_to_lin(val * (1.0 + (r - 1.0) * sat))));
        [c[0], c[1], c[2], alpha]
    };
    Some([stop(0.1 * v, s, 1.0), stop(v, s, a), stop(0.45 + 0.55 * v, 0.55 * s, 1.0)])
}

/// The game's HSV to RGB (all 0..1).
fn hsv_to_rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    if s == 0.0 {
        return [v; 3];
    }
    let h6 = (h - h.floor()) * 6.0;
    let i = h6 as i32;
    let f = h6 - h6.floor();
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// The game's RGB to HSV.
fn rgb_to_hsv([r, g, b]: [f32; 3]) -> [f32; 3] {
    let v = r.max(g).max(b);
    let d = v - r.min(g).min(b);
    if d == 0.0 {
        return [0.0, 0.0, v];
    }
    let h = if r == v {
        (g - b) / d
    } else if g == v {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [if h < 0.0 { h + 6.0 } else { h } / 6.0, d / v, v]
}

/// sRGB (D65) to XYZ, as the game's makeup code has it.
const XYZ: [[f32; 3]; 3] = [[0.412_456_4, 0.357_576_1, 0.180_437_5], [0.212_672_9, 0.715_152_2, 0.072_175], [0.019_333_9, 0.119_192, 0.950_304_1]];

/// The reference white the game's Lab conversion divides by: the D65 entry
/// of its illuminant table (CIE 1931 2°), copied at start-up.
fn white() -> [f32; 3] {
    [0.950_47, 1.0, 1.088_83]
}

fn signed(f: fn(f32) -> f32, c: f32) -> f32 {
    if c < 0.0 { -f(-c) } else { f(c) }
}

/// sRGB (0..1, may leave the range) to CIELAB.
fn srgb_to_lab(c: [f32; 3]) -> [f32; 3] {
    let l = c.map(|x| signed(srgb_to_lin, x));
    let w = white();
    let xyz: [f32; 3] = std::array::from_fn(|i| (XYZ[i][0] * l[0] + XYZ[i][1] * l[1] + XYZ[i][2] * l[2]) / w[i]);
    let f = |t: f32| if t > 0.008_856_452 { t.powf(1.0 / 3.0) } else { 7.787_037 * t + 16.0 / 116.0 };
    let [fx, fy, fz] = xyz.map(f);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// CIELAB to sRGB (not clamped).
fn lab_to_srgb([l, a, b]: [f32; 3]) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let (fx, fz) = (fy + a * 0.002, fy - b * 0.005);
    let finv = |t: f32| if t * t * t > 0.008_856_452 { t * t * t } else { (t - 16.0 / 116.0) / 7.787_037 };
    let w = white();
    let y = if l > 8.0 { fy * fy * fy } else { l * 0.001_107_056 };
    let xyz = [finv(fx) * w[0], y * w[1], finv(fz) * w[2]];
    // the inverse of XYZ
    let m = XYZ;
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let inv = [
        [m[1][1] * m[2][2] - m[1][2] * m[2][1], m[0][2] * m[2][1] - m[0][1] * m[2][2], m[0][1] * m[1][2] - m[0][2] * m[1][1]],
        [m[1][2] * m[2][0] - m[1][0] * m[2][2], m[0][0] * m[2][2] - m[0][2] * m[2][0], m[0][2] * m[1][0] - m[0][0] * m[1][2]],
        [m[1][0] * m[2][1] - m[1][1] * m[2][0], m[0][1] * m[2][0] - m[0][0] * m[2][1], m[0][0] * m[1][1] - m[0][1] * m[1][0]],
    ];
    let lin: [f32; 3] = std::array::from_fn(|i| (inv[i][0] * xyz[0] + inv[i][1] * xyz[1] + inv[i][2] * xyz[2]) / det);
    lin.map(|x| signed(|c| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }, x))
}

/// Head makeup: the game moves an ink toward a colour made from the skin
/// tone before it packs the stops. With `p = (dL, da, db, w)` (the ink's
/// `p3` row): the target is `base` (an sRGB word `0xAABBGGRR`, the ped's
/// skin tone) moved by `(dL, da, db)` in CIELAB; the ink (HSV) goes to RGB,
/// `w` of the way to the target, back to HSV, and is packed again with its
/// own alpha. `w = 0` leaves the ink as it is.
pub fn makeup_ink(ink: u32, p: [f32; 4], base: u32) -> u32 {
    if p[3] == 0.0 {
        return ink;
    }
    let byte = |w: u32, i: u32| (w >> (8 * i) & 0xff) as f32 / 255.0;
    let rgb = hsv_to_rgb([byte(ink, 0), byte(ink, 1), byte(ink, 2)]);
    let lab = srgb_to_lab([byte(base, 0), byte(base, 1), byte(base, 2)]);
    let target = lab_to_srgb([lab[0] + p[0], lab[1] + p[1], lab[2] + p[2]]);
    let hsv = rgb_to_hsv(std::array::from_fn(|i| rgb[i] + (target[i] - rgb[i]) * p[3]));
    let q = |x: f32| ((x * 255.0 + 0.5) as i32).clamp(0, 255) as u32;
    (ink & 0xff00_0000) | q(hsv[2]) << 16 | q(hsv[1]) << 8 | q(hsv[0])
}

/// The colour of a set of stops at gradient position `g`: stop 0 to 1 over
/// the first half, 1 to 2 over the second.
fn gradient(s: &[[f32; 4]; 3], g: f32) -> [f32; 3] {
    let (a, b, t) = if g < 0.5 { (s[0], s[1], 2.0 * g) } else { (s[1], s[2], 2.0 * g - 1.0) };
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

impl Layer {
    /// The layer sets an ink: an ink word with a non-zero alpha byte.
    pub fn uses_ink(&self) -> bool {
        self.colours.iter().any(|c| c >> 24 != 0)
    }

    /// Head makeup: an ink whose `p3` row has a non-zero fourth value,
    /// shifted toward the ped's skin tone in CIELAB ([`makeup_ink`]).
    /// An ink word such as `0xff00_ff00` is literal opaque black HSV
    /// (`H=0, S=255, V=0, A=255`), not a sentinel.
    pub fn is_makeup(&self) -> bool {
        (0..3).any(|i| self.colours[i] >> 24 != 0 && self.p3[i][3] != 0.0)
    }

    /// Slot 0 (diffuse) texture hash, if present. Never falls back to
    /// normal/specular slots (`1..5`).
    pub fn diffuse_texture(&self) -> Option<u64> {
        self.textures.first().copied().filter(|&h| h != 0)
    }

    /// Slot 1 (normal) decal texture hash, if present.
    pub fn normal_texture(&self) -> Option<u64> {
        self.textures.get(1).copied().filter(|&h| h != 0)
    }

    /// Slot 2 (spec/roughness) decal texture hash, if present.
    pub fn spec_texture(&self) -> Option<u64> {
        self.textures.get(2).copied().filter(|&h| h != 0)
    }

    /// Slot 4 (`SV_Target4` / `speculartex2` detail mask + region ID) decal texture hash, if present.
    pub fn spec2_texture(&self) -> Option<u64> {
        self.textures.get(4).copied().filter(|&h| h != 0)
    }

    /// Constant normal word (`10c4c2d8[1]`, linear `0xAABBGGRR`) when [`CONST_NORMAL`] is set and non-zero.
    pub fn const_normal_word(&self) -> Option<u32> {
        (self.flags & CONST_NORMAL != 0 && self.const_extra[0] != 0).then_some(self.const_extra[0])
    }

    /// Constant spec/roughness word (`10c4c2d8[2]`, linear `0xAABBGGRR`) when [`CONST_SPEC`] is set and non-zero.
    pub fn const_spec_word(&self) -> Option<u32> {
        (self.flags & CONST_SPEC != 0 && self.const_extra[1] != 0).then_some(self.const_extra[1])
    }

    /// Constant `SV_Target4` / `speculartex2` word (`10c4c2d8[4]`, linear `0xAABBGGRR`) when [`CONST_SPEC2`] is set and non-zero.
    pub fn const_spec2_word(&self) -> Option<u32> {
        (self.flags & CONST_SPEC2 != 0 && self.const_extra[3] != 0).then_some(self.const_extra[3])
    }

    /// True if this layer carries a normal decal texture or a non-zero [`CONST_NORMAL`] override.
    pub fn has_normal_target(&self) -> bool {
        self.const_normal_word().is_some() || (self.flags & CONST_NORMAL == 0 && self.normal_texture().is_some())
    }

    /// True if this layer carries a spec/roughness decal texture or a non-zero [`CONST_SPEC`] override.
    pub fn has_spec_target(&self) -> bool {
        self.const_spec_word().is_some() || (self.flags & CONST_SPEC == 0 && self.spec_texture().is_some())
    }

    /// True if this layer carries a `speculartex2` (`SV_Target4`) decal texture or a non-zero [`CONST_SPEC2`] override.
    pub fn has_spec2_target(&self) -> bool {
        self.const_spec2_word().is_some() || (self.flags & CONST_SPEC2 == 0 && self.spec2_texture().is_some())
    }

    /// Constant diffuse RGBA in linear light when [`CONST_DIFFUSE`] is set:
    /// `const_diffuse` (`0xAABBGGRR` sRGB) converted to linear RGB (quantised
    /// to bytes as the game's CPU baker packs it) plus linear alpha.
    pub fn const_diffuse_rgba(&self) -> [f32; 4] {
        let [r, g, b, a] = self.const_diffuse.to_le_bytes().map(|x| x as f32 / 255.0);
        let q = |x: f32| (srgb_to_lin(x).clamp(0.0, 1.0) * 255.0 + 0.5).trunc() / 255.0;
        [q(r), q(g), q(b), a]
    }

    /// Periodic seam shift ([`SEAM_WRAP`], `0x20`): shifts decal U by `±m00`
    /// and V by `±m11` when that lands inside `0..1`, so a decal crossing a
    /// `0/1` UV wrap seam stays continuous without tiling.
    pub fn seam_wrap(&self, du: f32, dv: f32) -> (f32, f32) {
        if self.flags & SEAM_WRAP == 0 {
            return (du, dv);
        }
        let shift = |x: f32, m: f32| {
            let a = if x - m > 0.0 { x - m } else { x };
            if x + m < 1.0 { x + m } else { a }
        };
        (shift(du, self.uv[0][0]), shift(dv, self.uv[1][1]))
    }

    /// The layer with its makeup inks moved toward the skin tone
    /// ([`makeup_ink`]; `base` is the tone's sRGB word).
    pub fn with_makeup(&self, base: u32) -> Layer {
        let mut l = self.clone();
        for i in 0..3 {
            if l.colours[i] >> 24 != 0 {
                l.colours[i] = makeup_ink(l.colours[i], l.p3[i], base);
            }
        }
        l
    }

    /// The blend mode, from the flag bits the shader tests.
    pub fn blend(&self) -> Blend {
        if self.flags & 0x0400_0000 != 0 {
            Blend::Multiply
        } else if self.flags & 0x0800_0000 != 0 {
            Blend::Screen
        } else if self.flags & 0x1000_0000 != 0 {
            Blend::Overlay
        } else {
            Blend::Normal
        }
    }
}

/// How a layer's colour combines with the texture under it (linear light).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    Normal,
    Multiply,
    Screen,
    Overlay,
}

impl Blend {
    pub fn apply(self, base: f32, src: f32) -> f32 {
        match self {
            Blend::Normal => src,
            Blend::Multiply => base * src,
            Blend::Screen => 1.0 - (1.0 - base) * (1.0 - src),
            Blend::Overlay => {
                if base < 0.5 {
                    2.0 * base * src
                } else {
                    1.0 - 2.0 * (1.0 - base) * (1.0 - src)
                }
            }
        }
    }
}

/// Saturation as the game's bake shader applies it (skipped at 1.0): the
/// colour to HSV, the saturation scaled, back to RGB.
pub fn saturate(c: [f32; 3], s: f32) -> [f32; 3] {
    if s == 1.0 {
        return c;
    }
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    // hue in 0..1 (the shader's 6 x delta form)
    let h = if d <= 0.0 {
        0.0
    } else if mx == c[0] {
        ((c[1] - c[2]) / (6.0 * d)).rem_euclid(1.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / (6.0 * d) + 1.0 / 3.0
    } else {
        (c[0] - c[1]) / (6.0 * d) + 2.0 / 3.0
    };
    let sat = d / (mx + 1e-10) * s;
    hue(h).map(|x| ((x - 1.0) * sat + 1.0) * mx)
}

/// A layer's colour and coverage at one decal sample `t` (RGBA 0..1, as the
/// shader samples it: colour in linear light for an sRGB decal). Returns
/// (linear colour, coverage).
///
/// Ink 0 colours the whole decal: its gradient at the decal's green, times
/// ink 0's alpha; with all three inks off, the decal keeps its own colour.
/// Ink 1 then covers by `alpha(ink 1) x red`, and ink 2 by
/// `alpha(ink 2) x blue`, each with its own gradient at green. When ink 0
/// is off while ink 1 or ink 2 is on, `PS_BakeDecorations` starts colour
/// and alpha at 0 and caps alpha at `min(max(prev, ch), decal.a)` per
/// active secondary ink. Saturation follows; coverage is the resulting
/// alpha x the layer's opacity.
pub fn shade(l: &Layer, t: [f32; 4]) -> ([f32; 3], f32) {
    let (c, a) = shade_raw(l, t);
    (c, (a * l.opacity).clamp(0.0, 1.0))
}

/// Like [`shade`], returning `(linear colour, pre-opacity decal alpha)`.
fn shade_raw(l: &Layer, t: [f32; 4]) -> ([f32; 3], f32) {
    let inks = l.colours.map(ink_stops);
    let any_secondary = inks[1].is_some() || inks[2].is_some();
    let (mut c, mut a) = match &inks[0] {
        Some(s) => (gradient(s, t[1]).map(|x| x * s[1][3]), t[3]),
        None if any_secondary => ([0.0; 3], 0.0),
        None => ([t[0], t[1], t[2]], t[3]),
    };
    for (ink, ch) in [(&inks[1], t[0]), (&inks[2], t[2])] {
        if let Some(s) = ink {
            let w = s[1][3] * ch;
            let g = gradient(s, t[1]);
            c = std::array::from_fn(|i| g[i] * w + c[i] * (1.0 - w));
            a = a.max(ch).min(t[3]);
        }
    }
    (saturate(c, l.saturation), a.clamp(0.0, 1.0))
}

/// An RGBA8 image.
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// The colour channels are sRGB-encoded (an sRGB texture format).
    pub srgb: bool,
}

impl Image {
    /// A mask decal: where it covers (alpha over half), red and blue are
    /// about 0 and green is flat, for most texels.
    pub fn is_mask(&self) -> bool {
        let (mut n, mut flat) = (0usize, 0usize);
        for p in self.rgba.chunks_exact(4).filter(|p| p[3] > 127) {
            n += 1;
            if p[0] < 13 && p[2] < 13 && (100..=156).contains(&p[1]) {
                flat += 1;
            }
        }
        n > 0 && flat * 2 > n
    }

    /// Bilinear sample at UV (clamped to the edge texels), RGBA 0..1, as
    /// the stored bytes.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let (w, h) = (self.w as f32, self.h as f32);
        let x = (u * w - 0.5).clamp(0.0, w - 1.0);
        let y = (v * h - 0.5).clamp(0.0, h - 1.0);
        let (x0, y0) = (x.floor() as u32, y.floor() as u32);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |x: u32, y: u32| -> [f32; 4] {
            let o = 4 * (y as usize * self.w as usize + x as usize);
            std::array::from_fn(|i| self.rgba[o + i] as f32 / 255.0)
        };
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
    }

    /// Bilinear sample with per-axis wrap (`WRAP_U` / `WRAP_V`): wrapped axes
    /// tile across `0..1`, while non-wrapped axes return transparent black
    /// outside `0..1` (matching the baker's D3D12 `BORDER` / `WRAP` samplers).
    pub fn sample_wrapped(&self, u: f32, v: f32, wrap_u: bool, wrap_v: bool) -> [f32; 4] {
        if (!wrap_u && !(0.0..=1.0).contains(&u)) || (!wrap_v && !(0.0..=1.0).contains(&v)) {
            return [0.0; 4];
        }
        let coord = |t: f32, n: u32, wrap: bool| -> (u32, u32, f32) {
            let nf = n as f32;
            if wrap {
                let x = (t.rem_euclid(1.0) * nf - 0.5).rem_euclid(nf);
                let x0 = x.floor() as u32 % n;
                let x1 = (x0 + 1) % n;
                (x0, x1, x - x.floor())
            } else {
                let x = (t * nf - 0.5).clamp(0.0, nf - 1.0);
                let x0 = x.floor() as u32;
                let x1 = (x0 + 1).min(n - 1);
                (x0, x1, x - x0 as f32)
            }
        };
        let (x0, x1, fx) = coord(u, self.w, wrap_u);
        let (y0, y1, fy) = coord(v, self.h, wrap_v);
        let px = |x: u32, y: u32| -> [f32; 4] {
            let o = 4 * (y as usize * self.w as usize + x as usize);
            std::array::from_fn(|i| self.rgba[o + i] as f32 / 255.0)
        };
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
    }

    /// A sample as the shader sees it: colour in linear light for an sRGB
    /// image (the sampler decodes it), the stored values otherwise.
    pub fn shader_sample(&self, u: f32, v: f32) -> [f32; 4] {
        let t = self.sample(u, v);
        if self.srgb { [srgb_to_lin(t[0]), srgb_to_lin(t[1]), srgb_to_lin(t[2]), t[3]] } else { t }
    }

    /// Like [`Image::shader_sample`], using [`Image::sample_wrapped`].
    pub fn shader_sample_wrapped(&self, u: f32, v: f32, wrap_u: bool, wrap_v: bool) -> [f32; 4] {
        let t = self.sample_wrapped(u, v, wrap_u, wrap_v);
        if self.srgb { [srgb_to_lin(t[0]), srgb_to_lin(t[1]), srgb_to_lin(t[2]), t[3]] } else { t }
    }
}

/// What [`bake`] left out.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Skipped {
    /// Layers whose decal texture is in no store.
    pub missing: usize,
    /// Head makeup layers ([`Layer::is_makeup`]) baked with no skin tone
    /// to start from.
    pub makeup: usize,
    /// Mask decals ([`Image::is_mask`]) on a layer with no ink that is not
    /// itself a mask ([`MASK`]): skipped as a safety guard (the baker has no
    /// runtime colour override for uninked layers).
    pub uncoloured_masks: usize,
}

/// Bake layers, in order, into a part's colour texture (sRGB RGBA8; its
/// alpha is kept). `decal` gives a layer's diffuse decal texture (slot 0);
/// `skin_tone` is the ped's skin tone word ([`Catalogue::skin_tone_word`]),
/// which head makeup starts from; `space` places the texture's UV in the
/// decoration space ([`Space`]). Makeup with no skin tone, uncoloured
/// masks and layers whose decal is missing are left out and counted.
/// Layer flag: the layer is a mask on the layer before it in its record
/// (`PS_BakeDecorations`: after drawing a layer's coverage, the shader looks
/// at the next layer; if it has this bit, its decal's alpha `a` at its own
/// UV scales the coverage by `1 - (1 - a) x opacity`, and the loop goes on
/// after it, so a mask is never drawn itself).
pub const MASK: u32 = 0x4;
/// Layer flag: wrap U (`D3D12_TEXTURE_ADDRESS_MODE_WRAP`) instead of
/// transparent-black `BORDER` sampling on diffuse/mask decals. Together with
/// [`MASK`] and [`WRAP_V`] (`0x1c`), this forms a tiling mask layer.
pub const WRAP_U: u32 = 0x8;
/// Layer flag: wrap V (`D3D12_TEXTURE_ADDRESS_MODE_WRAP`) instead of
/// transparent-black `BORDER` sampling on diffuse/mask decals.
pub const WRAP_V: u32 = 0x10;
/// Layer flag: shift decal U by `±m00` and V by `±m11` when that lands
/// inside `0..1`, keeping a decal continuous across a `0/1` UV wrap seam.
pub const SEAM_WRAP: u32 = 0x20;
/// Layer flag (`ped_standard_muv` runtime overlay / garment prints): linear
/// normal lerp flag paired with [`CONST_NORMAL`] to flatten underlying fabric
/// weave under smooth vinyl/screenprint decals.
pub const NORMAL_LERP: u32 = 0x0000_0200;
/// Layer flag (`ped_standard_muv` runtime overlay / garment prints): skip
/// diffuse albedo blend (apply normal + spec/roughness only; resets skin
/// cavity toward `0.494118` when coverage `w > 0.1`).
pub const SKIP_ALBEDO: u32 = 0x0000_1000;
/// Layer flag (`ped_standard_muv` runtime overlay / garment prints): replace
/// base normal (`lerp(base_N, overlay_N, w)`) instead of additive/RNM detail
/// normal blending.
pub const NORMAL_REPLACE: u32 = 0x0000_8000;
/// Layer flag: skip diffuse texture sampling and use [`Layer::const_diffuse`]
/// (`10c4c2d8[0]`, sRGB `0xAABBGGRR`) directly.
pub const CONST_DIFFUSE: u32 = 0x0010_0000;
/// Layer flag (`PS_BakeDecorations` `SV_Target1`): skip normal decal texture
/// sampling (`textures[1]`) and use `const_extra[0]` (`10c4c2d8[1]`, linear
/// `0xAABBGGRR`) directly.
pub const CONST_NORMAL: u32 = 0x0020_0000;
/// Layer flag (`PS_BakeDecorations` `SV_Target2` + `SV_Target3`): skip spec
/// decal texture sampling (`textures[2]`) and use `const_extra[1]`
/// (`10c4c2d8[2]`, linear `0xAABBGGRR`) directly.
pub const CONST_SPEC: u32 = 0x0040_0000;
/// Layer flag (`PS_BakeDecorations` `SV_Target4`): skip `speculartex2` decal
/// texture sampling (`textures[4]`) and use `const_extra[3]` (`10c4c2d8[4]`,
/// linear `0xAABBGGRR`) directly.
pub const CONST_SPEC2: u32 = 0x0100_0000;
/// Layer flag: stochastic screen-door alpha dither against
/// `fract(127507 * cos(23.1407 * du + 2.66514 * dv))`.
pub const STOCHASTIC_DITHER: u32 = 0x2000_0000;
/// Shader-record flag ORed in by the CPU baker when a layer carries its own
/// 3D projection mesh (`layer + 0x00 != 0`; none in retail data): skips the
/// 3x3 projective UV matrix multiply in `PS_BakeDecorations`.
pub const SKIP_UV_TRANSFORM: u32 = 0x4000_0000;
/// Mask flag: the mask's alpha is inverted (`1 - a`): it cuts out.
pub const MASK_INVERTED: u32 = 0x8000_0000;

/// A record's layers as the bake shader draws them: each layer with the
/// mask that follows it, mask layers left out. A mask that opens a record
/// has no layer before it and is drawn as a layer.
pub fn masked(layers: &[Layer]) -> Vec<(&Layer, Option<&Layer>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < layers.len() {
        let mask = layers.get(i + 1).filter(|m| m.masks_previous());
        out.push((&layers[i], mask));
        i += 1 + mask.is_some() as usize;
    }
    out
}

impl Layer {
    /// A mask on the layer before it ([`MASK`]).
    pub fn masks_previous(&self) -> bool {
        self.flags & MASK != 0
    }

    /// How much of the masked layer shows at record-space UV `(u, v)`:
    /// `1 - (1 - a) x opacity`, `a` the mask decal's alpha there (wrapping
    /// on axes with [`WRAP_U`] / [`WRAP_V`], else transparent-black border
    /// outside `0..1`; inverted with [`MASK_INVERTED`]).
    pub fn mask_factor(&self, t: &Image, u: f32, v: f32) -> f32 {
        let (du, dv) = if self.flags & SKIP_UV_TRANSFORM != 0 {
            (u, v)
        } else {
            let Some(uv) = decal_uv(&self.uv, u, v) else { return 1.0 };
            uv
        };
        let mut a = t.shader_sample_wrapped(du, dv, self.flags & WRAP_U != 0, self.flags & WRAP_V != 0)[3];
        if self.flags & MASK_INVERTED != 0 {
            a = 1.0 - a;
        }
        1.0 - (1.0 - a) * self.opacity
    }

    /// A whole sheet: neither the layer nor its record moves it, so it
    /// covers the part's texture as laid out. A character's own tattoo
    /// sheet on the upper body is one; it spans both sides of the second UV
    /// set (its edges meet across the mesh's seams there, and not when it
    /// is read through UV0, the fourth set or on one side).
    pub fn is_sheet(&self) -> bool {
        self.uv == identity() && self.zone == identity()
    }
}

/// Region flag (shader record +0x50): a record with a layer that has it
/// draws every layer limited to the part's mesh coverage, from a mask the
/// bake renders first by drawing the part's own mesh into it.
pub const REGION_MASK: u32 = 0x2;
/// Region flag: a record with a layer that has it (and none with
/// [`REGION_MASK`]) scales every layer by one vertex colour channel, picked
/// by the layer's mode ([`Layer::mode`]): 0-3 are `_COLOR0` rgba, 4-7
/// `_COLOR1` rgba, 8 and up none.
pub const REGION_VERTEX: u32 = 0x40;

/// How the bake caps a record's coverage. The game's job builder
/// (one job per record) copies each PSO layer's flags into its shader
/// record at +0x50 and its mode at +0x54; the draw makes one pass per mode
/// and hands it to the bake mesh shader (`MSNC_VS_BakeDecorations`, cbuffer
/// +112), which scans every layer of the record once per draw: any layer
/// with [`REGION_MASK`] picks the mask test, else any with
/// [`REGION_VERTEX`] the vertex channel. The shader writes the result as
/// TEXCOORD1.z, and the pixel shader starts a layer's coverage at
/// `min(opacity, z)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Region {
    /// [`REGION_MASK`]: z = 1 at a vertex whose four mask texels
    /// `(x-1, y-1), (x-1, y), (x, y+1), (x+1, y+1)` all lie on the mesh, else 0.
    Mask,
    /// [`REGION_VERTEX`]: z = the vertex's colour channel / 255 (8-bit
    /// unorm, channels in stored order).
    Vertex,
}

impl Region {
    /// The cap a record's layers get, if any.
    pub fn of(layers: &[Layer]) -> Option<Region> {
        if layers.iter().any(|l| l.flags & REGION_MASK != 0) {
            Some(Region::Mask)
        } else if layers.iter().any(|l| l.flags & REGION_VERTEX != 0) {
            Some(Region::Vertex)
        } else {
            None
        }
    }
}

/// A triangle corner of the part being baked: where it lies in the baked
/// texture (0..1, in the texture's own layout) and its two vertex colour
/// streams (`_COLOR0` rgba then `_COLOR1` rgba, as stored).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corner {
    pub at: [f32; 2],
    pub colours: [u8; 8],
}

/// Texels whose centres a triangle covers, with the barycentric weights.
fn raster(w: usize, h: usize, t: &[Corner; 3], mut f: impl FnMut(usize, [f32; 3])) {
    let p: [[f32; 2]; 3] = std::array::from_fn(|k| [t[k].at[0] * w as f32, t[k].at[1] * h as f32]);
    let d = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
    if d.abs() < 1e-12 {
        return;
    }
    let lo = |i: usize| p.iter().map(|q| q[i]).fold(f32::MAX, f32::min);
    let hi = |i: usize| p.iter().map(|q| q[i]).fold(f32::MIN, f32::max);
    let (x0, x1) = ((lo(0) - 0.5).floor().max(0.0) as usize, ((hi(0) - 0.5).ceil().max(0.0) as usize).min(w.saturating_sub(1)));
    let (y0, y1) = ((lo(1) - 0.5).floor().max(0.0) as usize, ((hi(1) - 0.5).ceil().max(0.0) as usize).min(h.saturating_sub(1)));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
            let b1 = ((cx - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (cy - p[0][1])) / d;
            let b2 = ((p[1][0] - p[0][0]) * (cy - p[0][1]) - (cx - p[0][0]) * (p[1][1] - p[0][1])) / d;
            let b0 = 1.0 - b1 - b2;
            if b0 >= -1e-5 && b1 >= -1e-5 && b2 >= -1e-5 {
                f(y * w + x, [b0, b1, b2]);
            }
        }
    }
}

/// The per-texel cap ([`Region`]) of a mode's layers over a `w` x `h`
/// baked texture, 0..255: each vertex's value interpolated over the part's
/// triangles. Texels no triangle covers (the gutters, which the game fills
/// afterwards by dilating) take the value of the nearest covered texel.
pub fn region_cap(w: usize, h: usize, tris: &[[Corner; 3]], region: Region, mode: u32) -> Vec<u8> {
    let mut covered = vec![false; w * h];
    if region == Region::Mask {
        for t in tris {
            raster(w, h, t, |i, _| covered[i] = true);
        }
    }
    let on = |x: i64, y: i64| x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && covered[y as usize * w + x as usize];
    let value = |c: &Corner| -> f32 {
        match region {
            Region::Vertex => c.colours.get(mode as usize).map_or(1.0, |&b| b as f32 / 255.0),
            Region::Mask => {
                let (x, y) = ((c.at[0] * w as f32).floor() as i64, (c.at[1] * h as f32).floor() as i64);
                (on(x - 1, y - 1) && on(x - 1, y) && on(x, y + 1) && on(x + 1, y + 1)) as u8 as f32
            }
        }
    };
    let mut cap = vec![0.0f32; w * h];
    let mut hit = vec![false; w * h];
    for t in tris {
        let z = [value(&t[0]), value(&t[1]), value(&t[2])];
        raster(w, h, t, |i, b| {
            cap[i] = (b[0] * z[0] + b[1] * z[1] + b[2] * z[2]).clamp(0.0, 1.0);
            hit[i] = true;
        });
    }
    // gutters: grow the covered values outwards, then 1 where none reached
    for _ in 0..16 {
        let (was, prev) = (hit.clone(), cap.clone());
        let mut grew = false;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if was[i] {
                    continue;
                }
                let (mut sum, mut n) = (0.0, 0);
                for (a, b) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
                    if a < w && b < h && was[b * w + a] {
                        sum += prev[b * w + a];
                        n += 1;
                    }
                }
                if n > 0 {
                    cap[i] = sum / n as f32;
                    hit[i] = true;
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }
    cap.iter().zip(&hit).map(|(&c, &h)| if h { (c * 255.0).round() as u8 } else { 255 }).collect()
}

pub fn bake(skin: &mut Image, layers: &[(&Layer, Option<&Layer>)], decal: &dyn Fn(u64) -> Option<std::sync::Arc<Image>>, skin_tone: Option<u32>, space: Space) -> Skipped {
    bake_capped(skin, layers, &[], decal, skin_tone, space)
}

/// A layer's UV per texel of a baked texture, from a projection mesh
/// (see the module notes): each triangle drawn at its corners' UV in the
/// record's set and carrying the layer's set. `None` where no triangle
/// covers the texel.
#[derive(Debug, Clone)]
pub struct UvMap {
    pub w: usize,
    pub h: usize,
    pub uv: Vec<Option<[f32; 2]>>,
}

impl UvMap {
    /// `tris`: per corner (UV in the record's set, UV in the layer's set).
    pub fn new(w: usize, h: usize, tris: &[[([f32; 2], [f32; 2]); 3]]) -> UvMap {
        let mut uv = vec![None; w * h];
        for t in tris {
            let corners: [Corner; 3] = std::array::from_fn(|k| Corner { at: t[k].0, colours: [0; 8] });
            raster(w, h, &corners, |i, b| {
                uv[i] = Some(std::array::from_fn(|c| b[0] * t[0].1[c] + b[1] * t[1].1[c] + b[2] * t[2].1[c]));
            });
        }
        UvMap { w, h, uv }
    }

    /// Build a `TEXCOORD_3 -> TEXCOORD_1` lookup map for `Space::BodyUpper`
    /// meshes. Each triangle corner carries `(uv0, uv3, uv1)`.
    ///
    /// - Uses the same 2-pass `is_unsplit_waist` priority as [`uv_layout_to`]
    ///   so split-mapped arm/hand triangles always win over the hidden pelvic
    ///   waistline strip.
    /// - Skips triangles whose `UV1` projection is collapsed (`area1 < 1e-7`
    ///   or `area1 < 0.05 * area3`, e.g. fingernails and inner fingertips) and
    ///   clears their `UV3` texels to `None` so neither waist strips nor
    ///   nearby hand tattoos can bleed onto fingernails.
    pub fn new_body_upper_uv3_to_uv1(w: usize, h: usize, tris: &[[([f32; 2], [f32; 2], [f32; 2]); 3]]) -> UvMap {
        let mut uv = vec![None; w * h];
        let area2d = |p: [[f32; 2]; 3]| -> f32 {
            0.5 * ((p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1])).abs()
        };
        for want_unsplit in [true, false] {
            for t in tris {
                let pair03 = [(t[0].0, t[0].1), (t[1].0, t[1].1), (t[2].0, t[2].1)];
                if is_unsplit_waist_tri(&pair03) != want_unsplit {
                    continue;
                }
                let area3 = area2d([t[0].1, t[1].1, t[2].1]);
                let area1 = area2d([t[0].2, t[1].2, t[2].2]);
                let collapsed = area1 < 1e-7 || area1 < 0.05 * area3;
                let corners: [Corner; 3] = std::array::from_fn(|k| Corner { at: t[k].1, colours: [0; 8] });
                if collapsed {
                    if !want_unsplit {
                        raster(w, h, &corners, |i, _| uv[i] = None);
                    }
                    continue;
                }
                raster(w, h, &corners, |i, b| {
                    uv[i] = Some(std::array::from_fn(|c| b[0] * t[0].2[c] + b[1] * t[1].2[c] + b[2] * t[2].2[c]));
                });
            }
        }
        UvMap { w, h, uv }
    }

    /// Compose `self` (`A -> B`) with `next` (`B -> C`) to produce an `A -> C`
    /// map at `self`'s resolution (e.g. `UV3 -> UV1` composed with a
    /// projection mesh's `UV1 -> carry` map). Uses seam-safe bilinear
    /// interpolation in `next` when all four neighbours are valid and
    /// continuous, falling back to the nearest valid neighbour across UV seams.
    pub fn compose(&self, next: &UvMap) -> UvMap {
        if self.w == 0 || self.h == 0 || next.w == 0 || next.h == 0 {
            return UvMap { w: self.w, h: self.h, uv: vec![None; self.w * self.h] };
        }
        let (nw, nh) = (next.w, next.h);
        let at = |x: isize, y: isize| -> Option<[f32; 2]> {
            let cx = x.clamp(0, nw as isize - 1) as usize;
            let cy = y.clamp(0, nh as isize - 1) as usize;
            next.uv[cy * nw + cx]
        };
        let uv: Vec<Option<[f32; 2]>> = self
            .uv
            .par_iter()
            .map(|entry| {
                let [u, v] = (*entry)?;
                if !u.is_finite() || !v.is_finite() {
                    return None;
                }
                let fx = u * nw as f32 - 0.5;
                let fy = v * nh as f32 - 0.5;
                let x0 = fx.floor() as isize;
                let y0 = fy.floor() as isize;
                let tx = (fx - x0 as f32).clamp(0.0, 1.0);
                let ty = (fy - y0 as f32).clamp(0.0, 1.0);
                let (c00, c10, c01, c11) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
                if let (Some(p00), Some(p10), Some(p01), Some(p11)) = (c00, c10, c01, c11) {
                    let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.08 && (a[1] - b[1]).abs() < 0.08;
                    if close(p00, p10) && close(p00, p01) && close(p00, p11) {
                        return Some(std::array::from_fn(|k| {
                            let top = p00[k] * (1.0 - tx) + p10[k] * tx;
                            let bot = p01[k] * (1.0 - tx) + p11[k] * tx;
                            top * (1.0 - ty) + bot * ty
                        }));
                    }
                }
                let nx = (u * nw as f32).floor() as isize;
                let ny = (v * nh as f32).floor() as isize;
                at(nx, ny).or(c00).or(c10).or(c01).or(c11)
            })
            .collect();
        UvMap { w: self.w, h: self.h, uv }
    }

    /// Dilate mapped UVs up to `radius` texels into uncovered UV gutters
    /// (texels not covered by any triangle of `occupied_tris`), so bilinear
    /// filtering and mipmaps across UV seams (such as the head/torso neck seam
    /// and back-of-neck center seam) do not sample unpainted skin. Covered
    /// texels that belong to triangles outside the carried UV set are never
    /// overwritten.
    pub fn dilate_gutters(&mut self, occupied_tris: &[[[f32; 2]; 3]], radius: usize) {
        if radius == 0 || self.w == 0 || self.h == 0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let mut occupied: Vec<bool> = self.uv.iter().map(Option::is_some).collect();
        for t in occupied_tris {
            let corners: [Corner; 3] = std::array::from_fn(|k| Corner { at: t[k], colours: [0; 8] });
            raster(w, h, &corners, |i, _| occupied[i] = true);
        }
        let mut frontier: Vec<usize> = self.uv.iter().enumerate().filter_map(|(i, v)| v.map(|_| i)).collect();
        for _ in 0..radius {
            let mut next = Vec::new();
            for i in frontier {
                let Some(val) = self.uv[i] else { continue };
                let (x, y) = (i % w, i / w);
                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx < w && ny < h {
                        let j = ny * w + nx;
                        if !occupied[j] {
                            occupied[j] = true;
                            self.uv[j] = Some(val);
                            next.push(j);
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
    }
}

/// [`bake`] with a per-texel coverage cap for each layer (`caps[i]` for
/// `layers[i]`, from [`region_cap`] at the skin's size; a missing entry or
/// `None` is no cap).
pub fn bake_capped(skin: &mut Image, layers: &[(&Layer, Option<&Layer>)], caps: &[Option<&[u8]>], decal: &dyn Fn(u64) -> Option<std::sync::Arc<Image>>, skin_tone: Option<u32>, space: Space) -> Skipped {
    bake_mapped(skin, layers, caps, &[], decal, skin_tone, space)
}

/// Where a layer's UV comes from at a texel of the baked texture.
#[derive(Debug, Clone, Copy, Default)]
pub enum LayerUv<'a> {
    /// The texel placed in the bake's [`Space`], times the record matrix.
    #[default]
    Space,
    /// The texture's own layout times the record matrix (a record baked on
    /// its projection mesh, layer on the record's set).
    Own,
    /// The texture's own layout times the record matrix only decides
    /// whether the texel is in the record's square; the UV is the map's (a
    /// layer on another set than its record's). Must be at the skin's size.
    Map(&'a UvMap),
    /// The texel's UV in the record's own UV set (e.g. a garment's
    /// `TEXCOORD_1` mapped onto its `TEXCOORD_0` fabric texture, or an upper
    /// body's `TEXCOORD_1` mapped onto its `TEXCOORD_3` skin layout), which is
    /// then transformed by the record matrix (`zone`) and layer matrix. Must
    /// be at the skin's size.
    MappedRecord(&'a UvMap),
    /// Like [`LayerUv::Space`], but reads the texel's UV from `map` (e.g.
    /// `UV3 -> UV1` for non-projected upper-body decorations baked onto
    /// `TEXCOORD_3`) before applying `layer_space.place` and `zone_uv`. Must
    /// be at the skin's size.
    MappedSpace(&'a UvMap),
    /// Like [`LayerUv::Map`], but reads the record-square UV from `record`
    /// (e.g. `UV3 -> UV1`) for `zone_uv` and reads the decal UV from `layer`
    /// (e.g. composed `UV3 -> UV1 -> carry`) for clip/fold/transform. Both
    /// maps must be at the skin's size.
    MappedPair { record: &'a UvMap, layer: &'a UvMap },
}

/// [`bake_capped`] with each layer's UV source (`uvs[i]` for `layers[i]`;
/// a missing entry is [`LayerUv::Space`]).
pub fn bake_mapped(skin: &mut Image, layers: &[(&Layer, Option<&Layer>)], caps: &[Option<&[u8]>], uvs: &[LayerUv], decal: &dyn Fn(u64) -> Option<std::sync::Arc<Image>>, skin_tone: Option<u32>, space: Space) -> Skipped {
    bake_mapped_with_overlay(skin, None, layers, caps, uvs, decal, skin_tone, space)
}

/// Target layout for baking `SV_Target2` (spec / roughness / metallic decals
/// and [`CONST_SPEC`] overrides).
pub enum SpecTarget<'a> {
    /// Skin / head `speculartex` (R = translucency, G = roughness, B = occlusion).
    SkinSpec(&'a mut Image),
    /// Garment glTF `metallicRoughnessTexture` (G = roughness from RT2.G,
    /// B = metallic from RT2.R).
    GltfMetallicRoughness(&'a mut Image),
}

/// Optional auxiliary PBR targets updated alongside diffuse during
/// [`bake_pbr_mapped`]. Targets may have any resolution; each is rasterised at
/// its own size while sharing the layer's exact UV transform and coverage.
#[derive(Default)]
pub struct PbrTargets<'a> {
    /// Standalone sRGB straight-alpha RGBA8 decal overlay (same size as `skin`).
    pub overlay: Option<&'a mut [u8]>,
    /// Tangent-space normal map (`SV_Target1`, DirectX +Y down).
    pub normal: Option<&'a mut Image>,
    /// Spec / roughness / metallic map (`SV_Target2`).
    pub spec: Option<SpecTarget<'a>>,
    /// Secondary detail / region-ID map (`SV_Target4` / `speculartex2`: R = detail
    /// strength, G = discrete detail-atlas region ID, B = auxiliary).
    pub spec2: Option<&'a mut Image>,
}

/// Summary of a [`bake_pbr_mapped`] pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PbrStats {
    pub skipped: Skipped,
    /// Layers that contributed a normal decal or non-zero [`CONST_NORMAL`].
    pub normal_layers: usize,
    /// Layers that contributed a spec/roughness decal or non-zero [`CONST_SPEC`].
    pub spec_layers: usize,
    /// Layers that contributed a `speculartex2` (`SV_Target4`) decal or non-zero [`CONST_SPEC2`].
    pub spec2_layers: usize,
}

/// Orthonormal 2x2 tangent-space rotation/reflection mapping decal tangent
/// `(nx, ny)` back to part tangent `(nx', ny')` for the layer's UV transform
/// (`zone`, `fold`, and `uv`). Each Jacobian row is unit-normalised so decal
/// scaling does not distort normal slopes.
fn normal_uv_rot(l: &Layer, u: f32, v: f32) -> [[f32; 2]; 2] {
    let su = if l.flags & 0x400 != 0 && u > 0.5 { -1.0 } else { 1.0 };
    let sv = if l.flags & 0x800 != 0 && v > 0.5 { -1.0 } else { 1.0 };
    let z = l.zone;
    let m = if l.flags & SKIP_UV_TRANSFORM != 0 { identity() } else { l.uv };
    // J = M_2x2 * diag(su, sv) * Z_2x2 (row-vector convention: [u v 1] * Z * fold * M)
    let j00 = z[0][0] * su * m[0][0] + z[0][1] * sv * m[1][0]; // d(du)/du_part
    let j01 = z[1][0] * su * m[0][0] + z[1][1] * sv * m[1][0]; // d(du)/dv_part
    let j10 = z[0][0] * su * m[0][1] + z[0][1] * sv * m[1][1]; // d(dv)/du_part
    let j11 = z[1][0] * su * m[0][1] + z[1][1] * sv * m[1][1]; // d(dv)/dv_part
    let norm2 = |a: f32, b: f32, fallback: [f32; 2]| {
        let len = (a * a + b * b).sqrt();
        if len > 1e-6 { [a / len, b / len] } else { fallback }
    };
    let r0 = norm2(j00, j01, [1.0, 0.0]);
    let r1 = norm2(j10, j11, [0.0, 1.0]);
    // Transpose maps decal gradient (nx, ny) -> part gradient (nx', ny')
    [[r0[0], r1[0]], [r0[1], r1[1]]]
}

/// Blend a tangent-space decal normal onto `dst` (`[r, g, b]` in `0..=255`),
/// weighted by `w` (`0..=1`), matching `PS_BakeDecorations` (`SV_Target1`)
/// Reoriented Normal Mapping (RNM) or `ped_standard_muv` linear replace
/// (`replace == true`, used for [`NORMAL_REPLACE`] and flat [`CONST_NORMAL`] +
/// [`NORMAL_LERP`] layers).
pub fn blend_normal_rnm(dst: [u8; 3], src_nx: f32, src_ny: f32, src_b: f32, w: f32, replace: bool) -> [u8; 3] {
    if w <= 0.0 {
        return dst;
    }
    let out = if replace {
        let mut bx = dst[0] as f32 / 255.0 * 2.0 - 1.0;
        let mut by = dst[1] as f32 / 255.0 * 2.0 - 1.0;
        let mut bz = if dst[2] == 0 {
            (1.0 - bx * bx - by * by).max(0.0).sqrt()
        } else {
            dst[2] as f32 / 255.0 * 2.0 - 1.0
        };
        let bl = (bx * bx + by * by + bz * bz).sqrt();
        if bl > 1e-6 {
            bx /= bl;
            by /= bl;
            bz /= bl;
        } else {
            bx = 0.0;
            by = 0.0;
            bz = 1.0;
        }
        let sz = (1.0 - src_nx * src_nx - src_ny * src_ny).max(0.0).sqrt();
        let ox = bx + (src_nx - bx) * w;
        let oy = by + (src_ny - by) * w;
        let oz = bz + (sz - bz) * w;
        let ol = (ox * ox + oy * oy + oz * oz).sqrt().max(1e-6);
        [ox / ol, oy / ol, oz / ol]
    } else {
        // Retail PS_BakeDecorations RNM:
        // t = (dst.r*2-1, dst.g*2-1, dst.b*2)
        // u = (-nx*w, -ny*w, lerp(1, b*2-1, w))
        // d = dot(t, u)
        // out = normalize((d/t.z)*t.x + nx*w, (d/t.z)*t.y + ny*w, d - u.z)
        let tx = dst[0] as f32 / 255.0 * 2.0 - 1.0;
        let ty = dst[1] as f32 / 255.0 * 2.0 - 1.0;
        let tz = if dst[2] == 0 {
            (1.0 - tx * tx - ty * ty).max(0.0).sqrt() + 1.0
        } else {
            (dst[2] as f32 / 255.0 * 2.0).max(1e-5)
        };
        let ux = -src_nx * w;
        let uy = -src_ny * w;
        let uz = 1.0 + (src_b * 2.0 - 2.0) * w;
        let d = tx * ux + ty * uy + tz * uz;
        let ox = (d / tz) * tx + src_nx * w;
        let oy = (d / tz) * ty + src_ny * w;
        let oz = d - uz;
        let ol = (ox * ox + oy * oy + oz * oz).sqrt().max(1e-6);
        [ox / ol, oy / ol, oz / ol]
    };
    [
        ((out[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((out[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((out[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[derive(Clone, Copy)]
struct SampledPixel {
    u: f32,
    v: f32,
    du: f32,
    dv: f32,
    c: [f32; 3],
    k: f32,
}

/// Like [`bake_mapped`], optionally also compositing all painted decoration
/// pixels onto a standalone RGBA8 `overlay` buffer (same `w * h * 4` layout,
/// sRGB straight alpha, transparent where unpainted).
#[allow(clippy::too_many_arguments)]
pub fn bake_mapped_with_overlay(
    skin: &mut Image,
    overlay: Option<&mut [u8]>,
    layers: &[(&Layer, Option<&Layer>)],
    caps: &[Option<&[u8]>],
    uvs: &[LayerUv],
    decal: &dyn Fn(u64) -> Option<std::sync::Arc<Image>>,
    skin_tone: Option<u32>,
    space: Space,
) -> Skipped {
    bake_pbr_mapped(skin, PbrTargets { overlay, ..Default::default() }, layers, caps, uvs, decal, skin_tone, space).skipped
}

/// Multi-target PBR decoration baker matching `PS_BakeDecorations`: composites
/// diffuse (`skin` + optional `overlay`) along with normal (`SV_Target1`, RNM
/// or replace), spec/roughness/metallic (`SV_Target2`, linear lerp), and
/// `speculartex2` detail-strength / discrete region ID (`SV_Target4`, linear
/// lerp on R/B and binary overwrite on G).
#[allow(clippy::too_many_arguments)]
pub fn bake_pbr_mapped(
    skin: &mut Image,
    mut targets: PbrTargets<'_>,
    layers: &[(&Layer, Option<&Layer>)],
    caps: &[Option<&[u8]>],
    uvs: &[LayerUv],
    decal: &dyn Fn(u64) -> Option<std::sync::Arc<Image>>,
    skin_tone: Option<u32>,
    space: Space,
) -> PbrStats {
    let _high_res_guard = crate::export::high_res_bake_guard(skin.w, skin.h);
    let mut stats = PbrStats::default();
    let (w, h) = (skin.w as usize, skin.h as usize);
    let mut ov = targets.overlay.take().filter(|o| o.len() == w * h * 4);
    // Reusable per-record straight-alpha sRGB buffer for records with
    // `skin_blend > 0.0` (skin tattoos). Matches the two-stage pipeline:
    // Stage 1 bakes each record onto an empty transparent canvas (so intra-
    // record blend modes like Screen never lighten the skin underneath);
    // Stage 2 composites onto linear skin with `lerp(1, skin_lin, skin_blend)`.
    let mut rec_buf: Vec<u8> = Vec::new();
    let mut active_rec: Option<(u32, f32)> = None;
    let flush_rec = |skin: &mut Image, ov: &mut Option<&mut [u8]>, rec_buf: &mut [u8], m: f32| {
        let m = m.clamp(0.0, 1.0);
        let one_minus_m = 1.0 - m;
        let composite_row = |row: &mut [u8], rrow: &[u8], mut ov_row: Option<&mut [u8]>| {
            for x in 0..w {
                let ra_u8 = rrow[4 * x + 3];
                if ra_u8 == 0 {
                    continue;
                }
                let a = ra_u8 as f32 / 255.0;
                let inv_a = 1.0 - a;
                let p = &mut row[4 * x..4 * x + 3];
                for i in 0..3 {
                    let s = srgb_to_lin(p[i] as f32 / 255.0);
                    let t = srgb_to_lin(rrow[4 * x + i] as f32 / 255.0);
                    let skin_mod = one_minus_m + m * s;
                    let ink = t * skin_mod;
                    p[i] = (lin_to_srgb(s * inv_a + ink * a) * 255.0).round() as u8;
                }
                if let Some(or) = ov_row.as_deref_mut() {
                    let op = &mut or[4 * x..4 * x + 4];
                    let da = op[3] as f32 / 255.0;
                    let oa = (a + da * inv_a).clamp(0.0, 1.0);
                    if oa > 1e-6 {
                        for i in 0..3 {
                            let t = srgb_to_lin(rrow[4 * x + i] as f32 / 255.0);
                            let d_lin = srgb_to_lin(op[i] as f32 / 255.0);
                            let out_lin = (t * a + d_lin * da * inv_a) / oa;
                            op[i] = (lin_to_srgb(out_lin) * 255.0).round() as u8;
                        }
                        op[3] = (oa * 255.0).round() as u8;
                    }
                }
            }
        };
        if let Some(ov_buf) = ov.as_deref_mut() {
            skin.rgba
                .par_chunks_mut(4 * w)
                .zip(rec_buf.par_chunks(4 * w))
                .zip(ov_buf.par_chunks_mut(4 * w))
                .for_each(|((row, rrow), or)| composite_row(row, rrow, Some(or)));
        } else {
            skin.rgba
                .par_chunks_mut(4 * w)
                .zip(rec_buf.par_chunks(4 * w))
                .for_each(|(row, rrow)| composite_row(row, rrow, None));
        }
        rec_buf.fill(0);
    };
    for (li, &(l, mask)) in layers.iter().enumerate() {
        let layer_skin_blend = l.skin_blend.clamp(0.0, 1.0);
        let want_rec = (layer_skin_blend > 0.0).then_some((l.record_name, layer_skin_blend));
        if let Some((cur_name, cur_m)) = active_rec {
            let same_rec = want_rec.is_some_and(|(n, m)| n == cur_name && m.to_bits() == cur_m.to_bits());
            if !same_rec {
                flush_rec(skin, &mut ov, &mut rec_buf, cur_m);
                active_rec = None;
            }
        }
        let cap = caps.get(li).copied().flatten().filter(|c| c.len() == w * h);
        let luv = uvs.get(li).copied().unwrap_or_default();
        match luv {
            LayerUv::Map(m) | LayerUv::MappedRecord(m) | LayerUv::MappedSpace(m) => {
                if m.w != w || m.h != h {
                    stats.skipped.missing += 1;
                    continue;
                }
            }
            LayerUv::MappedPair { record, layer } => {
                if record.w != w || record.h != h || layer.w != w || layer.h != h {
                    stats.skipped.missing += 1;
                    continue;
                }
            }
            LayerUv::Space | LayerUv::Own => {}
        }
        // a mask whose decal is missing leaves the layer whole
        let mask = mask.and_then(|m| Some((m, m.diffuse_texture().and_then(decal)?)));
        let made;
        let l = if l.is_makeup() {
            let Some(base) = skin_tone else {
                stats.skipped.makeup += 1;
                continue;
            };
            made = l.with_makeup(base);
            &made
        } else {
            l
        };
        let skip_albedo = l.flags & SKIP_ALBEDO != 0;
        let const_diff = l.flags & CONST_DIFFUSE != 0;
        let tex = if const_diff {
            None
        } else {
            match l.diffuse_texture().and_then(decal) {
                Some(t) => {
                    if !skip_albedo && !l.uses_ink() && t.is_mask() {
                        stats.skipped.uncoloured_masks += 1;
                        continue;
                    }
                    Some(t)
                }
                None if skip_albedo => None,
                None => {
                    stats.skipped.missing += 1;
                    continue;
                }
            }
        };
        let const_rgba = if const_diff {
            let c = l.const_diffuse_rgba();
            Some((saturate([c[0], c[1], c[2]], l.saturation), c[3]))
        } else if skip_albedo && tex.is_none() {
            // Normal/spec-only `SKIP_ALBEDO` layer with no diffuse coverage texture: full coverage inside clip/zone.
            Some(([0.0; 3], 1.0))
        } else {
            None
        };
        let (wrap_u, wrap_v) = (l.flags & WRAP_U != 0, l.flags & WRAP_V != 0);
        let dither = l.flags & STOCHASTIC_DITHER != 0;
        let skip_uv = l.flags & SKIP_UV_TRANSFORM != 0;
        let blend = l.blend();
        // a whole sheet (no transform) is drawn in the part's own layout:
        // on the upper body that is its second UV set, both sides (never
        // override `Space::Tiled2X`/`Space::Tiled2Y`, where both halves
        // represent `[0, 1]` UV0).
        let layer_space = if l.is_sheet() && space == Space::BodyUpper { Space::Part } else { space };

        // Evaluate layer UV + coverage at pixel `(x, y)` of any `(tw, th)` target,
        // mapping `cap` and `UvMap` from `(w, h)` when resolutions differ.
        let eval_at = |x: usize, y: usize, tw: usize, th: usize| -> Option<SampledPixel> {
            let tu = (x as f32 + 0.5) / tw as f32;
            let tv = (y as f32 + 0.5) / th as f32;
            let sx = if tw == w { x } else { ((tu * w as f32).floor() as usize).min(w.saturating_sub(1)) };
            let sy = if th == h { y } else { ((tv * h as f32).floor() as usize).min(h.saturating_sub(1)) };
            let (su, sv) = match luv {
                LayerUv::Space => layer_space.place(tu, tv),
                LayerUv::MappedSpace(m) => {
                    let [mu, mv] = m.uv[sy * w + sx]?;
                    layer_space.place(mu, mv)
                }
                LayerUv::MappedRecord(m) | LayerUv::MappedPair { record: m, .. } => {
                    let [mu, mv] = m.uv[sy * w + sx]?;
                    (mu, mv)
                }
                LayerUv::Own | LayerUv::Map(_) => (tu, tv),
            };
            let (u, v) = l.zone_uv(su, sv)?;
            let (u, v) = match luv {
                LayerUv::Map(m) | LayerUv::MappedPair { layer: m, .. } => {
                    let [mu, mv] = m.uv[sy * w + sx]?;
                    (mu, mv)
                }
                _ => (u, v),
            };
            if !inside_clip(&l.clip, u, v) {
                return None;
            }
            let (fu, fv) = l.fold(u, v);
            let (du, dv) = if skip_uv { (fu, fv) } else { decal_uv(&l.uv, fu, fv)? };
            let (du, dv) = l.seam_wrap(du, dv);
            let (c, decal_a) = if let Some(cr) = const_rgba {
                cr
            } else {
                if (!wrap_u && !(0.0..=1.0).contains(&du)) || (!wrap_v && !(0.0..=1.0).contains(&dv)) {
                    return None;
                }
                let t = tex.as_ref().unwrap().shader_sample_wrapped(du, dv, wrap_u, wrap_v);
                shade_raw(l, t)
            };
            let mut cov_scale = l.opacity;
            if let Some(cap) = cap {
                let z = cap[sy * w + sx] as f32 / 255.0;
                cov_scale = cov_scale.min(z);
            }
            if let Some((m, mt)) = &mask {
                cov_scale *= m.mask_factor(mt, u, v);
            }
            let mut k = (decal_a * cov_scale).clamp(0.0, 1.0);
            if k <= 0.0 {
                return None;
            }
            if dither {
                let hash = (127_507.0f32 * (23.1407 * du + 2.66514 * dv).cos()).rem_euclid(1.0);
                k = if k >= hash { decal_a } else { 0.0 };
                if k <= 0.0 {
                    return None;
                }
            }
            Some(SampledPixel { u, v, du, dv, c, k })
        };

        // Pass 1: diffuse + optional straight-alpha overlay at `(w, h)` (skipped when `SKIP_ALBEDO` is set).
        if !skip_albedo {
            if layer_skin_blend > 0.0 {
                if active_rec.is_none() {
                    if rec_buf.len() != w * h * 4 {
                        rec_buf.resize(w * h * 4, 0);
                    }
                    active_rec = Some((l.record_name, layer_skin_blend));
                }
                rec_buf.par_chunks_mut(4 * w).enumerate().for_each(|(y, rrow)| {
                    for x in 0..w {
                        let Some(sp) = eval_at(x, y, w, h) else { continue };
                        let rp = &mut rrow[4 * x..4 * x + 4];
                        let da = rp[3] as f32 / 255.0;
                        let k = sp.k;
                        if da <= 0.0 {
                            // Empty pixel on the per-record transparent buffer:
                            // the decoration blend pass bypasses Multiply/Screen/Overlay
                            // and writes straight ink color directly.
                            for i in 0..3 {
                                rp[i] = (lin_to_srgb(sp.c[i].clamp(0.0, 1.0)) * 255.0).round() as u8;
                            }
                            rp[3] = (k * 255.0).round() as u8;
                        } else {
                            let oa = (k + da * (1.0 - k)).clamp(0.0, 1.0);
                            if oa > 1e-6 {
                                let k_over = k * da;
                                let k_empty = k * (1.0 - da);
                                let d_keep = da * (1.0 - k);
                                for i in 0..3 {
                                    let src = sp.c[i].clamp(0.0, 1.0);
                                    let dst = srgb_to_lin(rp[i] as f32 / 255.0);
                                    let blended = blend.apply(dst, src);
                                    let out_lin = (blended * k_over + src * k_empty + dst * d_keep) / oa;
                                    rp[i] = (lin_to_srgb(out_lin) * 255.0).round() as u8;
                                }
                                rp[3] = (oa * 255.0).round() as u8;
                            }
                        }
                    }
                });
            } else {
                let paint_row = |y: usize, row: &mut [u8], mut ov_row: Option<&mut [u8]>| {
                    for x in 0..w {
                        let Some(sp) = eval_at(x, y, w, h) else { continue };
                        let p = &mut row[4 * x..4 * x + 3];
                        for i in 0..3 {
                            let s = srgb_to_lin(p[i] as f32 / 255.0);
                            let d = blend.apply(s, sp.c[i].clamp(0.0, 1.0));
                            p[i] = (lin_to_srgb(s + (d - s) * sp.k) * 255.0).round() as u8;
                        }
                        if let Some(or) = ov_row.as_deref_mut() {
                            let op = &mut or[4 * x..4 * x + 4];
                            let da = op[3] as f32 / 255.0;
                            let oa = (sp.k + da * (1.0 - sp.k)).clamp(0.0, 1.0);
                            if oa > 1e-6 {
                                for i in 0..3 {
                                    let d_lin = srgb_to_lin(op[i] as f32 / 255.0);
                                    let out_lin = (sp.c[i].clamp(0.0, 1.0) * sp.k + d_lin * da * (1.0 - sp.k)) / oa;
                                    op[i] = (lin_to_srgb(out_lin) * 255.0).round() as u8;
                                }
                                op[3] = (oa * 255.0).round() as u8;
                            }
                        }
                    }
                };
                if let Some(ov_buf) = ov.as_deref_mut() {
                    skin.rgba.par_chunks_mut(4 * w).zip(ov_buf.par_chunks_mut(4 * w)).enumerate().for_each(|(y, (row, or))| {
                        paint_row(y, row, Some(or));
                    });
                } else {
                    skin.rgba.par_chunks_mut(4 * w).enumerate().for_each(|(y, row)| {
                        paint_row(y, row, None);
                    });
                }
            }
        }

        // Pass 2: normal (`SV_Target1`) — RNM or replace at `normal`'s native size.
        if let Some(nrm_dst) = targets.normal.as_deref_mut() {
            let const_n = l.const_normal_word().map(|cw| cw.to_le_bytes().map(|b| b as f32 / 255.0));
            let nrm_tex = if l.flags & CONST_NORMAL != 0 { None } else { l.normal_texture().and_then(decal) };
            let replace = (l.flags & NORMAL_REPLACE != 0) || (const_n.is_some() && l.flags & NORMAL_LERP != 0);
            let is_const_identity = const_n.is_some_and(|c| !replace && (c[0] - 0.5).abs() < 0.01 && (c[1] - 0.5).abs() < 0.01 && c[2] > 0.99);
            if !is_const_identity && (const_n.is_some() || nrm_tex.is_some()) {
                stats.normal_layers += 1;
                let (nw, nh) = (nrm_dst.w as usize, nrm_dst.h as usize);
                nrm_dst.rgba.par_chunks_mut(4 * nw).enumerate().for_each(|(y, row)| {
                    for x in 0..nw {
                        let Some(sp) = eval_at(x, y, nw, nh) else { continue };
                        let (raw_nx, raw_ny, src_b) = if let Some(cn) = const_n {
                            (cn[0] * 2.0 - 1.0, cn[1] * 2.0 - 1.0, cn[2])
                        } else {
                            let s = nrm_tex.as_ref().unwrap().sample_wrapped(sp.du, sp.dv, wrap_u, wrap_v);
                            // PS_BakeDecorations samples RG only (`dmask:0x3`) and forces B = 1.0.
                            (s[0] * 2.0 - 1.0, s[1] * 2.0 - 1.0, 1.0)
                        };
                        let rot = normal_uv_rot(l, sp.u, sp.v);
                        let nx = rot[0][0] * raw_nx + rot[0][1] * raw_ny;
                        let ny = rot[1][0] * raw_nx + rot[1][1] * raw_ny;
                        let p = &mut row[4 * x..4 * x + 4];
                        let out = blend_normal_rnm([p[0], p[1], p[2]], nx, ny, src_b, sp.k, replace);
                        p[0] = out[0];
                        p[1] = out[1];
                        p[2] = out[2];
                        p[3] = 255;
                    }
                });
            }
        }

        // Pass 3: spec / roughness / metallic (`SV_Target2`) — linear alpha lerp.
        if let Some(spec_dst) = targets.spec.as_mut() {
            let const_s = l.const_spec_word().map(|cw| cw.to_le_bytes().map(|b| b as f32 / 255.0));
            let spec_tex = if l.flags & CONST_SPEC != 0 { None } else { l.spec_texture().and_then(decal) };
            if const_s.is_some() || spec_tex.is_some() {
                stats.spec_layers += 1;
                let (dst_img, is_gltf_mr) = match spec_dst {
                    SpecTarget::SkinSpec(im) => (&mut **im, false),
                    SpecTarget::GltfMetallicRoughness(im) => (&mut **im, true),
                };
                let (sw, sh) = (dst_img.w as usize, dst_img.h as usize);
                dst_img.rgba.par_chunks_mut(4 * sw).enumerate().for_each(|(y, row)| {
                    for x in 0..sw {
                        let Some(sp) = eval_at(x, y, sw, sh) else { continue };
                        let s = if let Some(cs) = const_s {
                            cs
                        } else {
                            spec_tex.as_ref().unwrap().sample_wrapped(sp.du, sp.dv, wrap_u, wrap_v)
                        };
                        let p = &mut row[4 * x..4 * x + 4];
                        let lerp_u8 = |dst_b: u8, src_f: f32, k: f32| -> u8 {
                            let d = dst_b as f32 / 255.0;
                            ((d + (src_f.clamp(0.0, 1.0) - d) * k) * 255.0).round() as u8
                        };
                        if is_gltf_mr {
                            // Garment RT2: R = metallic -> glTF B; G = roughness -> glTF G.
                            p[1] = lerp_u8(p[1], s[1], sp.k);
                            p[2] = lerp_u8(p[2], s[0], sp.k);
                            p[3] = 255;
                        } else {
                            // Skin/head speculartex: R = translucency, G = roughness, B = occlusion.
                            // Preserve dst.B on CONST_SPEC artist layers that leave B = 0,
                            // except `SKIP_ALBEDO` (`0x1000`) which resets cavity to 0.494118 (126/255) when w > 0.1.
                            p[0] = lerp_u8(p[0], s[0], sp.k);
                            p[1] = lerp_u8(p[1], s[1], sp.k);
                            if const_s.is_none() || s[2] > 0.0 {
                                p[2] = lerp_u8(p[2], s[2], sp.k);
                            } else if skip_albedo && sp.k > 0.1 {
                                p[2] = 126;
                            }
                            p[3] = 255;
                        }
                    }
                });
            }
        }

        // Pass 4: `speculartex2` (`SV_Target4`) — linear lerp on R & B, hard
        // binary overwrite on G (discrete detail-atlas region ID), A = 255.
        if let Some(s2_dst) = targets.spec2.as_deref_mut() {
            let const_s2 = l.const_spec2_word().map(|cw| cw.to_le_bytes().map(|b| b as f32 / 255.0));
            let s2_tex = if l.flags & CONST_SPEC2 != 0 { None } else { l.spec2_texture().and_then(decal) };
            if const_s2.is_some() || s2_tex.is_some() {
                stats.spec2_layers += 1;
                let (s2w, s2h) = (s2_dst.w as usize, s2_dst.h as usize);
                s2_dst.rgba.par_chunks_mut(4 * s2w).enumerate().for_each(|(y, row)| {
                    for x in 0..s2w {
                        let Some(sp) = eval_at(x, y, s2w, s2h) else { continue };
                        let s = if let Some(cs) = const_s2 {
                            cs
                        } else {
                            s2_tex.as_ref().unwrap().sample_wrapped(sp.du, sp.dv, wrap_u, wrap_v)
                        };
                        let p = &mut row[4 * x..4 * x + 4];
                        let lerp_u8 = |dst_b: u8, src_f: f32, k: f32| -> u8 {
                            let d = dst_b as f32 / 255.0;
                            ((d + (src_f.clamp(0.0, 1.0) - d) * k) * 255.0).round() as u8
                        };
                        p[0] = lerp_u8(p[0], s[0], sp.k);
                        p[1] = (s[1].clamp(0.0, 1.0) * 255.0).round() as u8;
                        p[2] = lerp_u8(p[2], s[2], sp.k);
                        p[3] = 255;
                    }
                });
            }
        }
    }
    if let Some((_, cur_m)) = active_rec.take() {
        flush_rec(skin, &mut ov, &mut rec_buf, cur_m);
    }
    stats
}

/// Whether a garment's `(UV0, record_UV)` triangles use a symmetric UDIM
/// `[-1, 0)` + `[0, 1]` split on `UV0.u` (e.g. `hatcapcasual_mr1_001`), where
/// left and right halves overlap under `REPEAT` wrapping unless unfolded onto a
/// `2W x H` double-wide canvas.
pub fn has_negative_u_udim(tris: &[[([f32; 2], [f32; 2]); 3]]) -> bool {
    let mut neg = 0usize;
    let mut pos = 0usize;
    let mut cross = 0usize;
    for tri in tris {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(uv0, _) in tri {
            if !uv0[0].is_finite() || uv0[0] < -1.05 || uv0[0] > 1.05 {
                return false;
            }
            lo = lo.min(uv0[0]);
            hi = hi.max(uv0[0]);
        }
        if lo < -0.02 && hi > 0.02 {
            cross += 1;
        } else if lo < -0.01 {
            neg += 1;
        } else if hi > 0.01 {
            pos += 1;
        }
    }
    neg > 0 && pos > 0 && cross == 0
}

/// Whether a garment's `(UV0, record_UV)` triangles use a symmetric UDIM
/// `[-1, 0)` + `[0, 1]` split on `UV0.v`, where inner and outer halves overlap
/// under `REPEAT` wrapping unless unfolded onto a `W x 2H` double-tall canvas.
pub fn has_negative_v_udim(tris: &[[([f32; 2], [f32; 2]); 3]]) -> bool {
    let mut neg = 0usize;
    let mut pos = 0usize;
    let mut cross = 0usize;
    for tri in tris {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(uv0, _) in tri {
            if !uv0[1].is_finite() || uv0[1] < -1.05 || uv0[1] > 1.05 {
                return false;
            }
            lo = lo.min(uv0[1]);
            hi = hi.max(uv0[1]);
        }
        if lo < -0.02 && hi > 0.02 {
            cross += 1;
        } else if lo < -0.01 {
            neg += 1;
        } else if hi > 0.01 {
            pos += 1;
        }
    }
    neg > 0 && pos > 0 && cross == 0
}

/// Remap a `[-1, 1]` UDIM `UV0.u` coordinate into `[0, 1]` on a `2W x H`
/// horizontally-tiled canvas (`[-1, 0) -> [0, 0.5)`, `[0, 1] -> [0.5, 1]`).
#[inline]
pub fn unfold_udim_u(u: f32) -> f32 {
    (u + 1.0) * 0.5
}

/// Remap a `[-1, 1]` UDIM `UV0.v` coordinate into `[0, 1]` on a `W x 2H`
/// vertically-tiled canvas (`[-1, 0) -> [0, 0.5)`, `[0, 1] -> [0.5, 1]`).
#[inline]
pub fn unfold_udim_v(v: f32) -> f32 {
    (v + 1.0) * 0.5
}

/// Tile an RGBA8 image horizontally to `2W x H` (two identical side-by-side
/// copies) so `[-1, 0)` and `[0, 1]` UDIM halves sample identical base pixels
/// while allowing asymmetric garment decals to bake onto each half separately.
pub fn tile_image_2x_wide(img: &Image) -> Image {
    let w = img.w as usize;
    let h = img.h as usize;
    let row_bytes = w * 4;
    let mut rgba = Vec::with_capacity(row_bytes * 2 * h);
    for y in 0..h {
        let row = &img.rgba[y * row_bytes..(y + 1) * row_bytes];
        rgba.extend_from_slice(row);
        rgba.extend_from_slice(row);
    }
    Image { w: img.w * 2, h: img.h, rgba, srgb: img.srgb }
}

/// Tile an RGBA8 image vertically to `W x 2H` (two identical stacked copies)
/// so `[-1, 0)` and `[0, 1]` vertical UDIM halves sample identical base pixels
/// while allowing asymmetric garment decals to bake onto each half separately.
pub fn tile_image_2x_tall(img: &Image) -> Image {
    let bytes = (img.w as usize) * (img.h as usize) * 4;
    let src = &img.rgba[..bytes.min(img.rgba.len())];
    let mut rgba = Vec::with_capacity(bytes * 2);
    rgba.extend_from_slice(src);
    rgba.extend_from_slice(src);
    Image { w: img.w, h: img.h * 2, rgba, srgb: img.srgb }
}

/// Tile an RGBA8 image into a `2W x 2H` 2x2 grid (four identical quadrant copies).
pub fn tile_image_2x_xy(img: &Image) -> Image {
    let wide = tile_image_2x_wide(img);
    tile_image_2x_tall(&wide)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer() -> Layer {
        let none = [0.0, f32::MAX, f32::MAX, f32::MAX];
        Layer { textures: vec![1], const_diffuse: 0, const_extra: [0; 4], colours: [0, 0, 0], clip: [none; 4], flags: 0, opacity: 1.0, saturation: 1.0, mode: 0, uv: identity(), p3: [[0.0; 4]; 3], zone: identity(), record_uv: 0, skin_blend: 0.0, record_name: 0 }
    }

    fn corner(u: f32, v: f32, colours: [u8; 8]) -> Corner {
        Corner { at: [u, v], colours }
    }

    #[test]
    fn a_set_name_stands_for_its_records() {
        let rec = |name, category| Decoration { name, category, layers: vec![], projection: 0 };
        let c = Catalogue { version: VERSION, source: String::new(), decorations: vec![rec(1, 0x3817_131d), rec(2, 0x378a_d10c), rec(3, 0x4492_5bfd)], skin_tones: vec![], sets: vec![(10, vec![1, 2, 99])], by_name: HashMap::new(), by_set: HashMap::new() }.indexed();
        assert_eq!(c.records(3).iter().map(|d| d.name).collect::<Vec<_>>(), vec![3]);
        // a set gives its members that are in the catalogue, the head one too
        assert_eq!(c.records(10).iter().map(|d| d.name).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(c.records(2).iter().map(|d| d.name).collect::<Vec<_>>(), vec![2]);
        assert!(c.records(42).is_empty());
    }

    #[test]
    fn a_uv_map_interpolates_the_layer_set_over_the_record_set() {
        // one triangle over the lower-left half, carrying a shifted copy
        let t = [([0.0, 0.0], [0.5, -0.5]), ([1.0, 0.0], [1.5, -0.5]), ([0.0, 1.0], [0.5, 0.5])];
        let m = UvMap::new(4, 4, &[t]);
        let at = |x: usize, y: usize| m.uv[y * 4 + x];
        let [u, v] = at(0, 0).unwrap();
        assert!((u - 0.625).abs() < 1e-5 && (v + 0.375).abs() < 1e-5);
        assert!(at(3, 3).is_none());
    }

    #[test]
    fn a_mapped_layer_reads_its_uv_from_the_map() {
        // the decal is opaque red on its left half only
        let mut rgba = vec![0u8; 2 * 4];
        rgba[..4].copy_from_slice(&[255, 0, 0, 255]);
        let red = std::sync::Arc::new(Image { w: 2, h: 1, rgba, srgb: true });
        let decal = move |_: u64| Some(red.clone());
        let l = layer();
        let bake_with = |luv: LayerUv, space: Space| {
            let mut skin = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 255, 0, 0, 0, 255], srgb: true };
            bake_mapped(&mut skin, &[(&l, None)], &[], &[luv], &decal, None, space);
            [skin.rgba[0], skin.rgba[4]]
        };
        // unmapped: the left texel is red, the right one not
        assert_eq!(bake_with(LayerUv::Space, Space::Part), [255, 0]);
        // the map sends the left texel to the right of the decal and the
        // right texel to its left; an unmapped texel takes nothing
        let swap = UvMap { w: 2, h: 1, uv: vec![Some([0.75, 0.5]), Some([0.25, 0.5])] };
        assert_eq!(bake_with(LayerUv::Map(&swap), Space::Part), [0, 255]);
        let none = UvMap { w: 2, h: 1, uv: vec![None, None] };
        assert_eq!(bake_with(LayerUv::Map(&none), Space::Part), [0, 0]);
        // upper body space doubles u; the own layout does not. (Not a whole sheet, which is
        // always in the part's own layout: v is scaled about the middle.)
        let l2 = Layer { uv: [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, -0.5, 1.0]], ..layer() };
        let bake2 = |luv: LayerUv| {
            let mut skin = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 255, 0, 0, 0, 255], srgb: true };
            bake_mapped(&mut skin, &[(&l2, None)], &[], &[luv], &decal, None, Space::BodyUpper);
            [skin.rgba[0], skin.rgba[4]]
        };
        // doubled, the left texel reads the decal half-way between its red
        // and clear texels (filtered), not at the red one's centre
        let doubled = bake2(LayerUv::Space);
        assert!(doubled[0] > 0 && doubled[0] < 255 && doubled[1] == 0, "{doubled:?}");
        assert_eq!(bake2(LayerUv::Own), [255, 0]);
        // a map of another size leaves the layer out
        let small = UvMap { w: 1, h: 1, uv: vec![Some([0.25, 0.5])] };
        assert_eq!(bake_with(LayerUv::Map(&small), Space::Part), [0, 0]);
    }

    #[test]
    fn region_flags_pick_the_record_cap() {
        let mut a = layer();
        let mut b = layer();
        assert_eq!(Region::of(&[a.clone(), b.clone()]), None);
        b.flags = REGION_VERTEX;
        assert_eq!(Region::of(&[a.clone(), b.clone()]), Some(Region::Vertex));
        // the mask wins when both are in the record
        a.flags = REGION_MASK;
        assert_eq!(Region::of(&[a, b]), Some(Region::Mask));
    }

    #[test]
    fn a_vertex_cap_interpolates_the_modes_channel() {
        // one triangle over the whole 4 x 4 texture's lower-left half; channel
        // 2 (_COLOR0.b) is 0 at (0, 0) and 255 elsewhere, channel 4 255
        let t = [corner(0.0, 0.0, [0, 0, 0, 255, 255, 0, 0, 0]), corner(1.0, 0.0, [0, 0, 255, 255, 255, 0, 0, 0]), corner(0.0, 1.0, [0, 0, 255, 255, 255, 0, 0, 0])];
        let c = region_cap(4, 4, &[t], Region::Vertex, 2);
        // texel (0, 0) centre (0.125, 0.125): 1 - 0.75 of the way from the corner
        assert_eq!(c[0], (0.25f32 * 255.0).round() as u8);
        assert!(c[1] > c[0]);
        assert_eq!(region_cap(4, 4, &[t], Region::Vertex, 4), vec![255; 16]);
        // a mode past the eight channels has no cap
        assert_eq!(region_cap(4, 4, &[t], Region::Vertex, 9), vec![255; 16]);
        // a gutter texel (3, 3) takes its covered neighbours' value
        assert!(c[15] > 0);
    }

    #[test]
    fn a_mask_cap_is_one_where_the_mesh_covers_the_vertex() {
        let full = [corner(0.0, 0.0, [255; 8]), corner(1.0, 0.0, [255; 8]), corner(0.0, 1.0, [255; 8])];
        let other = [corner(1.0, 0.0, [255; 8]), corner(1.0, 1.0, [255; 8]), corner(0.0, 1.0, [255; 8])];
        // the whole square covered: the small triangle's vertices see four
        // covered texels each (texel (3, 3) lies in it)
        let small = [corner(0.4, 0.4, [255; 8]), corner(0.6, 0.4, [255; 8]), corner(0.4, 0.6, [255; 8])];
        let c = region_cap(8, 8, &[full, other, small], Region::Mask, 0);
        assert_eq!(c[3 * 8 + 3], 255);
        // a vertex at the texture's corner has texels off the texture: 0
        let c = region_cap(8, 8, &[full], Region::Mask, 0);
        assert_eq!(c[0], 0);
    }

    #[test]
    fn a_cap_lowers_the_opacity_only_below_it() {
        let mut l = layer();
        l.opacity = 0.5;
        let d = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255], srgb: true });
        let base = || Image { w: 2, h: 1, rgba: vec![255; 8], srgb: true };
        let cap = vec![255u8, 64];
        let mut skin = base();
        bake_capped(&mut skin, &[(&l, None)], &[Some(&cap)], &|_| Some(d.clone()), None, Space::Part);
        let mut plain = base();
        bake(&mut plain, &[(&l, None)], &|_| Some(d.clone()), None, Space::Part);
        // cap 1 >= opacity 0.5: as without a cap; cap 0.25 < 0.5: half the coverage
        assert_eq!(skin.rgba[..4], plain.rgba[..4]);
        assert!(skin.rgba[4] > plain.rgba[4]);
    }

    #[test]
    fn uv_is_a_row_vector_times_the_matrix() {
        // scale 2 and move by (-0.5, 0.25)
        let m = [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [-0.5, 0.25, 1.0]];
        assert_eq!(decal_uv(&m, 0.25, 0.5), Some((0.0, 1.25)));
        // the off-diagonal terms: u feeds v through m01, v feeds u through m10
        let m = [[1.0, 0.5, 0.0], [0.25, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let (du, dv) = decal_uv(&m, 0.4, 0.8).unwrap();
        assert!((du - 0.6).abs() < 1e-6 && (dv - 1.0).abs() < 1e-6);
        // projective: divided by w = m02 u + m12 v + m22
        let m = [[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(decal_uv(&m, 1.0, 0.5), Some((0.5, 0.25)));
    }

    #[test]
    fn record_matrix_maps_into_its_square_first() {
        let mut l = layer();
        assert_eq!(l.zone_uv(1.5, -0.25), Some((1.5, -0.25)));
        // scale 4 in u, 2 in v, then move u by -0.25: part u 0.0625..0.3125
        // is the record's 0..1
        l.zone = [[4.0, 0.0, 0.0], [0.0, 2.0, 0.0], [-0.25, 0.0, 1.0]];
        assert_eq!(l.zone_uv(0.125, 0.25), Some((0.25, 0.5)));
        assert_eq!(l.zone_uv(0.5, 0.25), None);
        assert_eq!(l.zone_uv(0.125, 0.75), None);
    }

    #[test]
    fn fold_flags_mirror_about_the_middle() {
        let mut l = layer();
        assert_eq!(l.fold(0.8, 0.9), (0.8, 0.9));
        l.flags = 0x400;
        let (u, v) = l.fold(0.8, 0.9);
        assert!((u - 0.2).abs() < 1e-6 && v == 0.9);
        assert_eq!(l.fold(0.3, 0.9), (0.3, 0.9));
        l.flags = 0x800;
        let (u, v) = l.fold(0.8, 0.9);
        assert!(u == 0.8 && (v - 0.1).abs() < 1e-6);
    }

    #[test]
    fn clip_quad_edges() {
        let l = layer();
        // FLT_MAX edges (the common "no clip") keep everything
        assert!(inside_clip(&l.clip, 0.3, 0.9));
        // a box u 0.0128..0.98, v 0.127..0.738 from the data
        let q = [[0.98056, 0.12671, 0.01285, 0.12671], [0.9958, 0.73771, 0.98056, 0.12671], [0.32992, 0.73771, 0.6391, 0.72856], [0.01285, 0.12671, 0.01285, 1.09442]];
        assert!(inside_clip(&q, 0.5, 0.5));
        assert!(!inside_clip(&q, 0.5, 0.05));
        assert!(!inside_clip(&q, 0.5, 0.9));
        assert!(!inside_clip(&q, 0.005, 0.5));
        assert!(!inside_clip(&q, 0.999, 0.5));
        // the degenerate edges (0,1)->(1,1) keep everything up to v = 1
        assert!(inside_clip(&[[0.0, 1.0, 1.0, 1.0]; 4], 0.7, 0.2));
    }

    #[test]
    fn full_colour_layers_keep_the_decal_colour() {
        let mut l = layer();
        l.opacity = 0.5;
        let (c, k) = shade(&l, [1.0, 0.0, 0.5, 0.8]);
        assert_eq!(c, [1.0, 0.0, 0.5]);
        assert_eq!(k, 0.4);
        // an ink word with alpha 0 is no ink
        l.colours = [0x0084_aa6b, 0, 0];
        assert!(!l.uses_ink());
        assert_eq!(shade(&l, [1.0, 0.0, 0.5, 0.8]).0, [1.0, 0.0, 0.5]);
        l.colours = [0xff43_8982, 0, 0];
        assert!(l.uses_ink());
    }

    fn close(a: [f32; 3], b: [f32; 3], e: f32) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < e)
    }

    #[test]
    fn ink_words_are_hsv() {
        // white (V 1, S 0): stop 1 white, stop 0 at a tenth of the value,
        // stop 2 white
        let s = ink_stops(0xffff_0000).unwrap();
        assert_eq!(s[1], [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(s[2], [1.0, 1.0, 1.0, 1.0]);
        // 0.1 in sRGB is 0.0100 linear: byte 3
        assert_eq!(s[0], [3.0 / 255.0, 3.0 / 255.0, 3.0 / 255.0, 1.0]);
        // alpha 0: off
        assert_eq!(ink_stops(0x00ff_0000), None);
        // the common body ink: dark teal, sRGB about (0.12, 0.25, 0.26)
        let s = ink_stops(0xff43_8982).unwrap();
        let srgb = [0, 1, 2].map(|i| lin_to_srgb(s[1][i]));
        assert!(close(srgb, [0.122, 0.255, 0.263], 0.015), "{srgb:?}");
        // pure red at full value and saturation; the light stop is
        // desaturated by 0.55
        let s = ink_stops(0x80ff_ff00).unwrap();
        assert_eq!(s[1], [1.0, 0.0, 0.0, 128.0 / 255.0]);
        let light = [0, 1, 2].map(|i| lin_to_srgb(s[2][i]));
        assert!(close(light, [1.0, 0.45, 0.45], 0.01), "{light:?}");
    }

    #[test]
    fn inks_follow_the_mask_channels() {
        let mut l = layer();
        let red = ink_stops(0xffff_ff00).unwrap();
        let green = ink_stops(0xffff_ff55).unwrap();
        // green 0.5 picks stop 1 of ink 0
        l.colours = [0xffff_ff00, 0, 0];
        assert_eq!(shade(&l, [0.0, 0.5, 0.0, 1.0]).0, [red[1][0], red[1][1], red[1][2]]);
        // green 0 and 1 pick the dark and light stops
        assert_eq!(shade(&l, [0.0, 0.0, 0.0, 1.0]).0, [red[0][0], red[0][1], red[0][2]]);
        assert_eq!(shade(&l, [0.0, 1.0, 0.0, 1.0]).0, [red[2][0], red[2][1], red[2][2]]);
        // ink 1 covers by red, ink 2 by blue
        l.colours = [0xffff_ff00, 0xffff_ff55, 0];
        assert!(close(shade(&l, [1.0, 0.5, 0.0, 1.0]).0, [green[1][0], green[1][1], green[1][2]], 1e-6));
        let half = shade(&l, [0.5, 0.5, 0.0, 1.0]).0;
        assert!(close(half, std::array::from_fn(|i| (red[1][i] + green[1][i]) / 2.0), 1e-6));
        l.colours = [0xffff_ff00, 0, 0xffff_ff55];
        assert!(close(shade(&l, [0.0, 0.5, 1.0, 1.0]).0, [green[1][0], green[1][1], green[1][2]], 1e-6));
        // ink 0 is scaled by its alpha
        l.colours = [0x80ff_ff00, 0, 0];
        assert!((shade(&l, [0.0, 0.5, 0.0, 1.0]).0[0] - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn blend_modes_from_the_flags() {
        let mut l = layer();
        assert_eq!(l.blend(), Blend::Normal);
        l.flags = 0x0400_0000 | 0x0800_0000;
        assert_eq!(l.blend(), Blend::Multiply);
        l.flags = 0x0800_0000;
        assert_eq!(l.blend(), Blend::Screen);
        l.flags = 0x1000_0000;
        assert_eq!(l.blend(), Blend::Overlay);
        assert_eq!(Blend::Multiply.apply(0.5, 0.5), 0.25);
        assert_eq!(Blend::Screen.apply(0.5, 0.5), 0.75);
        assert_eq!(Blend::Overlay.apply(0.25, 0.5), 0.25);
        assert_eq!(Blend::Overlay.apply(0.75, 0.5), 0.75);
        // makeup: an ink on with a non-zero fourth p3 value
        l.colours = [0xff00_ff00, 0, 0];
        assert!(!l.is_makeup());
        l.p3[0][3] = 0.5;
        assert!(l.is_makeup());
        l.colours = [0, 0xff00_ff00, 0];
        assert!(!l.is_makeup());
    }

    #[test]
    fn saturation_scales_hsv_saturation() {
        let c = [0.8, 0.4, 0.2];
        assert_eq!(saturate(c, 1.0), c);
        // none: grey at the value (the max channel)
        let g = saturate(c, 0.0);
        assert!(g.iter().all(|x| (x - 0.8).abs() < 1e-6));
        // half: each channel halfway to the max, hue kept
        let h = saturate(c, 0.5);
        assert!((h[0] - 0.8).abs() < 1e-5 && (h[1] - 0.6).abs() < 1e-5 && (h[2] - 0.5).abs() < 1e-5, "{h:?}");
    }

    #[test]
    fn bake_blends_in_linear_light() {
        let mut skin = Image { w: 2, h: 1, rgba: vec![255, 255, 255, 200, 255, 255, 255, 200], srgb: true };
        let d = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255], srgb: true });
        let mut l = layer();
        l.opacity = 0.5;
        // only the left half: u -> u * 2
        l.uv = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(d.clone()), None, Space::Part), Skipped::default());
        // black art at half coverage over white: linear 0.5 -> sRGB 188
        assert_eq!(&skin.rgba[..4], &[188, 188, 188, 200]);
        assert_eq!(&skin.rgba[4..], &[255, 255, 255, 200]);
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| None, None, Space::Part), Skipped { missing: 1, ..Default::default() });
        // a mask on a layer with no ink is left out
        let mask = std::sync::Arc::new(Image { w: 2, h: 1, rgba: vec![0, 128, 0, 255, 0, 120, 0, 200], srgb: false });
        l.colours = [0x004c_c382, 0, 0];
        assert!(mask.is_mask() && !d.is_mask());
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(mask.clone()), None, Space::Part), Skipped { uncoloured_masks: 1, ..Default::default() });
        // makeup is left out, and the texture stays as it was
        l.colours = [0xff00_ff00, 0, 0];
        l.p3[0][3] = 1.0;
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(d.clone()), None, Space::Part), Skipped { makeup: 1, ..Default::default() });
        assert_eq!(&skin.rgba[..4], &[188, 188, 188, 200]);
        // a black ink on the mask, multiplied: 188 x black at full coverage
        l.p3 = [[0.0; 4]; 3];
        l.colours = [0xff00_0000, 0, 0];
        l.opacity = 1.0;
        l.flags = 0x0400_0000;
        let solid = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 127, 0, 255], srgb: false });
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(solid.clone()), None, Space::Part), Skipped::default());
        assert_eq!(&skin.rgba[..4], &[0, 0, 0, 200]);
        assert_eq!(&skin.rgba[4..], &[255, 255, 255, 200]);
    }

    #[test]
    fn makeup_moves_the_ink_toward_the_skin_tone() {
        // HSV round trips
        for c in [[0.2, 0.5, 0.9], [0.9, 0.1, 0.1], [0.4, 0.4, 0.4]] {
            let back = hsv_to_rgb(rgb_to_hsv(c));
            assert!(close(back, c, 1e-6), "{c:?} {back:?}");
        }
        // CIELAB: white is L 100, a 0, b 0; round trip
        let w = srgb_to_lab([1.0, 1.0, 1.0]);
        assert!(close(w, [100.0, 0.0, 0.0], 1e-3), "{w:?}");
        let c = [0.8, 0.5, 0.35];
        assert!(close(lab_to_srgb(srgb_to_lab(c)), c, 1e-4));
        // w = 0: unchanged
        assert_eq!(makeup_ink(0xff91_6610, [5.0, 0.0, 0.0, 0.0], 0xff42_6890), 0xff91_6610);
        // w = 1 with no offset: the skin tone itself (as HSV), alpha kept
        let base = 0xff6b_8ec7; // sRGB (199, 142, 107)
        let m = makeup_ink(0x8091_6610, [0.0, 0.0, 0.0, 1.0], base);
        assert_eq!(m >> 24, 0x80);
        let rgb = hsv_to_rgb([(m & 0xff) as f32 / 255.0, (m >> 8 & 0xff) as f32 / 255.0, (m >> 16 & 0xff) as f32 / 255.0]);
        assert!(close(rgb, [199.0 / 255.0, 142.0 / 255.0, 107.0 / 255.0], 0.01), "{rgb:?}");
        // a lower L darkens it
        let dark = makeup_ink(0xff91_6610, [-20.0, 0.0, 0.0, 1.0], base);
        assert!((dark >> 16 & 0xff) < (m >> 16 & 0xff));
        // the tone word: linear colour to sRGB bytes, R in the low byte
        let c = Catalogue { skin_tones: vec![(DEFAULT_SKIN_TONE, [1.0, 0.2, 0.0])], ..Default::default() };
        // linear 0.2 is sRGB 0.4845: byte 124
        assert_eq!(c.skin_tone_word(1), Some(0xff00_7cff));
        assert_eq!(Catalogue::default().skin_tone_word(1), None);
        // the bake takes makeup only with a tone
        let mut skin = Image { w: 1, h: 1, rgba: vec![255, 255, 255, 255], srgb: true };
        let mask = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 127, 0, 255], srgb: false });
        let mut l = layer();
        l.colours = [0xff91_6610, 0, 0];
        l.p3[0] = [0.0, 0.0, 0.0, 1.0];
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(mask.clone()), None, Space::Part), Skipped { makeup: 1, ..Default::default() });
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| Some(mask.clone()), Some(base), Space::Part), Skipped::default());
        assert_ne!(skin.rgba, vec![255, 255, 255, 255]);
    }

    /// A record and its layer laid out as the game's PSO stores them.
    #[test]
    fn reads_records_from_a_pso() {
        use crate::meta7a::{Member, StructDef};
        let mut sys = vec![0u8; 0x40];
        let rec_at = sys.len();
        sys.resize(rec_at + 224, 0);
        let lay_at = sys.len();
        sys.resize(lay_at + 320, 0);
        let put32 = |s: &mut Vec<u8>, o: usize, v: u32| s[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put32(&mut sys, rec_at + 4, 0x6b3b_2e6f);
        put32(&mut sys, rec_at + 12, 1);
        sys[rec_at + 120..rec_at + 128].copy_from_slice(&0x76cb_2c61_018a_0468u64.to_le_bytes());
        put32(&mut sys, rec_at + 108, 0x3817_131d);
        put32(&mut sys, rec_at + 160, 1);
        // pointer to block 2, offset 0
        sys[rec_at + 168..rec_at + 176].copy_from_slice(&((0u64 << 20) | 2).to_le_bytes());
        sys[lay_at + 8..lay_at + 16].copy_from_slice(&0x0742_adfc_36b5_6660u64.to_le_bytes());
        put32(&mut sys, lay_at + 68, 0xff11_2233);
        for (i, f) in [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.25, 0.5, 1.0, 0.0].iter().enumerate() {
            put32(&mut sys, lay_at + 224 + 4 * i, f.to_bits());
        }
        put32(&mut sys, lay_at + 144 + 12, 0.5f32.to_bits());
        put32(&mut sys, lay_at + 212, 0.75f32.to_bits());
        put32(&mut sys, lay_at + 216, 1.0f32.to_bits());
        put32(&mut sys, lay_at + 220, 4);
        let m = |hash: u32, off: u32| Member { hash, off, ty: 0, sub: 0, reference: 0, extra: 0 };
        let mut structs = HashMap::new();
        structs.insert(RECORD, StructDef { hash: RECORD, size: 224, members: vec![m(0xacec_22be, 4), m(0x8765_2efd, 12), m(0xb536_67be, 108), m(0x50c3_948e, 120), m(0xef88_8d7e, 160)] });
        structs.insert(LAYER, StructDef { hash: LAYER, size: 320, members: vec![m(0x5ada_ff50, 8), m(0x0d23_ee2d, 68), m(0x207e_ec03, 80), m(0x4b62_1302, 208), m(0xc88b_9e6d, 212), m(0x0d4d_d331, 216), m(0x8765_2efd, 220), m(0x8b42_4621, 224), m(0x6eea_8588, 144)] });
        let p = Pso { res: crate::resource::Resource { sys, gfx: Vec::new(), gfx_base: 0 }, structs, struct64: HashMap::new(), enums: HashMap::new(), blocks: vec![(RECORD, 224, rec_at), (LAYER, 320, lay_at)], root: None };
        let c = Catalogue::from_pso(&p, "test").unwrap();
        let d = c.get(0x6b3b_2e6f).unwrap();
        assert_eq!(d.category, 0x3817_131d);
        let l = &d.layers[0];
        assert_eq!(l.textures, vec![0x0742_adfc_36b5_6660]);
        assert_eq!(l.colours, [0xff11_2233, 0, 0]);
        assert_eq!((l.opacity, l.mode, l.record_uv), (0.75, 4, 1));
        assert_eq!(d.projection, 0x76cb_2c61_018a_0468);
        assert_eq!(l.uv[2], [0.25, 0.5, 1.0]);
        assert_eq!(l.p3[0], [0.0, 0.0, 0.0, 0.5]);
        assert!(l.is_makeup());
        assert_eq!(skin_slot(d.category), Some("body upper"));
    }

    #[test]
    fn a_mask_goes_with_the_layer_before_it() {
        let a = layer();
        let mut m = layer();
        m.flags = MASK;
        let b = layer();
        let ls = [a.clone(), m.clone(), b.clone(), m.clone()];
        let got = masked(&ls);
        assert_eq!(got.len(), 2);
        assert!(got[0].1.is_some() && got[1].1.is_some());
        // a mask opening a record is drawn as a layer
        let got = masked(std::slice::from_ref(&m));
        assert_eq!((got.len(), got[0].1.is_some()), (1, false));
    }

    #[test]
    fn a_mask_scales_the_coverage_by_its_alpha() {
        // the mask decal: left texel clear, right texel opaque
        let mt = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 0, 0, 0, 0, 255], srgb: false };
        let mut m = layer();
        m.flags = MASK;
        m.opacity = 0.5;
        let (lo, hi) = (m.mask_factor(&mt, 0.0, 0.5), m.mask_factor(&mt, 1.0, 0.5));
        assert!((lo - 0.5).abs() < 1e-6 && (hi - 1.0).abs() < 1e-6, "{lo} {hi}");
        m.flags |= MASK_INVERTED;
        let (lo, hi) = (m.mask_factor(&mt, 0.0, 0.5), m.mask_factor(&mt, 1.0, 0.5));
        assert!((lo - 1.0).abs() < 1e-6 && (hi - 0.5).abs() < 1e-6, "{lo} {hi}");
        // baked: a black layer over white skin, masked by a full-opacity
        // mask whose decal is clear on the left half
        m.flags = MASK;
        m.opacity = 1.0;
        m.textures = vec![2];
        let l = layer();
        let black = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255], srgb: false });
        let mt = std::sync::Arc::new(mt);
        let mut skin = Image { w: 4, h: 1, rgba: vec![255; 16], srgb: true };
        bake(&mut skin, &[(&l, Some(&m))], &|h| Some(if h == 2 { mt.clone() } else { black.clone() }), None, Space::Part);
        let red: Vec<u8> = skin.rgba.chunks(4).map(|p| p[0]).collect();
        assert_eq!((red[0], red[3]), (255, 0), "{red:?}");
    }

    #[test]
    fn a_whole_sheet_covers_both_sides_of_the_upper_body() {
        // no transform: the sheet is the upper body's texture as laid out
        // (UV3), both sides; moved at all, it is placed at (2u, v) and
        // stops at the first side
        let mut l = layer();
        assert!(l.is_sheet());
        let d = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255], srgb: false });
        let white = || Image { w: 4, h: 1, rgba: vec![255; 16], srgb: true };
        let red = |s: &Image| s.rgba.chunks(4).map(|p| p[0]).collect::<Vec<_>>();
        let mut sheet = white();
        bake(&mut sheet, &[(&l, None)], &|_| Some(d.clone()), None, Space::BodyUpper);
        assert_eq!(red(&sheet), [0, 0, 0, 0]);
        l.uv[0][0] = 1.0001;
        assert!(!l.is_sheet());
        let mut moved = white();
        bake(&mut moved, &[(&l, None)], &|_| Some(d.clone()), None, Space::BodyUpper);
        assert_eq!(red(&moved), [0, 0, 255, 255]);
    }

    #[test]
    fn upper_body_space_holds_both_sides() {
        assert_eq!(Space::Part.place(0.75, 0.5), (0.75, 0.5));
        assert_eq!(Space::BodyUpper.place(0.75, 0.5), (1.5, 0.5));
        // a full-colour layer on body u 1.25..1.75 (the second side): the
        // upper body's texture (UV3 layout) takes it at u 0.625..0.875,
        // a texture placed in its own UV never reaches it
        let mut l = layer();
        l.uv = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-2.5, 0.0, 1.0]];
        let d = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255], srgb: false });
        let white = || Image { w: 4, h: 1, rgba: vec![255; 16], srgb: true };
        let mut up = white();
        bake(&mut up, &[(&l, None)], &|_| Some(d.clone()), None, Space::BodyUpper);
        assert_eq!(up.rgba.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [255, 255, 0, 0]);
        let mut own = white();
        bake(&mut own, &[(&l, None)], &|_| Some(d.clone()), None, Space::Part);
        assert!(own.rgba.iter().all(|&b| b == 255));
    }

    #[test]
    fn split_layout_is_uv0_at_half_width_by_side() {
        let one = |u: f32, v: f32| [([u, v], [u / 2.0, v]), ([u, v], [0.5 + u / 2.0, v])];
        let body: Vec<_> = (1..20).flat_map(|i| one(i as f32 / 20.0, 0.3)).collect();
        assert!(is_split_layout(&body));
        // legs and heads: the fourth set is UV0, or something else
        let same: Vec<_> = (1..20).map(|i| ([i as f32 / 20.0, 0.3], [i as f32 / 20.0, 0.3])).collect();
        assert!(!is_split_layout(&same));
        let other: Vec<_> = (1..20).map(|i| ([i as f32 / 20.0, 0.3], [0.9, i as f32 / 20.0])).collect();
        assert!(!is_split_layout(&other));
    }

    #[test]
    fn uv_layout_reads_the_base_at_each_texels_uv0() {
        // base: red at u0 < 0.5, blue above
        let base = Image { w: 2, h: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255], srgb: true };
        let reds = |im: &Image| im.rgba.chunks(4).map(|p| p[0]).collect::<Vec<_>>();
        // no triangles: the half-width rule, u0 = fract(2 u)
        let t = uv_layout(&base, &[]);
        assert_eq!((t.w, t.h), (4, 1));
        assert_eq!(reds(&t), [255, 0, 255, 0]);
        // a strip whose layout UV is its UV0: read in place
        let c = |u: f32, v: f32| ([u, v], [u, v]);
        let quad = [[c(0.0, 0.0), c(1.0, 0.0), c(1.0, 1.0)], [c(0.0, 0.0), c(1.0, 1.0), c(0.0, 1.0)]];
        // (bilinear: u0 0.375 and 0.625 sit between the two base texels)
        assert_eq!(reds(&uv_layout(&base, &quad)), [255, 191, 64, 0]);
    }

    #[test]
    fn a_gutter_takes_the_nearest_covered_texels_uv0() {
        // base: red at u0 < 0.5, blue above; an island in the layout's
        // left half (u 0..0.5) that reads the base's right half (blue)
        let base = Image { w: 4, h: 1, rgba: [[255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 255, 255]].concat(), srgb: true };
        let c = |u0: f32, u: f32, v: f32| ([u0, v], [u, v]);
        let quad = [[c(0.75, 0.0, 0.0), c(1.0, 0.5, 0.0), c(1.0, 0.5, 1.0)], [c(0.75, 0.0, 0.0), c(1.0, 0.5, 1.0), c(0.75, 0.0, 1.0)]];
        let t = uv_layout(&base, &quad);
        assert_eq!(t.w, 8);
        // the island and every gutter texel right of it are blue; the
        // half-width rule would have read red at u 0.5..0.75
        assert!(t.rgba.chunks(4).all(|p| p[0] == 0 && p[2] == 255), "{:?}", t.rgba);
    }
    #[test]
    fn a_second_set_layout_keeps_the_base_width() {
        // base: red at u0 < 0.5, blue above; the layout swaps the halves
        // (layout u = 1 - u0), as a second set that is not UV0 would
        let base = Image { w: 2, h: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255], srgb: true };
        let c = |u0: f32, v: f32| ([u0, v], [1.0 - u0, v]);
        let quad = [[c(0.0, 0.0), c(1.0, 0.0), c(1.0, 1.0)], [c(0.0, 0.0), c(1.0, 1.0), c(0.0, 1.0)]];
        let t = uv_layout_wide(&base, &quad, 1);
        assert_eq!((t.w, t.h), (2, 1));
        assert_eq!(t.rgba.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [0, 255]);
        // no triangles: read in place
        assert_eq!(uv_layout_wide(&base, &[], 1).rgba, base.rgba);
        assert_eq!(Space::SecondSet.place(0.75, 0.5), (0.75, 0.5));
    }

    #[test]
    fn wrap_flags_tile_and_border_samples_transparent() {
        // 2x1 mask: left texel clear (alpha 0), right texel opaque (alpha 255)
        let mt = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 0, 0, 0, 0, 255], srgb: false };
        let mut m = layer();
        m.flags = MASK;
        // scale U by 2 so u = 0.75 maps to du = 1.5 (outside 0..1)
        m.uv = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        // without WRAP_U: BORDER samples alpha 0 outside 0..1 -> mask_factor = 0
        assert!((m.mask_factor(&mt, 0.75, 0.5) - 0.0).abs() < 1e-6);
        // with WRAP_U | WRAP_V (0x1c tiling mask): du = 1.875 wraps to 0.875 -> right texel (alpha 1)
        m.flags = MASK | WRAP_U | WRAP_V;
        assert_eq!(m.flags, 0x1c);
        assert!((m.mask_factor(&mt, 0.875, 0.5) - 1.0).abs() < 1e-6);
        assert!((m.mask_factor(&mt, 0.625, 0.5) - 0.0).abs() < 1e-6);
        // textured layer with WRAP_U tiles across u > 1
        let mut l = layer();
        l.flags = WRAP_U;
        l.uv = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let strip = std::sync::Arc::new(Image { w: 2, h: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255], srgb: true });
        let mut skin = Image { w: 4, h: 1, rgba: vec![0; 16], srgb: true };
        bake(&mut skin, &[(&l, None)], &|_| Some(strip.clone()), None, Space::Part);
        // texels 0..4 have u = 0.125, 0.375, 0.625, 0.875 -> du = 0.25, 0.75, 1.25 (wrap 0.25), 1.75 (wrap 0.75)
        let r: Vec<u8> = skin.rgba.chunks(4).map(|p| p[0]).collect();
        let b: Vec<u8> = skin.rgba.chunks(4).map(|p| p[2]).collect();
        assert_eq!((r, b), (vec![255, 0, 255, 0], vec![0, 255, 0, 255]));
    }

    #[test]
    fn seam_wrap_shifts_across_uv_seam() {
        let mut l = layer();
        l.flags = SEAM_WRAP;
        l.uv = [[2.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 1.0]];
        // du = 2.25 -> du - m00 = 0.25 > 0; dv = -2.5 -> dv + m11 = 0.5 < 1
        let (u, v) = l.seam_wrap(2.25, -2.5);
        assert!((u - 0.25).abs() < 1e-6 && (v - 0.5).abs() < 1e-6, "{u} {v}");
        // in-range values stay unchanged
        let (u2, v2) = l.seam_wrap(0.5, 0.5);
        assert!((u2 - 0.5).abs() < 1e-6 && (v2 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn const_diffuse_and_slot_preservation() {
        // slot 0 empty, slot 1 (normal) present -> diffuse_texture() is None, not slot 1!
        let mut l = layer();
        l.textures = vec![0, 0x1234_5678];
        assert_eq!(l.diffuse_texture(), None);
        // with CONST_DIFFUSE (0x0010_0000), bake uses const_diffuse (0xAABBGGRR sRGB) without needing a texture
        l.flags = CONST_DIFFUSE;
        l.const_diffuse = 0xff00_00ff; // opaque sRGB red (R=255, G=0, B=0, A=255)
        let mut skin = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 255, 0, 0, 0, 255], srgb: true };
        assert_eq!(bake(&mut skin, &[(&l, None)], &|_| None, None, Space::Part), Skipped::default());
        assert_eq!(&skin.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(&skin.rgba[4..], &[255, 0, 0, 255]);
    }

    #[test]
    fn secondary_ink_without_ink0_zeros_base_and_caps_coverage() {
        let mut l = layer();
        // ink 0 off (alpha 0), ink 1 pure red (alpha 255)
        l.colours = [0x0086_0000, 0xffff_ff00, 0];
        // mask texel where R = 0 (no ink 1) and G = 0.5, A = 1.0 -> coverage must be 0 (not flat green!)
        let (c0, k0) = shade(&l, [0.0, 0.5, 0.0, 1.0]);
        assert_eq!(c0, [0.0, 0.0, 0.0]);
        assert_eq!(k0, 0.0);
        // where R = 0.5 and A = 1.0 -> coverage = min(0.5, 1.0) = 0.5, colour = 0.5 * red
        let (c1, k1) = shade(&l, [0.5, 0.5, 0.0, 1.0]);
        assert!((k1 - 0.5).abs() < 1e-6);
        assert!((c1[0] - 0.5).abs() < 1e-5 && c1[1] == 0.0 && c1[2] == 0.0, "{c1:?}");
    }

    #[test]
    fn stochastic_dither_and_skip_uv_transform_and_black_ink() {
        // 0xff00_ff00 is literal opaque black HSV (H=0, S=255, V=0, A=255), not a sentinel
        let black = ink_stops(0xff00_ff00).unwrap();
        assert_eq!(black[1], [0.0, 0.0, 0.0, 1.0]);
        // SKIP_UV_TRANSFORM (0x4000_0000) ignores the 3x3 matrix and samples incoming UV directly
        let mut l = layer();
        l.flags = SKIP_UV_TRANSFORM;
        l.uv = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [10.0, 10.0, 1.0]]; // would push everything out of 0..1
        let white_decal = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![255, 255, 255, 255], srgb: true });
        let mut skin = Image { w: 2, h: 1, rgba: vec![0, 0, 0, 255, 0, 0, 0, 255], srgb: true };
        bake(&mut skin, &[(&l, None)], &|_| Some(white_decal.clone()), None, Space::Part);
        assert_eq!(&skin.rgba[..4], &[255, 255, 255, 255]);
        // STOCHASTIC_DITHER (0x2000_0000) quantises coverage to either 0 or decal_a (never partial grey)
        let mut dl = layer();
        dl.flags = STOCHASTIC_DITHER;
        dl.opacity = 0.5;
        let mut dskin = Image { w: 16, h: 4, rgba: vec![0; 16 * 4 * 4], srgb: true };
        bake(&mut dskin, &[(&dl, None)], &|_| Some(white_decal.clone()), None, Space::Part);
        let rs: Vec<u8> = dskin.rgba.chunks(4).map(|p| p[0]).collect();
        assert!(rs.iter().all(|&r| r == 0 || r == 255), "expected binary dither, got {rs:?}");
        assert!(rs.contains(&0) && rs.contains(&255), "expected both 0 and 255 pixels");
    }

    #[test]
    fn bake_mapped_record_paints_garment_uv1_onto_uv0_and_overlay() {
        // Garment UV0 [0..1]^2 maps linearly onto UV1 [0.4..0.6] x [0.5..0.7].
        let tris = [
            [([0.0, 0.0], [0.4, 0.5]), ([1.0, 0.0], [0.6, 0.5]), ([1.0, 1.0], [0.6, 0.7])],
            [([0.0, 0.0], [0.4, 0.5]), ([1.0, 1.0], [0.6, 0.7]), ([0.0, 1.0], [0.4, 0.7])],
        ];
        let uv_map = UvMap::new(8, 8, &tris);
        let mut l = layer();
        // Record zone zooms UV1 [0.45..0.55] x [0.55..0.65] into [0..1]^2
        l.zone = [[10.0, 0.0, 0.0], [0.0, 10.0, 0.0], [-4.5, -5.5, 1.0]];
        l.record_uv = 1;
        l.mode = 1;
        l.opacity = 1.0;
        // Full-colour red decal
        let red_decal = std::sync::Arc::new(Image { w: 2, h: 2, rgba: vec![255, 0, 0, 255].repeat(4), srgb: true });
        let mut fabric = Image { w: 8, h: 8, rgba: vec![20, 20, 20, 255].repeat(64), srgb: true };
        let mut overlay = vec![0u8; 8 * 8 * 4];
        let skipped = bake_mapped_with_overlay(&mut fabric, Some(&mut overlay), &[(&l, None)], &[None], &[LayerUv::MappedRecord(&uv_map)], &|_| Some(red_decal.clone()), None, Space::Part);
        assert_eq!(skipped, Skipped::default());
        // Corner pixel (0,0) has UV1 ~(0.41, 0.51) -> outside zone -> stays dark fabric & transparent overlay
        assert_eq!(&fabric.rgba[0..4], &[20, 20, 20, 255]);
        assert_eq!(overlay[3], 0);
        // Center pixel (4,4) has UV1 ~(0.51, 0.61) -> inside zone -> painted bright red on both fabric and overlay
        let mid = (4 * 8 + 4) * 4;
        assert!(fabric.rgba[mid] > 230 && fabric.rgba[mid + 1] < 30, "expected red print on center, got {:?}", &fabric.rgba[mid..mid + 4]);
        assert!(overlay[mid] > 230 && overlay[mid + 3] > 230, "expected opaque red overlay on center, got {:?}", &overlay[mid..mid + 4]);
    }

    #[test]
    fn uv_map_dilate_gutters_fills_seam_margins_but_stops_at_occupied_triangles() {
        // 8x4 texture:
        // - x in [0..2): uncovered UV gutter
        // - x in [2..5): mapped triangle carrying [0.5, 0.5]
        // - x in [5..8): occupied triangle NOT in the carried UV set
        let mapped_tris = [
            [([0.25, 0.0], [0.5, 0.5]), ([0.625, 0.0], [0.5, 0.5]), ([0.625, 1.0], [0.5, 0.5])],
            [([0.25, 0.0], [0.5, 0.5]), ([0.625, 1.0], [0.5, 0.5]), ([0.25, 1.0], [0.5, 0.5])],
        ];
        let all_tris = [
            [[0.25, 0.0], [0.625, 0.0], [0.625, 1.0]],
            [[0.25, 0.0], [0.625, 1.0], [0.25, 1.0]],
            [[0.625, 0.0], [1.0, 0.0], [1.0, 1.0]],
            [[0.625, 0.0], [1.0, 1.0], [0.625, 1.0]],
        ];
        let mut m = UvMap::new(8, 4, &mapped_tris);
        assert!(m.uv[0].is_none());
        assert!(m.uv[2].is_some());
        assert!(m.uv[6].is_none());
        m.dilate_gutters(&all_tris, 4);
        // Uncovered gutter on the left is filled with the nearest seam UV.
        assert_eq!(m.uv[0], Some([0.5, 0.5]));
        assert_eq!(m.uv[1], Some([0.5, 0.5]));
        // Covered triangle on the right (outside the carried UV set) stays None.
        assert!(m.uv[6].is_none());
        assert!(m.uv[7].is_none());
    }

    #[test]
    fn blend_normal_rnm_and_uv_rotation_match_shader() {
        // Identity when weight is 0 or flat detail normal under RNM on a unit base normal.
        let tilted = [184u8, 98, 238];
        assert_eq!(blend_normal_rnm(tilted, 0.5, -0.3, 1.0, 0.0, false), tilted);
        let flat_rnm = blend_normal_rnm(tilted, 0.0, 0.0, 1.0, 1.0, false);
        for i in 0..3 {
            assert!((flat_rnm[i] as i32 - tilted[i] as i32).abs() <= 2, "expected near-identity RNM, got {flat_rnm:?} vs {tilted:?}");
        }
        // Replace mode with flat detail normal flattens a bumpy base to (128, 128, 255).
        let flattened = blend_normal_rnm(tilted, 0.0, 0.0, 1.0, 1.0, true);
        assert!((flattened[0] as i32 - 128).abs() <= 1 && (flattened[1] as i32 - 128).abs() <= 1 && flattened[2] >= 254, "{flattened:?}");
        // On a flat base, positive detail nx tilts +X in output.
        let bumped = blend_normal_rnm([128, 128, 255], 0.5, 0.0, 1.0, 1.0, false);
        assert!(bumped[0] > 180 && (bumped[1] as i32 - 128).abs() <= 2 && bumped[2] > 230, "{bumped:?}");
        // UV fold (0x400) mirrors nx for u > 0.5 and keeps nx for u < 0.5.
        let mut fl = layer();
        fl.flags = 0x400;
        let rl = normal_uv_rot(&fl, 0.25, 0.5);
        let rr = normal_uv_rot(&fl, 0.75, 0.5);
        assert!((rl[0][0] - 1.0).abs() < 1e-5 && (rr[0][0] + 1.0).abs() < 1e-5);
        // 90-degree UV rotation (du = v, dv = -u) maps decal +X bump into part +Y bump.
        let mut r90 = layer();
        r90.uv = [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 1.0]];
        let rm = normal_uv_rot(&r90, 0.5, 0.5);
        let nx = rm[0][0] * 1.0 + rm[0][1] * 0.0;
        let ny = rm[1][0] * 1.0 + rm[1][1] * 0.0;
        assert!(nx.abs() < 1e-5 && (ny - 1.0).abs() < 1e-5, "rm={rm:?}");
    }

    #[test]
    fn bake_pbr_mapped_updates_normal_spec_and_spec2_across_resolutions() {
        // Diffuse is 4x4; normal, skin spec, and spec2 are 2x2 (tests mismatched target resolution).
        let diff_tex = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![200, 40, 40, 255], srgb: true });
        // Normal decal (BC7-style RG normal with B=0, like retail makeup/scar decals).
        let nrm_tex = std::sync::Arc::new(Image { w: 1, h: 1, rgba: vec![200, 128, 0, 255], srgb: false });
        let mut l = layer();
        l.textures = vec![10, 11];
        // Glossy lipstick CONST_SPEC (R=0, G=25 rough, B=255 AO, A=255) + CONST_SPEC2 (R=64 detail, G=100 region ID, B=255).
        l.flags = CONST_SPEC | CONST_SPEC2;
        l.const_extra = [0, 0xffff_1900, 0, 0xffff_6440];
        l.opacity = 0.5;
        let decal = |h: u64| match h {
            10 => Some(diff_tex.clone()),
            11 => Some(nrm_tex.clone()),
            _ => None,
        };
        let mut skin = Image { w: 4, h: 4, rgba: vec![120, 100, 90, 255].repeat(16), srgb: true };
        let mut normal = Image { w: 2, h: 2, rgba: vec![128, 128, 255, 255].repeat(4), srgb: false };
        let mut spec = Image { w: 2, h: 2, rgba: vec![40, 200, 220, 255].repeat(4), srgb: false };
        let mut spec2 = Image { w: 2, h: 2, rgba: vec![200, 16, 100, 255].repeat(4), srgb: false };
        let stats = bake_pbr_mapped(
            &mut skin,
            PbrTargets { overlay: None, normal: Some(&mut normal), spec: Some(SpecTarget::SkinSpec(&mut spec)), spec2: Some(&mut spec2) },
            &[(&l, None)],
            &[],
            &[],
            &decal,
            None,
            Space::Part,
        );
        assert_eq!(stats.skipped, Skipped::default());
        assert_eq!((stats.normal_layers, stats.spec_layers, stats.spec2_layers), (1, 1, 1));
        // Normal tilted +X despite B=0 in source decal.
        assert!(normal.rgba[0] > 150 && normal.rgba[2] > 235 && normal.rgba[3] == 255, "normal={:?}", &normal.rgba[..4]);
        // SkinSpec lerped half-way toward R=0, G=25, B=255.
        assert!((spec.rgba[0] as i32 - 20).abs() <= 1 && (spec.rgba[1] as i32 - 113).abs() <= 1 && (spec.rgba[2] as i32 - 238).abs() <= 1, "spec={:?}", &spec.rgba[..4]);
        // Spec2: R & B lerped half-way (200->64 => 132, 100->255 => 178), G hard-overwritten to 100!
        assert!((spec2.rgba[0] as i32 - 132).abs() <= 1 && spec2.rgba[1] == 100 && (spec2.rgba[2] as i32 - 178).abs() <= 1, "spec2={:?}", &spec2.rgba[..4]);

        // Garment glTF metallicRoughness target maps RT2.G -> glTF G (roughness) and RT2.R -> glTF B (metallic).
        let mut gl = layer();
        gl.textures = vec![10];
        gl.flags = CONST_NORMAL | NORMAL_LERP | CONST_SPEC;
        gl.const_extra = [0xffff_8080, 0xff00_64c8, 0, 0]; // flat normal + R=200 metallic, G=100 roughness
        let mut g_diff = Image { w: 2, h: 2, rgba: vec![30, 30, 30, 255].repeat(4), srgb: true };
        let mut g_nrm = Image { w: 2, h: 2, rgba: vec![190, 90, 220, 255].repeat(4), srgb: false };
        let mut g_mr = Image { w: 2, h: 2, rgba: vec![255, 220, 0, 255].repeat(4), srgb: false };
        let gstats = bake_pbr_mapped(
            &mut g_diff,
            PbrTargets { overlay: None, normal: Some(&mut g_nrm), spec: Some(SpecTarget::GltfMetallicRoughness(&mut g_mr)), spec2: None },
            &[(&gl, None)],
            &[],
            &[],
            &decal,
            None,
            Space::Part,
        );
        assert_eq!((gstats.normal_layers, gstats.spec_layers), (1, 1));
        // Flat CONST_NORMAL + NORMAL_LERP flattened bumpy fabric normal to ~(128, 128, 255).
        assert!((g_nrm.rgba[0] as i32 - 128).abs() <= 2 && (g_nrm.rgba[1] as i32 - 128).abs() <= 2 && g_nrm.rgba[2] >= 253, "g_nrm={:?}", &g_nrm.rgba[..4]);
        // glTF MR: R preserved (255), G = 100 (roughness), B = 200 (metallic).
        assert_eq!(&g_mr.rgba[..4], &[255, 100, 200, 255]);
    }

    #[test]
    fn skip_albedo_flag_preserves_diffuse_while_blending_normal_and_spec() {
        let mask = std::sync::Arc::new(Image { w: 2, h: 2, rgba: vec![255, 255, 255, 255].repeat(4), srgb: true });
        let decal = |h: u64| (h == 50).then(|| mask.clone());
        let mut l = layer();
        l.textures = vec![50];
        l.flags = SKIP_ALBEDO | CONST_NORMAL | NORMAL_REPLACE | CONST_SPEC;
        l.const_extra = [0xffff_80c0, 0xff00_32dc, 0, 0]; // tilted normal + R=220 metallic, G=50 roughness
        let mut diff = Image { w: 2, h: 2, rgba: vec![42, 84, 126, 255].repeat(4), srgb: true };
        let mut nrm = Image { w: 2, h: 2, rgba: vec![128, 128, 255, 255].repeat(4), srgb: false };
        let mut mr = Image { w: 2, h: 2, rgba: vec![255, 230, 0, 255].repeat(4), srgb: false };
        let mut skin_spec = Image { w: 2, h: 2, rgba: vec![20, 180, 240, 255].repeat(4), srgb: false };
        let stats = bake_pbr_mapped(
            &mut diff,
            PbrTargets { overlay: None, normal: Some(&mut nrm), spec: Some(SpecTarget::GltfMetallicRoughness(&mut mr)), spec2: None },
            &[(&l, None)],
            &[],
            &[],
            &decal,
            None,
            Space::Part,
        );
        assert_eq!(stats.skipped, Skipped::default());
        assert_eq!((stats.normal_layers, stats.spec_layers), (1, 1));
        // Diffuse untouched by SKIP_ALBEDO (`0x1000`), even with mask-only diffuse texture.
        assert_eq!(&diff.rgba[..4], &[42, 84, 126, 255]);
        // Normal replaced & MR blended.
        assert!(nrm.rgba[0] > 175, "nrm={:?}", &nrm.rgba[..4]);
        assert_eq!(&mr.rgba[..4], &[255, 50, 220, 255]);

        // On SkinSpec with CONST_SPEC B=0 and SKIP_ALBEDO, cavity resets to 126 (0.494118) when w > 0.1.
        let _ = bake_pbr_mapped(
            &mut diff,
            PbrTargets { overlay: None, normal: None, spec: Some(SpecTarget::SkinSpec(&mut skin_spec)), spec2: None },
            &[(&l, None)],
            &[],
            &[],
            &decal,
            None,
            Space::Part,
        );
        assert_eq!(skin_spec.rgba[2], 126);
    }

    #[test]
    fn negative_u_udim_unfolds_left_and_right_halves_without_mirroring() {
        // Left half in UDIM [-1, 0) and right half in [0, 1], no triangle crossing u = 0.
        let tris = [
            [([-0.75, 0.25], [0.1, 0.5]), ([-0.25, 0.25], [0.4, 0.5]), ([-0.5, 0.75], [0.25, 0.75])],
            [([0.25, 0.25], [0.6, 0.5]), ([0.75, 0.25], [0.9, 0.5]), ([0.5, 0.75], [0.75, 0.75])],
        ];
        assert!(has_negative_u_udim(&tris));
        // Standard [0, 1] mesh is NOT UDIM-unfolded.
        assert!(!has_negative_u_udim(&tris[1..]));
        // Unfold maps [-1, 0) -> [0, 0.5) and [0, 1] -> [0.5, 1.0].
        assert!((unfold_udim_u(-0.75) - 0.125).abs() < 1e-6);
        assert!((unfold_udim_u(0.25) - 0.625).abs() < 1e-6);
        // 2x horizontal tiling repeats every row verbatim on left and right halves.
        let src = Image { w: 2, h: 2, rgba: vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255], srgb: true };
        let wide = tile_image_2x_wide(&src);
        assert_eq!((wide.w, wide.h), (4, 2));
        assert_eq!(&wide.rgba[0..8], &wide.rgba[8..16]);
        assert_eq!(&wide.rgba[16..24], &wide.rgba[24..32]);
    }

    #[test]
    fn uv_layout_to_renders_directly_at_requested_resolution() {
        let mut base_px = vec![0u8; 2 * 2 * 4];
        base_px[0..4].copy_from_slice(&[200, 100, 50, 255]);
        base_px[4..8].copy_from_slice(&[50, 100, 200, 255]);
        base_px[8..12].copy_from_slice(&[200, 100, 50, 255]);
        base_px[12..16].copy_from_slice(&[50, 100, 200, 255]);
        let base = Image { w: 2, h: 2, rgba: base_px, srgb: true };
        let out = uv_layout_to(&base, &[], 16, 8, 2);
        assert_eq!((out.w, out.h), (16, 8));
        assert_eq!(out.rgba.len(), 16 * 8 * 4);
        // Leftmost quarter samples left half of base (reddish); next quarter samples right half (bluish).
        assert!(out.rgba[0] > out.rgba[2], "left={:?}", &out.rgba[0..4]);
        assert!(out.rgba[6 * 4 + 2] > out.rgba[6 * 4], "right={:?}", &out.rgba[6 * 4..6 * 4 + 4]);
    }

    #[test]
    fn uv_layout_to_prioritizes_split_mapped_arms_over_unsplit_waist_strip() {
        // Base 4x4 texture: left half (u0 < 0.5) is bright forearm skin (200, 160, 150);
        // right half (u0 >= 0.5) is dark reddish waist skin (120, 60, 50).
        let mut base_px = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let o = (y * 4 + x) * 4;
                if x < 2 {
                    base_px[o..o + 4].copy_from_slice(&[200, 160, 150, 255]);
                } else {
                    base_px[o..o + 4].copy_from_slice(&[120, 60, 50, 255]);
                }
            }
        }
        let base = Image { w: 4, h: 4, rgba: base_px, srgb: true };
        // Right-forearm triangle (split-mapped: u0 in [0.1, 0.4] -> u1 = 0.5 + u0/2 in [0.55, 0.70])
        let arm_tri = [
            ([0.10, 0.0], [0.55, 0.0]),
            ([0.40, 0.0], [0.70, 0.0]),
            ([0.40, 0.5], [0.70, 0.5]),
        ];
        // Un-split waistline-cull triangle appearing LATER in index order, overlapping the exact same UV1 region
        // with u1 == u0 in [0.55, 0.70] (which samples the dark reddish right half of base).
        let waist_tri = [
            ([0.55, 0.0], [0.55, 0.0]),
            ([0.70, 0.0], [0.70, 0.0]),
            ([0.70, 0.5], [0.70, 0.5]),
        ];
        let out = uv_layout_to(&base, &[arm_tri, waist_tri], 32, 16, 2);
        // Sample inside the overlapping region (u1 = 0.65 -> x = 20, v1 = 0.1 -> y = 1).
        let o = (1 * 32 + 20) * 4;
        assert!(
            out.rgba[o] >= 190 && out.rgba[o + 1] >= 150,
            "split-mapped forearm must win over later un-split waist tri, got {:?}",
            &out.rgba[o..o + 4]
        );
    }

    #[test]
    fn tiled_2x_space_repeats_uv0_decals_across_both_unfolded_udim_halves() {
        assert_eq!(Space::Tiled2X.place(0.125, 0.5), (0.25, 0.5));
        assert_eq!(Space::Tiled2X.place(0.625, 0.5), (0.25, 0.5));
        assert_eq!(Space::Tiled2X.place(0.375, 0.5), (0.75, 0.5));
        assert_eq!(Space::Tiled2X.place(0.875, 0.5), (0.75, 0.5));

        // 2x2 decal with red in its left half (u < 0.5) and transparent right half.
        let mut d_rgba = vec![0u8; 2 * 2 * 4];
        for y in 0..2 {
            d_rgba[(y * 2) * 4..(y * 2) * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
        let decal = std::sync::Arc::new(Image { w: 2, h: 2, rgba: d_rgba, srgb: true });

        // Both a whole-sheet (`is_sheet() == true`, identity uv+zone) and a transformed UV0 layer
        // must paint identically onto BOTH halves of an unfolded 2W x H canvas (16 x 8).
        for transformed in [false, true] {
            let mut canvas = Image { w: 16, h: 8, rgba: vec![0, 0, 0, 255].repeat(16 * 8), srgb: true };
            let mut l = layer();
            if transformed {
                l.uv = [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
            } else {
                assert!(l.is_sheet());
            }
            bake(&mut canvas, &[(&l, None)], &|_| Some(decal.clone()), None, Space::Tiled2X);
            // Left half (x = 0..8) and right half (x = 8..16) must be byte-for-byte identical,
            // with red painted in the left portion of each half and untouched black in the right portion.
            for y in 0..8 {
                let row = &canvas.rgba[y * 16 * 4..(y + 1) * 16 * 4];
                assert_eq!(&row[0..8 * 4], &row[8 * 4..16 * 4], "transformed={transformed} y={y}");
            }
            assert!(canvas.rgba[0] > 200 && canvas.rgba[8 * 4] > 200, "expected red in both halves");
            assert_eq!(canvas.rgba[7 * 4], 0, "expected right edge of left half untouched");
            assert_eq!(canvas.rgba[15 * 4], 0, "expected right edge of right half untouched");
        }
    }

    #[test]
    fn negative_v_udim_and_tiled_2y_space_unfold_vertical_halves() {
        let tris = [
            [([0.25, -0.75], [0.1, 0.5]), ([0.75, -0.75], [0.4, 0.5]), ([0.5, -0.25], [0.25, 0.75])],
            [([0.25, 0.25], [0.6, 0.5]), ([0.75, 0.25], [0.9, 0.5]), ([0.5, 0.75], [0.75, 0.75])],
        ];
        assert!(has_negative_v_udim(&tris));
        assert!(!has_negative_v_udim(&tris[1..]));
        assert!((unfold_udim_v(-0.75) - 0.125).abs() < 1e-6);
        assert!((unfold_udim_v(0.25) - 0.625).abs() < 1e-6);

        let src = Image { w: 2, h: 2, rgba: vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255], srgb: true };
        let tall = tile_image_2x_tall(&src);
        assert_eq!((tall.w, tall.h), (2, 4));
        assert_eq!(&tall.rgba[0..16], &tall.rgba[16..32]);

        assert_eq!(Space::Tiled2Y.place(0.5, 0.125), (0.5, 0.25));
        assert_eq!(Space::Tiled2Y.place(0.5, 0.625), (0.5, 0.25));
        assert_eq!(Space::Tiled2Y.place(0.5, 0.375), (0.5, 0.75));
        assert_eq!(Space::Tiled2Y.place(0.5, 0.875), (0.5, 0.75));

        // 2x2 decal with red in its top row (v < 0.5) and transparent bottom row.
        let mut d_rgba = vec![0u8; 2 * 2 * 4];
        for x in 0..2 {
            d_rgba[x * 4..x * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
        let decal = std::sync::Arc::new(Image { w: 2, h: 2, rgba: d_rgba, srgb: true });
        let mut canvas = Image { w: 8, h: 16, rgba: vec![0, 0, 0, 255].repeat(8 * 16), srgb: true };
        let l = layer();
        bake(&mut canvas, &[(&l, None)], &|_| Some(decal.clone()), None, Space::Tiled2Y);
        assert_eq!(&canvas.rgba[0..8 * 8 * 4], &canvas.rgba[8 * 8 * 4..16 * 8 * 4]);
        assert!(canvas.rgba[0] > 200 && canvas.rgba[(8 * 8) * 4] > 200);
        assert_eq!(canvas.rgba[(7 * 8) * 4], 0);
        assert_eq!(canvas.rgba[(15 * 8) * 4], 0);
    }

    #[test]
    fn skin_blend_melanin_absorption_and_transparent_record_buffer() {
        // Linear mask decal (G = 128 -> 0.5 stop 1, full alpha).
        let mask_decal = std::sync::Arc::new(Image {
            w: 4,
            h: 4,
            rgba: [0, 128, 0, 255].repeat(16),
            srgb: false,
        });
        let brown_skin = [99u8, 69, 57, 255];

        // 1) Cool dark-teal ink on dark brown skin with skin_blend = 0.915 must
        // filter through warm skin melanin into neutral dark charcoal (no cyan cast
        // and Blue strictly darker than bare skin).
        let mut skin_tat = Image { w: 4, h: 4, rgba: brown_skin.repeat(16), srgb: true };
        let mut l_tat = layer();
        l_tat.colours = [0xff43_8982, 0, 0];
        l_tat.opacity = 0.90;
        l_tat.skin_blend = 0.915;
        l_tat.record_name = 1;
        bake(&mut skin_tat, &[(&l_tat, None)], &|_| Some(mask_decal.clone()), None, Space::Part);
        let px = &skin_tat.rgba[0..4];
        assert!(
            px[0] <= 40 && px[1] <= 40 && px[2] <= 40 && px[2] < brown_skin[2] && px[0].abs_diff(px[2]) <= 10,
            "expected neutral dark charcoal ink on brown skin, got {px:?}"
        );

        // 2) Blend::Screen (0x0800_0000) inside a skin_blend > 0.0 record bakes
        // onto an empty transparent per-record buffer first, so it must NOT lighten
        // the underlying brown skin (single-layer Screen matches Normal on empty pixels).
        let mut skin_screen_tat = Image { w: 4, h: 4, rgba: brown_skin.repeat(16), srgb: true };
        let mut l_scr = l_tat.clone();
        l_scr.flags = 0x0800_0000;
        l_scr.record_name = 2;
        bake(&mut skin_screen_tat, &[(&l_scr, None)], &|_| Some(mask_decal.clone()), None, Space::Part);
        assert_eq!(
            &skin_screen_tat.rgba[0..4],
            px,
            "single-layer Screen inside skin_blend > 0 record must match Normal on empty canvas"
        );

        // 3) skin_blend == 0.0 (garments / opaque makeup) keeps direct compositing
        // intact: Blend::Screen lightens the base canvas as before.
        let mut garment_screen = Image { w: 4, h: 4, rgba: brown_skin.repeat(16), srgb: true };
        let mut l_garm = l_scr.clone();
        l_garm.skin_blend = 0.0;
        bake(&mut garment_screen, &[(&l_garm, None)], &|_| Some(mask_decal.clone()), None, Space::Part);
        assert!(
            garment_screen.rgba[0] >= brown_skin[0]
                && garment_screen.rgba[1] > brown_skin[1]
                && garment_screen.rgba[2] > brown_skin[2],
            "skin_blend == 0.0 Screen must preserve direct lightening, got {:?}",
            &garment_screen.rgba[0..4]
        );
    }

    #[test]
    fn uv3_to_uv1_skips_collapsed_fingernail_tris_and_blocks_gutter_and_waist_bleed() {
        // 32x16 UV3 canvas (`Space::BodyUpper` 2:1 aspect):
        // - Unsplit waist strip (`uv3 == uv0`) covers `u3 in [0.0..0.5], v3 in [0.0..0.5]`
        //   with valid UV1 coords `[0.8..0.9, 0.8..0.9]`.
        // - Split-mapped collapsed fingernail quad (`u3 = u0/2`) covers
        //   `u3 in [0.0..0.25], v3 in [0.0..0.5]` with collapsed UV1 at `(0.54, 0.50)`.
        // - Split-mapped non-collapsed back-of-hand quad (`u3 = u0/2`) sits right next to it
        //   at `u3 in [0.25..0.5], v3 in [0.0..0.5]` with valid UV1 `[0.1..0.3, 0.1..0.3]`.
        let (w, h) = (32, 16);
        let quad = |c: [([f32; 2], [f32; 2], [f32; 2]); 4]| -> [[([f32; 2], [f32; 2], [f32; 2]); 3]; 2] {
            [[c[0], c[1], c[2]], [c[0], c[2], c[3]]]
        };
        let waist = quad([
            ([0.05, 0.0], [0.05, 0.0], [0.80, 0.80]),
            ([0.50, 0.0], [0.50, 0.0], [0.90, 0.80]),
            ([0.50, 0.5], [0.50, 0.5], [0.90, 0.90]),
            ([0.05, 0.5], [0.05, 0.5], [0.80, 0.90]),
        ]);
        let nail = quad([
            ([0.0, 0.0], [0.0, 0.0], [0.5400, 0.5000]),
            ([0.5, 0.0], [0.25, 0.0], [0.5401, 0.5000]),
            ([0.5, 0.5], [0.25, 0.5], [0.5401, 0.5001]),
            ([0.0, 0.5], [0.0, 0.5], [0.5400, 0.5001]),
        ]);
        let hand = quad([
            ([0.5, 0.0], [0.25, 0.0], [0.10, 0.10]),
            ([1.0, 0.0], [0.50, 0.0], [0.30, 0.10]),
            ([1.0, 0.5], [0.50, 0.5], [0.30, 0.30]),
            ([0.5, 0.5], [0.25, 0.5], [0.10, 0.30]),
        ]);
        let mut tris = Vec::new();
        // Deliberately place waist AFTER nail/hand to verify 2-pass priority.
        tris.extend_from_slice(&nail);
        tris.extend_from_slice(&hand);
        tris.extend_from_slice(&waist);

        let mut map = UvMap::new_body_upper_uv3_to_uv1(w, h, &tris);
        let all_uv3: Vec<[[f32; 2]; 3]> = tris.iter().map(|t| [t[0].1, t[1].1, t[2].1]).collect();
        map.dilate_gutters(&all_uv3, 4);

        // Inside collapsed fingernail (x=4, y=4, u3=0.14): must stay `None` (no waist bleed,
        // no gutter dilation from adjacent hand quad).
        assert_eq!(map.uv[4 * w + 4], None, "collapsed UV1 fingernail texel must remain None");
        // Immediately next to the nail/hand seam on the nail side (x=7, y=4): still `None`
        // because all UV3 triangles (including nails) were passed as `occupied_tris`.
        assert_eq!(map.uv[4 * w + 7], None, "gutter dilation must not bleed into collapsed fingernail island");
        // Inside back-of-hand quad (x=12, y=4): must carry hand's UV1 (~0.20, ~0.21), NOT waist's (0.85, 0.85).
        let hand_uv = map.uv[4 * w + 12].expect("non-collapsed hand must map to UV1");
        assert!(hand_uv[0] < 0.35 && hand_uv[1] < 0.35, "hand must win over waist strip, got {hand_uv:?}");
        // Uncovered gutter just below the hand (x=12, y=9): dilated from the hand island.
        let gut_uv = map.uv[9 * w + 12].expect("uncovered gutter outside hand must be dilated");
        assert!(gut_uv[0] < 0.35 && gut_uv[1] < 0.35, "dilated gutter should carry hand UV1, got {gut_uv:?}");
    }

    #[test]
    fn layer_uv_mapped_pair_checks_zone_in_record_uv1_and_samples_composed_carry_uv() {
        // 8x8 UV3 canvas: left half (`x < 4`) maps to record UV1 `(0.25, 0.25)` (inside zone
        // `[0.0..0.5]^2`), right half (`x >= 4`) maps to record UV1 `(0.75, 0.75)` (outside zone).
        // A projection map (`UV1 -> carry`) maps UV1 `(0.25, 0.25)` -> carry `(0.5, 0.5)` where
        // the red decal sits, and maps `(0.75, 0.75)` -> carry `(0.5, 0.5)` too so ONLY the
        // `record` zone check distinguishes left vs right!
        let (w, h) = (8, 8);
        let mut rec_uv = vec![None; w * h];
        for y in 0..h {
            for x in 0..w {
                rec_uv[y * w + x] = Some(if x < 4 { [0.25, 0.25] } else { [0.75, 0.75] });
            }
        }
        let record_map = UvMap { w, h, uv: rec_uv };
        let proj_map = UvMap { w, h, uv: vec![Some([0.5, 0.5]); w * h] };
        let composed = record_map.compose(&proj_map);
        assert_eq!(composed.uv[0], Some([0.5, 0.5]));

        let mut l = layer();
        // Record zone maps UV1 `[0.0..0.5]^2` -> `[0..1]^2` (rejecting UV1 `0.75`).
        l.zone = [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 1.0]];
        l.textures[0] = 1;
        l.colours = [0; 3];
        let red = std::sync::Arc::new(Image { w: 4, h: 4, rgba: [255, 0, 0, 255].repeat(16), srgb: true });

        let mut skin = Image { w: w as u32, h: h as u32, rgba: [40, 80, 120, 255].repeat(w * h), srgb: true };
        let luv = LayerUv::MappedPair { record: &record_map, layer: &composed };
        let skipped = bake_mapped(&mut skin, &[(&l, None)], &[None], &[luv], &|_| Some(red.clone()), None, Space::BodyUpper);
        assert_eq!(skipped, Skipped::default());
        // Left half (`record` UV1 inside zone): painted red.
        assert_eq!(&skin.rgba[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3], &[255, 0, 0]);
        // Right half (`record` UV1 outside zone): untouched despite `composed` carry UV being (0.5, 0.5).
        assert_eq!(&skin.rgba[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3], &[40, 80, 120]);
    }

    #[test]
    fn layer_uv_mapped_space_places_non_projected_body_upper_layers_via_uv1() {
        // Non-projected `Space::BodyUpper` layer placed in the right-side half (`u_space in [1.0..2.0]`,
        // i.e. `u1 in [0.5..1.0]` since `Space::BodyUpper.place(u1, v1) = (2 * u1, v1)`).
        // On a UV3 canvas, pixel `(1, 4)` has `tu = 0.1875` (left half of UV3) but its `uv3_to_uv1`
        // points to `u1 = 0.75` (`2 * 0.75 = 1.5`, inside the layer's `[1.0..2.0]` zone), while
        // pixel `(6, 4)` has `tu = 0.8125` but `uv3_to_uv1` = `None` (collapsed fingernail).
        let (w, h) = (8, 8);
        let mut uv_vec = vec![None; w * h];
        for y in 0..h {
            for x in 0..4 {
                uv_vec[y * w + x] = Some([0.75, 0.5]);
            }
        }
        let u3_1 = UvMap { w, h, uv: uv_vec };
        let mut l = layer();
        // Zone maps `[1.0..2.0] x [0..1]` -> `[0..1]^2` (non-sheet).
        l.zone = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 1.0]];
        l.textures[0] = 1;
        l.colours = [0; 3];
        let green = std::sync::Arc::new(Image { w: 4, h: 4, rgba: [0, 220, 0, 255].repeat(16), srgb: true });

        let mut skin = Image { w: w as u32, h: h as u32, rgba: [100, 100, 100, 255].repeat(w * h), srgb: true };
        let skipped = bake_mapped(&mut skin, &[(&l, None)], &[None], &[LayerUv::MappedSpace(&u3_1)], &|_| Some(green.clone()), None, Space::BodyUpper);
        assert_eq!(skipped, Skipped::default());
        assert_eq!(&skin.rgba[(4 * w + 1) * 4..(4 * w + 1) * 4 + 3], &[0, 220, 0], "MappedSpace must double u1 from UV3->UV1 map");
        assert_eq!(&skin.rgba[(4 * w + 6) * 4..(4 * w + 6) * 4 + 3], &[100, 100, 100], "None UV3->UV1 pixel must stay untouched");
    }
}
