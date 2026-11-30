//! World NPC daily schedules & living-world routine packs (`CPedSchedulePack`
//! PSOs `8cee47f4` and `RBF0` XML files in `levels.rpf`).
//!
//! Each `CPedSchedulePack` defines named ambient / compound / business NPC
//! schedules (`CPedScheduleInfo`), spatial activity & pen volumes
//! (`CVolumesInfo` / `CVolumeInfo`: `Box`, `Sphere`, `Cylinder` with world
//! `Position`, `Orientation`, `Scale`), 24-hour time-of-day blocks
//! (`CTimeOfDayScheduleInfo`: `StartTime`, `EndTime`, `TasksName`,
//! `SpawnDistance`, `VehicleSetName`, `ForcedEquippedWeapon`), named task
//! groups (`d7b48bd9`) containing polymorphic `CTaskSchedule*` tasks (such as
//! `CTaskScheduleUseScenarioInfo` `bbdf9424` with `ScenarioName`, `PedRole`,
//! `Priority`, `SetPedDrunk`, `MinTimeMinutes`/`MaxTimeMinutes`, `Condition`,
//! `WaitForInterior`, `CScriptEvent`), and 4-period `CTimeOfDayRanges`
//! (`MorningStartHour`, `MiddayStartHour`, `EveningStartHour`,
//! `NighttimeStartHour`).

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::{self, Meta, StructDef};
use crate::pso;
use crate::scan::Entry;
use crate::uiflow::{self, RbfNode, RbfVal};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const PACK_STRUCT: u32 = 0x8cee_47f4; // CPedSchedulePack
pub const SCHEDULE_STRUCT: u32 = 0x6a0b_0832; // CPedScheduleInfo
pub const VOLUMES_INFO_STRUCT: u32 = 0x44b0_d705; // CVolumesInfo
pub const VOLUME_INFO_STRUCT: u32 = 0xf253_bb65; // CVolumeInfo
pub const ROUTE_INFO_STRUCT: u32 = 0xf6f9_94e2; // CRouteInfo
pub const TASK_GROUP_STRUCT: u32 = 0xd7b4_8bd9; // task group { Name, VolumeName, Tasks }
pub const TOD_SCHED_STRUCT: u32 = 0xa0eb_7031; // CTimeOfDayScheduleInfo
pub const TOD_RANGES_STRUCT: u32 = 0x4bde_9574; // CTimeOfDayRanges
pub const USE_SCENARIO_STRUCT: u32 = 0xbbdf_9424; // CTaskScheduleUseScenarioInfo
pub const TRAVEL_INFO_STRUCT: u32 = 0xc156_2ceb; // CTaskScheduleTravelInfo
pub const SCRIPT_EVENT_STRUCT: u32 = 0x275b_7a89; // CScriptEvent
pub const COND_TOD_STRUCT: u32 = 0xcfb3_31ed; // CAIConditionTimeOfDay
pub const COND_DIST_PLAYER_STRUCT: u32 = 0xfc9d_87f5; // CAIConditionDistanceToPlayer

pub fn volume_type_name(v: i32) -> &'static str {
    match v {
        0 => "Box",
        1 => "Sphere",
        2 => "Cylinder",
        _ => "Unknown",
    }
}

pub fn priority_name(v: i32) -> &'static str {
    match v {
        0 => "VeryLow",
        1 => "Low",
        2 => "Normal",
        3 => "High",
        4 => "VeryHigh",
        _ => "Unknown",
    }
}

/// `PedRole` enum (`0xb537650b`, 14 values). Values 0..13 recovered from
/// `enum_values.txt` + exact case-sensitive joaat against `LENM` hashes.
pub fn ped_role_name(v: i32) -> Option<&'static str> {
    Some(match v {
        0 => "None",
        1 => "Thug",
        2 => "Guard",
        3 => "PerimeterGuard",
        5 => "Manager",
        6 => "Nurse",
        7 => "Doctor",
        9 => "GangLeader",
        10 => "GangMember",
        11 => "Staff",
        12 => "GuardAnimal",
        13 => "Resident",
        _ => return None,
    })
}

/// `SetPedDrunk` enum (`0x9f507e0c`, 4 values).
pub fn drunk_mode_name(v: i32) -> Option<&'static str> {
    Some(match v {
        -1 => "SPD_None",
        0 => "SPD_UseScenarioPointFlag",
        1 => "SPD_Sober",
        2 => "SPD_Drunk",
        _ => return None,
    })
}

pub fn known_schedule_struct_name(h: u32) -> Option<&'static str> {
    Some(match h {
        PACK_STRUCT => "CPedSchedulePack",
        SCHEDULE_STRUCT => "CPedScheduleInfo",
        VOLUMES_INFO_STRUCT => "CVolumesInfo",
        VOLUME_INFO_STRUCT => "CVolumeInfo",
        ROUTE_INFO_STRUCT => "CRouteInfo",
        TOD_SCHED_STRUCT => "CTimeOfDayScheduleInfo",
        TOD_RANGES_STRUCT => "CTimeOfDayRanges",
        USE_SCENARIO_STRUCT => "CTaskScheduleUseScenarioInfo",
        TRAVEL_INFO_STRUCT => "CTaskScheduleTravelInfo",
        SCRIPT_EVENT_STRUCT => "CScriptEvent",
        COND_TOD_STRUCT => "CAIConditionTimeOfDay",
        COND_DIST_PLAYER_STRUCT => "CAIConditionDistanceToPlayer",
        _ => return meta7a::struct_name(h),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRoute {
    pub name: String,
    pub start_position: [f32; 3],
    pub start_heading: f32,
    pub end_position: [f32; 3],
    pub end_heading: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vehicle_set_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleVolume {
    pub volume_type: String,
    pub position: [f32; 3],
    pub orientation: [f32; 3],
    pub scale: [f32; 3],
    pub is_pen_volume: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct VolumeGroup {
    pub name: String,
    pub volumes: Vec<ScheduleVolume>,
    pub spawn_positions_count: usize,
    pub extra_volumes_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleTask {
    pub task_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_time_min: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_time_min: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ped_role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scenario_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vehicle_speed: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_ped_drunk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_spawn: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_for_interior: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_event_guid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskGroup {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_name: Option<String>,
    pub tasks: Vec<ScheduleTask>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TodSchedule {
    pub start_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks_name: Option<String>,
    pub spawn_distance: f32,
    pub spawn_in_view_min: f32,
    pub spawn_out_of_view_min: f32,
    pub skip_tod_when_finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vehicle_set_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced_equipped_weapon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scenario_audio_settings: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PedSchedule {
    pub name: String,
    pub max_users: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outfit_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_spawn_after_fleeing_min: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_spawn_after_dying_min: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tod_ranges: Option<[u8; 4]>,
    pub volumes: Vec<VolumeGroup>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<ScheduleRoute>,
    pub task_groups: Vec<TaskGroup>,
    pub tod_schedules: Vec<TodSchedule>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchedulePack {
    pub entry_id: String,
    pub format: &'static str,
    pub name: String,
    pub schedules: Vec<PedSchedule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_volumes: Vec<VolumeGroup>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_routes: Vec<ScheduleRoute>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleSummary {
    pub archive: String,
    pub psos_scanned: usize,
    pub rbfs_scanned: usize,
    pub packs_total: usize,
    pub packs_pso: usize,
    pub packs_rbf: usize,
    pub schedules: usize,
    pub volume_groups: usize,
    pub volumes: usize,
    pub routes: usize,
    pub task_groups: usize,
    pub tasks: usize,
    pub tod_schedules: usize,
    pub world_min: [f32; 3],
    pub world_max: [f32; 3],
    pub volume_types: BTreeMap<String, usize>,
    pub ped_roles: BTreeMap<String, usize>,
    pub priorities: BTreeMap<String, usize>,
    pub task_types: BTreeMap<String, usize>,
    pub condition_types: BTreeMap<String, usize>,
    pub drunk_modes: BTreeMap<String, usize>,
    pub tod_start_times: BTreeMap<String, usize>,
    pub top_scenarios: Vec<(String, usize)>,
}

#[derive(Debug, Clone)]
pub struct ScheduleDataset {
    pub packs: Vec<SchedulePack>,
    pub psos_scanned: usize,
    pub rbfs_scanned: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// World XY bounding box `[min_x, min_y, max_x, max_y]`.
    pub bbox: Option<[f32; 4]>,
    /// Case-insensitive substring match on pack name, schedule name, or scenario name.
    pub name: Option<String>,
    /// Case-insensitive substring match on `PedRole`.
    pub role: Option<String>,
}

fn resolve_hash(h: u32, names: &HashMap<u32, String>) -> Option<String> {
    if h == 0 {
        return None;
    }
    if let Some(s) = names.get(&h) {
        return Some(s.clone());
    }
    if let Some(s) = crate::names::lookup(h, crate::names::Ctx::Field) {
        return Some(s);
    }
    Some(format!("{h:08x}"))
}

fn member_off(sd: &StructDef, hash: u32) -> Option<usize> {
    sd.members.iter().find(|m| m.hash == hash).map(|m| m.off as usize)
}

fn read_array_items(m: &Meta<'_>, sd: &StructDef, field_hash: u32, obj_off: usize) -> Vec<(u32, usize)> {
    let Some(mem) = sd.members.iter().find(|mm| mm.hash == field_hash) else { return vec![] };
    let p = obj_off + mem.off as usize;
    let r = m.r;
    let (count, ptr_val) = match mem.ty {
        0x5c => (r.u32(p) as usize, r.u64(p + 8)),
        0x52 => (r.u16(p + 8) as usize, r.u64(p)),
        _ => return vec![],
    };
    if count == 0 || count > 50_000 {
        return vec![];
    }
    let Some((blk_h, base)) = m.ptr(ptr_val) else { return vec![] };
    let Some(el) = sd.members.get(mem.reference as usize) else { return vec![] };
    let mut out = Vec::with_capacity(count);
    if el.ty == 0x07 {
        for i in 0..count {
            let pv = r.u64(base + i * 8);
            if let Some((th, to)) = m.ptr(pv) {
                let h = if el.extra != 0 { el.extra } else { th };
                out.push((h, to));
            }
        }
    } else if el.ty == 0x05 {
        let h = if el.extra != 0 { el.extra } else { blk_h };
        let esz = m.structs.get(&h).map(|s| s.size as usize).unwrap_or(0);
        if esz > 0 {
            for i in 0..count {
                if base + (i + 1) * esz <= r.sys.len() {
                    out.push((h, base + i * esz));
                }
            }
        }
    }
    out
}

fn read_array_count(m: &Meta<'_>, sd: &StructDef, field_hash: u32, obj_off: usize) -> usize {
    let Some(mem) = sd.members.iter().find(|mm| mm.hash == field_hash) else { return 0 };
    let p = obj_off + mem.off as usize;
    match mem.ty {
        0x5c => m.r.u32(p) as usize,
        0x52 => m.r.u16(p + 8) as usize,
        _ => 0,
    }
}

fn read_pso_string(m: &Meta<'_>, sd: &StructDef, field_hash: u32, obj_off: usize) -> Option<String> {
    let mem = sd.members.iter().find(|mm| mm.hash == field_hash)?;
    let p = obj_off + mem.off as usize;
    if !matches!(mem.ty, 0x42 | 0x44) {
        return None;
    }
    // `0x44` (`atString`, 16 B) uses inline Small-String Optimization (SSO)
    // when byte +0x0F has bit 7 set (`b15 & 0x80 != 0`): bytes `0..(b15 & 0x7F)`
    // hold inline UTF-8 up to 15 bytes.
    if mem.ty == 0x44 {
        if let Some(&b15) = m.r.sys.get(p + 15) {
            if b15 & 0x80 != 0 {
                let len = (b15 & 0x7F) as usize;
                if len <= 15 {
                    let b = m.r.sys.get(p..p + len)?;
                    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                    let s = String::from_utf8_lossy(&b[..end]).into_owned();
                    return (!s.is_empty()).then_some(s);
                }
            }
        }
    }
    let (_, o) = m.ptr(m.r.u64(p))?;
    let max = if mem.ty == 0x44 { m.r.u16(p + 8) as usize } else { 4096 };
    let b = m.r.sys.get(o..(o + max.min(4096)).min(m.r.sys.len()))?;
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = String::from_utf8_lossy(&b[..end]).into_owned();
    (!s.is_empty()).then_some(s)
}

fn decode_route_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<ScheduleRoute> {
    let sd = m.structs.get(&h)?;
    let r = m.r;
    let name = member_off(sd, 0xacec_22be)
        .and_then(|f| resolve_hash(r.u32(o + f), names))
        .unwrap_or_default();
    let sp_o = member_off(sd, 0xf29c_03a4).unwrap_or(0x10);
    let sh_o = member_off(sd, 0xc9bf_0db7).unwrap_or(0x20);
    let ep_o = member_off(sd, 0x6fc1_0890).unwrap_or(0x30);
    let eh_o = member_off(sd, 0x68c5_d73f).unwrap_or(0x40);
    let vehicle_set_name = member_off(sd, 0x8824_c526).and_then(|f| resolve_hash(r.u32(o + f), names));
    Some(ScheduleRoute {
        name,
        start_position: [r.f32(o + sp_o), r.f32(o + sp_o + 4), r.f32(o + sp_o + 8)],
        start_heading: r.f32(o + sh_o),
        end_position: [r.f32(o + ep_o), r.f32(o + ep_o + 4), r.f32(o + ep_o + 8)],
        end_heading: r.f32(o + eh_o),
        vehicle_set_name,
    })
}

fn decode_volume_info_pso(m: &Meta<'_>, h: u32, o: usize) -> Option<ScheduleVolume> {
    let sd = m.structs.get(&h)?;
    let r = m.r;
    let vt = member_off(sd, 0x094b_07ce).map(|f| r.u32(o + f) as i32).unwrap_or(-1);
    let pos_o = member_off(sd, 0x0c92_8991).unwrap_or(0x10);
    let ori_o = member_off(sd, 0x21df_a0ba).unwrap_or(0x20);
    let scl_o = member_off(sd, 0x3cba_3fe6).unwrap_or(0x30);
    let pen_o = member_off(sd, 0x22dc_2c8a);
    Some(ScheduleVolume {
        volume_type: volume_type_name(vt).to_string(),
        position: [r.f32(o + pos_o), r.f32(o + pos_o + 4), r.f32(o + pos_o + 8)],
        orientation: [r.f32(o + ori_o), r.f32(o + ori_o + 4), r.f32(o + ori_o + 8)],
        scale: [r.f32(o + scl_o), r.f32(o + scl_o + 4), r.f32(o + scl_o + 8)],
        is_pen_volume: pen_o.and_then(|f| r.sys.get(o + f)).is_some_and(|&x| x != 0),
    })
}

fn decode_volume_group_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<VolumeGroup> {
    let sd = m.structs.get(&h)?;
    let name = member_off(sd, 0xacec_22be)
        .and_then(|f| resolve_hash(m.r.u32(o + f), names))
        .unwrap_or_default();
    let volumes = read_array_items(m, sd, 0x3a7b_1ad1, o)
        .into_iter()
        .filter_map(|(vh, vo)| decode_volume_info_pso(m, vh, vo))
        .collect();
    let spawn_positions_count = read_array_count(m, sd, 0xdfe3_a794, o);
    let extra_volumes_count = read_array_count(m, sd, 0x0f00_7392, o);
    Some(VolumeGroup { name, volumes, spawn_positions_count, extra_volumes_count })
}

fn decode_task_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<ScheduleTask> {
    let sd = m.structs.get(&h)?;
    let r = m.r;
    let task_type = known_schedule_struct_name(h)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{h:08x}"));

    let min_time_min = member_off(sd, 0x1b11_1453).map(|f| r.f32(o + f));
    let max_time_min = member_off(sd, 0x8444_09fd).map(|f| r.f32(o + f));
    let priority = member_off(sd, 0x9f58_1bdd).map(|f| priority_name(r.u32(o + f) as i32).to_string());
    let ped_role = member_off(sd, 0x224e_2a1d).map(|f| {
        let v = r.u32(o + f) as i32;
        ped_role_name(v).map(str::to_string).unwrap_or_else(|| format!("role_{v}"))
    });
    let scenario_name = member_off(sd, 0x044a_8478).and_then(|f| resolve_hash(r.u32(o + f), names));
    let route_name = member_off(sd, 0x11f8_b538).and_then(|f| resolve_hash(r.u32(o + f), names));
    let vehicle_speed = member_off(sd, 0xc512_3927).map(|f| r.f32(o + f));
    let set_ped_drunk = member_off(sd, 0x5d5b_367a).map(|f| {
        let v = r.u32(o + f) as i32;
        drunk_mode_name(v).map(str::to_string).unwrap_or_else(|| format!("drunk_{v}"))
    });
    let no_spawn = member_off(sd, 0x8a5f_2d90).and_then(|f| r.sys.get(o + f)).map(|&x| x != 0);
    let wait_for_interior = member_off(sd, 0xc947_14b0).and_then(|f| {
        let v = r.u64(o + f);
        (v != 0).then(|| format!("{v:016x}"))
    });
    let condition_type = member_off(sd, 0x86c3_d806).and_then(|f| {
        let (ch, _) = m.ptr(r.u64(o + f))?;
        Some(known_schedule_struct_name(ch).map(str::to_string).unwrap_or_else(|| format!("{ch:08x}")))
    });
    let script_event_guid = member_off(sd, 0x4cc6_8d2b).and_then(|f| {
        let v = r.u64(o + f);
        (v != 0).then(|| format!("{v:016x}"))
    });

    Some(ScheduleTask {
        task_type,
        min_time_min,
        max_time_min,
        priority,
        ped_role,
        scenario_name,
        route_name,
        vehicle_speed,
        set_ped_drunk,
        no_spawn,
        wait_for_interior,
        condition_type,
        script_event_guid,
    })
}

fn decode_task_group_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<TaskGroup> {
    let sd = m.structs.get(&h)?;
    let name = member_off(sd, 0xacec_22be)
        .and_then(|f| resolve_hash(m.r.u32(o + f), names))
        .unwrap_or_default();
    let volume_name = member_off(sd, 0x9460_5f04)
        .and_then(|f| resolve_hash(m.r.u32(o + f), names));
    let tasks = read_array_items(m, sd, 0xd174_01d0, o)
        .into_iter()
        .filter_map(|(th, to)| decode_task_pso(m, th, to, names))
        .collect();
    Some(TaskGroup { name, volume_name, tasks })
}

fn decode_tod_sched_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<TodSchedule> {
    let sd = m.structs.get(&h)?;
    let r = m.r;
    let start_time = read_pso_string(m, sd, 0x90bd_cfad, o).unwrap_or_default();
    let end_time = read_pso_string(m, sd, 0x7e9e_b8bd, o);
    let tasks_name = member_off(sd, 0x8f8d_450d).and_then(|f| resolve_hash(r.u32(o + f), names));
    let spawn_distance = member_off(sd, 0x5611_f065).map(|f| r.f32(o + f)).unwrap_or(0.0);
    let spawn_in_view_min = member_off(sd, 0x4648_6df3).map(|f| r.f32(o + f)).unwrap_or(0.0);
    let spawn_out_of_view_min = member_off(sd, 0x1118_dc05).map(|f| r.f32(o + f)).unwrap_or(0.0);
    let skip_tod_when_finished = member_off(sd, 0x5c00_0805).and_then(|f| r.sys.get(o + f)).is_some_and(|&x| x != 0);
    let vehicle_set_name = member_off(sd, 0x8824_c526).and_then(|f| resolve_hash(r.u32(o + f), names));
    let forced_equipped_weapon = member_off(sd, 0x8fe7_2d7a).and_then(|f| resolve_hash(r.u32(o + f), names));
    let scenario_audio_settings = member_off(sd, 0xdb05_2711).and_then(|f| resolve_hash(r.u32(o + f), names));
    Some(TodSchedule {
        start_time,
        end_time,
        tasks_name,
        spawn_distance,
        spawn_in_view_min,
        spawn_out_of_view_min,
        skip_tod_when_finished,
        vehicle_set_name,
        forced_equipped_weapon,
        scenario_audio_settings,
    })
}

fn decode_schedule_pso(m: &Meta<'_>, h: u32, o: usize, names: &HashMap<u32, String>) -> Option<PedSchedule> {
    let sd = m.structs.get(&h)?;
    let r = m.r;
    let name = member_off(sd, 0xacec_22be)
        .and_then(|f| resolve_hash(r.u32(o + f), names))
        .unwrap_or_default();
    let max_users = member_off(sd, 0x44f1_b77a).map(|f| r.u32(o + f) as i32).unwrap_or(0);
    let outfit_name = member_off(sd, 0xac77_73e7).and_then(|f| resolve_hash(r.u32(o + f), names));
    let no_spawn_after_fleeing_min = member_off(sd, 0x0c1e_2a17).map(|f| r.u32(o + f) as i32);
    let no_spawn_after_dying_min = member_off(sd, 0x7633_446a).map(|f| r.u32(o + f) as i32);
    let tod_ranges = member_off(sd, 0x6097_7c68).and_then(|f| {
        let s = r.sys.get(o + f..o + f + 4)?;
        Some([s[0], s[1], s[2], s[3]])
    });
    let volumes = read_array_items(m, sd, 0x3a7b_1ad1, o)
        .into_iter()
        .filter_map(|(vh, vo)| decode_volume_group_pso(m, vh, vo, names))
        .collect();
    let routes = read_array_items(m, sd, 0x5b96_1ead, o)
        .into_iter()
        .filter_map(|(rh, ro)| decode_route_pso(m, rh, ro, names))
        .collect();
    let task_groups = read_array_items(m, sd, 0xd174_01d0, o)
        .into_iter()
        .filter_map(|(th, to)| decode_task_group_pso(m, th, to, names))
        .collect();
    let tod_schedules = read_array_items(m, sd, 0x1848_847b, o)
        .into_iter()
        .filter_map(|(th, to)| decode_tod_sched_pso(m, th, to, names))
        .collect();
    Some(PedSchedule {
        name,
        max_users,
        outfit_name,
        no_spawn_after_fleeing_min,
        no_spawn_after_dying_min,
        tod_ranges,
        volumes,
        routes,
        task_groups,
        tod_schedules,
    })
}

/// Parse one `CPedSchedulePack` (`8cee47f4`) PSO buffer.
pub fn parse_pso_pack(entry_id: &str, data: &[u8], names: &HashMap<u32, String>) -> Option<SchedulePack> {
    let p = pso::parse(data)?;
    if !p.structs.contains_key(&PACK_STRUCT) {
        return None;
    }
    let m = p.meta();
    let pack_off = *m.objects(PACK_STRUCT).first()?;
    let sd = p.structs.get(&PACK_STRUCT)?;
    let name = member_off(sd, 0xacec_22be)
        .and_then(|f| resolve_hash(m.r.u32(pack_off + f), names))
        .unwrap_or_default();
    let schedules = read_array_items(&m, sd, 0xd247_2999, pack_off)
        .into_iter()
        .filter_map(|(sh, so)| decode_schedule_pso(&m, sh, so, names))
        .collect();
    let shared_volumes = read_array_items(&m, sd, 0x3a7b_1ad1, pack_off)
        .into_iter()
        .filter_map(|(vh, vo)| decode_volume_group_pso(&m, vh, vo, names))
        .collect();
    let shared_routes = read_array_items(&m, sd, 0x5b96_1ead, pack_off)
        .into_iter()
        .filter_map(|(rh, ro)| decode_route_pso(&m, rh, ro, names))
        .collect();
    Some(SchedulePack {
        entry_id: entry_id.to_string(),
        format: "pso",
        name,
        schedules,
        shared_volumes,
        shared_routes,
    })
}

// ---------------------------------------------------------------------------
// RBF0 CPedSchedulePack decoder (plaintext XML tree)
// ---------------------------------------------------------------------------

fn rbf_child<'a>(n: &'a RbfNode, tag: &str) -> Option<&'a RbfNode> {
    n.children.iter().find(|c| c.tag == tag)
}

fn rbf_str(n: &RbfNode, tag: &str) -> Option<String> {
    let c = rbf_child(n, tag)?;
    if let Some(t) = &c.text {
        let s = t.trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    if let Some(RbfVal::Str(s)) = &c.val {
        let s = s.trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    None
}

fn rbf_i32(n: &RbfNode, tag: &str) -> Option<i32> {
    let c = rbf_child(n, tag)?;
    c.val.as_ref().and_then(RbfVal::as_i64).map(|v| v as i32)
}

fn rbf_f32(n: &RbfNode, tag: &str) -> Option<f32> {
    let c = rbf_child(n, tag)?;
    c.val.as_ref().and_then(RbfVal::as_f64).map(|v| v as f32)
}

fn rbf_bool(n: &RbfNode, tag: &str) -> Option<bool> {
    let c = rbf_child(n, tag)?;
    c.val.as_ref().and_then(RbfVal::as_bool)
}

fn rbf_vec3(n: &RbfNode, tag: &str) -> Option<[f32; 3]> {
    let c = rbf_child(n, tag)?;
    match &c.val {
        Some(RbfVal::Vec3(v)) => Some(*v),
        _ => None,
    }
}

fn rbf_attr_str<'a>(n: &'a RbfNode, key: &str) -> Option<&'a str> {
    n.attrs.get(key).and_then(RbfVal::as_str)
}

fn decode_volume_group_rbf(n: &RbfNode) -> VolumeGroup {
    let name = rbf_str(n, "Name").unwrap_or_default();
    let volumes = rbf_child(n, "Volumes")
        .map(|vlist| {
            vlist
                .children
                .iter()
                .map(|vn| ScheduleVolume {
                    volume_type: rbf_str(vn, "VolumeType").unwrap_or_else(|| "Box".into()),
                    position: rbf_vec3(vn, "Position").unwrap_or([0.0; 3]),
                    orientation: rbf_vec3(vn, "Orientation").unwrap_or([0.0; 3]),
                    scale: rbf_vec3(vn, "Scale").unwrap_or([1.0; 3]),
                    is_pen_volume: rbf_bool(vn, "IsPenVolume").unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default();
    let spawn_positions_count = rbf_child(n, "SpawnPositions")
        .and_then(|s| s.text.as_ref())
        .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    let extra_volumes_count = rbf_child(n, "ExtraVolumes").map_or(0, |e| e.children.len());
    VolumeGroup { name, volumes, spawn_positions_count, extra_volumes_count }
}

fn decode_route_rbf(n: &RbfNode) -> ScheduleRoute {
    ScheduleRoute {
        name: rbf_str(n, "Name").unwrap_or_default(),
        start_position: rbf_vec3(n, "StartPosition").unwrap_or([0.0; 3]),
        start_heading: rbf_f32(n, "StartHeading").unwrap_or(0.0),
        end_position: rbf_vec3(n, "EndPosition").unwrap_or([0.0; 3]),
        end_heading: rbf_f32(n, "EndHeading").unwrap_or(0.0),
        vehicle_set_name: rbf_str(n, "VehicleSetName"),
    }
}

fn decode_task_rbf(n: &RbfNode) -> ScheduleTask {
    let task_type = rbf_attr_str(n, "type").unwrap_or("Unknown").to_string();
    let condition_type = rbf_child(n, "Condition")
        .and_then(|c| rbf_attr_str(c, "type"))
        .filter(|&t| !t.eq_ignore_ascii_case("NULL") && !t.is_empty())
        .map(str::to_string);
    ScheduleTask {
        task_type,
        min_time_min: rbf_f32(n, "MinTimeMinutes"),
        max_time_min: rbf_f32(n, "MaxTimeMinutes"),
        priority: rbf_str(n, "Priority"),
        ped_role: rbf_str(n, "PedRole"),
        scenario_name: rbf_str(n, "ScenarioName"),
        route_name: rbf_str(n, "RouteName"),
        vehicle_speed: rbf_f32(n, "VehicleSpeed"),
        set_ped_drunk: rbf_str(n, "SetPedDrunk"),
        no_spawn: rbf_bool(n, "NoSpawn"),
        wait_for_interior: rbf_str(n, "WaitForInterior"),
        condition_type,
        script_event_guid: rbf_child(n, "ScriptEvent").and_then(|e| rbf_str(e, "EventGuid")),
    }
}

/// Parse one `CPedSchedulePack` `RBF0` buffer.
pub fn parse_rbf_pack(entry_id: &str, data: &[u8]) -> Option<SchedulePack> {
    let root = uiflow::parse_rbf_tree(data).ok()?;
    if root.tag != "CPedSchedulePack" {
        return None;
    }
    let name = rbf_str(&root, "Name").unwrap_or_default();
    let schedules = rbf_child(&root, "PedSchedules")
        .map(|ps| {
            ps.children
                .iter()
                .map(|sn| {
                    let sname = rbf_str(sn, "Name").unwrap_or_default();
                    let max_users = rbf_i32(sn, "MaxUsers").unwrap_or(0);
                    let outfit_name = rbf_str(sn, "OutfitName");
                    let no_spawn_after_fleeing_min = rbf_i32(sn, "TimeMinutesDontSpawnAfterFleeing");
                    let no_spawn_after_dying_min = rbf_i32(sn, "TimeMinutesDontSpawnAfterDying");
                    let tod_ranges = rbf_child(sn, "TimeOfDayRanges").map(|r| {
                        [
                            rbf_i32(r, "MorningStartHour").unwrap_or(0) as u8,
                            rbf_i32(r, "MiddayStartHour").unwrap_or(0) as u8,
                            rbf_i32(r, "EveningStartHour").unwrap_or(0) as u8,
                            rbf_i32(r, "NighttimeStartHour").unwrap_or(0) as u8,
                        ]
                    });
                    let volumes = rbf_child(sn, "Volumes")
                        .map(|vl| vl.children.iter().map(decode_volume_group_rbf).collect())
                        .unwrap_or_default();
                    let routes = rbf_child(sn, "Routes")
                        .map(|rl| rl.children.iter().map(decode_route_rbf).collect())
                        .unwrap_or_default();
                    let task_groups = rbf_child(sn, "Tasks")
                        .map(|tl| {
                            tl.children
                                .iter()
                                .map(|tg| TaskGroup {
                                    name: rbf_str(tg, "Name").unwrap_or_default(),
                                    volume_name: rbf_str(tg, "VolumeName"),
                                    tasks: rbf_child(tg, "Tasks")
                                        .map(|il| il.children.iter().map(decode_task_rbf).collect())
                                        .unwrap_or_default(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let tod_schedules = rbf_child(sn, "TimeOfDaySchedules")
                        .map(|ts| {
                            ts.children
                                .iter()
                                .map(|ti| TodSchedule {
                                    start_time: rbf_str(ti, "StartTime").unwrap_or_default(),
                                    end_time: rbf_str(ti, "EndTime"),
                                    tasks_name: rbf_str(ti, "TasksName"),
                                    spawn_distance: rbf_f32(ti, "SpawnDistance").unwrap_or(0.0),
                                    spawn_in_view_min: rbf_f32(ti, "SpawnInViewMin").unwrap_or(0.0),
                                    spawn_out_of_view_min: rbf_f32(ti, "SpawnOutOfViewMin").unwrap_or(0.0),
                                    skip_tod_when_finished: rbf_bool(ti, "SkipTodWhenFinished").unwrap_or(false),
                                    vehicle_set_name: rbf_str(ti, "VehicleSetName"),
                                    forced_equipped_weapon: rbf_str(ti, "ForcedEquippedWeapon"),
                                    scenario_audio_settings: rbf_str(ti, "ScenarioAudioSettings"),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    PedSchedule {
                        name: sname,
                        max_users,
                        outfit_name,
                        no_spawn_after_fleeing_min,
                        no_spawn_after_dying_min,
                        tod_ranges,
                        volumes,
                        routes,
                        task_groups,
                        tod_schedules,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let shared_volumes = rbf_child(&root, "Volumes")
        .map(|vl| vl.children.iter().map(decode_volume_group_rbf).collect())
        .unwrap_or_default();
    let shared_routes = rbf_child(&root, "Routes")
        .map(|rl| rl.children.iter().map(decode_route_rbf).collect())
        .unwrap_or_default();
    Some(SchedulePack {
        entry_id: entry_id.to_string(),
        format: "rbf",
        name,
        schedules,
        shared_volumes,
        shared_routes,
    })
}

/// Scan every `PSO` and `RBF` entry of an archive (e.g. `levels.rpf`) and
/// decode all `CPedSchedulePack` databases.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry], names: &HashMap<u32, String>) -> ScheduleDataset {
    let pso_entries: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let rbf_entries: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Rbf).collect();
    let psos_scanned = pso_entries.len();
    let rbfs_scanned = rbf_entries.len();

    let mut packs: Vec<SchedulePack> = pso_entries
        .par_iter()
        .filter_map(|e| {
            let bytes = crate::scan::read_entry(&archive.path, e).ok()?;
            if !pso::is_pso(&bytes) {
                return None;
            }
            parse_pso_pack(&e.id, &bytes, names)
        })
        .collect();

    let rbf_packs: Vec<SchedulePack> = rbf_entries
        .par_iter()
        .filter_map(|e| {
            let bytes = crate::scan::read_entry(&archive.path, e).ok()?;
            if !crate::rbf::is_rbf(&bytes) {
                return None;
            }
            parse_rbf_pack(&e.id, &bytes)
        })
        .collect();

    packs.extend(rbf_packs);
    packs.sort_by(|a, b| (a.format, &a.name, &a.entry_id).cmp(&(b.format, &b.name, &b.entry_id)));

    ScheduleDataset { packs, psos_scanned, rbfs_scanned }
}

fn in_bbox_xy(p: [f32; 3], bb: [f32; 4]) -> bool {
    p[0] >= bb[0] && p[0] <= bb[2] && p[1] >= bb[1] && p[1] <= bb[3]
}

fn schedule_matches(pack: &SchedulePack, sched: &PedSchedule, filter: &Filter) -> bool {
    if let Some(bb) = filter.bbox {
        let any_vol = sched.volumes.iter().flat_map(|vg| &vg.volumes).any(|v| in_bbox_xy(v.position, bb));
        if !any_vol {
            return false;
        }
    }
    if let Some(q) = &filter.name {
        let ql = q.to_ascii_lowercase();
        let hit = pack.name.to_ascii_lowercase().contains(&ql)
            || sched.name.to_ascii_lowercase().contains(&ql)
            || sched.task_groups.iter().flat_map(|tg| &tg.tasks).any(|t| {
                t.scenario_name.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&ql))
            });
        if !hit {
            return false;
        }
    }
    if let Some(rq) = &filter.role {
        let rl = rq.to_ascii_lowercase();
        let hit = sched.task_groups.iter().flat_map(|tg| &tg.tasks).any(|t| {
            t.ped_role.as_deref().is_some_and(|r| r.to_ascii_lowercase().contains(&rl))
        });
        if !hit {
            return false;
        }
    }
    true
}

/// Summarize all matching `CPedSchedulePack` records.
pub fn summarize(archive_id: &str, ds: &ScheduleDataset, filter: &Filter) -> ScheduleSummary {
    let mut packs_total = 0usize;
    let mut packs_pso = 0usize;
    let mut packs_rbf = 0usize;
    let mut schedules = 0usize;
    let mut volume_groups = 0usize;
    let mut volumes = 0usize;
    let mut routes = 0usize;
    let mut task_groups = 0usize;
    let mut tasks = 0usize;
    let mut tod_schedules = 0usize;
    let mut world_min = [f32::INFINITY; 3];
    let mut world_max = [f32::NEG_INFINITY; 3];
    let mut volume_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut ped_roles: BTreeMap<String, usize> = BTreeMap::new();
    let mut priorities: BTreeMap<String, usize> = BTreeMap::new();
    let mut task_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut condition_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut drunk_modes: BTreeMap<String, usize> = BTreeMap::new();
    let mut tod_start_times: BTreeMap<String, usize> = BTreeMap::new();
    let mut scenarios: HashMap<String, usize> = HashMap::new();

    for pack in &ds.packs {
        let mut pack_matched = false;
        for sched in &pack.schedules {
            if !schedule_matches(pack, sched, filter) {
                continue;
            }
            pack_matched = true;
            schedules += 1;
            routes += sched.routes.len();
            for vg in &sched.volumes {
                volume_groups += 1;
                for v in &vg.volumes {
                    volumes += 1;
                    *volume_types.entry(v.volume_type.clone()).or_default() += 1;
                    for k in 0..3 {
                        if v.position[k].is_finite() && (v.position[0] != 0.0 || v.position[1] != 0.0) {
                            world_min[k] = world_min[k].min(v.position[k]);
                            world_max[k] = world_max[k].max(v.position[k]);
                        }
                    }
                }
            }
            for tg in &sched.task_groups {
                task_groups += 1;
                for t in &tg.tasks {
                    tasks += 1;
                    *task_types.entry(t.task_type.clone()).or_default() += 1;
                    if let Some(r) = &t.ped_role {
                        *ped_roles.entry(r.clone()).or_default() += 1;
                    }
                    if let Some(p) = &t.priority {
                        *priorities.entry(p.clone()).or_default() += 1;
                    }
                    if let Some(c) = &t.condition_type {
                        *condition_types.entry(c.clone()).or_default() += 1;
                    }
                    if let Some(d) = &t.set_ped_drunk {
                        *drunk_modes.entry(d.clone()).or_default() += 1;
                    }
                    if let Some(s) = &t.scenario_name {
                        *scenarios.entry(s.clone()).or_default() += 1;
                    }
                }
            }
            for tod in &sched.tod_schedules {
                tod_schedules += 1;
                if !tod.start_time.is_empty() {
                    *tod_start_times.entry(tod.start_time.clone()).or_default() += 1;
                }
            }
        }
        if pack_matched || (filter.bbox.is_none() && filter.name.is_none() && filter.role.is_none()) {
            packs_total += 1;
            if pack.format == "pso" {
                packs_pso += 1;
            } else {
                packs_rbf += 1;
            }
            routes += pack.shared_routes.len();
            for vg in &pack.shared_volumes {
                volume_groups += 1;
                for v in &vg.volumes {
                    volumes += 1;
                    *volume_types.entry(v.volume_type.clone()).or_default() += 1;
                }
            }
        }
    }

    if !world_min[0].is_finite() {
        world_min = [0.0; 3];
        world_max = [0.0; 3];
    }

    let mut top_scenarios: Vec<(String, usize)> = scenarios.into_iter().collect();
    top_scenarios.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_scenarios.truncate(20);

    ScheduleSummary {
        archive: archive_id.to_string(),
        psos_scanned: ds.psos_scanned,
        rbfs_scanned: ds.rbfs_scanned,
        packs_total,
        packs_pso,
        packs_rbf,
        schedules,
        volume_groups,
        volumes,
        routes,
        task_groups,
        tasks,
        tod_schedules,
        world_min,
        world_max,
        volume_types,
        ped_roles,
        priorities,
        task_types,
        condition_types,
        drunk_modes,
        tod_start_times,
        top_scenarios,
    }
}

/// Export `<out>/schedules/{summary.json,packs.jsonl,schedules.geojson}`.
pub fn export_dataset(
    archive_id: &str,
    ds: &ScheduleDataset,
    filter: &Filter,
    out: &Path,
) -> anyhow::Result<serde_json::Value> {
    use std::io::Write;
    let dir = out.join("schedules");
    std::fs::create_dir_all(&dir)?;

    let summary = summarize(archive_id, ds, filter);
    crate::atomic::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;

    let mut packs_buf = Vec::new();
    let mut gj_buf = Vec::new();
    gj_buf.extend_from_slice(b"{\"type\":\"FeatureCollection\",\"features\":[\n");
    let mut first = true;
    let mut written_packs = 0usize;
    let mut written_features = 0usize;

    for pack in &ds.packs {
        let matched: Vec<&PedSchedule> = pack.schedules.iter().filter(|s| schedule_matches(pack, s, filter)).collect();
        if matched.is_empty() && (filter.bbox.is_some() || filter.name.is_some() || filter.role.is_some()) {
            continue;
        }
        let filtered_pack = SchedulePack {
            entry_id: pack.entry_id.clone(),
            format: pack.format,
            name: pack.name.clone(),
            schedules: matched.iter().map(|&s| s.clone()).collect(),
            shared_volumes: pack.shared_volumes.clone(),
            shared_routes: pack.shared_routes.clone(),
        };
        serde_json::to_writer(&mut packs_buf, &filtered_pack)?;
        packs_buf.push(b'\n');
        written_packs += 1;

        for sched in matched {
            let roles: Vec<String> = {
                let mut v: Vec<String> = sched
                    .task_groups
                    .iter()
                    .flat_map(|tg| &tg.tasks)
                    .filter_map(|t| t.ped_role.clone())
                    .collect();
                v.sort();
                v.dedup();
                v
            };
            let scenarios: Vec<String> = {
                let mut v: Vec<String> = sched
                    .task_groups
                    .iter()
                    .flat_map(|tg| &tg.tasks)
                    .filter_map(|t| t.scenario_name.clone())
                    .collect();
                v.sort();
                v.dedup();
                v
            };
            let tod_times: Vec<String> = sched.tod_schedules.iter().map(|t| t.start_time.clone()).collect();

            for vg in &sched.volumes {
                for v in &vg.volumes {
                    if let Some(bb) = filter.bbox {
                        if !in_bbox_xy(v.position, bb) {
                            continue;
                        }
                    }
                    if !first {
                        gj_buf.extend_from_slice(b",\n");
                    }
                    first = false;
                    let feat = serde_json::json!({
                        "type": "Feature",
                        "geometry": {
                            "type": "Point",
                            "coordinates": [v.position[0], v.position[1], v.position[2]]
                        },
                        "properties": {
                            "kind": "volume",
                            "pack": pack.name,
                            "format": pack.format,
                            "schedule": sched.name,
                            "volume_group": vg.name,
                            "volume_type": v.volume_type,
                            "orientation": v.orientation,
                            "scale": v.scale,
                            "is_pen_volume": v.is_pen_volume,
                            "max_users": sched.max_users,
                            "roles": roles,
                            "scenarios": scenarios,
                            "tod_start_times": tod_times,
                        }
                    });
                    serde_json::to_writer(&mut gj_buf, &feat)?;
                    written_features += 1;
                }
            }

            for rt in &sched.routes {
                let has_coords = rt.start_position.iter().any(|&c| c != 0.0) || rt.end_position.iter().any(|&c| c != 0.0);
                if !has_coords {
                    continue;
                }
                if let Some(bb) = filter.bbox {
                    if !in_bbox_xy(rt.start_position, bb) && !in_bbox_xy(rt.end_position, bb) {
                        continue;
                    }
                }
                if !first {
                    gj_buf.extend_from_slice(b",\n");
                }
                first = false;
                let feat = serde_json::json!({
                    "type": "Feature",
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [
                            [rt.start_position[0], rt.start_position[1], rt.start_position[2]],
                            [rt.end_position[0], rt.end_position[1], rt.end_position[2]],
                        ]
                    },
                    "properties": {
                        "kind": "route",
                        "pack": pack.name,
                        "format": pack.format,
                        "schedule": sched.name,
                        "route_name": rt.name,
                        "start_heading": rt.start_heading,
                        "end_heading": rt.end_heading,
                        "vehicle_set_name": rt.vehicle_set_name,
                        "roles": roles,
                        "tod_start_times": tod_times,
                    }
                });
                serde_json::to_writer(&mut gj_buf, &feat)?;
                written_features += 1;
            }
        }
    }
    let _ = write!(&mut gj_buf, "\n]}}\n");

    crate::atomic::write(dir.join("packs.jsonl"), &packs_buf)?;
    crate::atomic::write(dir.join("schedules.geojson"), &gj_buf)?;

    Ok(serde_json::json!({
        "summary": summary,
        "written_packs": written_packs,
        "written_geojson_features": written_features,
        "out": dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_rbf_name(out: &mut Vec<u8>, names: &mut Vec<String>, name: &str, ty: u8) {
        let id = if let Some(i) = names.iter().position(|n| n == name) {
            i as u16
        } else {
            let i = names.len() as u16;
            names.push(name.to_string());
            let tok = ((ty as u16) << 12) | i;
            out.extend_from_slice(&tok.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            return;
        };
        let tok = ((ty as u16) << 12) | id;
        out.extend_from_slice(&tok.to_le_bytes());
    }

    fn open_el(out: &mut Vec<u8>, names: &mut Vec<String>, tag: &str, attrs: &[(&str, &str)]) {
        push_rbf_name(out, names, tag, 0);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
        for &(k, v) in attrs {
            push_rbf_name(out, names, k, 6);
            out.extend_from_slice(&(v.len() as u16).to_le_bytes());
            out.extend_from_slice(v.as_bytes());
        }
    }

    fn close_el(out: &mut Vec<u8>) {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    }

    fn str_el(out: &mut Vec<u8>, names: &mut Vec<String>, tag: &str, val: &str) {
        open_el(out, names, tag, &[]);
        out.extend_from_slice(&0xFFFDu16.to_le_bytes());
        let mut b = val.as_bytes().to_vec();
        b.push(0);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(&b);
        close_el(out);
    }

    fn vec3_el(out: &mut Vec<u8>, names: &mut Vec<String>, tag: &str, v: [f32; 3]) {
        push_rbf_name(out, names, tag, 5);
        for c in v {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }

    fn f32_el(out: &mut Vec<u8>, names: &mut Vec<String>, tag: &str, v: f32) {
        push_rbf_name(out, names, tag, 4);
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn i32_el(out: &mut Vec<u8>, names: &mut Vec<String>, tag: &str, v: i32) {
        push_rbf_name(out, names, tag, 1);
        out.extend_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn parses_synthetic_rbf_ped_schedule_pack_and_filters() {
        let mut buf = b"RBF0".to_vec();
        let mut names = Vec::new();
        open_el(&mut buf, &mut names, "CPedSchedulePack", &[]);
        str_el(&mut buf, &mut names, "Name", "PSP_Test_Compound");
        open_el(&mut buf, &mut names, "PedSchedules", &[]);
        open_el(&mut buf, &mut names, "Item", &[("type", "CPedScheduleInfo")]);
        str_el(&mut buf, &mut names, "Name", "Compounds/Test/DockGuard");
        i32_el(&mut buf, &mut names, "MaxUsers", 2);
        open_el(&mut buf, &mut names, "Volumes", &[]);
        open_el(&mut buf, &mut names, "Item", &[]);
        str_el(&mut buf, &mut names, "Name", "DockGuard");
        open_el(&mut buf, &mut names, "Volumes", &[]);
        open_el(&mut buf, &mut names, "Item", &[]);
        str_el(&mut buf, &mut names, "VolumeType", "Box");
        vec3_el(&mut buf, &mut names, "Position", [100.0, 200.0, 3.5]);
        vec3_el(&mut buf, &mut names, "Scale", [4.0, 4.0, 3.0]);
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);
        open_el(&mut buf, &mut names, "Tasks", &[]);
        open_el(&mut buf, &mut names, "Item", &[]);
        str_el(&mut buf, &mut names, "Name", "DockGuard");
        str_el(&mut buf, &mut names, "VolumeName", "DockGuard");
        open_el(&mut buf, &mut names, "Tasks", &[]);
        open_el(&mut buf, &mut names, "Item", &[("type", "CTaskScheduleUseScenarioInfo")]);
        f32_el(&mut buf, &mut names, "MinTimeMinutes", 15.0);
        f32_el(&mut buf, &mut names, "MaxTimeMinutes", 30.0);
        str_el(&mut buf, &mut names, "Priority", "High");
        str_el(&mut buf, &mut names, "PedRole", "Guard");
        str_el(&mut buf, &mut names, "ScenarioName", "Stand_Guard_Rifle");
        str_el(&mut buf, &mut names, "SetPedDrunk", "SPD_UseScenarioPointFlag");
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);
        open_el(&mut buf, &mut names, "TimeOfDaySchedules", &[]);
        open_el(&mut buf, &mut names, "Item", &[]);
        str_el(&mut buf, &mut names, "StartTime", "0:00");
        str_el(&mut buf, &mut names, "TasksName", "DockGuard");
        f32_el(&mut buf, &mut names, "SpawnDistance", 200.0);
        close_el(&mut buf);
        close_el(&mut buf);
        open_el(&mut buf, &mut names, "TimeOfDayRanges", &[]);
        i32_el(&mut buf, &mut names, "MorningStartHour", 6);
        i32_el(&mut buf, &mut names, "MiddayStartHour", 12);
        i32_el(&mut buf, &mut names, "EveningStartHour", 18);
        i32_el(&mut buf, &mut names, "NighttimeStartHour", 22);
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);
        close_el(&mut buf);

        let pack = parse_rbf_pack("test_rbf", &buf).expect("parse rbf pack");
        assert_eq!(pack.name, "PSP_Test_Compound");
        assert_eq!(pack.schedules.len(), 1);
        let s = &pack.schedules[0];
        assert_eq!(s.name, "Compounds/Test/DockGuard");
        assert_eq!(s.max_users, 2);
        assert_eq!(s.tod_ranges, Some([6, 12, 18, 22]));
        assert_eq!(s.volumes[0].volumes[0].position, [100.0, 200.0, 3.5]);
        assert_eq!(s.task_groups[0].tasks[0].scenario_name.as_deref(), Some("Stand_Guard_Rifle"));
        assert_eq!(s.tod_schedules[0].start_time, "0:00");

        let ds = ScheduleDataset { packs: vec![pack], psos_scanned: 0, rbfs_scanned: 1 };
        let sum = summarize("levels.rpf", &ds, &Filter::default());
        assert_eq!(sum.packs_rbf, 1);
        assert_eq!(sum.schedules, 1);
        assert_eq!(sum.volumes, 1);
        assert_eq!(sum.ped_roles.get("Guard"), Some(&1));

        let filtered = summarize("levels.rpf", &ds, &Filter { bbox: Some([0.0, 0.0, 50.0, 50.0]), ..Default::default() });
        assert_eq!(filtered.schedules, 0);
    }

    #[test]
    fn enum_tables_match_exact_case_sensitive_joaat() {
        assert_eq!(crate::names::joaat_exact("Thug"), 0x2d9b_a2f8);
        assert_eq!(crate::names::joaat_exact("PerimeterGuard"), 0x5693_622d);
        assert_eq!(crate::names::joaat_exact("Nurse"), 0x3083_3714);
        assert_eq!(crate::names::joaat_exact("SPD_None"), 0xaa89_9f04);
        assert_eq!(crate::names::joaat_exact("SPD_UseScenarioPointFlag"), 0x852d_e4a3);
        assert_eq!(crate::names::joaat_exact("SPD_Sober"), 0xc82e_5492);
        assert_eq!(crate::names::joaat_exact("SPD_Drunk"), 0xd1af_3125);
        assert_eq!(crate::names::joaat_exact("CTaskScheduleTravelInfo"), TRAVEL_INFO_STRUCT);
        assert_eq!(crate::names::joaat_exact("CRouteInfo"), ROUTE_INFO_STRUCT);
        assert_eq!(crate::names::joaat_exact("CAIConditionTimeOfDay"), COND_TOD_STRUCT);
        assert_eq!(crate::names::joaat_exact("CAIConditionDistanceToPlayer"), COND_DIST_PLAYER_STRUCT);
        assert_eq!(crate::names::joaat_exact("RouteName"), 0x11f8_b538);
        assert_eq!(crate::names::joaat_exact("VehicleSpeed"), 0xc512_3927);
        assert_eq!(ped_role_name(1), Some("Thug"));
        assert_eq!(ped_role_name(3), Some("PerimeterGuard"));
        assert_eq!(ped_role_name(6), Some("Nurse"));
        assert_eq!(drunk_mode_name(0), Some("SPD_UseScenarioPointFlag"));
    }

    #[test]
    fn reads_inline_atstring_sso_for_tod_times() {
        let mut sys = vec![0u8; 32];
        // Inline 0x44 atString SSO: "06:30" (5 bytes, b15 = 0x80 | 5)
        sys[0..5].copy_from_slice(b"06:30");
        sys[15] = 0x80 | 5;
        let sd = StructDef {
            hash: TOD_SCHED_STRUCT,
            size: 32,
            members: vec![meta7a::Member { hash: 0x90bd_cfad, off: 0, ty: 0x44, sub: 0, reference: 0, extra: 0 }],
        };
        let mut structs = HashMap::new();
        structs.insert(TOD_SCHED_STRUCT, sd.clone());
        let res = crate::resource::Resource { sys, gfx: vec![], gfx_base: 0 };
        let meta = Meta { r: &res, structs, blocks: vec![], pso: true };
        assert_eq!(read_pso_string(&meta, &sd, 0x90bd_cfad, 0).as_deref(), Some("06:30"));
    }
}
