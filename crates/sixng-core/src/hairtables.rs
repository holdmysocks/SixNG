//! The game's hair and fur strand tables, read from the game's own files:
//! colour ramps and colour sets, parameter ramps and parameter sets, and the
//! hair LOD presets. They are binary XML files (`RBF0`) of the packs
//! archive, found through its table of contents by their root element
//! (`rage__crsmHairStrandColorDatabase` ...), parsed once and cached in the
//! work folder.
//!
//! The output has the shape `hairtone::StrandData::from_json` takes
//! (`colour_ramps`, `colour_sets`, `parameter_ramps`, `parameter_sets`,
//! each keyed by name) plus `lod_presets` (preset name -> its fields).
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Map, Value};

/// One element of a binary XML tree.
#[derive(Debug, Default, Clone)]
pub struct Elem {
    pub name: String,
    pub attrs: Vec<(String, Attr)>,
    pub children: Vec<Elem>,
    pub text: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum Attr {
    Int(i64),
    Bool(bool),
    Float(f64),
    Vec3([f32; 3]),
    Str(String),
}

impl Elem {
    pub fn attr(&self, n: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.0 == n).map(|a| &a.1)
    }
    pub fn kids<'a>(&'a self, n: &'a str) -> impl Iterator<Item = &'a Elem> + 'a {
        self.children.iter().filter(move |c| c.name == n)
    }
    fn text_str(&self) -> Option<String> {
        self.text.as_ref().map(|t| String::from_utf8_lossy(t).trim_end_matches('\0').to_string())
    }
    /// Ten (x, y) pairs stored as 80 bytes of text.
    fn curve(&self) -> Option<Value> {
        let t = self.text.as_ref().filter(|t| t.len() == 80)?;
        let v: Vec<f32> = t.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        Some(json!(v.chunks(2).map(|p| [p[0], p[1]]).collect::<Vec<_>>()))
    }
}

impl Attr {
    fn json(&self) -> Value {
        match self {
            Attr::Int(i) => json!(i),
            Attr::Bool(b) => json!(b),
            Attr::Float(f) => json!(f),
            Attr::Vec3(v) => json!(v),
            Attr::Str(s) => json!(s),
        }
    }
    fn str(&self) -> Option<&str> {
        if let Attr::Str(s) = self { Some(s) } else { None }
    }
}

/// Parse an `RBF0` binary XML file. Tag word: name index | type << 12;
/// type 0 element (then 6 bytes, the last an attribute count), 1 i64,
/// 2 true, 3 false, 4 f64, 5 three f32, 6 string; 0xfffd text (u32 length),
/// 0xfffb skip 2 bytes, 0xffff close. A name is defined at its first use.
pub fn parse_rbf(d: &[u8]) -> Result<Elem> {
    ensure!(d.get(..4) == Some(b"RBF0"), "not an RBF0 file");
    let mut p = 4usize;
    let mut names: Vec<String> = Vec::new();
    let mut stack: Vec<Elem> = Vec::new();
    let u16at = |p: usize| d.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(|| anyhow!("RBF cut short at {p:#x}"));
    let take = |p: usize, n: usize| d.get(p..p + n).ok_or_else(|| anyhow!("RBF cut short at {p:#x}"));
    while p < d.len() {
        let t = u16at(p)?;
        p += 2;
        match t {
            0xffff => {
                let e = stack.pop().ok_or_else(|| anyhow!("RBF: close without an open element"))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(e),
                    None => return Ok(e),
                }
            }
            0xfffd => {
                let n = u32::from_le_bytes(take(p, 4)?.try_into().unwrap()) as usize;
                p += 4;
                let text = take(p, n)?.to_vec();
                p += n;
                stack.last_mut().ok_or_else(|| anyhow!("RBF: text outside an element"))?.text = Some(text);
            }
            0xfffb => p += 2,
            _ => {
                let idx = (t & 0xfff) as usize;
                if idx == names.len() {
                    let n = u16at(p)? as usize;
                    names.push(String::from_utf8_lossy(take(p + 2, n)?).into_owned());
                    p += 2 + n;
                }
                let name = names.get(idx).cloned().ok_or_else(|| anyhow!("RBF: name index {idx} not defined"))?;
                let v = match t >> 12 {
                    0 => {
                        p += 6;
                        stack.push(Elem { name, ..Default::default() });
                        continue;
                    }
                    1 => {
                        let v = i64::from_le_bytes(take(p, 8)?.try_into().unwrap());
                        p += 8;
                        Attr::Int(v)
                    }
                    2 => Attr::Bool(true),
                    3 => Attr::Bool(false),
                    4 => {
                        let v = f64::from_le_bytes(take(p, 8)?.try_into().unwrap());
                        p += 8;
                        Attr::Float(v)
                    }
                    5 => {
                        let b = take(p, 12)?;
                        p += 12;
                        Attr::Vec3([0, 1, 2].map(|i| f32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())))
                    }
                    6 => {
                        let n = u16at(p)? as usize;
                        let s = String::from_utf8_lossy(take(p + 2, n)?).into_owned();
                        p += 2 + n;
                        Attr::Str(s)
                    }
                    k => bail!("RBF: value type {k} at {:#x}", p - 2),
                };
                stack.last_mut().ok_or_else(|| anyhow!("RBF: value outside an element"))?.attrs.push((name, v));
            }
        }
    }
    bail!("RBF: file ends inside an element")
}

/// Root elements of all 10 `rage__crsmHair*` RBF0 databases in `packs.rpf`.
pub const ROOTS: [&str; 10] = [
    "rage__crsmHairStrandColorDatabase",
    "rage__crsmHairStrandColorPresetDatabase",
    "rage__crsmHairStrandMaterialDatabase",
    "rage__crsmHairStrandMaterialPresetDatabase",
    "rage__crsmHairLodPresetDatabase",
    "rage__crsmHairContextSetupDatabase",
    "rage__crsmHairContextSetupPresetDatabase",
    "rage__crsmHairStrandLengthPresetDatabase",
    "rage__crsmHairMaterialMapPresetDatabase",
    "rage__crsmHairBoundModifierDatabase",
];

/// Affine runtime modifier `(x = multiplier, y = offset)` stored in
/// `rage__crsmHairContextSetupDatabase`: effective value is `base * x + y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AffineMod {
    pub mul: f32,
    pub add: f32,
}

impl Default for AffineMod {
    fn default() -> Self {
        Self { mul: 1.0, add: 0.0 }
    }
}

impl AffineMod {
    #[inline]
    pub fn apply(self, base: f32) -> f32 {
        base * self.mul + self.add
    }
}

/// Decoded physics & styling parameters of one entry from
/// `rage__crsmHairContextSetupDatabase` (Wet / UnderWater / Messy /
/// UpsideDown / Worn / Wind).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairContextSetup {
    pub linear_density: AffineMod,
    pub collision_friction: AffineMod,
    pub simulation_thickness: AffineMod,
    pub ftl_damping: AffineMod,
    pub velocity_damping: AffineMod,
    pub velocity_clamping: AffineMod,
    pub half_air_drag: AffineMod,
    pub air_occlusion: AffineMod,
    pub air_turbulence: AffineMod,
    pub max_softness_compliance: AffineMod,
    pub max_local_softness_compliance: AffineMod,
    pub style_scale: f32,
    pub flyaway_clump_bias: f32,
    /// Clump profile `[radius_scale, curve_exponent]`: `[1.0, 1.0]` is identity
    /// (`Default_NoChange`); Wet tightens tips (`[0.2, 0.5]` human, `[0.08, 0.06]` fur).
    pub clump_profile_multiplier: [f32; 2],
    pub clump_radius_length_multiplier: AffineMod,
    pub clump_radius_width_multiplier: AffineMod,
    pub clump_direction_randomness: AffineMod,
    pub clump_curl_amplitude: AffineMod,
    pub clump_curl_frequency: AffineMod,
    pub clump_curl_frizz_start: AffineMod,
    pub clump_frizz_amplitude: AffineMod,
    pub clump_frizz_frequency: AffineMod,
    pub flyaway_direction_randomness: AffineMod,
    pub flyaway_curl_amplitude: AffineMod,
    pub flyaway_curl_frequency: AffineMod,
    pub flyaway_curl_frizz_start: AffineMod,
    pub flyaway_frizz_amplitude: AffineMod,
    pub flyaway_frizz_frequency: AffineMod,
}

impl Default for HairContextSetup {
    fn default() -> Self {
        Self {
            linear_density: AffineMod::default(),
            collision_friction: AffineMod::default(),
            simulation_thickness: AffineMod::default(),
            ftl_damping: AffineMod::default(),
            velocity_damping: AffineMod::default(),
            velocity_clamping: AffineMod::default(),
            half_air_drag: AffineMod::default(),
            air_occlusion: AffineMod::default(),
            air_turbulence: AffineMod::default(),
            max_softness_compliance: AffineMod::default(),
            max_local_softness_compliance: AffineMod::default(),
            style_scale: 1.0,
            flyaway_clump_bias: 0.0,
            clump_profile_multiplier: [1.0, 1.0],
            clump_radius_length_multiplier: AffineMod::default(),
            clump_radius_width_multiplier: AffineMod::default(),
            clump_direction_randomness: AffineMod::default(),
            clump_curl_amplitude: AffineMod::default(),
            clump_curl_frequency: AffineMod::default(),
            clump_curl_frizz_start: AffineMod::default(),
            clump_frizz_amplitude: AffineMod::default(),
            clump_frizz_frequency: AffineMod::default(),
            flyaway_direction_randomness: AffineMod::default(),
            flyaway_curl_amplitude: AffineMod::default(),
            flyaway_curl_frequency: AffineMod::default(),
            flyaway_curl_frizz_start: AffineMod::default(),
            flyaway_frizz_amplitude: AffineMod::default(),
            flyaway_frizz_frequency: AffineMod::default(),
        }
    }
}

impl HairContextSetup {
    /// Parse one entry from the cached `hair_tables.json` `context_setups` map.
    pub fn from_json(v: &Value) -> Self {
        let m = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_array())
                .filter(|a| a.len() >= 2)
                .map(|a| AffineMod {
                    mul: a[0].as_f64().unwrap_or(1.0) as f32,
                    add: a[1].as_f64().unwrap_or(0.0) as f32,
                })
                .unwrap_or_default()
        };
        let pair = |k: &str, def: [f32; 2]| {
            v.get(k)
                .and_then(|x| x.as_array())
                .filter(|a| a.len() >= 2)
                .map(|a| [a[0].as_f64().unwrap_or(def[0] as f64) as f32, a[1].as_f64().unwrap_or(def[1] as f64) as f32])
                .unwrap_or(def)
        };
        Self {
            linear_density: m("LinearDensity"),
            collision_friction: m("CollisionFriction"),
            simulation_thickness: m("SimulationThickness"),
            ftl_damping: m("FtlDamping"),
            velocity_damping: m("VelocityDamping"),
            velocity_clamping: m("VelocityClamping"),
            half_air_drag: m("HalfAirDragCoeff"),
            air_occlusion: m("AirOcclusionStrength"),
            air_turbulence: m("AirTurbulenceScale"),
            max_softness_compliance: m("MaxSoftnessCompliance"),
            max_local_softness_compliance: m("MaxLocalSoftnessCompliance"),
            style_scale: v.get("StyleScale").and_then(|x| x.as_f64()).unwrap_or(1.0) as f32,
            flyaway_clump_bias: v.get("FlyawayClumpBias").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
            clump_profile_multiplier: pair("ClumpProfileMultiplier", [1.0, 1.0]),
            clump_radius_length_multiplier: m("ClumpRadiusLengthMultiplier"),
            clump_radius_width_multiplier: m("ClumpRadiusWidthMultiplier"),
            clump_direction_randomness: m("ClumpDirectionRandomness"),
            clump_curl_amplitude: m("ClumpCurlAmplitude"),
            clump_curl_frequency: m("ClumpCurlFrequency"),
            clump_curl_frizz_start: m("ClumpCurlFrizzStart"),
            clump_frizz_amplitude: m("ClumpFrizzAmplitude"),
            clump_frizz_frequency: m("ClumpFrizzFrequency"),
            flyaway_direction_randomness: m("FlyawayDirectionRandomness"),
            flyaway_curl_amplitude: m("FlyawayCurlAmplitude"),
            flyaway_curl_frequency: m("FlyawayCurlFrequency"),
            flyaway_curl_frizz_start: m("FlyawayCurlFrizzStart"),
            flyaway_frizz_amplitude: m("FlyawayFrizzAmplitude"),
            flyaway_frizz_frequency: m("FlyawayFrizzFrequency"),
        }
    }

    /// True when any clumping, curl, frizz, direction-randomness, flyaway, or
    /// style-scale modifier differs from the neutral `Dry` identity.
    pub fn has_style_mods(&self) -> bool {
        let non_id = |a: AffineMod| (a.mul - 1.0).abs() > 1e-4 || a.add.abs() > 1e-5;
        (self.style_scale - 1.0).abs() > 1e-4
            || self.flyaway_clump_bias.abs() > 1e-4
            || (self.clump_profile_multiplier[0] - 1.0).abs() > 1e-4
            || non_id(self.clump_radius_length_multiplier)
            || non_id(self.clump_radius_width_multiplier)
            || non_id(self.clump_direction_randomness)
            || non_id(self.clump_curl_amplitude)
            || non_id(self.clump_frizz_amplitude)
            || non_id(self.flyaway_direction_randomness)
            || non_id(self.flyaway_curl_amplitude)
            || non_id(self.flyaway_frizz_amplitude)
    }
}

/// Per-hair-asset collision bound adjustment from `rage__crsmHairBoundModifierDatabase`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairBoundModifier {
    pub scale_modifier: f32,
    pub translation_offset: [f32; 3],
}

impl Default for HairBoundModifier {
    fn default() -> Self {
        Self { scale_modifier: 1.0, translation_offset: [0.0; 3] }
    }
}

/// Resolve a `rage__crsmHairBoundModifierDatabase` record for a hair placeholder
/// drawable name (case-insensitive / hash match).
pub fn resolve_bound_modifier(tables: &Value, placeholder_name: &str) -> Option<HairBoundModifier> {
    let mods = tables.get("bound_modifiers")?.as_object()?;
    let lower = placeholder_name.to_ascii_lowercase();
    let hex = hash_hex(&lower);
    let entry = mods
        .get(&lower)
        .or_else(|| mods.values().find(|v| v.get("hash").and_then(|h| h.as_str()) == Some(hex.as_str())))?;
    let scale_modifier = entry.get("ScaleModifier").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
    let translation_offset = entry
        .get("TranslationOffset")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 3)
        .map(|a| [a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32])
        .unwrap_or([0.0; 3]);
    Some(HairBoundModifier { scale_modifier, translation_offset })
}

/// Resolve a groom's per-piece `HairContextSetup` from its `sys+0xC8` preset hash
/// (`Groom::context_preset`) and a runtime context slot index
/// (`0 = Wet, 1 = UnderWater, 2 = Messy, 3 = UpsideDown, 4 = Worn, 5 = Wind`).
///
/// Matches `tables["context_presets"]` first (following `contexts[context_idx]`
/// into `tables["context_setups"]`), then falls back to matching
/// `tables["context_setups"]` directly (e.g. `Default_NoChange`).
pub fn resolve_context_setup(tables: &Value, context_preset_hash: u32, context_idx: usize) -> Option<HairContextSetup> {
    if context_preset_hash == 0 {
        return None;
    }
    let hex = format!("{context_preset_hash:08x}");
    let setups = tables.get("context_setups")?.as_object()?;
    if let Some(presets) = tables.get("context_presets").and_then(|v| v.as_object()) {
        if let Some((_, preset)) = presets.iter().find(|(_, p)| p.get("hash").and_then(|h| h.as_str()) == Some(hex.as_str())) {
            let setup_name = preset.get("contexts")?.as_array()?.get(context_idx)?.as_str()?;
            return setups.get(setup_name).map(HairContextSetup::from_json);
        }
    }
    setups
        .values()
        .find(|s| s.get("hash").and_then(|h| h.as_str()) == Some(hex.as_str()))
        .map(HairContextSetup::from_json)
}

/// Resolve a groom's exact `HairLODPresetDatabase` record (`(name, json)`) from
/// its `sys+0xCC` hash (`Groom::lod_preset`).
pub fn resolve_lod_preset<'a>(tables: &'a Value, lod_preset_hash: u32) -> Option<(&'a str, &'a Value)> {
    if lod_preset_hash == 0 {
        return None;
    }
    let hex = format!("{lod_preset_hash:08x}");
    tables
        .get("lod_presets")?
        .as_object()?
        .iter()
        .find(|(_, v)| v.get("hash").and_then(|h| h.as_str()) == Some(hex.as_str()))
        .map(|(k, v)| (k.as_str(), v))
}

/// Resolve a wardrobe `MaterialMapPreset` tag hash (`0x2cd31b46`) through
/// `hair_tables.json["material_map_presets"]`, returning
/// `(texture_name, asset_id(texture_name))` for `ttpf` lookup.
pub fn resolve_material_map_texture<'a>(tables: &'a Value, preset_hash: u32) -> Option<(&'a str, u64)> {
    if preset_hash == 0 {
        return None;
    }
    let hex = format!("{preset_hash:08x}");
    let tex = tables
        .get("material_map_presets")?
        .as_object()?
        .values()
        .find(|v| v.get("hash").and_then(|h| h.as_str()) == Some(hex.as_str()))?
        .get("texture")?
        .as_str()
        .filter(|s| !s.is_empty())?;
    Some((tex, crate::meta7a::asset_id(tex)))
}

fn items(root: &Elem) -> impl Iterator<Item = &Elem> {
    root.children.first().into_iter().flat_map(|l| l.children.iter())
}

fn key(it: &Elem) -> Option<String> {
    it.attr("key").and_then(|a| a.str()).map(|s| s.to_string())
}

fn hash_hex(name: &str) -> String {
    format!("{:08x}", crate::meta7a::joaat(&name.to_ascii_lowercase()))
}

/// A number stored as an attribute or as a child element's `value`.
fn number(it: &Elem, k: &str) -> Option<Value> {
    it.attr(k).map(|a| a.json()).or_else(|| it.kids(k).next().and_then(|e| e.attr("value")).map(|a| a.json()))
}

/// The tables as JSON, from the parsed files by root element name.
pub fn tables_json(files: &[Elem]) -> Value {
    let root = |n: &str| files.iter().find(|e| e.name == n);
    let mut cols = Map::new();
    for it in root(ROOTS[0]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let stops: Vec<Value> = (0..4).map(|i| it.attr(&format!("Color{i}")).map_or(Value::Null, |a| a.json())).collect();
        cols.insert(k.clone(), json!({"hash": hash_hex(&k), "colours": stops, "curve": it.kids("ColorBezierPoints").next().and_then(|e| e.curve()), "average": it.attr("Average").map(|a| a.json())}));
    }
    let names = |it: &Elem, list: &str| -> Vec<Value> { it.kids(list).next().map_or(Vec::new(), |c| c.children.iter().map(|x| x.text_str().map_or(Value::Null, Value::String)).collect()) };
    let mut csets = Map::new();
    for it in root(ROOTS[1]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        csets.insert(k.clone(), json!({"hash": hash_hex(&k), "colours": names(it, "Colors"), "average": it.attr("Average").map(|a| a.json())}));
    }
    let mut mats = Map::new();
    for it in root(ROOTS[2]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        m.insert("hash".into(), json!(hash_hex(&k)));
        for f in ["Thickness", "Roughness", "Translucency", "BinormalRoughness"] {
            m.insert(f.into(), number(it, f).unwrap_or(Value::Null));
            m.insert(format!("{f}Curve"), it.kids(&format!("{f}BezierPoints")).next().and_then(|e| e.curve()).unwrap_or(Value::Null));
        }
        mats.insert(k, Value::Object(m));
    }
    let mut msets = Map::new();
    for it in root(ROOTS[3]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        m.insert("hash".into(), json!(hash_hex(&k)));
        m.insert("materials".into(), json!(names(it, "Materials")));
        for (n, a) in &it.attrs {
            if n != "key" {
                m.insert(n.clone(), a.json());
            }
        }
        msets.insert(k, Value::Object(m));
    }
    let mut lods = Map::new();
    for it in root(ROOTS[4]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        for (n, a) in &it.attrs {
            if n != "key" {
                m.insert(n.clone(), a.json());
            }
        }
        for c in &it.children {
            if let Some(v) = c.attr("value") {
                m.insert(c.name.clone(), v.json());
            }
        }
        m.insert("hash".into(), json!(hash_hex(&k)));
        lods.insert(k, Value::Object(m));
    }
    let mut ctx_setups = Map::new();
    for it in root(ROOTS[5]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        m.insert("hash".into(), json!(hash_hex(&k)));
        for (n, a) in &it.attrs {
            if n != "key" {
                m.insert(n.clone(), a.json());
            }
        }
        for c in &it.children {
            if let (Some(x), Some(y)) = (c.attr("x"), c.attr("y")) {
                m.insert(c.name.clone(), json!([x.json(), y.json()]));
            }
        }
        ctx_setups.insert(k, Value::Object(m));
    }
    let mut ctx_presets = Map::new();
    for it in root(ROOTS[6]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        m.insert("hash".into(), json!(hash_hex(&k)));
        for (n, a) in &it.attrs {
            if n != "key" {
                m.insert(n.clone(), a.json());
            }
        }
        m.insert("contexts".into(), json!(names(it, "ContextSetups")));
        ctx_presets.insert(k, Value::Object(m));
    }
    let mut len_presets = Map::new();
    for it in root(ROOTS[7]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let map_name = it.kids("LengthMapName").next().and_then(Elem::text_str);
        len_presets.insert(k.clone(), json!({"hash": hash_hex(&k), "length_map": map_name}));
    }
    let mut mat_maps = Map::new();
    for it in root(ROOTS[8]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let tex_name = it.kids("TextureName").next().and_then(Elem::text_str);
        mat_maps.insert(k.clone(), json!({"hash": hash_hex(&k), "texture": tex_name}));
    }
    let mut bound_mods = Map::new();
    for it in root(ROOTS[9]).into_iter().flat_map(items) {
        let Some(k) = key(it) else { continue };
        let mut m = Map::new();
        m.insert("hash".into(), json!(hash_hex(&k)));
        for (n, a) in &it.attrs {
            if n != "key" {
                m.insert(n.clone(), a.json());
            }
        }
        bound_mods.insert(k, Value::Object(m));
    }
    json!({
        "colour_ramps": cols,
        "colour_sets": csets,
        "parameter_ramps": mats,
        "parameter_sets": msets,
        "lod_presets": lods,
        "context_setups": ctx_setups,
        "context_presets": ctx_presets,
        "length_presets": len_presets,
        "material_map_presets": mat_maps,
        "bound_modifiers": bound_mods,
    })
}

const CACHE_VERSION: u64 = 2;

/// The tables of the archive `a` (the packs archive), from the cache in the
/// work folder's index or read now through the archive's table of contents.
pub fn load_or_build(ws: &crate::export::Workspace, a: &crate::game::ArchiveInfo) -> Result<Value> {
    let cache = ws.work.join("index").join("hair_tables.json");
    if let Some(v) = std::fs::read(&cache).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(|v| v["version"].as_u64() == Some(CACHE_VERSION)) {
        return Ok(v);
    }
    let mut cipher = crate::gamecipher::open(&crate::export::game_root(a))?;
    let mut f = std::fs::File::open(&a.path)?;
    let toc = crate::rpf9toc::open_toc(cipher.as_mut(), &mut f, 0)?;
    let entries = toc.files()?;
    let mut found: Vec<Elem> = Vec::new();
    // plain files of a few hundred KiB at most; the root element names them
    for e in entries.iter().filter(|e| e.resource.is_none() && e.unpacked > 0 && e.unpacked < 1 << 20) {
        let Ok((data, _)) = crate::rpf9toc::read_file(cipher.as_mut(), &mut f, 0, e) else { continue };
        if data.get(..4) != Some(b"RBF0") {
            continue;
        }
        let Ok(root) = parse_rbf(&data) else { continue };
        if ROOTS.contains(&root.name.as_str()) && !found.iter().any(|x| x.name == root.name) {
            found.push(root);
            if found.len() == ROOTS.len() {
                break;
            }
        }
    }
    ensure!(!found.is_empty(), "no hair strand table found in {}", a.id);
    let mut v = tables_json(&found);
    v["version"] = json!(CACHE_VERSION);
    v["found"] = json!(found.iter().map(|e| e.name.clone()).collect::<Vec<_>>());
    crate::atomic::write(&cache, serde_json::to_vec(&v)?)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(idx: u16, ty: u16) -> [u8; 2] {
        (idx | ty << 12).to_le_bytes()
    }

    #[test]
    fn rbf_tree_and_tables() {
        // <rage__crsmHairLodPresetDatabase><Presets><Item key="Default" DistanceCutoff=100.0/></Presets></...>
        let mut d = b"RBF0".to_vec();
        let name = |d: &mut Vec<u8>, s: &str| {
            d.extend((s.len() as u16).to_le_bytes());
            d.extend(s.as_bytes());
        };
        d.extend(tag(0, 0));
        name(&mut d, "rage__crsmHairLodPresetDatabase");
        d.extend([0u8; 6]);
        d.extend(tag(1, 0));
        name(&mut d, "Presets");
        d.extend([0u8; 6]);
        d.extend(tag(2, 0));
        name(&mut d, "Item");
        d.extend([0u8; 6]);
        d.extend(tag(3, 6));
        name(&mut d, "key");
        name(&mut d, "Default");
        d.extend(tag(4, 4));
        name(&mut d, "DistanceCutoff");
        d.extend(100f64.to_le_bytes());
        d.extend([0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        let root = parse_rbf(&d).unwrap();
        assert_eq!(root.name, ROOTS[4]);
        let v = tables_json(&[root]);
        assert_eq!(v["lod_presets"]["Default"]["DistanceCutoff"], json!(100.0));
        assert_eq!(v["lod_presets"]["Default"]["hash"], json!(hash_hex("Default")));
    }

    #[test]
    fn context_setup_and_bound_modifier_parse_cleanly() {
        let cs = Elem {
            name: ROOTS[5].into(),
            children: vec![Elem {
                name: "ContextSetups".into(),
                children: vec![Elem {
                    name: "Item".into(),
                    attrs: vec![
                        ("key".into(), Attr::Str("Default_Wet_Standard".into())),
                        ("StyleScale".into(), Attr::Int(1)),
                        ("FlyawayClumpBias".into(), Attr::Float(0.75)),
                    ],
                    children: vec![
                        Elem { name: "LinearDensity".into(), attrs: vec![("x".into(), Attr::Float(1.5)), ("y".into(), Attr::Float(0.0))], ..Default::default() },
                        Elem { name: "FtlDamping".into(), attrs: vec![("x".into(), Attr::Float(1.05)), ("y".into(), Attr::Float(0.02))], ..Default::default() },
                        Elem { name: "HalfAirDragCoeff".into(), attrs: vec![("x".into(), Attr::Float(0.3)), ("y".into(), Attr::Float(0.0))], ..Default::default() },
                    ],
                    text: None,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let bm = Elem {
            name: ROOTS[9].into(),
            children: vec![Elem {
                name: "HairBoundModifiers".into(),
                children: vec![Elem {
                    name: "Item".into(),
                    attrs: vec![
                        ("key".into(), Attr::Str("hair_test".into())),
                        ("TranslationOffset".into(), Attr::Vec3([0.03, -0.02, 0.0])),
                        ("ScaleModifier".into(), Attr::Float(1.05)),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let j = tables_json(&[cs, bm]);
        let parsed = HairContextSetup::from_json(&j["context_setups"]["Default_Wet_Standard"]);
        assert!((parsed.linear_density.apply(1.0) - 1.5).abs() < 1e-5);
        assert!((parsed.ftl_damping.apply(0.5) - 0.545).abs() < 1e-5);
        assert!((parsed.half_air_drag.mul - 0.3).abs() < 1e-5);
        assert!((parsed.flyaway_clump_bias - 0.75).abs() < 1e-5);
        assert_eq!(j["bound_modifiers"]["hair_test"]["ScaleModifier"], json!(1.05));
    }

    #[test]
    fn resolves_per_groom_context_preset_and_lod_preset_by_hash() {
        let tables = json!({
            "context_setups": {
                "Default_NoChange": { "hash": hash_hex("Default_NoChange"), "LinearDensity": [1.0, 0.0] },
                "Default_Wet_Short": { "hash": hash_hex("Default_Wet_Short"), "LinearDensity": [1.35, 0.0], "FtlDamping": [1.1, 0.03] },
                "Default_Wind_Standard": { "hash": hash_hex("Default_Wind_Standard"), "HalfAirDragCoeff": [1.2, 0.05] }
            },
            "context_presets": {
                "Bob_Straight": {
                    "hash": hash_hex("Bob_Straight"),
                    "contexts": ["Default_Wet_Short", "Default_NoChange", "Default_NoChange", "Default_NoChange", "Default_NoChange", "Default_Wind_Standard"]
                }
            },
            "lod_presets": {
                "Fur_Whiskers_Main": { "hash": hash_hex("Fur_Whiskers_Main"), "TargetThickness": 0.5 },
                "Groom_Long_Main": { "hash": hash_hex("Groom_Long_Main"), "TargetThickness": 1.5 }
            }
        });
        let bob_h = crate::meta7a::joaat("bob_straight");
        let wet = resolve_context_setup(&tables, bob_h, 0).expect("Bob_Straight Wet");
        assert!((wet.linear_density.mul - 1.35).abs() < 1e-5);
        let wind = resolve_context_setup(&tables, bob_h, 5).expect("Bob_Straight Wind");
        assert!((wind.half_air_drag.mul - 1.2).abs() < 1e-5);

        // Direct HairContextSetupDatabase hash (e.g. Default_NoChange on 17% of retail grooms)
        let nc_h = crate::meta7a::joaat("default_nochange");
        let nc = resolve_context_setup(&tables, nc_h, 0).expect("Default_NoChange direct");
        assert!((nc.linear_density.mul - 1.0).abs() < 1e-5);

        let wh_h = crate::meta7a::joaat("fur_whiskers_main");
        let (name, lod) = resolve_lod_preset(&tables, wh_h).expect("Fur_Whiskers_Main");
        assert_eq!(name, "Fur_Whiskers_Main");
        assert_eq!(lod["TargetThickness"], json!(0.5));
        assert!(resolve_lod_preset(&tables, 0).is_none());
    }

    #[test]
    fn parses_context_style_modifiers_and_bound_modifiers() {
        let tables = json!({
            "context_setups": {
                "Default_NoChange": {
                    "ClumpProfileMultiplier": [1.0, 1.0],
                    "FlyawayClumpBias": 0.0,
                    "StyleScale": 1.0
                },
                "Default_Messy_Standard": {
                    "ClumpProfileMultiplier": [1.1, 0.5],
                    "ClumpCurlAmplitude": [1.01, 0.014],
                    "ClumpCurlFrequency": [1.0, 2.5],
                    "ClumpCurlFrizzStart": [0.75, 0.0],
                    "ClumpFrizzAmplitude": [1.01, 0.012],
                    "ClumpFrizzFrequency": [1.025, 3.0],
                    "ClumpDirectionRandomness": [1.0, 0.1],
                    "FlyawayClumpBias": -0.1,
                    "FlyawayCurlAmplitude": [1.01, 0.005],
                    "FlyawayFrizzAmplitude": [1.01, 0.005],
                    "FlyawayDirectionRandomness": [1.0, 0.03]
                }
            },
            "bound_modifiers": {
                "haircornrows_mr1_012_braided_l04_f01_non_n_full": {
                    "hash": hash_hex("haircornrows_mr1_012_braided_l04_f01_non_n_full"),
                    "ScaleModifier": 1.05,
                    "TranslationOffset": [0.03, -0.02, 0.0]
                }
            }
        });
        let nc = HairContextSetup::from_json(&tables["context_setups"]["Default_NoChange"]);
        assert!(!nc.has_style_mods());
        let messy = HairContextSetup::from_json(&tables["context_setups"]["Default_Messy_Standard"]);
        assert!(messy.has_style_mods());
        assert!((messy.clump_profile_multiplier[0] - 1.1).abs() < 1e-5);
        assert!((messy.clump_curl_amplitude.add - 0.014).abs() < 1e-5);
        assert!((messy.clump_frizz_amplitude.add - 0.012).abs() < 1e-5);
        assert!((messy.flyaway_clump_bias + 0.1).abs() < 1e-5);

        let bm = resolve_bound_modifier(&tables, "HairCornrows_MR1_012_Braided_L04_F01_Non_N_Full").expect("bound modifier");
        assert!((bm.scale_modifier - 1.05).abs() < 1e-5);
        assert!((bm.translation_offset[0] - 0.03).abs() < 1e-5);
        assert!((bm.translation_offset[1] + 0.02).abs() < 1e-5);
        assert!(resolve_bound_modifier(&tables, "nonexistent_hair").is_none());
    }

    #[test]
    fn resolves_material_map_preset_texture_by_hash() {
        let tables = json!({
            "material_map_presets": {
                "Multi_Color_Highlights_012": {
                    "hash": hash_hex("Multi_Color_Highlights_012"),
                    "texture": "Multi_Color_Highlights_012_MatMap"
                }
            }
        });
        let preset_h = crate::meta7a::joaat("multi_color_highlights_012");
        let (tex, asset_h) = resolve_material_map_texture(&tables, preset_h).expect("preset resolved");
        assert_eq!(tex, "Multi_Color_Highlights_012_MatMap");
        assert_eq!(asset_h, crate::meta7a::asset_id("Multi_Color_Highlights_012_MatMap"));
        assert!(resolve_material_map_texture(&tables, 0).is_none());
        assert!(resolve_material_map_texture(&tables, 0xdead_beef).is_none());
    }
}
