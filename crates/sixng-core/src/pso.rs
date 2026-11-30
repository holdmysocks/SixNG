//! PSO files (`PSIN` magic): the plain-file form of the self-describing
//! meta format of the `0x7a` resources (`meta7a.rs`).
//!
//! Sections, each `magic (4) + u32 BE size (incl. header)`:
//! - `PSIN`: instance data. Little-endian block table of N entries
//!   `{u32 struct hash (low 32 bits), u32 byte length, 8 x aa}` from +8,
//!   then the blocks, each 16-byte aligned, from the first aligned offset
//!   after the table. Pointers are pool references `(offset << 20) | block`
//!   (1-based block index).
//! - `LSCH`: schema. Struct table of 32-byte entries `{u64 name hash, u32
//!   info (alignment/flags), u32 0, 8 x aa, u32 size, u16 0, u16 member
//!   count}`, then all members as 16-byte records in table order, the same
//!   record layout as the meta resources: `{u32 name (joaat, case-
//!   sensitive), u32 offset, u8 type, u8 sub, u16 reference, u32 extra}`.
//!   Struct references (`extra`) and block hashes use the low 32 bits of
//!   the 64-bit struct hash.
//! - `LENM`: enum tables. 24-byte headers `{u64 enum hash, 8 x ee, u32 value
//!   count, u32 0}` followed by all values in header order as 16-byte entries
//!   `{i64 value, u32 name hash (case-sensitive joaat), u32 0}`.
//! - `LSNS` (not decoded), `LGID`, `LRSC` (a copy of the meta resource
//!   header: `0DRPz`, at +0x10 u32 1-based root block index, at +0x38 u16
//!   struct count, u16 enum count, u16 block count), `CHKS`.

use crate::meta7a::{Member, Meta, StructDef};
use crate::resource::Resource;
use std::collections::HashMap;

/// One value in a PSO `LENM` enum definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    pub value: i64,
    /// Case-sensitive joaat hash of the enum value's identifier.
    pub name_hash: u32,
}

/// One enum table decoded from a PSO `LENM` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDef {
    pub hash64: u64,
    /// Low 32 bits of `hash64` (matches `Member::extra` in `LSCH`).
    pub hash: u32,
    pub values: Vec<EnumValue>,
}

pub struct Pso {
    pub res: Resource,
    pub structs: HashMap<u32, StructDef>,
    /// Full 64-bit struct hashes by their low 32 bits.
    pub struct64: HashMap<u32, u64>,
    /// Enum definitions from `LENM`, keyed by low 32 bits of the enum hash.
    pub enums: HashMap<u32, EnumDef>,
    pub blocks: Vec<(u32, u32, usize)>,
    /// 1-based root block, if the `LRSC` header copy is present.
    pub root: Option<usize>,
}

fn be32(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?))
}
fn le32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn le16(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn le64(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}

/// Section magic -> (data offset, data length).
pub fn sections(d: &[u8]) -> HashMap<[u8; 4], (usize, usize)> {
    let mut m = HashMap::new();
    let mut o = 0;
    while o + 8 <= d.len() {
        let Some(sz) = be32(d, o + 4).map(|x| x as usize) else { break };
        if sz < 8 || o + sz > d.len() {
            break;
        }
        m.insert(d[o..o + 4].try_into().unwrap(), (o + 8, sz - 8));
        o += sz;
    }
    m
}

pub fn is_pso(d: &[u8]) -> bool {
    d.starts_with(b"PSIN")
}

/// Parse the `LENM` section payload (after the 8-byte section header) into
/// enum definitions keyed by the low 32 bits of each 64-bit enum hash.
pub fn parse_lenm(e: &[u8]) -> HashMap<u32, EnumDef> {
    let mut hdrs = Vec::new();
    let mut k = 0;
    while k + 24 <= e.len() && e[k + 8..k + 16] == [0xee; 8] {
        let hash64 = le64(e, k);
        let count = le32(e, k + 16) as usize;
        hdrs.push((hash64, count));
        k += 24;
    }
    let mut enums = HashMap::with_capacity(hdrs.len());
    for (hash64, count) in hdrs {
        let mut values = Vec::with_capacity(count.min((e.len().saturating_sub(k)) / 16));
        for _ in 0..count {
            if k + 16 > e.len() {
                break;
            }
            let value = le64(e, k) as i64;
            let name_hash = le32(e, k + 8);
            values.push(EnumValue { value, name_hash });
            k += 16;
        }
        let hash = hash64 as u32;
        enums.insert(hash, EnumDef { hash64, hash, values });
    }
    enums
}

pub fn parse(d: &[u8]) -> Option<Pso> {
    let sec = sections(d);
    let &(pi, pl) = sec.get(b"PSIN")?;
    let &(si, sl) = sec.get(b"LSCH")?;
    let sys = d[pi - 8..pi + pl].to_vec();
    let s = &d[si..si + sl];
    // Schema.
    let mut ents = Vec::new();
    let mut k = 0;
    while k + 32 <= s.len() && s[k + 16..k + 24] == [0xaa; 8] {
        ents.push((le64(s, k), le32(s, k + 24), le16(s, k + 30) as usize));
        k += 32;
    }
    let mut structs = HashMap::new();
    let mut struct64 = HashMap::new();
    for (h, size, mc) in ents {
        let members = (0..mc)
            .map(|i| {
                let m = k + 16 * i;
                Member { hash: le32(s, m), off: le32(s, m + 4), ty: s.get(m + 8).copied().unwrap_or(0), sub: s.get(m + 9).copied().unwrap_or(0), reference: le16(s, m + 10), extra: le32(s, m + 12) }
            })
            .collect();
        k += 16 * mc;
        let h32 = h as u32;
        struct64.insert(h32, h);
        structs.insert(h32, StructDef { hash: h32, size, members });
    }
    let enums = sec.get(b"LENM").map(|&(ei, el)| parse_lenm(&d[ei..ei + el])).unwrap_or_default();
    // Block table, offsets relative to `sys` (which starts at the PSIN magic).
    let mut tab = Vec::new();
    let mut o = 8;
    while o + 16 <= sys.len() && sys[o + 8..o + 16] == [0xaa; 8] {
        tab.push((le32(&sys, o), le32(&sys, o + 4)));
        o += 16;
    }
    let mut blocks = Vec::new();
    for (h, len) in tab {
        o = (o + 15) & !15;
        blocks.push((h, len, if o + len as usize <= sys.len() { o } else { usize::MAX }));
        o += len as usize;
    }
    let root = sec.get(b"LRSC").and_then(|&(ri, rl)| {
        (rl >= 0x14 && d.get(ri..ri + 5) == Some(b"0DRPz"))
            .then(|| le32(d, ri + 0x10) as usize)
            .filter(|&b| b >= 1 && b <= blocks.len())
    });
    Some(Pso { res: Resource { sys, gfx: Vec::new(), gfx_base: 0 }, structs, struct64, enums, blocks, root })
}

impl Pso {
    pub fn meta(&self) -> Meta<'_> {
        Meta { r: &self.res, structs: self.structs.clone(), blocks: self.blocks.clone(), pso: true }
    }

    /// Look up an enum value's name hash from `LENM`.
    pub fn enum_value_hash(&self, enum_hash: u32, value: i64) -> Option<u32> {
        self.enums.get(&enum_hash)?.values.iter().find(|v| v.value == value).map(|v| v.name_hash)
    }

    /// Look up an enum value's resolved identifier name (via the executable's
    /// `enum_values.txt` table), if known.
    pub fn enum_value_name(&self, enum_hash: u32, value: i64) -> Option<&'static str> {
        crate::meta7a::enum_value_name(enum_hash, value)
    }

    /// The root object decoded to JSON (struct names as 64-bit hex).
    pub fn root_json(&self, depth: u32) -> Option<serde_json::Value> {
        let b = self.root?;
        let (h, _, o) = *self.blocks.get(b - 1)?;
        let mut v = self.meta().object(h, o, depth)?;
        if let Some(x) = self.struct64.get(&h) {
            v["_struct"] = serde_json::json!(format!("{x:016x}"));
        }
        Some(v)
    }
}

impl Pso {
    /// Root plus every block's objects by struct (64-bit hex keys) and any
    /// `LENM` enum definitions.
    pub fn to_json(&self) -> serde_json::Value {
        let m = self.meta();
        let mut objs = serde_json::Map::new();
        let mut hs: Vec<u32> = self.blocks.iter().map(|b| b.0).filter(|h| self.structs.contains_key(h)).collect();
        hs.sort();
        hs.dedup();
        for h in hs {
            let v: Vec<_> = m.objects(h).iter().filter_map(|&o| m.object(h, o, 0)).collect();
            if !v.is_empty() {
                objs.insert(self.struct64.get(&h).map(|x| format!("{x:016x}")).unwrap_or(format!("{h:08x}")), serde_json::Value::Array(v));
            }
        }
        if self.enums.is_empty() {
            return serde_json::json!({"root": self.root_json(0), "objects": objs});
        }
        let mut enum_list: Vec<&EnumDef> = self.enums.values().collect();
        enum_list.sort_by_key(|e| e.hash64);
        let mut enums_map = serde_json::Map::new();
        for ed in enum_list {
            let vals: Vec<_> = ed.values.iter().map(|v| {
                let mut obj = serde_json::json!({"value": v.value, "hash": format!("{:08x}", v.name_hash)});
                if let Some(name) = crate::meta7a::enum_value_name(ed.hash, v.value) {
                    obj["name"] = serde_json::json!(name);
                }
                obj
            }).collect();
            enums_map.insert(format!("{:016x}", ed.hash64), serde_json::Value::Array(vals));
        }
        serde_json::json!({"root": self.root_json(0), "objects": objs, "enums": enums_map})
    }
}

/// Decode PSO files to `<out>/pso/<archive>/<offset>.json` (root + objects
/// by struct; struct names are 64-bit hashes, field names resolve where the
/// name dictionary knows them). Returns (decoded, failed).
pub fn export(a: &crate::game::ArchiveInfo, entries: &[&crate::scan::Entry], out: &std::path::Path, progress: crate::export::Progress) -> anyhow::Result<(usize, usize)> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let dir = out.join("pso").join(a.id.trim_end_matches(".rpf"));
    std::fs::create_dir_all(&dir)?;
    let total = entries.len() as u64;
    let done = AtomicU64::new(0);
    let (ok, bad) = (AtomicUsize::new(0), AtomicUsize::new(0));
    entries.par_iter().for_each(|e| {
        progress(&e.id, done.fetch_add(1, Ordering::Relaxed) + 1, total);
        let r = crate::scan::read_entry(&a.path, e).ok().and_then(|d| parse(&d)).map(|p| {
            let mut v = p.to_json();
            v["id"] = serde_json::json!(e.id);
            crate::atomic::write(dir.join(format!("{:x}.json", e.off)), serde_json::to_vec(&v).unwrap_or_default()).is_ok()
        });
        if r == Some(true) { &ok } else { &bad }.fetch_add(1, Ordering::Relaxed);
    });
    Ok((ok.into_inner(), bad.into_inner()))
}

/// Handling-record field hashes: handling name (u32 joaat of the lower-case
/// name, e.g. `phoenix`), second name hash (often 0), component list
/// (polymorphic sub-records: body/mass, transmission, engine, suspension, …).
pub const HANDLING_NAME: u32 = 0x93db_5464;
pub const HANDLING_BASE: u32 = 0x49a0_1a86;
pub const HANDLING_COMPONENTS: u32 = 0x41c8_dec7;

/// A label for a handling component from its resolved struct hash (`meta7a::struct_name`)
/// or fallback known fields.
fn component_label(c: &serde_json::Value) -> Option<&'static str> {
    if let Some(sh) = c.get("_struct").and_then(|v| v.as_str()).and_then(|s| u32::from_str_radix(s, 16).ok()) {
        if let Some(name) = crate::meta7a::struct_name(sh) {
            return Some(name);
        }
    }
    let has = |k: &str| c.get(k).is_some();
    Some(if has("fMass") {
        "ChassisHandlingData"
    } else if has("fGearRatios") {
        "DrivetrainHandlingData"
    } else if has("fOilVolume") {
        "EngineHandlingData"
    } else if has("fPetrolTankVolume") {
        "FuelHandlingData"
    } else if has("fSteeringLock") {
        "WheelsHandlingData"
    } else if has("fSuspensionCompDamp") {
        "SuspensionHandlingData"
    } else if has("fThrust") || has("fLiftMult") {
        "FlyingHandlingData"
    } else if has("fCollisionDamageMult") {
        "VehicleDamageHandlingData"
    } else {
        return None;
    })
}

/// Recursively attach `_struct_name` to every PSO object whose `_struct` hash
/// resolves in `meta7a::struct_name`.
fn annotate_struct_names(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            if let Some(name) = map
                .get("_struct")
                .and_then(|x| x.as_str())
                .and_then(|s| u32::from_str_radix(s, 16).ok())
                .and_then(crate::meta7a::struct_name)
            {
                map.insert("_struct_name".to_string(), serde_json::json!(name));
            }
            for child in map.values_mut() {
                annotate_struct_names(child);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                annotate_struct_names(item);
            }
        }
        _ => {}
    }
}

/// Retail aircraft landing-gear door open angles (radians) from
/// `LandingGearHandlingData` (`5ed163ea`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LandingGearDoorAngles {
    pub front: f32,
    pub rear: f32,
    pub rear2: f32,
    pub rear_mid: f32,
}

/// Extract `LandingGearHandlingData` (`5ed163ea`) door open angles from a
/// handling record's components array.
pub fn landing_gear_door_angles(components: &[serde_json::Value]) -> Option<LandingGearDoorAngles> {
    let lg = components.iter().find(|c| c.get("_struct").and_then(|v| v.as_str()) == Some("5ed163ea"))?;
    let f = |k: &str| lg.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    Some(LandingGearDoorAngles {
        front: f("fGearDoorFrontOpen"),
        rear: f("fGearDoorRearOpen"),
        rear2: f("fGearDoorRearOpen2"),
        rear_mid: f("fGearDoorRearMOpen"),
    })
}

/// `fSteeringLock` (case-sensitive joaat).
const STEERING_LOCK: u32 = 0xd9cd_734b;

/// The steering lock (radians, the largest angle of the steered wheels) of
/// every handling record in the PSO files of `entries`: handling name hash
/// -> (lock where the record has one, base record's name hash). A record
/// without a lock takes its base's (`steering_lock`).
pub fn steering_locks(archive: &std::path::Path, entries: &[&crate::scan::Entry]) -> HashMap<u32, (Option<f32>, u32)> {
    use rayon::prelude::*;
    let (hn, hb, lock) = (crate::meta7a::field_name(HANDLING_NAME), crate::meta7a::field_name(HANDLING_BASE), crate::meta7a::field_name(STEERING_LOCK));
    fn find(v: &serde_json::Value, key: &str) -> Option<f64> {
        match v {
            serde_json::Value::Object(o) => o.get(key).and_then(|x| x.as_f64()).or_else(|| o.values().find_map(|x| find(x, key))),
            serde_json::Value::Array(a) => a.iter().find_map(|x| find(x, key)),
            _ => None,
        }
    }
    entries
        .par_iter()
        .filter_map(|e| {
            let p = parse(&crate::scan::read_entry(archive, e).ok()?)?;
            let m = p.meta();
            let mut v = Vec::new();
            for (&h, sd) in &p.structs {
                let has = |x: u32| sd.members.iter().any(|mm| mm.hash == x);
                if !(has(HANDLING_NAME) && has(HANDLING_COMPONENTS)) {
                    continue;
                }
                for o in m.objects(h) {
                    let Some(ob) = m.object(h, o, 0) else { continue };
                    let n = ob.get(&hn).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let b = ob.get(&hb).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    v.push((n, (find(&ob, &lock).map(|x| x as f32), b)));
                }
            }
            Some(v)
        })
        .flatten()
        .collect()
}

/// The steering lock of a handling name, following base records.
pub fn steering_lock(locks: &HashMap<u32, (Option<f32>, u32)>, name: u32) -> Option<f32> {
    let mut n = name;
    for _ in 0..8 {
        let &(l, base) = locks.get(&n)?;
        if l.is_some() {
            return l;
        }
        n = base;
    }
    None
}

/// Vehicle handling (`sixng handling`): every PSO object with a handling
/// name and a component list, from every PSO in `entries`, with the name
/// resolved through `names` (joaat -> name). Writes `<out>/pso/handling.json`.
pub fn export_handling(a: &crate::game::ArchiveInfo, entries: &[&crate::scan::Entry], names: &HashMap<u32, String>, out: &std::path::Path) -> anyhow::Result<serde_json::Value> {
    use rayon::prelude::*;
    use serde_json::json;
    let hn = crate::meta7a::field_name(HANDLING_NAME);
    let hb = crate::meta7a::field_name(HANDLING_BASE);
    let hc = crate::meta7a::field_name(HANDLING_COMPONENTS);
    let mut recs: Vec<(String, serde_json::Value)> = entries
        .par_iter()
        .filter_map(|e| {
            let p = parse(&crate::scan::read_entry(&a.path, e).ok()?)?;
            let m = p.meta();
            let mut v = Vec::new();
            for (&h, sd) in &p.structs {
                let has = |x: u32| sd.members.iter().any(|mm| mm.hash == x);
                if !(has(HANDLING_NAME) && has(HANDLING_COMPONENTS)) {
                    continue;
                }
                for o in m.objects(h) {
                    let Some(mut ob) = m.object(h, o, 0) else { continue };
                    let n = ob.get(&hn).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let b = ob.get(&hb).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let mut comps = ob.get_mut(&hc).map(|x| x.take()).unwrap_or(json!([]));
                    for c in comps.as_array_mut().into_iter().flatten() {
                        annotate_struct_names(c);
                        if let Some(l) = component_label(c) {
                            c["_component"] = json!(l);
                        }
                    }
                    v.push((e.id.clone(), json!({
                        "handling": format!("{n:08x}"), "name": names.get(&n),
                        "base": format!("{b:08x}"), "base_name": names.get(&b),
                        "file": e.id, "components": comps,
                    })));
                }
            }
            Some(v)
        })
        .flatten()
        .collect();
    recs.sort_by(|x, y| (x.1["name"].as_str(), x.1["handling"].as_str()).cmp(&(y.1["name"].as_str(), y.1["handling"].as_str())));
    let named = recs.iter().filter(|r| !r.1["name"].is_null()).count();
    let dir = out.join("pso");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("handling.json");
    crate::atomic::write(&path, serde_json::to_vec_pretty(&json!({
        "note": "Vehicle handling records. Field names resolve where known (GTA V handling names, case-sensitive joaat); others are hashes. Components are typed sub-records (_struct).",
        "records": recs.iter().map(|r| &r.1).collect::<Vec<_>>(),
    }))?)?;
    Ok(json!({"records": recs.len(), "named": named, "file": path}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handling_component_structs_and_fields_resolve_by_exact_joaat() {
        let structs = [
            (0xb4e0_f8b0, "ChassisHandlingData"),
            (0xedf4_8412, "WheelsHandlingData"),
            (0x88d3_a1a3, "EngineHandlingData"),
            (0xc746_f5ed, "SuspensionHandlingData"),
            (0x6fdd_2f18, "DrivetrainHandlingData"),
            (0x7031_7f27, "FuelHandlingData"),
            (0x8e17_9807, "WatercraftHandlingData"),
            (0x76c0_1d33, "AeroHandlingData"),
            (0x4267_3d59, "ActiveAeroHandlingData"),
            (0x0da1_1ed9, "WheelsDownforceHandlingData"),
            (0x53c1_e998, "BikeHandlingData"),
            (0xac3e_2823, "PedalBikeHandlingData"),
            (0x5ed1_63ea, "LandingGearHandlingData"),
            (0x3859_8d33, "PropellerHandlingData"),
            (0xf162_038f, "FlyingHandlingData"),
            (0x1de2_9048, "HeliSkidHandlingData"),
            (0x2e6cb6a6, "DoorsHandlingData"),
            (0x20fccd1c, "VehicleCargoData"),
            (0xaba6_ff99, "ArticulatedArmHandlingData"),
            (0x34a5_584c, "TracksHandlingData"),
            (0xdd59_a158, "TrainHandlingData"),
            (0x7475_b8ea, "VehicleDamageHandlingData"),
            (0xe6e4_f038, "WatercraftEngineParams"),
            (0xbdaf_2dc0, "SuspensionInfo"),
            (0x041d_94b8, "VehicleDifferentialInfo"),
            (0x8704_72c1, "RotorDefinition"),
        ];
        for (h, name) in structs {
            assert_eq!(crate::meta7a::struct_name(h), Some(name), "struct {name}");
            let v = json!({"_struct": format!("{h:08x}")});
            assert_eq!(component_label(&v), Some(name));
        }
        let fields = [
            (0x9044_a6a6, "CentreOfMassOffset"),
            (0x95d1_533a, "InertiaMultiplier"),
            (0x858e_9437, "fTorqueCurve"),
            (0x4eff_c576, "fEngineInertia"),
            (0x1ae8_0313, "fFrontToe"),
            (0xe542_508b, "fRearToe"),
            (0x8baede6c, "fDownforceBias"),
            (0x7e7e_0b25, "fGearDoorFrontOpen"),
            (0x4a3a_57fa, "fGearDoorRearOpen"),
            (0xdbcd_0480, "fGearDoorRearOpen2"),
            (0x46ab_3abd, "fGearDoorRearMOpen"),
            (0xa183_f24f, "TyrePressure"),
        ];
        for (h, name) in fields {
            assert_eq!(crate::names::joaat_exact(name), h, "field {name}");
            assert_eq!(crate::meta7a::field_name(h), name);
        }
    }

    #[test]
    fn landing_gear_door_angles_reads_5ed163ea() {
        let mut comp = json!({
            "_struct": "5ed163ea",
            "fGearDoorFrontOpen": 1.570796,
            "fGearDoorRearOpen": 2.0,
            "fGearDoorRearOpen2": 2.0,
            "fGearDoorRearMOpen": 1.9,
        });
        annotate_struct_names(&mut comp);
        assert_eq!(comp["_struct_name"], "LandingGearHandlingData");
        let a = landing_gear_door_angles(&[comp]).unwrap();
        assert!((a.front - 1.570796).abs() < 1e-5);
        assert!((a.rear - 2.0).abs() < 1e-5);
        assert!((a.rear_mid - 1.9).abs() < 1e-5);
    }

    fn push_sec(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(body);
    }

    #[test]
    fn parses_lenm_section_and_signed_values() {
        let mut lenm = Vec::new();
        // Enum 1: hash64=0x1111_2222_3333_4444, 2 values (-1, 0)
        lenm.extend_from_slice(&0x1111_2222_3333_4444u64.to_le_bytes());
        lenm.extend_from_slice(&[0xee; 8]);
        lenm.extend_from_slice(&2u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Enum 2: hash64=0x59f5_bb8a_6269_70e3 (BlendMode: 0=Alpha, 1=Additive), 2 values
        lenm.extend_from_slice(&0x59f5_bb8a_6269_70e3u64.to_le_bytes());
        lenm.extend_from_slice(&[0xee; 8]);
        lenm.extend_from_slice(&2u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Values for Enum 1
        lenm.extend_from_slice(&(-1i64).to_le_bytes());
        lenm.extend_from_slice(&0xaaaa_0001u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        lenm.extend_from_slice(&0i64.to_le_bytes());
        lenm.extend_from_slice(&0xaaaa_0002u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Values for Enum 2
        lenm.extend_from_slice(&0i64.to_le_bytes());
        lenm.extend_from_slice(&0xbe14_289fu32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        lenm.extend_from_slice(&1i64.to_le_bytes());
        lenm.extend_from_slice(&0xb87d_4973u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());

        let mut pso_bytes = Vec::new();
        push_sec(&mut pso_bytes, b"PSIN", &[]);
        push_sec(&mut pso_bytes, b"LSCH", &[]);
        push_sec(&mut pso_bytes, b"LENM", &lenm);

        let p = parse(&pso_bytes).expect("parse minimal pso with LENM");
        assert_eq!(p.enums.len(), 2);
        let e1 = &p.enums[&0x3333_4444];
        assert_eq!(e1.hash64, 0x1111_2222_3333_4444);
        assert_eq!(e1.values, vec![
            EnumValue { value: -1, name_hash: 0xaaaa_0001 },
            EnumValue { value: 0, name_hash: 0xaaaa_0002 },
        ]);
        assert_eq!(p.enum_value_hash(0x3333_4444, -1), Some(0xaaaa_0001));
        assert_eq!(p.enum_value_hash(0x6269_70e3, 0), Some(0xbe14_289f));
        assert_eq!(p.enum_value_name(0x6269_70e3, 0), Some("Alpha"));
        assert_eq!(p.enum_value_name(0x6269_70e3, 1), Some("Additive"));

        let j = p.to_json();
        assert_eq!(j["enums"]["59f5bb8a626970e3"][0]["name"], "Alpha");
    }

    #[test]
    fn handles_empty_or_truncated_lenm() {
        assert!(parse_lenm(&[]).is_empty());
        // Header claims 5 values, payload only has 1
        let mut bad = Vec::new();
        bad.extend_from_slice(&0x1234_5678u64.to_le_bytes());
        bad.extend_from_slice(&[0xee; 8]);
        bad.extend_from_slice(&5u32.to_le_bytes());
        bad.extend_from_slice(&0u32.to_le_bytes());
        bad.extend_from_slice(&7i64.to_le_bytes());
        bad.extend_from_slice(&0xdead_beefu32.to_le_bytes());
        bad.extend_from_slice(&0u32.to_le_bytes());
        let m = parse_lenm(&bad);
        assert_eq!(m[&0x1234_5678].values.len(), 1);
        assert_eq!(m[&0x1234_5678].values[0].value, 7);
    }

    #[test]
    fn parses_lrsc_root_block_from_offset_0x10() {
        let mut pso = Vec::new();

        // PSIN: 2 blocks (blk1=child u32=7, blk2=root u32=42)
        let mut psin = Vec::new();
        for (h, len) in [(0x1111_1111u32, 4u32), (0x2222_2222u32, 4u32)] {
            psin.extend_from_slice(&h.to_le_bytes());
            psin.extend_from_slice(&len.to_le_bytes());
            psin.extend_from_slice(&[0xaa; 8]);
        }
        psin.resize(40, 0);
        psin.extend_from_slice(&7u32.to_le_bytes());
        psin.resize(56, 0);
        psin.extend_from_slice(&42u32.to_le_bytes());
        push_sec(&mut pso, b"PSIN", &psin);

        // LSCH: 2 structs, 1 member each
        let mut lsch = Vec::new();
        for h64 in [0x0001_0000_1111_1111u64, 0x0002_0000_2222_2222u64] {
            lsch.extend_from_slice(&h64.to_le_bytes());
            lsch.extend_from_slice(&0u64.to_le_bytes());
            lsch.extend_from_slice(&[0xaa; 8]);
            lsch.extend_from_slice(&4u32.to_le_bytes());
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&1u16.to_le_bytes());
        }
        for mh in [0xaaaa_0001u32, 0xbbbb_0002u32] {
            lsch.extend_from_slice(&mh.to_le_bytes());
            lsch.extend_from_slice(&0u32.to_le_bytes());
            lsch.push(0x15); // u32
            lsch.push(0);
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&0u32.to_le_bytes());
        }
        push_sec(&mut pso, b"LSCH", &lsch);

        // LRSC: root block = 2 at +0x10, enum count = 1 at +0x3A (deliberately != root)
        let mut lrsc = vec![0u8; 80];
        lrsc[..5].copy_from_slice(b"0DRPz");
        lrsc[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
        lrsc[0x38..0x3A].copy_from_slice(&2u16.to_le_bytes());
        lrsc[0x3A..0x3C].copy_from_slice(&1u16.to_le_bytes());
        lrsc[0x3C..0x3E].copy_from_slice(&2u16.to_le_bytes());
        push_sec(&mut pso, b"LRSC", &lrsc);

        let parsed = parse(&pso).expect("valid synthetic PSO");
        assert_eq!(parsed.root, Some(2));
        let root_val = parsed.root_json(0).expect("root json");
        assert_eq!(root_val["_struct"], "0002000022222222");
        assert_eq!(root_val["bbbb0002"], 42);
    }
}
