//! A whole vehicle as one GLB: its model with the parts of one of its
//! configurations fitted (`sixng vehicle`).
//!
//! What a configuration fits is in `vehicles.json` (`vehicles`): its part
//! names, the models of each part's elements with the bone they are
//! modelled around and the stock bones they replace, and the switches that
//! pick the stock alternatives of the fitted parts. The same rules as the
//! viewer's:
//!
//! - an element's model is found by its asset id (a vehicle pack's own
//!   parts) or by the hash of its name (library parts);
//! - a part goes to the bind pose of its bone and is skinned to it; an
//!   element whose bone the vehicle does not have is left out (a part lists
//!   a model per chassis length);
//! - a body behind the cab (slot `1c9dd6fe`: pickup bed, flatbed, box) is
//!   fitted first and brings bones other parts mount on;
//! - triangles of the vehicle on a bone a fitted element replaces are
//!   dropped;
//! - every piece takes the vehicle's part colours for the configuration,
//!   and the primary paint takes the configuration's colour.
//!
//! Wheels: the configuration's rim and tyre models on every wheel bone, at
//! the centre and radius of the wheel's collision disc, mirrored on the
//! right. Rim and tyre are scaled alike (to the tyre's radius), so the
//! rim's share of the wheel is the models' own, not the configuration's
//! `rim_ratio`. Brake discs and calipers are not fitted.

use crate::export::{ExportOptions, ExportedItem};
use crate::game::ArchiveInfo;
use crate::gltf::{Joint, NodeGroup, TriPrim};
use crate::meta7a::{asset_id, joaat};
use crate::scan::{ArchiveIndex, Entry};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

type Mat = [f32; 16];
const IDENTITY: Mat = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
/// The slot of the part that is always fitted; its elements are the stock
/// alternatives the switches choose from.
const SLOT_CHASSIS: &str = "d418625e";
/// Whether a material (named `..._<shader hash>`) is of a shared rim or
/// tyre model.
fn wheel_material(name: &str) -> bool {
    name.len() >= 8 && name.get(name.len() - 8..).is_some_and(|h| crate::material::is_wheel_rim_shader(h) || crate::material::is_tyre_shader(h))
}

/// Vehicle body paint finish preset for glTF/OBJ export (mirrors Model Viewer's
/// `FINISHES` selector).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintFinish {
    Metallic,
    Matte,
    Chrome,
    Gloss,
    Stored,
    Chameleon,
    Satin,
}

impl PaintFinish {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "metallic" | "metal" => Some(Self::Metallic),
            "1" | "matte" | "flat" => Some(Self::Matte),
            "2" | "chrome" => Some(Self::Chrome),
            "3" | "gloss" | "classic" => Some(Self::Gloss),
            "4" | "stored" | "as stored" | "stock" | "default" => Some(Self::Stored),
            "5" | "chameleon" | "iridescent" => Some(Self::Chameleon),
            "6" | "satin" | "semigloss" | "semi-gloss" => Some(Self::Satin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metallic => "metallic",
            Self::Matte => "matte",
            Self::Chrome => "chrome",
            Self::Gloss => "gloss",
            Self::Stored => "stored",
            Self::Chameleon => "chameleon",
            Self::Satin => "satin",
        }
    }
}

/// Optional per-export overrides on top of a vehicle configuration (e.g.
/// viewer-selected wheel rim/tyre model names, composited license plate,
/// retail window tint, paint finish/secondary/pearl, visual wear, or lit lamps).
#[derive(Clone, Copy, Debug, Default)]
pub struct VehicleExportOverrides<'a> {
    pub rim: Option<&'a str>,
    pub tyre: Option<&'a str>,
    pub plate: Option<&'a crate::vehplates::CompositedPlate>,
    pub plate_label: Option<&'a str>,
    pub window_tint: Option<[u8; 4]>,
    pub window_tint_label: Option<&'a str>,
    pub finish: Option<PaintFinish>,
    pub paint2: Option<[f32; 3]>,
    pub pearl: Option<[f32; 3]>,
    pub pearl_amount: Option<f32>,
    pub wear: Option<f32>,
    pub lamps: Option<&'a str>,
}

/// Resolve a `--config <name|N>` query against a vehicle's `configurations` array:
/// - 0-based numeric index (`0..len`),
/// - exact case-insensitive match on `display_name`, `name`, or `name_hash`,
/// - case-insensitive substring match on `display_name` or `name`.
pub fn resolve_config_index(vehicle: &Value, query: &str) -> Result<usize> {
    let cfgs = vehicle["configurations"].as_array().ok_or_else(|| anyhow!("vehicle has no configurations"))?;
    if cfgs.is_empty() {
        bail!("vehicle has no configurations");
    }
    let q = query.trim();
    if q.is_empty() {
        return Ok(0);
    }
    if let Ok(idx) = q.parse::<usize>() {
        if idx < cfgs.len() {
            return Ok(idx);
        }
        bail!("configuration {idx} out of range (0..{})", cfgs.len());
    }
    let ql = q.to_ascii_lowercase();
    let ql_hex = ql.strip_prefix("0x").unwrap_or(&ql);
    let field = |c: &Value, k: &str| c[k].as_str().map(|s| s.to_ascii_lowercase());
    // 1. Exact case-insensitive match on display_name, name, or name_hash
    if let Some(i) = cfgs.iter().position(|c| {
        field(c, "display_name").as_deref() == Some(ql.as_str())
            || field(c, "name").as_deref() == Some(ql.as_str())
            || field(c, "name_hash").as_deref() == Some(ql_hex)
    }) {
        return Ok(i);
    }
    // 2. Substring match on display_name first, then internal preset name
    if let Some(i) = cfgs.iter().position(|c| field(c, "display_name").is_some_and(|s| s.contains(&ql))) {
        return Ok(i);
    }
    if let Some(i) = cfgs.iter().position(|c| field(c, "name").is_some_and(|s| s.contains(&ql))) {
        return Ok(i);
    }
    let named: Vec<String> = cfgs
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            c["display_name"]
                .as_str()
                .or(c["name"].as_str())
                .map(|n| format!("{i}:{n}"))
        })
        .take(8)
        .collect();
    if named.is_empty() {
        bail!("no configuration matching '{q}' (valid indices: 0..{})", cfgs.len());
    }
    bail!("no configuration matching '{q}' (valid indices: 0..{}; named: {})", cfgs.len(), named.join(", "));
}

/// Retail GTA VI vehicle window tint presets (`ef71c095`) fallback table used
/// when the `vehplates` catalog is unavailable or queried by index/name.
pub const DEFAULT_WINDOW_TINTS: [(&str, [u8; 4]); 5] = [
    ("Stock / Clear", [255, 255, 255, 46]),
    ("Light Smoke", [0, 0, 0, 73]),
    ("Dark Smoke", [0, 0, 0, 150]),
    ("Limo", [0, 0, 0, 199]),
    ("Pure Black", [0, 0, 0, 255]),
];

/// Resolve a `--window-tint` query (numeric index `0..=4`, hex id, or
/// case-insensitive label substring like `"limo"` / `"dark smoke"`) against the
/// loaded `PlateCatalog`, falling back to [`DEFAULT_WINDOW_TINTS`].
pub fn resolve_window_tint(
    query: &str,
    catalog: Option<&crate::vehplates::PlateCatalog>,
) -> Option<(String, [u8; 4])> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let ql = q.to_ascii_lowercase();
    if let Some(cat) = catalog.filter(|c| !c.window_tints.is_empty()) {
        if let Ok(idx) = q.parse::<usize>() {
            if let Some(t) = cat.window_tints.get(idx) {
                return Some((t.label.clone(), t.rgba));
            }
        }
        if let Some(t) = cat
            .window_tints
            .iter()
            .find(|t| t.id_hex.eq_ignore_ascii_case(&ql) || t.label.to_ascii_lowercase().contains(&ql))
        {
            return Some((t.label.clone(), t.rgba));
        }
    }
    if let Ok(idx) = q.parse::<usize>() {
        if let Some((lbl, rgba)) = DEFAULT_WINDOW_TINTS.get(idx) {
            return Some(((*lbl).to_string(), *rgba));
        }
    }
    DEFAULT_WINDOW_TINTS
        .iter()
        .find(|(lbl, _)| lbl.to_ascii_lowercase().contains(&ql))
        .map(|(lbl, rgba)| ((*lbl).to_string(), *rgba))
}

fn is_vehicle_paint_material(m: &crate::gltf::Material) -> bool {
    if wheel_material(&m.name) {
        return false;
    }
    let suffix = m.name.len().checked_sub(8).and_then(|i| m.name.get(i..));
    matches!(
        suffix,
        Some(
            "4aa38282"
                | "476ac73a"
                | "4d2b05e7"
                | "697bdce1"
                | "3f30e16e"
                | "e0166a30"
                | "f25d4644"
                | "87493dca"
        )
    ) || m.extras.get("class").and_then(|v| v.as_str()) == Some("car_paint")
}

fn is_vehicle_lamp_material(m: &crate::gltf::Material) -> bool {
    let suffix = m.name.len().checked_sub(8).and_then(|i| m.name.get(i..));
    matches!(
        suffix,
        Some("29648098" | "5a693bbe" | "17f62112" | "03b27476" | "4f1964cc" | "389206d1" | "31212453" | "c53bc240" | "0e371966")
    ) || matches!(
        m.extras.get("class").and_then(|v| v.as_str()),
        Some("emissive")
    )
}

/// Apply user-chosen paint finish (metallic/matte/chrome/gloss/chameleon/satin),
/// secondary paint, pearlescent sheen, and visual wear to vehicle body paint
/// materials in glTF (and OBJ+MTL). Purely visual — zero mesh deformation.
fn apply_paint_finish_and_wear(
    materials: &mut [crate::gltf::Material],
    finish: Option<PaintFinish>,
    paint2: Option<[f32; 3]>,
    pearl: Option<[f32; 3]>,
    pearl_amount: Option<f32>,
    wear: Option<f32>,
) -> usize {
    let eff_finish = finish.filter(|f| *f != PaintFinish::Stored);
    let eff_pearl = pearl_amount.unwrap_or(0.0).clamp(0.0, 1.0);
    let eff_wear = wear.unwrap_or(0.0).clamp(0.0, 1.0);
    if eff_finish.is_none() && paint2.is_none() && (pearl.is_none() || eff_pearl <= 1e-4) && eff_wear <= 1e-4 {
        return 0;
    }
    let mut n = 0usize;
    for m in materials.iter_mut() {
        if !is_vehicle_paint_material(m) {
            continue;
        }
        let is_secondary = m.extras.get("paint_slot").and_then(|v| v.as_u64()) == Some(2)
            || m.name.to_ascii_lowercase().contains("paint2");
        if let Some(pbr) = m.gltf.get_mut("pbrMetallicRoughness").and_then(|v| v.as_object_mut()) {
            if is_secondary {
                if let Some(c2) = paint2 {
                    pbr.insert("baseColorFactor".into(), json!([c2[0], c2[1], c2[2], 1.0]));
                }
            }
            if let (Some(pr), true) = (pearl, eff_pearl > 1e-4) {
                if let Some(arr) = pbr.get("baseColorFactor").and_then(|v| v.as_array()) {
                    if arr.len() >= 3 {
                        let a = arr.get(3).and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
                        let k = eff_pearl * 0.16;
                        let blend = |i: usize| {
                            let base = arr[i].as_f64().unwrap_or(1.0) as f32;
                            (base * (1.0 - k) + pr[i] * k).clamp(0.0, 1.0)
                        };
                        pbr.insert("baseColorFactor".into(), json!([blend(0), blend(1), blend(2), a]));
                    }
                }
            }
            let (mut metal, mut rough, mut cc): (Option<f32>, Option<f32>, Option<(f32, f32)>) = match eff_finish {
                Some(PaintFinish::Metallic) => (Some(0.72), Some(0.22), Some((1.0, 0.06))),
                Some(PaintFinish::Matte) => (Some(0.0), Some(0.72), Some((0.0, 0.5))),
                Some(PaintFinish::Chrome) => (Some(1.0), Some(0.06), Some((0.0, 0.06))),
                Some(PaintFinish::Gloss) => (Some(0.0), Some(0.14), Some((1.0, 0.05))),
                Some(PaintFinish::Chameleon) => (Some(0.65), Some(0.18), Some((1.0, 0.06))),
                Some(PaintFinish::Satin) => (Some(0.28), Some(0.34), Some((0.35, 0.26))),
                Some(PaintFinish::Stored) | None => (None, None, None),
            };
            if eff_wear > 1e-4 {
                let cur_r = rough.unwrap_or_else(|| {
                    pbr.get("roughnessFactor").and_then(|v| v.as_f64()).unwrap_or(0.25) as f32
                });
                rough = Some((cur_r + (0.78 - cur_r).max(0.0) * (eff_wear * 0.55)).clamp(0.05, 0.95));
                if let Some((cf, cr)) = cc {
                    cc = Some(((cf * (1.0 - eff_wear * 0.65)).clamp(0.0, 1.0), (cr + eff_wear * 0.25).min(0.8)));
                }
                if let Some(mval) = metal {
                    metal = Some((mval * (1.0 - eff_wear * 0.35)).clamp(0.0, 1.0));
                }
            }
            if let Some(mv) = metal {
                pbr.insert("metallicFactor".into(), json!(mv));
            }
            if let Some(rv) = rough {
                pbr.insert("roughnessFactor".into(), json!(rv));
            }
            // Write KHR_materials_clearcoat / KHR_materials_iridescence / KHR_materials_specular
            if eff_finish.is_some() || (pearl.is_some() && eff_pearl > 1e-4) || eff_wear > 1e-4 {
                let exts = m
                    .gltf
                    .as_object_mut()
                    .map(|o| o.entry("extensions").or_insert_with(|| json!({})));
                if let Some(eo) = exts.and_then(|v| v.as_object_mut()) {
                    if let Some((cf, cr)) = cc {
                        if cf > 1e-4 {
                            eo.insert(
                                "KHR_materials_clearcoat".into(),
                                json!({ "clearcoatFactor": cf, "clearcoatRoughnessFactor": cr }),
                            );
                        } else {
                            eo.remove("KHR_materials_clearcoat");
                        }
                    } else if eff_wear > 1e-4 {
                        if let Some(cc_obj) = eo.get_mut("KHR_materials_clearcoat").and_then(|v| v.as_object_mut()) {
                            let cf = cc_obj.get("clearcoatFactor").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
                            cc_obj.insert("clearcoatFactor".into(), json!((cf * (1.0 - eff_wear * 0.65)).clamp(0.0, 1.0)));
                        }
                    }
                    if eff_finish == Some(PaintFinish::Chameleon) {
                        eo.insert(
                            "KHR_materials_iridescence".into(),
                            json!({
                                "iridescenceFactor": (1.0 - eff_wear * 0.5).clamp(0.2, 1.0),
                                "iridescenceIor": 1.35,
                                "iridescenceThicknessMinimum": 220.0,
                                "iridescenceThicknessMaximum": 620.0,
                            }),
                        );
                    } else if eff_finish.is_some() {
                        eo.remove("KHR_materials_iridescence");
                    }
                    if let (Some(pr), true) = (pearl, eff_pearl > 1e-4) {
                        eo.insert(
                            "KHR_materials_specular".into(),
                            json!({
                                "specularFactor": (0.5 + 0.5 * eff_pearl).clamp(0.0, 1.0),
                                "specularColorFactor": [pr[0], pr[1], pr[2]],
                            }),
                        );
                    }
                }
            }
        }
        if let Some(ex) = m.extras.as_object_mut() {
            if let Some(f) = eff_finish {
                ex.insert("paint_finish".into(), json!(f.as_str()));
            }
            if let Some(c2) = paint2 {
                ex.insert("paint_secondary".into(), json!(c2));
            }
            if let (Some(pr), true) = (pearl, eff_pearl > 1e-4) {
                ex.insert("paint_pearl".into(), json!({ "rgb": pr, "amount": eff_pearl }));
            }
            if eff_wear > 1e-4 {
                ex.insert("wear".into(), json!(eff_wear));
            }
        }
        n += 1;
    }
    n
}

/// Classify a vehicle lamp bone name into `(category, linear_rgb, emissive_strength)`.
/// Mirrors Model Viewer's retail lamp classifier (excluding housings/mounts).
fn classify_lamp_bone(name: &str) -> Option<(&'static str, [f32; 3], f32)> {
    let b = name.to_ascii_lowercase();
    if b.contains("case") || b.contains("housing") || b.contains("mount") || b.contains("base") || b.contains("bracket") {
        return None;
    }
    if b.starts_with("headlight") || b.contains("lowbeam") {
        return Some(("head", [1.0, 0.95, 0.85], 5.0));
    }
    if b.contains("highbeam") {
        return Some(("high", [1.0, 0.97, 0.90], 6.5));
    }
    if b.contains("drl") || b.contains("daytime") || b.contains("runninglight") || b.starts_with("extralight") {
        return Some(("day", [1.0, 0.98, 0.94], 3.5));
    }
    if b.contains("foglight") || b.contains("auxlight") {
        return Some(("fog", [1.0, 0.92, 0.72], 4.5));
    }
    if b.starts_with("taillight") {
        return Some(("tail", [1.0, 0.06, 0.03], 4.0));
    }
    if b.starts_with("brakelight") || b.starts_with("breaklight") || b.contains("highbrake") {
        return Some(("brake", [1.0, 0.04, 0.02], 6.0));
    }
    if b.contains("reverselight") {
        return Some(("reverse", [0.95, 0.97, 1.0], 4.0));
    }
    if b.contains("indicator") || b.contains("blinker") {
        let is_r = b.ends_with("_r") || b.contains("_rf") || b.contains("_rr") || b.contains("_r_");
        return Some((if is_r { "right" } else { "left" }, [1.0, 0.42, 0.02], 4.5));
    }
    if b.contains("dashglow") || b.contains("dials") || b.contains("interiorlight") || b.contains("bootlight") || b.contains("platelight") {
        return Some(("interior", [0.92, 0.96, 1.0], 2.5));
    }
    if b.contains("navlight") || b.contains("taxilight") || b.contains("neon") {
        let rgb = if b.contains("navlight") && (b.ends_with("_r") || b.contains("_r_")) {
            [0.05, 1.0, 0.12]
        } else if b.contains("navlight") && (b.ends_with("_l") || b.contains("_l_")) {
            [1.0, 0.06, 0.04]
        } else {
            [1.0, 0.85, 0.35]
        };
        return Some(("nav", rgb, 4.0));
    }
    if let Some(rest) = b.strip_prefix("siren") {
        let idx = rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(1);
        let rgb = if idx % 2 == 1 { [1.0, 0.05, 0.03] } else { [0.05, 0.25, 1.0] };
        return Some(("siren", rgb, 6.5));
    }
    None
}

/// Activate `emissiveFactor` + `KHR_materials_emissive_strength` on vehicle lamp
/// materials matching `lamps_spec` (comma-separated categories: `head`, `high`,
/// `day`, `fog`, `tail`, `brake`, `reverse`, `left`, `right`, `hazard`,
/// `interior`, `nav`, `siren`, or `all`/`on`).
fn apply_vehicle_lamps(
    groups: &mut [NodeGroup],
    materials: &mut Vec<crate::gltf::Material>,
    joints: &[Joint],
    lamps_spec: &str,
) -> usize {
    let tokens: HashSet<String> = lamps_spec
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() || tokens.contains("none") || tokens.contains("off") {
        return 0;
    }
    let all_on = tokens.contains("all") || tokens.contains("on");
    let hazard = tokens.contains("hazard");
    let cat_active = |cat: &str| -> bool {
        if all_on {
            return true;
        }
        if hazard && (cat == "left" || cat == "right") {
            return true;
        }
        match cat {
            "fog" => tokens.contains("fog") || tokens.contains("aux"),
            "interior" => tokens.contains("interior") || tokens.contains("dash"),
            "nav" => tokens.contains("nav") || tokens.contains("taxi") || tokens.contains("neon"),
            other => tokens.contains(other),
        }
    };

    let joint_lamp: Vec<Option<(&'static str, [f32; 3], f32)>> = joints
        .iter()
        .map(|j| classify_lamp_bone(&j.name).filter(|(c, _, _)| cat_active(c)))
        .collect();

    let mut cloned: HashMap<(usize, &'static str, u8), usize> = HashMap::new();
    let mut lit_prims = 0usize;
    for g in groups.iter_mut() {
        for p in g.prims.iter_mut() {
            let Some(mi) = p.material else { continue };
            if !materials.get(mi).is_some_and(is_vehicle_lamp_material) {
                continue;
            }
            // Pick the dominant skinned joint for this primitive.
            let dom_joint = p.joints.as_ref().and_then(|js| {
                let mut counts: HashMap<u16, usize> = HashMap::new();
                for v in js.iter().step_by((js.len() / 64).max(1)) {
                    *counts.entry(v[0]).or_default() += 1;
                }
                counts.into_iter().max_by_key(|&(_, c)| c).map(|(j, _)| j as usize)
            });
            let active = dom_joint.and_then(|j| joint_lamp.get(j).copied().flatten());
            let Some((cat, rgb, strength)) = active else { continue };
            let variant = if rgb[2] > rgb[0] { 1u8 } else { 0u8 };
            let new_mi = *cloned.entry((mi, cat, variant)).or_insert_with(|| {
                let mut mat = materials[mi].clone();
                mat.name = format!("{}_lit_{cat}", mat.name);
                if let Some(obj) = mat.gltf.as_object_mut() {
                    obj.insert("emissiveFactor".into(), json!([rgb[0], rgb[1], rgb[2]]));
                    let exts = obj.entry("extensions").or_insert_with(|| json!({}));
                    if let Some(eo) = exts.as_object_mut() {
                        eo.insert(
                            "KHR_materials_emissive_strength".into(),
                            json!({ "emissiveStrength": strength }),
                        );
                    }
                }
                if let Some(ex) = mat.extras.as_object_mut() {
                    ex.insert("lamp_active".into(), json!({ "category": cat, "strength": strength }));
                }
                let idx = materials.len();
                materials.push(mat);
                idx
            });
            p.material = Some(new_mi);
            lit_prims += 1;
        }
    }
    lit_prims
}

fn is_license_plate_material(m: &crate::gltf::Material) -> bool {
    m.name.len() >= 8 && m.name.get(m.name.len() - 8..) == Some("0b11a70e")
        || m.extras.get("shader").and_then(|v| v.as_str()) == Some("standard_vehicle_2lyr_licenseplate")
}

fn is_vehicle_window_material(m: &crate::gltf::Material) -> bool {
    let suffix = m.name.len().checked_sub(8).and_then(|i| m.name.get(i..));
    matches!(suffix, Some("fa9cc069" | "4917c9a9" | "886e660c" | "4dc0ac6a"))
        || m.extras
            .get("shader")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.starts_with("standard_vehicle_glass"))
}

/// Apply a retail GTA VI window tint (`ef71c095`) to every translucent
/// (`alphaMode == "BLEND"`) vehicle window glass material, updating
/// `baseColorFactor`, `KHR_materials_transmission` / `KHR_materials_ior`,
/// and `extras.window_tint` so both glTF path tracers and OBJ+MTL preserve
/// the chosen tint level.
fn apply_window_tint_materials(
    materials: &mut [crate::gltf::Material],
    rgba: [u8; 4],
    label: Option<&str>,
) -> usize {
    let srgb_to_lin = |b: u8| -> f32 {
        let v = b as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let alpha = (rgba[3] as f32 / 255.0).clamp(0.08, 0.96);
    let rgb = [srgb_to_lin(rgba[0]), srgb_to_lin(rgba[1]), srgb_to_lin(rgba[2])];
    // Tint darkness shifts glass base colour toward the tint swatch while
    // keeping clear stock glass near neutral white and matching optical transmission.
    let darken = ((alpha - 0.18) / 0.78).clamp(0.0, 1.0);
    let base = [
        rgb[0] * darken + (1.0 - darken) * (0.88 + 0.12 * rgb[0]),
        rgb[1] * darken + (1.0 - darken) * (0.92 + 0.08 * rgb[1]),
        rgb[2] * darken + (1.0 - darken) * (0.90 + 0.10 * rgb[2]),
        alpha,
    ];
    let transmission = (1.0 - alpha).clamp(0.03, 0.92);
    let mut n = 0usize;
    for m in materials.iter_mut() {
        if !is_vehicle_window_material(m) || m.gltf["alphaMode"].as_str() != Some("BLEND") {
            continue;
        }
        if let Some(pbr) = m.gltf.get_mut("pbrMetallicRoughness").and_then(|v| v.as_object_mut()) {
            pbr.insert("baseColorFactor".to_string(), json!(base));
            pbr.insert("metallicFactor".to_string(), json!(0.0));
            pbr.insert("roughnessFactor".to_string(), json!(0.05));
        }
        let exts = m
            .gltf
            .as_object_mut()
            .map(|o| o.entry("extensions").or_insert_with(|| json!({})));
        if let Some(eo) = exts.and_then(|v| v.as_object_mut()) {
            eo.insert(
                "KHR_materials_transmission".to_string(),
                json!({ "transmissionFactor": transmission }),
            );
            eo.insert("KHR_materials_ior".to_string(), json!({ "ior": 1.52 }));
        }
        if let Some(ex) = m.extras.as_object_mut() {
            ex.insert(
                "window_tint".to_string(),
                json!({ "label": label, "rgba": rgba }),
            );
        }
        n += 1;
    }
    n
}

/// Bind a composited retail license plate's albedo & embossed normal PNGs to
/// every `standard_vehicle_2lyr_licenseplate` material in `materials`, and clear
/// the charcoal part-palette `COLOR_0` tint on referencing primitives so exported
/// GLB/OBJ plates display at full sRGB brightness in external viewers.
fn apply_plate_materials(
    groups: &mut [NodeGroup],
    materials: &mut [crate::gltf::Material],
    plate: &crate::vehplates::CompositedPlate,
    dir: &Path,
) -> Result<usize> {
    let mut matched_idx = HashSet::new();
    let mut written = false;
    for (idx, m) in materials.iter_mut().enumerate() {
        if !is_license_plate_material(m) {
            continue;
        }
        if !written {
            crate::vehplates::write_plate_pngs(plate, &dir.join("textures"), "plate")?;
            written = true;
        }
        m.base_color_uri = Some("textures/plate_albedo.png".to_string());
        m.normal_uri = Some("textures/plate_normal.png".to_string());
        if let Some(pbr) = m.gltf.get_mut("pbrMetallicRoughness").and_then(|v| v.as_object_mut()) {
            pbr.insert("baseColorFactor".to_string(), json!([1.0, 1.0, 1.0, 1.0]));
            pbr.insert("metallicFactor".to_string(), json!(0.12));
            pbr.insert("roughnessFactor".to_string(), json!(0.28));
        }
        matched_idx.insert(idx);
    }
    if !matched_idx.is_empty() {
        for g in groups.iter_mut() {
            for p in g.prims.iter_mut() {
                if p.material.is_some_and(|mi| matched_idx.contains(&mi)) {
                    p.tint = None;
                }
            }
        }
    }
    Ok(matched_idx.len())
}

/// Normalize a model name to its lowercase stem without `_hi` / `_mid` LOD suffix.
pub fn strip_lod_stem(s: &str) -> String {
    let low = s.trim().to_ascii_lowercase();
    low.strip_suffix("_hi").or_else(|| low.strip_suffix("_mid")).unwrap_or(&low).to_string()
}
/// The slot of a body behind the cab.
const SLOT_BODY: &str = "1c9dd6fe";

fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut o = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            o[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    o
}

fn point(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
}

fn dir(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    let v: [f32; 3] = std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2]);
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { v }
}

/// Move a piece by `m` (a rotation, translation and scale; a mirror when
/// `flip`, which also turns the triangles round).
fn transform(prims: &mut [TriPrim], m: &Mat, flip: bool) {
    for p in prims {
        for v in &mut p.positions {
            *v = point(m, *v);
        }
        for n in p.normals.iter_mut().flatten() {
            *n = dir(m, *n);
        }
        for t in p.tangents.iter_mut().flatten() {
            let d = dir(m, [t[0], t[1], t[2]]);
            *t = [d[0], d[1], d[2], if flip { -t[3] } else { t[3] }];
        }
        if flip {
            for t in p.indices.chunks_exact_mut(3) {
                t.swap(1, 2);
            }
        }
    }
}

/// Skin a piece rigidly to one joint (or to none).
fn pin(prims: &mut [TriPrim], joint: Option<usize>) {
    for p in prims {
        let n = p.positions.len();
        p.joints = joint.map(|j| vec![[j as u16, 0, 0, 0]; n]);
        p.weights = joint.map(|_| vec![[255, 0, 0, 0]; n]);
        p.joints1 = None;
        p.weights1 = None;
    }
}

/// The brake slots, by joaat of their names: `brakediscs`,
/// `brakediscs_rear`, `calipers_front`, `calipers_rear`. A part in one of
/// them has one element that names a `brakedisc_*`, `drumbrake_*` or
/// `caliper_*` model (bone 0).
pub const BRAKE_SLOTS: [u32; 4] = [0x814a_6407, 0xee55_7cc2, 0x98b9_b49a, 0xc98d_bea6];

/// Brake models per axle, `[front, rear]`: (disc or drum, caliper), as
/// model names without `_hi`.
pub type AxleBrakes = [(Option<String>, Option<String>); 2];

/// The brakes of a configuration per axle. `named_*`: the disc (or drum)
/// and caliper its part list names by model; `slot_models`: the models of
/// its parts in the brake slots. A disc named by model and the slot
/// `brakediscs` are the front axle's (the two never come together); the
/// rear axle takes `brakediscs_rear`, else what the front has.
/// A caliper named by model is the vehicle's, a part in `calipers_front`
/// or `calipers_rear` is that axle's and goes before it: 1,900
/// configurations name a caliper and give the rear another one that way.
/// The front part is rarer (266) and is how a vehicle with rear drums gets
/// its front calipers without naming one; where it comes with a name (44,
/// in 28 another model) it is taken for the front, by that symmetry and
/// not confirmed in the game.
/// An axle with a drum gets no caliper, whatever names one: every caliper
/// model reaches outside both drum models (to radius 0.56 around a drum of
/// 0.50 or 0.52), so it would clamp around the drum. 41 configurations
/// name a caliper for a drum axle, 33 of them through a `calipers_rear`
/// part; that the game leaves it out there is not confirmed either.
pub fn brake_axles(named_disc: Option<&str>, named_caliper: Option<&str>, slot_models: &[(u32, String)]) -> AxleBrakes {
    let of = |slot: u32| slot_models.iter().find(|(s, _)| *s == slot).map(|(_, n)| n.clone());
    let front_disc = named_disc.map(str::to_string).or_else(|| of(BRAKE_SLOTS[0]));
    let named_caliper = named_caliper.map(str::to_string);
    let rear_disc = of(BRAKE_SLOTS[1]).or_else(|| front_disc.clone());
    let drum = |d: &Option<String>| d.as_deref().is_some_and(|d| d.starts_with("drumbrake_"));
    let front_part = of(BRAKE_SLOTS[2]);
    let front_caliper = if drum(&front_disc) { None } else { front_part.clone().or_else(|| named_caliper.clone()) };
    let rear_caliper = if drum(&rear_disc) { None } else { of(BRAKE_SLOTS[3]).or(named_caliper).or(front_part) };
    [(front_disc, front_caliper), (rear_disc, rear_caliper)]
}

/// The rim light slots, by joaat of their names: `lights_rims`,
/// `lights_rims_rear`. A part in one of them has one element (bone 0) that
/// names `caliper_rimlight` or `drumbrake_rimlight`: a ring of lights on
/// the brake, modelled around the same unit disc as the discs and calipers
/// (ring radius 0.607 for a disc of 0.5), the drum's one set further in.
pub const RIM_LIGHT_SLOTS: [u32; 2] = [0x439f_ddac, 0x2ba6_699f];

/// The rim light ring of a configuration per axle, `[front, rear]`, from
/// the models of its parts in the rim light slots. The rear axle takes
/// `lights_rims_rear`, else what the front has, as the brake discs do
/// (not confirmed for the rings).
pub fn rim_light_axles(slot_models: &[(u32, String)]) -> [Option<String>; 2] {
    let of = |slot: u32| slot_models.iter().find(|(s, _)| *s == slot).map(|(_, n)| n.clone());
    let front = of(RIM_LIGHT_SLOTS[0]);
    let rear = of(RIM_LIGHT_SLOTS[1]).or_else(|| front.clone());
    [front, rear]
}

fn hex32(v: &Value) -> Option<u32> {
    u32::from_str_radix(v.as_str()?, 16).ok()
}

/// The name of a configuration part: 8 hex digits, or a model name.
fn part_hash(p: &str) -> u32 {
    if p.len() == 8 && p.bytes().all(|b| b.is_ascii_hexdigit()) { u32::from_str_radix(p, 16).unwrap_or(0) } else { joaat(&p.to_ascii_lowercase()) }
}

/// What a switch shows with these keys set: the element of the option whose
/// key (and second key, where it has one) is set, options with a second key
/// first; else its default. None = nothing.
fn pick<'v>(s: &'v Value, keys: &HashSet<u32>) -> Option<&'v Value> {
    let set = |v: &Value| hex32(v).is_some_and(|k| keys.contains(&k));
    let hit = s["options"].as_array().into_iter().flatten().filter(|o| set(&o["key"]) && (o["also"].is_null() || set(&o["also"]))).max_by_key(|o| !o["also"].is_null());
    let e = match hit {
        Some(o) => &o["element"],
        None => &s["default"],
    };
    (!e.is_null()).then_some(e)
}

/// Sibling LOD entries for one vehicle/part model stem (`<stem>_hi`,
/// `<stem>_mid`, `<stem>`).
#[derive(Clone, Copy, Default)]
struct StemLods<'x> {
    hi: Option<&'x Entry>,
    mid: Option<&'x Entry>,
    low: Option<&'x Entry>,
}

impl<'x> StemLods<'x> {
    fn update(slot: &mut Option<&'x Entry>, e: &'x Entry) {
        if slot.map_or(true, |x| (e.usize, std::cmp::Reverse(e.off)) > (x.usize, std::cmp::Reverse(x.off))) {
            *slot = Some(e);
        }
    }

    /// Choose `(entry, internal_lod)` for a logical LOD level (0 = highest
    /// detail `_hi`, 1 = `_mid` LOD 0, 2 = `_mid` LOD 1, 3+ = base/low).
    fn pick(&self, lod: usize) -> Option<(&'x Entry, usize)> {
        if self.hi.is_none() && self.mid.is_none() {
            return self.low.map(|e| (e, lod));
        }
        match lod {
            0 => self.hi.map(|e| (e, 0)).or_else(|| self.mid.map(|e| (e, 0))).or_else(|| self.low.map(|e| (e, 0))),
            1 => self.mid.map(|e| (e, 0)).or_else(|| self.low.map(|e| (e, 0))).or_else(|| self.hi.map(|e| (e, 1))),
            2 => self.mid.map(|e| (e, 1)).or_else(|| self.low.map(|e| (e, 0))).or_else(|| self.hi.map(|e| (e, 2))),
            _ => self.low.map(|e| (e, 0)).or_else(|| self.mid.map(|e| (e, 1))).or_else(|| self.hi.map(|e| (e, lod))),
        }
    }

    /// Number of logical LOD tiers present for this stem (up to 4: hi + mid[0,1] + low).
    fn tier_count(&self) -> usize {
        (self.hi.is_some() as usize + if self.mid.is_some() { 2 } else { 0 } + self.low.is_some() as usize).max(1)
    }
}

/// Model stems (names without `_hi` / `_mid`) of an archive with their sibling
/// LOD copies.
fn stems_by_lod<'x>(ix: &'x ArchiveIndex) -> HashMap<String, StemLods<'x>> {
    let mut out: HashMap<String, StemLods<'x>> = HashMap::new();
    for e in ix.entries.iter().filter(|e| matches!(e.rtype.as_deref(), Some("ft") | Some("dr"))) {
        let Some(n) = e.name.as_deref() else { continue };
        let n = n.to_ascii_lowercase();
        if let Some(stem) = n.strip_suffix("_hi") {
            StemLods::update(&mut out.entry(stem.to_string()).or_default().hi, e);
        } else if let Some(stem) = n.strip_suffix("_mid") {
            StemLods::update(&mut out.entry(stem.to_string()).or_default().mid, e);
        } else {
            StemLods::update(&mut out.entry(n).or_default().low, e);
        }
    }
    out
}

/// Number of LOD tiers available for `model` in `ix` (typically 4 when `_hi`,
/// `_mid` and base exist).
pub fn vehicle_available_lods(ix: &ArchiveIndex, model: &str) -> usize {
    stems_by_lod(ix)
        .get(&model.to_ascii_lowercase())
        .map_or(1, StemLods::tier_count)
}

struct Piece {
    name: String,
    prims: Vec<TriPrim>,
    joints: Vec<Joint>,
    part_looks: Value,
    parts_materials: Vec<bool>,
    discs: Vec<crate::bounds::WheelDisc>,
    pivots: Vec<(String, [f32; 3])>,
    warnings: Vec<String>,
    id: String,
}

/// Key identifying a mod element within its owning part: `(asset_or_model, bone)`.
fn elem_key(e: &Value) -> (u64, u32) {
    let model = e["asset"]
        .as_str()
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .or_else(|| hex32(&e["model"]).map(u64::from))
        .unwrap_or(0);
    (model, hex32(&e["bone"]).unwrap_or(0))
}

/// Elements controlled by switches, grouped by owning part (`None` = chassis
/// switches, `Some(part_hash)` = switches owned by that mod part). Elements
/// listed here are mounted only when their switch selects them, not
/// unconditionally from the owning part's `elements` array.
fn switched_elements(switches: &[Value]) -> HashMap<Option<u32>, HashSet<(u64, u32)>> {
    let mut out: HashMap<Option<u32>, HashSet<(u64, u32)>> = HashMap::new();
    for s in switches {
        let owner = hex32(&s["part"]);
        let set = out.entry(owner).or_default();
        if s["default"].is_object() {
            set.insert(elem_key(&s["default"]));
        }
        for o in s["options"].as_array().into_iter().flatten() {
            if o["element"].is_object() {
                set.insert(elem_key(&o["element"]));
            }
        }
    }
    out
}

/// Register a fitted part's skeleton bones into `bind` (and inherit its
/// parent vehicle joint for skinning). A `body` (`truckbed`) overrides
/// chassis bones of the same name (a pickup bed's `bumper_r`, `boot`);
/// other parts only add bones not already present on the vehicle (e.g.
/// `fortune_mast2` on a boat mast so its frame/ladder sub-parts can mount).
fn propagate_part_bones(
    bind: &mut HashMap<u32, Mat>,
    joint_of: &mut HashMap<u32, usize>,
    part_xform: &Mat,
    parent_joint: Option<usize>,
    is_body: bool,
    part_joints: &[crate::gltf::Joint],
) {
    for j in part_joints {
        let h = joaat(&j.name.to_ascii_lowercase());
        let world = mul(part_xform, &j.bind);
        if is_body {
            bind.insert(h, world);
        } else {
            bind.entry(h).or_insert(world);
        }
        if let Some(pj) = parent_joint {
            joint_of.entry(h).or_insert(pj);
        }
    }
}

/// Export `vehicle` (a record of `vehicles.json`) with the parts of its
/// configuration `config` to `out` (a .glb path; textures go beside it).
/// `with` adds parts to the configuration's (a part in the same slot is
/// replaced), `without` takes parts off. `livery`: stickers to write as
/// decal meshes (`vehlivery`).
#[allow(clippy::too_many_arguments)]
pub fn export_vehicle<'x>(a: &ArchiveInfo, ix: &'x ArchiveIndex, vehicle: &Value, config: usize, with: &[u32], without: &[u32], wheels: bool, livery: &[crate::vehlivery::Decal], out: &Path, o: &ExportOptions) -> Result<Value> {
    export_vehicle_with(a, ix, vehicle, config, with, without, wheels, livery, &VehicleExportOverrides::default(), out, o)
}

/// Like [`export_vehicle`], with optional rim/tyre model overrides.
#[allow(clippy::too_many_arguments)]
pub fn export_vehicle_with<'x>(
    a: &ArchiveInfo,
    ix: &'x ArchiveIndex,
    vehicle: &Value,
    config: usize,
    with: &[u32],
    without: &[u32],
    wheels: bool,
    livery: &[crate::vehlivery::Decal],
    overrides: &VehicleExportOverrides<'_>,
    out: &Path,
    o: &ExportOptions,
) -> Result<Value> {
    let model = vehicle["model"].as_str().ok_or_else(|| anyhow!("the vehicle record has no model name"))?.to_ascii_lowercase();
    let configs = vehicle["configurations"].as_array().cloned().unwrap_or_default();
    let cfg = configs.get(config).ok_or_else(|| anyhow!("{model} has {} configurations; --config {config} is out of range", configs.len()))?;
    let dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
    std::fs::create_dir_all(&dir)?;
    let mut o = o.clone();
    o.out = dir.clone();
    // the configuration's colour is the primary paint unless overridden by `--paint`
    // (the stored colour is linear: its bytes are the paint as it is, and
    // `srgb_if_linear` in vehicles.json is how it looks on screen)
    let paint_override = o.paint.is_some();
    let paint = cfg["colour"]["argb"].as_str().filter(|c| c.len() == 8).and_then(|c| u32::from_str_radix(c, 16).ok()).map(|v| [(v >> 16) & 255, (v >> 8) & 255, v & 255].map(|c| c as f32 / 255.0));
    if o.paint.is_none() {
        o.paint = paint;
    }
    let paint = o.paint;

    let requested_lod = o.lod.resolve_levels(1)[0];
    let stems = stems_by_lod(ix);
    let by_asset: HashMap<u64, StemLods<'x>> = stems.iter().map(|(s, e)| (asset_id(s), *e)).collect();
    let by_hash: HashMap<u32, StemLods<'x>> = stems.iter().map(|(s, e)| (joaat(s), *e)).collect();
    let base_stem = stems.get(&model).copied().ok_or_else(|| anyhow!("no model named {model} in {}", a.id))?;
    let (base, base_ilod) = base_stem.pick(requested_lod).ok_or_else(|| anyhow!("no model named {model} in {}", a.id))?;
    let resolve = |e: &Value| -> Option<(&'x Entry, usize)> {
        let by_a = e["asset"].as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).and_then(|x| by_asset.get(&x));
        by_a.or_else(|| hex32(&e["model"]).and_then(|h| by_hash.get(&h))).and_then(|s| s.pick(requested_lod))
    };

    // the configuration's parts, and what they fit
    let mut part_names: Vec<String> = cfg["parts"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(|s| s.to_string())).collect();
    // the user's own choice of parts on top of the configuration's
    if !with.is_empty() || !without.is_empty() {
        let slot_of: HashMap<u32, &str> = vehicle["mods"].as_array().into_iter().flatten().filter_map(|m| Some((hex32(&m["name"])?, m["slot"].as_str()?))).collect();
        let taken: HashSet<&str> = with.iter().filter_map(|p| slot_of.get(p).copied()).filter(|s| *s != SLOT_CHASSIS).collect();
        part_names.retain(|p| {
            let h = part_hash(p);
            !without.contains(&h) && !with.contains(&h) && !slot_of.get(&h).is_some_and(|s| taken.contains(s))
        });
        part_names.extend(with.iter().map(|p| format!("{p:08x}")));
    }
    let fitted: HashSet<u32> = part_names.iter().map(|p| part_hash(p)).collect();
    let mods: HashMap<u32, &Value> = vehicle["mods"].as_array().into_iter().flatten().filter_map(|m| Some((hex32(&m["name"])?, m))).collect();
    let keys: HashSet<u32> = vehicle["part_keys"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(p, _)| u32::from_str_radix(p, 16).is_ok_and(|p| fitted.contains(&p)))
        .flat_map(|(_, k)| k.as_array().into_iter().flatten().filter_map(hex32))
        .collect();
    // (model, internal_lod, bone, stock bones replaced, body, what it is)
    let mut fit: Vec<(&'x Entry, usize, u32, Vec<u32>, bool, String)> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut add = |e: &Value, body: bool, what: String, fit: &mut Vec<(&'x Entry, usize, u32, Vec<u32>, bool, String)>| {
        let hides = e["hides"].as_array().into_iter().flatten().filter_map(hex32).collect();
        match resolve(e) {
            // brake discs, drums and calipers are modelled around a unit
            // disc for the wheels; they are not fitted
            Some((en, _)) if en.name.as_deref().is_some_and(|n| ["brakedisc_", "drumbrake_", "caliper_"].iter().any(|w| n.to_ascii_lowercase().starts_with(w))) => unresolved.push(format!("{what}: {} is a brake model; which wheels it goes on is not known, so it is not fitted", en.name.clone().unwrap_or_default())),
            Some((en, _)) if en.name.as_deref().is_some_and(|n| ["rim_", "tyre_"].iter().any(|w| n.to_ascii_lowercase().starts_with(w))) => {}
            Some((en, ilod)) if en.off != base.off => fit.push((en, ilod, hex32(&e["bone"]).unwrap_or(0), hides, body, what)),
            Some(_) => {}
            None => unresolved.push(format!("{what}: model {} not found", e["model"].as_str().unwrap_or("?"))),
        }
    };
    // Every part the vehicle has as a mod, by its name or its hash: a part
    // whose name is known (`rhode_outboard`) is a mod like an unnamed one.
    // Rims, tyres, brake discs and calipers are named by model and are not
    // mods; they go on the wheels, not on a bone. Elements controlled by a
    // switch owned by the same part (stock chassis alternatives, hideable
    // plates/bumpers) are left to the switch loop below; unswitched non-base
    // chassis elements (e.g. `fortune_ext_ceiling`, `coastguard_roof_frame`)
    // mount unconditionally.
    let sw_els = switched_elements(vehicle["switches"].as_array().map(|a| a.as_slice()).unwrap_or(&[]));
    for p in part_names.iter() {
        let ph = part_hash(p);
        let Some(m) = mods.get(&ph) else { continue };
        let slot = m["slot"].as_str().unwrap_or("");
        // (brake slots: fitted at the wheels, per axle)
        if hex32(&m["slot"]).is_some_and(|s| wheels && (BRAKE_SLOTS.contains(&s) || RIM_LIGHT_SLOTS.contains(&s))) {
            continue;
        }
        let owner = (slot != SLOT_CHASSIS).then_some(ph);
        let controlled = sw_els.get(&owner);
        for e in m["elements"].as_array().into_iter().flatten() {
            if controlled.is_some_and(|set| set.contains(&elem_key(e))) {
                continue;
            }
            add(e, slot == SLOT_BODY, format!("part {p}"), &mut fit);
        }
    }
    for s in vehicle["switches"].as_array().into_iter().flatten() {
        if !s["part"].is_null() && !hex32(&s["part"]).is_some_and(|p| fitted.contains(&p)) {
            continue;
        }
        if let Some(e) = pick(s, &keys) {
            add(e, false, format!("switch {}", s["name"].as_str().unwrap_or("?")), &mut fit);
        }
    }
    fit.sort_by_key(|f| !f.4);
    // A model two parts fit on the same bone goes on once (a pickup's rear
    // bumper is an element of its bed part and of the part in the rear
    // bumper slot). What the stock pieces lose is the sum of both.
    let mut repeated = 0;
    let mut once: HashSet<(u64, u32)> = HashSet::new();
    let hidden: HashSet<u32> = fit.iter().flat_map(|f| f.3.iter().copied()).collect();
    fit.retain(|f| {
        let new = once.insert((f.0.off, f.2));
        repeated += usize::from(!new);
        new
    });

    let build = |e: &Entry, want_lod: usize| -> Result<(Piece, Vec<crate::gltf::Material>)> {
        let mut item = ExportedItem { id: e.id.clone(), archive: a.id.clone(), kind: e.kind.name(), rtype: e.rtype.clone(), name: e.name.clone(), status: "ok".into(), files: vec![], error: None, warnings: vec![] };
        let r = crate::resource::Resource::load(&a.path, e)?;
        let info = crate::drawable::describe(&r);
        let mut b = crate::export::build_drawable(a, e, &r, &info, &dir, false, &o, &mut item);
        let (_, prims) = crate::export::pick_lod_prims(&mut b.lod_groups, want_lod);
        // rims and tyres (`c5cdbdd2`, the tyre shaders) carry part ids of the
        // vehicle they are on, like its own parts
        let parts_materials = b.materials.iter().map(|m| m.extras["classification"]["stand_in"] == "parts" || wheel_material(&m.name)).collect();
        let pivots = info.skeleton.iter().filter(|b| crate::export::is_wheel_mount(&b.name)).filter_map(|b| Some((b.name.clone(), b.pivot?))).collect();
        let discs = if info.skeleton.iter().any(|b| b.name.starts_with("wheel_")) { crate::bounds::wheel_discs(&r) } else { Vec::new() };
        Ok((Piece { name: e.name.clone().unwrap_or_else(|| e.id.clone()), prims, joints: std::mem::take(&mut b.joints), part_looks: b.part_looks.take(), parts_materials, discs, pivots, warnings: item.warnings, id: e.id.clone() }, b.materials))
    };

    // the vehicle itself
    let (mut piece, base_materials) = build(base, base_ilod)?;
    let joints = std::mem::take(&mut piece.joints);
    let mut joint_of: HashMap<u32, usize> = joints.iter().enumerate().map(|(i, j)| (joaat(&j.name.to_ascii_lowercase()), i)).collect();
    let mut bind: HashMap<u32, Mat> = joints.iter().map(|j| (joaat(&j.name.to_ascii_lowercase()), j.bind)).collect();
    // the look of this configuration: the colour of each part id
    let mut look: Option<Vec<[u8; 4]>> = cfg["parts_key"]
        .as_str()
        .and_then(|k| piece.part_looks["configs"][k].as_u64())
        .or(piece.part_looks["default"].as_u64())
        .and_then(|i| piece.part_looks["looks"][i as usize].as_str())
        .filter(|h| h.len() == 2048)
        .map(|h| (0..256).map(|i| std::array::from_fn(|k| u8::from_str_radix(&h[i * 8 + k * 2..i * 8 + k * 2 + 2], 16).unwrap_or(255))).collect());
    // the coat record (clear coat, flakes, film, sheen) of the configuration's body paint
    let paint_coat = cfg["parts_key"]
        .as_str()
        .and_then(|k| piece.part_looks["configs"][k].as_u64())
        .or(piece.part_looks["default"].as_u64())
        .and_then(|i| piece.part_looks["paint_coats"][i as usize].as_u64())
        .map_or(Value::Null, |c| piece.part_looks["coat_records"][c as usize].clone());
    // parts fitted on top of the configuration change the look (a body
    // kit's panels take the body paint)
    if let Some(l) = look.as_mut() {
        for (part, d) in piece.part_looks["part_patches"].as_object().into_iter().flatten() {
            if !u32::from_str_radix(part, 16).is_ok_and(|p| fitted.contains(&p)) {
                continue;
            }
            let rgba = d["rgba"].as_str().unwrap_or("");
            for (k, id) in d["ids"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).enumerate() {
                if let (Some(h), Some(e)) = (rgba.get(k * 8..k * 8 + 8), l.get_mut(id as usize)) {
                    *e = std::array::from_fn(|c| u8::from_str_radix(&h[c * 2..c * 2 + 2], 16).unwrap_or(255));
                }
            }
        }
    }
    let paint_bytes = paint.map(|p| p.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    let recolour = |prims: &mut [TriPrim], parts: &[bool]| {
        for p in prims.iter_mut().filter(|p| p.material.is_some_and(|m| parts.get(m).copied().unwrap_or(false))) {
            let Some(c) = &p.colors else { continue };
            let mut tint: Vec<[u8; 4]> = match (&look, &p.tint) {
                (Some(l), _) => c.iter().map(|c| l[c[3] as usize]).collect(),
                (None, Some(t)) => t.clone(),
                (None, None) => continue,
            };
            if let Some(pb) = paint_bytes {
                for t in tint.iter_mut().filter(|t| t[3] == 254) {
                    *t = [pb[0], pb[1], pb[2], 254];
                }
            }
            p.tint = Some(tint);
        }
    };

    // stock pieces the fitted elements replace (`hidden`)
    let gone: Vec<bool> = joints.iter().map(|j| hidden.contains(&joaat(&j.name.to_ascii_lowercase()))).collect();
    let mut dropped = 0;
    if gone.iter().any(|g| *g) {
        for p in &mut piece.prims {
            let Some(js) = &p.joints else { continue };
            let before = p.indices.len();
            p.indices = p.indices.chunks_exact(3).filter(|t| !t.iter().all(|&i| gone.get(js[i as usize][0] as usize).copied().unwrap_or(false))).flatten().copied().collect();
            dropped += (before - p.indices.len()) / 3;
        }
    }
    recolour(&mut piece.prims, &piece.parts_materials);

    let mut groups: Vec<NodeGroup> = Vec::new();
    let mut materials = Vec::new();
    let mut reports = Vec::new();
    let mut warnings: Vec<String> = piece.warnings.iter().map(|w| format!("{}: {w}", piece.name)).collect();
    // `mats`: the piece's materials, or where they already are (a wheel
    // model is placed several times with one set of materials)
    let push = |name: String, id: &str, what: &str, mut prims: Vec<TriPrim>, mats: std::result::Result<Vec<crate::gltf::Material>, usize>, groups: &mut Vec<NodeGroup>, materials: &mut Vec<crate::gltf::Material>, reports: &mut Vec<Value>| -> usize {
        let off = match &mats {
            Ok(_) => materials.len(),
            Err(at) => *at,
        };
        for p in &mut prims {
            p.material = p.material.map(|m| m + off);
            p.name = format!("{name}/{}", p.name);
        }
        reports.push(json!({"name": name, "id": id, "as": what, "vertices": prims.iter().map(|p| p.positions.len()).sum::<usize>(), "triangles": prims.iter().map(|p| p.indices.len() / 3).sum::<usize>()}));
        materials.extend(mats.into_iter().flatten().map(|mut m| {
            m.name = format!("{name}/{}", m.name);
            m
        }));
        groups.push(NodeGroup { name, prims });
        off
    };
    let (discs, pivots) = (std::mem::take(&mut piece.discs), std::mem::take(&mut piece.pivots));
    push(piece.name.clone(), &piece.id, "vehicle", std::mem::take(&mut piece.prims), Ok(base_materials), &mut groups, &mut materials, &mut reports);

    // Fixed-point multi-pass mounting so parts attached to bones introduced
    // by another fitted part (e.g. a pickup bed's rear bumper or a boat mast's
    // frame/ladder mounted on `fortune_mast2`) resolve regardless of mod order.
    let mut skipped: Vec<String> = Vec::new();
    let mut pending: Vec<usize> = (0..fit.len()).collect();
    for _ in 0..4 {
        let mut mounted_any = false;
        let mut next_pending = Vec::new();
        for idx in pending {
            let (e, ilod, bone, _, body, what) = &fit[idx];
            if *bone != 0 && !bind.contains_key(bone) && !body {
                next_pending.push(idx);
                continue;
            }
            let pn = e.name.clone().unwrap_or_else(|| e.id.clone());
            let (mut p, mats) = match build(e, *ilod) {
                Ok(x) => x,
                Err(err) => {
                    warnings.push(format!("{pn}: {err:#}"));
                    continue;
                }
            };
            let t = bind.get(bone).copied().unwrap_or(IDENTITY);
            let parent_joint = joint_of.get(bone).copied();
            propagate_part_bones(&mut bind, &mut joint_of, &t, parent_joint, *body, &p.joints);
            transform(&mut p.prims, &t, false);
            pin(&mut p.prims, parent_joint);
            recolour(&mut p.prims, &p.parts_materials);
            warnings.extend(p.warnings.iter().map(|w| format!("{pn}: {w}")));
            push(pn, &p.id, what, p.prims, Ok(mats), &mut groups, &mut materials, &mut reports);
            mounted_any = true;
        }
        pending = next_pending;
        if pending.is_empty() || !mounted_any {
            break;
        }
    }
    for idx in pending {
        let (e, _, bone, _, _, what) = &fit[idx];
        let pn = e.name.clone().unwrap_or_else(|| e.id.clone());
        skipped.push(format!("{pn} ({what}): the vehicle has no bone {bone:08x}"));
    }

    // What the configuration's parts change on the wheels (a widebody kit,
    // spacers): out from the centre line and wider, per axle (front, rear).
    let (mut fit_out, mut fit_wide) = ([0.0f32; 2], [0.0f32; 2]);
    for (p, fits) in vehicle["wheel_fits"].as_object().into_iter().flatten() {
        if !u32::from_str_radix(p, 16).is_ok_and(|p| fitted.contains(&p)) {
            continue;
        }
        for f in fits.as_array().into_iter().flatten() {
            let num = |k: &str| f[k].as_f64().unwrap_or(0.0) as f32;
            for axle in 0..2 {
                // the axle value is 0, 2 or 3 in the data: taken as front,
                // rear and both
                if matches!((f["axles"].as_u64().unwrap_or(9), axle), (0, 0) | (2, 1) | (3, _)) {
                    fit_out[axle] += num("offset") + num("spacing");
                    fit_wide[axle] += num("width");
                }
            }
        }
    }
    // wheels: rim and tyre on every wheel bone
    let mut wheel_report = Value::Null;
    // boats get no wheels, whatever bones they have (vehicle types 9 and 10)
    let boat = { let t = &vehicle["model_info"]["type"]; matches!(t.as_u64().or_else(|| t["tag"].as_u64()), Some(9) | Some(10)) };
    if boat {
        wheel_report = json!({"wheels": 0, "note": "a boat (vehicle type 9 or 10): no wheels are fitted"});
    }
    if wheels && !boat {
        let mut pick_wheel = |override_name: Option<&str>, prefix: &str| -> Option<(&Entry, usize)> {
            if let Some(ov) = override_name.map(strip_lod_stem).filter(|s| !s.is_empty()) {
                if let Some(e) = stems.get(&ov).and_then(|s| s.pick(requested_lod)) {
                    return Some(e);
                }
                warnings.push(format!("{ov}: wheel override model not found; using configuration default"));
            }
            part_names.iter().find(|p| p.starts_with(prefix)).and_then(|p| stems.get(&p.to_ascii_lowercase())?.pick(requested_lod))
        };
        let models: Vec<(&Entry, usize)> = [pick_wheel(overrides.rim, "rim_"), pick_wheel(overrides.tyre, "tyre_")].into_iter().flatten().collect();
        let mut placed = 0;
        let mut built: Vec<(Piece, std::result::Result<Vec<crate::gltf::Material>, usize>, f32)> = Vec::new();
        for &(e, ilod) in &models {
            match build(e, ilod) {
                Ok((p, mut mats)) => {
                    // the vertices bring the colour: no stand-in colour on top
                    if look.is_some() {
                        for m in mats.iter_mut().filter(|m| wheel_material(&m.name)) {
                            m.gltf["pbrMetallicRoughness"]["baseColorFactor"] = json!([1.0, 1.0, 1.0, 1.0]);
                        }
                    }
                    // the radius of the model about its axle (x)
                    let rad = p.prims.iter().flat_map(|p| p.positions.iter()).map(|v| v[1].abs().max(v[2].abs())).fold(0.0f32, f32::max);
                    built.push((p, Ok(mats), rad));
                }
                Err(err) => warnings.push(format!("{}: {err:#}", e.name.clone().unwrap_or_default())),
            }
        }
        // both scaled by the tyre's radius (the largest model radius)
        let unit = built.iter().map(|b| b.2).fold(0.0f32, f32::max);
        // The configuration's rim size (rim radius / tyre radius): all bones
        // of a wheel model sit on the hub, so the rim and the tyre's bead
        // are scaled about the axle and the tread (`tread_profile` bones)
        // keeps the tyre's radius.
        let rim_r = built.iter().map(|b| b.2).fold(f32::MAX, f32::min);
        let ratio = cfg["rim_ratio"].as_f64().unwrap_or(0.0) as f32;
        let rim_factor = if built.len() >= 2 && ratio > 0.0 && rim_r > 0.0 && unit > rim_r { (ratio * unit / rim_r).clamp(0.5, 0.97 * unit / rim_r) } else { 1.0 };
        if rim_factor != 1.0 {
            for (p, _, _) in built.iter_mut() {
                let tread: Vec<bool> = p.joints.iter().map(|j| j.name.to_ascii_lowercase().contains("tread_profile")).collect();
                for prim in &mut p.prims {
                    for i in 0..prim.positions.len() {
                        let wt: f32 = match (&prim.joints, &prim.weights) {
                            (Some(j), Some(w)) => (0..4).filter(|&q| tread.get(j[i][q] as usize).copied().unwrap_or(false)).map(|q| w[i][q] as f32 / 255.0).sum(),
                            _ => 0.0,
                        };
                        let f = rim_factor * (1.0 - wt) + wt;
                        prim.positions[i][1] *= f;
                        prim.positions[i][2] *= f;
                    }
                }
            }
        }
        // Brake discs (or drums) and calipers: modelled around a disc of
        // radius 0.5, scaled to the wheel's stored brake disc (the largest
        // of the clearly smaller collision discs on its axle line).
        // Per axle a disc (or drum) and a caliper: named by model in the
        // part list, or the model of a part in a brake slot (`brake_axles`).
        let part = |prefix: &str| part_names.iter().find(|p| p.starts_with(prefix)).map(|p| p.to_ascii_lowercase());
        let slot_models: Vec<(u32, String)> = part_names
            .iter()
            .filter_map(|p| mods.get(&part_hash(p)))
            .filter_map(|m| {
                let slot = hex32(&m["slot"]).filter(|s| BRAKE_SLOTS.contains(s) || RIM_LIGHT_SLOTS.contains(s))?;
                let n = m["elements"].as_array()?.iter().find_map(|e| resolve(e))?.0.name.clone()?.to_ascii_lowercase();
                let stem = n.strip_suffix("_hi").or_else(|| n.strip_suffix("_mid")).unwrap_or(&n);
                Some((slot, stem.to_string()))
            })
            .collect();
        let axle_brakes = brake_axles(part("brakedisc_").or_else(|| part("drumbrake_")).as_deref(), part("caliper_").as_deref(), &slot_models);
        // the rim light rings go on the brakes the same way
        let rim_lights = rim_light_axles(&slot_models);
        // each distinct model once, with the axles it is on
        let mut brake_models: Vec<((&Entry, usize), [bool; 2])> = Vec::new();
        for (axle, n) in axle_brakes.iter().enumerate().flat_map(|(i, a)| [(i, &a.0), (i, &a.1)]).chain(rim_lights.iter().enumerate()) {
            let Some(e) = n.as_ref().and_then(|n| stems.get(n)?.pick(requested_lod)) else { continue };
            match brake_models.iter_mut().find(|b| b.0.0.off == e.0.off && b.0.1 == e.1) {
                Some(b) => b.1[axle] = true,
                None => brake_models.push((e, std::array::from_fn(|i| i == axle))),
            }
        }
        let mut brakes: Vec<(Piece, std::result::Result<Vec<crate::gltf::Material>, usize>, [bool; 2])> = Vec::new();
        for &((e, ilod), on) in &brake_models {
            match build(e, ilod) {
                Ok((p, mats)) => brakes.push((p, Ok(mats), on)),
                Err(err) => warnings.push(format!("{}: {err:#}", e.name.clone().unwrap_or_default())),
            }
        }
        let mut braked = 0;
        for (bone, pivot) in &pivots {
            // the wheel's collision disc: the largest on this axle line
            let near: Vec<&crate::bounds::WheelDisc> = discs.iter().filter(|d| (d.centre[0] - pivot[0]).abs() < 0.15 && (d.centre[1] - pivot[1]).abs() < 0.03 && (d.centre[2] - pivot[2]).abs() < 0.03).collect();
            let Some(d) = near.iter().max_by(|a, b| a.radius.total_cmp(&b.radius)) else {
                skipped.push(format!("wheel on {bone}: no collision disc"));
                continue;
            };
            if unit <= 0.0 {
                continue;
            }
            let s = d.radius / unit;
            let right = d.centre[0] > 0.0;
            // wheel_lr, wheel_rr, wheel_lr_inr ...: the second letter is the axle
            let axle = (bone.to_ascii_lowercase().strip_prefix("wheel_").and_then(|b| b.chars().nth(1)) == Some('r')) as usize;
            let x = d.centre[0] + fit_out[axle].copysign(d.centre[0]);
            // a wider tyre: the wheel stretched along its axle
            let sx = if d.half_width > 0.0 { s * (d.half_width + fit_wide[axle] / 2.0) / d.half_width } else { s };
            let m: Mat = [if right { -sx } else { sx }, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, s, 0.0, x, d.centre[1], d.centre[2], 1.0];
            for (p, mats, _) in built.iter_mut() {
                let mut prims = p.prims.clone();
                transform(&mut prims, &m, right);
                pin(&mut prims, joint_of.get(&joaat(&bone.to_ascii_lowercase())).copied());
                recolour(&mut prims, &p.parts_materials);
                let at = push(format!("{}@{bone}", p.name), &p.id, "wheel", prims, std::mem::replace(mats, Err(0)), &mut groups, &mut materials, &mut reports);
                *mats = Err(at);
            }
            if let Some(b) = near.iter().filter(|x| x.radius < 0.75 * d.radius).max_by(|a, b| a.radius.total_cmp(&b.radius)) {
                let sb = b.radius / 0.5;
                let bx = b.centre[0] + fit_out[axle].copysign(b.centre[0]);
                let mb: Mat = [if right { -sb } else { sb }, 0.0, 0.0, 0.0, 0.0, sb, 0.0, 0.0, 0.0, 0.0, sb, 0.0, bx, b.centre[1], b.centre[2], 1.0];
                for (p, mats, _) in brakes.iter_mut().filter(|b| b.2[axle]) {
                    let mut prims = p.prims.clone();
                    transform(&mut prims, &mb, right);
                    pin(&mut prims, joint_of.get(&joaat(&bone.to_ascii_lowercase())).copied());
                    recolour(&mut prims, &p.parts_materials);
                    let at = push(format!("{}@{bone}", p.name), &p.id, "brake", prims, std::mem::replace(mats, Err(0)), &mut groups, &mut materials, &mut reports);
                    *mats = Err(at);
                }
                braked += 1;
            }
            placed += 1;
        }
        wheel_report = json!({"moved_out": fit_out, "widened": fit_wide, "models": models.iter().map(|(e, _)| e.name.clone()).collect::<Vec<_>>(), "wheels": placed, "rim_ratio": ratio, "rim_factor": rim_factor, "brake_models": brake_models.iter().map(|b| b.0.0.name.clone()).collect::<Vec<_>>(), "brakes_by_axle": {"front": {"disc": axle_brakes[0].0, "caliper": axle_brakes[0].1}, "rear": {"disc": axle_brakes[1].0, "caliper": axle_brakes[1].1}}, "wheels_with_brakes": braked, "note": "the wheel is scaled to the collision disc's radius; rim and bead are scaled about the axle by rim_factor so that the rim has the configuration's rim_ratio of the tyre's radius (1 = the models' own share). Brakes are scaled to the wheel's stored brake disc."});
    }
    if groups.iter().all(|g| g.prims.is_empty()) {
        bail!("nothing to export for {model}");
    }
    let stickers = crate::vehlivery::add(&mut groups, &mut materials, livery);
    if let Some(sink) = crate::rawtex::current() {
        for (i, d) in livery.iter().enumerate() {
            let src = dir.join(&d.uri);
            if src.is_file() {
                let fname = src
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| format!("sticker_{i}.png"));
                let _ = sink.copy_png(
                    "livery",
                    &fname,
                    &src,
                    None,
                    None,
                    crate::rawtex::RawTexMeta {
                        part: (!d.model.is_empty()).then(|| d.model.clone()),
                        material: Some(d.name.clone()),
                        slot: Some("livery_decal".into()),
                        hash: None,
                        note: Some("unbaked livery sticker".into()),
                    },
                );
            }
        }
    }
    let plate_materials = match overrides.plate {
        Some(plate) => apply_plate_materials(&mut groups, &mut materials, plate, &dir)?,
        None => 0,
    };
    let tint_materials = match overrides.window_tint {
        Some(rgba) => apply_window_tint_materials(&mut materials, rgba, overrides.window_tint_label),
        None => 0,
    };
    let finish_materials = apply_paint_finish_and_wear(
        &mut materials,
        overrides.finish,
        overrides.paint2,
        overrides.pearl,
        overrides.pearl_amount,
        overrides.wear,
    );
    let lamp_prims = match overrides.lamps {
        Some(spec) => apply_vehicle_lamps(&mut groups, &mut materials, &joints, spec),
        None => 0,
    };
    let out_is_obj = out.extension().and_then(|s| s.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("obj"));
    let write_obj = out_is_obj || o.obj;
    let glb_len = if !out_is_obj {
        let extras = json!({
            "vehicle": model, "lod": requested_lod, "configuration": config,
            "display_name": cfg["display_name"], "preset_name": cfg["name"],
            "parts_key": cfg["parts_key"],
            "colour": cfg["colour"], "paint_coat": paint_coat,
            "paint_finish": overrides.finish.map(PaintFinish::as_str),
            "paint_secondary": overrides.paint2,
            "paint_pearl": overrides.pearl.map(|rgb| json!({"rgb": rgb, "amount": overrides.pearl_amount.unwrap_or(0.0)})),
            "wear": overrides.wear,
            "lamps": overrides.lamps,
            "coordinate_system": crate::export::COORDS,
        });
        let glb = crate::gltf::mesh_glb_with(&model, &groups, &materials, &joints, extras, &crate::gltf::GlbOptions { animations: &[], trs_joints: true, skinned_meshes_at_root: true, ..Default::default() });
        crate::atomic::write(out, &glb)?;
        Some(glb.len())
    } else {
        None
    };
    let (obj_written, mtl_written) = if write_obj {
        let obj_path = if out_is_obj { out.to_path_buf() } else { out.with_extension("obj") };
        let (op, mp) = crate::obj::write_obj_mtl(&obj_path, &model, &groups, &materials)?;
        (Some(op), Some(mp))
    } else {
        (None, None)
    };
    let mut rep = json!({
        "glb": (!out_is_obj).then_some(out), "bytes": glb_len.unwrap_or(0), "vehicle": model, "lod": requested_lod, "available_lods": base_stem.tier_count(), "configuration": config, "configurations": configs.len(),
        "display_name": cfg["display_name"], "preset_name": cfg["name"],
        "pieces": reports, "joints": joints.len(), "stock_triangles_replaced": dropped,
        "part_colours": if look.is_some() { "the configuration's" } else { "as exported (the vehicle has no part colours per configuration)" },
        "paint": paint, "paint_override": paint_override, "paint_coat": paint_coat,
        "paint_finish": overrides.finish.map(|f| json!({"finish": f.as_str(), "materials": finish_materials})),
        "paint_secondary": overrides.paint2,
        "wear": overrides.wear,
        "lamps": overrides.lamps.map(|s| json!({"spec": s, "primitives": lamp_prims})),
        "wheels": wheel_report, "repeated_elements_skipped": repeated, "not_fitted": skipped, "left_out": unresolved, "warnings": warnings,
        "livery": if livery.is_empty() { Value::Null } else { json!({"stickers": stickers, "note": "each sticker is a mesh of its own, cut out of the faces under it and lifted off them (0.8 mm, 0.2 mm more per sticker), with the picture as a blended material"}) },
        "plate": overrides.plate.map(|p| json!({"label": overrides.plate_label, "text": p.text, "materials": plate_materials})),
        "window_tint": overrides.window_tint.map(|rgba| json!({"label": overrides.window_tint_label, "rgba": rgba, "materials": tint_materials})),
    });
    if let (Some(op), Some(mp)) = (obj_written, mtl_written) {
        rep["obj"] = json!(op);
        rep["mtl"] = json!(mp);
    }
    Ok(rep)
}

/// The parts of a vehicle that have models, for `sixng vehicle
/// --list-parts`: part name, slot, whether it is a library part, how many
/// of the vehicle's configurations name it and its models.
pub fn list_parts(ix: &ArchiveIndex, vehicle: &Value) -> Value {
    let stems = stems_by_lod(ix);
    let by_asset: HashMap<u64, &String> = stems.keys().map(|s| (asset_id(s), s)).collect();
    let by_hash: HashMap<u32, &String> = stems.keys().map(|s| (joaat(s), s)).collect();
    let mut used: HashMap<u32, usize> = HashMap::new();
    for c in vehicle["configurations"].as_array().into_iter().flatten() {
        for p in c["parts"].as_array().into_iter().flatten().filter_map(|p| p.as_str()) {
            *used.entry(part_hash(p)).or_default() += 1;
        }
    }
    let mut out: Vec<Value> = vehicle["mods"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let models: Vec<Value> = m["elements"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    let by_a = e["asset"].as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).and_then(|x| by_asset.get(&x));
                    by_a.or_else(|| hex32(&e["model"]).and_then(|h| by_hash.get(&h))).map_or(Value::Null, |s| json!(s))
                })
                .collect();
            json!({"part": m["name"], "slot": m["slot"], "slot_name": hex32(&m["slot"]).and_then(crate::vehicles::mod_slot_name), "shared": m["shared"] == true, "configurations": hex32(&m["name"]).and_then(|h| used.get(&h)).copied().unwrap_or(0), "models": models})
        })
        .collect();
    out.sort_by(|a, b| a["slot"].as_str().cmp(&b["slot"].as_str()).then(a["part"].as_str().cmp(&b["part"].as_str())));
    json!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_pick() {
        let s = json!({"default": {"model": "d"}, "options": [
            {"key": "00000001", "also": null, "element": {"model": "a"}},
            {"key": "00000001", "also": "00000002", "element": {"model": "b"}},
            {"key": "00000003", "also": null, "element": null},
        ]});
        let keys = |k: &[u32]| k.iter().copied().collect::<HashSet<u32>>();
        assert_eq!(pick(&s, &keys(&[])).unwrap()["model"], "d");
        assert_eq!(pick(&s, &keys(&[1])).unwrap()["model"], "a");
        assert_eq!(pick(&s, &keys(&[1, 2])).unwrap()["model"], "b");
        assert!(pick(&s, &keys(&[3])).is_none());
    }

    #[test]
    fn switched_elements_groups_by_owner() {
        let switches = vec![
            json!({
                "part": null,
                "default": {"asset": "0000000000000001", "model": "00000001", "bone": "d418625e"},
                "options": [
                    {"key": "11111111", "element": {"asset": "0000000000000002", "model": "00000002", "bone": "d418625e"}},
                    {"key": "22222222", "element": null},
                ],
            }),
            json!({
                "part": "ffff1dfa",
                "default": null,
                "options": [
                    {"key": "e774e8ba", "element": {"asset": "00000000793db308", "model": "793db308", "bone": "8d48fd33"}},
                ],
            }),
        ];
        let map = switched_elements(&switches);
        // Chassis switches control elements 1 & 2, leaving unswitched chassis sub-parts (e.g. 3) free to mount.
        let ch = &map[&None];
        assert!(ch.contains(&(1, 0xd418_625e)));
        assert!(ch.contains(&(2, 0xd418_625e)));
        assert!(!ch.contains(&(3, 0xd418_625e)));
        // Non-chassis switch controls only its own part's element, not another part that mounts the same model.
        let bed = &map[&Some(0xffff_1dfa)];
        assert!(bed.contains(&(0x793d_b308, 0x8d48_fd33)));
        assert!(!map.contains_key(&Some(0x28ab_a80a)));
    }

    #[test]
    fn brakes_per_axle() {
        let s = |x: &str| Some(x.to_string());
        // named front disc and caliper, a smaller rear caliper part
        let b = brake_axles(Some("brakedisc_std_001"), Some("caliper_4pot_001"), &[(BRAKE_SLOTS[3], "caliper_2pot_001".into())]);
        assert_eq!(b, [(s("brakedisc_std_001"), s("caliper_4pot_001")), (s("brakedisc_std_001"), s("caliper_2pot_001"))]);
        // drums all round: no caliper anywhere
        let b = brake_axles(None, None, &[(BRAKE_SLOTS[0], "drumbrake_001".into()), (BRAKE_SLOTS[1], "drumbrake_001".into())]);
        assert_eq!(b, [(s("drumbrake_001"), None), (s("drumbrake_001"), None)]);
        // front discs with a caliper part, rear drums: the rear gets no caliper
        let b = brake_axles(Some("brakedisc_std_001"), None, &[(BRAKE_SLOTS[2], "caliper_2pot_001".into()), (BRAKE_SLOTS[1], "drumbrake_002".into())]);
        assert_eq!(b, [(s("brakedisc_std_001"), s("caliper_2pot_001")), (s("drumbrake_002"), None)]);
        // a drum axle gets no caliper, also when a part or a name gives one
        let b = brake_axles(Some("brakedisc_std_001"), Some("caliper_4pot_001"), &[(BRAKE_SLOTS[1], "drumbrake_001".into()), (BRAKE_SLOTS[3], "caliper_1pot_stock".into())]);
        assert_eq!(b, [(s("brakedisc_std_001"), s("caliper_4pot_001")), (s("drumbrake_001"), None)]);
        let b = brake_axles(None, Some("caliper_4pot_001"), &[(BRAKE_SLOTS[0], "drumbrake_001".into()), (BRAKE_SLOTS[1], "brakedisc_std_001".into())]);
        assert_eq!(b, [(s("drumbrake_001"), None), (s("brakedisc_std_001"), s("caliper_4pot_001"))]);
        // front drums with a front caliper part, rear discs: the part's caliper goes to the rear
        let b = brake_axles(None, None, &[(BRAKE_SLOTS[0], "drumbrake_001".into()), (BRAKE_SLOTS[2], "caliper_2pot_001".into()), (BRAKE_SLOTS[1], "brakedisc_std_001".into())]);
        assert_eq!(b, [(s("drumbrake_001"), None), (s("brakedisc_std_001"), s("caliper_2pot_001"))]);
        // a named caliper and a front caliper part: the part is the front's
        let b = brake_axles(Some("brakedisc_std_001"), Some("caliper_1pot_stock"), &[(BRAKE_SLOTS[2], "caliper_2pot_001".into()), (BRAKE_SLOTS[1], "drumbrake_002".into())]);
        assert_eq!(b, [(s("brakedisc_std_001"), s("caliper_2pot_001")), (s("drumbrake_002"), None)]);
        // ... and with rear discs and no rear part the rear keeps the named one
        let b = brake_axles(Some("brakedisc_std_001"), Some("caliper_1pot_stock"), &[(BRAKE_SLOTS[2], "caliper_2pot_001".into())]);
        assert_eq!(b, [(s("brakedisc_std_001"), s("caliper_2pot_001")), (s("brakedisc_std_001"), s("caliper_1pot_stock"))]);
        assert_eq!(brake_axles(None, None, &[]), AxleBrakes::default());
    }

    #[test]
    fn rim_lights_per_axle() {
        let s = |x: &str| Some(x.to_string());
        // one part: the same ring on both axles
        assert_eq!(rim_light_axles(&[(RIM_LIGHT_SLOTS[0], "caliper_rimlight".into())]), [s("caliper_rimlight"), s("caliper_rimlight")]);
        // a rear part of its own (rear drums)
        let both = [(RIM_LIGHT_SLOTS[0], "caliper_rimlight".to_string()), (RIM_LIGHT_SLOTS[1], "drumbrake_rimlight".to_string())];
        assert_eq!(rim_light_axles(&both), [s("caliper_rimlight"), s("drumbrake_rimlight")]);
        // brake parts are not rings
        assert_eq!(rim_light_axles(&[(BRAKE_SLOTS[3], "caliper_2pot_001".into())]), [None, None]);
        // and a ring is not a brake
        assert_eq!(brake_axles(None, None, &both), AxleBrakes::default());
    }

    #[test]
    fn mirror_turns_triangles() {
        let mut p = vec![TriPrim { name: "t".into(), positions: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], normals: Some(vec![[1.0, 0.0, 0.0]; 3]), tangents: None, uvs: vec![], colors: None, colors1: None, regions: None, tint: None, indices: vec![0, 1, 2], material: None, joints: None, weights: None, joints1: None, weights1: None, morphs: Vec::new() }];
        let m: Mat = [-2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 5.0, 0.0, 0.0, 1.0];
        transform(&mut p, &m, true);
        assert_eq!(p[0].positions[0], [3.0, 0.0, 0.0]);
        assert_eq!(p[0].normals.as_ref().unwrap()[0], [-1.0, 0.0, 0.0]);
        assert_eq!(p[0].indices, vec![0, 2, 1]);
    }

    #[test]
    fn stem_lod_picking_maps_four_vehicle_tiers() {
        let mk = |name: &str, off: u64, usize: u64| Entry {
            id: format!("levels.rpf@{off:x}"), off, csize: usize, usize,
            streams: vec![], kind: crate::classify::Kind::RageObj, sub: String::new(),
            ext: "rsc".into(), name: Some(name.into()), rtype: Some("ft".into()), members: vec![],
        };
        let hi = mk("comet7_hi", 0x10, 1_000_000);
        let mid = mk("comet7_mid", 0x20, 600_000);
        let low = mk("comet7", 0x30, 80_000);
        let full = StemLods { hi: Some(&hi), mid: Some(&mid), low: Some(&low) };
        assert_eq!(full.tier_count(), 4);
        assert_eq!(full.pick(0).map(|(e, l)| (e.off, l)), Some((hi.off, 0)));
        assert_eq!(full.pick(1).map(|(e, l)| (e.off, l)), Some((mid.off, 0)));
        assert_eq!(full.pick(2).map(|(e, l)| (e.off, l)), Some((mid.off, 1)));
        assert_eq!(full.pick(3).map(|(e, l)| (e.off, l)), Some((low.off, 0)));
        // Without _mid, LOD 1 and 2 fall back to base/low
        let no_mid = StemLods { hi: Some(&hi), mid: None, low: Some(&low) };
        assert_eq!(no_mid.tier_count(), 2);
        assert_eq!(no_mid.pick(0).map(|(e, l)| (e.off, l)), Some((hi.off, 0)));
        assert_eq!(no_mid.pick(1).map(|(e, l)| (e.off, l)), Some((low.off, 0)));
        assert_eq!(no_mid.pick(2).map(|(e, l)| (e.off, l)), Some((low.off, 0)));
        // Single plain entry passes the requested internal LOD straight through
        let plain = StemLods { hi: None, mid: None, low: Some(&low) };
        assert_eq!(plain.pick(2).map(|(e, l)| (e.off, l)), Some((low.off, 2)));
    }

    #[test]
    fn propagate_part_bones_adds_nested_bones_without_clobbering_chassis() {
        let trans = |x: f32| -> Mat { [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, 0.0, 0.0, 1.0] };
        let j = |name: &str, x: f32| crate::gltf::Joint { name: name.into(), parent: None, bind: trans(x), pose: None };
        let mut bind: HashMap<u32, Mat> = [(joaat("chassis"), trans(0.0)), (joaat("bumper_r"), trans(1.0))].into();
        let mut joint_of: HashMap<u32, usize> = [(joaat("chassis"), 0), (joaat("bumper_r"), 1)].into();
        // Non-body part mounted at x=2 (joint 0) brings `chassis` (must not overwrite) and new `fortune_mast2` at local x=3 -> world x=5.
        propagate_part_bones(&mut bind, &mut joint_of, &trans(2.0), Some(0), false, &[j("chassis", 9.0), j("fortune_mast2", 3.0)]);
        assert_eq!(bind[&joaat("chassis")][12], 0.0);
        assert_eq!(bind[&joaat("fortune_mast2")][12], 5.0);
        assert_eq!(joint_of.get(&joaat("fortune_mast2")), Some(&0));
        // Body part overrides existing `bumper_r` with its own world matrix (x=4 + x=1 = 5).
        propagate_part_bones(&mut bind, &mut joint_of, &trans(4.0), Some(0), true, &[j("bumper_r", 1.0)]);
        assert_eq!(bind[&joaat("bumper_r")][12], 5.0);
    }

    #[test]
    fn wheel_material_and_strip_lod_stem() {
        assert!(wheel_material("mat_0_c5cdbdd2"));
        assert!(wheel_material("mat_1_570fcace"));
        assert!(wheel_material("mat_2_99ad6fc9"));
        assert!(wheel_material("mat_3_b994d670"));
        assert!(wheel_material("mat_4_42ac0460"));
        assert!(!wheel_material("mat_5_4aa38282"));
        assert_eq!(strip_lod_stem("Rim_Sport_001_hi"), "rim_sport_001");
        assert_eq!(strip_lod_stem("tyre_car_002_mid"), "tyre_car_002");
        assert_eq!(strip_lod_stem("tyre_car_002"), "tyre_car_002");
    }

    #[test]
    fn resolve_and_apply_window_tint_updates_vehicle_glass_only() {
        assert_eq!(resolve_window_tint("3", None), Some(("Limo".into(), [0, 0, 0, 199])));
        assert_eq!(resolve_window_tint("dark smoke", None), Some(("Dark Smoke".into(), [0, 0, 0, 150])));
        assert_eq!(resolve_window_tint("pure black", None), Some(("Pure Black".into(), [0, 0, 0, 255])));

        let mut mats = vec![
            crate::gltf::Material {
                name: "mat_0_fa9cc069".into(),
                gltf: json!({
                    "alphaMode": "BLEND",
                    "pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 0.25]}
                }),
                extras: json!({"shader": "standard_vehicle_glass"}),
                base_color_uri: None,
                normal_uri: None,
            },
            crate::gltf::Material {
                name: "mat_1_4aa38282".into(),
                gltf: json!({
                    "alphaMode": "OPAQUE",
                    "pbrMetallicRoughness": {"baseColorFactor": [0.8, 0.1, 0.1, 1.0]}
                }),
                extras: json!({"shader": "standard_vehicle_paint"}),
                base_color_uri: None,
                normal_uri: None,
            },
        ];
        let changed = apply_window_tint_materials(&mut mats, [0, 0, 0, 199], Some("Limo"));
        assert_eq!(changed, 1);
        let alpha = mats[0].gltf["pbrMetallicRoughness"]["baseColorFactor"][3].as_f64().unwrap();
        assert!((alpha - (199.0 / 255.0)).abs() < 1e-3);
        let tr = mats[0].gltf["extensions"]["KHR_materials_transmission"]["transmissionFactor"].as_f64().unwrap();
        assert!(tr < 0.30 && tr > 0.15);
        assert_eq!(mats[0].extras["window_tint"]["label"], json!("Limo"));
        // Paint material untouched
        assert_eq!(mats[1].gltf["pbrMetallicRoughness"]["baseColorFactor"][0], json!(0.8));
    }

    #[test]
    fn paint_finish_pearl_and_wear_apply_to_body_paint_only() {
        assert_eq!(PaintFinish::parse("chameleon"), Some(PaintFinish::Chameleon));
        assert_eq!(PaintFinish::parse("5"), Some(PaintFinish::Chameleon));
        assert_eq!(PaintFinish::parse("satin"), Some(PaintFinish::Satin));
        assert_eq!(PaintFinish::parse("matte"), Some(PaintFinish::Matte));
        assert_eq!(PaintFinish::parse("as stored"), Some(PaintFinish::Stored));
        assert_eq!(PaintFinish::parse("invalid"), None);

        let mk = |name: &str| crate::gltf::Material {
            name: name.into(),
            gltf: json!({
                "alphaMode": "OPAQUE",
                "pbrMetallicRoughness": {"baseColorFactor": [0.5, 0.1, 0.1, 1.0], "metallicFactor": 0.2, "roughnessFactor": 0.2}
            }),
            extras: json!({"class": "car_paint"}),
            base_color_uri: None,
            normal_uri: None,
        };
        let mut mats = vec![mk("body_4aa38282"), mk("wheel_c5cdbdd2")];
        let n = apply_paint_finish_and_wear(
            &mut mats,
            Some(PaintFinish::Chameleon),
            Some([0.9, 0.5, 0.1]),
            Some([0.1, 0.9, 0.8]),
            Some(0.6),
            Some(0.25),
        );
        // Only body paint modified; wheel rim excluded.
        assert_eq!(n, 1);
        assert!(mats[0].gltf["extensions"]["KHR_materials_iridescence"]["iridescenceFactor"].as_f64().unwrap() > 0.5);
        assert!(mats[0].gltf["extensions"]["KHR_materials_clearcoat"]["clearcoatFactor"].as_f64().unwrap() > 0.5);
        assert!(mats[0].gltf["extensions"]["KHR_materials_specular"]["specularFactor"].as_f64().unwrap() > 0.5);
        assert_eq!(mats[0].extras["paint_finish"], json!("chameleon"));
        assert!(mats[0].extras["wear"].as_f64().unwrap() > 0.2);
        assert!(mats[1].gltf.get("extensions").is_none());

        // Satin & Matte adjust roughness and remove iridescence/clearcoat appropriately.
        apply_paint_finish_and_wear(&mut mats, Some(PaintFinish::Satin), None, None, None, None);
        assert!((mats[0].gltf["pbrMetallicRoughness"]["roughnessFactor"].as_f64().unwrap() - 0.34).abs() < 1e-3);
        assert!(mats[0].gltf["extensions"].get("KHR_materials_iridescence").is_none());
        assert!((mats[0].gltf["extensions"]["KHR_materials_clearcoat"]["clearcoatFactor"].as_f64().unwrap() - 0.35).abs() < 1e-3);

        apply_paint_finish_and_wear(&mut mats, Some(PaintFinish::Matte), None, None, None, None);
        assert!(mats[0].gltf["pbrMetallicRoughness"]["roughnessFactor"].as_f64().unwrap() > 0.7);
        assert!(mats[0].gltf["extensions"].get("KHR_materials_clearcoat").is_none());
    }

    #[test]
    fn apply_vehicle_lamps_emits_active_bones_and_ignores_housings() {
        let mk_joint = |name: &str| Joint { name: name.into(), parent: None, bind: IDENTITY, pose: None };
        let joints = vec![
            mk_joint("headlight_l"),
            mk_joint("breaklight_r_glass"),
            mk_joint("headlightcase_l"),
            mk_joint("taillight_l"),
            mk_joint("siren2"),
        ];
        let mk_prim = |j: u16| TriPrim {
            name: format!("p{j}"),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: None,
            tangents: None,
            uvs: vec![],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: Some(0),
            joints: Some(vec![[j, 0, 0, 0]; 3]),
            weights: Some(vec![[255, 0, 0, 0]; 3]),
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        };
        let mut groups = vec![NodeGroup {
            name: "lamps".into(),
            prims: vec![mk_prim(0), mk_prim(1), mk_prim(2), mk_prim(3), mk_prim(4)],
        }];
        let mut mats = vec![crate::gltf::Material {
            name: "lamp_5a693bbe".into(),
            gltf: json!({"pbrMetallicRoughness": {"baseColorFactor": [1.0, 1.0, 1.0, 1.0]}}),
            extras: json!({"class": "emissive"}),
            base_color_uri: None,
            normal_uri: None,
        }];
        // Activate head + brake + siren (taillight_l inactive, headlightcase_l housing ignored).
        let lit = apply_vehicle_lamps(&mut groups, &mut mats, &joints, "head,brake,siren");
        assert_eq!(lit, 3);
        assert_ne!(groups[0].prims[0].material, Some(0)); // headlight_l lit
        assert_ne!(groups[0].prims[1].material, Some(0)); // breaklight_r_glass lit
        assert_eq!(groups[0].prims[2].material, Some(0)); // headlightcase_l untouched
        assert_eq!(groups[0].prims[3].material, Some(0)); // taillight_l untouched
        assert_ne!(groups[0].prims[4].material, Some(0)); // siren2 lit (blue)

        let m_head = &mats[groups[0].prims[0].material.unwrap()];
        assert!(m_head.gltf["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"].as_f64().unwrap() >= 4.0);
        let m_siren = &mats[groups[0].prims[4].material.unwrap()];
        assert!(m_siren.gltf["emissiveFactor"][2].as_f64().unwrap() > 0.9);
    }

    #[test]
    fn resolve_config_index_matches_index_display_name_preset_name_and_hash() {
        let v = json!({
            "configurations": [
                {"name": "CAR_BASE_PRESET0", "name_hash": "11112222"},
                {"name": "CAR_CUSTOM_PRESET1", "name_hash": "33334444", "display_name": "Special Drift Car"},
                {"name": "CAR_TRACK_PRESET2", "name_hash": "55556666", "display_name": "Street Racer"},
            ]
        });
        assert_eq!(resolve_config_index(&v, "0").unwrap(), 0);
        assert_eq!(resolve_config_index(&v, "2").unwrap(), 2);
        assert!(resolve_config_index(&v, "9").is_err());
        assert_eq!(resolve_config_index(&v, "Special Drift Car").unwrap(), 1);
        assert_eq!(resolve_config_index(&v, "drift").unwrap(), 1);
        assert_eq!(resolve_config_index(&v, "car_track_preset2").unwrap(), 2);
        assert_eq!(resolve_config_index(&v, "track_preset").unwrap(), 2);
        assert_eq!(resolve_config_index(&v, "0x33334444").unwrap(), 1);
        assert!(resolve_config_index(&v, "nonexistent").is_err());
    }
}
