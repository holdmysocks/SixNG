//! Gameplay & story animation scene dictionaries (`0x233fa41b`), standalone
//! animation scenes (`0x1ebddb5b`), and cutscene streaming prefetch manifests
//! (`0xa6a75949`).
//!
//! All three formats are stored as self-describing `0DRPz` (`0x7a`) metadata
//! resources across `anim.rpf` and `pack/story000/story000.rpf`:
//!
//! ## 1. `CAnimSceneDictionary` (`ANIM_SCENE_DICT_ROOT = 0x233f_a41b`)
//! - Root struct `0x233fa41b` (`16 B`):
//!   - `0x19d586ea@+0x00` (`t=0x73`, open-addressed flat hash map):
//!     `{ u32 capacity, u32 count, u64 pool_ptr }`.
//!   - The target block holds `capacity` fixed-size entry structs (`368 B` in
//!     retail): `{ Key(0x6098a50e)@+0x00: u32, Item(0x063fa3f2)@+0x10: 0x1ebddb5b }`.
//!     Empty slots have `Key == 0`.
//!
//! ## 2. `CAnimScene` (`ANIM_SCENE_ROOT = 0x1ebd_db5b`, `352 B`)
//! - Found both inline inside `0x233fa41b` dictionaries and as standalone
//!   `0x7a` root resources:
//!   - `+0x010` (`0xa176f880`, inline `0xe19e0658`): `+0x010` (`0x31e3ad46`,
//!     `t=0x36`) 4x4 scene origin matrix (row 3 `[+0x30..+0x3c]` = world origin).
//!   - `+0x088` (`0xccab9307`, `t=0x75` Swiss hash map): `entities` (`key -> ptr`
//!     to `0x64d97283` ped, `0x1c0668f2` object, `0x5287c842` camera, etc.).
//!   - `+0x098` (`0x32c69aae`, `t=0x75` Swiss hash map): `sections` (`key -> ptr`
//!     to `0x64e8ac67` `fwAnimSceneSectionData`, `0x7f09852f` reference,
//!     `0xc8d51b9e` composite, etc.).
//!   - `+0x0b8` (`0xdb012f3b`, inline `0xeed7e46f`): root `fwAnimSceneEventListData`.
//!   - `+0x158` (`0x67d26872`, `t=0x65` bitset): scene flags (`u32`).
//!
//! ## 3. Cutscene Streaming Prefetch Manifests (`PREFETCH_MANIFEST_ROOT = 0xa6a7_5949`)
//! - Root struct `0xa6a75949` (`32 B`):
//!   - `+0x00` (`0xc340e612`, u32): scene name hash.
//!   - `+0x04` (`0x02e7454b`, f32): total duration in seconds.
//!   - `+0x08` (`0x8e4c0510`, u8): boolean flag.
//!   - `+0x10` (`0x3e41095d`, `t=0x52` `atArray`): array of `0x113a5d70` (`32 B`)
//!     section prefetch lists.
//! - Each `0x113a5d70` (`32 B` section):
//!   - `+0x00` (`0x18fa1caf`, `t=0x52` `atArray`): array of `0x2014d6da` (`496 B`)
//!     per-step streaming snapshots.
//!   - `+0x10` (`0xacec22be`, u32): section `Name` hash.
//!   - `+0x14` (`0xe30a73b2`, u32): section ID hash.
//!   - `+0x18..+0x1a`: two boolean flags (`0x19a0443f`, `0x6ad435d7`).
//!   - `+0x1c` (`0xdce5bcf1`, f32): step duration in seconds (typically `1.0 s`).
//! - Each `0x2014d6da` (`496 B` snapshot):
//!   - 10 paired `(load, unload)` `atArray<u64>` (`t=0x52` of `t=0x4f` 64-bit
//!     `asset_id`s) at offsets `(0x00/0x10, 0x20/0x30, 0x40/0x50, 0x60/0x70,
//!     0xe0/0xf0, 0x100/0x110, 0x120/0x130, 0x140/0x150, 0x160/0x170, 0x1a0/0x1b0)`.
//!     Across every retail cutscene, total loads equal total unloads 1:1 on every
//!     channel.
//!   - 4 inline `0xaabdfed7` (`24 B`) priority/LOD maps at `+0x80`, `+0x98`,
//!     `+0xb0`, `+0xc8`.
//!   - `+0x1c0` (`0x15478380`, `vec4`): 3D world-space camera position.
//!   - `+0x1d0` (`0x0c892ba1`, `vec4`): 3D unit camera forward direction.
//!   - `+0x1e0` (`0xb6b23520`, `vec4`): 3D scene / streaming anchor position.

use crate::classify::Kind;
use crate::cutscene::hashes as ch;
use crate::cutscene_events::hashes as eh;
use crate::game::ArchiveInfo;
use crate::meta7a::Meta;
use crate::resource::Resource;
use crate::scan;
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

pub const ANIM_SCENE_DICT_ROOT: u32 = 0x233f_a41b;
pub const ANIM_SCENE_ROOT: u32 = 0x1ebd_db5b;
pub const PREFETCH_MANIFEST_ROOT: u32 = 0xa6a7_5949;

pub mod hashes {
    // 0x233fa41b (CAnimSceneDictionary)
    pub const DICT_SCENES: u32 = 0x19d5_86ea;
    pub const ENTRY_KEY: u32 = 0x6098_a50e;
    pub const ENTRY_ITEM: u32 = 0x063f_a3f2;

    // 0x1ebddb5b (CAnimScene)
    pub const ORIGIN_WRAP: u32 = 0xa176_f880;
    pub const ORIGIN_STRUCT: u32 = 0xe19e_0658;
    pub const ORIGIN_MATRIX: u32 = 0x31e3_ad46;
    pub const ENTITIES_MAP: u32 = 0xccab_9307;
    pub const SECTIONS_MAP: u32 = 0x32c6_9aae;
    pub const EVENT_LIST_MEMBER: u32 = 0xdb01_2f3b;
    pub const EVENT_LIST_STRUCT: u32 = 0xeed7_e46f;
    pub const EVENT_LIST_EVENTS: u32 = 0xf436_70d8;
    pub const SECTION_STRUCT: u32 = 0x64e8_ac67;
    pub const CHILD_EVENT_LIST: u32 = 0x8809_5688;
    pub const FLAGS: u32 = 0x67d2_6872;
    pub const VEHICLE_ENTITY: u32 = 0xf27d_3247;
    pub const SWISS_CTRL: u32 = 0xb879_4c89;
    pub const SWISS_SLOTS: u32 = 0x93c4_95af;

    // 0xa6a75949 (Prefetch manifest)
    pub const PF_SCENE_HASH: u32 = 0xc340_e612;
    pub const PF_DURATION: u32 = 0x02e7_454b;
    pub const PF_FLAG: u32 = 0x8e4c_0510;
    pub const PF_SECTIONS: u32 = 0x3e41_095d;
    pub const PF_SECTION_STRUCT: u32 = 0x113a_5d70;
    pub const PF_SECTION_FRAMES: u32 = 0x18fa_1caf;
    pub const PF_SECTION_NAME: u32 = 0xacec_22be;
    pub const PF_SECTION_ID: u32 = 0xe30a_73b2;
    pub const PF_SECTION_FLAG0: u32 = 0x19a0_443f;
    pub const PF_SECTION_FLAG1: u32 = 0x6ad4_35d7;
    pub const PF_SECTION_STEP: u32 = 0xdce5_bcf1;
    pub const PF_FRAME_STRUCT: u32 = 0x2014_d6da;
    pub const PF_SUBMAP_STRUCT: u32 = 0xaabd_fed7;
    pub const PF_SUBMAP_DATA: u32 = 0x39e1_7e90;
    pub const PF_CAM_POS: u32 = 0x1547_8380;
    pub const PF_CAM_FWD: u32 = 0x0c89_2ba1;
    pub const PF_ANCHOR_POS: u32 = 0xb6b2_3520;
}

/// The 10 paired `(load_member_hash, unload_member_hash, default_load_off,
/// default_unload_off, label)` streaming delta channels inside `0x2014d6da`.
pub const PREFETCH_CHANNELS: [(u32, u32, usize, usize, &str); 10] = [
    (0x1381_cf1a, 0xc901_8a33, 0x000, 0x010, "drawables_world"),
    (0x041f_6ccf, 0x9e91_1a52, 0x020, 0x030, "drawables_interior"),
    (0xf8f2_abe2, 0x9551_35e7, 0x040, 0x050, "models_lod_veg"),
    (0x579d_7c08, 0xecb7_7e16, 0x060, 0x070, "fragments_props"),
    (0x5e61_4001, 0x744a_347c, 0x0e0, 0x0f0, "stream_ch4"),
    (0xfe44_c2f4, 0x593d_b756, 0x100, 0x110, "stream_ch5"),
    (0xf656_d6f4, 0xe216_3ae0, 0x120, 0x130, "stream_ch6"),
    (0xa7a7_7e91, 0x06d6_f79d, 0x140, 0x150, "stream_ch7"),
    (0x523b_7dc8, 0x4daf_e5b1, 0x160, 0x170, "stream_ch8"),
    (0xb7e7_2e26, 0xd093_2605, 0x1a0, 0x1b0, "stream_ch9"),
];

const PREFETCH_SUBMAP_MEMBERS: [(u32, usize); 4] = [
    (0xcb54_6daf, 0x080),
    (0x281e_5c89, 0x098),
    (0x7726_5ee9, 0x0b0),
    (0x649c_8a0a, 0x0c8),
];

fn rf32(b: &[u8], o: usize) -> f32 {
    b.get(o..o + 4).map(|s| f32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0)
}
fn ru8(b: &[u8], o: usize) -> u8 {
    b.get(o).copied().unwrap_or(0)
}
fn ru16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn rvec3(b: &[u8], o: usize) -> [f32; 3] {
    [rf32(b, o), rf32(b, o + 4), rf32(b, o + 8)]
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn is_finite_nonzero(v: [f32; 3]) -> bool {
    v.iter().all(|x| x.is_finite()) && (v[0].abs() > 1e-4 || v[1].abs() > 1e-4 || v[2].abs() > 1e-4)
}

fn member_off(m: &Meta, struct_hash: u32, member_hash: u32) -> Option<usize> {
    m.structs.get(&struct_hash)?.members.iter().find(|mm| mm.hash == member_hash).map(|mm| mm.off as usize)
}

/// Walk a `t=0x75` Swiss hash map header at byte offset `p` (`{u32 groups,
/// u32 count, u64 pool_ptr}`), returning `(key_u32, target_struct_hash,
/// target_byte_offset)` for every occupied slot whose value is a `t=0x07`
/// pointer (`pool_ptr`).
fn walk_swiss_ptr_map(m: &Meta, p: usize) -> Vec<(u32, u32, usize)> {
    let mut out = Vec::new();
    let r = m.r;
    if p + 16 > r.sys.len() {
        return out;
    }
    let groups = (ru32(&r.sys, p) as usize).clamp(1, 4096);
    let Some((gh, gbase)) = m.ptr(ru64(&r.sys, p + 8)) else {
        return out;
    };
    let Some(gsd) = m.structs.get(&gh) else {
        return out;
    };
    let gsz = gsd.size as usize;
    if gsz == 0 {
        return out;
    }
    let Some(ctrl_m) = gsd.members.iter().find(|mm| mm.hash == hashes::SWISS_CTRL) else {
        return out;
    };
    let Some(slots_m) = gsd.members.iter().find(|mm| mm.hash == hashes::SWISS_SLOTS) else {
        return out;
    };
    let Some(slot_el) = gsd.members.get(slots_m.reference as usize) else {
        return out;
    };
    let slot_sh = slot_el.extra;
    let Some(slot_sd) = m.structs.get(&slot_sh) else {
        return out;
    };
    let ssz = slot_sd.size as usize;
    if ssz == 0 {
        return out;
    }
    let key_off = slot_sd.members.iter().find(|mm| mm.hash == hashes::ENTRY_KEY).map(|mm| mm.off as usize).unwrap_or(0);
    let item_off = slot_sd.members.iter().find(|mm| mm.hash == hashes::ENTRY_ITEM).map(|mm| mm.off as usize).unwrap_or(8);
    let slots_per_group = slots_m.extra.min(64) as usize;
    let ctrl_off = ctrl_m.off as usize;
    let slots_off = slots_m.off as usize;

    for g in 0..groups {
        let go = gbase + g * gsz;
        if go + gsz > r.sys.len() {
            break;
        }
        for s in 0..slots_per_group {
            let ctrl = ru8(&r.sys, go + ctrl_off + s);
            if ctrl >= 0x80 {
                continue;
            }
            let so = go + slots_off + s * ssz;
            if so + item_off + 8 > r.sys.len() {
                continue;
            }
            let key = ru32(&r.sys, so + key_off);
            if let Some((th, to)) = m.ptr(ru64(&r.sys, so + item_off)) {
                out.push((key, th, to));
            }
        }
    }
    out
}

/// Count occupied entries in a `t=0x75` Swiss hash map at byte offset `p`.
fn count_swiss_entries(m: &Meta, p: usize) -> usize {
    let r = m.r;
    if p + 16 > r.sys.len() {
        return 0;
    }
    let count = ru32(&r.sys, p + 4) as usize;
    if count > 0 && count < 100_000 {
        return count;
    }
    let groups = (ru32(&r.sys, p) as usize).clamp(1, 4096);
    let Some((gh, gbase)) = m.ptr(ru64(&r.sys, p + 8)) else {
        return 0;
    };
    let Some(gsd) = m.structs.get(&gh) else {
        return 0;
    };
    let gsz = gsd.size as usize;
    if gsz == 0 {
        return 0;
    }
    let Some(ctrl_m) = gsd.members.iter().find(|mm| mm.hash == hashes::SWISS_CTRL) else {
        return 0;
    };
    let ctrl_off = ctrl_m.off as usize;
    let n_ctrl = ctrl_m.extra.min(64) as usize;
    let mut total = 0usize;
    for g in 0..groups {
        let go = gbase + g * gsz;
        if go + gsz > r.sys.len() {
            break;
        }
        for s in 0..n_ctrl {
            if ru8(&r.sys, go + ctrl_off + s) < 0x80 {
                total += 1;
            }
        }
    }
    total
}

/// Human-readable classification for a `fwAnimSceneEventData` subclass hash.
pub fn event_kind_name(h: u32) -> &'static str {
    match h {
        eh::CAMERA_CUT => "CameraCut",
        eh::PLAY_CAMERA_ANIM => "PlayCameraAnim",
        eh::PLAY_ANIM => "PlayAnim",
        eh::PLAY_FACIAL_ANIM => "PlayFacialAnim",
        eh::SUBTITLE => "Subtitle",
        eh::AUDIO_TRIGGER => "AudioTrigger",
        eh::MUSIC => "Music",
        eh::SCREEN_OVERRIDE => "ScreenOverride",
        eh::LIGHT => "Light",
        eh::FADE => "Fade",
        eh::HIDE_ENTITY => "HideEntity",
        eh::FIRE_WEAPON => "FireWeapon",
        eh::TAG => "Tag",
        eh::EXPOSURE => "Exposure",
        eh::CONDITIONAL => "Conditional",
        eh::VARIATION => "Variation",
        eh::BREAKOUT => "Breakout",
        eh::SET_STRING => "SetString",
        eh::PED_DAMAGE => "PedDamage",
        eh::DECAL => "Decal",
        eh::FIXUP_ENTITY => "FixupEntity",
        eh::UNLOAD => "Unload",
        eh::SET_INT => "SetInt",
        _ => "Other",
    }
}

/// Entity counts and resolved 64-bit model asset IDs for one `CAnimScene`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AnimSceneEntities {
    pub total: usize,
    pub peds: usize,
    pub objects: usize,
    pub cameras: usize,
    pub vehicles: usize,
    pub other: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ped_model_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub object_model_ids: Vec<String>,
}

/// Decoded `CAnimScene` (`0x1ebddb5b`) record (either standalone or one entry
/// inside a `0x233fa41b` `CAnimSceneDictionary`).
#[derive(Debug, Clone, Serialize)]
pub struct AnimSceneRecord {
    /// Scene key hash (hex; from `0x233fa41b` slot key or `00000000` if unnamed).
    pub key_hash: String,
    /// Scene flags (`0x67d26872`).
    pub flags: u32,
    /// Optional world-space scene origin from `0xe19e0658` 4x4 matrix row 3.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_pos: Option<[f32; 3]>,
    pub entities: AnimSceneEntities,
    pub section_count: usize,
    pub event_count: usize,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub events_by_kind: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clip_dict_hashes: Vec<String>,
}

/// One decoded `0x233fa41b` dictionary or standalone `0x1ebddb5b` file.
#[derive(Debug, Clone, Serialize)]
pub struct AnimSceneFile {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    /// `"dict"` (`0x233fa41b`) or `"scene"` (`0x1ebddb5b`).
    pub kind: &'static str,
    pub capacity: usize,
    pub scene_count: usize,
    pub total_entities: usize,
    pub total_sections: usize,
    pub total_events: usize,
    pub scenes: Vec<AnimSceneRecord>,
}

fn walk_event_list(
    m: &Meta,
    list_off: usize,
    depth: usize,
    visited: &mut HashSet<usize>,
    total: &mut usize,
    by_kind: &mut BTreeMap<String, usize>,
    clip_dicts: &mut HashSet<u32>,
) {
    if depth > 16 || !visited.insert(list_off) {
        return;
    }
    let Some(sd) = m.structs.get(&hashes::EVENT_LIST_STRUCT) else {
        return;
    };
    let Some(arr_m) = sd.members.iter().find(|mm| mm.ty == 0x5c || mm.ty == 0x52) else {
        return;
    };
    let ap = list_off + arr_m.off as usize;
    let (n, ptr_val) = if arr_m.ty == 0x5c {
        if ap + 16 > m.r.sys.len() {
            return;
        }
        (ru32(&m.r.sys, ap) as usize, ru64(&m.r.sys, ap + 8))
    } else {
        if ap + 10 > m.r.sys.len() {
            return;
        }
        (ru16(&m.r.sys, ap + 8) as usize, ru64(&m.r.sys, ap))
    };
    if n == 0 || n > 100_000 {
        return;
    }
    let Some((_, base)) = m.ptr(ptr_val) else {
        return;
    };
    for i in 0..n {
        let ep = base + i * 8;
        if ep + 8 > m.r.sys.len() {
            break;
        }
        let Some((ev_sh, ev_off)) = m.ptr(ru64(&m.r.sys, ep)) else {
            continue;
        };
        *total += 1;
        let kind = event_kind_name(ev_sh);
        let label = if kind == "Other" {
            format!("0x{ev_sh:08x}")
        } else {
            kind.to_string()
        };
        *by_kind.entry(label).or_default() += 1;

        // Extract clip dictionary hash on PlayAnim / PlayFacialAnim events.
        if ev_sh == eh::PLAY_ANIM || ev_sh == eh::PLAY_FACIAL_ANIM {
            if let Some(cm_off) = member_off(m, ev_sh, eh::CLIP_MEMBER) {
                let cd_off = member_off(m, eh::CLIP_STRUCT, eh::CLIP_DICT).unwrap_or(0);
                let h = ru32(&m.r.sys, ev_off + cm_off + cd_off);
                if h != 0 {
                    clip_dicts.insert(h);
                }
            }
        }

        // Recurse into child event list (`0x88095688`, typically at +0x08).
        if let Some(child_m_off) = member_off(m, ev_sh, hashes::CHILD_EVENT_LIST) {
            if let Some((ch_sh, ch_off)) = m.ptr(ru64(&m.r.sys, ev_off + child_m_off)) {
                if ch_sh == hashes::EVENT_LIST_STRUCT {
                    walk_event_list(m, ch_off, depth + 1, visited, total, by_kind, clip_dicts);
                }
            }
        }
    }
}

/// Decode one `0x1ebddb5b` (`CAnimScene`) instance at byte offset `scene_off`.
pub fn decode_scene_at(m: &Meta, scene_off: usize, key_hash: u32) -> AnimSceneRecord {
    let r = m.r;

    // Origin matrix (`0xa176f880` -> `0xe19e0658` -> `0x31e3ad46` 4x4 matrix).
    let origin_pos = member_off(m, ANIM_SCENE_ROOT, hashes::ORIGIN_WRAP).and_then(|ow| {
        let mo = member_off(m, hashes::ORIGIN_STRUCT, hashes::ORIGIN_MATRIX).unwrap_or(0x10);
        let pos_off = scene_off + ow + mo + 0x30;
        if pos_off + 12 <= r.sys.len() {
            let p = rvec3(&r.sys, pos_off);
            is_finite_nonzero(p).then_some(p)
        } else {
            None
        }
    });

    // Scene flags (`0x67d26872`).
    let flags = member_off(m, ANIM_SCENE_ROOT, hashes::FLAGS)
        .map(|fo| ru32(&r.sys, scene_off + fo))
        .unwrap_or(0);

    // Entities (`0xccab9307` `t=0x75` Swiss map).
    let mut entities = AnimSceneEntities::default();
    let mut ped_ids: HashSet<u64> = HashSet::new();
    let mut obj_ids: HashSet<u64> = HashSet::new();
    if let Some(eo) = member_off(m, ANIM_SCENE_ROOT, hashes::ENTITIES_MAP) {
        let ped_model_off = member_off(m, ch::PED, ch::PED_MODEL);
        let obj_model_ptr_off = member_off(m, ch::OBJECT, ch::OBJECT_MODEL);
        let model_rec_name_off = member_off(m, ch::MODEL_REC, ch::MODEL_NAME);

        for (_k, th, to) in walk_swiss_ptr_map(m, scene_off + eo) {
            entities.total += 1;
            match th {
                ch::PED => {
                    entities.peds += 1;
                    if let Some(pm) = ped_model_off {
                        let id = ru64(&r.sys, to + pm);
                        if id != 0 {
                            ped_ids.insert(id);
                        }
                    }
                }
                ch::OBJECT => {
                    entities.objects += 1;
                    if let (Some(op), Some(mn)) = (obj_model_ptr_off, model_rec_name_off) {
                        if let Some((mh, mo)) = m.ptr(ru64(&r.sys, to + op)) {
                            if mh == ch::MODEL_REC {
                                let id = ru64(&r.sys, mo + mn);
                                if id != 0 {
                                    obj_ids.insert(id);
                                }
                            }
                        }
                    }
                }
                ch::CAMERA => entities.cameras += 1,
                hashes::VEHICLE_ENTITY => entities.vehicles += 1,
                _ => entities.other += 1,
            }
        }
    }
    let mut ped_v: Vec<u64> = ped_ids.into_iter().collect();
    ped_v.sort_unstable();
    entities.ped_model_ids = ped_v.into_iter().map(|id| format!("{id:016x}")).collect();
    let mut obj_v: Vec<u64> = obj_ids.into_iter().collect();
    obj_v.sort_unstable();
    entities.object_model_ids = obj_v.into_iter().map(|id| format!("{id:016x}")).collect();

    // Events: root event list + every section's event list.
    let mut visited_lists: HashSet<usize> = HashSet::new();
    let mut event_count = 0usize;
    let mut events_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    let mut clip_dicts: HashSet<u32> = HashSet::new();

    if let Some(el_off) = member_off(m, ANIM_SCENE_ROOT, hashes::EVENT_LIST_MEMBER) {
        walk_event_list(m, scene_off + el_off, 0, &mut visited_lists, &mut event_count, &mut events_by_kind, &mut clip_dicts);
    }

    // Sections (`0x32c69aae` `t=0x75` Swiss map).
    let mut section_count = 0usize;
    if let Some(so) = member_off(m, ANIM_SCENE_ROOT, hashes::SECTIONS_MAP) {
        let sec_el_off = member_off(m, hashes::SECTION_STRUCT, hashes::EVENT_LIST_MEMBER);
        for (_k, th, to) in walk_swiss_ptr_map(m, scene_off + so) {
            section_count += 1;
            if th == hashes::SECTION_STRUCT {
                if let Some(el_o) = sec_el_off {
                    walk_event_list(m, to + el_o, 0, &mut visited_lists, &mut event_count, &mut events_by_kind, &mut clip_dicts);
                }
            }
        }
    }

    let mut cd_v: Vec<u32> = clip_dicts.into_iter().collect();
    cd_v.sort_unstable();

    AnimSceneRecord {
        key_hash: format!("{key_hash:08x}"),
        flags,
        origin_pos,
        entities,
        section_count,
        event_count,
        events_by_kind,
        clip_dict_hashes: cd_v.into_iter().map(|h| format!("{h:08x}")).collect(),
    }
}

/// Root `(struct_hash, byte_offset)` of a `0x7a` resource for animation scene
/// dictionaries (`0x233fa41b`), streaming prefetch manifests (`0xa6a75949`),
/// or standalone animation scenes (`0x1ebddb5b`).
///
/// Checks explicit known root block hashes first because `Meta::root_block()`
/// picks the first unreferenced block in block-table order, which can land on
/// an unreferenced event or Swiss-group block before the true root.
pub fn root_struct_and_offset(m: &Meta) -> Option<(u32, usize)> {
    for want in [ANIM_SCENE_DICT_ROOT, PREFETCH_MANIFEST_ROOT, ANIM_SCENE_ROOT] {
        if let Some(&(_, _, o)) = m.blocks.iter().find(|&&(h, _, o)| h == want && o != usize::MAX) {
            return Some((want, o));
        }
    }
    m.root_block()
}

/// Root struct hash of a `0x7a` resource (fast check without walking fields).
pub fn root_struct_hash(m: &Meta) -> Option<u32> {
    root_struct_and_offset(m).map(|(h, _)| h)
}

/// Parse a `0x233fa41b` (`CAnimSceneDictionary`) or standalone `0x1ebddb5b`
/// (`CAnimScene`) `0x7a` meta resource.
pub fn parse_anim_scene_file(archive: &str, entry_id: &str, offset: u64, m: &Meta) -> Result<AnimSceneFile> {
    let (root_h, root_off) = root_struct_and_offset(m).ok_or_else(|| anyhow::anyhow!("missing root block"))?;

    let mut scenes = Vec::new();
    let (kind, capacity) = match root_h {
        ANIM_SCENE_DICT_ROOT => {
            let map_off = member_off(m, ANIM_SCENE_DICT_ROOT, hashes::DICT_SCENES).unwrap_or(0);
            let mp = root_off + map_off;
            if mp + 16 > m.r.sys.len() {
                bail!("truncated 0x233fa41b root");
            }
            let cap = ru32(&m.r.sys, mp) as usize;
            let count = ru32(&m.r.sys, mp + 4) as usize;
            if cap > 200_000 {
                bail!("implausible 0x233fa41b capacity {cap}");
            }
            if count > 0 {
                let Some((eh, base)) = m.ptr(ru64(&m.r.sys, mp + 8)) else {
                    bail!("unresolvable 0x233fa41b map pointer");
                };
                let esd = m.structs.get(&eh).ok_or_else(|| anyhow::anyhow!("missing entry struct 0x{eh:08x}"))?;
                let esz = esd.size as usize;
                if esz == 0 {
                    bail!("zero-sized entry struct 0x{eh:08x}");
                }
                let key_off = esd.members.iter().find(|mm| mm.hash == hashes::ENTRY_KEY).map(|mm| mm.off as usize).unwrap_or(0);
                let item_off = esd.members.iter().find(|mm| mm.hash == hashes::ENTRY_ITEM).map(|mm| mm.off as usize).unwrap_or(16);
                for i in 0..cap {
                    let eo = base + i * esz;
                    if eo + esz > m.r.sys.len() {
                        break;
                    }
                    let key = ru32(&m.r.sys, eo + key_off);
                    if key == 0 {
                        continue;
                    }
                    scenes.push(decode_scene_at(m, eo + item_off, key));
                }
            }
            ("dict", cap)
        }
        ANIM_SCENE_ROOT => {
            // Standalone CAnimScene; key_hash defaults to first state hash if present.
            let first_state = m.objects(ch::STATE).first().and_then(|&so| {
                member_off(m, ch::STATE, crate::names::joaat_exact("name")).map(|no| ru32(&m.r.sys, so + no))
            }).unwrap_or(0);
            scenes.push(decode_scene_at(m, root_off, first_state));
            ("scene", 1)
        }
        other => bail!("unexpected root struct 0x{other:08x}"),
    };

    let total_entities = scenes.iter().map(|s| s.entities.total).sum();
    let total_sections = scenes.iter().map(|s| s.section_count).sum();
    let total_events = scenes.iter().map(|s| s.event_count).sum();

    Ok(AnimSceneFile {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: format!("{offset:x}"),
        kind,
        capacity,
        scene_count: scenes.len(),
        total_entities,
        total_sections,
        total_events,
        scenes,
    })
}

/// One per-step streaming snapshot (`0x2014d6da`, `496 B`) in a prefetch manifest.
#[derive(Debug, Clone, Serialize)]
pub struct PrefetchFrame {
    pub camera_pos: [f32; 3],
    pub camera_forward: [f32; 3],
    pub anchor_pos: [f32; 3],
    /// Asset IDs requested (loaded) on each of the 10 paired channels.
    pub channel_loads: [u32; 10],
    /// Asset IDs released (unloaded) on each of the 10 paired channels.
    pub channel_unloads: [u32; 10],
    /// Occupied entries in the 4 inline `0xaabdfed7` sub-maps.
    pub submap_entries: [u32; 4],
}

/// One section (`0x113a5d70`, `32 B`) in a cutscene prefetch manifest.
#[derive(Debug, Clone, Serialize)]
pub struct PrefetchSection {
    pub name_hash: String,
    pub id_hash: String,
    pub flags: [u8; 2],
    pub step_s: f32,
    pub frame_count: usize,
    pub frames: Vec<PrefetchFrame>,
}

/// Decoded cutscene / mission streaming prefetch manifest (`0xa6a75949`).
#[derive(Debug, Clone, Serialize)]
pub struct PrefetchManifest {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    pub scene_hash: String,
    pub duration_s: f32,
    pub flag: u8,
    pub section_count: usize,
    pub frame_count: usize,
    pub channel_loads: [u64; 10],
    pub channel_unloads: [u64; 10],
    pub total_loads: u64,
    pub total_unloads: u64,
    pub balanced: bool,
    pub unique_asset_ids: usize,
    pub camera_path_length_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_bbox: Option<([f32; 3], [f32; 3])>,
    pub sections: Vec<PrefetchSection>,
}

/// Parse a `0xa6a75949` streaming prefetch manifest `0x7a` resource.
pub fn parse_prefetch_manifest(archive: &str, entry_id: &str, offset: u64, m: &Meta) -> Result<PrefetchManifest> {
    let (root_h, root_off) = root_struct_and_offset(m).ok_or_else(|| anyhow::anyhow!("missing root block"))?;
    if root_h != PREFETCH_MANIFEST_ROOT {
        bail!("expected root 0x{PREFETCH_MANIFEST_ROOT:08x}, got 0x{root_h:08x}");
    }
    let r = m.r;
    let scene_hash = ru32(&r.sys, root_off + member_off(m, PREFETCH_MANIFEST_ROOT, hashes::PF_SCENE_HASH).unwrap_or(0));
    let duration_s = rf32(&r.sys, root_off + member_off(m, PREFETCH_MANIFEST_ROOT, hashes::PF_DURATION).unwrap_or(4));
    let flag = ru8(&r.sys, root_off + member_off(m, PREFETCH_MANIFEST_ROOT, hashes::PF_FLAG).unwrap_or(8));
    let secs_arr_off = root_off + member_off(m, PREFETCH_MANIFEST_ROOT, hashes::PF_SECTIONS).unwrap_or(0x10);

    let sec_sz = m.structs.get(&hashes::PF_SECTION_STRUCT).map(|s| s.size as usize).unwrap_or(32);
    let frm_sz = m.structs.get(&hashes::PF_FRAME_STRUCT).map(|s| s.size as usize).unwrap_or(496);

    let sec_frames_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_FRAMES).unwrap_or(0x00);
    let sec_name_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_NAME).unwrap_or(0x10);
    let sec_id_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_ID).unwrap_or(0x14);
    let sec_f0_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_FLAG0).unwrap_or(0x18);
    let sec_f1_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_FLAG1).unwrap_or(0x19);
    let sec_step_off = member_off(m, hashes::PF_SECTION_STRUCT, hashes::PF_SECTION_STEP).unwrap_or(0x1c);

    let cam_pos_off = member_off(m, hashes::PF_FRAME_STRUCT, hashes::PF_CAM_POS).unwrap_or(0x1c0);
    let cam_fwd_off = member_off(m, hashes::PF_FRAME_STRUCT, hashes::PF_CAM_FWD).unwrap_or(0x1d0);
    let anchor_off = member_off(m, hashes::PF_FRAME_STRUCT, hashes::PF_ANCHOR_POS).unwrap_or(0x1e0);
    let submap_data_off = member_off(m, hashes::PF_SUBMAP_STRUCT, hashes::PF_SUBMAP_DATA).unwrap_or(8);

    let ch_offs: [(usize, usize); 10] = std::array::from_fn(|i| {
        let (lh, uh, dl, du, _) = PREFETCH_CHANNELS[i];
        (
            member_off(m, hashes::PF_FRAME_STRUCT, lh).unwrap_or(dl),
            member_off(m, hashes::PF_FRAME_STRUCT, uh).unwrap_or(du),
        )
    });
    let sm_offs: [usize; 4] = std::array::from_fn(|i| {
        let (h, def) = PREFETCH_SUBMAP_MEMBERS[i];
        member_off(m, hashes::PF_FRAME_STRUCT, h).unwrap_or(def)
    });

    let sec_cnt = ru16(&r.sys, secs_arr_off + 8) as usize;
    let mut sections = Vec::with_capacity(sec_cnt);
    let mut channel_loads = [0u64; 10];
    let mut channel_unloads = [0u64; 10];
    let mut unique_assets: HashSet<u64> = HashSet::new();
    let mut total_frames = 0usize;
    let mut path_len = 0.0f32;
    let mut prev_cam: Option<[f32; 3]> = None;
    let mut bb_min = [f32::INFINITY; 3];
    let mut bb_max = [f32::NEG_INFINITY; 3];
    let mut any_cam = false;

    if sec_cnt > 0 {
        if let Some((_, sbase)) = m.ptr(ru64(&r.sys, secs_arr_off)) {
            for si in 0..sec_cnt {
                let so = sbase + si * sec_sz;
                if so + sec_sz > r.sys.len() {
                    break;
                }
                let name_hash = ru32(&r.sys, so + sec_name_off);
                let id_hash = ru32(&r.sys, so + sec_id_off);
                let flags = [ru8(&r.sys, so + sec_f0_off), ru8(&r.sys, so + sec_f1_off)];
                let step_s = rf32(&r.sys, so + sec_step_off);
                let fa = so + sec_frames_off;
                let frm_cnt = ru16(&r.sys, fa + 8) as usize;
                let mut frames = Vec::with_capacity(frm_cnt);

                if frm_cnt > 0 {
                    if let Some((_, fbase)) = m.ptr(ru64(&r.sys, fa)) {
                        for fi in 0..frm_cnt {
                            let fo = fbase + fi * frm_sz;
                            if fo + frm_sz > r.sys.len() {
                                break;
                            }
                            let camera_pos = rvec3(&r.sys, fo + cam_pos_off);
                            let camera_forward = rvec3(&r.sys, fo + cam_fwd_off);
                            let anchor_pos = rvec3(&r.sys, fo + anchor_off);

                            if is_finite_nonzero(camera_pos) {
                                any_cam = true;
                                for k in 0..3 {
                                    bb_min[k] = bb_min[k].min(camera_pos[k]);
                                    bb_max[k] = bb_max[k].max(camera_pos[k]);
                                }
                                if let Some(prev) = prev_cam {
                                    let d = dist3(prev, camera_pos);
                                    if d.is_finite() {
                                        path_len += d;
                                    }
                                }
                                prev_cam = Some(camera_pos);
                            }

                            let mut fl = [0u32; 10];
                            let mut fu = [0u32; 10];
                            for ci in 0..10 {
                                let (lo, uo) = ch_offs[ci];
                                let lc = ru16(&r.sys, fo + lo + 8) as usize;
                                let uc = ru16(&r.sys, fo + uo + 8) as usize;
                                fl[ci] = lc as u32;
                                fu[ci] = uc as u32;
                                channel_loads[ci] += lc as u64;
                                channel_unloads[ci] += uc as u64;
                                if lc > 0 {
                                    if let Some((_, ab)) = m.ptr(ru64(&r.sys, fo + lo)) {
                                        for ai in 0..lc {
                                            if ab + (ai + 1) * 8 <= r.sys.len() {
                                                let aid = ru64(&r.sys, ab + ai * 8);
                                                if aid != 0 {
                                                    unique_assets.insert(aid);
                                                }
                                            }
                                        }
                                    }
                                }
                                if uc > 0 {
                                    if let Some((_, ab)) = m.ptr(ru64(&r.sys, fo + uo)) {
                                        for ai in 0..uc {
                                            if ab + (ai + 1) * 8 <= r.sys.len() {
                                                let aid = ru64(&r.sys, ab + ai * 8);
                                                if aid != 0 {
                                                    unique_assets.insert(aid);
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            let mut sm = [0u32; 4];
                            for si2 in 0..4 {
                                sm[si2] = count_swiss_entries(m, fo + sm_offs[si2] + submap_data_off) as u32;
                            }

                            frames.push(PrefetchFrame {
                                camera_pos,
                                camera_forward,
                                anchor_pos,
                                channel_loads: fl,
                                channel_unloads: fu,
                                submap_entries: sm,
                            });
                        }
                    }
                }
                total_frames += frames.len();
                sections.push(PrefetchSection {
                    name_hash: format!("{name_hash:08x}"),
                    id_hash: format!("{id_hash:08x}"),
                    flags,
                    step_s,
                    frame_count: frames.len(),
                    frames,
                });
            }
        }
    }

    let total_loads: u64 = channel_loads.iter().sum();
    let total_unloads: u64 = channel_unloads.iter().sum();
    let balanced = channel_loads == channel_unloads;

    Ok(PrefetchManifest {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: format!("{offset:x}"),
        scene_hash: format!("{scene_hash:08x}"),
        duration_s,
        flag,
        section_count: sections.len(),
        frame_count: total_frames,
        channel_loads,
        channel_unloads,
        total_loads,
        total_unloads,
        balanced,
        unique_asset_ids: unique_assets.len(),
        camera_path_length_m: path_len,
        camera_bbox: any_cam.then_some((bb_min, bb_max)),
        sections,
    })
}

/// Summary statistics across an archive scan.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AnimScenesSummary {
    pub archive: String,
    pub dict_files: usize,
    pub dict_scenes: usize,
    pub standalone_scene_files: usize,
    pub total_scenes: usize,
    pub total_entities: usize,
    pub total_peds: usize,
    pub total_objects: usize,
    pub total_cameras: usize,
    pub total_vehicles: usize,
    pub total_sections: usize,
    pub total_events: usize,
    pub scenes_with_origin: usize,
    pub events_by_kind: BTreeMap<String, usize>,
    pub prefetch_files: usize,
    pub prefetch_sections: usize,
    pub prefetch_frames: usize,
    pub prefetch_total_loads: u64,
    pub prefetch_total_unloads: u64,
    pub prefetch_balanced_files: usize,
    pub prefetch_channel_loads: BTreeMap<String, u64>,
    pub prefetch_total_camera_km: f64,
    pub scene_failures: usize,
    pub prefetch_failures: usize,
}

/// Scan an archive (`anim.rpf` or `pack/story000/story000.rpf`) in parallel for
/// `0x233fa41b` dictionaries, `0x1ebddb5b` standalone scenes, and `0xa6a75949`
/// streaming prefetch manifests.
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<(AnimScenesSummary, Vec<AnimSceneFile>, Vec<PrefetchManifest>)> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;
    let todo: Vec<&scan::Entry> = ix
        .entries
        .iter()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a" && !e.streams.is_empty())
        .collect();

    enum Item {
        Scene(AnimSceneFile),
        Prefetch(PrefetchManifest),
        SceneFail,
        PrefetchFail,
    }

    let items: Vec<Item> = todo
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_meta(&archive.path, e).ok()?;
            let m = Meta::parse(&r)?;
            match root_struct_hash(&m)? {
                ANIM_SCENE_DICT_ROOT | ANIM_SCENE_ROOT => match parse_anim_scene_file(&archive.id, &e.id, e.off, &m) {
                    Ok(f) => Some(Item::Scene(f)),
                    Err(_) => Some(Item::SceneFail),
                },
                PREFETCH_MANIFEST_ROOT => match parse_prefetch_manifest(&archive.id, &e.id, e.off, &m) {
                    Ok(p) => Some(Item::Prefetch(p)),
                    Err(_) => Some(Item::PrefetchFail),
                },
                _ => None,
            }
        })
        .collect();

    let mut summary = AnimScenesSummary { archive: archive.id.clone(), ..Default::default() };
    let mut scene_files = Vec::new();
    let mut prefetches = Vec::new();
    let mut ch_totals = [0u64; 10];
    let mut cam_m = 0.0f64;

    for it in items {
        match it {
            Item::Scene(f) => {
                if f.kind == "dict" {
                    summary.dict_files += 1;
                    summary.dict_scenes += f.scene_count;
                } else {
                    summary.standalone_scene_files += 1;
                }
                summary.total_scenes += f.scene_count;
                summary.total_entities += f.total_entities;
                summary.total_sections += f.total_sections;
                summary.total_events += f.total_events;
                for s in &f.scenes {
                    summary.total_peds += s.entities.peds;
                    summary.total_objects += s.entities.objects;
                    summary.total_cameras += s.entities.cameras;
                    summary.total_vehicles += s.entities.vehicles;
                    if s.origin_pos.is_some() {
                        summary.scenes_with_origin += 1;
                    }
                    for (k, &v) in &s.events_by_kind {
                        *summary.events_by_kind.entry(k.clone()).or_default() += v;
                    }
                }
                scene_files.push(f);
            }
            Item::Prefetch(p) => {
                summary.prefetch_files += 1;
                summary.prefetch_sections += p.section_count;
                summary.prefetch_frames += p.frame_count;
                summary.prefetch_total_loads += p.total_loads;
                summary.prefetch_total_unloads += p.total_unloads;
                if p.balanced {
                    summary.prefetch_balanced_files += 1;
                }
                for i in 0..10 {
                    ch_totals[i] += p.channel_loads[i];
                }
                cam_m += p.camera_path_length_m as f64;
                prefetches.push(p);
            }
            Item::SceneFail => summary.scene_failures += 1,
            Item::PrefetchFail => summary.prefetch_failures += 1,
        }
    }

    for (i, (_, _, _, _, name)) in PREFETCH_CHANNELS.iter().enumerate() {
        summary.prefetch_channel_loads.insert((*name).to_string(), ch_totals[i]);
    }
    summary.prefetch_total_camera_km = (cam_m / 1000.0 * 100.0).round() / 100.0;
    scene_files.sort_by(|a, b| a.offset.cmp(&b.offset));
    prefetches.sort_by(|a, b| a.offset.cmp(&b.offset));

    Ok((summary, scene_files, prefetches))
}

/// Export cutscene prefetch manifests (`0xa6a75949`) as a GeoJSON
/// `FeatureCollection` of 3D camera trajectory `LineString`s (or `Point`s when
/// a manifest has a single valid camera frame).
pub fn prefetch_to_geojson(prefetches: &[PrefetchManifest]) -> Value {
    let mut features = Vec::new();
    for p in prefetches {
        let coords: Vec<Value> = p
            .sections
            .iter()
            .flat_map(|s| s.frames.iter())
            .filter(|f| is_finite_nonzero(f.camera_pos))
            .map(|f| json!([f.camera_pos[0], f.camera_pos[1], f.camera_pos[2]]))
            .collect();
        if coords.is_empty() {
            continue;
        }
        let geom = if coords.len() == 1 {
            json!({ "type": "Point", "coordinates": coords[0] })
        } else {
            json!({ "type": "LineString", "coordinates": coords })
        };
        features.push(json!({
            "type": "Feature",
            "geometry": geom,
            "properties": {
                "entry_id": p.entry_id,
                "offset": p.offset,
                "scene_hash": p.scene_hash,
                "duration_s": p.duration_s,
                "sections": p.section_count,
                "frames": p.frame_count,
                "total_loads": p.total_loads,
                "unique_asset_ids": p.unique_asset_ids,
                "balanced": p.balanced,
                "camera_path_length_m": p.camera_path_length_m,
            }
        }));
    }
    json!({
        "type": "FeatureCollection",
        "features": features,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal synthetic `0DRPz` (`0x7a`) `Resource` from struct defs
    /// and instance blocks (all in system memory, `0x5000_0000` base).
    struct Synth7a {
        sys: Vec<u8>,
        structs: Vec<(u32, u32, Vec<(u32, u32, u8, u8, u16, u32)>)>,
        blocks: Vec<(u32, Vec<u8>)>,
        root_block_1based: u32,
    }

    impl Synth7a {
        fn new(root_block_1based: u32) -> Self {
            Self { sys: Vec::new(), structs: Vec::new(), blocks: Vec::new(), root_block_1based }
        }
        fn add_struct(&mut self, hash: u32, size: u32, members: Vec<(u32, u32, u8, u8, u16, u32)>) {
            self.structs.push((hash, size, members));
        }
        fn add_block(&mut self, hash: u32, data: Vec<u8>) -> u32 {
            self.blocks.push((hash, data));
            self.blocks.len() as u32
        }
        fn pool_ref(block_1based: u32, byte_off: u32) -> u64 {
            ((byte_off as u64) << 20) | (block_1based as u64)
        }
        fn build(mut self) -> Resource {
            // Reserve 0x60-byte header
            self.sys.resize(0x60, 0);
            self.sys[0x10..0x15].copy_from_slice(b"0DRPz");
            self.sys[0x20..0x24].copy_from_slice(&self.root_block_1based.to_le_bytes());

            // Write member arrays first, record offsets
            let mut m_offs = Vec::new();
            for (_, _, mems) in &self.structs {
                while self.sys.len() % 16 != 0 {
                    self.sys.push(0);
                }
                let mo = self.sys.len() as u64;
                for &(mh, moff, mt, msub, mref, mext) in mems {
                    self.sys.extend_from_slice(&mh.to_le_bytes());
                    self.sys.extend_from_slice(&moff.to_le_bytes());
                    self.sys.push(mt);
                    self.sys.push(msub);
                    self.sys.extend_from_slice(&mref.to_le_bytes());
                    self.sys.extend_from_slice(&mext.to_le_bytes());
                }
                m_offs.push(mo);
            }

            // Struct table (32 B each)
            while self.sys.len() % 16 != 0 {
                self.sys.push(0);
            }
            let st_off = self.sys.len() as u64;
            for (i, &(sh, ssz, ref mems)) in self.structs.iter().enumerate() {
                self.sys.extend_from_slice(&sh.to_le_bytes());
                self.sys.extend_from_slice(&0u32.to_le_bytes());
                self.sys.extend_from_slice(&0u32.to_le_bytes());
                self.sys.extend_from_slice(&0u32.to_le_bytes());
                self.sys.extend_from_slice(&(0x5000_0000u64 | m_offs[i]).to_le_bytes());
                self.sys.extend_from_slice(&ssz.to_le_bytes());
                self.sys.extend_from_slice(&0u16.to_le_bytes());
                self.sys.extend_from_slice(&(mems.len() as u16).to_le_bytes());
            }

            // Write block payloads
            let mut b_offs = Vec::new();
            for (_, data) in &self.blocks {
                while self.sys.len() % 16 != 0 {
                    self.sys.push(0);
                }
                b_offs.push(self.sys.len() as u64);
                self.sys.extend_from_slice(data);
            }

            // Instance block table (16 B each)
            while self.sys.len() % 16 != 0 {
                self.sys.push(0);
            }
            let it_off = self.sys.len() as u64;
            for (i, &(bh, ref data)) in self.blocks.iter().enumerate() {
                self.sys.extend_from_slice(&bh.to_le_bytes());
                self.sys.extend_from_slice(&(data.len() as u32).to_le_bytes());
                self.sys.extend_from_slice(&(0x5000_0000u64 | b_offs[i]).to_le_bytes());
            }

            // Patch header pointers & counts
            self.sys[0x28..0x30].copy_from_slice(&(0x5000_0000u64 | st_off).to_le_bytes());
            self.sys[0x38..0x40].copy_from_slice(&(0x5000_0000u64 | it_off).to_le_bytes());
            self.sys[0x48..0x4a].copy_from_slice(&(self.structs.len() as u16).to_le_bytes());
            self.sys[0x4a..0x4c].copy_from_slice(&0u16.to_le_bytes());
            self.sys[0x4c..0x4e].copy_from_slice(&(self.blocks.len() as u16).to_le_bytes());

            Resource { sys: self.sys, gfx: Vec::new(), gfx_base: 0 }
        }
    }

    #[test]
    fn parses_synthetic_anim_scene_dict_and_events() -> Result<()> {
        let mut s = Synth7a::new(1);
        // Structs
        s.add_struct(ANIM_SCENE_DICT_ROOT, 16, vec![(hashes::DICT_SCENES, 0, 0x73, 0, 0, 0)]);
        s.add_struct(0x100, 368, vec![
            (hashes::ENTRY_KEY, 0, 0x4a, 0, 0, 0),
            (hashes::ENTRY_ITEM, 16, 0x05, 0, 0, ANIM_SCENE_ROOT),
        ]);
        s.add_struct(hashes::ORIGIN_STRUCT, 0x50, vec![(hashes::ORIGIN_MATRIX, 0x10, 0x36, 0, 0, 0)]);
        s.add_struct(hashes::EVENT_LIST_STRUCT, 24, vec![
            (0x100, 0, 0x07, 0, 0, 0),
            (hashes::EVENT_LIST_MEMBER, 8, 0x5c, 0, 0, 0),
        ]);
        s.add_struct(eh::PLAY_ANIM, 64, vec![
            (hashes::CHILD_EVENT_LIST, 8, 0x07, 0, 0, 0),
            (eh::CLIP_MEMBER, 32, 0x05, 0, 0, eh::CLIP_STRUCT),
        ]);
        s.add_struct(eh::CLIP_STRUCT, 16, vec![(eh::CLIP_DICT, 0, 0x4a, 0, 0, 0)]);
        s.add_struct(ch::PED, 64, vec![(ch::PED_MODEL, 16, 0x4f, 0, 0, 0)]);
        s.add_struct(0x101, 16, vec![
            (hashes::ENTRY_KEY, 0, 0x4a, 0, 0, 0),
            (hashes::ENTRY_ITEM, 8, 0x07, 0, 0, 0),
        ]);
        s.add_struct(0x102, 272, vec![
            (hashes::SWISS_CTRL, 0, 0x50, 0, 0, 16),
            (0x100, 0, 0x05, 0, 0, 0x101),
            (hashes::SWISS_SLOTS, 16, 0x50, 0, 1, 16),
        ]);
        s.add_struct(ANIM_SCENE_ROOT, 352, vec![
            (hashes::ORIGIN_WRAP, 0x10, 0x05, 0, 0, hashes::ORIGIN_STRUCT),
            (hashes::ENTITIES_MAP, 0x88, 0x75, 0, 0, 0),
            (hashes::EVENT_LIST_MEMBER, 0xb8, 0x05, 0, 0, hashes::EVENT_LIST_STRUCT),
            (hashes::FLAGS, 0x158, 0x65, 0, 32, 0),
        ]);

        // Block 1: root 0x233fa41b (cap=4, count=1, ptr -> blk 2)
        let mut root_b = vec![0u8; 16];
        root_b[0..4].copy_from_slice(&4u32.to_le_bytes());
        root_b[4..8].copy_from_slice(&1u32.to_le_bytes());
        root_b[8..16].copy_from_slice(&Synth7a::pool_ref(2, 0).to_le_bytes());
        assert_eq!(s.add_block(ANIM_SCENE_DICT_ROOT, root_b), 1);

        // Block 2: 4 slots of 0x100 (368 B each); populate slot 2 with key 0x1234_5678
        let mut dict_b = vec![0u8; 4 * 368];
        let slot = 2 * 368;
        dict_b[slot..slot + 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        let sc = slot + 16;
        // Origin pos at sc + 0x10 + 0x10 + 0x30 = sc + 0x50
        dict_b[sc + 0x50..sc + 0x54].copy_from_slice(&100.5f32.to_le_bytes());
        dict_b[sc + 0x54..sc + 0x58].copy_from_slice(&(-42.25f32).to_le_bytes());
        dict_b[sc + 0x58..sc + 0x5c].copy_from_slice(&7.0f32.to_le_bytes());
        // Entities Swiss map at sc + 0x88: groups=1, count=1, ptr -> blk 3
        dict_b[sc + 0x88..sc + 0x8c].copy_from_slice(&1u32.to_le_bytes());
        dict_b[sc + 0x8c..sc + 0x90].copy_from_slice(&1u32.to_le_bytes());
        dict_b[sc + 0x90..sc + 0x98].copy_from_slice(&Synth7a::pool_ref(3, 0).to_le_bytes());
        // Root event list at sc + 0xb8: t=0x5c at +8 -> count=1, cap=1, ptr -> blk 5
        dict_b[sc + 0xc0..sc + 0xc4].copy_from_slice(&1u32.to_le_bytes());
        dict_b[sc + 0xc4..sc + 0xc8].copy_from_slice(&1u32.to_le_bytes());
        dict_b[sc + 0xc8..sc + 0xd0].copy_from_slice(&Synth7a::pool_ref(5, 0).to_le_bytes());
        // Flags at sc + 0x158
        dict_b[sc + 0x158..sc + 0x15c].copy_from_slice(&0x2au32.to_le_bytes());
        assert_eq!(s.add_block(0x100, dict_b), 2);

        // Block 3: Swiss group 0x102 (16 ctrl bytes = 0x80 empty except slot 0 = 0x11 occupied -> blk 4 ped)
        let mut grp = vec![0x80u8; 272];
        grp[0] = 0x11;
        grp[16..20].copy_from_slice(&0xaaaa_bbbbu32.to_le_bytes());
        grp[24..32].copy_from_slice(&Synth7a::pool_ref(4, 0).to_le_bytes());
        assert_eq!(s.add_block(0x102, grp), 3);

        // Block 4: ped 0x64d97283 with model id 0xdead_beef_cafe_0001
        let mut ped = vec![0u8; 64];
        ped[16..24].copy_from_slice(&0xdead_beef_cafe_0001u64.to_le_bytes());
        assert_eq!(s.add_block(ch::PED, ped), 4);

        // Block 5: event pointer array pointing to blk 6 (PlayAnim)
        let ev_arr = Synth7a::pool_ref(6, 0).to_le_bytes().to_vec();
        assert_eq!(s.add_block(0x07, ev_arr), 5);

        // Block 6: PlayAnim event with clip dict 0x5566_7788
        let mut ev = vec![0u8; 64];
        ev[32..36].copy_from_slice(&0x5566_7788u32.to_le_bytes());
        assert_eq!(s.add_block(eh::PLAY_ANIM, ev), 6);

        let res = s.build();
        let meta = Meta::parse(&res).expect("meta parse");
        assert_eq!(root_struct_hash(&meta), Some(ANIM_SCENE_DICT_ROOT));
        let parsed = parse_anim_scene_file("test.rpf", "e1", 0x1000, &meta)?;
        assert_eq!(parsed.kind, "dict");
        assert_eq!(parsed.capacity, 4);
        assert_eq!(parsed.scene_count, 1);
        let sc0 = &parsed.scenes[0];
        assert_eq!(sc0.key_hash, "12345678");
        assert_eq!(sc0.flags, 0x2a);
        assert_eq!(sc0.origin_pos, Some([100.5, -42.25, 7.0]));
        assert_eq!(sc0.entities.peds, 1);
        assert_eq!(sc0.entities.ped_model_ids, vec!["deadbeefcafe0001"]);
        assert_eq!(sc0.event_count, 1);
        assert_eq!(sc0.events_by_kind.get("PlayAnim"), Some(&1));
        assert_eq!(sc0.clip_dict_hashes, vec!["55667788"]);
        Ok(())
    }

    #[test]
    fn parses_synthetic_prefetch_manifest_and_geojson() -> Result<()> {
        let mut s = Synth7a::new(1);
        s.add_struct(PREFETCH_MANIFEST_ROOT, 32, vec![
            (hashes::PF_SCENE_HASH, 0, 0x4a, 0, 0, 0),
            (hashes::PF_DURATION, 4, 0x21, 0, 0, 0),
            (hashes::PF_FLAG, 8, 0x01, 0, 0, 0),
            (hashes::PF_SECTIONS, 16, 0x52, 0, 0, 0),
        ]);
        s.add_struct(hashes::PF_SECTION_STRUCT, 32, vec![
            (hashes::PF_SECTION_FRAMES, 0, 0x52, 0, 0, 0),
            (hashes::PF_SECTION_NAME, 16, 0x4a, 0, 0, 0),
            (hashes::PF_SECTION_ID, 20, 0x4a, 0, 0, 0),
            (hashes::PF_SECTION_FLAG0, 24, 0x01, 0, 0, 0),
            (hashes::PF_SECTION_FLAG1, 25, 0x01, 0, 0, 0),
            (hashes::PF_SECTION_STEP, 28, 0x21, 0, 0, 0),
        ]);
        s.add_struct(hashes::PF_FRAME_STRUCT, 496, vec![
            (hashes::PF_CAM_POS, 0x1c0, 0x33, 0, 0, 0),
            (hashes::PF_CAM_FWD, 0x1d0, 0x33, 0, 0, 0),
            (hashes::PF_ANCHOR_POS, 0x1e0, 0x33, 0, 0, 0),
        ]);

        // Block 1: root (scene 0x00112233, dur 2.0s, 1 section -> blk 2)
        let mut root_b = vec![0u8; 32];
        root_b[0..4].copy_from_slice(&0x0011_2233u32.to_le_bytes());
        root_b[4..8].copy_from_slice(&2.0f32.to_le_bytes());
        root_b[8] = 1;
        root_b[16..24].copy_from_slice(&Synth7a::pool_ref(2, 0).to_le_bytes());
        root_b[24..26].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(s.add_block(PREFETCH_MANIFEST_ROOT, root_b), 1);

        // Block 2: 1 section -> 2 frames in blk 3
        let mut sec_b = vec![0u8; 32];
        sec_b[0..8].copy_from_slice(&Synth7a::pool_ref(3, 0).to_le_bytes());
        sec_b[8..10].copy_from_slice(&2u16.to_le_bytes());
        sec_b[16..20].copy_from_slice(&0xaaaa_0001u32.to_le_bytes());
        sec_b[20..24].copy_from_slice(&0xaaaa_0002u32.to_le_bytes());
        sec_b[28..32].copy_from_slice(&1.0f32.to_le_bytes());
        assert_eq!(s.add_block(hashes::PF_SECTION_STRUCT, sec_b), 2);

        // Block 3: 2 frames (496 B each); frame 0 loads 2 assets on ch 0, frame 1 unloads those 2 assets
        let mut frms = vec![0u8; 2 * 496];
        // Frame 0: cam (10, 20, 3), ch0 load -> blk 4 (2 assets)
        frms[0..8].copy_from_slice(&Synth7a::pool_ref(4, 0).to_le_bytes());
        frms[8..10].copy_from_slice(&2u16.to_le_bytes());
        frms[0x1c0..0x1c4].copy_from_slice(&10.0f32.to_le_bytes());
        frms[0x1c4..0x1c8].copy_from_slice(&20.0f32.to_le_bytes());
        frms[0x1c8..0x1cc].copy_from_slice(&3.0f32.to_le_bytes());
        frms[0x1d0..0x1d4].copy_from_slice(&1.0f32.to_le_bytes());
        // Frame 1: cam (13, 24, 3) (5.0 m away), ch0 unload -> blk 4 (2 assets)
        let f1 = 496;
        frms[f1 + 0x10..f1 + 0x18].copy_from_slice(&Synth7a::pool_ref(4, 0).to_le_bytes());
        frms[f1 + 0x18..f1 + 0x1a].copy_from_slice(&2u16.to_le_bytes());
        frms[f1 + 0x1c0..f1 + 0x1c4].copy_from_slice(&13.0f32.to_le_bytes());
        frms[f1 + 0x1c4..f1 + 0x1c8].copy_from_slice(&24.0f32.to_le_bytes());
        frms[f1 + 0x1c8..f1 + 0x1cc].copy_from_slice(&3.0f32.to_le_bytes());
        assert_eq!(s.add_block(hashes::PF_FRAME_STRUCT, frms), 3);

        // Block 4: 2 asset IDs
        let mut aids = Vec::new();
        aids.extend_from_slice(&0x1111_2222_3333_4444u64.to_le_bytes());
        aids.extend_from_slice(&0x5555_6666_7777_8888u64.to_le_bytes());
        assert_eq!(s.add_block(0x4f, aids), 4);

        let res = s.build();
        let meta = Meta::parse(&res).expect("meta parse");
        let pf = parse_prefetch_manifest("test.rpf", "p1", 0x2000, &meta)?;
        assert_eq!(pf.scene_hash, "00112233");
        assert_eq!(pf.section_count, 1);
        assert_eq!(pf.frame_count, 2);
        assert_eq!(pf.total_loads, 2);
        assert_eq!(pf.total_unloads, 2);
        assert!(pf.balanced);
        assert_eq!(pf.unique_asset_ids, 2);
        assert!((pf.camera_path_length_m - 5.0).abs() < 1e-4);

        let gj = prefetch_to_geojson(&[pf]);
        assert_eq!(gj["type"], "FeatureCollection");
        assert_eq!(gj["features"][0]["geometry"]["type"], "LineString");
        assert_eq!(gj["features"][0]["geometry"]["coordinates"].as_array().unwrap().len(), 2);
        Ok(())
    }
}
