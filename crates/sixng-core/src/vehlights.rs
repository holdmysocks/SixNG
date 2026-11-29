//! Vehicle light patterns: which lamps flash, and how, with the siren on.
//!
//! A pattern record (`0f93517e`) lists lamps by the hash of their bone
//! (`siren12`, `indicator_lf`, `strobelight_1` ...), each with steps of a
//! phase offset (half float, mostly 0..1) and a flash type number. The
//! records sit in three places: the vehicle library (data.rpf), a shared
//! pattern pack and a light pack per emergency vehicle (packs.rpf).
//!
//! A configuration reaches a pattern through its parts: part record
//! (`0caef606`) -> modifier list (`61e1e572`) -> link record (`da592d57`)
//! -> pattern names (`1ff6a884`). A light pack whose pattern a vehicle
//! links is taken as that vehicle's; it also holds patterns no part links
//! (the ambulance's has 9, 3 linked), given as the vehicle's `pack`
//! patterns, since how the game picks among them is not known.
//!
//! A lamp's light: its record (`ba860a07`) names a light set (`066532dd`)
//! of a light archetype (`ea42cb63`: in the library the set name in the
//! high half and the archetype's name hash in the low half, in the packs
//! the archetype's 64-bit id). The archetypes are ordinary archetypes of
//! levels.rpf (`82d6fc83`, name at +0x74, id at +0) whose extension holds
//! named light sets (`76402c3c`) of lights (`f54b227b`, colour and
//! intensity). All of the vehicles' sit in one resource; it is found by a
//! scan of levels.rpf (two minutes) and kept in
//! `<work>/index/vehicle_light_archetypes.json`.
//!
//! Light animation waveforms: field `1b953013` (`texture64`, kept as `clock`
//! in `vehicles.json`) is the 64-bit texture id of a waveform-and-colour
//! atlas in the vehicle texture stores (`R8G8B8A8_UNORM`; two atlases are in
//! use: a 512 x 512 emergency siren/strobe atlas and a 256 x 256 general
//! vehicle/aircraft/flicker atlas). Each flash type number `k` addresses a
//! 12-pixel horizontal band counted from the bottom of the texture
//! (`from_bot = 12 * k .. 12 * k + 12`), split into three 4-pixel sub-rows:
//! `[0..4)` looping waveform, `[4..8)` turn-on transition, `[8..12)` turn-off
//! transition (track 0 is black/off, track 1 steady white, higher tracks
//! hold coloured steady, strobe, wig-wag, alternating and rotating-beacon
//! waveforms). Horizontal X advances at 30 pixels per second at `speed = 1.0`
//! (`256 px = 8.533 s`, `512 px = 17.067 s`), and `offset` is a shift in
//! texture-time seconds (applied after `speed`: half-cycle `4.265625 s` =
//! `128 / 30 s` is identical at speeds 6, 9 and 11). The sampled RGB
//! multiplies the lamp's light-set colour (white ambulance siren sets take
//! red/blue/amber/white from the atlas; white DRLs use amber track 7 for
//! switchback indicators while amber indicators use white track 6).

use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use anyhow::{anyhow, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

const PATTERN: u32 = 0x0f93_517e;
const PATTERN_LAMPS: u32 = 0xd3d4_919b;
const PATTERN_SPEED: u32 = 0x699d_d4d9;
const PATTERN_CLOCK: u32 = 0x1b95_3013;
const SLOT: u32 = 0x37a6_f9ef;
const LAMP_BONE: u32 = 0x3950_39a9;
const LAMP_STEPS: u32 = 0xa478_703e;
const STEP_OFFSET: u32 = 0xa13c_79ef;
/// The flash type: a byte in the packs, a u16 in the library.
const STEP_TYPE: [u32; 2] = [0x5b92_fa4b, 0xfc46_055f];
const NAME: u32 = 0xe6e1_7f14;
const PART: u32 = 0x0cae_f606;
const PART_LIST: u32 = 0x61e1_e572;
const LINK: u32 = 0xda59_2d57;
const LINK_PATTERNS: u32 = 0x1ff6_a884;
const LAMP_SET: u32 = 0x8654_00aa;
const SET_LAMPS: u32 = 0x804f_dca7;
const LAMP_REF: u32 = 0x079b_aba7;
const LAMP_ARCHETYPE: u32 = 0x0665_32dd;
const LAMP_ARCH_REF: u32 = 0xea42_cb63;
const LINK_SETS: u32 = 0xdd46_6dfe;
const LIGHT_SET: u32 = 0x7640_2c3c;
const ARCH_ID: u32 = 0x8bfb_6095;
const LIGHT_TABLE_FORMAT: u32 = 1;

/// Lamp archetype names found by guessing (joaat of the lower-case name).
const ARCHETYPES: [&str; 9] = ["red", "amber", "halogen", "halogen_warm", "led", "led_warm_white", "warm_white", "indicator_amber", "amber_roof_spotlight"];

#[derive(Clone, Debug)]
pub struct Pattern {
    pub name: u32,
    pub slot: u32,
    pub speed: f32,
    pub clock: String,
    /// bone hash, then its steps: (offset, flash type)
    pub lamps: Vec<(u32, Vec<(f32, u32)>)>,
}

#[derive(Default)]
struct Pack {
    patterns: Vec<Pattern>,
    /// part name -> modifier names
    parts: HashMap<u32, Vec<u32>>,
    /// link name -> pattern names
    links: HashMap<u32, Vec<u32>>,
    /// lamp bone hash -> archetype name hash
    archetypes: HashMap<u32, u32>,
    /// lamp set name -> lamps: (bone hash, light set name, archetype reference)
    lamp_sets: HashMap<u32, Vec<(u32, u32, u64)>>,
    /// link name -> lamp set names
    link_sets: HashMap<u32, Vec<u32>>,
}

/// The named light sets of the vehicles' light archetypes.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct LightTable {
    format: u32,
    /// every resource of levels.rpf was looked at
    complete: bool,
    /// archetype name hash, archetype id (hex), light set name hash, RGB,
    /// intensity (of the set's brightest light)
    sets: Vec<(u32, String, u32, [u8; 3], f32)>,
}

#[derive(Default)]
pub struct Index {
    patterns: HashMap<u32, Pattern>,
    parts: HashMap<u32, Vec<u32>>,
    links: HashMap<u32, Vec<u32>>,
    /// the light packs of single vehicles
    packs: Vec<Pack>,
    lamp_sets: HashMap<u32, Vec<(u32, u32, u64)>>,
    link_sets: HashMap<u32, Vec<u32>>,
    /// (archetype name, light set name) -> RGB, intensity
    lights: HashMap<(u32, u32), ([u8; 3], f32)>,
    /// archetype id -> name
    arch_ids: HashMap<u64, u32>,
    pub n_patterns: usize,
}

fn get<'v>(v: &'v Value, h: u32) -> Option<&'v Value> {
    v.get(meta7a::field_name(h))
}

fn u32s(v: Option<&Value>) -> Vec<u32> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64().map(|x| x as u32)).collect()).unwrap_or_default()
}

fn read(m: &Meta) -> Pack {
    let mut p = Pack::default();
    let name = |v: &Value| get(v, NAME).and_then(|x| x.as_u64()).map(|x| x as u32);
    for o in m.objects(PATTERN) {
        let Some(v) = m.object(PATTERN, o, 0) else { continue };
        let Some(n) = name(&v) else { continue };
        let lamps = get(&v, PATTERN_LAMPS)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|l| {
                        let bone = get(l, LAMP_BONE)?.as_u64()? as u32;
                        let steps = get(l, LAMP_STEPS)?
                            .as_array()?
                            .iter()
                            .map(|s| (get(s, STEP_OFFSET).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32, STEP_TYPE.iter().find_map(|h| get(s, *h)?.as_u64()).unwrap_or(0) as u32))
                            .collect();
                        Some((bone, steps))
                    })
                    .collect()
            })
            .unwrap_or_default();
        p.patterns.push(Pattern {
            name: n,
            slot: get(&v, SLOT).and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            speed: get(&v, PATTERN_SPEED).and_then(|x| x.as_f64()).unwrap_or(1.0) as f32,
            clock: get(&v, PATTERN_CLOCK).and_then(|x| x.as_str()).unwrap_or("").to_string(),
            lamps,
        });
    }
    for o in m.objects(PART) {
        let Some(v) = m.object(PART, o, 0) else { continue };
        if let Some(n) = name(&v) {
            p.parts.insert(n, u32s(get(&v, PART_LIST)));
        }
    }
    for o in m.objects(LINK) {
        let Some(v) = m.object(LINK, o, 0) else { continue };
        let pats = u32s(get(&v, LINK_PATTERNS));
        if let (Some(n), false) = (name(&v), pats.is_empty()) {
            p.links.insert(n, pats);
        }
        let sets = u32s(get(&v, LINK_SETS));
        if let (Some(n), false) = (name(&v), sets.is_empty()) {
            p.link_sets.insert(n, sets);
        }
    }
    for o in m.objects(LAMP_SET) {
        let Some(v) = m.object(LAMP_SET, o, 0) else { continue };
        let mut lamps = Vec::new();
        for l in get(&v, SET_LAMPS).and_then(|x| x.as_array()).into_iter().flatten() {
            // the bone is the low half of a 64-bit reference
            let bone = get(l, LAMP_REF).and_then(|x| x.as_str()).and_then(|s| u32::from_str_radix(s.get(8..)?, 16).ok());
            if let (Some(b), Some(a)) = (bone, get(l, LAMP_ARCHETYPE).and_then(|x| x.as_u64())) {
                p.archetypes.insert(b, a as u32);
                let arch = get(l, LAMP_ARCH_REF).and_then(|x| x.as_str()).and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
                lamps.push((b, a as u32, arch));
            }
        }
        if let Some(n) = name(&v) {
            p.lamp_sets.insert(n, lamps);
        }
    }
    p
}

/// Every light pattern of the library and the packs.
pub fn build(game_root: &Path, work: &Path) -> Result<Index> {
    let mut ix = Index::default();
    for archive in ["data.rpf", "packs.rpf"] {
        let ixp = crate::scan::index_path(&work.join("index"), archive);
        let es: Vec<crate::scan::Entry> =
            crate::scan::load_index(&ixp).map_err(|e| anyhow!("{archive} index ({}): {e}; index it first", ixp.display()))?.entries.into_iter().filter(|e| e.kind == crate::classify::Kind::Resource && e.sub == "7a").collect();
        let path = game_root.join(archive);
        let found: Vec<(bool, Pack)> = es
            .par_iter()
            .filter_map(|e| {
                let r = Resource::load_sys(&path, e).ok()?;
                let m = Meta::parse(&r)?;
                if !m.structs.contains_key(&PATTERN) && !m.structs.contains_key(&LINK) {
                    return None;
                }
                // a light pack of one vehicle: patterns beside its lamp
                // sets, unlike the shared pattern pack (no lamp sets) and
                // the merged tables (every vehicle's lamp sets)
                let sets = m.objects(LAMP_SET).len();
                let own = archive == "packs.rpf" && (1..100).contains(&sets);
                let p = read(&m);
                Some((own && !p.patterns.is_empty(), p))
            })
            .collect();
        for (own, p) in found {
            ix.n_patterns += p.patterns.len();
            for pt in &p.patterns {
                ix.patterns.entry(pt.name).or_insert_with(|| pt.clone());
            }
            for (k, v) in &p.parts {
                // only parts that reach a link are worth keeping
                if !v.is_empty() {
                    ix.parts.entry(*k).or_default().extend(v);
                }
            }
            for (k, v) in &p.links {
                ix.links.entry(*k).or_default().extend(v);
            }
            for (k, v) in &p.link_sets {
                ix.link_sets.entry(*k).or_default().extend(v);
            }
            for (k, v) in &p.lamp_sets {
                ix.lamp_sets.entry(*k).or_insert_with(|| v.clone());
            }
            if own {
                ix.packs.push(p);
            }
        }
    }
    let (links, link_sets) = (&ix.links, &ix.link_sets);
    ix.parts.retain(|_, v| v.iter().any(|m| links.contains_key(m) || link_sets.contains_key(m)));
    // the light archetypes the lamps name
    let (mut names, mut ids) = (HashSet::new(), HashSet::new());
    for &(_, set, arch) in ix.lamp_sets.values().flatten() {
        if (arch >> 32) as u32 == set {
            names.insert(arch as u32);
        } else if arch != 0 {
            ids.insert(arch);
        }
    }
    let t = light_table(game_root, work, &names, &ids);
    for (arch, id, set, rgb, intensity) in t.sets {
        ix.lights.insert((arch, set), (rgb, intensity));
        if let Ok(id) = u64::from_str_radix(&id, 16) {
            ix.arch_ids.insert(id, arch);
        }
    }
    Ok(ix)
}

/// The light sets of one resource's archetypes, when it holds one of the
/// wanted archetypes.
fn light_rows(path: &Path, e: &crate::scan::Entry, names: &HashSet<u32>, ids: &HashSet<u64>) -> Option<Vec<(u32, String, u32, [u8; 3], f32)>> {
    let r = Resource::load_sys(path, e).ok()?;
    let m = Meta::parse(&r)?;
    if !m.structs.contains_key(&LIGHT_SET) {
        return None;
    }
    let objs = m.objects(crate::lights::ARCHETYPE);
    if !objs.iter().any(|&o| names.contains(&r.u32(o + 0x74)) || ids.contains(&r.u64(o))) {
        return None;
    }
    let mut rows = Vec::new();
    for o in objs {
        let Some(v) = m.object(crate::lights::ARCHETYPE, o, 0) else { continue };
        let (Some(arch), Some(id)) = (get(&v, NAME).and_then(|x| x.as_u64()), get(&v, ARCH_ID).and_then(|x| x.as_str())) else { continue };
        for ext in v["extensions"].as_array().into_iter().flatten() {
            for set in ext["instances"].as_array().into_iter().flatten() {
                let Some(n) = get(set, NAME).and_then(|x| x.as_u64()) else { continue };
                // the set's brightest light
                let best = set["instances"].as_array().into_iter().flatten().filter_map(|l| {
                    let c = l["colour"].as_array()?;
                    let rgb: [u8; 3] = std::array::from_fn(|k| c.get(k).and_then(|x| x.as_u64()).unwrap_or(255) as u8);
                    Some((rgb, l["intensity"].as_f64().unwrap_or(0.0) as f32))
                });
                if let Some((rgb, i)) = best.max_by(|a, b| a.1.total_cmp(&b.1)) {
                    rows.push((arch as u32, id.to_string(), n as u32, rgb, i));
                }
            }
        }
    }
    Some(rows)
}

/// The light sets of the wanted archetypes, from the cache or a scan of
/// levels.rpf's meta resources: the first resource (in index order) that
/// holds one is taken
/// when it covers them all (it does: the vehicles' light archetypes share a
/// resource), otherwise every resource is read.
fn light_table(game_root: &Path, work: &Path, names: &HashSet<u32>, ids: &HashSet<u64>) -> LightTable {
    let covers = |t: &LightTable| {
        let (have_n, have_i): (HashSet<u32>, HashSet<u64>) = (t.sets.iter().map(|s| s.0).collect(), t.sets.iter().filter_map(|s| u64::from_str_radix(&s.1, 16).ok()).collect());
        names.iter().all(|n| have_n.contains(n)) && ids.iter().all(|i| have_i.contains(i))
    };
    let p = work.join("index").join("vehicle_light_archetypes.json");
    if let Some(t) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<LightTable>(&b).ok()).filter(|t| t.format == LIGHT_TABLE_FORMAT && (t.complete || covers(t))) {
        return t;
    }
    let Ok(ix) = crate::scan::load_index(&crate::scan::index_path(&work.join("index"), "levels.rpf")) else { return LightTable::default() };
    let es: Vec<&crate::scan::Entry> = ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Resource && e.sub == "7a").collect();
    let path = game_root.join("levels.rpf");
    let mut t = LightTable { format: LIGHT_TABLE_FORMAT, complete: false, sets: es.par_iter().find_map_first(|e| light_rows(&path, e, names, ids)).unwrap_or_default() };
    if !covers(&t) {
        t.sets = es.par_iter().filter_map(|e| light_rows(&path, e, names, ids)).flatten().collect();
        t.complete = true;
    }
    if let Ok(b) = serde_json::to_vec(&t) {
        let _ = crate::atomic::write(&p, b);
    }
    t
}

fn archetype_name(h: u32) -> String {
    ARCHETYPES.iter().find(|n| meta7a::joaat(n) == h).map_or_else(|| format!("{h:08x}"), |n| n.to_string())
}

fn pattern_json(p: &Pattern) -> Value {
    json!({
        "slot": format!("{:08x}", p.slot),
        "speed": p.speed,
        "clock": p.clock,
        "lamps": p.lamps.iter().map(|(b, s)| json!({"bone": format!("{b:08x}"), "steps": s.iter().map(|(o, t)| json!([o, t])).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    })
}

impl Index {
    /// The patterns the parts of one configuration link, in part order.
    pub fn linked(&self, parts: &[u32]) -> Vec<u32> {
        let mut out = Vec::new();
        for p in parts {
            for m in self.parts.get(p).into_iter().flatten() {
                for n in self.links.get(m).into_iter().flatten() {
                    if !out.contains(n) {
                        out.push(*n);
                    }
                }
            }
        }
        out
    }

    /// The light of a lamp: RGB and intensity of its light set.
    fn light(&self, set: u32, arch: u64) -> Option<([u8; 3], f32)> {
        let a = if (arch >> 32) as u32 == set { arch as u32 } else { *self.arch_ids.get(&arch)? };
        self.lights.get(&(a, set)).copied()
    }

    /// What a vehicle with these parts (over all its configurations) has:
    /// `patterns` by name (the linked ones and its light packs'), `pack`
    /// (the names in its light packs), `archetypes` (lamp bone hash ->
    /// light set name) and `lamp_lights` (lamp bone hash -> [RRGGBB,
    /// intensity] of its light set). None without any pattern.
    pub fn for_vehicle(&self, parts: &BTreeSet<u32>) -> Option<Value> {
        let mut pats: BTreeMap<String, Value> = BTreeMap::new();
        let mut pack = Vec::new();
        let mut arch: BTreeMap<String, String> = BTreeMap::new();
        let mut lamp_lights: BTreeMap<String, Value> = BTreeMap::new();
        let mut add = |lamps: &[(u32, u32, u64)], arch: &mut BTreeMap<String, String>| {
            for &(bone, set, a) in lamps {
                arch.entry(format!("{bone:08x}")).or_insert_with(|| archetype_name(set));
                if let Some((rgb, i)) = self.light(set, a) {
                    lamp_lights.entry(format!("{bone:08x}")).or_insert_with(|| json!([format!("{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]), i]));
                }
            }
        };
        let all: Vec<u32> = parts.iter().copied().collect();
        let linked = self.linked(&all);
        // its light packs: the ones holding a pattern it links
        for p in self.packs.iter().filter(|p| p.patterns.iter().any(|pt| linked.contains(&pt.name))) {
            for pt in &p.patterns {
                pats.insert(format!("{:08x}", pt.name), pattern_json(pt));
                pack.push(format!("{:08x}", pt.name));
            }
            for (b, a) in &p.archetypes {
                arch.insert(format!("{b:08x}"), archetype_name(*a));
            }
            // lamp sets by name hash, lowest first: a bone in several sets
            // takes the lowest set's light, the same on every run (the map's
            // own order is random per process)
            let mut sets: Vec<_> = p.lamp_sets.iter().collect();
            sets.sort_unstable_by_key(|(k, _)| **k);
            for (_, lamps) in sets {
                add(lamps, &mut arch);
            }
        }
        // the lamp sets its parts link
        for p in &all {
            for m in self.parts.get(p).into_iter().flatten() {
                for s in self.link_sets.get(m).into_iter().flatten() {
                    if let Some(lamps) = self.lamp_sets.get(s) {
                        add(lamps, &mut arch);
                    }
                }
            }
        }
        drop(add);
        for n in linked {
            if let Some(pt) = self.patterns.get(&n) {
                pats.entry(format!("{n:08x}")).or_insert_with(|| pattern_json(pt));
            }
        }
        (!pats.is_empty() || !lamp_lights.is_empty()).then(|| json!({"patterns": pats, "pack": pack, "archetypes": arch, "lamp_lights": lamp_lights}))
    }
}

/// Height in pixels of one animation track in a light-animation texture,
/// counted from the bottom of the image: `[0..4)` loop, `[4..8)` turn-on
/// transition, `[8..12)` turn-off transition.
pub const TRACK_PITCH: u32 = 12;
/// Pixel offset from the bottom of a track to the middle of its 4-pixel
/// looping waveform sub-row.
pub const LOOP_ROW_OFFSET: u32 = 2;
/// Horizontal playback rate in pixels per second at `speed = 1.0`.
pub const ANIM_FPS: f64 = 30.0;

fn srgb_u8_to_linear(v: u8) -> f32 {
    let x = v as f32 / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Parse a pattern's 64-bit `texture64` (`clock`) hex string.
pub fn parse_texture_id(s: &str) -> Option<u64> {
    let s = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    if s.is_empty() {
        return None;
    }
    u64::from_str_radix(s, 16).ok().filter(|&id| id != 0)
}

/// A decoded vehicle light-animation waveform-and-colour atlas (`1b953013`,
/// `texture64` in `0f93517e` pattern records).
#[derive(Clone, Debug)]
pub struct LightAnimTex {
    pub width: u32,
    pub height: u32,
    /// Decoded linear RGB rows (top-to-bottom, `width * height` entries).
    rgb: Vec<[f32; 3]>,
}

impl LightAnimTex {
    /// Build from top-to-bottom RGBA8 pixels (`R8G8B8A8_UNORM`, sRGB encoded).
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let n = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || rgba.len() < n * 4 {
            return None;
        }
        let rgb = rgba[..n * 4]
            .chunks_exact(4)
            .map(|p| [srgb_u8_to_linear(p[0]), srgb_u8_to_linear(p[1]), srgb_u8_to_linear(p[2])])
            .collect();
        Some(Self { width, height, rgb })
    }

    /// Number of complete 12-pixel tracks stored in this atlas.
    pub fn track_count(&self) -> u32 {
        self.height / TRACK_PITCH
    }

    /// Sample one track's looping waveform at `t_sec` (seconds), returning
    /// linear RGB in `0..=1`. Returns `[0.0; 3]` for track 0 or out-of-range
    /// tracks.
    pub fn sample(&self, track: u32, t_sec: f64, speed: f32, offset: f32) -> [f32; 3] {
        if track == 0 || self.width == 0 || self.height == 0 {
            return [0.0; 3];
        }
        let from_bot = track.saturating_mul(TRACK_PITCH).saturating_add(LOOP_ROW_OFFSET);
        if from_bot >= self.height {
            return [0.0; 3];
        }
        let y = (self.height - 1 - from_bot) as usize;
        let w = self.width as usize;
        let spd = if speed > 0.0 && speed.is_finite() { speed as f64 } else { 1.0 };
        let off = if offset.is_finite() { offset as f64 } else { 0.0 };
        let px = ((t_sec * spd - off) * ANIM_FPS).rem_euclid(self.width as f64);
        let x0 = (px.floor() as usize) % w;
        let x1 = (x0 + 1) % w;
        let f = (px - px.floor()) as f32;
        let a = self.rgb[y * w + x0];
        let b = self.rgb[y * w + x1];
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
    }

    /// Combine a lamp's `(offset, track)` steps at `t_sec` by channel-wise max.
    pub fn sample_steps(&self, steps: &[(f32, u32)], t_sec: f64, speed: f32) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for &(offset, track) in steps {
            let c = self.sample(track, t_sec, speed, offset);
            out[0] = out[0].max(c[0]);
            out[1] = out[1].max(c[1]);
            out[2] = out[2].max(c[2]);
        }
        out
    }
}

/// Decode a light-animation texture (`texture64` / `clock`) from the game's
/// TTPF texture stores into memory.
pub fn load_anim_tex(game_root: &Path, texture_id: u64) -> Option<LightAnimTex> {
    if texture_id == 0 {
        return None;
    }
    let (store, tex) = crate::ttpf::global(game_root).get(texture_id)?;
    let data = store.data(tex).ok()?;
    let (rgba, w, h) = crate::ttpf::decode_rgba(tex, &data, 0).ok()?;
    LightAnimTex::from_rgba(w, h, &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_atlas() -> LightAnimTex {
        // 256 x 96 atlas: 8 tracks of 12 px from bottom.
        // Track 1: steady white; Track 6: 50% duty white blink (x < 128 on);
        // Track 7: 50% duty red/blue alternating (x < 128 red, x >= 128 blue).
        let (w, h) = (256u32, 96u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut fill_track = |track: u32, f: &dyn Fn(u32) -> [u8; 3]| {
            for dy in 0..4 {
                let y = h - 1 - (track * TRACK_PITCH + dy);
                for x in 0..w {
                    let c = f(x);
                    let o = ((y * w + x) * 4) as usize;
                    rgba[o] = c[0];
                    rgba[o + 1] = c[1];
                    rgba[o + 2] = c[2];
                    rgba[o + 3] = 255;
                }
            }
        };
        fill_track(1, &|_| [255, 255, 255]);
        fill_track(6, &|x| if x < 128 { [255, 255, 255] } else { [0, 0, 0] });
        fill_track(7, &|x| if x < 128 { [255, 0, 0] } else { [0, 0, 255] });
        LightAnimTex::from_rgba(w, h, &rgba).unwrap()
    }

    #[test]
    fn parse_texture_id_accepts_hex_and_rejects_zero() {
        assert_eq!(parse_texture_id("0268c00593b5fc21"), Some(0x0268_c005_93b5_fc21));
        assert_eq!(parse_texture_id("0x7f9aebc14fea3b15"), Some(0x7f9a_ebc1_4fea_3b15));
        assert_eq!(parse_texture_id("0000000000000000"), None);
        assert_eq!(parse_texture_id(""), None);
        assert_eq!(parse_texture_id("not-hex"), None);
    }

    #[test]
    fn sample_tracks_timing_and_half_cycle_offset() {
        let a = synthetic_atlas();
        assert_eq!(a.track_count(), 8);
        // track 0 and out-of-range tracks are always off
        assert_eq!(a.sample(0, 0.0, 1.0, 0.0), [0.0; 3]);
        assert_eq!(a.sample(99, 0.0, 1.0, 0.0), [0.0; 3]);
        // track 1 is steady white at any time/offset
        let w = a.sample(1, 3.7, 2.0, 1.2);
        assert!((w[0] - 1.0).abs() < 1e-5 && (w[1] - 1.0).abs() < 1e-5 && (w[2] - 1.0).abs() < 1e-5);
        // track 6: 50% duty at 30 px/s -> 256 / 30 = 8.5333 s cycle; half-cycle = 4.2667 s.
        // Regardless of speed (6, 9, 11), offset 4.2667 shifts by half a cycle (180 deg out of phase).
        let half = 128.0 / ANIM_FPS as f32;
        for spd in [1.0f32, 6.0, 9.0, 11.0] {
            let on = a.sample(6, 0.05, spd, 0.0);
            let opp = a.sample(6, 0.05, spd, half);
            assert!(on[0] > 0.99 && opp[0] < 0.01, "speed {spd}: on={on:?} opp={opp:?}");
        }
        // track 7: alternating red/blue
        let r = a.sample(7, 1.0, 1.0, 0.0);
        let b = a.sample(7, 1.0, 1.0, half);
        assert!(r[0] > 0.99 && r[2] < 0.01, "red={r:?}");
        assert!(b[2] > 0.99 && b[0] < 0.01, "blue={b:?}");
        // multi-step max combines alternating red + blue to purple when both overlap
        let both = a.sample_steps(&[(0.0, 7), (half, 7)], 1.0, 1.0);
        assert!(both[0] > 0.99 && both[2] > 0.99, "both={both:?}");
    }

    #[test]
    #[ignore]
    fn retail_light_animation_atlases_decode_and_match_tracks() {
        let game = std::env::var("SIXNG_GAME").expect("set SIXNG_GAME to the game install root");
        let root = Path::new(&game);
        // Emergency siren/strobe atlas (512 x 512)
        let siren = load_anim_tex(root, 0x0268_c005_93b5_fc21).expect("siren atlas");
        assert_eq!((siren.width, siren.height), (512, 512));
        assert_eq!(siren.sample(0, 0.0, 1.0, 0.0), [0.0; 3]);
        let red = siren.sample(2, 0.0, 1.0, 0.0);
        let blue = siren.sample(3, 0.0, 1.0, 0.0);
        let amber = siren.sample(4, 0.0, 1.0, 0.0);
        assert!(red[0] > 0.9 && red[1] < 0.01 && red[2] < 0.01, "siren track 2 red={red:?}");
        assert!(blue[2] > 0.9 && blue[0] < 0.01, "siren track 3 blue={blue:?}");
        assert!(amber[0] > 0.3 && amber[1] > 0.02 && amber[2] < 0.01, "siren track 4 amber={amber:?}");
        // General vehicle/indicator/aircraft atlas (256 x 256)
        let gen = load_anim_tex(root, 0x7f9a_ebc1_4fea_3b15).expect("general atlas");
        assert_eq!((gen.width, gen.height), (256, 256));
        let half = 128.0 / ANIM_FPS as f32;
        let ind_on = gen.sample(6, 0.1, 11.0, 0.0);
        let ind_off = gen.sample(6, 0.1, 11.0, half);
        assert!(ind_on[0] > 0.9 && ind_off[0] < 0.01, "indicator track 6: on={ind_on:?} off={ind_off:?}");
        let amb_on = gen.sample(7, 0.1, 11.0, 0.0);
        assert!(amb_on[0] > 0.9 && amb_on[1] > 0.05 && amb_on[2] < 0.01, "indicator track 7 amber={amb_on:?}");
    }
}
