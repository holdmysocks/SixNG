//! Unified GTA VI world spatial volumes (`GameShape__*` PSOs in `levels.rpf`),
//! volumetric fog profiles (`FogVolumeProfileList` in `common.rpf`), and named
//! map location lookup (`GameShape__Data__LocationNameLoopkup` in `common.rpf`).
//!
//! # Format
//!
//! - **Layer manifests (`GameShape__LayerDef`, `5852702f`):** array of `78ba5fa7`
//!   (320 B) records giving each layer PSO's retail `Filename` (e.g.
//!   `platform:/levels/americas/gameshapes/.../*.pso.meta`), stem hash
//!   (`827ad7fc = joaat(stem)`), layer hash (`aebe582a`), world AABB
//!   (`458aed78`..`48a60f7b`), and streaming distance (`4aff5da3`).
//! - **GameShape files (`d52b2d2f`, 32 B):** `Version` (`GameShape__Version`
//!   `bb75ada7`), file `Name` hash (`acec22be`, matches `78ba5fa7.827ad7fc`),
//!   `LayerName` (`19579573`), and `Nodes` (`2feea5d2`, `0x5c` array of
//!   `GameShape__Node` `b55501c9`).
//! - **Shape nodes (`GameShape__Node`, `b55501c9`, 224 B):** `Name` (`acec22be`),
//!   `Id` (`e30a73b2`), polymorphic `Shape` pointer (`ab0b13d9`) to one of 6
//!   geometry primitives, and `Components` (`183b01c0`, `0x5c` array of
//!   polymorphic pointers to `GameShape__Data__*` component structs):
//!   - `101f5ed6` **`GameShape__OBB`** (`Center`, `Rotation` Euler rad, `Extents`)
//!   - `02913244` **`GameShape__Sphere`** (`Center`, `Radius`)
//!   - `136a6035` **`GameShape__Ellipsoid`** (`Center`, `Radii` `7c884847`, `Rotation`)
//!   - `249a5c08` **`GameShape__Capsule`** (`Start`, `End`, `Radius`)
//!   - `ff9b7a19` **`GameShape__Cylinder`** (`Start`, `End`, `Radius`)
//!   - `fc24fa58` **`GameShape__Poly`** (2D `Verts` `6120cade`, `base_z` `01b43d17`, `Height` `f187b0d3`)
//! - **Key decoded components:**
//!   - `9af9c1ec` **`GameShape__Data__Fog`** (224 B): placed volumetric fog
//!     volumes referencing `FogVolumeProfileList` by `UUID` (`c216579a`), with
//!     `Density`, `Falloff`, `Anisotropy`, `NoiseOffset`, `NoiseScale`,
//!     `Scattering` & `Color` RGBA, and fade ranges.
//!   - `0ae8664a` (136 B): named map location / POI / zone volumes (`locationName`)
//!     resolved alongside `Node.Name` via `GameShape__Data__LocationNameLoopkup`.
//!   - All other component structs (`GameShape__Data__ContentTags` `512c53e8`,
//!     `GameShape__Data__Dispatch` `2f402c50`, `GameShape__Data__Property` `8a42cc1b`,
//!     etc.) are preserved cleanly with their decoded fields.

use crate::classify::Kind;
use crate::export::Workspace;
use crate::meta7a::{joaat, Meta};
use crate::pso::{self, Pso};
use crate::timecycle::{parse_xml, Node as XmlNode};
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;

pub const LAYER_DEF_ROOT: u32 = 0x5852_702f; // GameShape__LayerDef
pub const LAYER_DEF_ENTRY: u32 = 0x78ba_5fa7;
pub const GS_FILE_ROOT: u32 = 0xd52b_2d2f;
pub const GS_NODE: u32 = 0xb555_01c9; // GameShape__Node

pub const SHAPE_OBB: u32 = 0x101f_5ed6; // GameShape__OBB
pub const SHAPE_AABB: u32 = 0x6e20_15c9; // GameShape__AABB
pub const SHAPE_SPHERE: u32 = 0x0291_3244; // GameShape__Sphere
pub const SHAPE_ELLIPSOID: u32 = 0x136a_6035; // GameShape__Ellipsoid
pub const SHAPE_CAPSULE: u32 = 0x249a_5c08; // GameShape__Capsule
pub const SHAPE_CYLINDER: u32 = 0xff9b_7a19; // GameShape__Cylinder
pub const SHAPE_POLY: u32 = 0xfc24_fa58; // GameShape__Poly
pub const SHAPE_COMPOUND: u32 = 0xc0fe_39fd; // Compound (Children: c5a04dc4)

pub const COMP_FOG: u32 = 0x9af9_c1ec; // GameShape__Data__Fog
pub const COMP_TIMECYCLE: u32 = 0xcfa0_2b8a; // Timecycle modifier volume (Modifiers: [{Alpha, Modifier}])
pub const COMP_REGION: u32 = 0xb9a1_0baf; // Map region / POI volume (default/regions.pso.meta, map_locations_poi)
pub const COMP_LOCATION: u32 = 0x0ae8_664a;
pub const COMP_DIRT_HUMIDITY: u32 = 0xb24b_154c; // Dirt / humidity volume
pub const COMP_MINIMAP: u32 = 0x8b25_d24b; // Interior minimap floor volume
pub const COMP_PED_CLUSTER: u32 = 0xfdc2_142e; // Ambient ped cluster
pub const COMP_CONTENT_TAGS: u32 = 0x512c_53e8; // GameShape__Data__ContentTags
pub const COMP_DISPATCH: u32 = 0x2f40_2c50; // GameShape__Data__Dispatch
pub const COMP_PROPERTY: u32 = 0x8a42_cc1b; // GameShape__Data__Property

/// Known `GameShape__` struct type names.
pub fn struct_name(h: u32) -> Option<&'static str> {
    match h {
        LAYER_DEF_ROOT => Some("GameShape__LayerDef"),
        GS_NODE => Some("GameShape__Node"),
        0xbb75_ada7 => Some("GameShape__Version"),
        SHAPE_OBB => Some("GameShape__OBB"),
        SHAPE_AABB => Some("GameShape__AABB"),
        SHAPE_SPHERE => Some("GameShape__Sphere"),
        SHAPE_ELLIPSOID => Some("GameShape__Ellipsoid"),
        SHAPE_CAPSULE => Some("GameShape__Capsule"),
        SHAPE_CYLINDER => Some("GameShape__Cylinder"),
        SHAPE_POLY => Some("GameShape__Poly"),
        COMP_FOG => Some("GameShape__Data__Fog"),
        COMP_CONTENT_TAGS => Some("GameShape__Data__ContentTags"),
        COMP_DISPATCH => Some("GameShape__Data__Dispatch"),
        COMP_PROPERTY => Some("GameShape__Data__Property"),
        _ => None,
    }
}

/// One volumetric fog profile from `common.rpf` (`FogVolumeProfileList`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FogProfile {
    pub uuid: u32,
    pub name: String,
    pub anisotropy: f32,
    pub water_droplet_density: f32,
    pub water_droplet_variance: f32,
    pub diffusion_intensity: f32,
    pub scattering_color_blend: f32,
    pub absorption_color_blend: f32,
    pub scattering: [f32; 3],
    pub absorption: [f32; 3],
    pub int_ext_mode: i32,
}

fn xml_f32(n: &XmlNode, child: &str, default: f32) -> f32 {
    n.child(child).and_then(|c| c.attr("value")).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn xml_i32(n: &XmlNode, child: &str, default: i32) -> i32 {
    n.child(child).and_then(|c| c.attr("value")).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn xml_vec3(n: &XmlNode, child: &str, default: [f32; 3]) -> [f32; 3] {
    let Some(c) = n.child(child) else { return default };
    let f = |k: &str, d: f32| c.attr(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    [f("x", default[0]), f("y", default[1]), f("z", default[2])]
}

/// Parse a `FogVolumeProfileList` XML document.
pub fn parse_fog_profiles(xml: &str) -> Vec<FogProfile> {
    let Some(root) = parse_xml(xml) else { return Vec::new() };
    if root.name != "FogVolumeProfileList" {
        return Vec::new();
    }
    let Some(list) = root.child("ProfileList") else { return Vec::new() };
    list.children
        .iter()
        .filter(|c| c.name == "Item")
        .map(|it| FogProfile {
            uuid: xml_i32(it, "UUID", 0).max(0) as u32,
            name: it.child("Name").map(|n| n.text.trim().to_string()).unwrap_or_default(),
            anisotropy: xml_f32(it, "Anisotropy", 0.0),
            water_droplet_density: xml_f32(it, "WaterDropletDensity", 0.0),
            water_droplet_variance: xml_f32(it, "WaterDropletVariance", 0.0),
            diffusion_intensity: xml_f32(it, "DiffusionIntensity", 0.0),
            scattering_color_blend: xml_f32(it, "ScatteringColorBlend", 0.0),
            absorption_color_blend: xml_f32(it, "AbsorptionColorBlend", 0.0),
            scattering: xml_vec3(it, "Scattering", [1.0, 1.0, 1.0]),
            absorption: xml_vec3(it, "Absorption", [0.0, 0.0, 0.0]),
            int_ext_mode: xml_i32(it, "IntExtMode", 0),
        })
        .collect()
}

/// Parse a `GameShape__Data__LocationNameLoopkup` XML document:
/// indexes both `joaat(key)` and `joaat(label)` -> `(key, location_gxt_label)`
/// so both node keys and `0ae8664a.locationName` hashes resolve cleanly.
pub fn parse_location_lookup(xml: &str) -> HashMap<u32, (String, String)> {
    let Some(root) = parse_xml(xml) else { return HashMap::new() };
    if root.name != "GameShape__Data__LocationNameLoopkup" {
        return HashMap::new();
    }
    let Some(list) = root.child("LocationNames") else { return HashMap::new() };
    let mut out = HashMap::with_capacity(list.children.len() * 2);
    for it in list.children.iter().filter(|c| c.name == "Item") {
        let Some(key) = it.attr("key") else { continue };
        let label = it.child("Name").map(|n| n.text.trim().to_string()).unwrap_or_default();
        if !key.is_empty() && !label.is_empty() {
            let pair = (key.to_string(), label.clone());
            out.entry(joaat(key)).or_insert_with(|| pair.clone());
            out.entry(joaat(&label)).or_insert(pair);
        }
    }
    out
}

/// Load `FogVolumeProfileList`, `GameShape__Data__LocationNameLoopkup`, and
/// `timecycle_modifier_data` modifier names from `common.rpf`.
pub fn load_common_tables(ws: &Workspace) -> (Vec<FogProfile>, HashMap<u32, (String, String)>, HashMap<u32, String>) {
    let Ok(a) = ws.resolve("common") else { return (Vec::new(), HashMap::new(), HashMap::new()) };
    let Ok(ix) = ws.load_index(&a) else { return (Vec::new(), HashMap::new(), HashMap::new()) };
    let mut profiles = Vec::new();
    let mut locations = HashMap::new();
    let mut tc_names = HashMap::new();
    for e in ix.entries.iter().filter(|e| e.kind == Kind::Xml) {
        let Ok(b) = crate::scan::read_entry(&a.path, e) else { continue };
        let Ok(s) = std::str::from_utf8(&b) else { continue };
        let head = &s[..s.len().min(512)];
        if head.contains("<FogVolumeProfileList") {
            profiles.extend(parse_fog_profiles(s));
        } else if head.contains("<GameShape__Data__LocationNameLoopkup") {
            locations.extend(parse_location_lookup(s));
        } else if head.contains("<timecycle_modifier_data") {
            if let Some(docs) = crate::timecycle::parse_xml_all(s) {
                for root in &docs {
                    for m in crate::timecycle::modifiers(root) {
                        tc_names.insert(joaat(&m.name), m.name);
                    }
                }
            }
        }
    }
    (profiles, locations, tc_names)
}

/// One manifest entry from a `GameShape__LayerDef` PSO (`78ba5fa7`, 320 B).
#[derive(Debug, Clone, Serialize)]
pub struct LayerManifest {
    pub entry_id: String,
    pub filename: String,
    /// `joaat(stem(filename))` (`827ad7fc`) — matches `d52b2d2f.acec22be`.
    pub name_hash: u32,
    pub layer_hash: u32,
    pub flags: u32,
    pub bbox: [[f32; 3]; 2],
    pub stream_dist: f32,
}

/// World-space geometry primitive of a `GameShape__Node`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Shape {
    Obb {
        center: [f32; 3],
        /// Euler XYZ rotation in radians.
        rotation: [f32; 3],
        /// Half-extents along local X, Y, Z.
        extents: [f32; 3],
    },
    Aabb {
        center: [f32; 3],
        extents: [f32; 3],
    },
    Sphere {
        center: [f32; 3],
        radius: f32,
    },
    Ellipsoid {
        center: [f32; 3],
        radii: [f32; 3],
        rotation: [f32; 3],
    },
    Capsule {
        start: [f32; 3],
        end: [f32; 3],
        radius: f32,
    },
    Cylinder {
        start: [f32; 3],
        end: [f32; 3],
        radius: f32,
    },
    Poly {
        verts: Vec<[f32; 2]>,
        base_z: f32,
        height: f32,
    },
    Compound {
        children: Vec<Shape>,
    },
}

impl Shape {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Shape::Obb { .. } => "obb",
            Shape::Aabb { .. } => "aabb",
            Shape::Sphere { .. } => "sphere",
            Shape::Ellipsoid { .. } => "ellipsoid",
            Shape::Capsule { .. } => "capsule",
            Shape::Cylinder { .. } => "cylinder",
            Shape::Poly { .. } => "poly",
            Shape::Compound { .. } => "compound",
        }
    }

    /// World-space AABB `[min, max]` conservatively enclosing this shape.
    pub fn aabb(&self) -> [[f32; 3]; 2] {
        match self {
            Shape::Aabb { center: c, extents: e } => {
                let e = [e[0].abs(), e[1].abs(), e[2].abs()];
                [[c[0] - e[0], c[1] - e[1], c[2] - e[2]], [c[0] + e[0], c[1] + e[1], c[2] + e[2]]]
            }
            Shape::Sphere { center: c, radius: r } => {
                let r = r.abs();
                [[c[0] - r, c[1] - r, c[2] - r], [c[0] + r, c[1] + r, c[2] + r]]
            }
            Shape::Obb { center: c, rotation: rot, extents: e }
            | Shape::Ellipsoid { center: c, rotation: rot, radii: e } => {
                let (sx, cx) = rot[0].sin_cos();
                let (sy, cy) = rot[1].sin_cos();
                let (sz, cz) = rot[2].sin_cos();
                // R = Rz * Ry * Rx column vectors
                let m = [
                    [cy * cz, sx * sy * cz - cx * sz, cx * sy * cz + sx * sz],
                    [cy * sz, sx * sy * sz + cx * cz, cx * sy * sz - sx * cz],
                    [-sy, sx * cy, cx * cy],
                ];
                let mut h = [0.0f32; 3];
                for i in 0..3 {
                    h[i] = m[i][0].abs() * e[0].abs() + m[i][1].abs() * e[1].abs() + m[i][2].abs() * e[2].abs();
                }
                [[c[0] - h[0], c[1] - h[1], c[2] - h[2]], [c[0] + h[0], c[1] + h[1], c[2] + h[2]]]
            }
            Shape::Capsule { start: a, end: b, radius: r }
            | Shape::Cylinder { start: a, end: b, radius: r } => {
                let r = r.abs();
                let lo = [a[0].min(b[0]) - r, a[1].min(b[1]) - r, a[2].min(b[2]) - r];
                let hi = [a[0].max(b[0]) + r, a[1].max(b[1]) + r, a[2].max(b[2]) + r];
                [lo, hi]
            }
            Shape::Poly { verts, base_z, height } => {
                let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
                let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
                for v in verts {
                    x0 = x0.min(v[0]);
                    y0 = y0.min(v[1]);
                    x1 = x1.max(v[0]);
                    y1 = y1.max(v[1]);
                }
                if !x0.is_finite() {
                    return [[0.0; 3]; 2];
                }
                let z0 = base_z.min(*base_z + *height);
                let z1 = base_z.max(*base_z + *height);
                [[x0, y0, z0], [x1, y1, z1]]
            }
            Shape::Compound { children } => {
                let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for ch in children {
                    let b = ch.aabb();
                    for k in 0..3 {
                        lo[k] = lo[k].min(b[0][k]);
                        hi[k] = hi[k].max(b[1][k]);
                    }
                }
                if !lo[0].is_finite() { [[0.0; 3]; 2] } else { [lo, hi] }
            }
        }
    }
}

/// Typed `GameShape__Data__Fog` (`9af9c1ec`, 224 B) volumetric fog component.
#[derive(Debug, Clone, Serialize)]
pub struct FogVolume {
    pub profile_uuid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    pub density: f32,
    pub falloff: f32,
    pub anisotropy: f32,
    pub noise_offset: [f32; 3],
    pub noise_scale: f32,
    /// `Scattering` Color32 (`RRGGBBAA` hex).
    pub scattering_rgba: String,
    /// `Color` Color32 (`RRGGBBAA` hex).
    pub color_rgba: String,
    pub fade_min: [f32; 3],
    pub fade_max: [f32; 3],
    pub active_default: bool,
}

/// One decoded component attached to a `GameShape__Node`.
#[derive(Debug, Clone, Serialize)]
pub struct Component {
    pub struct_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub struct_name: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fog: Option<FogVolume>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location_hash: Option<u32>,
    pub fields: Value,
}

/// One decoded `GameShape__Node` (`b55501c9`).
#[derive(Debug, Clone, Serialize)]
pub struct GameShapeNode {
    pub id: u32,
    pub name_hash: u32,
    pub comment_hash: u32,
    pub shape: Option<Shape>,
    pub bbox: Option<[[f32; 3]; 2]>,
    pub components: Vec<Component>,
}

/// One decoded `GameShape` PSO file (`d52b2d2f`).
#[derive(Debug, Clone, Serialize)]
pub struct GameShapeFile {
    pub entry_id: String,
    pub name_hash: u32,
    pub layer_hash: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub nodes: Vec<GameShapeNode>,
}

fn off(m: &Meta, sh: u32, mh: u32) -> Option<usize> {
    m.structs.get(&sh)?.members.iter().find(|mb| mb.hash == mh).map(|mb| mb.off as usize)
}

fn cstr(b: &[u8], o: usize, max: usize) -> String {
    let slice = b.get(o..(o + max).min(b.len())).unwrap_or(&[]);
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).to_string()
}

/// Decode `GameShape__LayerDef` manifest records from a PSO if present.
pub fn decode_layer_manifests(entry_id: &str, pso: &Pso) -> Vec<LayerManifest> {
    let m = pso.meta();
    let r = m.r;
    let Some(sd) = m.structs.get(&LAYER_DEF_ENTRY) else { return Vec::new() };
    let v3 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8)];
    let o_fn = off(&m, LAYER_DEF_ENTRY, 0x0580_9264).unwrap_or(0);
    let o_lh = off(&m, LAYER_DEF_ENTRY, 0xaebe_582a).unwrap_or(0x100);
    let o_nh = off(&m, LAYER_DEF_ENTRY, 0x827a_d7fc).unwrap_or(0x104);
    let o_fl = off(&m, LAYER_DEF_ENTRY, 0x87d5_ff24).unwrap_or(0x108);
    let o_mn = off(&m, LAYER_DEF_ENTRY, 0x458a_ed78).unwrap_or(0x110);
    let o_mx = off(&m, LAYER_DEF_ENTRY, 0x48a6_0f7b).unwrap_or(0x120);
    let o_sd = off(&m, LAYER_DEF_ENTRY, 0x4aff_5da3).unwrap_or(0x130);
    let _ = sd;
    m.objects(LAYER_DEF_ENTRY)
        .into_iter()
        .map(|o| LayerManifest {
            entry_id: entry_id.to_string(),
            filename: cstr(&r.sys, o + o_fn, 256),
            name_hash: r.u32(o + o_nh),
            layer_hash: r.u32(o + o_lh),
            flags: r.u32(o + o_fl),
            bbox: [v3(o + o_mn), v3(o + o_mx)],
            stream_dist: r.f32(o + o_sd),
        })
        .collect()
}

fn decode_shape(m: &Meta, sh: u32, o: usize, depth: u8) -> Option<Shape> {
    if depth > 4 {
        return None;
    }
    let r = m.r;
    let v3 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8)];
    match sh {
        SHAPE_OBB => {
            let center = off(m, sh, 0x82dc_c546).map(|f| v3(o + f)).unwrap_or_default();
            let rotation = off(m, sh, 0x8d55_9faf).map(|f| v3(o + f)).unwrap_or_default();
            let extents = off(m, sh, 0xd51b_48db).map(|f| v3(o + f)).unwrap_or_else(|| v3(o + 0x30));
            Some(Shape::Obb { center, rotation, extents })
        }
        SHAPE_AABB => {
            let center = off(m, sh, 0x82dc_c546).map(|f| v3(o + f)).unwrap_or_else(|| v3(o + 0x10));
            let extents = off(m, sh, 0xd51b_48db).map(|f| v3(o + f)).unwrap_or_else(|| v3(o + 0x20));
            Some(Shape::Aabb { center, extents })
        }
        SHAPE_SPHERE => {
            let center = off(m, sh, 0x82dc_c546).map(|f| v3(o + f)).unwrap_or_default();
            let radius = off(m, sh, 0xbb6a_f9a2).map(|f| r.f32(o + f)).unwrap_or(0.0);
            Some(Shape::Sphere { center, radius })
        }
        SHAPE_ELLIPSOID => {
            let center = off(m, sh, 0x82dc_c546).map(|f| v3(o + f)).unwrap_or_default();
            let radii = off(m, sh, 0x7c88_4847).map(|f| v3(o + f)).unwrap_or_default();
            let rotation = off(m, sh, 0x8d55_9faf).map(|f| v3(o + f)).unwrap_or_default();
            Some(Shape::Ellipsoid { center, radii, rotation })
        }
        SHAPE_CAPSULE | SHAPE_CYLINDER => {
            let start = off(m, sh, crate::names::joaat_exact("Start")).map(|f| v3(o + f)).unwrap_or_else(|| v3(o + 0x10));
            let end = off(m, sh, 0x1a68_c028).map(|f| v3(o + f)).unwrap_or_else(|| v3(o + 0x20));
            let radius = off(m, sh, 0xbb6a_f9a2).map(|f| r.f32(o + f)).unwrap_or_else(|| r.f32(o + 0x30));
            Some(if sh == SHAPE_CAPSULE {
                Shape::Capsule { start, end, radius }
            } else {
                Shape::Cylinder { start, end, radius }
            })
        }
        SHAPE_POLY => {
            let vo = off(m, sh, 0x6120_cade).unwrap_or(0x08);
            let verts = m
                .ptr(r.u64(o + vo))
                .map(|(_, base)| {
                    let n = (r.u16(o + vo + 8) as usize).min(65536);
                    (0..n).map(|i| [r.f32(base + 16 * i), r.f32(base + 16 * i + 4)]).collect()
                })
                .unwrap_or_default();
            let base_z = off(m, sh, 0x01b4_3d17).map(|f| r.f32(o + f)).unwrap_or(0.0);
            let height = off(m, sh, 0xf187_b0d3).map(|f| r.f32(o + f)).unwrap_or(0.0);
            Some(Shape::Poly { verts, base_z, height })
        }
        SHAPE_COMPOUND => {
            let co = off(m, sh, 0xc5a0_4dc4).unwrap_or(0x08);
            let children = m
                .ptr(r.u64(o + co))
                .map(|(_, base)| {
                    let n = (r.u16(o + co + 8) as usize).min(1024);
                    (0..n)
                        .filter_map(|i| m.ptr(r.u64(base + 8 * i)).and_then(|(csh, cso)| decode_shape(m, csh, cso, depth + 1)))
                        .collect()
                })
                .unwrap_or_default();
            Some(Shape::Compound { children })
        }
        _ => None,
    }
}

fn decode_fog(m: &Meta, o: usize, profiles: &HashMap<u32, String>) -> FogVolume {
    let r = m.r;
    let v3 = |a: usize| [r.f32(a), r.f32(a + 4), r.f32(a + 8)];
    let gf = |h: u32, def: usize| off(m, COMP_FOG, h).unwrap_or(def);
    let profile_uuid = r.u32(o + gf(0xc216_579a, 0xd8));
    let scat = r.u32(o + gf(0x3fef_0e09, 0xa0));
    let col = r.u32(o + gf(0x4e03_6667, 0xa4));
    FogVolume {
        profile_uuid,
        profile_name: profiles.get(&profile_uuid).cloned(),
        density: r.f32(o + gf(crate::names::joaat_exact("Density"), 0xb8)),
        falloff: r.f32(o + gf(crate::names::joaat_exact("Falloff"), 0xbc)),
        anisotropy: r.f32(o + gf(0x9166_a01b, 0xb0)),
        noise_offset: v3(o + gf(crate::names::joaat_exact("NoiseOffset"), 0x40)),
        noise_scale: r.f32(o + gf(crate::names::joaat_exact("NoiseScale"), 0xcc)),
        scattering_rgba: format!("{scat:08x}"),
        color_rgba: format!("{col:08x}"),
        fade_min: v3(o + gf(0x743c_a3a4, 0x20)),
        fade_max: v3(o + gf(0xd87a_2c7a, 0x30)),
        active_default: r.sys.get(o + gf(0x7a4c_66f2, 0xd6)).copied().unwrap_or(0) != 0,
    }
}

/// Decode one `GameShape` PSO file (`d52b2d2f`) if it is one.
pub fn decode_file(entry_id: &str, pso: &Pso, fog_profiles: &HashMap<u32, String>) -> Option<GameShapeFile> {
    let m = pso.meta();
    let r = m.r;
    let root = *m.objects(GS_FILE_ROOT).first()?;
    let name_hash = off(&m, GS_FILE_ROOT, 0xacec_22be).map(|f| r.u32(root + f)).unwrap_or(0);
    let layer_hash = off(&m, GS_FILE_ROOT, 0x1957_9573).map(|f| r.u32(root + f)).unwrap_or(0);

    let n_name = off(&m, GS_NODE, 0xacec_22be).unwrap_or(0x10);
    let n_id = off(&m, GS_NODE, 0xe30a_73b2).unwrap_or(0x14);
    let n_shape = off(&m, GS_NODE, 0xab0b_13d9).unwrap_or(0x18);
    let n_comps = off(&m, GS_NODE, 0x183b_01c0).unwrap_or(0x20);
    let n_comment = off(&m, GS_NODE, 0xa786_abd5).unwrap_or(0x30);
    let loc_name_off = off(&m, COMP_LOCATION, crate::names::joaat_exact("locationName"));

    let nodes_off = off(&m, GS_FILE_ROOT, 0x2fee_a5d2).unwrap_or(0x10);
    let node_sz = m.structs.get(&GS_NODE).map(|s| s.size as usize).unwrap_or(0);
    let mut nodes = Vec::new();
    if node_sz > 0 {
        let count = (r.u32(root + nodes_off) as usize).min(100_000);
        if let Some((_, base)) = m.ptr(r.u64(root + nodes_off + 8)) {
            for i in 0..count {
                let no = base + i * node_sz;
                let shape = m.ptr(r.u64(no + n_shape)).and_then(|(sh, so)| decode_shape(&m, sh, so, 0));
                let bbox = shape.as_ref().map(|s| s.aabb());
                let mut components = Vec::new();
                let cc = (r.u32(no + n_comps) as usize).min(1024);
                if let Some((_, cbase)) = m.ptr(r.u64(no + n_comps + 8)) {
                    for k in 0..cc {
                        let Some((ch, co)) = m.ptr(r.u64(cbase + 8 * k)) else { continue };
                        let fog = (ch == COMP_FOG).then(|| decode_fog(&m, co, fog_profiles));
                        let location_hash = if ch == COMP_LOCATION {
                            loc_name_off.map(|f| r.u32(co + f)).filter(|&v| v != 0)
                        } else {
                            None
                        };
                        let fields = m.object(ch, co, 2).unwrap_or(Value::Null);
                        components.push(Component {
                            struct_hash: format!("{ch:08x}"),
                            struct_name: struct_name(ch),
                            fog,
                            location_hash,
                            fields,
                        });
                    }
                }
                nodes.push(GameShapeNode {
                    id: r.u32(no + n_id),
                    name_hash: r.u32(no + n_name),
                    comment_hash: r.u32(no + n_comment),
                    shape,
                    bbox,
                    components,
                });
            }
        }
    }

    Some(GameShapeFile { entry_id: entry_id.to_string(), name_hash, layer_hash, filename: None, nodes })
}

/// Options for [`export`].
pub struct Options {
    pub archive: String,
    pub bbox: Option<[f32; 4]>,
    pub component: Option<String>,
    pub write_all_nodes: bool,
}

fn overlaps_2d(a: &[[f32; 3]; 2], b: [f32; 4]) -> bool {
    a[1][0] >= b[0] && a[0][0] <= b[2] && a[1][1] >= b[1] && a[0][1] <= b[3]
}

/// Scan every PSO in `archive` (default `levels`), join with `common.rpf`
/// `FogVolumeProfileList` & `GameShape__Data__LocationNameLoopkup` and
/// `GameShape__LayerDef` manifests, and optionally write `<out>/gameshapes/`.
pub fn export(ws: &Workspace, out_dir: Option<&Path>, opts: &Options) -> Result<Value> {
    let a = ws.resolve(&opts.archive)?;
    let ix = ws.load_index(&a)?;
    let (fog_profiles, loc_lookup, tc_names) = load_common_tables(ws);
    let fog_profile_map: HashMap<u32, String> = fog_profiles.iter().map(|p| (p.uuid, p.name.clone())).collect();

    let psos: Vec<&crate::scan::Entry> = ix.entries.iter().filter(|e| e.kind == Kind::Pso).collect();
    let decoded: Vec<(u64, Vec<LayerManifest>, Option<GameShapeFile>)> = psos
        .par_iter()
        .filter_map(|e| {
            let b = crate::scan::read_entry(&a.path, e).ok()?;
            let p = pso::parse(&b)?;
            let manifests = decode_layer_manifests(&e.id, &p);
            let file = decode_file(&e.id, &p, &fog_profile_map);
            if manifests.is_empty() && file.is_none() {
                return None;
            }
            Some((e.off, manifests, file))
        })
        .collect();

    let mut manifests = Vec::new();
    let mut files = Vec::new();
    let mut rows = decoded;
    rows.sort_by_key(|x| x.0);
    for (_, ms, f) in rows {
        manifests.extend(ms);
        if let Some(f) = f {
            files.push(f);
        }
    }

    let name_to_file: HashMap<u32, &str> = manifests.iter().map(|m| (m.name_hash, m.filename.as_str())).collect();
    let mut matched_files = 0usize;
    for f in &mut files {
        if let Some(&fname) = name_to_file.get(&f.name_hash) {
            f.filename = Some(fname.to_string());
            matched_files += 1;
        }
    }

    let mut shape_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut comp_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_nodes = 0usize;
    let mut fog_volumes_out: Vec<Value> = Vec::new();
    let mut tc_volumes_out: Vec<Value> = Vec::new();
    let mut tc_mods_resolved = 0usize;
    let mut tc_mods_total = 0usize;
    let mut locations_out: Vec<Value> = Vec::new();
    let mut locations_resolved = 0usize;
    let mut all_nodes_out: Vec<Value> = Vec::new();
    let comp_filter = opts.component.as_deref().map(|s| s.to_ascii_lowercase());

    for f in &files {
        for n in &f.nodes {
            if let (Some(bb), Some(req)) = (n.bbox.as_ref(), opts.bbox) {
                if !overlaps_2d(bb, req) {
                    continue;
                }
            }
            total_nodes += 1;
            if let Some(s) = &n.shape {
                *shape_counts.entry(s.kind_name()).or_default() += 1;
            } else {
                *shape_counts.entry("none").or_default() += 1;
            }
            let mut want_node = comp_filter.is_none();
            for c in &n.components {
                let key = c.struct_name.map(|s| format!("{s} ({})", c.struct_hash)).unwrap_or_else(|| c.struct_hash.clone());
                *comp_counts.entry(key).or_default() += 1;
                if let Some(ref cf) = comp_filter {
                    if c.struct_hash.eq_ignore_ascii_case(cf)
                        || c.struct_name.is_some_and(|s| s.to_ascii_lowercase().contains(cf))
                    {
                        want_node = true;
                    }
                }
                if let Some(fv) = &c.fog {
                    fog_volumes_out.push(json!({
                        "entry_id": f.entry_id,
                        "filename": f.filename,
                        "node_id": n.id,
                        "name_hash": format!("{:08x}", n.name_hash),
                        "shape": n.shape,
                        "bbox": n.bbox,
                        "fog": fv,
                    }));
                }
                if c.struct_hash == "cfa02b8a" {
                    let mods: Vec<Value> = c.fields.get("Modifiers").and_then(|v| v.as_array()).map(|arr| {
                        arr.iter().map(|it| {
                            let mh = it.get("Modifier").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                            let alpha = it.get("Alpha").and_then(|x| x.as_f64()).unwrap_or(1.0);
                            tc_mods_total += 1;
                            let name = tc_names.get(&mh);
                            if name.is_some() {
                                tc_mods_resolved += 1;
                            }
                            json!({
                                "modifier_hash": format!("{mh:08x}"),
                                "modifier": name,
                                "alpha": alpha,
                            })
                        }).collect()
                    }).unwrap_or_default();
                    tc_volumes_out.push(json!({
                        "entry_id": f.entry_id,
                        "filename": f.filename,
                        "node_id": n.id,
                        "name_hash": format!("{:08x}", n.name_hash),
                        "shape": n.shape,
                        "bbox": n.bbox,
                        "modifiers": mods,
                    }));
                }
                if c.struct_hash == "b9a10baf" {
                    let loc_h = c.fields.get("9feae987").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let sub_h = c.fields.get("1ee7be1e").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let hit = loc_lookup.get(&loc_h).or_else(|| loc_lookup.get(&sub_h));
                    if hit.is_some() {
                        locations_resolved += 1;
                    }
                    locations_out.push(json!({
                        "entry_id": f.entry_id,
                        "filename": f.filename,
                        "node_id": n.id,
                        "region_type": c.fields.get("Type"),
                        "flags": c.fields.get("Flags"),
                        "location_hash": format!("{loc_h:08x}"),
                        "key": hit.map(|x| &x.0),
                        "label": hit.map(|x| &x.1),
                        "shape": n.shape,
                        "bbox": n.bbox,
                    }));
                }
            }
            if opts.write_all_nodes && want_node {
                all_nodes_out.push(json!({
                    "entry_id": f.entry_id,
                    "filename": f.filename,
                    "layer_hash": format!("{:08x}", f.layer_hash),
                    "node": n,
                }));
            }
        }
    }

    let mut top_comps: Vec<(String, usize)> = comp_counts.into_iter().collect();
    top_comps.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let mut res = json!({
        "archive": a.id,
        "psos_scanned": psos.len(),
        "layer_manifests": manifests.len(),
        "gameshape_files": files.len(),
        "filenames_matched": matched_files,
        "nodes": total_nodes,
        "shapes": shape_counts,
        "fog_profiles": fog_profiles.len(),
        "fog_volumes": fog_volumes_out.len(),
        "timecycle_volumes": tc_volumes_out.len(),
        "timecycle_modifiers_total": tc_mods_total,
        "timecycle_modifiers_resolved": tc_mods_resolved,
        "location_lookup_entries": loc_lookup.len(),
        "region_locations": locations_out.len(),
        "region_locations_resolved": locations_resolved,
        "unique_component_types": top_comps.len(),
        "top_components": top_comps.iter().take(20).map(|(k, v)| json!({"type": k, "count": v})).collect::<Vec<_>>(),
    });

    if let Some(po) = out_dir {
        let dir = po.join("gameshapes");
        std::fs::create_dir_all(&dir)?;
        crate::atomic::write(dir.join("fog_profiles.json"), serde_json::to_vec_pretty(&fog_profiles)?)?;
        let write_jsonl = |name: &str, rows: &[Value]| -> Result<()> {
            let mut w = crate::atomic::AtomicFile::create(dir.join(name))?;
            for row in rows {
                writeln!(w, "{}", serde_json::to_string(row)?)?;
            }
            w.commit()?;
            Ok(())
        };
        let layer_vals: Vec<Value> = manifests.iter().map(|m| serde_json::to_value(m).unwrap()).collect();
        write_jsonl("layers.jsonl", &layer_vals)?;
        write_jsonl("fog_volumes.jsonl", &fog_volumes_out)?;
        write_jsonl("tc_volumes.jsonl", &tc_volumes_out)?;
        write_jsonl("locations.jsonl", &locations_out)?;
        if opts.write_all_nodes {
            write_jsonl("nodes.jsonl", &all_nodes_out)?;
        }
        res["out"] = json!(dir);
    }

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fog_volume_profile_list_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<FogVolumeProfileList>
  <ProfileList>
    <Item>
      <Name>Steam/Fog/Mist</Name>
      <Anisotropy value="0.98" />
      <WaterDropletDensity value="0.1" />
      <WaterDropletVariance value="0.8" />
      <DiffusionIntensity value="10.0" />
      <ScatteringColorBlend value="0.25" />
      <AbsorptionColorBlend value="0.5" />
      <Scattering x="1.0" y="0.9" z="0.8" />
      <Absorption x="0.4" y="0.25" z="0.2" />
      <IntExtMode value="1"/>
      <UUID value="7"/>
    </Item>
  </ProfileList>
</FogVolumeProfileList>"#;
        let p = parse_fog_profiles(xml);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].uuid, 7);
        assert_eq!(p[0].name, "Steam/Fog/Mist");
        assert!((p[0].anisotropy - 0.98).abs() < 1e-4);
        assert_eq!(p[0].scattering, [1.0, 0.9, 0.8]);
        assert_eq!(p[0].absorption, [0.4, 0.25, 0.2]);
        assert_eq!(p[0].int_ext_mode, 1);
    }

    #[test]
    fn parses_location_name_lookup_xml() {
        let xml = r#"<GameShape__Data__LocationNameLoopkup>
  <LocationNames>
    <Item key="CustomEntity34_5464"><Name>LOCATION_RUSTYANCHOR_NAME</Name></Item>
  </LocationNames>
</GameShape__Data__LocationNameLoopkup>"#;
        let m = parse_location_lookup(xml);
        let expect = ("CustomEntity34_5464".to_string(), "LOCATION_RUSTYANCHOR_NAME".to_string());
        assert_eq!(m.get(&joaat("CustomEntity34_5464")), Some(&expect));
        assert_eq!(m.get(&joaat("LOCATION_RUSTYANCHOR_NAME")), Some(&expect));
    }

    #[test]
    fn shape_aabbs_for_all_eight_primitives() {
        let s = Shape::Sphere { center: [10.0, 20.0, 5.0], radius: 3.0 };
        assert_eq!(s.aabb(), [[7.0, 17.0, 2.0], [13.0, 23.0, 8.0]]);

        let aabb = Shape::Aabb { center: [1.0, 2.0, 3.0], extents: [4.0, 5.0, 6.0] };
        assert_eq!(aabb.aabb(), [[-3.0, -3.0, -3.0], [5.0, 7.0, 9.0]]);

        let obb = Shape::Obb { center: [0.0, 0.0, 0.0], rotation: [0.0, 0.0, std::f32::consts::FRAC_PI_2], extents: [4.0, 2.0, 1.0] };
        let b = obb.aabb();
        assert!((b[0][0] + 2.0).abs() < 1e-4 && (b[1][0] - 2.0).abs() < 1e-4);
        assert!((b[0][1] + 4.0).abs() < 1e-4 && (b[1][1] - 4.0).abs() < 1e-4);
        assert!((b[0][2] + 1.0).abs() < 1e-4 && (b[1][2] - 1.0).abs() < 1e-4);

        let poly = Shape::Poly { verts: vec![[-10.0, 5.0], [20.0, -3.0], [4.0, 12.0]], base_z: 2.0, height: 15.0 };
        assert_eq!(poly.aabb(), [[-10.0, -3.0, 2.0], [20.0, 12.0, 17.0]]);

        let cap = Shape::Capsule { start: [0.0, 0.0, 0.0], end: [0.0, 0.0, 10.0], radius: 2.0 };
        assert_eq!(cap.aabb(), [[-2.0, -2.0, -2.0], [2.0, 2.0, 12.0]]);

        let comp = Shape::Compound { children: vec![s, aabb] };
        assert_eq!(comp.aabb(), [[-3.0, -3.0, -3.0], [13.0, 23.0, 9.0]]);
    }

    #[test]
    fn struct_names_match_case_sensitive_joaat() {
        use crate::names::joaat_exact;
        for (h, name) in [
            (LAYER_DEF_ROOT, "GameShape__LayerDef"),
            (GS_NODE, "GameShape__Node"),
            (SHAPE_OBB, "GameShape__OBB"),
            (SHAPE_AABB, "GameShape__AABB"),
            (SHAPE_SPHERE, "GameShape__Sphere"),
            (SHAPE_ELLIPSOID, "GameShape__Ellipsoid"),
            (SHAPE_CAPSULE, "GameShape__Capsule"),
            (SHAPE_CYLINDER, "GameShape__Cylinder"),
            (SHAPE_POLY, "GameShape__Poly"),
            (COMP_FOG, "GameShape__Data__Fog"),
            (COMP_CONTENT_TAGS, "GameShape__Data__ContentTags"),
            (COMP_DISPATCH, "GameShape__Data__Dispatch"),
            (COMP_PROPERTY, "GameShape__Data__Property"),
        ] {
            assert_eq!(joaat_exact(name), h, "{name}");
            assert_eq!(struct_name(h), Some(name));
        }
    }
}
