//! Weapons from their parts, mod-swap conditions, and named presets.
//!
//! A weapon model (`w_ar_adb_01_hi`, in `data.rpf`) is a small skeleton with
//! a placeholder shell of about a hundred triangles. What is seen in game is
//! built from separate part models named `<weapon>_<slot>_<NN>` with the same
//! LOD suffix (`w_ar_adb_01_receiver_01_hi`, `…_barrel_02_hi`, `…_stock_03_hi`),
//! plus shared attachments (`w_at_*`) and cross-family parts listed in the
//! weapon's `5ad6772f` part set in `packs.rpf`.
//!
//! Parts mount on attach-point bones. A part's root bone is `AAP_<Slot>`
//! (at its origin); the part it mounts on has a bone `WAP_<Slot>`. The base
//! has one (`WAP_Receiver` on a rifle, `WAP_Frame` on a pistol), the receiver
//! or frame has most of the others (`WAP_Barrel`, `WAP_Stock`, `WAP_Mag`,
//! `WAP_Slide` …), and parts carry further ones (`WAP_Muzzle` on a barrel,
//! `WAP_Sight_F` on a slide). Names match without regard to case
//! (`WAP_Dustcover` / `AAP_DustCover`). A part without bones is modelled
//! around its attach point and takes the bone named after its slot
//! (`…_pgrip_01` on `WAP_PGrip`).
//!
//! Weapon family PSO files (`packs.rpf`) define how presets (`8d690ccf`) select
//! components and layered finishes:
//! - Part set `5ad6772f`: slot `0xc090afad` (`root`) names the base weapon
//!   model (`85492dc3.873ef899`); each other entry lists conditional options
//!   evaluated first-match-wins (unconditional `Condition: null` last) against
//!   the fitted mods (after expanding `349a32ad` mod bundles).
//! - All five condition structs (verified from their runtime `Evaluate`
//!   methods): `38d9ad3a` (`HasMod`), `e6b9cf20` (`AND` / `All`), `fed5f24b`
//!   (`OR` / `Any`), `53eb52d6` (`NOT`), and `f91df340` (`Expression` ref into
//!   `5ad6772f.Expressions`).

use crate::meta7a::{field_name, joaat};
use crate::outfit::PartOpt;
use crate::scan::Entry;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

/// 4x4 matrix, column-major (translation in elements 12..15).
pub type Mat = [f32; 16];

pub const IDENTITY: Mat = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut o = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

/// Inverse of a rigid transform (rotation and translation).
pub fn inverse_rigid(m: &Mat) -> Mat {
    let mut o = IDENTITY;
    for c in 0..3 {
        for r in 0..3 {
            o[c * 4 + r] = m[r * 4 + c];
        }
    }
    for r in 0..3 {
        o[12 + r] = -(0..3).map(|k| o[k * 4 + r] * m[12 + k]).sum::<f32>();
    }
    o
}

/// Splits `w_ar_adb_01_hi` into the weapon stem and its LOD suffix.
fn stem(name: &str) -> (&str, &str) {
    for s in ["_hi", "_mid"] {
        if let Some(b) = name.strip_suffix(s) {
            return (b, s);
        }
    }
    (name, "")
}

/// A weapon's own model: `w_<class>_<make>_<NN>` with an optional LOD
/// suffix. Part models have more words; the placeholder shapes
/// (`w_preset_handgun_large_01`) do too.
pub fn is_weapon(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let (b, _) = stem(&n);
    let w: Vec<&str> = b.split('_').collect();
    w.len() == 4 && w[0] == "w" && w[1].chars().all(|c| c.is_ascii_lowercase()) && !w[2].is_empty() && w[2].chars().all(|c| c.is_ascii_alphanumeric()) && w[3].len() >= 2 && w[3].chars().all(|c| c.is_ascii_digit())
}

/// Slot and variant of a part name (`barrel_02` → ("barrel", "02"),
/// `splitter_20_alt` is not a weapon form and gives None).
fn slot_variant(part: &str) -> Option<(&str, &str)> {
    let (slot, var) = part.rsplit_once('_')?;
    let digits = var.trim_end_matches(|c: char| c.is_ascii_lowercase());
    (!slot.is_empty() && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then_some((slot, var))
}

/// The parts of a weapon for the viewer's Parts panel: one group per slot,
/// the lowest-numbered variant on by default. Parts are taken at the
/// weapon's own LOD suffix, falling back to `_hi` where a part has no copy
/// at that level. Empty for a model that is not a weapon or has no parts.
pub fn weapon_options(entries: &[Entry], name: &str) -> Vec<PartOpt> {
    let n = name.to_ascii_lowercase();
    if !is_weapon(&n) {
        return Vec::new();
    }
    let (base, suffix) = stem(&n);
    let prefix = format!("{base}_");
    // part -> (level it was found at, entry); the weapon's own level wins
    let mut found: BTreeMap<String, (bool, &Entry)> = BTreeMap::new();
    for e in entries {
        let Some(en) = e.name.as_deref() else { continue };
        let en = en.to_ascii_lowercase();
        let Some(rest) = en.strip_prefix(&prefix) else { continue };
        let (part, s) = stem(rest);
        let own = s == suffix;
        if !own && s != "_hi" {
            continue;
        }
        if slot_variant(part).is_none() {
            continue;
        }
        let better = match found.get(part) {
            None => true,
            Some((o, x)) => (own, e.usize) > (*o, x.usize),
        };
        if better {
            found.insert(part.to_string(), (own, e));
        }
    }
    let mut seen: Vec<String> = Vec::new();
    found
        .iter()
        .map(|(part, (_, e))| {
            let (slot, var) = slot_variant(part).unwrap();
            let first = !seen.iter().any(|s| s == slot);
            if first {
                seen.push(slot.to_string());
            }
            PartOpt { off: e.off, id: e.id.clone(), name: e.name.clone().unwrap_or_default(), group: slot.to_string(), label: format!("{} {var}", slot.replace('_', " ")), default: first }
        })
        .collect()
}

/// Slot of a part model's name for a weapon (`w_pi_duke_01_pgrip_01_hi` of
/// `w_pi_duke_01_hi` → "pgrip").
pub fn part_slot(weapon: &str, part: &str) -> Option<String> {
    let (w, p) = (weapon.to_ascii_lowercase(), part.to_ascii_lowercase());
    let rest = stem(&p).0.strip_prefix(&format!("{}_", stem(&w).0))?;
    slot_variant(rest).map(|(s, _)| s.to_string())
}

/// Like [`part_slot`], with fallbacks for shared attachments
/// (`w_at_optic_dot_01_hi` → "optic_dot") and cross-family weapon parts
/// (`w_ar_kozlov_01_stock_02_hi` → "stock") listed in a weapon's `5ad6772f`
/// part set.
pub fn part_slot_any(weapon: &str, part: &str) -> Option<String> {
    if let Some(s) = part_slot(weapon, part) {
        return Some(s);
    }
    let p = part.to_ascii_lowercase();
    let base = stem(&p).0;
    if let Some(rest) = base.strip_prefix("w_at_") {
        return slot_variant(rest).map(|(s, _)| s.to_string());
    }
    // Cross-family weapon part (`w_<class>_<make>_<NN>_<slot>_<var>`)
    let segs: Vec<&str> = base.split('_').collect();
    if segs.len() >= 6 && segs[0] == "w" && segs[3].len() >= 2 && segs[3].chars().all(|c| c.is_ascii_digit()) {
        let rest = segs[4..].join("_");
        return slot_variant(&rest).map(|(s, _)| s.to_string());
    }
    None
}

/// Slot hash of the base weapon model inside every `5ad6772f` part set (`joaat("root")`).
pub const ROOT_SLOT: u32 = 0xc090_afad;

/// Weapon part-set option condition AST (all five runtime condition structs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// No condition (`Condition: null`): always matches (used as last fallback).
    Always,
    /// `38d9ad3a`: true iff mod hash (`Mod` / `285cceca`) is fitted.
    HasMod(u32),
    /// `e6b9cf20`: true iff every child condition evaluates true (vacuously true if empty).
    All(Vec<Condition>),
    /// `fed5f24b`: true iff any child condition evaluates true (false if empty).
    Any(Vec<Condition>),
    /// `53eb52d6`: logical negation of a child condition.
    Not(Box<Condition>),
    /// `f91df340`: evaluates the named condition in `5ad6772f.Expressions`.
    Expr(u32),
}

impl Condition {
    /// Parse a decoded PSO `Condition` JSON object into the condition AST.
    pub fn from_pso(v: &Value) -> Self {
        if v.is_null() {
            return Condition::Always;
        }
        let st = v["_struct"].as_str().unwrap_or("");
        let u = |k: &str| v[k].as_u64().unwrap_or(0) as u32;
        match st {
            "38d9ad3a" => {
                let f_mod = field_name(0x285c_ceca);
                let m = v["Mod"].as_u64().or_else(|| v[f_mod.as_str()].as_u64()).unwrap_or(0) as u32;
                Condition::HasMod(m)
            }
            "e6b9cf20" => Condition::All(v["Entries"].as_array().into_iter().flatten().map(Self::from_pso).collect()),
            "fed5f24b" => Condition::Any(v["Entries"].as_array().into_iter().flatten().map(Self::from_pso).collect()),
            "53eb52d6" => Condition::Not(Box::new(Self::from_pso(&v["Condition"]))),
            "f91df340" => Condition::Expr(u("Expression")),
            _ => Condition::Always,
        }
    }

    /// Evaluate the condition against the set of fitted mod hashes (including
    /// any mods expanded from `349a32ad` bundles) and the part set's named
    /// `Expressions`.
    pub fn eval(&self, fitted: &HashSet<u32>, exprs: &HashMap<u32, Condition>) -> bool {
        self.eval_depth(fitted, exprs, 0)
    }

    fn eval_depth(&self, fitted: &HashSet<u32>, exprs: &HashMap<u32, Condition>, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        match self {
            Condition::Always => true,
            Condition::HasMod(m) => fitted.contains(m),
            Condition::All(xs) => xs.iter().all(|c| c.eval_depth(fitted, exprs, depth + 1)),
            Condition::Any(xs) => xs.iter().any(|c| c.eval_depth(fitted, exprs, depth + 1)),
            Condition::Not(c) => !c.eval_depth(fitted, exprs, depth + 1),
            Condition::Expr(id) => exprs.get(id).is_some_and(|c| c.eval_depth(fitted, exprs, depth + 1)),
        }
    }
}

/// One resolved `8d690ccf` weapon preset build.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeaponBuild {
    /// Preset name hash (`8d690ccf.Name`, 8 hex digits).
    pub preset: String,
    /// Weapon spec name hash (`8d690ccf.Spec`, `bc92474a`).
    pub spec: String,
    /// Weathering level (`8dcda3b5.WeatheringLevel`, 0..255).
    #[serde(default)]
    pub weathering: u8,
    /// Pickup record hash (`ab58157d`, `3ed5d77e`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup: Option<String>,
    /// Equipped parts in slot order: `(slot_hex, model_name_hash_hex, finish_preset_hex)`.
    pub parts: Vec<(String, String, Option<String>)>,
}

/// Part-set options and resolved presets for one base weapon model.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeaponFamily {
    /// All component model hashes (`85492dc3.873ef899`) offered per slot
    /// (`slot_hex`, excluding `root` `c090afad`) in the weapon's `5ad6772f`
    /// part set — includes shared `w_at_*` attachments and cross-family parts.
    pub slots: Vec<(String, Vec<String>)>,
    /// Resolved `8d690ccf` presets targeting this base weapon model.
    pub builds: Vec<WeaponBuild>,
}

/// Cached catalog of modular weapon part sets and resolved `8d690ccf` presets
/// (`<work>/index/weapon_presets.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeaponCatalog {
    pub version: u32,
    /// Base weapon model name hash (8 hex digits, joaat of lower-case stem) -> family.
    pub families: BTreeMap<String, WeaponFamily>,
}

impl WeaponCatalog {
    pub const VERSION: u32 = 1;

    pub fn path(ws: &crate::export::Workspace) -> PathBuf {
        ws.index_dir().join("weapon_presets.json")
    }

    pub fn load(ws: &crate::export::Workspace) -> Option<Self> {
        let cat: Self = serde_json::from_slice(&std::fs::read(Self::path(ws)).ok()?).ok()?;
        (cat.version == Self::VERSION).then_some(cat)
    }

    /// Build a `WeaponCatalog` from decoded weapon-family PSO JSON objects.
    pub fn from_pso_jsons<'a>(jsons: impl IntoIterator<Item = &'a Value>) -> Self {
        let (f_model, f_set, f_elem, f_slot, f_var_slot, f_var_surf, f_feats, f_spec) = (
            field_name(0x873e_f899),
            field_name(0x20fa_4150),
            field_name(0xcac8_083d),
            field_name(0x5cce_ffc2),
            field_name(0xc763_edb4),
            field_name(0x14b0_64c2),
            field_name(0xc897_af02),
            field_name(0xba46_6b50),
        );
        let u = |v: &Value| v.as_u64().unwrap_or(0) as u32;
        let us = |v: &Value| v.as_array().into_iter().flatten().map(u).collect::<Vec<u32>>();

        struct PartSet {
            exprs: HashMap<u32, Condition>,
            entries: Vec<(u32, Vec<(u32, Condition)>)>,
        }
        struct RawPreset {
            name: u32,
            spec: u32,
            mods: Vec<u32>,
            weathering: u8,
            pickup: u32,
        }

        let mut comp_model: HashMap<u32, u32> = HashMap::new();
        let mut partsets: HashMap<u32, PartSet> = HashMap::new();
        let mut type_set: HashMap<u32, u32> = HashMap::new();
        let mut specs: HashMap<u32, (u32, u32)> = HashMap::new(); // spec -> (own_set, weapon_type)
        let mut mod_feats: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut bundles: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut variants: HashMap<u32, (u32, u32)> = HashMap::new(); // var -> (slot, surface)
        let mut presets: Vec<RawPreset> = Vec::new();

        for doc in jsons {
            for (st, objs) in doc["objects"].as_object().into_iter().flatten() {
                let tag = st.get(st.len().saturating_sub(8)..);
                for o in objs.as_array().into_iter().flatten() {
                    let Some(name) = o["Name"].as_u64().map(|x| x as u32) else { continue };
                    match tag {
                        Some("85492dc3") => {
                            let m = u(&o[f_model.as_str()]);
                            if m != 0 {
                                comp_model.insert(name, m);
                            }
                        }
                        Some("5ad6772f") => {
                            let mut exprs = HashMap::new();
                            for e in o["Expressions"].as_array().into_iter().flatten() {
                                let k = u(&e["key"]);
                                if k != 0 {
                                    exprs.insert(k, Condition::from_pso(&e["value"]));
                                }
                            }
                            let mut entries = Vec::new();
                            for e in o["Entries"].as_array().into_iter().flatten() {
                                let slot = o_u32(e, "Slot", &f_slot);
                                let opts: Vec<(u32, Condition)> = e["Options"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .map(|opt| (o_u32(opt, "Element", &f_elem), Condition::from_pso(&opt["Condition"])))
                                    .collect();
                                entries.push((slot, opts));
                            }
                            partsets.insert(name, PartSet { exprs, entries });
                        }
                        Some("454c2e3b") => {
                            type_set.insert(name, u(&o[f_set.as_str()]));
                        }
                        Some("bc92474a") => {
                            specs.insert(name, (u(&o[f_set.as_str()]), u(&o["WeaponType"])));
                        }
                        Some("a5791c62") => {
                            let fs = if o["Features"].is_array() { us(&o["Features"]) } else { us(&o[f_feats.as_str()]) };
                            mod_feats.insert(name, fs);
                        }
                        Some("349a32ad") => {
                            bundles.insert(name, us(&o["Mods"]));
                        }
                        Some("6724161c") => {
                            let slot = o_u32(o, "ElementSlot", &f_var_slot);
                            let surf = o_u32(o, "Surface", &f_var_surf);
                            if surf != 0 {
                                variants.insert(name, (slot, surf));
                            }
                        }
                        Some("8d690ccf") => {
                            let spec = o_u32(o, "Spec", &f_spec);
                            let weathering = o["8dcda3b5"]["WeatheringLevel"].as_u64().unwrap_or(0).min(255) as u8;
                            let pickup = u(&o["ab58157d"]);
                            presets.push(RawPreset { name, spec, mods: us(&o["Mods"]), weathering, pickup });
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut families: BTreeMap<String, WeaponFamily> = BTreeMap::new();

        // Populate every part set's offered component models per slot, keyed by its `root` model.
        for ps in partsets.values() {
            let Some(root_m) = ps
                .entries
                .iter()
                .find(|(slot, _)| *slot == ROOT_SLOT)
                .and_then(|(_, opts)| opts.iter().find_map(|(c, _)| comp_model.get(c).copied()))
            else {
                continue;
            };
            let fam = families.entry(format!("{root_m:08x}")).or_default();
            for (slot, opts) in &ps.entries {
                if *slot == ROOT_SLOT {
                    continue;
                }
                let sh = format!("{slot:08x}");
                let mut models: Vec<String> = Vec::new();
                for (c, _) in opts {
                    if let Some(&mh) = comp_model.get(c) {
                        let ms = format!("{mh:08x}");
                        if !models.contains(&ms) {
                            models.push(ms);
                        }
                    }
                }
                if models.is_empty() {
                    continue;
                }
                if let Some(existing) = fam.slots.iter_mut().find(|(s, _)| *s == sh) {
                    for ms in models {
                        if !existing.1.contains(&ms) {
                            existing.1.push(ms);
                        }
                    }
                } else {
                    fam.slots.push((sh, models));
                }
            }
        }

        // Expand `349a32ad` mod bundles and evaluate every `8d690ccf` preset.
        for p in presets {
            let Some(&(own_set, wtype)) = specs.get(&p.spec) else { continue };
            let ps_id = if own_set != 0 { own_set } else { type_set.get(&wtype).copied().unwrap_or(0) };
            let Some(ps) = partsets.get(&ps_id) else { continue };

            let mut fitted: HashSet<u32> = HashSet::new();
            let mut stack: Vec<u32> = p.mods;
            while let Some(m) = stack.pop() {
                if !fitted.insert(m) {
                    continue;
                }
                if let Some(feats) = mod_feats.get(&m) {
                    for f in feats {
                        if let Some(bmods) = bundles.get(f) {
                            stack.extend_from_slice(bmods);
                        }
                    }
                }
            }

            let mut finishes: HashMap<u32, String> = HashMap::new();
            for m in &fitted {
                if let Some(feats) = mod_feats.get(m) {
                    for f in feats {
                        if let Some(&(slot, surf)) = variants.get(f) {
                            finishes.insert(slot, format!("{surf:08x}"));
                        }
                    }
                }
            }

            let mut root_model: Option<u32> = None;
            let mut parts: Vec<(String, String, Option<String>)> = Vec::new();
            for (slot, opts) in &ps.entries {
                if let Some((comp, _)) = opts.iter().find(|(_, cond)| cond.eval(&fitted, &ps.exprs)) {
                    let Some(&mh) = comp_model.get(comp) else { continue };
                    if *slot == ROOT_SLOT {
                        root_model = Some(mh);
                    } else {
                        parts.push((format!("{slot:08x}"), format!("{mh:08x}"), finishes.get(slot).cloned()));
                    }
                }
            }
            let Some(root_m) = root_model else { continue };
            let fam = families.entry(format!("{root_m:08x}")).or_default();
            fam.builds.push(WeaponBuild {
                preset: format!("{:08x}", p.name),
                spec: format!("{:08x}", p.spec),
                weathering: p.weathering,
                pickup: (p.pickup != 0).then(|| format!("{:08x}", p.pickup)),
                parts,
            });
        }

        for fam in families.values_mut() {
            fam.builds.sort_by(|a, b| a.preset.cmp(&b.preset));
            fam.builds.dedup_by(|a, b| a.preset == b.preset);
        }

        Self { version: Self::VERSION, families }
    }

    /// Load `<work>/index/weapon_presets.json`, or build it once from `packs.rpf`.
    pub fn load_or_build(ws: &crate::export::Workspace) -> Option<Self> {
        if let Some(c) = Self::load(ws) {
            return Some(c);
        }
        let pa = ws.resolve("packs").ok()?;
        let pix = ws.load_index(&pa).ok()?;
        let tags = [0x8549_2dc3u32, 0x6724_161c, 0x5ad6_772f, 0x454c_2e3b, 0xbc92_474a, 0xa579_1c62, 0x8d69_0ccf, 0x349a_32ad].map(u32::to_le_bytes);
        let mut docs: Vec<Value> = Vec::new();
        for e in pix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso) {
            let Ok(b) = crate::scan::read_entry(&pa.path, e) else { continue };
            if b.windows(4).any(|w| tags.iter().any(|t| w == t)) {
                if let Some(p) = crate::pso::parse(&b) {
                    docs.push(p.to_json());
                }
            }
        }
        if docs.is_empty() {
            return None;
        }
        let cat = Self::from_pso_jsons(&docs);
        if let Ok(bytes) = serde_json::to_vec(&cat) {
            let p = Self::path(ws);
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = crate::atomic::write(p, bytes);
        }
        Some(cat)
    }

    /// Look up a base weapon's family by drawable name (a `_hi` / `_mid` suffix is ignored).
    pub fn family(&self, weapon_name: &str) -> Option<&WeaponFamily> {
        self.families.get(&model_hash(weapon_name))
    }
}

/// 8-hex-digit joaat hash of a weapon or part drawable name (ignoring `_hi`/`_mid` LOD suffix).
pub fn model_hash(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let (base, _) = stem(&lower);
    format!("{:08x}", joaat(base))
}

fn o_u32(o: &Value, primary: &str, fallback: &str) -> u32 {
    o[primary].as_u64().or_else(|| o[fallback].as_u64()).unwrap_or(0) as u32
}

/// Like [`weapon_options`], extended with shared `w_at_*` attachments and
/// cross-family parts listed in the weapon's `5ad6772f` part set when
/// `catalog` has an entry for `name`. Optional attachments not in the weapon's
/// own prefix parts default to off so the base assembly stays clean.
pub fn weapon_options_for(entries: &[Entry], name: &str, catalog: Option<&WeaponCatalog>) -> Vec<PartOpt> {
    let mut opts = weapon_options(entries, name);
    let Some(fam) = catalog.and_then(|c| c.family(name)) else {
        return opts;
    };
    let lower = name.to_ascii_lowercase();
    let (_, suffix) = stem(&lower);

    // Index all `w_*` models in `entries` by joaat(stem), preferring the weapon's LOD suffix then `_hi`.
    let mut by_hash: HashMap<String, (bool, &Entry)> = HashMap::new();
    for e in entries {
        let Some(en) = e.name.as_deref() else { continue };
        let enl = en.to_ascii_lowercase();
        if !enl.starts_with("w_") {
            continue;
        }
        let (base, s) = stem(&enl);
        let own = s == suffix;
        if !own && s != "_hi" {
            continue;
        }
        let h = format!("{:08x}", joaat(base));
        let better = match by_hash.get(&h) {
            None => true,
            Some((o, x)) => (own, e.usize) > (*o, x.usize),
        };
        if better {
            by_hash.insert(h, (own, e));
        }
    }

    let mut have_ids: HashSet<String> = opts.iter().map(|p| p.id.clone()).collect();
    let have_groups: HashSet<String> = opts.iter().map(|p| p.group.clone()).collect();

    for (slot_hex, model_hashes) in &fam.slots {
        let slot_group = crate::matlib::part_type_name(slot_hex)
            .map(str::to_string)
            .or_else(|| (slot_hex == "060dc09e").then(|| "foregrip".to_string()))
            .unwrap_or_else(|| slot_hex.clone());
        for mh in model_hashes {
            let Some(&(_, e)) = by_hash.get(mh) else { continue };
            if !have_ids.insert(e.id.clone()) {
                continue;
            }
            let en = e.name.clone().unwrap_or_default();
            let enl = en.to_ascii_lowercase();
            let base = stem(&enl).0;
            // Choose a group matching an existing prefix group when possible (e.g. cross-family stock/pgrip).
            let guessed = part_slot_any(name, &en);
            let group = guessed.as_deref().filter(|g| have_groups.contains(*g)).map(str::to_string).unwrap_or_else(|| slot_group.clone());
            let label = if let Some(rest) = base.strip_prefix("w_at_") {
                rest.replace('_', " ")
            } else if let Some(rest) = base.strip_prefix("w_ammo_") {
                format!("ammo {}", rest.replace('_', " "))
            } else {
                base.strip_prefix("w_").unwrap_or(base).replace('_', " ")
            };
            opts.push(PartOpt { off: e.off, id: e.id.clone(), name: en, group, label, default: false });
        }
    }
    opts
}

/// Retail `WAP_*` fallback mount-bone aliases when a weapon part's `AAP_*`
/// bone name or boneless slot name differs from the host part's `WAP_*` bone
/// (e.g. `w_at_pi_suppressor_*` carries `AAP_Suppressor` while barrels expose
/// `WAP_Muzzle`; boneless `w_at_optic_holo_*` / `w_at_optic_scope_*` mount on
/// `WAP_Rail_Optics`; `w_at_rail_bottom_01` mounts on `WAP_Rail_Front_Bot` and
/// exposes `WAP_Rail_Adaptor_Bot_01` for `w_at_angledgrip_*`).
fn alias_mounts(aap_suffix: Option<&str>, slot: &str) -> &'static [&'static str] {
    let key = aap_suffix.unwrap_or(slot);
    if key.contains("suppressor") || key.contains("muzzle") || key.contains("choke")
        || slot.contains("suppressor") || slot.contains("muzzle") || slot.contains("choke")
    {
        &["wap_muzzle", "wap_suppressor"]
    } else if key.contains("rail_bottom") || slot.contains("rail_bottom") {
        &["wap_rail_front_bot", "wap_rail_bot", "wap_rail_bottom", "wap_frontgrip"]
    } else if key.contains("rail_side") || slot.contains("rail_side") {
        &["wap_rail_front_side_1", "wap_rail_front_side_2", "wap_rail_side", "wap_rail_side_1"]
    } else if key.contains("optic") || slot.contains("optic") || slot == "ironsights" {
        &["wap_rail_optics", "wap_rail_optics_2", "wap_optic", "wap_optics", "wap_sight", "wap_sight_r", "wap_ironsight_r", "wap_rail_front_top"]
    } else if key.contains("angledgrip") || key.contains("vertgrip") || key.contains("frontgrip") || key.contains("foregrip")
        || slot.contains("angledgrip") || slot.contains("vertgrip") || slot.contains("frontgrip") || slot.contains("foregrip")
    {
        &["wap_rail_adaptor_bot_01", "wap_frontgrip", "wap_rail_front_bot", "wap_rail_bot", "wap_foregrip"]
    } else if key.contains("flashlight") || slot.contains("flashlight") {
        &["wap_flashlight", "wap_rail_adaptor_side_01", "wap_rail_front_side_1", "wap_rail_front_bot", "wap_rail_bot", "wap_underbarrel"]
    } else if slot == "ar_mag" || slot == "mag" {
        &["wap_mag"]
    } else if slot == "follower" || slot.ends_with("_follower") {
        &["wap_follower", "wpn_loc_follower_01"]
    } else if slot == "ammo" || slot.starts_with("ammo_") {
        &["wap_ammo", "wpn_loc_follower_01", "wap_mag"]
    } else {
        &[]
    }
}

fn is_mount_point(bone_lower: &str) -> bool {
    bone_lower.starts_with("wap_") || bone_lower == "wpn_loc_follower_01"
}

/// Places parts on a weapon. `base` and each part give their bones as
/// (name, bone-to-model matrix) in the model's own space; a part also gives
/// its slot. Returns each part's model-to-weapon matrix, or None where no
/// attach point takes it (an accessory for a mount this build lacks).
///
/// A part goes on the bone `WAP_<x>` of the base or of a part placed
/// earlier, where `<x>` is its root `AAP_<x>` bone's name, else its slot,
/// falling back to verified retail attachment-bone aliases (`WAP_Muzzle`,
/// `WAP_Rail_Optics`, `WAP_Rail_Front_Bot` -> `WAP_Rail_Adaptor_Bot_01`,
/// `Wpn_LOC_Follower_01`, etc.) after exact matches and adaptor rails resolve.
pub fn place(base: &[(String, Mat)], parts: &[(String, Vec<(String, Mat)>)]) -> Vec<Option<Mat>> {
    let lower = |s: &str| s.to_ascii_lowercase();
    // attach points in weapon space, by lower-case name
    let mut points: BTreeMap<String, Mat> = base
        .iter()
        .filter(|b| is_mount_point(&lower(&b.0)))
        .map(|b| (lower(&b.0), b.1))
        .collect();
    let mut out: Vec<Option<Mat>> = vec![None; parts.len()];

    let try_pass = |phase: u8, points: &mut BTreeMap<String, Mat>, out: &mut [Option<Mat>]| {
        loop {
            let mut progress = false;
            for (i, (slot, bones)) in parts.iter().enumerate() {
                if out[i].is_some() {
                    continue;
                }
                let has_wap_children = bones.iter().any(|b| is_mount_point(&lower(&b.0)));
                if phase == 1 && !has_wap_children {
                    continue;
                }
                let aap = bones.iter().find(|b| lower(&b.0).starts_with("aap_"));
                let aap_low = aap.map(|a| lower(&a.0));
                let aap_suf = aap_low.as_deref().and_then(|s| s.strip_prefix("aap_"));
                let slot_low = lower(slot);

                let mut wanted: Vec<String> = Vec::new();
                if let Some(suf) = aap_suf {
                    wanted.push(format!("wap_{suf}"));
                }
                wanted.push(format!("wap_{slot_low}"));
                if phase >= 1 {
                    for &alias in alias_mounts(aap_suf, &slot_low) {
                        if !wanted.iter().any(|w| w == alias) {
                            wanted.push(alias.to_string());
                        }
                    }
                }
                let Some(at) = wanted.iter().find_map(|w| points.get(w)) else { continue };
                let own = aap.map(|a| inverse_rigid(&a.1)).unwrap_or(IDENTITY);
                let t = mul(at, &own);
                for b in bones.iter().filter(|b| is_mount_point(&lower(&b.0))) {
                    points.entry(lower(&b.0)).or_insert_with(|| mul(&t, &b.1));
                }
                out[i] = Some(t);
                progress = true;
            }
            if !progress {
                break;
            }
        }
    };

    // Phase 0: exact `WAP_*` matches (receiver -> barrel/handguard/dustcover/mag).
    try_pass(0, &mut points, &mut out);
    // Phase 1: alias mounts that export child `WAP_*` bones (e.g. bottom/side rail adaptors).
    try_pass(1, &mut points, &mut out);
    // Phase 2: remaining leaf attachments (suppressors, boneless optics, foregrips, flashlights, followers).
    try_pass(2, &mut points, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32, z: f32) -> Mat {
        let mut m = IDENTITY;
        m[12] = x;
        m[13] = y;
        m[14] = z;
        m
    }

    #[test]
    fn names() {
        assert!(is_weapon("w_ar_adb_01_hi"));
        assert!(is_weapon("w_pi_duke_01"));
        assert!(is_weapon("W_SG_Kozlov_01_mid"));
        assert!(!is_weapon("w_ar_adb_01_barrel_01_hi"));
        assert!(!is_weapon("w_preset_handgun_large_01"));
        assert!(!is_weapon("wpn_proxy_thrown_bomb"));
        assert_eq!(part_slot("w_ar_adb_01_hi", "w_ar_adb_01_sight_r_02_hi").as_deref(), Some("sight_r"));
        assert_eq!(part_slot("w_ar_adb_01_hi", "w_ar_duke_01_barrel_01_hi"), None);
    }

    #[test]
    fn chain_of_parts() {
        let base = vec![("WAP_Receiver".to_string(), at(0.0, 0.0, 0.1))];
        let parts = vec![
            // listed before the barrel it mounts on
            ("muzzle".to_string(), vec![("AAP_Muzzle".to_string(), IDENTITY)]),
            ("barrel".to_string(), vec![("AAP_Barrel".to_string(), IDENTITY), ("WAP_Muzzle".to_string(), at(0.4, 0.0, 0.0))]),
            ("receiver".to_string(), vec![("AAP_Receiver".to_string(), IDENTITY), ("WAP_Barrel".to_string(), at(0.1, 0.0, 0.0)), ("WAP_PGrip".to_string(), at(-0.05, 0.0, -0.02))]),
            // no bones: by slot name
            ("pgrip".to_string(), vec![]),
            // nothing takes it
            ("reflexmount".to_string(), vec![("AAP_ReflexMount_01".to_string(), IDENTITY)]),
        ];
        let t = place(&base, &parts);
        let pos = |m: &Option<Mat>| m.map(|m| [m[12], m[13], m[14]]);
        assert_eq!(pos(&t[2]), Some([0.0, 0.0, 0.1]));
        assert_eq!(pos(&t[1]), Some([0.1, 0.0, 0.1]));
        assert_eq!(pos(&t[0]), Some([0.5, 0.0, 0.1]));
        assert_eq!(pos(&t[3]), Some([-0.05, 0.0, 0.08]));
        assert_eq!(t[4], None);
    }

    #[test]
    fn retail_attachment_aliases_mount_suppressors_optics_rails_grips_and_followers() {
        let base = vec![("WAP_Receiver".to_string(), at(0.0, 0.0, 0.0))];
        let parts = vec![
            // Boneless angledgrip listed BEFORE rail_bottom: must wait for rail_bottom's WAP_Rail_Adaptor_Bot_01!
            ("angledgrip".to_string(), vec![]),
            ("optic_holo".to_string(), vec![]),
            ("pi_suppressor".to_string(), vec![("AAP_Suppressor".to_string(), IDENTITY)]),
            ("rail_bottom".to_string(), vec![("AAP_Rail_Bottom_01".to_string(), IDENTITY), ("WAP_Rail_Adaptor_Bot_01".to_string(), at(0.0, 0.0, -0.02))]),
            ("follower".to_string(), vec![]),
            ("barrel".to_string(), vec![("AAP_Barrel".to_string(), IDENTITY), ("WAP_Muzzle".to_string(), at(0.5, 0.0, 0.0))]),
            ("dustcover".to_string(), vec![("AAP_DustCover".to_string(), IDENTITY), ("WAP_Rail_Optics".to_string(), at(0.05, 0.0, 0.08))]),
            ("handguard".to_string(), vec![("AAP_Handguard".to_string(), IDENTITY), ("WAP_Rail_Front_Bot".to_string(), at(0.25, 0.0, -0.03)), ("WAP_FrontGrip".to_string(), at(0.20, 0.0, -0.03))]),
            ("mag".to_string(), vec![("AAP_Mag".to_string(), IDENTITY), ("Wpn_LOC_Follower_01".to_string(), at(0.0, 0.0, -0.10))]),
            ("receiver".to_string(), vec![
                ("AAP_Receiver".to_string(), IDENTITY),
                ("WAP_Barrel".to_string(), at(0.1, 0.0, 0.0)),
                ("WAP_Dustcover".to_string(), at(0.0, 0.0, 0.02)),
                ("WAP_Handguard".to_string(), at(0.1, 0.0, 0.0)),
                ("WAP_Mag".to_string(), at(0.04, 0.0, -0.05)),
            ]),
        ];
        let t = place(&base, &parts);
        let pos = |m: &Option<Mat>| m.map(|m| [m[12], m[13], m[14]]);
        // angledgrip mounted on rail_bottom's WAP_Rail_Adaptor_Bot_01 (0.1+0.25, 0, -0.03-0.02) = (0.35, 0, -0.05)
        let ag = pos(&t[0]).unwrap();
        assert!((ag[0] - 0.35).abs() < 1e-5 && (ag[2] - -0.05).abs() < 1e-5, "angledgrip={ag:?}");
        // optic_holo mounted on dustcover's WAP_Rail_Optics (0.05, 0, 0.10)
        let op = pos(&t[1]).unwrap();
        assert!((op[0] - 0.05).abs() < 1e-5 && (op[2] - 0.10).abs() < 1e-5, "optic={op:?}");
        // suppressor mounted on barrel's WAP_Muzzle (0.6, 0, 0)
        let su = pos(&t[2]).unwrap();
        assert!((su[0] - 0.6).abs() < 1e-5, "suppressor={su:?}");
        // follower mounted on mag's Wpn_LOC_Follower_01 (0.04, 0, -0.15)
        let fl = pos(&t[4]).unwrap();
        assert!((fl[0] - 0.04).abs() < 1e-5 && (fl[2] - -0.15).abs() < 1e-5, "follower={fl:?}");
    }

    #[test]
    fn rigid_inverse() {
        // 90 degrees about Z, then a translation
        let m: Mat = [0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 2.0, 3.0, 1.0];
        let p = mul(&m, &inverse_rigid(&m));
        for (a, b) in p.iter().zip(IDENTITY.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn part_slot_any_handles_shared_and_cross_family() {
        assert_eq!(part_slot("w_ar_adb_01_hi", "w_ar_duke_01_barrel_01_hi"), None);
        assert_eq!(part_slot_any("w_ar_adb_01_hi", "w_ar_adb_01_sight_r_02_hi").as_deref(), Some("sight_r"));
        assert_eq!(part_slot_any("w_ar_adb_01_hi", "w_at_optic_dot_01_hi").as_deref(), Some("optic_dot"));
        assert_eq!(part_slot_any("w_sg_kozlov_01_hi", "w_ar_kozlov_01_stock_02_hi").as_deref(), Some("stock"));
    }

    #[test]
    fn condition_eval_all_five_structs() {
        use serde_json::json;
        let has_a = Condition::from_pso(&json!({"_struct": "38d9ad3a", "Mod": 0x1111_1111u64}));
        let has_b = Condition::from_pso(&json!({"_struct": "38d9ad3a", "Mod": 0x2222_2222u64}));
        let and_ab = Condition::from_pso(&json!({"_struct": "e6b9cf20", "Entries": [
            {"_struct": "38d9ad3a", "Mod": 0x1111_1111u64},
            {"_struct": "38d9ad3a", "Mod": 0x2222_2222u64},
        ]}));
        let or_ab = Condition::from_pso(&json!({"_struct": "fed5f24b", "Entries": [
            {"_struct": "38d9ad3a", "Mod": 0x1111_1111u64},
            {"_struct": "38d9ad3a", "Mod": 0x2222_2222u64},
        ]}));
        let not_a = Condition::from_pso(&json!({"_struct": "53eb52d6", "Condition": {"_struct": "38d9ad3a", "Mod": 0x1111_1111u64}}));
        let expr_ref = Condition::from_pso(&json!({"_struct": "f91df340", "Expression": 0x9999_0001u64}));
        let empty_and = Condition::from_pso(&json!({"_struct": "e6b9cf20", "Entries": []}));
        let empty_or = Condition::from_pso(&json!({"_struct": "fed5f24b", "Entries": []}));
        let always = Condition::from_pso(&Value::Null);

        let mut exprs = HashMap::new();
        exprs.insert(0x9999_0001, and_ab.clone());
        // Cyclic expression must terminate cleanly via recursion guard.
        exprs.insert(0x9999_0002, Condition::Expr(0x9999_0002));

        let fitted_none: HashSet<u32> = HashSet::new();
        let fitted_a: HashSet<u32> = [0x1111_1111].into_iter().collect();
        let fitted_ab: HashSet<u32> = [0x1111_1111, 0x2222_2222].into_iter().collect();

        assert!(always.eval(&fitted_none, &exprs));
        assert!(empty_and.eval(&fitted_none, &exprs));
        assert!(!empty_or.eval(&fitted_none, &exprs));
        assert!(!has_a.eval(&fitted_none, &exprs));
        assert!(has_a.eval(&fitted_a, &exprs));
        assert!(!has_b.eval(&fitted_a, &exprs));
        assert!(!and_ab.eval(&fitted_a, &exprs));
        assert!(and_ab.eval(&fitted_ab, &exprs));
        assert!(!or_ab.eval(&fitted_none, &exprs));
        assert!(or_ab.eval(&fitted_a, &exprs));
        assert!(not_a.eval(&fitted_none, &exprs));
        assert!(!not_a.eval(&fitted_a, &exprs));
        assert!(!expr_ref.eval(&fitted_a, &exprs));
        assert!(expr_ref.eval(&fitted_ab, &exprs));
        assert!(!Condition::Expr(0x9999_0002).eval(&fitted_ab, &exprs));
    }

    #[test]
    fn catalog_resolves_bundles_finishes_and_options() {
        use crate::classify::Kind;
        use serde_json::json;

        let h_root = joaat("w_ar_test_01");
        let h_b1 = joaat("w_ar_test_01_barrel_01");
        let h_b2 = joaat("w_ar_test_01_barrel_02");
        let h_s1 = joaat("w_ar_test_01_stock_01");
        let h_xstock = joaat("w_ar_other_01_stock_02");
        let h_optic = joaat("w_at_optic_dot_01");

        let slot_barrel = joaat("barrel");
        let slot_stock = joaat("stock");
        let slot_optic = joaat("optic");

        let mod_bundle_wrap = 0x1000_0001u32;
        let mod_long_barrel = 0x1000_0002u32;
        let mod_optic = 0x1000_0003u32;
        let mod_finish = 0x1000_0004u32;
        let bundle_id = 0x2000_0001u32;
        let variant_id = 0x3000_0001u32;
        let surf_preset = 0x4000_0001u32;
        let expr_optic = 0x5000_0001u32;

        let (f_model, f_set, f_elem, f_slot, f_var_slot, f_var_surf, f_feats, f_spec) = (
            field_name(0x873e_f899),
            field_name(0x20fa_4150),
            field_name(0xcac8_083d),
            field_name(0x5cce_ffc2),
            field_name(0xc763_edb4),
            field_name(0x14b0_64c2),
            field_name(0xc897_af02),
            field_name(0xba46_6b50),
        );

        let doc = json!({
            "objects": {
                "85492dc3": [
                    {"Name": 1u64, &f_model: h_root},
                    {"Name": 2u64, &f_model: h_b1},
                    {"Name": 3u64, &f_model: h_b2},
                    {"Name": 4u64, &f_model: h_s1},
                    {"Name": 5u64, &f_model: h_xstock},
                    {"Name": 6u64, &f_model: h_optic},
                ],
                "5ad6772f": [{
                    "Name": 0xaa00_0001u64,
                    "Expressions": [
                        {"key": expr_optic, "value": {"_struct": "38d9ad3a", "Mod": mod_optic}},
                    ],
                    "Entries": [
                        {&f_slot: ROOT_SLOT, "Options": [{&f_elem: 1u64, "Condition": null}]},
                        {&f_slot: slot_barrel, "Options": [
                            {&f_elem: 3u64, "Condition": {"_struct": "38d9ad3a", "Mod": mod_long_barrel}},
                            {&f_elem: 2u64, "Condition": null},
                        ]},
                        {&f_slot: slot_stock, "Options": [
                            {&f_elem: 5u64, "Condition": {"_struct": "38d9ad3a", "Mod": mod_long_barrel}},
                            {&f_elem: 4u64, "Condition": null},
                        ]},
                        {&f_slot: slot_optic, "Options": [
                            {&f_elem: 6u64, "Condition": {"_struct": "f91df340", "Expression": expr_optic}},
                        ]},
                    ],
                }],
                "454c2e3b": [{"Name": 0xbb00_0001u64, &f_set: 0xaa00_0001u64}],
                "bc92474a": [{"Name": 0xcc00_0001u64, &f_set: 0u64, "WeaponType": 0xbb00_0001u64}],
                "a5791c62": [
                    {"Name": mod_bundle_wrap, &f_feats: [bundle_id]},
                    {"Name": mod_finish, &f_feats: [variant_id]},
                ],
                "349a32ad": [{"Name": bundle_id, "Mods": [mod_long_barrel, mod_optic, mod_finish]}],
                "6724161c": [{"Name": variant_id, &f_var_slot: slot_barrel, &f_var_surf: surf_preset}],
                "8d690ccf": [
                    {"Name": 0xdd00_0001u64, &f_spec: 0xcc00_0001u64, "Mods": [], "8dcda3b5": {"WeatheringLevel": 0}, "ab58157d": 0u64},
                    {"Name": 0xdd00_0002u64, &f_spec: 0xcc00_0001u64, "Mods": [mod_bundle_wrap], "8dcda3b5": {"WeatheringLevel": 120}, "ab58157d": 0xee00_0001u64},
                ],
            }
        });

        let cat = WeaponCatalog::from_pso_jsons([&doc]);
        let fam = cat.family("w_ar_test_01_hi").expect("family resolved by root slot");
        assert_eq!(fam.builds.len(), 2);

        let b_default = &fam.builds[0];
        assert_eq!(b_default.preset, "dd000001");
        assert_eq!(b_default.pickup, None);
        assert_eq!(b_default.parts, vec![
            (format!("{slot_barrel:08x}"), format!("{h_b1:08x}"), None),
            (format!("{slot_stock:08x}"), format!("{h_s1:08x}"), None),
        ]);

        let b_bundled = &fam.builds[1];
        assert_eq!(b_bundled.preset, "dd000002");
        assert_eq!(b_bundled.weathering, 120);
        assert_eq!(b_bundled.pickup.as_deref(), Some("ee000001"));
        assert_eq!(b_bundled.parts, vec![
            (format!("{slot_barrel:08x}"), format!("{h_b2:08x}"), Some(format!("{surf_preset:08x}"))),
            (format!("{slot_stock:08x}"), format!("{h_xstock:08x}"), None),
            (format!("{slot_optic:08x}"), format!("{h_optic:08x}"), None),
        ]);

        let mk = |off: u64, name: &str| Entry {
            id: format!("data.rpf@{off:x}"),
            off,
            csize: 500,
            usize: 1000,
            streams: Vec::new(),
            kind: Kind::Resource,
            sub: String::new(),
            ext: String::new(),
            name: Some(name.to_string()),
            rtype: Some("dr".to_string()),
            members: Vec::new(),
        };
        let entries = vec![
            mk(1, "w_ar_test_01_barrel_01_hi"),
            mk(2, "w_ar_test_01_barrel_02_hi"),
            mk(3, "w_ar_test_01_stock_01_hi"),
            mk(4, "w_ar_other_01_stock_02_hi"),
            mk(5, "w_at_optic_dot_01_hi"),
        ];
        let opts = weapon_options_for(&entries, "w_ar_test_01_hi", Some(&cat));
        assert_eq!(opts.len(), 5);
        let xstock = opts.iter().find(|o| o.off == 4).expect("cross-family stock added");
        assert_eq!(xstock.group, "stock");
        assert!(!xstock.default);
        let optic = opts.iter().find(|o| o.off == 5).expect("shared w_at optic added");
        assert_eq!(optic.group, "optic");
        assert!(!optic.default);
    }

    #[test]
    #[ignore]
    fn retail_weapon_catalog_resolves_presets() {
        let Ok(game) = std::env::var("SIXNG_GAME") else { return };
        let Ok(work) = std::env::var("SIXNG_WORK") else { return };
        let ws = crate::export::Workspace::new(game, work);
        let pa = ws.resolve("packs").expect("packs.rpf");
        let pix = ws.load_index(&pa).expect("packs index");
        let tags = [0x8549_2dc3u32, 0x6724_161c, 0x5ad6_772f, 0x454c_2e3b, 0xbc92_474a, 0xa579_1c62, 0x8d69_0ccf, 0x349a_32ad].map(u32::to_le_bytes);
        let mut docs: Vec<Value> = Vec::new();
        for e in pix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso) {
            let Ok(b) = crate::scan::read_entry(&pa.path, e) else { continue };
            if b.windows(4).any(|w| tags.iter().any(|t| w == t)) {
                if let Some(p) = crate::pso::parse(&b) {
                    docs.push(p.to_json());
                }
            }
        }
        let cat = WeaponCatalog::from_pso_jsons(&docs);
        let total_builds: usize = cat.families.values().map(|f| f.builds.len()).sum();
        let finish_builds: usize = cat.families.values().flat_map(|f| &f.builds).filter(|b| b.parts.iter().any(|(_, _, fin)| fin.is_some())).count();
        assert!(cat.families.len() >= 55, "expected >= 55 modular weapon families, got {}", cat.families.len());
        assert!(total_builds >= 700, "expected >= 700 resolved presets, got {total_builds}");
        assert!(finish_builds >= 190, "expected >= 190 presets with finish overrides after 349a32ad bundle expansion, got {finish_builds}");
        let adb = cat.family("w_ar_adb_01_hi").expect("w_ar_adb_01 family");
        let b = adb.builds.iter().find(|b| b.preset == "145dbbfd").expect("preset 145dbbfd on w_ar_adb_01");
        assert_eq!(b.parts.len(), 13);
        assert!(b.parts.iter().any(|(_, _, fin)| fin.is_some()));
    }
}
