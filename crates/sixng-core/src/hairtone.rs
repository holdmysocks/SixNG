//! Hair colour presets: what a character's hair, brows, lashes and beard
//! are coloured with.
//!
//! A wardrobe hair item (`wardrobe`, struct `f795e8ba`) names a preset with
//! tag `f7b14eb8`, itself or through its parents. The presets are records of
//! struct `6f03dd54` in one PSO of data.rpf (the appearance library, which
//! also holds the eye, skin and skin-overlay presets): 121 of them. A preset
//! stores
//!
//! * two colours (`143a8221` and `88466a37`, RGBA bytes with red first),
//! * a texture (`00557ff5`: 13 presets name one of two 256 x 256 noise
//!   textures, the rest none),
//! * seven numbers and a flag (`e7dff641`: set on the 87 presets whose two
//!   colours are white; what they are for is not decoded).
//!
//! The item's own tint bytes are placeholders on story characters (palette
//! `ped_tint_generic_clean`, rows 0, 0, 0: checked on 196 hair items of 70
//! characters, all of which name a preset), so the preset is where their
//! hair colour is. The presets story characters use are dark, low values
//! (black hair is 1, 1, 1; brown about 19, 13, 10), as a hair shader that
//! scatters light wants them; others are blonde, red, orange, green and teal.
//!
//! Not decoded: how the game mixes the two colours (here: by the noise
//! texture at the strand's root UV, an inference from the preset naming a
//! noise texture and a tiling-like number), and what the seven numbers are.
//!
//! The table is built once from the data.rpf index and cached as
//! `<work>/index/hair_presets.json`.

use crate::meta7a::field_name;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Struct of a preset record.
pub const PRESET: u32 = 0x6f03_dd54;
/// Wardrobe tag whose value is the preset name of a hair item.
pub const TAG: u32 = 0xf7b1_4eb8;
/// The number that looks like the tiling of the noise texture (1 to 10).
pub const TILING: &str = "a43cad33";
/// Struct of a set: four references to presets, one per strand variant.
pub const SET: u32 = 0xcb83_80c7;
/// Struct of a painted hair layer of the head skin (the hair colour on the
/// scalp under the strands, the brows under the brow strands): a mask, a
/// direction map, a detail texture, a normal map and numbers. 642 records
/// in the appearance library. The head's own pixel program draws the
/// layers (read from the game's code by the shader archive work).
pub const UNDER: u32 = 0x7fc5_6571;
/// Struct of a layer set: four slots, each a reference to a layer. A hair
/// item's set has the name of its placeholder (joaat of the drawable name
/// without `_full`, the item's tag `023e5a2f`). Slot i is coloured by
/// preset i of the item's colour preset set ([`SET`], tag `f7b14eb8`).
pub const UNDER_SET: u32 = 0x1e87_5c1c;
const VERSION: u32 = 7;

/// One painted hair layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnderLayer {
    /// Slot of the layer set (0..3).
    pub slot: usize,
    /// Body zone (`229ac1bf`: 0 = head, 1 = upper body + nipples, 2 = lower body + genitals).
    #[serde(default)]
    pub zone: u8,
    /// Mask (green: density), direction map (red, green), detail texture
    /// (red: colour mix, blue: alpha); store hashes.
    pub mask: u64,
    pub direction: u64,
    pub detail: u64,
    /// Density runs from `lo` (`03a9e780`) to `hi` (`0a43bed0`) of the mask's green.
    pub lo: f32,
    pub hi: f32,
    /// `ef2774fe`: how much the detail texture breaks the density up.
    pub strength: f32,
    /// `a025b3e6`: tiles of the detail texture's hex grid.
    pub tile: f32,
    /// `uvScale`: scale of the detail texture inside a tile.
    pub detail_scale: f32,
    /// `dc786517`: weight of the layer in the colour.
    pub opacity: f32,
    /// `e7b37fd7`: the layer lies in the head's fourth texture coordinate set (scalp), not the third (face).
    pub other_uv: bool,
    /// `d7096b7a`, `bc503608`: mirror the detail texture's U / V where the direction points to +x.
    #[serde(default)]
    pub mirror: [bool; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// First and second colour as stored (sRGB bytes).
    pub a: [u8; 3],
    pub b: [u8; 3],
    /// Texture the preset names (0 when none).
    pub texture: u64,
    /// `e7dff641`.
    pub flag: bool,
    /// The preset's numbers by field (hex hash, or the name where known).
    pub values: BTreeMap<String, f32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Table {
    version: u32,
    /// Preset name hash (hex) -> preset.
    pub presets: BTreeMap<String, Preset>,
    /// Set name hash (hex) -> the preset names (hex) of strand variants 0..3.
    /// The game's strand generation gives every strand a 2-bit variant
    /// (`hairgen`), and a set names the colour ramp of each. Sets have the
    /// names of the presets; most name one or two distinct presets.
    #[serde(default)]
    pub sets: BTreeMap<String, [String; 4]>,
    /// Layer set name hash (hex) -> its painted hair layers.
    #[serde(default)]
    pub under: BTreeMap<String, Vec<UnderLayer>>,
}

fn rgb(v: &Value) -> [u8; 3] {
    let c = v.as_u64().unwrap_or(0) as u32;
    [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}

/// Read a PSO texture-reference sub-struct (`fd0b85d1`): returns the 64-bit
/// texture hash when its `enable` flag (`0x91053a31`) is `true`, else `0`.
/// Resolves `0x91053a31` via `field_name` (with hex and `"enable"` fallbacks)
/// so fresh installs without a field-name dictionary still read every layer.
fn tex_ref_hash(m: &Value) -> u64 {
    const ENABLE: u32 = 0x9105_3a31;
    let enabled = m
        .get(field_name(ENABLE))
        .or_else(|| m.get("91053a31"))
        .or_else(|| m.get("enable"))
        .and_then(Value::as_bool)
        == Some(true);
    if !enabled {
        return 0;
    }
    m["name"].as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0)
}

/// One preset from its decoded record.
pub fn preset(v: &Value) -> Preset {
    let tex = &v[field_name(0x0055_7ff5)];
    let texture = tex_ref_hash(tex);
    let skip = [field_name(0x143a_8221), field_name(0x8846_6a37)];
    let values = v.as_object().into_iter().flatten().filter(|(k, x)| x.is_f64() && !skip.contains(k)).filter_map(|(k, x)| Some((k.clone(), x.as_f64()? as f32))).collect();
    Preset { a: rgb(&v[field_name(0x143a_8221)]), b: rgb(&v[field_name(0x8846_6a37)]), texture, flag: v[field_name(0xe7df_f641)].as_bool().unwrap_or(false), values }
}

impl Table {
    /// The presets of a decoded PSO (`Pso::to_json`).
    pub fn add(&mut self, pso_json: &Value) {
        let (suffix, set) = (format!("{PRESET:08x}"), format!("{SET:08x}"));
        let of = |s: u32| {
            let end = format!("{s:08x}");
            pso_json["objects"].as_object().into_iter().flatten().filter(move |(k, _)| k.ends_with(&end)).flat_map(|(_, v)| v.as_array().into_iter().flatten())
        };
        let layers: std::collections::HashMap<u32, &Value> = of(UNDER).filter_map(|o| Some((o["name"].as_u64()? as u32, o))).collect();
        for s in of(UNDER_SET) {
            let Some(n) = s["name"].as_u64() else { continue };
            let mut v = Vec::new();
            for (slot, h) in [0x115f_f942u32, 0xb308_b4a8, 0xc13c_74b5, 0xeda9_786c].into_iter().enumerate() {
                let Some(l) = s[field_name(h)]["name"].as_u64().and_then(|n| layers.get(&(n as u32))) else { continue };
                let tex = |k: String| tex_ref_hash(&l[k]);
                let num = |h: u32, d: f32| l[field_name(h)].as_f64().map_or(d, |x| x as f32);
                let (mask, direction, detail) = (tex(field_name(crate::meta7a::joaat("mask"))), tex(field_name(0x3395_c260)), tex(field_name(0x3804_9c16)));
                // the game skips a layer without one of the three
                if mask != 0 && direction != 0 && detail != 0 {
                    let zone = l
                        .get(field_name(0x229a_c1bf))
                        .or_else(|| l.get("229ac1bf"))
                        .and_then(Value::as_u64)
                        .or_else(|| s.get(field_name(0x229a_c1bf)).or_else(|| s.get("229ac1bf")).and_then(Value::as_u64))
                        .unwrap_or(0) as u8;
                    v.push(UnderLayer { slot, zone, mask, direction, detail, lo: num(0x03a9_e780, 0.1), hi: num(0x0a43_bed0, 0.9), strength: num(0xef27_74fe, 1.0), tile: num(0xa025_b3e6, 20.0), detail_scale: num(0x8391_6844, 10.0), opacity: num(0xdc78_6517, 1.0), other_uv: l[field_name(0xe7b3_7fd7)].as_bool().unwrap_or(false), mirror: [0xd709_6b7au32, 0xbc50_3608].map(|h| l[field_name(h)].as_bool().unwrap_or(false)) });
                }
            }
            if !v.is_empty() {
                self.under.insert(format!("{:08x}", n as u32), v);
            }
        }
        for (k, objs) in pso_json["objects"].as_object().into_iter().flatten() {
            if k.ends_with(&set) {
                for o in objs.as_array().into_iter().flatten() {
                    let r = [0x115f_f942u32, 0xb308_b4a8, 0xc13c_74b5, 0xeda9_786c].map(|h| format!("{:08x}", o[field_name(h)]["name"].as_u64().unwrap_or(0) as u32));
                    if let Some(n) = o["name"].as_u64() {
                        self.sets.insert(format!("{:08x}", n as u32), r);
                    }
                }
            }
            if !k.ends_with(&suffix) {
                continue;
            }
            for o in objs.as_array().into_iter().flatten() {
                if let Some(n) = o["name"].as_u64() {
                    self.presets.insert(format!("{:08x}", n as u32), preset(o));
                }
            }
        }
    }

    /// The painted hair layers of a layer set (a hair item's placeholder name).
    pub fn under_layers(&self, set: u32) -> &[UnderLayer] {
        self.under.get(&format!("{set:08x}")).map_or(&[], |v| v.as_slice())
    }

    /// The colour preset of slot `slot` of a preset set (the set's own name where the set is missing).
    pub fn slot_preset(&self, set: u32, slot: usize) -> Option<&Preset> {
        let key = format!("{set:08x}");
        self.sets.get(&key).and_then(|s| self.presets.get(&s[slot.min(3)])).or_else(|| self.presets.get(&key))
    }

    pub fn get(&self, name: u32) -> Option<&Preset> {
        self.presets.get(&format!("{name:08x}"))
    }

    /// The presets of strand variants 0..3 of a hair item's set (the
    /// preset of the same name where the set or a reference is missing).
    pub fn variants(&self, name: u32) -> Option<[Preset; 4]> {
        let own = self.get(name)?;
        let key = format!("{name:08x}");
        Some([0, 1, 2, 3].map(|i| self.sets.get(&key).and_then(|s| self.presets.get(&s[i])).unwrap_or(own).clone()))
    }

    /// The table, read from the work directory, or built from the data.rpf
    /// index and written there (a few seconds, once).
    pub fn load_or_build(ws: &crate::export::Workspace) -> Result<Table, String> {
        let p = path(ws);
        if let Some(t) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Table>(&b).ok()).filter(|t| t.version == VERSION) {
            return Ok(t);
        }
        let a = ws.resolve("data").map_err(|e| format!("{e:#}"))?;
        let aix = ws.load_index(&a).map_err(|e| format!("data.rpf index: {e:#}; index data.rpf first"))?;
        let mut t = Table { version: VERSION, ..Default::default() };
        for e in aix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso) {
            let Ok(b) = crate::scan::read_entry(&a.path, e) else { continue };
            if let Some(pso) = crate::pso::parse(&b).filter(|p| p.structs.contains_key(&PRESET)) {
                t.add(&pso.to_json());
            }
        }
        if t.presets.is_empty() {
            return Err("no hair presets found in data.rpf".into());
        }
        if let Ok(b) = serde_json::to_vec(&t) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = crate::atomic::write(p, b);
        }
        Ok(t)
    }
}

pub fn path(ws: &crate::export::Workspace) -> PathBuf {
    ws.work.join("index").join("hair_presets.json")
}

/// A stored colour as a viewer without a hair light-scattering model can
/// show it (sRGB): the square root of each channel. A display choice, not
/// the game's shading: the stored values are the dark colours a scattering
/// hair shader takes (brown hair is about 19, 13, 10), and drawn as they
/// are every natural colour is close to black.
pub fn display(c: [u8; 3]) -> [u8; 3] {
    c.map(|x| ((x as f32 / 255.0).sqrt() * 255.0 + 0.5) as u8)
}

/// A noise texture of the presets: one grey value per pixel.
#[derive(Debug, Clone)]
pub struct Noise {
    pub w: usize,
    pub h: usize,
    pub v: Vec<u8>,
}

impl Noise {
    /// Value at a UV (wrapping, nearest pixel), 0..1.
    pub fn at(&self, uv: [f32; 2]) -> f32 {
        if self.w == 0 || self.h == 0 {
            return 0.5;
        }
        let f = |x: f32, n: usize| ((x.rem_euclid(1.0) * n as f32) as usize).min(n - 1);
        self.v[f(uv[1], self.h) * self.w + f(uv[0], self.w)] as f32 / 255.0
    }

    /// The texture of a preset from the game's texture stores.
    pub fn load(game: &Path, texture: u64) -> Option<Noise> {
        let (store, t) = crate::ttpf::global(game).get(texture)?;
        let data = store.data(t).ok()?;
        let (rgba, w, h) = crate::ttpf::decode_rgba(t, &data, 0).ok()?;
        Some(Noise { w: w as usize, h: h as usize, v: rgba.chunks_exact(4).map(|p| p[0]).collect() })
    }
}

/// The colour of one strand (sRGB, for display): the two colours mixed by
/// `n` (0..1, the noise value at the strand's root), the first colour where
/// the noise is bright. Which colour the game puts where is not decoded.
pub fn strand(p: &Preset, n: f32) -> [u8; 3] {
    let (a, b) = (display(p.a), display(p.b));
    let n = n.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| (a[i] as f32 * n + b[i] as f32 * (1.0 - n) + 0.5) as u8)
}

/// The colour of a ramp at `t` (0 root, 1 tip), 0..1 per channel: the two
/// colours blended the way the game's ramp bake blends its colour stops
/// (raised to 2.4, mixed, back by 1 / 2.4; read from the game's code by
/// the shader archive work). The bake takes four colours and a curve from
/// a record that was not found; `color1` at the root to `color2` at the
/// tip, on a straight line, is a stand-in.
pub fn ramp(a: [u8; 3], b: [u8; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| {
        let (x, y) = ((a[i] as f32 / 255.0).powf(2.4), (b[i] as f32 / 255.0).powf(2.4));
        (x + (y - x) * t).powf(1.0 / 2.4)
    })
}

/// A parameter ramp of the game's hair ramp files (binary XML in the packs
/// archive; found and parsed by the shader archive work): four numbers and
/// four curves along the strand. The game bakes one row of its parameter
/// atlas from it, and the strand shader reads that row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamRamp {
    /// First number: about 0.0001 to 0.0003, read as the strand width in metres.
    pub width: f32,
    /// Numbers 2, 3, 4: the multipliers of curves B, C and D.
    pub mul: [f32; 3],
    /// Curves A, B, C, D: ten (x, y) pairs each.
    pub curves: [[f32; 20]; 4],
}

/// A ramp curve at `x` (0 root, 1 tip): its ten points are three cubic
/// Bezier segments sharing end points, evaluated as y at x. Unused trailing
/// segments are stored as (1, 1) points.
pub fn curve(c: &[f32; 20], x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let p = |i: usize| (c[2 * i], c[2 * i + 1]);
    let bez = |a: f32, b: f32, d: f32, e: f32, t: f32| {
        let u = 1.0 - t;
        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * d + t * t * t * e
    };
    for s in 0..3 {
        let (p0, p1, p2, p3) = (p(3 * s), p(3 * s + 1), p(3 * s + 2), p(3 * s + 3));
        if x > p3.0 && s < 2 && p(3 * s + 6).0 > p3.0 {
            continue;
        }
        // x(t) by bisection (the x control points do not always rise)
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let m = 0.5 * (lo + hi);
            if bez(p0.0, p1.0, p2.0, p3.0, m) < x {
                lo = m;
            } else {
                hi = m;
            }
        }
        return bez(p0.1, p1.1, p2.1, p3.1, 0.5 * (lo + hi));
    }
    c[19]
}

impl ParamRamp {
    /// What the strand shader gets at `t` along the strand: the roughness
    /// value g0 (number 2 x curve B), the fill of the unlit side (number 3 x
    /// curve C), the profile scale (number 4 x curve D) and the coverage
    /// (curve A).
    pub fn at(&self, t: f32) -> [f32; 4] {
        [self.mul[0] * curve(&self.curves[1], t), self.mul[1] * curve(&self.curves[2], t), self.mul[2] * curve(&self.curves[3], t), curve(&self.curves[0], t)]
    }

    /// One record of a parsed ramp file as JSON: `fields` 05..08 and `curves`.
    pub fn from_json(v: &Value) -> Option<ParamRamp> {
        let f = |k: &str| v["fields"][k].as_f64().map(|x| x as f32);
        let cs = v["curves"].as_array()?;
        let mut curves = [[1.0f32; 20]; 4];
        for (i, c) in cs.iter().take(4).enumerate() {
            for (j, x) in c.as_array()?.iter().take(20).enumerate() {
                curves[i][j] = x.as_f64()? as f32;
            }
        }
        Some(ParamRamp { width: f("05")?, mul: [f("06")?, f("07")?, f("08")?], curves })
    }
}

/// A colour ramp of the game's hair ramp files: four colour stops and one
/// curve. The game bakes 16 texels of its colour atlas from it per strand
/// variant (the bake is read from the game's code by the shader archive
/// work): v = curve(t); the stops, raised to 2.4, are mixed as a four-stop
/// gradient over v; the result goes back by 1 / 2.4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColourRamp {
    /// The four stops, 0..1 per channel as stored.
    pub stops: [[f32; 3]; 4],
    pub curve: [f32; 20],
}

impl ColourRamp {
    /// The atlas colour at `t` along the strand (0 root, 1 tip).
    pub fn at(&self, t: f32) -> [f32; 3] {
        let v = curve(&self.curve, t).clamp(0.0, 1.0);
        let w = [(3.0 * v).clamp(0.0, 1.0), (3.0 * v - 1.0).clamp(0.0, 1.0), (3.0 * v - 2.0).clamp(0.0, 1.0)];
        [0, 1, 2].map(|c| {
            let g = |i: usize| self.stops[i][c].max(0.0).powf(2.4);
            let x = g(0) + (g(1) - g(0)) * w[0];
            let x = x + (g(2) - x) * w[1];
            let x = x + (g(3) - x) * w[2];
            x.powf(1.0 / 2.4)
        })
    }

    /// One record of a parsed colour ramp file as JSON: `colours` (four
    /// RGB triples, 0..1) and `curve` (ten (x, y) pairs).
    pub fn from_json(v: &Value) -> Option<ColourRamp> {
        let mut stops = [[0.0f32; 3]; 4];
        for (i, c) in v["colours"].as_array()?.iter().take(4).enumerate() {
            for (j, x) in c.as_array()?.iter().take(3).enumerate() {
                stops[i][j] = x.as_f64()? as f32;
            }
        }
        let mut curve = [1.0f32; 20];
        for (i, p) in v["curve"].as_array()?.iter().take(10).enumerate() {
            curve[2 * i] = p[0].as_f64()? as f32;
            curve[2 * i + 1] = p[1].as_f64()? as f32;
        }
        Some(ColourRamp { stops, curve })
    }
}

/// The game's hair and fur strand tables as parsed from its four ramp files
/// (colour ramps, colour sets, parameter ramps, parameter sets), from one
/// JSON of those four maps keyed by name.
///
/// A hair or fur asset names a colour set and a parameter set (asset
/// catalogue properties 960033653 and 2259149558: the joaat of the set's
/// lower-case name); a wardrobe hair item names a colour set with tag
/// `f7b14eb8`. A set gives one ramp to each of the four strand variants.
/// Field names of a parameter ramp, with what the game's bake puts in its
/// parameter atlas: Roughness x its curve (red: the roughness value g0),
/// BinormalRoughness x its curve (green: the profile), Translucency x its
/// curve (blue: the fill of the unlit side), the Thickness curve (alpha);
/// Thickness is the strand width in metres.
#[derive(Debug, Clone, Default)]
pub struct StrandData {
    colour_sets: std::collections::HashMap<u32, [ColourRamp; 4]>,
    colour_set_names: std::collections::BTreeMap<String, u32>,
    colour_set_by_hash: std::collections::HashMap<u32, String>,
    param_sets: std::collections::HashMap<u32, [ParamRamp; 4]>,
    param_flags: std::collections::HashMap<u32, (bool, f32)>,
}

fn pairs20(v: &Value) -> Option<[f32; 20]> {
    let mut c = [1.0f32; 20];
    for (i, p) in v.as_array()?.iter().take(10).enumerate() {
        c[2 * i] = p[0].as_f64()? as f32;
        c[2 * i + 1] = p[1].as_f64()? as f32;
    }
    Some(c)
}

impl StrandData {
    /// From the JSON of the four tables. Sets with a slot whose ramp has
    /// no record are left out.
    pub fn from_json(v: &Value) -> StrandData {
        let hash = |r: &Value| r["hash"].as_str().and_then(|h| u32::from_str_radix(h, 16).ok());
        let pramp = |r: &Value| -> Option<ParamRamp> {
            let f = |k: &str| r[k].as_f64().map(|x| x as f32);
            Some(ParamRamp { width: f("Thickness")?, mul: [f("Roughness")?, f("Translucency")?, f("BinormalRoughness")?], curves: [pairs20(&r["ThicknessCurve"])?, pairs20(&r["RoughnessCurve"])?, pairs20(&r["TranslucencyCurve"])?, pairs20(&r["BinormalRoughnessCurve"])?] })
        };
        let mut d = StrandData::default();
        for (name, s) in v["colour_sets"].as_object().into_iter().flatten() {
            let ramps: Vec<ColourRamp> = s["colours"].as_array().into_iter().flatten().filter_map(|n| ColourRamp::from_json(&v["colour_ramps"][n.as_str()?])).collect();
            if let (Some(h), Ok(r)) = (hash(s), <[ColourRamp; 4]>::try_from(ramps)) {
                d.colour_sets.insert(h, r);
                d.colour_set_names.insert(name.clone(), h);
                d.colour_set_by_hash.entry(h).or_insert_with(|| name.clone());
            }
        }
        for s in v["parameter_sets"].as_object().into_iter().flat_map(|m| m.values()) {
            let ramps: Vec<ParamRamp> = s["materials"].as_array().into_iter().flatten().filter_map(|n| pramp(&v["parameter_ramps"][n.as_str()?])).collect();
            if let (Some(h), Ok(r)) = (hash(s), <[ParamRamp; 4]>::try_from(ramps)) {
                d.param_sets.insert(h, r);
                d.param_flags.insert(h, (s["UseStandardBsdf"].as_bool().unwrap_or(false), (s["FresnelScale"].as_f64().unwrap_or(255.0) as f32 / 255.0).clamp(0.0, 1.0)));
            }
        }
        d
    }

    /// The colour ramps of the four strand variants of a colour set, by the
    /// set's name hash.
    pub fn colour_set(&self, name: u32) -> Option<&[ColourRamp; 4]> {
        self.colour_sets.get(&name)
    }

    /// Original `hair_tables.json` colour-set name for a hash, if present.
    pub fn colour_set_name(&self, hash: u32) -> Option<&str> {
        self.colour_set_by_hash.get(&hash).map(String::as_str)
    }

    /// All loaded `(name, hash)` colour-set entries in deterministic sorted order.
    pub fn colour_set_names(&self) -> Vec<(&str, u32)> {
        self.colour_set_names.iter().map(|(k, &v)| (k.as_str(), v)).collect()
    }

    /// Lookup a colour set by exact (case-insensitive) `hair_tables.json` name.
    pub fn colour_set_by_name(&self, name: &str) -> Option<(u32, &[ColourRamp; 4])> {
        let (&h, ramps) = self
            .colour_set_names
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, h)| Some((h, self.colour_sets.get(h)?)))?;
        Some((h, ramps))
    }

    /// The parameter ramps of the four strand variants of a parameter set.
    pub fn param_set(&self, name: u32) -> Option<&[ParamRamp; 4]> {
        self.param_sets.get(&name)
    }

    /// Of a parameter set: whether its strands are lit by the standard
    /// lighting (UseStandardBsdf: lighting type 0; else the hair lighting,
    /// type 6), and its raw `FresnelScale / 255` reflectance scale in `0..=1`
    /// on keratin `F0 = 0.046461` (`PS_HairStrandGBuffer` writes unclamped
    /// `F0`; `TL_PS_PBR_MATERIAL_HAIR` floors the scale at `0.5` for ambient
    /// environment specular only).
    pub fn param_flags(&self, name: u32) -> Option<(bool, f32)> {
        self.param_flags.get(&name).copied()
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.colour_sets.len(), self.param_sets.len())
    }
}

/// A value in 0..1 for strand `i`, for presets that name no noise texture.
pub fn scatter(i: usize) -> f32 {
    let mut x = (i as u32).wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    (x & 0xffff) as f32 / 65535.0
}

/// A painted hair layer of the head skin with its two linear colours: the hair
/// colour the game draws on the scalp under the strands, and the brows/beard
/// under facial strands.
#[derive(Debug, Clone)]
pub struct UnderPaint {
    /// Outfit slot name (`"hair"`, `"brows"`, `"beard"`, …), empty if unknown.
    pub slot_name: String,
    pub layer: UnderLayer,
    /// The two colours of the layer's preset (linear: the game takes the bytes / 255 as they are).
    pub a: [f32; 3],
    pub b: [f32; 3],
}

/// True when a strand hair slot belongs on the head mesh (scalp, brows,
/// lashes, beard/stubble), as opposed to body-hair slots (`chesthairfull`,
/// `leghairfull`, `armpithair*`, `genitalhair*`, `body hair`) whose under-layer
/// masks live in body UVs and must not be painted onto the head diffuse.
pub fn is_head_hair_slot(slot: &str) -> bool {
    matches!(slot, "hair" | "brows" | "lashes" | "beard" | "chin" | "chops" | "stubble")
}

/// Body skin zone (`229ac1bf` in the appearance library PSO) of a ped part
/// drawable / slot:
/// - `0`: head (`head`)
/// - `1`: upper body (`body upper`, `nipples`, `hand_*`, `bodynipples*`)
/// - `2`: lower body (`body lower`, `genitals`, `feet_*`, `bodygenitals*`)
pub fn part_skin_zone(drawable: &str, slot: &str) -> Option<u8> {
    if slot == "head" || crate::headskin::is_head(drawable) {
        return Some(0);
    }
    let low = drawable.to_ascii_lowercase();
    let word = crate::pedlook::item_word(&low);
    if matches!(slot, "body upper" | "nipples") || word == "hand" || word.starts_with("bodynipples") {
        return Some(1);
    }
    if matches!(slot, "body lower" | "genitals") || word == "feet" || word.starts_with("bodygenitals") {
        return Some(2);
    }
    None
}

/// Map a strand slot name (`"hair"`, `"brows"`, `"lashes"`, `"beard"`,
/// `"body hair"`) to its wardrobe outfit category hash hex
/// (`pedlook::Outfit::strand_colours`).
pub fn slot_category_hex(slot: &str) -> Option<&'static str> {
    match slot {
        "hair" => Some("864b03ae"),
        "brows" => Some("7c50ad43"),
        "lashes" => Some("83a664e7"),
        "beard" => Some("44d2709f"),
        "body hair" => Some("a228cc57"),
        _ => None,
    }
}

/// Map a wardrobe hair-colour family tag (`0x7b0e292d`, e.g. `joaat("grey")`,
/// `joaat("blonde")`, `joaat("red")`) to a fallback `hairtone::Table` preset
/// hash when `hair_tables.json` (`StrandData`) is unavailable (e.g. non-TOC
/// installs) and the outfit's `strand_colours` set is not in `hair_presets.json`.
pub fn family_fallback_preset(family_hash: u32) -> Option<u32> {
    use crate::meta7a::joaat;
    if family_hash == joaat("grey") || family_hash == joaat("gray") || family_hash == joaat("white") {
        Some(joaat("gray_light_000"))
    } else if family_hash == joaat("blonde") || family_hash == joaat("blond") {
        Some(joaat("blonde_golden_000"))
    } else if family_hash == joaat("red") || family_hash == joaat("ginger") || family_hash == joaat("redhead") || family_hash == joaat("auburn") {
        Some(joaat("red_light_000"))
    } else if family_hash == joaat("black") {
        Some(joaat("black_jet_000"))
    } else {
        None
    }
}

fn srgb_to_lin(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn lin_to_srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn f32_rgb_to_u8(c: [f32; 3]) -> [u8; 3] {
    c.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// One entry in the unified hair-colour preset catalog (combining localized
/// Barbershop dye names, `hair_tables.json` colour sets, and `ped_tint_hair`
/// palette rows).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HairColourPreset {
    /// Stable identifier (8-hex colour-set/preset hash, or `palette:NN`).
    pub id: String,
    /// 32-bit colour-set or preset hash (`0` for palette-only entries).
    pub hash: u32,
    /// Human-readable display name (localized Barbershop dye name where known,
    /// else clean `hair_tables` colour-set name or `Palette #NN`).
    pub name: String,
    /// Raw source key (e.g. `"Blonde_Golden_000"` or `"ped_tint_hair:12"`).
    pub raw_name: String,
    /// Provenance: `"barbershop"`, `"colour_set"`, `"preset"`, or `"ped_tint_hair"`.
    pub source: String,
    /// Optional 0-based row index in `ped_tint_hair`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette_index: Option<u8>,
    /// Display sRGB swatch `[r, g, b]` (`0..=255`) for UI pickers & listings.
    pub swatch_srgb: [u8; 3],
    /// Root linear RGB `[r, g, b]` (`0..=1`).
    pub root_linear: [f32; 3],
    /// Tip linear RGB `[r, g, b]` (`0..=1`).
    pub tip_linear: [f32; 3],
    /// Optional `hair_tables.json` colour-set hash (8-hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour_set: Option<String>,
    /// Optional `hair_presets.json` preset hash (8-hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_preset: Option<String>,
    /// True for human Barbershop / natural / dye colours (false for animal fur sets).
    pub human: bool,
}

/// Resolved user hair-colour override (shared by CLI `--hair-colour`, `hairexport`,
/// `UnderPaint` scalp baking, and GUI hair-colour pickers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HairColourOverride {
    /// A `hair_tables.json` 4-variant strand colour set (`hash` = set hash).
    ColourSet { hash: u32, name: String },
    /// A `hair_presets.json` `Table` preset (`hash` = preset key).
    Preset { hash: u32, name: String },
    /// An explicit sRGB colour (`#RRGGBB` or `ped_tint_hair` palette row).
    Rgb {
        srgb: [u8; 3],
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        palette_index: Option<u8>,
    },
}

impl HairColourOverride {
    /// Human-readable display label for logs, GLB metadata, and CLI summaries.
    pub fn label(&self) -> &str {
        match self {
            Self::ColourSet { name, .. } | Self::Preset { name, .. } | Self::Rgb { name, .. } => name.as_str(),
        }
    }

    /// Associated 32-bit colour-set/preset hash, or `0` for RGB/palette overrides.
    pub fn hash_or_zero(&self) -> u32 {
        match self {
            Self::ColourSet { hash, .. } | Self::Preset { hash, .. } => *hash,
            Self::Rgb { .. } => 0,
        }
    }
}

/// True when a `hair_tables.json` colour-set name is a human hair/beard/brow
/// colour (excluding animal fur, creature, hat novelty, and albedo-white sets).
pub fn is_human_colour_set(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    !(low.starts_with("fur_")
        || low.starts_with("crm_")
        || low.starts_with("crf_")
        || low.starts_with("crb_")
        || low.starts_with("albedo_")
        || low.starts_with("hat_")
        || low.starts_with("a_c_")
        || low.contains("_fur_"))
}

/// Convert a raw `hair_tables.json` colour-set key (e.g. `"Blonde_Golden_000"`,
/// `"Color_S01_Black_Jet_002"`, `"MultiColor_Black_Blonde_000"`) into a clean
/// human-readable label.
pub fn human_colour_set_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut toks: Vec<&str> = trimmed.split('_').filter(|t| !t.is_empty()).collect();
    if toks.is_empty() {
        return trimmed.to_string();
    }
    let mut series: Option<&str> = None;
    if toks.len() >= 3 && toks[0].eq_ignore_ascii_case("color") {
        let s1 = toks[1];
        if s1.len() >= 2 && s1.as_bytes()[0].eq_ignore_ascii_case(&b's') && s1[1..].bytes().all(|b| b.is_ascii_digit()) {
            series = Some(s1);
            toks.drain(0..2);
        } else {
            toks.remove(0);
        }
    }
    let is_multi = toks
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("multicolor"));
    if is_multi && toks.len() > 1 {
        toks.remove(0);
    }
    // Strip trailing numeric variant suffix (`000` -> omit, `001` -> `#2` / `2`)
    let mut variant_num: Option<u32> = None;
    if toks.len() > 1 && toks.last().is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit())) {
        if let Ok(n) = toks.pop().unwrap().parse::<u32>() {
            if n > 0 {
                variant_num = Some(n + 1);
            }
        }
    }
    let words: Vec<String> = toks
        .into_iter()
        .map(|w| {
            if w.eq_ignore_ascii_case("lavander") {
                "Lavender".to_string()
            } else if w.eq_ignore_ascii_case("bodyhair") {
                "Body Hair".to_string()
            } else {
                let mut cs = w.chars();
                match cs.next() {
                    Some(first) => {
                        let mut out = String::new();
                        out.extend(first.to_uppercase());
                        out.push_str(&cs.as_str().to_ascii_lowercase());
                        out
                    }
                    None => String::new(),
                }
            }
        })
        .collect();
    let mut base = if is_multi && words.len() == 2 {
        format!("{} / {}", words[0], words[1])
    } else {
        words.join(" ")
    };
    if let Some(n) = variant_num {
        base.push_str(&format!(" {n}"));
    }
    if let Some(s) = series {
        base.push_str(&format!(" ({})", s.to_ascii_uppercase()));
    }
    base
}

/// Parse an sRGB hex colour (`#RRGGBB`, `RRGGBB` only with leading `#`, or `#RGB`).
pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let t = s.trim();
    let hex = t.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some([r, g, b])
        }
        3 => {
            let dup = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
            Some([dup(0)?, dup(1)?, dup(2)?])
        }
        _ => None,
    }
}

/// Build the unified hair-colour preset catalog combining:
/// 1. Localized Barbershop hair dyes (`ShopCatalog::hair_dyes`) backed by `StrandData` colour sets,
/// 2. Remaining `hair_tables.json` colour sets (`StrandData`, with clean human-readable names),
/// 3. Optional `ped_tint_hair` palette rows (`pedtint::Palette`, with `palette_index`).
///
/// Entries are ordered with localized human Barbershop dyes first, then human
/// `hair_tables` colour sets, then `ped_tint_hair` palette rows, then non-human
/// animal/fur colour sets (`human: false`).
pub fn build_colour_presets(
    strand_data: Option<&StrandData>,
    table: Option<&Table>,
    shops: Option<&crate::shops::ShopCatalog>,
    ped_tint_hair: Option<&crate::pedtint::Palette>,
) -> Vec<HairColourPreset> {
    let mut out = Vec::new();
    let mut seen_cs: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut seen_barber_names: std::collections::HashSet<(u32, String)> = std::collections::HashSet::new();

    // 1. Localized Barbershop dyes (`ShopCatalog::hair_dyes`)
    if let (Some(sc), Some(sd)) = (shops, strand_data) {
        let mut dyes: Vec<&crate::shops::HairDyeItem> = sc.hair_dyes.iter().collect();
        // Prefer head-hair category (`864b03ae`) over beard/brow duplicates of the same colour set
        dyes.sort_by_key(|d| (d.label_hash.is_none(), d.category != "864b03ae", d.label.clone(), d.id_hash));
        for dye in dyes {
            let Ok(h) = u32::from_str_radix(&dye.colour_set, 16) else { continue };
            let Some(ramps) = sd.colour_set(h) else { continue };
            if !seen_barber_names.insert((h, dye.label.to_ascii_lowercase())) {
                continue;
            }
            seen_cs.insert(h);
            let root_srgb = ramps[0].at(0.0);
            let mid_srgb = ramps[0].at(0.5);
            let tip_srgb = ramps[0].at(1.0);
            let raw_name = sd
                .colour_set_name(h)
                .map(str::to_string)
                .unwrap_or_else(|| dye.colour_set.clone());
            out.push(HairColourPreset {
                id: format!("{h:08x}"),
                hash: h,
                name: dye.label.clone(),
                raw_name,
                source: "barbershop".into(),
                palette_index: None,
                swatch_srgb: f32_rgb_to_u8(mid_srgb),
                root_linear: root_srgb.map(srgb_to_lin),
                tip_linear: tip_srgb.map(srgb_to_lin),
                colour_set: Some(format!("{h:08x}")),
                hair_preset: table.and_then(|t| t.get(h).map(|_| format!("{h:08x}"))),
                human: true,
            });
        }
    }

    // 2. Remaining `hair_tables.json` colour sets (`StrandData`)
    let mut human_sets = Vec::new();
    let mut other_sets = Vec::new();
    if let Some(sd) = strand_data {
        for (raw, h) in sd.colour_set_names() {
            if seen_cs.contains(&h) {
                continue;
            }
            let Some(ramps) = sd.colour_set(h) else { continue };
            let root_srgb = ramps[0].at(0.0);
            let mid_srgb = ramps[0].at(0.5);
            let tip_srgb = ramps[0].at(1.0);
            let human = is_human_colour_set(raw);
            let preset = HairColourPreset {
                id: format!("{h:08x}"),
                hash: h,
                name: human_colour_set_name(raw),
                raw_name: raw.to_string(),
                source: "colour_set".into(),
                palette_index: None,
                swatch_srgb: f32_rgb_to_u8(mid_srgb),
                root_linear: root_srgb.map(srgb_to_lin),
                tip_linear: tip_srgb.map(srgb_to_lin),
                colour_set: Some(format!("{h:08x}")),
                hair_preset: table.and_then(|t| t.get(h).map(|_| format!("{h:08x}"))),
                human,
            };
            if human {
                human_sets.push(preset);
            } else {
                other_sets.push(preset);
            }
        }
    }
    human_sets.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    other_sets.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out.extend(human_sets);

    // 3. `ped_tint_hair` palette rows (skipping trailing uniform blank rows)
    if let Some(pal) = ped_tint_hair {
        let mut last_non_black = 0usize;
        for row in 0..pal.h.min(255) {
            let s = pal.sample(row as u8, 160);
            if s != [0, 0, 0] {
                last_non_black = row + 1;
            }
        }
        let mut seen_rgb: std::collections::HashSet<[u8; 3]> = std::collections::HashSet::new();
        for row in 0..last_non_black {
            let root = pal.sample(row as u8, 96);
            let mid = pal.sample(row as u8, 160);
            let tip = pal.sample(row as u8, 224);
            if !seen_rgb.insert(mid) {
                continue;
            }
            out.push(HairColourPreset {
                id: format!("palette:{row}"),
                hash: 0,
                name: format!("Hair Palette #{row}"),
                raw_name: format!("ped_tint_hair:{row}"),
                source: "ped_tint_hair".into(),
                palette_index: Some(row as u8),
                swatch_srgb: mid,
                root_linear: root.map(|c| srgb_to_lin(c as f32 / 255.0)),
                tip_linear: tip.map(|c| srgb_to_lin(c as f32 / 255.0)),
                colour_set: None,
                hair_preset: None,
                human: true,
            });
        }
    }

    out.extend(other_sets);
    out
}

/// Resolve a user hair-colour query into a [`HairColourOverride`].
///
/// Supported formats:
/// - `#RRGGBB` or `#RGB` sRGB hex colour
/// - `palette:<row>` or `tint:<row>` (`ped_tint_hair` row index `0..255`)
/// - Numeric preset index `0..presets.len()` (or `ped_tint_hair` row when `presets` is empty)
/// - 8-hex colour-set or preset hash (with optional `0x` prefix)
/// - Exact or substring case-insensitive match against localized Barbershop dye
///   names or `hair_tables.json` colour-set names (human presets preferred)
pub fn resolve_colour_override(
    query: &str,
    presets: &[HairColourPreset],
    strand_data: Option<&StrandData>,
    table: Option<&Table>,
    ped_tint_hair: Option<&crate::pedtint::Palette>,
) -> Result<HairColourOverride, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("empty hair colour specification (pass a preset name, index, palette:<row>, or #RRGGBB)".into());
    }

    // 1. Explicit #RRGGBB / #RGB hex colour
    if let Some(srgb) = parse_hex_rgb(q) {
        return Ok(HairColourOverride::Rgb {
            srgb,
            name: format!("#{:02X}{:02X}{:02X}", srgb[0], srgb[1], srgb[2]),
            palette_index: None,
        });
    }

    // 2. Explicit `palette:<row>` or `tint:<row>`
    let ql = q.to_ascii_lowercase();
    if let Some(rest) = ql.strip_prefix("palette:").or_else(|| ql.strip_prefix("tint:")) {
        let row: u8 = rest
            .trim()
            .parse()
            .map_err(|_| format!("invalid hair palette row {q:?} (expected 0..255)"))?;
        let pal = ped_tint_hair.ok_or_else(|| format!("hair palette `ped_tint_hair` is unavailable for {q:?}"))?;
        let srgb = pal.sample(row, 160);
        return Ok(HairColourOverride::Rgb {
            srgb,
            name: format!("Hair Palette #{row}"),
            palette_index: Some(row),
        });
    }

    // 3. Pure decimal integer index
    if q.bytes().all(|b| b.is_ascii_digit()) {
        let idx: usize = q
            .parse()
            .map_err(|_| format!("invalid hair colour index {q:?}"))?;
        if let Some(p) = presets.get(idx) {
            return Ok(preset_to_override(p));
        }
        if let Some(pal) = ped_tint_hair.filter(|pal| idx < pal.h && idx <= 255) {
            let row = idx as u8;
            return Ok(HairColourOverride::Rgb {
                srgb: pal.sample(row, 160),
                name: format!("Hair Palette #{row}"),
                palette_index: Some(row),
            });
        }
        return Err(format!(
            "hair colour index {idx} out of range (have {} preset(s); pass `--hair-colour list` to view options)",
            presets.len()
        ));
    }

    // 4. 8-hex hash (with or without `0x`)
    if let Some(h) = crate::shops::parse_hex_id(q) {
        if let Some(p) = presets.iter().find(|p| p.hash == h) {
            return Ok(preset_to_override(p));
        }
        if let Some(sd) = strand_data.filter(|sd| sd.colour_set(h).is_some()) {
            let name = sd
                .colour_set_name(h)
                .map(human_colour_set_name)
                .unwrap_or_else(|| format!("0x{h:08x}"));
            return Ok(HairColourOverride::ColourSet { hash: h, name });
        }
        if table.is_some_and(|t| t.get(h).is_some()) {
            return Ok(HairColourOverride::Preset {
                hash: h,
                name: format!("0x{h:08x}"),
            });
        }
    }

    // 5. Exact case-insensitive match on preset display name or raw_name
    if let Some(p) = presets
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(q) || p.raw_name.eq_ignore_ascii_case(q))
        .min_by_key(|p| (!p.human, p.source != "barbershop", p.name.len()))
    {
        return Ok(preset_to_override(p));
    }

    // 6. Direct `StrandData` colour-set name or joaat lookup
    if let Some(sd) = strand_data {
        if let Some((h, _)) = sd.colour_set_by_name(q) {
            return Ok(HairColourOverride::ColourSet {
                hash: h,
                name: human_colour_set_name(q),
            });
        }
        let jh = crate::meta7a::joaat(&ql);
        if sd.colour_set(jh).is_some() {
            let name = sd
                .colour_set_name(jh)
                .map(human_colour_set_name)
                .unwrap_or_else(|| q.to_string());
            return Ok(HairColourOverride::ColourSet { hash: jh, name });
        }
    }
    if let Some(t) = table {
        let jh = crate::meta7a::joaat(&ql);
        if t.get(jh).is_some() {
            return Ok(HairColourOverride::Preset {
                hash: jh,
                name: q.to_string(),
            });
        }
    }

    // 7. Substring match on preset display name or raw_name (preferring human Barbershop dyes)
    if let Some(p) = presets
        .iter()
        .filter(|p| {
            p.name.to_ascii_lowercase().contains(&ql) || p.raw_name.to_ascii_lowercase().contains(&ql)
        })
        .min_by_key(|p| (!p.human, p.source != "barbershop", p.name.len()))
    {
        return Ok(preset_to_override(p));
    }

    let samples: Vec<&str> = presets
        .iter()
        .filter(|p| p.human)
        .take(6)
        .map(|p| p.name.as_str())
        .collect();
    if samples.is_empty() {
        Err(format!("unknown hair colour {q:?} (use #RRGGBB, palette:<row>, or a colour-set hash)"))
    } else {
        Err(format!(
            "unknown hair colour {q:?} (examples: {}; pass `--hair-colour list` or `#RRGGBB`)",
            samples.join(", ")
        ))
    }
}

fn preset_to_override(p: &HairColourPreset) -> HairColourOverride {
    if p.colour_set.is_some() && p.hash != 0 {
        HairColourOverride::ColourSet {
            hash: p.hash,
            name: p.name.clone(),
        }
    } else if p.hair_preset.is_some() && p.hash != 0 {
        HairColourOverride::Preset {
            hash: p.hash,
            name: p.name.clone(),
        }
    } else {
        HairColourOverride::Rgb {
            srgb: p.swatch_srgb,
            name: p.name.clone(),
            palette_index: p.palette_index,
        }
    }
}

/// Linear identity curve `[0, 0] -> [1, 1]` for synthesized `ColourRamp`s.
fn linear_ramp_curve() -> [f32; 20] {
    [
        0.0, 0.0, 0.3333, 0.3333, 0.6667, 0.6667, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ]
}

/// Build a 4-variant `[ColourRamp; 4]` (sRGB-encoded stops) from a [`HairColourOverride`],
/// ready to wrap in `hairexport::HairColour::Set` for strand GLB / Alembic / ribbon export.
pub fn override_strand_ramps(
    ov: &HairColourOverride,
    strand_data: Option<&StrandData>,
    table: Option<&Table>,
) -> Option<[ColourRamp; 4]> {
    match ov {
        HairColourOverride::ColourSet { hash, .. } => {
            if let Some(cs) = strand_data.and_then(|sd| sd.colour_set(*hash)) {
                return Some(cs.clone());
            }
            let vars = table?.variants(*hash)?;
            Some(presets_to_ramps(&vars))
        }
        HairColourOverride::Preset { hash, .. } => {
            if let Some(vars) = table.and_then(|t| t.variants(*hash)) {
                return Some(presets_to_ramps(&vars));
            }
            strand_data.and_then(|sd| sd.colour_set(*hash)).cloned()
        }
        HairColourOverride::Rgb { srgb, .. } => {
            let base = srgb.map(|c| c as f32 / 255.0);
            let scale = |k: f32| base.map(|c| (c * k).clamp(0.0, 1.0));
            let c = linear_ramp_curve();
            // Subtle root-to-tip depth + minor per-variant modulation for realistic strands
            let mk = |v_mul: f32| ColourRamp {
                stops: [
                    scale(0.82 * v_mul),
                    scale(0.95 * v_mul),
                    scale(1.02 * v_mul),
                    scale(1.08 * v_mul),
                ],
                curve: c,
            };
            Some([mk(1.0), mk(0.94), mk(1.05), mk(0.97)])
        }
    }
}

fn presets_to_ramps(vars: &[Preset; 4]) -> [ColourRamp; 4] {
    let curve = linear_ramp_curve();
    [0, 1, 2, 3].map(|i| {
        let a = vars[i].a.map(|x| lin_to_srgb(x as f32 / 255.0));
        let b = vars[i].b.map(|x| lin_to_srgb(x as f32 / 255.0));
        let m1 = [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * 0.3333);
        let m2 = [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * 0.6667);
        ColourRamp {
            stops: [a, m1, m2, b],
            curve,
        }
    })
}

/// Compute linear `(a, b)` scalp/brow/beard under-paint colours for one slot
/// from a [`HairColourOverride`].
pub fn override_under_paint_ab(
    ov: &HairColourOverride,
    slot: usize,
    strand_data: Option<&StrandData>,
    table: Option<&Table>,
) -> Option<([f32; 3], [f32; 3])> {
    match ov {
        HairColourOverride::ColourSet { hash, .. } => {
            if let Some(cs) = strand_data.and_then(|sd| sd.colour_set(*hash)) {
                let slot_ramp = &cs[slot.min(3)];
                let root_slot = slot_ramp.at(0.0).map(srgb_to_lin);
                let root_primary = cs[0].at(0.0).map(srgb_to_lin);
                let b = if root_primary != root_slot {
                    root_primary
                } else {
                    slot_ramp.at(0.25).map(srgb_to_lin)
                };
                return Some((root_slot, b));
            }
            table
                .and_then(|t| t.slot_preset(*hash, slot))
                .filter(|pr| !pr.flag)
                .map(|pr| (pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0)))
        }
        HairColourOverride::Preset { hash, .. } => table
            .and_then(|t| t.slot_preset(*hash, slot))
            .filter(|pr| !pr.flag)
            .map(|pr| (pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0))),
        HairColourOverride::Rgb { srgb, .. } => {
            let b = srgb.map(|c| srgb_to_lin(c as f32 / 255.0));
            let a = srgb.map(|c| srgb_to_lin((c as f32 / 255.0) * 0.82));
            Some((a, b))
        }
    }
}

/// Retint head-hair (`zone == 0` / scalp, brows, lashes, beard) `UnderPaint`
/// layers in-place using a [`HairColourOverride`].
pub fn apply_colour_override_to_under_paints(
    layers: &mut [UnderPaint],
    ov: &HairColourOverride,
    strand_data: Option<&StrandData>,
    table: Option<&Table>,
) {
    for up in layers.iter_mut() {
        if up.layer.zone == 0 || is_head_hair_slot(&up.slot_name) {
            if let Some((a, b)) = override_under_paint_ab(ov, up.layer.slot, strand_data, table) {
                up.a = a;
                up.b = b;
            }
        }
    }
}

/// Resolve all active painted hair under-layers across head (`0`), upper body
/// (`1`), and lower body (`2`) zones for an outfit, applying an optional
/// [`HairColourOverride`] to head-hair layers (including strand parts whose
/// default `hair_preset` was unset or flagged skin-coloured).
pub fn under_paints_for_outfit_with_override(
    parts: &[crate::pedlook::LookPart],
    strand_colours: &[(String, String)],
    strand_colour_families: &[(String, String)],
    table: &Table,
    strand_data: Option<&StrandData>,
    colour_override: Option<&HairColourOverride>,
) -> Vec<UnderPaint> {
    let Some(ov) = colour_override else {
        return under_paints_for_outfit(parts, strand_colours, strand_colour_families, table, strand_data);
    };
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut out = Vec::new();
    // Zone 0 (head): emit under-layers for every head-hair strand part with the override colour
    for p in parts.iter().filter(|p| p.strands && is_head_hair_slot(&p.slot)) {
        let key = p
            .layer_set
            .as_deref()
            .and_then(hex)
            .unwrap_or_else(|| crate::meta7a::joaat(p.drawable.to_ascii_lowercase().trim_end_matches("_full")));
        for l in table.under_layers(key) {
            if l.zone != 0 {
                continue;
            }
            if let Some((a, b)) = override_under_paint_ab(ov, l.slot, strand_data, Some(table)) {
                out.push(UnderPaint {
                    slot_name: p.slot.clone(),
                    layer: l.clone(),
                    a,
                    b,
                });
            }
        }
    }
    // Zones 1 & 2 (body hair): preserve normal outfit resolution
    out.extend(under_paints_for_outfit_zone(parts, strand_colours, strand_colour_families, table, strand_data, 1));
    out.extend(under_paints_for_outfit_zone(parts, strand_colours, strand_colour_families, table, strand_data, 2));
    out
}

/// Resolve all active painted hair under-layers for an outfit's parts matching
/// body `zone` (`0` = head, `1` = upper body, `2` = lower body), honoring
/// outfit-level `strand_colours` (`0xb28c2b3f`) and item-level `hair_colour_set`
/// (`0x3938f375`) overrides through `strand_data` (`hair_tables.json`), direct
/// `table` presets, or `strand_colour_families` (`0x7b0e292d`) before falling
/// back to the template item's `hair_preset`.
pub fn under_paints_for_outfit_zone(
    parts: &[crate::pedlook::LookPart],
    strand_colours: &[(String, String)],
    strand_colour_families: &[(String, String)],
    table: &Table,
    strand_data: Option<&StrandData>,
    zone: u8,
) -> Vec<UnderPaint> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut out = Vec::new();
    for p in parts.iter().filter(|p| p.strands) {
        if zone == 0 && !is_head_hair_slot(&p.slot) {
            continue;
        }
        let cat = slot_category_hex(&p.slot);
        let outfit_set = cat
            .and_then(|c| strand_colours.iter().find(|x| x.0 == c))
            .and_then(|x| hex(&x.1));
        let outfit_family = cat
            .and_then(|c| strand_colour_families.iter().find(|x| x.0 == c))
            .and_then(|x| hex(&x.1));
        let item_set = p.hair_colour_set.as_deref().and_then(hex);
        let override_set = outfit_set.or(item_set);
        let base_preset = p.hair_preset.as_deref().and_then(hex);
        if override_set.is_none() && base_preset.is_none() {
            continue;
        }
        let key = p
            .layer_set
            .as_deref()
            .and_then(hex)
            .unwrap_or_else(|| crate::meta7a::joaat(p.drawable.to_ascii_lowercase().trim_end_matches("_full")));
        for l in table.under_layers(key) {
            if l.zone != zone {
                continue;
            }
            // 1. Outfit/item colour-set override in `hair_tables.json` (`StrandData`):
            // derive scalp root-layer linear `(a, b)` from the colour set's root stops.
            let ab: Option<([f32; 3], [f32; 3])> = if let Some(set) = override_set {
                if let Some(cs) = strand_data.and_then(|sd| sd.colour_set(set)) {
                    let slot_ramp = &cs[l.slot.min(3)];
                    let root_slot = slot_ramp.at(0.0).map(srgb_to_lin);
                    let root_primary = cs[0].at(0.0).map(srgb_to_lin);
                    let b = if root_primary != root_slot {
                        root_primary
                    } else {
                        slot_ramp.at(0.25).map(srgb_to_lin)
                    };
                    Some((root_slot, b))
                } else if let Some(pr) = table.slot_preset(set, l.slot).filter(|pr| !pr.flag) {
                    Some((pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0)))
                } else if let Some(pr) = outfit_family
                    .and_then(family_fallback_preset)
                    .and_then(|fh| table.slot_preset(fh, l.slot))
                    .filter(|pr| !pr.flag)
                {
                    Some((pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0)))
                } else {
                    base_preset
                        .and_then(|bp| table.slot_preset(bp, l.slot))
                        .filter(|pr| !pr.flag)
                        .map(|pr| (pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0)))
                }
            } else {
                // A preset with its flag set draws the skin's own colour: nothing to paint.
                base_preset
                    .and_then(|bp| table.slot_preset(bp, l.slot))
                    .filter(|pr| !pr.flag)
                    .map(|pr| (pr.a.map(|x| x as f32 / 255.0), pr.b.map(|x| x as f32 / 255.0)))
            };
            let Some((a, b)) = ab else { continue };
            out.push(UnderPaint {
                slot_name: p.slot.clone(),
                layer: l.clone(),
                a,
                b,
            });
        }
    }
    out
}

/// Resolve all active painted hair under-layers across head (`0`), upper body
/// (`1`), and lower body (`2`) zones for an outfit, honoring `strand_colours`,
/// `strand_colour_families`, and `StrandData`.
pub fn under_paints_for_outfit(
    parts: &[crate::pedlook::LookPart],
    strand_colours: &[(String, String)],
    strand_colour_families: &[(String, String)],
    table: &Table,
    strand_data: Option<&StrandData>,
) -> Vec<UnderPaint> {
    let mut out = under_paints_for_outfit_zone(parts, strand_colours, strand_colour_families, table, strand_data, 0);
    out.extend(under_paints_for_outfit_zone(parts, strand_colours, strand_colour_families, table, strand_data, 1));
    out.extend(under_paints_for_outfit_zone(parts, strand_colours, strand_colour_families, table, strand_data, 2));
    out
}

/// Resolve all active painted hair under-layers for an outfit's parts matching
/// body `zone` (`0` = head, `1` = upper body, `2` = lower body).
pub fn under_paints_for_zone(parts: &[crate::pedlook::LookPart], table: &Table, zone: u8) -> Vec<UnderPaint> {
    under_paints_for_outfit_zone(parts, &[], &[], table, None, zone)
}

/// Resolve all active painted hair under-layers across head (`0`), upper body
/// (`1`), and lower body (`2`) zones.
pub fn under_paints_for_all_zones(parts: &[crate::pedlook::LookPart], table: &Table) -> Vec<UnderPaint> {
    let mut out = under_paints_for_zone(parts, table, 0);
    out.extend(under_paints_for_zone(parts, table, 1));
    out.extend(under_paints_for_zone(parts, table, 2));
    out
}

/// Resolve all active painted head hair/brow/beard under-layers for an outfit's
/// parts (excluding body-hair slots such as `chesthairfull` / `leghairfull`).
pub fn under_paints_for_parts(parts: &[crate::pedlook::LookPart], table: &Table) -> Vec<UnderPaint> {
    under_paints_for_zone(parts, table, 0)
}

/// Deterministic 64-bit FNV-1a fingerprint of a set of painted hair under-layers,
/// used to name baked head diffuse and standalone scalp overlay PNGs without colliding
/// across hair styles or colours.
pub fn under_paint_fingerprint(layers: &[UnderPaint]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for p in layers {
        let y = &p.layer;
        mix(&y.mask.to_le_bytes());
        mix(&y.direction.to_le_bytes());
        mix(&y.detail.to_le_bytes());
        mix(&y.lo.to_bits().to_le_bytes());
        mix(&y.hi.to_bits().to_le_bytes());
        mix(&y.strength.to_bits().to_le_bytes());
        mix(&y.tile.to_bits().to_le_bytes());
        mix(&y.detail_scale.to_bits().to_le_bytes());
        mix(&y.opacity.to_bits().to_le_bytes());
        mix(&[y.other_uv as u8, y.mirror[0] as u8, y.mirror[1] as u8]);
        for c in p.a.iter().chain(&p.b) {
            mix(&c.to_bits().to_le_bytes());
        }
    }
    h
}

/// Decoded RGBA8 texture buffer for [`bake_under_rgba_with`].
pub struct UnderTex {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl UnderTex {
    /// Bilinear sample; `wrap` repeats, else the edges are clamped.
    fn at(&self, u: f32, v: f32, wrap: bool) -> [f32; 3] {
        let (x, y) = (u * self.w as f32 - 0.5, v * self.h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let ix = |i: f32, n: usize| if wrap { (i as i64).rem_euclid(n as i64) as usize } else { (i.max(0.0) as usize).min(n - 1) };
        let p = |i: f32, j: f32, c: usize| self.px[(ix(j, self.h) * self.w + ix(i, self.w)) * 4 + c] as f32 / 255.0;
        [0, 1, 2].map(|c| {
            (p(x0, y0, c) * (1.0 - fx) + p(x0 + 1.0, y0, c) * fx) * (1.0 - fy)
                + (p(x0, y0 + 1.0, c) * (1.0 - fx) + p(x0 + 1.0, y0 + 1.0, c) * fx) * fy
        })
    }
}

/// Paints hair/brow under-layers into a head diffuse RGBA8 buffer `px` (and
/// optionally into a standalone UV0 RGBA8 `overlay` buffer of the same size)
/// using a caller-supplied texture loader. Returns how many layers painted.
///
/// Matches the head pixel shader (`ped_standard_head`):
/// - `d = detail.r ^ 2.2`, `k = detail.b ^ 2.2`
/// - `tri = max(0, M.g / hi if <= 1, else (1 - M.g) / (1 - hi))`
/// - `density = sat((M.g - lo) / (hi - lo) + strength * (2 d - 1) * tri)`
/// - `w = density * k * opacity`, `colour = mix(A, B, d)`
/// - `albedo = skin * (1 - sat(sum w)) + sum(w * colour)`
#[allow(clippy::too_many_arguments)]
pub fn bake_under_rgba_with(
    px: &mut [u8],
    mut overlay: Option<&mut [u8]>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv_face: &[[f32; 2]],
    uv_scalp: &[[f32; 2]],
    indices: &[u32],
    layers: &[UnderPaint],
    mut load: impl FnMut(u64) -> Option<UnderTex>,
) -> usize {
    if layers.is_empty() || w == 0 || h == 0 || px.len() < w * h * 4 || uv0.is_empty() {
        return 0;
    }
    let _high_res_guard = crate::export::high_res_bake_guard(w as u32, h as u32);
    let lin = |x: f32| if x < 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    let enc = |x: f32| if x < 0.003_130_8 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
    // Track which UV0 texels belong to any triangle of the mesh so gutter
    // dilation fills UV seam margins (e.g. the back-of-head center seam)
    // without bleeding across into adjacent covered UV islands.
    let mut uv0_occupied = vec![false; w * h];
    for tri in indices.chunks_exact(3) {
        let v = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if v.iter().any(|&i| i >= uv0.len()) {
            continue;
        }
        let a = v.map(|i| [uv0[i][0] * w as f32, uv0[i][1] * h as f32]);
        let area = (a[1][0] - a[0][0]) * (a[2][1] - a[0][1]) - (a[2][0] - a[0][0]) * (a[1][1] - a[0][1]);
        if area.abs() < 1e-6 {
            continue;
        }
        let lo = |c: usize| a.iter().map(|p| p[c]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
        let hi = |c: usize, n: usize| (a.iter().map(|p| p[c]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(n.saturating_sub(1));
        for py in lo(1)..=hi(1, h) {
            for pxx in lo(0)..=hi(0, w) {
                let p = [pxx as f32 + 0.5, py as f32 + 0.5];
                let e = |i: usize, j: usize| ((a[j][0] - a[i][0]) * (p[1] - a[i][1]) - (a[j][1] - a[i][1]) * (p[0] - a[i][0])) / area;
                if e(1, 2) >= -1e-4 && e(2, 0) >= -1e-4 && e(0, 1) >= -1e-4 {
                    uv0_occupied[py * w + pxx] = true;
                }
            }
        }
    }
    let mut acc: std::collections::HashMap<usize, [f32; 4]> = std::collections::HashMap::new();
    let mut done = 0usize;
    for l in layers {
        let y = &l.layer;
        let luv = if y.other_uv { uv_scalp } else { uv_face };
        if luv.is_empty() || luv.len() != uv0.len() {
            continue;
        }
        let (Some(mask), Some(dir), Some(det)) = (load(y.mask), load(y.direction), load(y.detail)) else { continue };
        let s = 2.0 * 3f32.sqrt() * y.tile;
        let weight_colour = |u: f32, v: f32| -> (f32, [f32; 3]) {
            let mg = mask.at(u, v, false)[1];
            let (sx, sy) = (u * s - v * s / 3f32.sqrt(), 2.0 * v * s / 3f32.sqrt());
            let (bx, by) = (sx.floor(), sy.floor());
            let (fx, fy) = (sx - bx, sy - by);
            let tz = 1.0 - fx - fy;
            let st = if tz < 0.0 { 1.0 } else { 0.0 };
            let s2 = 2.0 * st - 1.0;
            let ws = [-tz * s2, st - fy * s2, st - fx * s2].map(|x: f32| x * x);
            let vs = [[bx + st, by + st], [bx + st, by + 1.0 - st], [bx + 1.0 - st, by + st]];
            let (mut d, mut kk) = (0.0, 0.0);
            for (wt, vx) in ws.iter().zip(vs) {
                let cy = vx[1] * 3f32.sqrt() / (2.0 * s);
                let cx = vx[0] / s + cy / 3f32.sqrt();
                let r = ((12.9898 * vx[0] + 78.233 * vx[1]).sin() * 43758.5).rem_euclid(1.0);
                let dv = dir.at(cx, cy, false);
                let (mut dx, mut dy) = (dv[0] * 2.0 - 1.0, dv[1] * 2.0 - 1.0);
                let dl = (dx * dx + dy * dy).sqrt();
                if dl > 1e-6 {
                    dx /= dl;
                    dy /= dl;
                } else {
                    (dx, dy) = (1.0, 0.0);
                }
                let (ox, oy) = (u - cx, v - cy);
                let (mut tu, mut tv) = ((ox * dy + oy * dx) * y.detail_scale + cx + r, (oy * dy - ox * dx) * y.detail_scale + cy + r);
                if dx > 0.0 && y.mirror[0] {
                    tu = 1.0 - tu;
                }
                if dx > 0.0 && y.mirror[1] {
                    tv = 1.0 - tv;
                }
                let t = det.at(tu, tv, true);
                d += wt * t[0];
                kk += wt * t[2];
            }
            let wsum = ws.iter().sum::<f32>().max(1e-6);
            let (d, kk) = ((d / wsum).powf(2.2), (kk / wsum).powf(2.2));
            let tri = if y.hi > 0.0 && mg / y.hi <= 1.0 {
                mg / y.hi
            } else if y.hi < 1.0 {
                (1.0 - mg) / (1.0 - y.hi)
            } else {
                0.0
            }
            .max(0.0);
            let density = ((mg - y.lo) / (y.hi - y.lo).max(1e-6) + y.strength * (2.0 * d - 1.0) * tri).clamp(0.0, 1.0);
            (density * kk * y.opacity, [0, 1, 2].map(|c| l.a[c] + (l.b[c] - l.a[c]) * d))
        };
        for tri in indices.chunks_exact(3) {
            let v = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if v.iter().any(|&i| i >= luv.len()) {
                continue;
            }
            let b = v.map(|i| luv[i]);
            if y.other_uv && b.iter().any(|p| p[0] < 0.0 || p[0] > 1.0 || p[1] < 0.0 || p[1] > 1.0) {
                continue;
            }
            let a = v.map(|i| [uv0[i][0] * w as f32, uv0[i][1] * h as f32]);
            let area = (a[1][0] - a[0][0]) * (a[2][1] - a[0][1]) - (a[2][0] - a[0][0]) * (a[1][1] - a[0][1]);
            if area.abs() < 1e-6 {
                continue;
            }
            let lo = |c: usize| a.iter().map(|p| p[c]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
            let hi = |c: usize, n: usize| (a.iter().map(|p| p[c]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(n.saturating_sub(1));
            for py in lo(1)..=hi(1, h) {
                for pxx in lo(0)..=hi(0, w) {
                    let p = [pxx as f32 + 0.5, py as f32 + 0.5];
                    let e = |i: usize, j: usize| ((a[j][0] - a[i][0]) * (p[1] - a[i][1]) - (a[j][1] - a[i][1]) * (p[0] - a[i][0])) / area;
                    let bw = [e(1, 2), e(2, 0), e(0, 1)];
                    if bw.iter().any(|x| *x < -0.02) {
                        continue;
                    }
                    let (wt, col) = weight_colour(bw[0] * b[0][0] + bw[1] * b[1][0] + bw[2] * b[2][0], bw[0] * b[0][1] + bw[1] * b[1][1] + bw[2] * b[2][1]);
                    if wt > 0.0 {
                        let e = acc.entry(py * w + pxx).or_insert([0.0; 4]);
                        if wt > e[3] {
                            *e = [col[0] * wt, col[1] * wt, col[2] * wt, wt];
                        }
                    }
                }
            }
        }
        // Dilate painted texels up to 4 pixels into uncovered UV0 gutters so
        // bilinear filtering and mipmaps along UV seams (such as the back-of-head
        // vertical seam) do not bleed unpainted skin into the scalp.
        if !acc.is_empty() {
            let mut filled = uv0_occupied.clone();
            let mut frontier: Vec<usize> = acc.keys().copied().collect();
            for &o in &frontier {
                filled[o] = true;
            }
            let gutter_iters = (4 * (w.max(h) / 2048).max(1)).min(16);
            for _ in 0..gutter_iters {
                let mut next = Vec::new();
                for o in frontier {
                    let val = acc[&o];
                    let (x, y) = (o % w, o / w);
                    for (nx, ny) in [
                        (x.wrapping_sub(1), y),
                        (x + 1, y),
                        (x, y.wrapping_sub(1)),
                        (x, y + 1),
                    ] {
                        if nx < w && ny < h {
                            let j = ny * w + nx;
                            if !filled[j] {
                                filled[j] = true;
                                acc.insert(j, val);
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
        let mut painted_any = false;
        for (o, e) in acc.drain() {
            painted_any = true;
            let wt = e[3].clamp(0.0, 1.0);
            let hair_lin = [e[0] / e[3], e[1] / e[3], e[2] / e[3]];
            for c in 0..3 {
                let old = px[o * 4 + c] as f32 / 255.0;
                let old = if srgb { lin(old) } else { old };
                let new = old * (1.0 - wt) + hair_lin[c] * wt;
                px[o * 4 + c] = ((if srgb { enc(new) } else { new }).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            if let Some(ov) = overlay.as_deref_mut() {
                let dst_a = ov[o * 4 + 3] as f32 / 255.0;
                let out_a = (wt + dst_a * (1.0 - wt)).clamp(0.0, 1.0);
                if out_a > 1e-6 {
                    for c in 0..3 {
                        let dst_c = if srgb { lin(ov[o * 4 + c] as f32 / 255.0) } else { ov[o * 4 + c] as f32 / 255.0 };
                        let out_c = (hair_lin[c] * wt + dst_c * dst_a * (1.0 - wt)) / out_a;
                        ov[o * 4 + c] = ((if srgb { enc(out_c) } else { out_c }).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                    ov[o * 4 + 3] = (out_a * 255.0 + 0.5) as u8;
                }
            }
        }
        if painted_any {
            done += 1;
        }
    }
    done
}

/// Paints hair/brow under-layers into a head diffuse RGBA8 buffer using the
/// retail `.ttpf` texture stores under `game`.
#[allow(clippy::too_many_arguments)]
pub fn bake_under_rgba(
    px: &mut [u8],
    overlay: Option<&mut [u8]>,
    w: usize,
    h: usize,
    srgb: bool,
    uv0: &[[f32; 2]],
    uv_face: &[[f32; 2]],
    uv_scalp: &[[f32; 2]],
    indices: &[u32],
    layers: &[UnderPaint],
    game: &Path,
) -> usize {
    bake_under_rgba_with(px, overlay, w, h, srgb, uv0, uv_face, uv_scalp, indices, layers, |hash| {
        let (store, t) = crate::ttpf::global(game).get(hash)?;
        let (data, tw, th) = crate::ttpf::decode_rgba(t, &store.data(t).ok()?, 0).ok()?;
        (tw > 0 && th > 0).then_some(UnderTex { w: tw as usize, h: th as usize, px: data })
    })
}

/// Decode and write each under-layer's raw `mask`, `direction`, and `detail`
/// textures to `<out_root>/textures/ttpf/<hash:016x>.png`, returning structured
/// metadata for GLB/JSON extras.
pub fn export_under_layer_textures(out_root: &Path, layers: &[UnderPaint], game: &Path) -> Vec<Value> {
    let dir = out_root.join("textures").join("ttpf");
    let _ = std::fs::create_dir_all(&dir);
    let save = |hash: u64| -> Option<String> {
        let rel = format!("textures/ttpf/{hash:016x}.png");
        let dst = out_root.join(&rel);
        if dst.exists() {
            return Some(rel);
        }
        let (store, t) = crate::ttpf::global(game).get(hash)?;
        let (px, w, h) = crate::ttpf::decode_rgba(t, &store.data(t).ok()?, 0).ok()?;
        crate::texture::save_png(&dst, &px, w, h).ok()?;
        Some(rel)
    };
    layers
        .iter()
        .map(|p| {
            let y = &p.layer;
            serde_json::json!({
                "hair_slot": p.slot_name,
                "layer_slot": y.slot,
                "uv_space": if y.other_uv { "scalp (TEXCOORD_3)" } else { "face (TEXCOORD_2)" },
                "other_uv": y.other_uv,
                "mask": format!("{:016x}", y.mask),
                "mask_png": save(y.mask),
                "direction": format!("{:016x}", y.direction),
                "direction_png": save(y.direction),
                "detail": format!("{:016x}", y.detail),
                "detail_png": save(y.detail),
                "lo": y.lo,
                "hi": y.hi,
                "strength": y.strength,
                "tile": y.tile,
                "detail_scale": y.detail_scale,
                "opacity": y.opacity,
                "colour_a_linear": p.a,
                "colour_b_linear": p.b,
            })
        })
        .collect()
}

/// Export every non-zero `mask`, `direction`, and `detail` source map of
/// `layers` (all zones: head scalp/brows/beard + upper/lower body hair) into
/// `raw_textures/hair_under/` using `load` to decode each 64-bit texture hash.
pub fn export_under_raw_textures_with<F>(
    sink: &crate::rawtex::RawTexSink,
    part: &str,
    layers: &[UnderPaint],
    mut load: F,
) where
    F: FnMut(u64) -> Option<(Vec<u8>, u32, u32)>,
{
    let mut cache: std::collections::HashMap<u64, Option<(Vec<u8>, u32, u32)>> = std::collections::HashMap::new();
    for p in layers {
        let y = &p.layer;
        let uv_space = if y.other_uv {
            "scalp (TEXCOORD_3)"
        } else if y.zone == 0 {
            "face (TEXCOORD_2)"
        } else {
            "body (TEXCOORD_2)"
        };
        let note = format!("zone {} ({uv_space})", y.zone);
        for (slot, hash) in [("mask", y.mask), ("direction", y.direction), ("detail", y.detail)] {
            if hash == 0 {
                continue;
            }
            let entry = cache.entry(hash).or_insert_with(|| load(hash));
            if let Some((px, w, h)) = entry.as_ref().filter(|(_, w, h)| *w > 0 && *h > 0) {
                let _ = sink.save_rgba(
                    "hair_under",
                    &format!("{hash:016x}.png"),
                    px,
                    *w,
                    *h,
                    crate::rawtex::RawTexMeta {
                        part: Some(part.to_string()),
                        material: Some(p.slot_name.clone()),
                        slot: Some(slot.to_string()),
                        hash: Some(format!("{hash:016x}")),
                        note: Some(note.clone()),
                    },
                );
            }
        }
    }
}

/// Export raw native-resolution `mask`, `direction`, and `detail` source PNGs
/// for all zones of `layers` into `<raw_textures>/hair_under/`.
pub fn export_under_raw_textures(
    sink: &crate::rawtex::RawTexSink,
    part: &str,
    layers: &[UnderPaint],
    game: &Path,
) {
    let set = crate::ttpf::global(game);
    export_under_raw_textures_with(sink, part, layers, |hash| {
        let (store, t) = set.get(hash)?;
        let (data, skipped) = store.data_ex(t).ok()?;
        let mip = if skipped == 0 { 0 } else { store.best_mip(t)? };
        crate::ttpf::decode_rgba(t, &data, mip).ok()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_set_leads_to_its_layers() {
        let f = field_name;
        let tex = |n: &str| serde_json::json!({"enable": true, "name": n});
        let mut layer = serde_json::json!({ "name": 858404632u32 });
        for (k, v) in [(f(crate::meta7a::joaat("mask")), tex("c909cb7bfd7916f7")), (f(0x3395_c260), tex("01c9309c47c734e3")), (f(0x3804_9c16), tex("e5a59757572bcafc")), (f(0x0a43_bed0), serde_json::json!(0.451)), (f(0x03a9_e780), serde_json::json!(0.0)), (f(0xdc78_6517), serde_json::json!(0.7)), (f(0xe7b3_7fd7), serde_json::json!(true))] {
            layer[k] = v;
        }
        let mut bare = serde_json::json!({ "name": 9u32 });
        bare[f(crate::meta7a::joaat("mask"))] = tex("0000000000000001");
        let mut sets = vec![serde_json::json!({ "name": 749565774u32 }), serde_json::json!({ "name": 5u32 }), serde_json::json!({ "name": 8u32 })];
        sets[0][f(0xc13c_74b5)] = serde_json::json!({"name": 858404632u32});
        sets[0][f(0x115f_f942)] = serde_json::json!({"name": 3839837909u32});
        sets[1][f(0xc13c_74b5)] = serde_json::json!({"name": 6u32});
        sets[2][f(0xc13c_74b5)] = serde_json::json!({"name": 9u32});
        let v = serde_json::json!({ "objects": { "090e63b51e875c1c": sets, "9598b7e97fc56571": [layer, bare] } });
        let mut t = Table::default();
        t.add(&v);
        let l = t.under_layers(749565774);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].slot, l[0].mask, l[0].other_uv), (2, 0xc909_cb7b_fd79_16f7, true));
        assert!((l[0].hi - 0.451).abs() < 1e-6 && l[0].lo == 0.0 && (l[0].opacity - 0.7).abs() < 1e-6);
        // numbers the record leaves out take the game's defaults
        assert_eq!((l[0].tile, l[0].detail_scale, l[0].strength), (20.0, 10.0, 1.0));
        // a set whose layer is missing, or lacks the direction or detail texture, has none
        assert!(t.under_layers(5).is_empty() && t.under_layers(8).is_empty());
    }

    #[test]
    fn a_preset_reads_its_two_colours_texture_and_numbers() {
        let v = serde_json::json!({
            "objects": { "2c87fd416f03dd54": [{
                "00557ff5": {"7be8f914": 1, "_struct": "fd0b85d1", "enable": true, "name": "b79e27e80e2c837d"},
                "143a8221": 4278848787u32, "88466a37": 4278255873u32,
                "3bcc1228": 0.06, "a43cad33": 8.283, "e7dff641": false, "name": 333928843u32, "translucency": 0.0
            }, {
                "00557ff5": {"enable": false, "name": "0000000000000000"},
                "143a8221": 4294967295u32, "88466a37": 4294967295u32, "e7dff641": true, "name": 7u32
            }], "aaaaaaaa00000100": [{"name": 1}] }
        });
        let mut t = Table::default();
        t.add(&v);
        t.add(&serde_json::json!({"objects": {"84df66adcb8380c7": [{"115ff942": {"name": 333928843u32}, "b308b4a8": {"name": 7u32}, "c13c74b5": {"name": 99u32}, "eda9786c": {"name": 333928843u32}, "name": 333928843u32}]}}));
        // variants through the set; a reference to a missing preset falls back
        let var = t.variants(333928843).unwrap();
        assert_eq!((var[0].a, var[1].a, var[2].a, var[3].a), ([19, 13, 10], [255; 3], [19, 13, 10], [19, 13, 10]));
        assert!(t.variants(7).is_some() && t.variants(1234).is_none());
        let r = ramp([255, 0, 128], [0, 0, 128], 0.0);
        assert!((r[0] - 1.0).abs() < 1e-6 && r[1] == 0.0 && (r[2] - 128.0 / 255.0).abs() < 1e-5);
        let m = ramp([255, 0, 0], [0, 0, 0], 0.5);
        assert!((m[0] - 0.5f32.powf(1.0 / 2.4)).abs() < 1e-5);
        assert_eq!(t.presets.len(), 2);
        let p = t.get(333928843).unwrap();
        assert_eq!((p.a, p.b, p.texture, p.flag), ([19, 13, 10], [1, 1, 1], 0xb79e27e80e2c837d, false));
        assert!((p.values[TILING] - 8.283).abs() < 1e-4 && p.values.len() == 3);
        let q = t.get(7).unwrap();
        assert_eq!((q.a, q.texture, q.flag), ([255; 3], 0, true));
    }

    #[test]
    fn a_colour_ramp_runs_through_its_four_stops() {
        // a medium brown of the game's ramp file: straight curve
        let v = serde_json::json!({"colours": [[0.149, 0.137, 0.125], [0.259, 0.2, 0.153], [0.478, 0.396, 0.341], [0.443, 0.384, 0.341]],
            "curve": [[0.0, 0.0], [0.5, 0.5], [0.5, 0.5], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0]]});
        let r = ColourRamp::from_json(&v).unwrap();
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 2e-3);
        // the stops sit at v = 0, 1/3, 2/3 and 1
        assert!(near(r.at(0.0), r.stops[0]) && near(r.at(1.0), r.stops[3]), "{:?} {:?}", r.at(0.0), r.at(1.0));
        assert!(near(r.at(1.0 / 3.0), r.stops[1]) && near(r.at(2.0 / 3.0), r.stops[2]));
        // between two stops: between their values, mixed in the 2.4 space (above the plain mean of the lower pair is not required, only inside)
        let m = r.at(0.5);
        assert!(m[0] > r.stops[1][0] && m[0] < r.stops[2][0]);
    }

    #[test]
    fn strand_tables_give_each_variant_its_ramps() {
        let curve = serde_json::json!([[0.0, 0.0], [0.5, 0.5], [0.5, 0.5], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0]]);
        let flat = serde_json::json!([[0.0, 1.0], [0.5, 1.0], [0.5, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0], [1.0, 1.0]]);
        let v = serde_json::json!({
            "colour_ramps": {"A": {"colours": [[0.1, 0.1, 0.1], [0.2, 0.2, 0.2], [0.3, 0.3, 0.3], [0.4, 0.4, 0.4]], "curve": curve}, "B": {"colours": [[1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0]], "curve": curve}},
            "colour_sets": {"S": {"hash": "0000000a", "colours": ["A", "B", "A", "A"]}, "Broken": {"hash": "0000000b", "colours": ["A", "Missing", "A", "A"]}},
            "parameter_ramps": {"P": {"Thickness": 0.00025, "ThicknessCurve": flat, "Roughness": 0.5, "RoughnessCurve": flat, "Translucency": 0.25, "TranslucencyCurve": flat, "BinormalRoughness": 0.9, "BinormalRoughnessCurve": flat}},
            "parameter_sets": {"PS": {"hash": "0000000c", "materials": ["P", "P", "P", "P"], "UseStandardBsdf": true, "FresnelScale": 102}}
        });
        let d = StrandData::from_json(&v);
        assert_eq!(d.counts(), (1, 1));
        let s = d.colour_set(10).unwrap();
        assert!((s[0].at(0.0)[0] - 0.1).abs() < 2e-3 && (s[1].at(0.3)[0] - 1.0).abs() < 1e-4 && (s[0].at(1.0)[0] - 0.4).abs() < 2e-3);
        assert!(d.colour_set(11).is_none());
        let (std_bsdf, fscale) = d.param_flags(12).unwrap();
        assert!(std_bsdf && (fscale - 102.0 / 255.0).abs() < 1e-6, "got ({std_bsdf}, {fscale})");
        // roughness, fill (translucency), profile (binormal roughness), coverage
        let p = d.param_set(12).unwrap()[3].at(0.5);
        assert!((p[0] - 0.5).abs() < 1e-4 && (p[1] - 0.25).abs() < 1e-4 && (p[2] - 0.9).abs() < 1e-4 && (p[3] - 1.0).abs() < 1e-4, "{p:?}");
    }

    #[test]
    fn a_parameter_ramp_is_read_along_the_strand() {
        // the feral cat's high-gloss ramp, from the game's ramp file
        let v = serde_json::json!({"fields": {"05": 0.00024, "06": 0.85, "07": 1, "08": 1}, "curves": [
            [0.0, 0.494, 0.022, 0.556, 0.108, 0.997, 0.2, 0.997, 0.4, 0.997, 0.49, 1.0, 0.69, 1.0, 0.89, 1.0, 0.959, 0.29, 1.0, 0.0],
            [0.0, 1.0, 0.014, 0.61, 0.195, 0.66, 0.548, 0.595, 1.001, 0.561, 1.016, 0.262, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            [0.0, 0.0, 0.5, 0.0, 1.0, 0.037, 1.0, 0.537, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            [0.0, 1.0, 0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]]});
        let r = ParamRamp::from_json(&v).unwrap();
        assert!((r.width - 0.00024).abs() < 1e-7 && r.mul == [0.85, 1.0, 1.0]);
        // end points of the curves
        assert!((curve(&r.curves[0], 0.0) - 0.494).abs() < 1e-3 && curve(&r.curves[0], 1.0).abs() < 2e-3);
        assert!((curve(&r.curves[1], 0.0) - 1.0).abs() < 1e-3);
        // the profile curve is flat 1, the coverage is full along the middle
        assert!((curve(&r.curves[3], 0.37) - 1.0).abs() < 1e-4 && (curve(&r.curves[0], 0.5) - 1.0).abs() < 0.01);
        // g0 falls from the root towards about 0.5 mid-strand; the fill stays near 0 until the tip
        let (a, m) = (r.at(0.0), r.at(0.5));
        assert!((a[0] - 0.85).abs() < 1e-3 && m[0] > 0.45 && m[0] < 0.6, "{a:?} {m:?}");
        assert!(m[1] < 0.05 && m[2] > 0.99);
        // a straight line as a curve gives its own x
        let line: [f32; 20] = [0.0, 0.0, 0.5, 0.5, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        assert!((curve(&line, 0.3) - 0.3).abs() < 1e-3);
    }

    #[test]
    fn strands_mix_the_two_colours_and_show_brighter_than_stored() {
        let p = Preset { a: [19, 13, 10], b: [1, 1, 1], texture: 0, flag: false, values: Default::default() };
        assert_eq!(display([255, 0, 64]), [255, 0, 128]);
        assert_eq!(strand(&p, 1.0), display(p.a));
        assert_eq!(strand(&p, 0.0), display(p.b));
        let m = strand(&p, 0.5);
        assert!(m[0] > display(p.b)[0] && m[0] < display(p.a)[0]);
        // brown reads as brown, not black
        assert!(display(p.a)[0] > 60 && display(p.a)[0] > display(p.a)[2]);
        let n = Noise { w: 2, h: 1, v: vec![0, 255] };
        assert_eq!((n.at([0.1, 0.5]), n.at([1.6, -3.0])), (0.0, 1.0));
        assert!((0..100).map(scatter).all(|x| (0.0..=1.0).contains(&x)));
        assert!((0..100).map(scatter).fold(0.0, |s, x| s + x) > 30.0);
    }

    #[test]
    fn bake_under_rgba_paints_scalp_and_overlay() {
        let mut px = vec![220u8; 8 * 8 * 4];
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let mut ov = vec![0u8; 8 * 8 * 4];
        let uv0 = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let uv_face = [[0.0, 0.0]; 4];
        let uv_scalp = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0u32, 1, 2, 0, 2, 3];
        let layer = UnderPaint {
            slot_name: "hair".into(),
            layer: UnderLayer {
                slot: 2,
                zone: 0,
                mask: 1,
                direction: 2,
                detail: 3,
                lo: 0.0,
                hi: 0.5,
                strength: 1.0,
                tile: 4.0,
                detail_scale: 4.0,
                opacity: 0.8,
                other_uv: true,
                mirror: [false, false],
            },
            a: [0.05, 0.03, 0.02],
            b: [0.02, 0.01, 0.01],
        };
        let fp1 = under_paint_fingerprint(std::slice::from_ref(&layer));
        assert_ne!(fp1, 0);
        let painted = bake_under_rgba_with(&mut px, Some(&mut ov), 8, 8, true, &uv0, &uv_face, &uv_scalp, &idx, &[layer], |h| match h {
            1 => Some(UnderTex { w: 2, h: 2, px: vec![0, 255, 0, 255].repeat(4) }),      // full green mask
            2 => Some(UnderTex { w: 2, h: 2, px: vec![128, 255, 0, 255].repeat(4) }),    // +Y direction
            3 => Some(UnderTex { w: 2, h: 2, px: vec![200, 0, 255, 255].repeat(4) }),    // detail r=200, b=255
            _ => None,
        });
        assert_eq!(painted, 1);
        // Diffuse darkened from 220 toward dark hair colour, and overlay has non-zero alpha!
        assert!(px[0] < 160, "expected darkened scalp diffuse, got {}", px[0]);
        assert!(ov[3] > 180, "expected strong scalp overlay alpha, got {}", ov[3]);
    }

    #[test]
    fn hex_hash_enable_field_decodes_presets_and_under_layers_without_names_dict() {
        let f = field_name;
        // Fresh installs emit hex "91053a31" instead of "enable" in Pso::to_json().
        let tex = |n: &str| serde_json::json!({"91053a31": true, "name": n});
        let mut layer = serde_json::json!({ "name": 0x1000_0001u32 });
        for (k, v) in [
            (f(crate::meta7a::joaat("mask")), tex("0000000000000011")),
            (f(0x3395_c260), tex("0000000000000022")),
            (f(0x3804_9c16), tex("0000000000000033")),
            (f(0x0a43_bed0), serde_json::json!(0.5)),
            (f(0x03a9_e780), serde_json::json!(0.0)),
            (f(0xdc78_6517), serde_json::json!(0.8)),
            (f(0xe7b3_7fd7), serde_json::json!(true)),
        ] {
            layer[k] = v;
        }
        let mut set_obj = serde_json::json!({ "name": 0x2000_0002u32 });
        set_obj[f(0xc13c_74b5)] = serde_json::json!({"name": 0x1000_0001u32});
        let mut preset_obj = serde_json::json!({
            "name": 0x3000_0003u32,
            "143a8221": 0xff0a_0d13u32,
            "88466a37": 0xff01_0101u32,
            "e7dff641": false,
        });
        preset_obj[f(0x0055_7ff5)] = tex("0000000000000044");
        let doc = serde_json::json!({
            "objects": {
                "090e63b51e875c1c": [set_obj],
                "9598b7e97fc56571": [layer],
                "2c87fd416f03dd54": [preset_obj],
            }
        });
        let mut t = Table::default();
        t.add(&doc);
        let layers = t.under_layers(0x2000_0002);
        assert_eq!(layers.len(), 1);
        assert_eq!((layers[0].mask, layers[0].direction, layers[0].detail), (0x11, 0x22, 0x33));
        assert_eq!(t.get(0x3000_0003).unwrap().texture, 0x44);
    }

    #[test]
    fn bake_under_rgba_dilates_into_uv0_seam_gutters_without_bleeding_into_other_triangles() {
        // 12x4 image:
        // - columns 0..2 are an uncovered UV0 seam gutter (left of UV0=0.25)
        // - columns 3..6 are a scalp triangle (UV0 x in [0.25, 0.50], scalp UV in [0..1])
        // - columns 6..12 are a non-scalp triangle (UV0 x in [0.50, 1.0], scalp UV out of 0..1)
        let mut px = vec![220u8; 12 * 4 * 4];
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let uv0 = [
            [0.25, 0.0], [0.50, 0.0], [0.50, 1.0], [0.25, 1.0],
            [0.50, 0.0], [1.00, 0.0], [1.00, 1.0], [0.50, 1.0],
        ];
        let uv_face = [[0.0, 0.0]; 8];
        let uv_scalp = [
            [0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0],
            [-1.0, -1.0], [-1.0, -1.0], [-1.0, -1.0], [-1.0, -1.0],
        ];
        let idx = [0u32, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
        let layer = UnderPaint {
            slot_name: "hair".into(),
            layer: UnderLayer {
                slot: 2,
                zone: 0,
                mask: 1,
                direction: 2,
                detail: 3,
                lo: 0.0,
                hi: 0.5,
                strength: 1.0,
                tile: 4.0,
                detail_scale: 4.0,
                opacity: 0.8,
                other_uv: true,
                mirror: [false, false],
            },
            a: [0.05, 0.03, 0.02],
            b: [0.02, 0.01, 0.01],
        };
        let painted = bake_under_rgba_with(&mut px, None, 12, 4, true, &uv0, &uv_face, &uv_scalp, &idx, &[layer], |h| match h {
            1 => Some(UnderTex { w: 2, h: 2, px: vec![0, 255, 0, 255].repeat(4) }),
            2 => Some(UnderTex { w: 2, h: 2, px: vec![128, 255, 0, 255].repeat(4) }),
            3 => Some(UnderTex { w: 2, h: 2, px: vec![200, 0, 255, 255].repeat(4) }),
            _ => None,
        });
        assert_eq!(painted, 1);
        // Uncovered gutter column x=0 (row 2) was dilated from the scalp edge.
        assert!(px[(2 * 12 + 0) * 4] < 160, "expected gutter x=0 dilated, got {}", px[(2 * 12 + 0) * 4]);
        // Covered non-scalp triangle column x=8 (row 2) stayed unpainted skin.
        assert_eq!(px[(2 * 12 + 8) * 4], 220, "must not bleed into occupied non-scalp triangle");
    }

    #[test]
    fn head_hair_slot_filter_excludes_body_hair_under_layers() {
        for ok in ["hair", "brows", "lashes", "beard", "chin", "chops", "stubble"] {
            assert!(is_head_hair_slot(ok), "expected head hair slot {ok:?} accepted");
        }
        for body in ["leghairfull", "chesthairfull", "genitalhairfull", "armpithairfull", "body hair", "bodyhair"] {
            assert!(!is_head_hair_slot(body), "expected body hair slot {body:?} excluded from head under-layers");
        }
    }

    #[test]
    fn part_skin_zone_and_multi_zone_under_layers_route_cleanly() {
        assert_eq!(part_skin_zone("cs_a_head_fr1_000_m", "head"), Some(0));
        assert_eq!(part_skin_zone("hand_fr1_000_nude_cull", "body upper"), Some(1));
        assert_eq!(part_skin_zone("bodynipplesgen_fr1_000_regular_ws00_full", "nipples"), Some(1));
        assert_eq!(part_skin_zone("feet_fr1_000_nude_cull", "body lower"), Some(2));
        assert_eq!(part_skin_zone("bodygenitalsgen_fr1_008_regular_ws00_full", "genitals"), Some(2));
        assert_eq!(part_skin_zone("pantsjeans_fr1_000_full", "bottom"), None);

        let f = field_name;
        let tex = |n: &str| serde_json::json!({"enable": true, "name": n});
        let make_layer = |id: u32, zone: u8, mask: &str| {
            let mut o = serde_json::json!({ "name": id, "229ac1bf": zone });
            o[f(crate::meta7a::joaat("mask"))] = tex(mask);
            o[f(0x3395_c260)] = tex("0000000000000002");
            o[f(0x3804_9c16)] = tex("0000000000000003");
            o
        };
        let make_set = |id: u32, layer_id: u32, zone: u8| {
            let mut s = serde_json::json!({ "name": id, "229ac1bf": zone });
            s[f(0xc13c_74b5)] = serde_json::json!({"name": layer_id});
            s
        };
        let doc = serde_json::json!({
            "objects": {
                "090e63b51e875c1c": [
                    make_set(0x100, 0x10, 0),
                    make_set(0x200, 0x20, 1),
                    make_set(0x300, 0x30, 2),
                ],
                "9598b7e97fc56571": [
                    make_layer(0x10, 0, "0000000000000010"),
                    make_layer(0x20, 1, "0000000000000020"),
                    make_layer(0x30, 2, "0000000000000030"),
                ],
                "2c87fd416f03dd54": [{
                    "name": 0x999u32,
                    "143a8221": 0xff10_0c0au32,
                    "88466a37": 0xff05_0403u32,
                    "e7dff641": false,
                }]
            }
        });
        let mut t = Table::default();
        t.add(&doc);
        assert_eq!(t.under_layers(0x100)[0].zone, 0);
        assert_eq!(t.under_layers(0x200)[0].zone, 1);
        assert_eq!(t.under_layers(0x300)[0].zone, 2);

        let mk_part = |slot: &str, ls: &str| crate::pedlook::LookPart {
            slot: slot.into(),
            drawable: format!("{slot}_test_full"),
            item: String::new(),
            state: None,
            strands: true,
            guid: None,
            tint: None,
            colour: None,
            colour_tag: None,
            hair_preset: Some("00000999".into()),
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: Some(ls.into()),
            preset: None,
            preset_colours: vec![],
            tex_remap: vec![],
            skins: vec![],
            decorations: vec![],
            skin_tone: None,
            skin_overlays: vec![],
            found_by: "test",
            category: None,
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            hair_state: None,
            skin_from: None,
            state_guids: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        let parts = vec![
            mk_part("hair", "00000100"),
            mk_part("chesthairfull", "00000200"),
            mk_part("body hair", "00000300"),
        ];
        let z0 = under_paints_for_zone(&parts, &t, 0);
        let z1 = under_paints_for_zone(&parts, &t, 1);
        let z2 = under_paints_for_zone(&parts, &t, 2);
        assert_eq!(z0.len(), 1);
        assert_eq!(z0[0].layer.mask, 0x10);
        assert_eq!(z1.len(), 1);
        assert_eq!(z1[0].layer.mask, 0x20);
        assert_eq!(z2.len(), 1);
        assert_eq!(z2[0].layer.mask, 0x30);
        assert_eq!(under_paints_for_all_zones(&parts, &t).len(), 3);
    }

    #[test]
    fn export_under_raw_textures_saves_all_zones_and_dedups() {
        let dir = std::env::temp_dir().join(format!("sixng_hairunder_raw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sink = crate::rawtex::RawTexSink::new(&dir);
        let mk_up = |zone: u8, slot_name: &str, mask: u64, dir_h: u64, det: u64| UnderPaint {
            slot_name: slot_name.into(),
            layer: UnderLayer {
                slot: 0,
                zone,
                mask,
                direction: dir_h,
                detail: det,
                lo: 0.2,
                hi: 0.8,
                strength: 0.9,
                tile: 1.0,
                detail_scale: 1.0,
                opacity: 1.0,
                other_uv: zone == 0,
                mirror: [false; 2],
            },
            a: [0.2; 3],
            b: [0.4; 3],
        };
        let layers = vec![
            mk_up(0, "hair", 0x101, 0x102, 0x103),
            mk_up(1, "chesthair", 0x201, 0, 0x103),
            mk_up(2, "bodyhair", 0x301, 0x302, 0),
        ];
        export_under_raw_textures_with(&sink, "part_test", &layers, |h| {
            Some((vec![(h & 0xff) as u8, 128, 64, 255].repeat(4), 2, 2))
        });
        // 6 unique non-zero hashes (0x103 shared across zone 0 & zone 1 -> deduplicated on disk)
        assert_eq!(sink.file_count(), 6);
        assert_eq!(sink.entry_count(), 7);
        assert!(dir.join("hair_under").join("0000000000000101.png").is_file());
        assert!(dir.join("hair_under").join("0000000000000201.png").is_file());
        assert!(dir.join("hair_under").join("0000000000000302.png").is_file());
        let manifest = sink.write_manifest().unwrap().unwrap();
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(text.contains("\"zone 0 (scalp (TEXCOORD_3))\""));
        assert!(text.contains("\"zone 1 (body (TEXCOORD_2))\""));
        assert!(text.contains("\"zone 2 (body (TEXCOORD_2))\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn under_paints_for_outfit_honors_strand_colours_and_family_fallback() {
        let mut t = Table::default();
        // Template hair_preset is dark brown (`[19, 13, 10]` / `[1, 1, 1]`)
        t.presets.insert(
            "11111111".into(),
            Preset { a: [19, 13, 10], b: [1, 1, 1], texture: 0, flag: false, values: Default::default() },
        );
        // Non-TOC grey family fallback target (`joaat("gray_light_000")`)
        let gray_light_h = format!("{:08x}", crate::meta7a::joaat("gray_light_000"));
        t.presets.insert(
            gray_light_h,
            Preset { a: [21, 15, 12], b: [73, 58, 50], texture: 0, flag: false, values: Default::default() },
        );
        t.under.insert(
            "00000100".into(),
            vec![UnderLayer {
                slot: 2,
                zone: 0,
                mask: 0x10,
                direction: 0x11,
                detail: 0x12,
                lo: 0.1,
                hi: 0.9,
                strength: 0.5,
                tile: 10.0,
                detail_scale: 10.0,
                opacity: 1.0,
                other_uv: true,
                mirror: [false; 2],
            }],
        );
        let part = crate::pedlook::LookPart {
            slot: "hair".into(),
            drawable: "hair_test_full".into(),
            item: "1".into(),
            state: None,
            strands: true,
            guid: None,
            tint: None,
            colour: None,
            colour_tag: None,
            hair_preset: Some("11111111".into()),
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: Some("00000100".into()),
            preset_colours: vec![],
            preset: None,
            tex_remap: vec![],
            skins: vec![],
            decorations: vec![],
            skin_tone: None,
            skin_overlays: vec![],
            found_by: "test",
            category: None,
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            hair_state: None,
            skin_from: None,
            state_guids: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        let parts = vec![part];
        let override_h = crate::meta7a::joaat("test_gray_set");
        let strand_colours = vec![("864b03ae".into(), format!("{override_h:08x}"))];
        let strand_families = vec![("864b03ae".into(), format!("{:08x}", crate::meta7a::joaat("grey")))];

        // 1. TOC path with StrandData: derives silver-gray root linear colours from the colour set
        let tables_json = serde_json::json!({
            "colour_ramps": {
                "R0": { "colours": [[0.62, 0.60, 0.57], [0.27, 0.23, 0.20], [0.29, 0.22, 0.15], [0.26, 0.18, 0.12]], "curve": [[0.0,0.0],[0.3,0.3],[0.6,0.6],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0]] },
                "R1": { "colours": [[0.32, 0.29, 0.27], [0.47, 0.37, 0.31], [0.30, 0.22, 0.15], [0.31, 0.26, 0.22]], "curve": [[0.0,0.0],[0.3,0.3],[0.6,0.6],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0]] }
            },
            "colour_sets": {
                "TestGray": { "hash": format!("{override_h:08x}"), "colours": ["R0", "R1", "R1", "R0"] }
            },
            "parameter_ramps": {},
            "parameter_sets": {}
        });
        let sd = StrandData::from_json(&tables_json);
        let toc = under_paints_for_outfit(&parts, &strand_colours, &strand_families, &t, Some(&sd));
        assert_eq!(toc.len(), 1);
        assert!(toc[0].b[0] > 0.30, "expected silver-gray primary root in b, got {:?}", toc[0].b);
        assert!(toc[0].a[0] > 0.07 && toc[0].a[0] < 0.12, "expected warm gray-brown slot-2 root in a, got {:?}", toc[0].a);

        // 2. Non-TOC path without StrandData: uses grey family fallback (`gray_light_000`) instead of dark brown `11111111`
        let nontoc = under_paints_for_outfit(&parts, &strand_colours, &strand_families, &t, None);
        assert_eq!(nontoc.len(), 1);
        assert!((nontoc[0].b[0] - 73.0 / 255.0).abs() < 1e-5, "expected gray_light_000 fallback, got {:?}", nontoc[0].b);
    }

    #[test]
    fn colour_presets_override_resolution_and_under_paint_retint() {
        assert_eq!(human_colour_set_name("Blonde_Golden_000"), "Blonde Golden");
        assert_eq!(human_colour_set_name("Color_S01_Black_Jet_002"), "Black Jet 3 (S01)");
        assert_eq!(human_colour_set_name("MultiColor_Black_Blonde_000"), "Black / Blonde");
        assert_eq!(human_colour_set_name("Lavander_000"), "Lavender");
        assert!(is_human_colour_set("Blonde_Golden_000"));
        assert!(!is_human_colour_set("Fur_Black_00"));
        assert!(!is_human_colour_set("CRM_TestAnimal_M_000"));
        assert!(!is_human_colour_set("Albedo_White_000"));

        assert_eq!(parse_hex_rgb("#ff8040"), Some([0xff, 0x80, 0x40]));
        assert_eq!(parse_hex_rgb("#f84"), Some([0xff, 0x88, 0x44]));
        assert_eq!(parse_hex_rgb("ff8040"), None);

        let h_blonde = crate::meta7a::joaat("blonde_golden_000");
        let h_fur = crate::meta7a::joaat("fur_black_00");
        let tables_json = serde_json::json!({
            "colour_ramps": {
                "R_Blonde": { "colours": [[0.80, 0.70, 0.45], [0.85, 0.75, 0.50], [0.90, 0.80, 0.55], [0.92, 0.84, 0.60]], "curve": [[0.0,0.0],[0.3,0.3],[0.6,0.6],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0]] },
                "R_Fur": { "colours": [[0.05, 0.05, 0.05], [0.05, 0.05, 0.05], [0.05, 0.05, 0.05], [0.05, 0.05, 0.05]], "curve": [[0.0,0.0],[0.3,0.3],[0.6,0.6],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0],[1.0,1.0]] }
            },
            "colour_sets": {
                "Blonde_Golden_000": { "hash": format!("{h_blonde:08x}"), "colours": ["R_Blonde", "R_Blonde", "R_Blonde", "R_Blonde"] },
                "Fur_Black_00": { "hash": format!("{h_fur:08x}"), "colours": ["R_Fur", "R_Fur", "R_Fur", "R_Fur"] }
            },
            "parameter_ramps": {},
            "parameter_sets": {}
        });
        let sd = StrandData::from_json(&tables_json);
        assert_eq!(sd.colour_set_name(h_blonde), Some("Blonde_Golden_000"));

        let mut sc = crate::shops::ShopCatalog::default();
        sc.hair_dyes.push(crate::shops::HairDyeItem {
            id: "00004000".into(),
            id_hash: 0x0000_4000,
            label: "Golden Blonde".into(),
            label_hash: Some("00004000".into()),
            category: "864b03ae".into(),
            colour_set: format!("{h_blonde:08x}"),
            price: Some(45),
        });

        let presets = build_colour_presets(Some(&sd), None, Some(&sc), None);
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].name, "Golden Blonde");
        assert_eq!(presets[0].source, "barbershop");
        assert!(presets[0].human);
        assert!(!presets[1].human);

        // Resolve by localized dye name, index, 0x-hex, and #RRGGBB
        let ov_name = resolve_colour_override("Golden Blonde", &presets, Some(&sd), None, None).unwrap();
        assert_eq!(ov_name, HairColourOverride::ColourSet { hash: h_blonde, name: "Golden Blonde".into() });
        let ov_idx = resolve_colour_override("0", &presets, Some(&sd), None, None).unwrap();
        assert_eq!(ov_idx, ov_name);
        let ov_hex = resolve_colour_override(&format!("0x{h_blonde:08x}"), &presets, Some(&sd), None, None).unwrap();
        assert_eq!(ov_hex, ov_name);
        let ov_rgb = resolve_colour_override("#cc3366", &presets, Some(&sd), None, None).unwrap();
        assert_eq!(ov_rgb, HairColourOverride::Rgb { srgb: [0xcc, 0x33, 0x66], name: "#CC3366".into(), palette_index: None });

        // Strand ramps & UnderPaint retinting
        let ramps = override_strand_ramps(&ov_rgb, Some(&sd), None).expect("rgb ramps");
        assert!(ramps[0].at(0.5)[0] > 0.7 && ramps[0].at(0.5)[1] < 0.25);

        let mut t = Table::default();
        t.under.insert(
            "00000100".into(),
            vec![UnderLayer {
                slot: 0,
                zone: 0,
                mask: 1,
                direction: 2,
                detail: 3,
                lo: 0.1,
                hi: 0.9,
                strength: 1.0,
                tile: 20.0,
                detail_scale: 10.0,
                opacity: 1.0,
                other_uv: false,
                mirror: [false, false],
            }],
        );
        let part = crate::pedlook::LookPart {
            slot: "hair".into(),
            drawable: "hair_test_full".into(),
            item: "00000001".into(),
            state: None,
            strands: true,
            guid: None,
            tint: None,
            colour: None,
            colour_tag: None,
            hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: Some("00000100".into()),
            preset_colours: vec![],
            preset: None,
            tex_remap: vec![],
            skins: vec![],
            decorations: vec![],
            skin_tone: None,
            skin_overlays: vec![],
            found_by: "test",
            category: None,
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            hair_state: None,
            skin_from: None,
            state_guids: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        let ups = under_paints_for_outfit_with_override(&[part], &[], &[], &t, Some(&sd), Some(&ov_rgb));
        assert_eq!(ups.len(), 1);
        assert!(ups[0].b[0] > 0.5 && ups[0].b[1] < 0.06, "expected crimson linear RGB in UnderPaint, got {:?}", ups[0].b);
    }
}
