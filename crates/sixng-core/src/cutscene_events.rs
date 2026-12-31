//! Cutscene timeline event decoder (`sixng cutscene-events`).
//!
//! Decodes the `fwAnimSceneEventListData` (`0xeed7_e46f`) event trees inside
//! story cutscene scene files (`0x7a` meta resources in `pack/story000/story000.rpf`),
//! walking every `fwAnimSceneSectionData` (`0x64e8_ac67`) and nested child
//! event list (`0x8809_5688`, accumulating parent `startTime` offsets).
//!
//! ## Common base header (`fwAnimSceneEventData`)
//! - `+0x08` (`88095688`, ptr): child `fwAnimSceneEventListData`
//! - `+0x10` (`6c60e551`, ptr): optional condition/trigger data
//! - `+0x18` (`395039a9`, inline `ed16c5b0`): target entity handle (`+0x08` `c3c9224b` u32)
//! - `+0x28` (`929db78d`, f32): `startTime` (seconds)
//! - `+0x2c` (`2b30c60b`, f32): `endTime` (seconds)
//! - `+0x30` (`420e8f0c`, f32): `preloadTime` (seconds)
//! - `+0x34` (`ab28f89c`, bool): disabled flag
//!
//! ## Decoded event families
//! - `0x275c0161` (`fwAnimSceneCameraCutEventData`): camera cut (`9ae694cf` cut name hash)
//! - `0x0cb4f193` (`fwAnimScenePlayAnimEventData`): character/prop clip (`clip` `24749343`, blend/rate)
//! - `0xf41a59b9` (`fwAnimScenePlayFacialAnimEventData`): facial clip (`clip` `24749343`, blend/rate)
//! - `0x4591b45b` (`fwAnimScenePlayCameraAnimEventData`): camera clip (blend/rate)
//! - `0xfb8e1394`: audio/SFX trigger (`93ccb562` sound hash, `916bc3cb` kind enum, `8c733d8d` channel enum, `0c928991` position)
//! - `0xc422913a` (`fwAnimSceneMusicEventData`): music cue (`fa288610` music hash)
//! - `0x1e27ae1b` -> `d40d4130` -> `0xe9e8e1af`: 3-mode screen-texture override (Bink 2 `binkName`, `TTPF` UI hash `495e253b` + rotation `621b14c5`, or streamed TXD `9ab2e19a` + texture `e842b446`)
//! - `0xfc7e63d7`: animated scene light (`06fb02f2` pos, `f9565146` dir, `colour`, `intensity`)
//! - `0x6ce15ac9`: switches a rig light on for the interval (target entity = a
//!   `0x980f6d2a` light of the scene's entity map, see [`RigLight`]). Mostly
//!   nested in the camera cut it belongs to, so every shot has its own lights.
//! - `0x718075a5`: sets the clock (`hour` `5fab3980`, `minute` `bad25d99`)
//! - `0xfca61c6d` (`fwAnimSceneFadeEventData`): screen fade (`69d919fb` colour, `098ce013`/`938693b5` durations)
//! - `0xa55010a3` (`fwAnimSceneHideEntityEventData`): hide entity interval
//! - `0x9d90073c` (`fwAnimSceneFireWeaponEventData`): weapon fire (`8138e2ac` target entity, `2e034ec5` target pos)
//! - `0x2e338a28` (`fwAnimSceneSubtitleEventData`): subtitle (`TextLabelName`, `Speaker`)

use crate::cutscene::{self, hashes as ch};
use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub mod hashes {
    // Base event members
    pub const ENTITY_REF_MEMBER: u32 = 0x3950_39a9;
    pub const ENTITY_REF_STRUCT: u32 = 0xed16_c5b0;
    pub const ENTITY_REF_ID: u32 = 0xc3c9_224b;
    pub const PRELOAD_TIME: u32 = 0x420e_8f0c;
    pub const DISABLED: u32 = 0xab28_f89c;

    // Event struct hashes
    pub const CAMERA_CUT: u32 = 0x275c_0161;
    pub const PLAY_CAMERA_ANIM: u32 = 0x4591_b45b;
    pub const PLAY_ANIM: u32 = 0x0cb4_f193;
    pub const PLAY_FACIAL_ANIM: u32 = 0xf41a_59b9;
    pub const SUBTITLE: u32 = 0x2e33_8a28;
    pub const AUDIO_TRIGGER: u32 = 0xfb8e_1394;
    pub const MUSIC: u32 = 0xc422_913a;
    pub const SCREEN_OVERRIDE: u32 = 0x1e27_ae1b;
    pub const SCREEN_OVERRIDE_DATA: u32 = 0xe9e8_e1af;
    pub const LIGHT: u32 = 0xfc7e_63d7;
    pub const LIGHT_SWITCH: u32 = 0x6ce1_5ac9;
    pub const CLOCK: u32 = 0x7180_75a5;
    pub const FADE: u32 = 0xfca6_1c6d;
    pub const HIDE_ENTITY: u32 = 0xa550_10a3;
    pub const FIRE_WEAPON: u32 = 0x9d90_073c;
    pub const TAG: u32 = 0xb872_79b4;
    pub const EXPOSURE: u32 = 0x0bf2_5e8e;
    pub const CONDITIONAL: u32 = 0x9c56_9608;
    pub const VARIATION: u32 = 0x1c59_72af;
    pub const BREAKOUT: u32 = 0xd6f9_5e50;
    pub const SET_STRING: u32 = 0xed02_622f;
    pub const PED_DAMAGE: u32 = 0x820d_3c93;
    pub const DECAL: u32 = 0xceb6_adc1;
    pub const FIXUP_ENTITY: u32 = 0xf6ca_727d;
    pub const UNLOAD: u32 = 0x7fb1_f489;
    pub const SET_INT: u32 = 0xbbb0_72d1;

    // Event-specific member hashes
    pub const CUT_NAME: u32 = 0x9ae6_94cf;
    pub const CLIP_MEMBER: u32 = 0xe71b_d32a;
    pub const CLIP_STRUCT: u32 = 0x2474_9343;
    pub const CLIP_DICT: u32 = 0x25de_16df;
    pub const CLIP_NAME: u32 = 0x24fc_8f24;
    pub const BLEND_IN: u32 = 0x5cd0_ccd2;
    pub const BLEND_OUT: u32 = 0x3933_16d9;
    pub const RATE: u32 = 0x7e68_c088;

    pub const AUDIO_SOUND_HASH: u32 = 0x93cc_b562;
    pub const AUDIO_KIND: u32 = 0x916b_c3cb;
    pub const AUDIO_CHANNEL: u32 = 0x8c73_3d8d;
    pub const AUDIO_POS: u32 = 0x0c92_8991;
    pub const MUSIC_HASH: u32 = 0xfa28_8610;

    pub const SCREEN_DATA_PTR: u32 = 0xd40d_4130;
    pub const BINK_NAME: u32 = 0x2c1b_548c;
    pub const BINK_OFFSET: u32 = 0x8bde_f590;
    pub const TARGET_SLOT_WRAP: u32 = 0xd565_a11c;
    pub const TARGET_SLOT_STRUCT: u32 = 0x256a_f30f;
    pub const TARGET_SLOT_ID: u32 = 0x1a3a_a17a;
    pub const TXD_TEX_HASH: u32 = 0xe842_b446;
    pub const TTPF_HASH: u32 = 0x495e_253b;
    pub const TTPF_ROTATION: u32 = 0x621b_14c5;
    pub const TXD_ASSET_ID: u32 = 0x9ab2_e19a;
    pub const SCREEN_MAT_HASH: u32 = 0x1186_7b6f;
    pub const SHOULD_LOOP: u32 = 0xeda0_04bc;

    pub const LIGHT_POS: u32 = 0x06fb_02f2;
    pub const LIGHT_DIR: u32 = 0xf956_5146;
    pub const LIGHT_COLOUR: u32 = 0xa99e_8d71; // joaat("colour") verified at +0x60
    pub const LIGHT_INTENSITY: u32 = 0x3e62_e20b; // joaat("intensity") verified at +0x88

    pub const CLOCK_HOUR: u32 = 0x5fab_3980; // joaat("hour")
    pub const CLOCK_MINUTE: u32 = 0xbad2_5d99; // joaat("minute")

    // Rig light entity (0x980f6d2a, 1024 B)
    pub const RIG_LIGHT: u32 = 0x980f_6d2a;
    pub const RIG_TRANSFORM: u32 = 0x309e_340d; // inline e19e0658
    pub const RIG_MATRIX: u32 = 0x31e3_ad46; // joaat("matrix"), 4 rows, row 3 = position
    pub const RIG_ATTACH: u32 = 0xbe30_9d78; // ptr -> 93e32d47
    pub const ATTACH_ENTITIES: u32 = 0xccab_9307; // array of 7cadfc52
    pub const ATTACH_BONE: u32 = 0xca4b_a271; // joaat("boneId")
    pub const RIG_PROPS: u32 = 0xe9a3_e490; // inline 53ac2774
    pub const RIG_ATTR: u32 = 0xeadd_2534; // inline f54b227b (CLightAttrDef)

    pub const FADE_COLOUR: u32 = 0x69d9_19fb;
    pub const FADE_IN: u32 = 0x098c_e013;
    pub const FADE_OUT: u32 = 0x9386_93b5;

    pub const WEAPON_TARGET_ENT: u32 = 0x8138_e2ac;
    pub const WEAPON_TARGET_POS: u32 = 0x2e03_4ec5;
}

/// Human-readable event struct name for resolved RAGE `fwAnimScene*` /
/// `CAnimScene*` event classes; falls back to 8-digit lowercase hex.
pub fn event_type_name(h: u32) -> String {
    use hashes::*;
    match h {
        CAMERA_CUT => "fwAnimSceneCameraCutEventData".into(),
        PLAY_CAMERA_ANIM => "fwAnimScenePlayCameraAnimEventData".into(),
        PLAY_ANIM => "fwAnimScenePlayAnimEventData".into(),
        PLAY_FACIAL_ANIM => "fwAnimScenePlayFacialAnimEventData".into(),
        SUBTITLE => "fwAnimSceneSubtitleEventData".into(),
        AUDIO_TRIGGER => "AudioTrigger(fb8e1394)".into(),
        MUSIC => "fwAnimSceneMusicEventData".into(),
        SCREEN_OVERRIDE => "ScreenOverride(1e27ae1b)".into(),
        LIGHT => "Light(fc7e63d7)".into(),
        LIGHT_SWITCH => "LightSwitch(6ce15ac9)".into(),
        CLOCK => "Clock(718075a5)".into(),
        FADE => "fwAnimSceneFadeEventData".into(),
        HIDE_ENTITY => "fwAnimSceneHideEntityEventData".into(),
        FIRE_WEAPON => "fwAnimSceneFireWeaponEventData".into(),
        TAG => "fwAnimSceneTagEventData".into(),
        EXPOSURE => "fwAnimSceneExposureEventData".into(),
        CONDITIONAL => "fwAnimSceneConditionalEventData".into(),
        VARIATION => "fwAnimSceneVariationEventData".into(),
        BREAKOUT => "CAnimSceneBreakoutEventData".into(),
        SET_STRING => "fwAnimSceneSetStringEventData".into(),
        PED_DAMAGE => "fwAnimScenePedDamageEventData".into(),
        DECAL => "fwAnimSceneDecalEventData".into(),
        FIXUP_ENTITY => "CAnimSceneFixupEntityEventData".into(),
        UNLOAD => "CAnimSceneUnloadEventData".into(),
        SET_INT => "CAnimSceneSetIntEventData".into(),
        _ => format!("{h:08x}"),
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CameraCutEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub cut_name: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PlayAnimEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_dict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_name: Option<String>,
    pub blend_in: f32,
    pub blend_out: f32,
    pub rate: f32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PlayCameraAnimEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub blend_in: f32,
    pub blend_out: f32,
    pub rate: f32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AudioTriggerEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub sound_hash: String,
    pub kind: String,
    pub channel: String,
    pub position: [f32; 3],
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MusicCueEvent {
    pub start: f32,
    pub end: f32,
    pub music_hash: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScreenOverrideEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// One of `"bink"`, `"ttpf"`, `"txd"`, or `"empty"`.
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_slot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bink_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bink_offset: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub should_loop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttpf_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation_deg: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub txd_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texture_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub material_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LightEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub colour: String,
    pub intensity: f32,
}

/// One interval a rig light is on.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LightOn {
    /// Key hash of the section the times are relative to.
    pub section: String,
    pub start: f32,
    pub end: f32,
    /// Camera of the cut the switch is nested in; absent for a light that
    /// stays on across cuts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shot: Option<String>,
}

/// A light the scene carries for itself (`0x980f6d2a` in its entity map): the
/// `CLightAttrDef` placed lights use, with its own transform.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RigLight {
    pub id: String,
    /// Row 3 of the matrix, relative to the scene origin (to `attached_to`
    /// when that is set).
    pub position: [f32; 3],
    /// Rows 0..3 of the matrix. The record's own `direction` is zero, the aim
    /// comes from here.
    pub axes: [[f32; 3]; 3],
    /// Entity the light follows and the `boneId` on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bone_id: Option<u32>,
    /// 1 point, 2 spot, 4 capsule (as in [`crate::lights::Light`]).
    pub light_type: u32,
    pub colour: String,
    pub intensity: f32,
    pub range: f32,
    pub falloff_exponent: f32,
    pub cone_inner: f32,
    pub cone_outer: f32,
    pub vol_intensity: f32,
    pub time_flags: String,
    /// When it is on; a light no event switches has none.
    pub on: Vec<LightOn>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ClockEvent {
    pub start: f32,
    pub hour: u32,
    pub minute: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FadeEvent {
    pub start: f32,
    pub end: f32,
    pub colour: String,
    pub fade_in: f32,
    pub fade_out: f32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct EntityIntervalEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FireWeaponEvent {
    pub start: f32,
    pub end: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_entity: Option<String>,
    pub target_pos: [f32; 3],
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SceneEvents {
    pub id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<String>,
    pub total_events: usize,
    pub event_type_counts: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub camera_cuts: Vec<CameraCutEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio_triggers: Vec<AudioTriggerEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub music_cues: Vec<MusicCueEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub screen_overrides: Vec<ScreenOverrideEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lights: Vec<LightEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rig_lights: Vec<RigLight>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clock: Vec<ClockEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub anims: Vec<PlayAnimEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facial_anims: Vec<PlayAnimEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub camera_anims: Vec<PlayCameraAnimEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fades: Vec<FadeEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hide_entities: Vec<EntityIntervalEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fire_weapons: Vec<FireWeaponEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subtitles: Vec<cutscene::SubtitleEvent>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CutsceneEventsTotals {
    pub scene_files: usize,
    pub total_events: usize,
    pub distinct_event_types: usize,
    pub camera_cuts: usize,
    pub audio_triggers: usize,
    pub music_cues: usize,
    pub screen_overrides: usize,
    pub screen_bink: usize,
    pub screen_ttpf: usize,
    pub screen_txd: usize,
    pub lights: usize,
    pub rig_lights: usize,
    pub clock: usize,
    pub anims: usize,
    pub facial_anims: usize,
    pub camera_anims: usize,
    pub fades: usize,
    pub hide_entities: usize,
    pub fire_weapons: usize,
    pub subtitles: usize,
}

fn find_member<'a>(m: &'a Meta, sh: u32, mh: u32) -> Option<&'a meta7a::Member> {
    m.structs.get(&sh)?.members.iter().find(|x| x.hash == mh)
}

fn member_f32(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<f32> {
    let mem = find_member(m, sh, mh)?;
    Some(m.r.f32(base + mem.off as usize))
}

fn member_u32(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<u32> {
    let mem = find_member(m, sh, mh)?;
    Some(m.r.u32(base + mem.off as usize))
}

fn member_u64(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<u64> {
    let mem = find_member(m, sh, mh)?;
    Some(m.r.u64(base + mem.off as usize))
}

fn member_bool(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<bool> {
    let mem = find_member(m, sh, mh)?;
    Some(m.r.sys.get(base + mem.off as usize).copied().unwrap_or(0) != 0)
}

fn member_vec3(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<[f32; 3]> {
    let mem = find_member(m, sh, mh)?;
    let p = base + mem.off as usize;
    Some([m.r.f32(p), m.r.f32(p + 4), m.r.f32(p + 8)])
}

fn member_str(m: &Meta, sh: u32, base: usize, mh: u32) -> Option<String> {
    let mem = find_member(m, sh, mh)?;
    let p = base + mem.off as usize;
    let (_, o) = m.ptr(m.r.u64(p))?;
    let max = if mem.ty == 0x44 { m.r.u16(p + 8) as usize } else { 4096 };
    let bytes = m.r.sys.get(o..(o + max.min(4096)).min(m.r.sys.len()))?;
    let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
    let s = String::from_utf8_lossy(&bytes[..end]).into_owned();
    (!s.is_empty()).then_some(s)
}

fn entity_ref(m: &Meta, sh: u32, base: usize, mh: u32, handles: &HashMap<u32, String>) -> Option<String> {
    let mem = find_member(m, sh, mh)?;
    let sub_h = if mem.extra != 0 { mem.extra } else { hashes::ENTITY_REF_STRUCT };
    let h = member_u32(m, sub_h, base + mem.off as usize, hashes::ENTITY_REF_ID)?;
    if h == 0 {
        return None;
    }
    Some(handles.get(&h).cloned().unwrap_or_else(|| format!("{h:08x}")))
}

fn enum_label(m: &Meta, sh: u32, base: usize, mh: u32) -> String {
    let Some(mem) = find_member(m, sh, mh) else {
        return "0".into();
    };
    let v = m.r.u32(base + mem.off as usize);
    if mem.extra != 0 {
        if let Some(name) = meta7a::enum_value_name(mem.extra, v as i64) {
            return name.to_string();
        }
        // Check bitmask combination if enum values are powers of 2
        if let Some(map) = meta7a::enum_values().get(&mem.extra) {
            if v != 0 && map.keys().all(|&k| k > 0 && (k as u32).is_power_of_two()) {
                let bits: Vec<&str> = map
                    .iter()
                    .filter(|(&k, _)| (v & (k as u32)) != 0)
                    .map(|(_, &name)| name)
                    .collect();
                if !bits.is_empty() {
                    return bits.join("|");
                }
            }
        }
    }
    v.to_string()
}

fn walk_list(m: &Meta, list_off: usize, arr_off: usize, depth: usize, dt: f32, out: &mut Vec<(u32, usize, f32)>) {
    if depth >= 16 {
        return;
    }
    let a = list_off + arr_off;
    let n = m.r.u32(a) as usize;
    let Some((_, base)) = m.ptr(m.r.u64(a + 8)).filter(|_| n < 100_000) else { return };
    for i in 0..n {
        let Some((eh, eo)) = m.ptr(m.r.u64(base + 8 * i)) else { continue };
        out.push((eh, eo, dt));
        if let Some(mem) = find_member(m, eh, ch::EVENT_CHILDREN).filter(|x| x.ty == 0x07) {
            if let Some((lh, lo)) = m.ptr(m.r.u64(eo + mem.off as usize)) {
                if lh == ch::EVENT_LIST || lh == 0 {
                    let parent_start = member_f32(m, eh, eo, ch::EVENT_START).unwrap_or(0.0);
                    walk_list(m, lo, arr_off, depth + 1, dt + parent_start, out);
                }
            }
        }
    }
}

fn entity_label(h: u32, handles: &HashMap<u32, String>) -> String {
    handles.get(&h).cloned().unwrap_or_else(|| format!("{h:08x}"))
}

/// Collect `light id -> intervals` under one event list, remembering the
/// camera cut each switch is nested in.
#[allow(clippy::too_many_arguments)]
fn light_switches(
    m: &Meta,
    list_off: usize,
    arr_off: usize,
    depth: usize,
    dt: f32,
    section: u32,
    shot: Option<&str>,
    handles: &HashMap<u32, String>,
    out: &mut HashMap<u32, Vec<LightOn>>,
) {
    use hashes::*;
    if depth >= 16 {
        return;
    }
    let a = list_off + arr_off;
    let n = m.r.u32(a) as usize;
    let Some((_, base)) = m.ptr(m.r.u64(a + 8)).filter(|_| n < 100_000) else { return };
    for i in 0..n {
        let Some((eh, eo)) = m.ptr(m.r.u64(base + 8 * i)) else { continue };
        let start = member_f32(m, eh, eo, ch::EVENT_START).unwrap_or(0.0) + dt;
        let target = find_member(m, eh, ENTITY_REF_MEMBER)
            .and_then(|r| member_u32(m, if r.extra != 0 { r.extra } else { ENTITY_REF_STRUCT }, eo + r.off as usize, ENTITY_REF_ID))
            .filter(|&h| h != 0);
        if let (LIGHT_SWITCH, Some(id)) = (eh, target) {
            let end = member_f32(m, eh, eo, ch::EVENT_END).unwrap_or(0.0) + dt;
            out.entry(id).or_default().push(LightOn { section: format!("{section:08x}"), start, end, shot: shot.map(str::to_string) });
        }
        let cut = if eh == CAMERA_CUT { target.map(|h| entity_label(h, handles)) } else { None };
        if let Some(mem) = find_member(m, eh, ch::EVENT_CHILDREN).filter(|x| x.ty == 0x07) {
            if let Some((lh, lo)) = m.ptr(m.r.u64(eo + mem.off as usize)) {
                if lh == ch::EVENT_LIST || lh == 0 {
                    light_switches(m, lo, arr_off, depth + 1, start, section, cut.as_deref().or(shot), handles, out);
                }
            }
        }
    }
}

/// The scene's own lights, from its entity map.
fn rig_lights(m: &Meta, entries: &[(u32, u32, usize)], mut on: HashMap<u32, Vec<LightOn>>, handles: &HashMap<u32, String>) -> Vec<RigLight> {
    use hashes::*;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &(key, h, o) in entries {
        if h != RIG_LIGHT || !seen.insert(o) {
            continue;
        }
        let Some(tm) = find_member(m, RIG_LIGHT, RIG_TRANSFORM) else { continue };
        let Some(mm) = find_member(m, tm.extra, RIG_MATRIX) else { continue };
        let Some(pm) = find_member(m, RIG_LIGHT, RIG_PROPS) else { continue };
        let Some(am) = find_member(m, pm.extra, RIG_ATTR).filter(|x| x.extra == crate::lights::LIGHT) else { continue };
        let mo = o + tm.off as usize + mm.off as usize;
        let lo = o + pm.off as usize + am.off as usize;
        let size = m.structs.get(&crate::lights::LIGHT).map_or(0, |s| s.size as usize);
        if mo + 64 > m.r.sys.len() || lo + size > m.r.sys.len() {
            continue;
        }
        let row = |i: usize| [m.r.f32(mo + 16 * i), m.r.f32(mo + 16 * i + 4), m.r.f32(mo + 16 * i + 8)];
        let l = crate::lights::light_at(m, lo);
        let link = find_member(m, RIG_LIGHT, RIG_ATTACH).and_then(|x| m.ptr(m.r.u64(o + x.off as usize))).and_then(|(ah, ao)| {
            let arr = find_member(m, ah, ATTACH_ENTITIES)?;
            m.ptr(m.r.u64(ao + arr.off as usize)).filter(|_| m.r.u16(ao + arr.off as usize + 8) > 0)
        });
        out.push(RigLight {
            id: entity_label(key, handles),
            position: row(3),
            axes: [row(0), row(1), row(2)],
            attached_to: link.and_then(|(eh, eo)| entity_ref(m, eh, eo, ENTITY_REF_MEMBER, handles)),
            bone_id: link.and_then(|(eh, eo)| member_u32(m, eh, eo, ATTACH_BONE)),
            light_type: l.light_type,
            colour: l.colour,
            intensity: l.intensity,
            range: l.range,
            falloff_exponent: l.falloff_exponent,
            cone_inner: l.cone_inner,
            cone_outer: l.cone_outer,
            vol_intensity: l.vol_intensity,
            time_flags: l.time_flags,
            on: on.remove(&key).unwrap_or_default(),
        });
    }
    for l in &mut out {
        l.on.sort_by(|a, b| a.section.cmp(&b.section).then(a.start.total_cmp(&b.start)));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Decode all timeline events from a single parsed `0x7a` cutscene scene file.
/// `handles` maps `joaat(handle_name) -> handle_name` (optional, e.g. from the
/// scene's clip dictionary).
pub fn parse_scene_events(id: &str, m: &Meta, scenes: Vec<String>, handles: &HashMap<u32, String>) -> SceneEvents {
    use hashes::*;
    let mut evs = SceneEvents { id: id.to_string(), scenes, ..Default::default() };

    let Some(arr_off) = m
        .structs
        .get(&ch::EVENT_LIST)
        .and_then(|sd| sd.members.iter().find(|x| x.hash == ch::EVENT_LIST_EVENTS && x.ty == 0x5c))
        .map(|x| x.off as usize)
    else {
        return evs;
    };
    let Some(sec_ev_mem) = find_member(m, ch::SECTION, ch::SECTION_EVENTS) else {
        return evs;
    };

    let mut raw_events: Vec<(u32, usize, f32)> = Vec::new();
    let entries = cutscene::map_entries(m);
    let mut on: HashMap<u32, Vec<LightOn>> = HashMap::new();
    let mut sections = std::collections::HashSet::new();
    for &(key, h, p) in &entries {
        if h == ch::SECTION {
            if sections.insert(p) {
                light_switches(m, p + sec_ev_mem.off as usize, arr_off, 0, 0.0, key, None, handles, &mut on);
            }
            walk_list(m, p + sec_ev_mem.off as usize, arr_off, 0, 0.0, &mut raw_events);
        }
    }
    evs.rig_lights = rig_lights(m, &entries, on, handles);
    // Deduplicate by event offset (preserving earliest accumulated time offset).
    let mut seen = HashMap::<usize, usize>::new();
    let mut dedup: Vec<(u32, usize, f32)> = Vec::with_capacity(raw_events.len());
    for (eh, eo, dt) in raw_events {
        if !seen.contains_key(&eo) {
            seen.insert(eo, dedup.len());
            dedup.push((eh, eo, dt));
        }
    }

    evs.total_events = dedup.len();
    for (eh, eo, dt) in dedup {
        *evs.event_type_counts.entry(event_type_name(eh)).or_insert(0) += 1;
        let start = member_f32(m, eh, eo, ch::EVENT_START).unwrap_or(0.0) + dt;
        let end = member_f32(m, eh, eo, ch::EVENT_END).unwrap_or(0.0) + dt;
        let ent = entity_ref(m, eh, eo, ENTITY_REF_MEMBER, handles);

        match eh {
            CAMERA_CUT => {
                let cut_h = member_u32(m, eh, eo, CUT_NAME).unwrap_or(0);
                evs.camera_cuts.push(CameraCutEvent {
                    start,
                    end,
                    entity: ent,
                    cut_name: format!("{cut_h:08x}"),
                });
            }
            PLAY_ANIM | PLAY_FACIAL_ANIM => {
                let (clip_dict, clip_name) = find_member(m, eh, CLIP_MEMBER)
                    .map(|cm| {
                        let csh = if cm.extra != 0 { cm.extra } else { CLIP_STRUCT };
                        let cp = eo + cm.off as usize;
                        let d = member_u32(m, csh, cp, CLIP_DICT).filter(|&x| x != 0).map(|x| format!("{x:08x}"));
                        let n = member_u32(m, csh, cp, CLIP_NAME).filter(|&x| x != 0).map(|x| format!("{x:08x}"));
                        (d, n)
                    })
                    .unwrap_or((None, None));
                let item = PlayAnimEvent {
                    start,
                    end,
                    entity: ent,
                    clip_dict,
                    clip_name,
                    blend_in: member_f32(m, eh, eo, BLEND_IN).unwrap_or(0.0),
                    blend_out: member_f32(m, eh, eo, BLEND_OUT).unwrap_or(0.0),
                    rate: member_f32(m, eh, eo, RATE).unwrap_or(1.0),
                };
                if eh == PLAY_ANIM {
                    evs.anims.push(item);
                } else {
                    evs.facial_anims.push(item);
                }
            }
            PLAY_CAMERA_ANIM => {
                evs.camera_anims.push(PlayCameraAnimEvent {
                    start,
                    end,
                    entity: ent,
                    blend_in: member_f32(m, eh, eo, BLEND_IN).unwrap_or(0.0),
                    blend_out: member_f32(m, eh, eo, BLEND_OUT).unwrap_or(0.0),
                    rate: member_f32(m, eh, eo, RATE).unwrap_or(1.0),
                });
            }
            AUDIO_TRIGGER => {
                let sh = member_u32(m, eh, eo, AUDIO_SOUND_HASH).unwrap_or(0);
                evs.audio_triggers.push(AudioTriggerEvent {
                    start,
                    end,
                    entity: ent,
                    sound_hash: format!("{sh:08x}"),
                    kind: enum_label(m, eh, eo, AUDIO_KIND),
                    channel: enum_label(m, eh, eo, AUDIO_CHANNEL),
                    position: member_vec3(m, eh, eo, AUDIO_POS).unwrap_or([0.0; 3]),
                });
            }
            MUSIC => {
                let mh = member_u32(m, eh, eo, MUSIC_HASH).unwrap_or(0);
                evs.music_cues.push(MusicCueEvent {
                    start,
                    end,
                    music_hash: format!("{mh:08x}"),
                });
            }
            SCREEN_OVERRIDE => {
                if let Some(dmem) = find_member(m, eh, SCREEN_DATA_PTR) {
                    if let Some((dh, doff)) = m.ptr(m.r.u64(eo + dmem.off as usize)) {
                        let dsh = if dh != 0 { dh } else { SCREEN_OVERRIDE_DATA };
                        let bink_name = member_str(m, dsh, doff, BINK_NAME);
                        let ttpf = member_u64(m, dsh, doff, TTPF_HASH).filter(|&x| x != 0);
                        let txd = member_u64(m, dsh, doff, TXD_ASSET_ID).filter(|&x| x != 0);
                        let tex = member_u32(m, dsh, doff, TXD_TEX_HASH).filter(|&x| x != 0);
                        let mat = member_u32(m, dsh, doff, SCREEN_MAT_HASH).filter(|&x| x != 0);
                        let slot = find_member(m, dsh, TARGET_SLOT_WRAP)
                            .and_then(|sm| {
                                let ssh = if sm.extra != 0 { sm.extra } else { TARGET_SLOT_STRUCT };
                                member_u32(m, ssh, doff + sm.off as usize, TARGET_SLOT_ID)
                            })
                            .filter(|&x| x != 0)
                            .map(|x| format!("{x:08x}"));
                        let mode = if bink_name.is_some() {
                            "bink"
                        } else if ttpf.is_some() {
                            "ttpf"
                        } else if txd.is_some() || tex.is_some() {
                            "txd"
                        } else {
                            "empty"
                        };
                        evs.screen_overrides.push(ScreenOverrideEvent {
                            start,
                            end,
                            entity: ent,
                            mode: mode.to_string(),
                            target_slot: slot,
                            bink_offset: bink_name.as_ref().and_then(|_| member_f32(m, dsh, doff, BINK_OFFSET)),
                            should_loop: bink_name.as_ref().and_then(|_| member_bool(m, dsh, doff, SHOULD_LOOP)),
                            bink_name,
                            rotation_deg: ttpf.and_then(|_| member_f32(m, dsh, doff, TTPF_ROTATION)),
                            ttpf_hash: ttpf.map(|x| format!("{x:016x}")),
                            txd_id: txd.map(|x| format!("{x:016x}")),
                            texture_hash: tex.map(|x| format!("{x:08x}")),
                            material_hash: mat.map(|x| format!("{x:08x}")),
                        });
                    }
                }
            }
            LIGHT => {
                // Use member lookup by hash, with verified fallback to joaat("colour")/joaat("intensity")
                let col_h = find_member(m, eh, meta7a::joaat("colour"))
                    .or_else(|| find_member(m, eh, LIGHT_COLOUR))
                    .map(|cm| m.r.u32(eo + cm.off as usize))
                    .unwrap_or(0);
                let inten = find_member(m, eh, meta7a::joaat("intensity"))
                    .or_else(|| find_member(m, eh, LIGHT_INTENSITY))
                    .map(|im| m.r.f32(eo + im.off as usize))
                    .unwrap_or(0.0);
                evs.lights.push(LightEvent {
                    start,
                    end,
                    entity: ent,
                    position: member_vec3(m, eh, eo, LIGHT_POS).unwrap_or([0.0; 3]),
                    direction: member_vec3(m, eh, eo, LIGHT_DIR).unwrap_or([0.0; 3]),
                    colour: format!("{col_h:08x}"),
                    intensity: inten,
                });
            }
            CLOCK => {
                evs.clock.push(ClockEvent {
                    start,
                    hour: member_u32(m, eh, eo, CLOCK_HOUR).unwrap_or(0),
                    minute: member_u32(m, eh, eo, CLOCK_MINUTE).unwrap_or(0),
                });
            }
            FADE => {
                let col = member_u32(m, eh, eo, FADE_COLOUR).unwrap_or(0);
                evs.fades.push(FadeEvent {
                    start,
                    end,
                    colour: format!("{col:08x}"),
                    fade_in: member_f32(m, eh, eo, FADE_IN).unwrap_or(0.0),
                    fade_out: member_f32(m, eh, eo, FADE_OUT).unwrap_or(0.0),
                });
            }
            HIDE_ENTITY => {
                evs.hide_entities.push(EntityIntervalEvent { start, end, entity: ent });
            }
            FIRE_WEAPON => {
                evs.fire_weapons.push(FireWeaponEvent {
                    start,
                    end,
                    entity: ent,
                    target_entity: entity_ref(m, eh, eo, WEAPON_TARGET_ENT, handles),
                    target_pos: member_vec3(m, eh, eo, WEAPON_TARGET_POS).unwrap_or([0.0; 3]),
                });
            }
            _ => {}
        }
    }

    evs.subtitles = cutscene::subtitle_events(m);
    evs.camera_cuts.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.audio_triggers.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.music_cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.screen_overrides.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.lights.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.clock.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.anims.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.facial_anims.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.camera_anims.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.fades.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.hide_entities.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs.fire_weapons.sort_by(|a, b| a.start.total_cmp(&b.start));
    evs
}

/// Decode timeline events across all catalogued scene files in `archive`
/// (reusing `<work>/index/<archive>.cutscenes.json` for fast lookup without
/// re-scanning the full archive). Optionally filters by scene name regex.
pub fn extract_archive_events(
    work_dir: &Path,
    archive: &crate::game::ArchiveInfo,
    scene_filter: Option<&regex::Regex>,
) -> Result<(Vec<SceneEvents>, CutsceneEventsTotals, BTreeMap<String, usize>)> {
    let idx_dir = work_dir.join("index");
    let ix = crate::scan::load_index(&crate::scan::index_path(&idx_dir, &archive.id))?;
    let cat_path = cutscene::cache_path(&idx_dir, &archive.id);
    let cat: cutscene::Catalog = serde_json::from_slice(&std::fs::read(&cat_path)?)?;

    // Build scene-hash -> scene name & handle hash -> handle name maps from catalog dicts.
    let mut scene_hash_to_name: HashMap<u32, String> = HashMap::new();
    let mut handles: HashMap<u32, String> = HashMap::new();
    for d in &cat.dicts {
        if let Some((scene, _)) = cutscene::parse_dict_name(&d.name) {
            scene_hash_to_name.entry(meta7a::joaat(scene)).or_insert_with(|| scene.to_string());
        }
        for c in &d.clips {
            let (h, _, _) = cutscene::split_clip_name(c);
            handles.entry(meta7a::joaat(h)).or_insert_with(|| h.to_string());
            let stem = c
                .rsplit('/')
                .next()
                .unwrap_or(c)
                .trim_end_matches(".clip")
                .trim_end_matches(".anim");
            if !stem.is_empty() {
                handles.entry(meta7a::joaat(stem)).or_insert_with(|| stem.to_string());
            }
        }
    }

    let by_id: HashMap<&str, &crate::scan::Entry> = ix.entries.iter().map(|e| (e.id.as_str(), e)).collect();
    let work_items: Vec<(&crate::scan::Entry, Vec<String>)> = cat
        .files
        .iter()
        .filter_map(|sf| {
            let e = *by_id.get(sf.id.as_str())?;
            let mut names: Vec<String> = sf
                .states
                .iter()
                .filter_map(|h| scene_hash_to_name.get(h).cloned())
                .collect();
            names.sort();
            names.dedup();
            if let Some(re) = scene_filter {
                let hit = names.iter().any(|n| re.is_match(n)) || re.is_match(&sf.id);
                if !hit {
                    return None;
                }
            }
            Some((e, names))
        })
        .collect();

    let mut scenes_out: Vec<SceneEvents> = work_items
        .par_iter()
        .filter_map(|(e, names)| {
            let res = Resource::load(&archive.path, e).ok()?;
            let meta = Meta::parse(&res)?;
            Some(parse_scene_events(&e.id, &meta, names.clone(), &handles))
        })
        .collect();
    scenes_out.sort_by(|a, b| a.id.cmp(&b.id));

    let mut totals = CutsceneEventsTotals { scene_files: scenes_out.len(), ..Default::default() };
    let mut global_types: BTreeMap<String, usize> = BTreeMap::new();
    for s in &scenes_out {
        totals.total_events += s.total_events;
        totals.camera_cuts += s.camera_cuts.len();
        totals.audio_triggers += s.audio_triggers.len();
        totals.music_cues += s.music_cues.len();
        totals.screen_overrides += s.screen_overrides.len();
        for ov in &s.screen_overrides {
            match ov.mode.as_str() {
                "bink" => totals.screen_bink += 1,
                "ttpf" => totals.screen_ttpf += 1,
                "txd" => totals.screen_txd += 1,
                _ => {}
            }
        }
        totals.lights += s.lights.len();
        totals.rig_lights += s.rig_lights.len();
        totals.clock += s.clock.len();
        totals.anims += s.anims.len();
        totals.facial_anims += s.facial_anims.len();
        totals.camera_anims += s.camera_anims.len();
        totals.fades += s.fades.len();
        totals.hide_entities += s.hide_entities.len();
        totals.fire_weapons += s.fire_weapons.len();
        totals.subtitles += s.subtitles.len();
        for (k, &v) in &s.event_type_counts {
            *global_types.entry(k.clone()).or_insert(0) += v;
        }
    }
    totals.distinct_event_types = global_types.len();
    Ok((scenes_out, totals, global_types))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta7a::{Member, StructDef};

    fn mem(hash: u32, off: u32, ty: u8, extra: u32) -> Member {
        Member { hash, off, ty, sub: 0, reference: 0, extra }
    }

    /// 1-based pool reference into `Meta::blocks` (low 12 bits = block index).
    fn pool(block_1based: u64) -> u64 {
        block_1based
    }

    fn put_u32(buf: &mut [u8], o: usize, v: u32) {
        buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], o: usize, v: u64) {
        buf[o..o + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f32(buf: &mut [u8], o: usize, v: f32) {
        buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn base_event_members() -> Vec<Member> {
        vec![
            mem(ch::EVENT_CHILDREN, 0x08, 0x07, 0),
            mem(hashes::ENTITY_REF_MEMBER, 0x18, 0x05, hashes::ENTITY_REF_STRUCT),
            mem(ch::EVENT_START, 0x28, 0x21, 0),
            mem(ch::EVENT_END, 0x2c, 0x21, 0),
        ]
    }

    #[test]
    fn decodes_cutscene_event_tree_and_screen_override_modes() {
        use hashes::*;
        let mut structs = HashMap::new();
        structs.insert(ENTITY_REF_STRUCT, StructDef { hash: ENTITY_REF_STRUCT, size: 16, members: vec![mem(ENTITY_REF_ID, 8, 0x4a, 0)] });
        structs.insert(TARGET_SLOT_STRUCT, StructDef { hash: TARGET_SLOT_STRUCT, size: 16, members: vec![mem(TARGET_SLOT_ID, 0, 0x4a, 0)] });
        structs.insert(ch::EVENT_LIST, StructDef { hash: ch::EVENT_LIST, size: 16, members: vec![mem(ch::EVENT_LIST_EVENTS, 0, 0x5c, 0)] });
        structs.insert(ch::SECTION, StructDef { hash: ch::SECTION, size: 16, members: vec![mem(ch::SECTION_EVENTS, 0, 0x05, ch::EVENT_LIST)] });
        // Hash-map bucket & entry wrapper so cutscene::map_entries finds SECTION
        structs.insert(0x100, StructDef { hash: 0x100, size: 16, members: vec![mem(ch::ENTRY_KEY, 0, 0x4a, 0), mem(ch::ENTRY_ITEM, 8, 0x07, 0)] });

        let mut cam_m = base_event_members();
        cam_m.push(mem(CUT_NAME, 0x38, 0x4a, 0));
        structs.insert(CAMERA_CUT, StructDef { hash: CAMERA_CUT, size: 64, members: cam_m });

        let mut aud_m = base_event_members();
        aud_m.push(mem(AUDIO_SOUND_HASH, 0x38, 0x4a, 0));
        aud_m.push(mem(AUDIO_KIND, 0x3c, 0x62, 0x5d12_0b26));
        aud_m.push(mem(AUDIO_CHANNEL, 0x40, 0x62, 0x670b_a993));
        aud_m.push(mem(AUDIO_POS, 0x50, 0x33, 0));
        structs.insert(AUDIO_TRIGGER, StructDef { hash: AUDIO_TRIGGER, size: 112, members: aud_m });

        let mut mus_m = base_event_members();
        mus_m.push(mem(MUSIC_HASH, 0x38, 0x4a, 0));
        structs.insert(MUSIC, StructDef { hash: MUSIC, size: 64, members: mus_m });

        let mut scr_m = base_event_members();
        scr_m.push(mem(SCREEN_DATA_PTR, 0x58, 0x07, 0));
        structs.insert(SCREEN_OVERRIDE, StructDef { hash: SCREEN_OVERRIDE, size: 96, members: scr_m });
        structs.insert(
            SCREEN_OVERRIDE_DATA,
            StructDef {
                hash: SCREEN_OVERRIDE_DATA,
                size: 72,
                members: vec![
                    mem(BINK_NAME, 0x00, 0x44, 0),
                    mem(BINK_OFFSET, 0x10, 0x21, 0),
                    mem(TARGET_SLOT_WRAP, 0x14, 0x05, TARGET_SLOT_STRUCT),
                    mem(TXD_TEX_HASH, 0x24, 0x4a, 0),
                    mem(TTPF_HASH, 0x28, 0x4f, 0),
                    mem(TTPF_ROTATION, 0x30, 0x21, 0),
                    mem(TXD_ASSET_ID, 0x38, 0x4f, 0),
                    mem(SCREEN_MAT_HASH, 0x40, 0x4a, 0),
                    mem(SHOULD_LOOP, 0x44, 0x01, 0),
                ],
            },
        );

        structs.insert(CONDITIONAL, StructDef { hash: CONDITIONAL, size: 64, members: base_event_members() });

        let mut sys = vec![0u8; 2048];
        // Blocks (1-based):
        // 1: 0x100 map entry @ 0x40
        // 2: SECTION @ 0x60
        // 3: ptr array (top-level events) @ 0x80
        // 4: CAMERA_CUT @ 0x100
        // 5: AUDIO_TRIGGER @ 0x180
        // 6: CONDITIONAL @ 0x200
        // 7: child EVENT_LIST @ 0x260
        // 8: ptr array (child events) @ 0x280
        // 9: MUSIC @ 0x300
        // 10: SCREEN_OVERRIDE @ 0x380
        // 11: SCREEN_OVERRIDE_DATA @ 0x400
        // Map entry (0x100) at 0x40 -> SECTION (block 2)
        put_u32(&mut sys, 0x40, 0x1234_5678);
        put_u64(&mut sys, 0x48, pool(2));
        // SECTION's EVENT_LIST at 0x60: 3 top-level events at ptr array (block 3)
        put_u32(&mut sys, 0x60, 3);
        put_u64(&mut sys, 0x68, pool(3));
        put_u64(&mut sys, 0x80, pool(4)); // CAMERA_CUT
        put_u64(&mut sys, 0x88, pool(5)); // AUDIO_TRIGGER
        put_u64(&mut sys, 0x90, pool(6)); // CONDITIONAL wrapping MUSIC + SCREEN_OVERRIDE

        // 1. CAMERA_CUT at 0x100 (start=1.5, end=4.0, entity=cam_1, cut=0xaa001122)
        let cam_h = meta7a::joaat("cam_1");
        put_u32(&mut sys, 0x100 + 0x20, cam_h);
        put_f32(&mut sys, 0x100 + 0x28, 1.5);
        put_f32(&mut sys, 0x100 + 0x2c, 4.0);
        put_u32(&mut sys, 0x100 + 0x38, 0xaa00_1122);

        // 2. AUDIO_TRIGGER at 0x180 (start=2.0, end=3.5, sound=0xdeadbeef, kind=2 Sound, ch=1 Left, pos=[1,2,3])
        put_f32(&mut sys, 0x180 + 0x28, 2.0);
        put_f32(&mut sys, 0x180 + 0x2c, 3.5);
        put_u32(&mut sys, 0x180 + 0x38, 0xdead_beef);
        put_u32(&mut sys, 0x180 + 0x3c, 2);
        put_u32(&mut sys, 0x180 + 0x40, 1);
        put_f32(&mut sys, 0x180 + 0x50, 1.0);
        put_f32(&mut sys, 0x180 + 0x54, 2.0);
        put_f32(&mut sys, 0x180 + 0x58, 3.0);

        // 3. CONDITIONAL at 0x200 (start=10.0, children = block 7 -> ptr array block 8)
        put_u64(&mut sys, 0x200 + 0x08, pool(7));
        put_f32(&mut sys, 0x200 + 0x28, 10.0);
        put_u32(&mut sys, 0x260, 2);
        put_u64(&mut sys, 0x268, pool(8));
        put_u64(&mut sys, 0x280, pool(9));  // MUSIC (start=0.5 -> 10.5)
        put_u64(&mut sys, 0x288, pool(10)); // SCREEN_OVERRIDE (start=1.0 -> 11.0, TTPF mode)

        // 4. MUSIC at 0x300
        put_f32(&mut sys, 0x300 + 0x28, 0.5);
        put_f32(&mut sys, 0x300 + 0x2c, 25.0);
        put_u32(&mut sys, 0x300 + 0x38, 0x5566_7788);

        // 5. SCREEN_OVERRIDE at 0x380 -> SCREEN_OVERRIDE_DATA (block 11, TTPF mode)
        put_f32(&mut sys, 0x380 + 0x28, 1.0);
        put_f32(&mut sys, 0x380 + 0x2c, 6.0);
        put_u64(&mut sys, 0x380 + 0x58, pool(11));
        put_u32(&mut sys, 0x400 + 0x14, 0x1122_3344); // target slot
        put_u64(&mut sys, 0x400 + 0x28, 0x0123_4567_89ab_cdef); // ttpf_hash
        put_f32(&mut sys, 0x400 + 0x30, 90.0); // rotation_deg

        let r = Resource { sys, gfx: Vec::new(), gfx_base: 0 };
        let m = Meta {
            r: &r,
            structs,
            blocks: vec![
                (0x100, 16, 0x40),
                (ch::SECTION, 16, 0x60),
                (0x07, 24, 0x80),
                (CAMERA_CUT, 64, 0x100),
                (AUDIO_TRIGGER, 112, 0x180),
                (CONDITIONAL, 64, 0x200),
                (ch::EVENT_LIST, 16, 0x260),
                (0x07, 16, 0x280),
                (MUSIC, 64, 0x300),
                (SCREEN_OVERRIDE, 96, 0x380),
                (SCREEN_OVERRIDE_DATA, 72, 0x400),
            ],
            pso: false,
        };

        let mut handles = HashMap::new();
        handles.insert(cam_h, "cam_1".to_string());
        let evs = parse_scene_events("test@0", &m, vec!["example_scene".into()], &handles);
        assert_eq!(evs.total_events, 5);
        assert_eq!(evs.camera_cuts.len(), 1);
        assert_eq!(evs.camera_cuts[0].entity.as_deref(), Some("cam_1"));
        assert_eq!(evs.camera_cuts[0].cut_name, "aa001122");
        assert_eq!(evs.audio_triggers.len(), 1);
        assert_eq!(evs.audio_triggers[0].sound_hash, "deadbeef");
        assert_eq!(evs.audio_triggers[0].kind, "Sound");
        assert_eq!(evs.audio_triggers[0].channel, "Left");
        assert_eq!(evs.audio_triggers[0].position, [1.0, 2.0, 3.0]);
        assert_eq!(evs.music_cues.len(), 1);
        assert!((evs.music_cues[0].start - 10.5).abs() < 1e-4);
        assert_eq!(evs.music_cues[0].music_hash, "55667788");
        assert_eq!(evs.screen_overrides.len(), 1);
        assert_eq!(evs.screen_overrides[0].mode, "ttpf");
        assert!((evs.screen_overrides[0].start - 11.0).abs() < 1e-4);
        assert_eq!(evs.screen_overrides[0].ttpf_hash.as_deref(), Some("0123456789abcdef"));
        assert_eq!(evs.screen_overrides[0].rotation_deg, Some(90.0));
    }

    #[test]
    fn rig_light_with_the_shot_that_switches_it_on() {
        use hashes::*;
        let def = |hash: u32, size: u32, members: Vec<Member>| (hash, StructDef { hash, size, members });
        let mut cut = base_event_members();
        cut.push(mem(CUT_NAME, 0x38, 0x4a, 0));
        let structs: HashMap<u32, StructDef> = [
            def(ENTITY_REF_STRUCT, 16, vec![mem(ENTITY_REF_ID, 8, 0x4a, 0)]),
            def(ch::EVENT_LIST, 16, vec![mem(ch::EVENT_LIST_EVENTS, 0, 0x5c, 0)]),
            def(ch::SECTION, 16, vec![mem(ch::SECTION_EVENTS, 0, 0x05, ch::EVENT_LIST)]),
            def(0x100, 16, vec![mem(ch::ENTRY_KEY, 0, 0x4a, 0), mem(ch::ENTRY_ITEM, 8, 0x07, 0)]),
            def(CAMERA_CUT, 64, cut),
            def(LIGHT_SWITCH, 64, base_event_members()),
            def(RIG_LIGHT, 768, vec![mem(RIG_TRANSFORM, 0, 0x05, 0xe19e_0658), mem(RIG_ATTACH, 0x48, 0x07, 0), mem(RIG_PROPS, 0x50, 0x05, 0x53ac_2774)]),
            def(0xe19e_0658, 64, vec![mem(RIG_MATRIX, 0, 0x36, 0)]),
            def(0x53ac_2774, 688, vec![mem(RIG_ATTR, 0x10, 0x05, crate::lights::LIGHT)]),
            def(crate::lights::LIGHT, 672, vec![mem(0x1cbb_be30, 0x40, 0x15, 0), mem(0xefcd_993d, 0x44, 0x21, 0)]),
            def(0x93e3_2d47, 40, vec![mem(ATTACH_ENTITIES, 0, 0x52, 0)]),
            def(0x7cad_fc52, 32, vec![mem(ENTITY_REF_MEMBER, 0, 0x05, ENTITY_REF_STRUCT), mem(ATTACH_BONE, 0x10, 0x4d, 0)]),
        ]
        .into_iter()
        .collect();
        // blocks: 1 map entries, 2 section, 3 events, 4 cut, 5 child list,
        // 6 child events, 7 switch, 8 light, 9 attachment, 10 its entity
        let mut sys = vec![0u8; 2048];
        put_u32(&mut sys, 0x40, 0x1111);
        put_u64(&mut sys, 0x48, pool(2));
        put_u32(&mut sys, 0x50, 0x2222);
        put_u64(&mut sys, 0x58, pool(8));
        put_u32(&mut sys, 0x60, 1);
        put_u64(&mut sys, 0x68, pool(3));
        put_u64(&mut sys, 0x80, pool(4));
        put_u64(&mut sys, 0x100 + 0x08, pool(5));
        put_u32(&mut sys, 0x100 + 0x20, 0x3333);
        put_f32(&mut sys, 0x100 + 0x28, 4.0);
        put_u32(&mut sys, 0x140, 1);
        put_u64(&mut sys, 0x148, pool(6));
        put_u64(&mut sys, 0x150, pool(7));
        put_u32(&mut sys, 0x180 + 0x20, 0x2222);
        put_f32(&mut sys, 0x180 + 0x2c, 3.5);
        let l = 0x200;
        put_f32(&mut sys, l + 0x30, 1.0);
        put_f32(&mut sys, l + 0x34, 2.0);
        put_f32(&mut sys, l + 0x38, 3.0);
        put_f32(&mut sys, l + 0x14, -1.0);
        put_u64(&mut sys, l + 0x48, pool(9));
        put_u32(&mut sys, l + 0x60 + 0x40, 2);
        put_f32(&mut sys, l + 0x60 + 0x44, 250.0);
        sys[l + 0x60 + 0x288..l + 0x60 + 0x28b].copy_from_slice(&[0xff, 0xbb, 0x58]);
        put_u64(&mut sys, 0x600, pool(10));
        sys[0x608] = 1;
        put_u32(&mut sys, 0x640 + 8, 0x4444);
        put_u32(&mut sys, 0x640 + 0x10, 0x5555);
        let r = Resource { sys, gfx: Vec::new(), gfx_base: 0 };
        let m = Meta {
            r: &r,
            structs,
            blocks: vec![
                (0x100, 32, 0x40),
                (ch::SECTION, 16, 0x60),
                (0x07, 8, 0x80),
                (CAMERA_CUT, 64, 0x100),
                (ch::EVENT_LIST, 16, 0x140),
                (0x07, 8, 0x150),
                (LIGHT_SWITCH, 64, 0x180),
                (RIG_LIGHT, 768, 0x200),
                (0x93e3_2d47, 40, 0x600),
                (0x7cad_fc52, 32, 0x640),
            ],
            pso: false,
        };
        let evs = parse_scene_events("test@0", &m, vec![], &HashMap::new());
        assert_eq!(evs.rig_lights.len(), 1);
        let l = &evs.rig_lights[0];
        assert_eq!((l.id.as_str(), l.light_type, l.intensity, l.colour.as_str()), ("00002222", 2, 250.0, "ffbb58"));
        assert_eq!((l.position, l.axes[1]), ([1.0, 2.0, 3.0], [0.0, -1.0, 0.0]));
        assert_eq!((l.attached_to.as_deref(), l.bone_id), (Some("00004444"), Some(0x5555)));
        assert_eq!(l.on, vec![LightOn { section: "00001111".into(), start: 4.0, end: 7.5, shot: Some("00003333".into()) }]);
    }
}
