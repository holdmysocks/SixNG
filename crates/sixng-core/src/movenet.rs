//! RAGE `MoVE` v19 animation state-machine network (`.mrf`) decoder.
//!
//! `MoVE` files live as plain `bin` entries (`sub = "45566f4d"`, magic `b"MoVE"`)
//! in `anim.rpf` and content pack archives such as `pack/story000/story000.rpf`.
//!
//! ## Top-Level Multi-Network Container Layout (little-endian)
//! Each file is a contiguous sequence of 1 or more `MoVE` v19 network blocks
//! (the primary network at index `0`, followed immediately by any inline
//! subnetworks `[1..]`):
//!
//! ```text
//! +0x00  [u8; 4]  magic = b"MoVE"
//! +0x04  u32      version = 19
//! +0x08  [u32; 3] reserved (0)
//! +0x14  u32      crc / network id hash
//! +0x18  u32      def_data_size (covers requests + flags + 12 B + node_data)
//! +0x1c  u32      reserved (0)
//! +0x20  u32      n_requests, followed by n_requests * u32 request hashes
//!        u32      n_flags,    followed by n_flags    * u32 flag hashes
//!        u32      tail_flag   (0, 1, or 2)
//!        u32      n_params,   followed by n_params * { u32 hash, u8 type }
//!                 (type: 0=real, 1=bool, 2=clip, 3=animation, 4=expressions, 7=filter)
//!        [u8; 10] tail10 (zeros when tail_flag < 2; when tail_flag == 2:
//!                 u16 count, u32 node_hash, u32 target_hash)
//!        [u8; N]  node_data, where N = def_data_size - (12 + 4*n_requests + 4*n_flags)
//! ```
//!
//! ## `mvNodeDef` Node Graph Layout
//! Every node inside `node_data` begins with `{ u16 type_id, u16 index, u32 hash }`.
//! Root nodes are either `StateMachine` (`1`) or `MotionTree` (`22`).
//!
//! - **`StateMachine` (`1`) / `InlineStateMachine` (`3`)**:
//!   - `+0x08`: `u32` relative offset to first state (`pos + 8 + off0`).
//!   - `+0x12`: `u8 state_count`, `+0x13`: `u8 transition_count`.
//!   - `+0x24`: `u32` relative offset to outgoing transitions (`pos + 0x24 + r_trans`, non-zero when `transition_count > 0`).
//!   - `+0x50`: `u32 entry_rule_count`, `+0x54`: `u32` relative offset to entry rules (`pos + 0x54 + r_entries`).
//!   - For `InlineStateMachine` (`3`), `+0x58` holds `u32 input_count` followed by `input_count` signed `i32`
//!     relative offsets to input pose nodes; the state table begins at `+0x5c + 4 * input_count` (vs `+0x58` for `StateMachine`).
//!   - State table: `state_count` entries of `{ u32 state_hash, i32 rel_off }` (`entry_pos + 4 + rel_off` -> child `MotionTree` or nested `StateMachine`).
//!   - Outgoing transitions: `transition_count` variable-length `mvTransitionDef` records (size at `+0x10`, duration `f32` at `+0x1c`, signed target `i32` at `+0x48`, condition list at `+0x4c..`).
//!   - Entry selector rules: `entry_rule_count` records (`{ u16 size, u16 cond_count, i32 target_rel_off, ... }`).
//! - **`MotionTree` (`22`)**:
//!   - `+0x08`: `u32` relative offset to the MotionTree's root output node (`pos + 8 + off0`).
//!   - `+0x12`: `u8 child_count`, `+0x13`: `u8 transition_count`.
//!   - `+0x24`: `u32` relative offset to outgoing transitions (`pos + 0x24 + r_trans`).
//!   - `+0x28`: `u32` relative offset to signal/operator blocks (`pos + 0x28 + r_sigs`).
//!   - `+0x2c`: `u32 n_signal_blocks` (each prefixed with `u32 byte_size`).
//! - **Interior pose/blend/filter/clip nodes**: walked top-down from each `MotionTree`'s root output node
//!   via each node type's exact signed `i32` relative child offsets (`Blend2 = 4`, `Add2 = 5`, `Filter = 6`,
//!   `IK = 9`, `BlendN = 10`, `Clip = 11`, `ParameterizedMotion = 12`, `Expression = 13`, `Capture = 15`,
//!   `AddN = 17`, `Identity = 18`, `Merge2 = 19`, `Pose = 20`, `MergeN = 21`, `Invalid = 23`,
//!   `SubNetwork = 25`, `Reference = 28`, `SecondaryMotion = 31`, `Layers = 40`, etc.).

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::joaat;
use crate::scan;
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// FourCC magic at offset `0` of every `MoVE` file (`"MoVE"`).
pub const MAGIC: &[u8; 4] = b"MoVE";
/// Index `sub` hex tag (little-endian `u32` of `"MoVE"`).
pub const SUB_TAG: &str = "45566f4d";
/// Expected RAGE `MoVE` binary version in GTA VI.
pub const VERSION: u32 = 19;

/// Quick check whether a buffer starts with a valid `MoVE` v19 header.
pub fn is_move_file(data: &[u8]) -> bool {
    data.len() >= 0x36 && &data[0..4] == MAGIC && u32::from_le_bytes(data[4..8].try_into().unwrap()) == VERSION
}

/// Human-readable parameter type name from a `MoVE` network's parameter table.
pub fn param_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "real",
        1 => "bool",
        2 => "clip",
        3 => "animation",
        4 => "expressions",
        5 => "parameterized_motion",
        6 => "frame",
        7 => "filter",
        8 => "node_id",
        _ => "unknown",
    }
}

/// Human-readable `mvNodeDef` node type name recovered from retail default node hashes.
pub fn node_type_name(type_id: u16) -> &'static str {
    match type_id {
        1 => "StateMachine",
        2 => "Input",
        3 => "InlineStateMachine",
        4 => "Blend2",
        5 => "Add2",
        6 => "Filter",
        8 => "Frame",
        9 => "IK",
        10 => "BlendN",
        11 => "Clip",
        12 => "ParameterizedMotion",
        13 => "Expression",
        15 => "Capture",
        16 => "Proxy",
        17 => "AddN",
        18 => "Identity",
        19 => "Merge2",
        20 => "Pose",
        21 => "MergeN",
        22 => "MotionTree",
        23 => "Invalid",
        25 => "SubNetwork",
        26 => "Node26",
        27 => "SubNetworkInput",
        28 => "Reference",
        30 => "Node30",
        31 => "SecondaryMotion",
        32 => "PoseModifier",
        33 => "Node33",
        34 => "FilterModifier",
        35 => "Node35",
        36 => "Node36",
        37 => "Node37",
        39 => "ExternalSubNetwork",
        40 => "Layers",
        41 => "Node41",
        43 => "Node43",
        _ => "Unknown",
    }
}

/// Human-readable transition/entry condition type name.
pub fn condition_type_name(cond_type: u16) -> &'static str {
    match cond_type {
        0 => "InRange",
        1 => "OutOfRange",
        2 => "OnRequest",
        3 => "OnFlag",
        4 => "AtEvent",
        5 => "GreaterThan",
        6 => "GreaterThanEqual",
        7 => "LessThan",
        8 => "LessThanEqual",
        9 => "LifetimeGreaterThan",
        10 => "LifetimeLessThan",
        11 => "OnMoveEvent",
        12 => "BoolEqual",
        13 => "NotEqual",
        14 => "TagEvent",
        _ => "Unknown",
    }
}

/// Optional hash-to-name lookup tables loaded from `<work>/index/`.
#[derive(Debug, Default)]
pub struct MoveLookup {
    /// JOAAT (lower-case) hash -> clip dictionary name (from `anim.clipdicts.json` / `levels.clipdicts.json`).
    pub clip_dicts: HashMap<u32, String>,
}

impl MoveLookup {
    /// Load read-only clip dictionary hash tables from `<work>/index/` if present.
    pub fn load(work: &Path) -> Self {
        let mut out = Self::default();
        let idx_dir = work.join("index");
        for fname in ["anim.clipdicts.json", "levels.clipdicts.json"] {
            if let Ok(bytes) = std::fs::read(idx_dir.join(fname)) {
                if let Ok(serde_json::Value::Array(arr)) = serde_json::from_slice(&bytes) {
                    for item in arr {
                        if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                            if !name.is_empty() {
                                out.clip_dicts.entry(joaat(name)).or_insert_with(|| name.to_string());
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveParam {
    pub hash: String,
    pub kind_id: u8,
    pub kind: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveOutputRef {
    pub count: u16,
    pub node_hash: String,
    pub target_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveStateEntry {
    pub hash: String,
    pub target_offset: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveEntryRule {
    pub target_offset: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_hash: Option<String>,
    pub condition_count: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_type_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_flags: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveTransition {
    pub id_hash: String,
    pub flags: u32,
    pub duration: f32,
    pub target_offset: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_hash: Option<String>,
    pub condition_count: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_condition_type_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_condition_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_condition_flags: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_condition_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveClipRef {
    /// `"clipset"`, `"clipdict"`, `"var_clipset"`, or `"param"`.
    pub source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_type: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dict_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dict_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveFilterRef {
    pub dict_hash: String,
    pub filter_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveNode {
    pub offset: u32,
    pub type_id: u16,
    pub type_name: &'static str,
    pub index: u16,
    pub hash: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<MoveStateEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entry_rules: Vec<MoveEntryRule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<MoveTransition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal_block_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<MoveClipRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<MoveFilterRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveNetwork {
    pub index: usize,
    pub version: u32,
    pub crc: String,
    pub def_data_size: u32,
    pub node_data_len: usize,
    pub tail_flag: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<MoveOutputRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<MoveParam>,
    pub root_type_id: u16,
    pub root_type: &'static str,
    pub root_hash: String,
    pub node_count: usize,
    pub edge_errors: usize,
    pub nodes: Vec<MoveNode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveFile {
    pub byte_len: usize,
    pub network_count: usize,
    pub networks: Vec<MoveNetwork>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveFileEntry {
    pub entry_id: String,
    pub offset_hex: String,
    pub file: MoveFile,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveIndexRow {
    pub entry_id: String,
    pub crc: String,
    pub byte_len: usize,
    pub network_count: usize,
    pub root_type: &'static str,
    pub requests: usize,
    pub flags: usize,
    pub params: usize,
    pub total_nodes: usize,
    pub state_machines: usize,
    pub inline_state_machines: usize,
    pub motion_trees: usize,
    pub transitions: usize,
    pub clips: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MoveSummary {
    pub files: usize,
    pub parsed_ok: usize,
    pub failed: usize,
    pub total_bytes: usize,
    pub total_networks: usize,
    pub main_networks: usize,
    pub inline_subnetworks: usize,
    pub total_requests: usize,
    pub total_flags: usize,
    pub total_params: usize,
    pub total_nodes: usize,
    pub state_machines: usize,
    pub inline_state_machines: usize,
    pub motion_trees: usize,
    pub transitions: usize,
    pub entry_rules: usize,
    pub signal_blocks: usize,
    pub static_clips: usize,
    pub param_clips: usize,
    pub resolved_clip_dicts: usize,
    pub edge_errors: usize,
    pub node_type_counts: BTreeMap<String, usize>,
    pub param_kind_counts: BTreeMap<String, usize>,
}

fn ru16(b: &[u8], off: usize) -> Result<u16> {
    let s = b.get(off..off + 2).ok_or_else(|| anyhow::anyhow!("truncated u16 at {off:#x}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn ru32(b: &[u8], off: usize) -> Result<u32> {
    let s = b.get(off..off + 4).ok_or_else(|| anyhow::anyhow!("truncated u32 at {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn ri32(b: &[u8], off: usize) -> Result<i32> {
    let s = b.get(off..off + 4).ok_or_else(|| anyhow::anyhow!("truncated i32 at {off:#x}"))?;
    Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rf32(b: &[u8], off: usize) -> Result<f32> {
    let s = b.get(off..off + 4).ok_or_else(|| anyhow::anyhow!("truncated f32 at {off:#x}"))?;
    Ok(f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rel_target(nd: &[u8], field_off: usize) -> Option<u32> {
    let rel = ri32(nd, field_off).ok()?;
    if rel == 0 {
        return None;
    }
    let tgt = (field_off as i64).checked_add(rel as i64)?;
    if tgt < 0 || (tgt as usize) + 8 > nd.len() {
        return None;
    }
    Some(tgt as u32)
}

fn parse_transitions(nd: &[u8], start: usize, end: usize, count: usize) -> Vec<MoveTransition> {
    let mut out = Vec::with_capacity(count);
    let mut tp = start;
    for _ in 0..count {
        if tp + 0x4c > end || tp + 0x4c > nd.len() {
            break;
        }
        let flags = ru32(nd, tp).unwrap_or(0);
        let id_hash = ru32(nd, tp + 0x0c).unwrap_or(0);
        let tsz = ru32(nd, tp + 0x10).unwrap_or(0) as usize;
        if tsz < 0x4c || tp + tsz > end || tp + tsz > nd.len() {
            break;
        }
        let duration = rf32(nd, tp + 0x1c).unwrap_or(0.0);
        let trel = ri32(nd, tp + 0x48).unwrap_or(0);
        let tgt_i64 = (tp as i64) + 0x48 + (trel as i64);
        let (target_offset, target_hash) = if tgt_i64 >= 0 && (tgt_i64 as usize) + 8 <= nd.len() {
            let off = tgt_i64 as u32;
            let th = ru32(nd, off as usize + 4).ok().map(|h| format!("{h:08x}"));
            (off, th)
        } else {
            (0, None)
        };
        let cond_count = ((flags >> 6) & 0x3f) as u8;
        let (c_id, c_name, c_flags, c_hash) = if tsz >= 0x54 {
            let ct = ru16(nd, tp + 0x4c).unwrap_or(0);
            let cf = ru16(nd, tp + 0x4e).unwrap_or(0);
            let ch = ru32(nd, tp + 0x50).unwrap_or(0);
            (Some(ct), Some(condition_type_name(ct)), Some(cf), Some(format!("{ch:08x}")))
        } else {
            (None, None, None, None)
        };
        out.push(MoveTransition {
            id_hash: format!("{id_hash:08x}"),
            flags,
            duration,
            target_offset,
            target_hash,
            condition_count: cond_count,
            first_condition_type_id: c_id,
            first_condition_type: c_name,
            first_condition_flags: c_flags,
            first_condition_hash: c_hash,
        });
        tp += tsz;
    }
    out
}

fn parse_entry_rules(nd: &[u8], start: usize, count: usize) -> Vec<MoveEntryRule> {
    let mut out = Vec::with_capacity(count);
    let mut ep = start;
    for _ in 0..count {
        if ep + 8 > nd.len() {
            break;
        }
        let esz = ru16(nd, ep).unwrap_or(0) as usize;
        let ecnt = ru16(nd, ep + 2).unwrap_or(0);
        if esz < 8 || ep + esz > nd.len() {
            break;
        }
        let trel = ri32(nd, ep + 4).unwrap_or(0);
        let tgt_i64 = (ep as i64) + 4 + (trel as i64);
        let (target_offset, target_hash) = if tgt_i64 >= 0 && (tgt_i64 as usize) + 8 <= nd.len() {
            let off = tgt_i64 as u32;
            let th = ru32(nd, off as usize + 4).ok().map(|h| format!("{h:08x}"));
            (off, th)
        } else {
            (0, None)
        };
        let (c_id, c_name, c_flags, c_hash) = if esz >= 16 {
            let ct = ru16(nd, ep + 8).unwrap_or(0);
            let cf = ru16(nd, ep + 10).unwrap_or(0);
            let ch = ru32(nd, ep + 12).unwrap_or(0);
            (Some(ct), Some(condition_type_name(ct)), Some(cf), Some(format!("{ch:08x}")))
        } else {
            (None, None, None, None)
        };
        out.push(MoveEntryRule {
            target_offset,
            target_hash,
            condition_count: ecnt,
            condition_type_id: c_id,
            condition_type: c_name,
            condition_flags: c_flags,
            condition_hash: c_hash,
        });
        ep += esz;
    }
    out
}

fn decode_node_graph(nd: &[u8], lookup: Option<&MoveLookup>) -> (Vec<MoveNode>, usize) {
    let mut visited = HashSet::<u32>::new();
    let mut stack = vec![0u32];
    let mut nodes = Vec::new();
    let mut edge_errors = 0usize;

    while let Some(pos_u32) = stack.pop() {
        if !visited.insert(pos_u32) {
            continue;
        }
        let pos = pos_u32 as usize;
        if pos + 8 > nd.len() {
            edge_errors += 1;
            continue;
        }
        let type_id = ru16(nd, pos).unwrap_or(0);
        let index = ru16(nd, pos + 2).unwrap_or(0);
        let hash = ru32(nd, pos + 4).unwrap_or(0);
        if type_id == 0 || type_id > 64 {
            edge_errors += 1;
            continue;
        }

        let mut children = Vec::new();
        let mut inputs = Vec::new();
        let mut states = Vec::new();
        let mut entry_rules = Vec::new();
        let mut transitions = Vec::new();
        let mut signal_block_count = None;
        let mut clip = None;
        let mut filter = None;
        let mut param_hash = None;

        match type_id {
            1 | 3 => {
                // StateMachine (1) or InlineStateMachine (3)
                let min_hdr = if type_id == 1 { 0x58 } else { 0x5c };
                if pos + min_hdr <= nd.len() {
                    let state_count = nd[pos + 0x12] as usize;
                    let trans_count = nd[pos + 0x13] as usize;
                    let r_trans = ru32(nd, pos + 0x24).unwrap_or(0) as usize;
                    let entry_count = ru32(nd, pos + 0x50).unwrap_or(0) as usize;
                    let r_entries = ru32(nd, pos + 0x54).unwrap_or(0) as usize;

                    let n_inputs = if type_id == 3 { ru32(nd, pos + 0x58).unwrap_or(0) as usize } else { 0 };
                    let st_off = if type_id == 1 { 0x58 } else { 0x5c + 4 * n_inputs };

                    if type_id == 3 {
                        for ii in 0..n_inputs {
                            let foff = pos + 0x5c + 4 * ii;
                            if foff + 4 <= nd.len() {
                                if let Some(tgt) = rel_target(nd, foff) {
                                    inputs.push(tgt);
                                    children.push(tgt);
                                } else if ri32(nd, foff).unwrap_or(0) != 0 {
                                    edge_errors += 1;
                                }
                            }
                        }
                    }

                    for si in 0..state_count {
                        let eoff = pos + st_off + 8 * si;
                        if eoff + 8 <= nd.len() {
                            let sh = ru32(nd, eoff).unwrap_or(0);
                            if let Some(tgt) = rel_target(nd, eoff + 4) {
                                states.push(MoveStateEntry { hash: format!("{sh:08x}"), target_offset: tgt });
                                children.push(tgt);
                            } else {
                                edge_errors += 1;
                            }
                        }
                    }

                    let e_pos = pos + 0x54 + r_entries;
                    if trans_count > 0 {
                        let t_pos = pos + 0x24 + r_trans;
                        transitions = parse_transitions(nd, t_pos, e_pos.min(nd.len()), trans_count);
                    }
                    if entry_count > 0 && e_pos < nd.len() {
                        entry_rules = parse_entry_rules(nd, e_pos, entry_count);
                    }
                }
            }
            22 => {
                // MotionTree
                if pos + 0x30 <= nd.len() {
                    let off0 = ru32(nd, pos + 8).unwrap_or(0) as usize;
                    let trans_count = nd[pos + 0x13] as usize;
                    let r_trans = ru32(nd, pos + 0x24).unwrap_or(0) as usize;
                    let r_sigs = ru32(nd, pos + 0x28).unwrap_or(0) as usize;
                    let n_sigs = ru32(nd, pos + 0x2c).unwrap_or(0) as usize;
                    let t_pos = pos + 0x24 + r_trans;
                    let s_pos = pos + 0x28 + r_sigs;
                    if trans_count > 0 {
                        transitions = parse_transitions(nd, t_pos, s_pos.min(nd.len()), trans_count);
                    }
                    // Verify signal/operator blocks
                    let mut sp = s_pos;
                    let mut valid_sigs = 0usize;
                    for _ in 0..n_sigs {
                        if sp + 4 > nd.len() {
                            break;
                        }
                        let ssz = ru32(nd, sp).unwrap_or(0) as usize;
                        if ssz < 4 || sp + ssz > nd.len() {
                            break;
                        }
                        sp += ssz;
                        valid_sigs += 1;
                    }
                    signal_block_count = Some(valid_sigs);
                    let root_child = pos + 8 + off0;
                    if root_child + 8 <= nd.len() {
                        children.push(root_child as u32);
                    } else {
                        edge_errors += 1;
                    }
                }
            }
            4 | 5 => {
                // Blend2 (4) / Add2 (5): child pointers at +0x10 and +0x14
                for o in [0x10usize, 0x14] {
                    if pos + o + 4 <= nd.len() {
                        if let Some(tgt) = rel_target(nd, pos + o) {
                            children.push(tgt);
                        } else if ri32(nd, pos + o).unwrap_or(0) != 0 {
                            edge_errors += 1;
                        }
                    }
                }
            }
            19 => {
                // Merge2 (19): child pointers at +0x0c and +0x10
                for o in [0x0cusize, 0x10] {
                    if pos + o + 4 <= nd.len() {
                        if let Some(tgt) = rel_target(nd, pos + o) {
                            children.push(tgt);
                        } else if ri32(nd, pos + o).unwrap_or(0) != 0 {
                            edge_errors += 1;
                        }
                    }
                }
            }
            6 | 13 | 15 | 26 | 31 | 33 | 34 | 35 | 36 | 37 | 39 | 43 => {
                // Single-child nodes with signed i32 rel_off at +0x0c
                if pos + 0x10 <= nd.len() {
                    if let Some(tgt) = rel_target(nd, pos + 0x0c) {
                        children.push(tgt);
                    } else if ri32(nd, pos + 0x0c).unwrap_or(0) != 0 {
                        edge_errors += 1;
                    }
                }
                if type_id == 6 && pos + 0x18 <= nd.len() {
                    let flags = ru32(nd, pos + 8).unwrap_or(0);
                    if flags == 1 {
                        let dh = ru32(nd, pos + 0x10).unwrap_or(0);
                        let fh = ru32(nd, pos + 0x14).unwrap_or(0);
                        filter = Some(MoveFilterRef { dict_hash: format!("{dh:08x}"), filter_hash: format!("{fh:08x}") });
                    } else if flags == 2 {
                        param_hash = Some(format!("{:08x}", ru32(nd, pos + 0x10).unwrap_or(0)));
                    }
                } else if type_id == 15 && pos + 0x14 <= nd.len() {
                    param_hash = Some(format!("{:08x}", ru32(nd, pos + 0x10).unwrap_or(0)));
                }
            }
            9 => {
                // IK / multi-input: +0x1c = u32 n_children, +0x20 + 4*i = i32 child rel_off
                if pos + 0x20 <= nd.len() {
                    let nk = ru32(nd, pos + 0x1c).unwrap_or(0) as usize;
                    for i in 0..nk.min(64) {
                        let foff = pos + 0x20 + 4 * i;
                        if foff + 4 <= nd.len() {
                            if let Some(tgt) = rel_target(nd, foff) {
                                children.push(tgt);
                            } else if ri32(nd, foff).unwrap_or(0) != 0 {
                                edge_errors += 1;
                            }
                        }
                    }
                }
            }
            10 | 17 | 21 => {
                // BlendN (10), AddN (17), MergeN (21):
                // n_children = (flags >> 25) & 0x7f; child array starts at +0x18 (+4 if flags&0x0c == 0x08, +8 if == 0x04)
                if pos + 0x18 <= nd.len() {
                    let flags = ru32(nd, pos + 8).unwrap_or(0);
                    let nk = ((flags >> 25) & 0x7f) as usize;
                    let extra = match flags & 0x0c {
                        0x08 => 4,
                        0x04 => 8,
                        _ => 0,
                    };
                    let arr_off = 0x18 + extra;
                    for i in 0..nk {
                        let foff = pos + arr_off + 4 * i;
                        if foff + 4 <= nd.len() {
                            if let Some(tgt) = rel_target(nd, foff) {
                                children.push(tgt);
                            } else if ri32(nd, foff).unwrap_or(0) != 0 {
                                edge_errors += 1;
                            }
                        }
                    }
                }
            }
            27 => {
                // SubNetworkInput: single child at +0x14
                if pos + 0x18 <= nd.len() {
                    if let Some(tgt) = rel_target(nd, pos + 0x14) {
                        children.push(tgt);
                    } else if ri32(nd, pos + 0x14).unwrap_or(0) != 0 {
                        edge_errors += 1;
                    }
                }
            }
            28 => {
                // Reference: has input child at +0x0c when +0x10 != 0
                if pos + 0x14 <= nd.len() && ru32(nd, pos + 0x10).unwrap_or(0) != 0 {
                    if let Some(tgt) = rel_target(nd, pos + 0x0c) {
                        children.push(tgt);
                    } else if ri32(nd, pos + 0x0c).unwrap_or(0) != 0 {
                        edge_errors += 1;
                    }
                }
            }
            30 => {
                // Node30: single child at +0x08
                if pos + 0x0c <= nd.len() {
                    if let Some(tgt) = rel_target(nd, pos + 0x08) {
                        children.push(tgt);
                    } else if ri32(nd, pos + 0x08).unwrap_or(0) != 0 {
                        edge_errors += 1;
                    }
                }
            }
            32 => {
                // PoseModifier: single child at +0x10
                if pos + 0x14 <= nd.len() {
                    if let Some(tgt) = rel_target(nd, pos + 0x10) {
                        children.push(tgt);
                    } else if ri32(nd, pos + 0x10).unwrap_or(0) != 0 {
                        edge_errors += 1;
                    }
                }
            }
            40 => {
                // Layers: +0x10 = u32 n_layers, +0x14 + 4*i = i32 child rel_off
                if pos + 0x14 <= nd.len() {
                    let nk = ru32(nd, pos + 0x10).unwrap_or(0) as usize;
                    for i in 0..nk.min(64) {
                        let foff = pos + 0x14 + 4 * i;
                        if foff + 4 <= nd.len() {
                            if let Some(tgt) = rel_target(nd, foff) {
                                children.push(tgt);
                            } else if ri32(nd, foff).unwrap_or(0) != 0 {
                                edge_errors += 1;
                            }
                        }
                    }
                }
            }
            11 => {
                // Clip leaf: flags&3 == 1 -> static { src_type, dict_hash, clip_hash }; == 2 -> param_hash
                if pos + 0x10 <= nd.len() {
                    let flags = ru32(nd, pos + 8).unwrap_or(0);
                    match flags & 3 {
                        1 if pos + 0x18 <= nd.len() => {
                            let src_type = ru32(nd, pos + 0x0c).unwrap_or(0);
                            let dict_h = ru32(nd, pos + 0x10).unwrap_or(0);
                            let clip_h = ru32(nd, pos + 0x14).unwrap_or(0);
                            let source = match src_type {
                                0 => "clipset",
                                1 => "clipdict",
                                2 => "var_clipset",
                                _ => "static_other",
                            };
                            let dict_name = if src_type == 1 {
                                lookup.and_then(|l| l.clip_dicts.get(&dict_h).cloned())
                            } else {
                                None
                            };
                            clip = Some(MoveClipRef {
                                source,
                                source_type: Some(src_type),
                                dict_hash: Some(format!("{dict_h:08x}")),
                                dict_name,
                                clip_hash: Some(format!("{clip_h:08x}")),
                                param_hash: None,
                            });
                        }
                        2 => {
                            let ph = ru32(nd, pos + 0x0c).unwrap_or(0);
                            clip = Some(MoveClipRef {
                                source: "param",
                                source_type: None,
                                dict_hash: None,
                                dict_name: None,
                                clip_hash: None,
                                param_hash: Some(format!("{ph:08x}")),
                            });
                        }
                        _ => {}
                    }
                }
            }
            8 | 25 => {
                // Frame (8) & SubNetwork (25) leaf nodes: parameter hash at +0x0c
                if pos + 0x10 <= nd.len() {
                    param_hash = Some(format!("{:08x}", ru32(nd, pos + 0x0c).unwrap_or(0)));
                }
            }
            _ => {
                // Leaf nodes: Input (2), ParameterizedMotion (12), Proxy (16), Identity (18),
                // Pose (20), Invalid (23), Node41 (41).
            }
        }

        for &c in &children {
            if !visited.contains(&c) {
                stack.push(c);
            }
        }

        nodes.push(MoveNode {
            offset: pos_u32,
            type_id,
            type_name: node_type_name(type_id),
            index,
            hash: format!("{hash:08x}"),
            children,
            inputs,
            states,
            entry_rules,
            transitions,
            signal_block_count,
            clip,
            filter,
            param_hash,
        });
    }

    nodes.sort_by_key(|n| n.offset);
    (nodes, edge_errors)
}

/// Parse a complete `MoVE` v19 binary file (main network + all inline subnetworks).
pub fn parse_file(data: &[u8], lookup: Option<&MoveLookup>) -> Result<MoveFile> {
    if !is_move_file(data) {
        bail!("not a MoVE v{VERSION} network file");
    }
    let mut pos = 0usize;
    let mut networks = Vec::new();
    while pos < data.len() {
        if pos + 0x20 > data.len() || &data[pos..pos + 4] != MAGIC {
            bail!("missing MoVE magic at offset {pos:#x}");
        }
        let version = ru32(data, pos + 4)?;
        if version != VERSION {
            bail!("unsupported MoVE version {version} at {pos:#x} (expected {VERSION})");
        }
        let crc = ru32(data, pos + 0x14)?;
        let def_data_size = ru32(data, pos + 0x18)?;

        let mut p = pos + 0x20;
        let n_requests = ru32(data, p)? as usize;
        p += 4;
        if p + 4 * n_requests > data.len() {
            bail!("truncated request table ({n_requests} entries) at {p:#x}");
        }
        let mut requests = Vec::with_capacity(n_requests);
        for _ in 0..n_requests {
            requests.push(format!("{:08x}", ru32(data, p)?));
            p += 4;
        }

        let n_flags = ru32(data, p)? as usize;
        p += 4;
        if p + 4 * n_flags > data.len() {
            bail!("truncated flag table ({n_flags} entries) at {p:#x}");
        }
        let mut flags = Vec::with_capacity(n_flags);
        for _ in 0..n_flags {
            flags.push(format!("{:08x}", ru32(data, p)?));
            p += 4;
        }

        let tail_flag = ru32(data, p)?;
        p += 4;
        let n_params = ru32(data, p)? as usize;
        p += 4;
        if p + 5 * n_params + 10 > data.len() {
            bail!("truncated parameter table ({n_params} entries) at {p:#x}");
        }
        let mut params = Vec::with_capacity(n_params);
        for _ in 0..n_params {
            let ph = ru32(data, p)?;
            let kind_id = data[p + 4];
            params.push(MoveParam { hash: format!("{ph:08x}"), kind_id, kind: param_kind_name(kind_id) });
            p += 5;
        }

        let output_ref = if tail_flag == 2 {
            let count = ru16(data, p)?;
            let node_hash = ru32(data, p + 2)?;
            let target_hash = ru32(data, p + 6)?;
            Some(MoveOutputRef {
                count,
                node_hash: format!("{node_hash:08x}"),
                target_hash: format!("{target_hash:08x}"),
            })
        } else {
            None
        };
        p += 10;

        let overhead = 12usize
            .checked_add(4 * n_requests)
            .and_then(|v| v.checked_add(4 * n_flags))
            .ok_or_else(|| anyhow::anyhow!("table size overflow at {pos:#x}"))?;
        let node_len = (def_data_size as usize)
            .checked_sub(overhead)
            .ok_or_else(|| anyhow::anyhow!("def_data_size {def_data_size} smaller than header tables ({overhead}) at {pos:#x}"))?;
        if p + node_len > data.len() {
            bail!("truncated node_data ({node_len} B) at {p:#x} (file len {})", data.len());
        }
        let nd = &data[p..p + node_len];
        p += node_len;

        if nd.len() < 8 {
            bail!("empty node_data at {pos:#x}");
        }
        let root_type_id = ru16(nd, 0)?;
        let root_hash = ru32(nd, 4)?;
        let (nodes, edge_errors) = decode_node_graph(nd, lookup);

        networks.push(MoveNetwork {
            index: networks.len(),
            version,
            crc: format!("{crc:08x}"),
            def_data_size,
            node_data_len: node_len,
            tail_flag,
            output_ref,
            requests,
            flags,
            params,
            root_type_id,
            root_type: node_type_name(root_type_id),
            root_hash: format!("{root_hash:08x}"),
            node_count: nodes.len(),
            edge_errors,
            nodes,
        });
        pos = p;
    }
    Ok(MoveFile { byte_len: data.len(), network_count: networks.len(), networks })
}

/// Extract and decode all `MoVE` v19 animation networks from an indexed archive.
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<(MoveSummary, Vec<MoveFileEntry>)> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;
    let lookup = MoveLookup::load(work);

    let mut summary = MoveSummary::default();
    let mut entries = Vec::new();

    for e in ix.entries.iter().filter(|e| e.kind == Kind::Bin && e.sub == SUB_TAG) {
        summary.files += 1;
        let Ok(raw) = scan::read_entry(&archive.path, e) else {
            summary.failed += 1;
            continue;
        };
        match parse_file(&raw, Some(&lookup)) {
            Ok(file) => {
                summary.parsed_ok += 1;
                summary.total_bytes += file.byte_len;
                summary.total_networks += file.network_count;
                if file.network_count > 0 {
                    summary.main_networks += 1;
                    summary.inline_subnetworks += file.network_count - 1;
                }
                for net in &file.networks {
                    summary.total_requests += net.requests.len();
                    summary.total_flags += net.flags.len();
                    summary.total_params += net.params.len();
                    summary.total_nodes += net.nodes.len();
                    summary.edge_errors += net.edge_errors;
                    for p in &net.params {
                        *summary.param_kind_counts.entry(p.kind.to_string()).or_insert(0) += 1;
                    }
                    for n in &net.nodes {
                        *summary.node_type_counts.entry(format!("{}:{}", n.type_id, n.type_name)).or_insert(0) += 1;
                        match n.type_id {
                            1 => summary.state_machines += 1,
                            3 => summary.inline_state_machines += 1,
                            22 => summary.motion_trees += 1,
                            _ => {}
                        }
                        summary.transitions += n.transitions.len();
                        summary.entry_rules += n.entry_rules.len();
                        if let Some(sc) = n.signal_block_count {
                            summary.signal_blocks += sc;
                        }
                        if let Some(c) = &n.clip {
                            if c.source == "param" {
                                summary.param_clips += 1;
                            } else {
                                summary.static_clips += 1;
                                if c.dict_name.is_some() {
                                    summary.resolved_clip_dicts += 1;
                                }
                            }
                        }
                    }
                }
                entries.push(MoveFileEntry {
                    entry_id: e.id.clone(),
                    offset_hex: format!("{:#x}", e.off),
                    file,
                });
            }
            Err(_) => {
                summary.failed += 1;
            }
        }
    }

    Ok((summary, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_i32(buf: &mut [u8], off: usize, v: i32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f32(buf: &mut [u8], off: usize, v: f32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn wrap_move_block(crc: u32, reqs: &[u32], flgs: &[u32], tail_flag: u32, pars: &[(u32, u8)], tail10: [u8; 10], nd: &[u8]) -> Vec<u8> {
        let def_data_size = (12 + 4 * reqs.len() + 4 * flgs.len() + nd.len()) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&[0u8; 12]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&def_data_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(reqs.len() as u32).to_le_bytes());
        for &r in reqs {
            out.extend_from_slice(&r.to_le_bytes());
        }
        out.extend_from_slice(&(flgs.len() as u32).to_le_bytes());
        for &f in flgs {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out.extend_from_slice(&tail_flag.to_le_bytes());
        out.extend_from_slice(&(pars.len() as u32).to_le_bytes());
        for &(h, t) in pars {
            out.extend_from_slice(&h.to_le_bytes());
            out.push(t);
        }
        out.extend_from_slice(&tail10);
        out.extend_from_slice(nd);
        out
    }

    #[test]
    fn parse_synthetic_multi_network_graph() {
        // Network 0: StateMachine (2 states: MT0 @ 0x78 with 1 transition -> MT1 @ 0x160; 1 entry rule -> MT1)
        // Inside MT0: 1 transition (0x54 B), 1 signal block (0x10 B), 2 nodes: Clip (static, 0x34 B) + Capture (0x14 B, root).
        // Inside MT1: 0 transitions, 0 signals, 1 node: BlendN (flags 0x04880018, 2 children -> Identity + ParamClip).
        let mut nd0 = vec![0u8; 0x220];
        // StateMachine @ 0x00 (header 0x58, 2 states @ 0x58..0x68, 1 entry rule @ 0x68..0x78)
        put_u16(&mut nd0, 0x00, 1);
        put_u32(&mut nd0, 0x04, 0x1997_df3c);
        put_u32(&mut nd0, 0x08, 0x70); // 8 + 0x70 = 0x78 (MT0)
        nd0[0x12] = 2; // 2 states
        nd0[0x13] = 0; // 0 SM transitions
        put_u32(&mut nd0, 0x50, 1); // 1 entry rule
        put_u32(&mut nd0, 0x54, 0x14); // 0x54 + 0x14 = 0x68
        // state[0] @ 0x58 -> MT0 @ 0x78 (rel = 0x78 - 0x5c = 0x1c)
        put_u32(&mut nd0, 0x58, 0x1111_0001);
        put_i32(&mut nd0, 0x5c, 0x1c);
        // state[1] @ 0x60 -> MT1 @ 0x160 (rel = 0x160 - 0x64 = 0xfc)
        put_u32(&mut nd0, 0x60, 0x1111_0002);
        put_i32(&mut nd0, 0x64, 0xfc);
        // entry_rule[0] @ 0x68 (16 B) -> MT1 @ 0x160 (rel = 0x160 - 0x6c = 0xf4), OnRequest 0xaaaa0001
        put_u16(&mut nd0, 0x68, 16);
        put_u16(&mut nd0, 0x6a, 1);
        put_i32(&mut nd0, 0x6c, 0xf4);
        put_u16(&mut nd0, 0x70, 2); // OnRequest
        put_u16(&mut nd0, 0x72, 0);
        put_u32(&mut nd0, 0x74, 0xaaaa_0001);

        // MT0 @ 0x78: header 0x30 (0x78..0xa8), 1 transition @ 0xa8..0xfc (0x54 B), 1 sig @ 0xfc..0x10c (0x10 B),
        // Clip @ 0x10c..0x140 (0x34 B), Capture (root) @ 0x140..0x154 (0x14 B).
        put_u16(&mut nd0, 0x78, 22);
        put_u32(&mut nd0, 0x7c, 0x1111_0001);
        put_u32(&mut nd0, 0x80, 0xc0); // 0x78 + 8 + 0xc0 = 0x140 (Capture root)
        nd0[0x78 + 0x12] = 2; // 2 child nodes
        nd0[0x78 + 0x13] = 1; // 1 transition
        put_u32(&mut nd0, 0x78 + 0x24, 0x0c); // 0x9c + 0x0c = 0xa8
        put_u32(&mut nd0, 0x78 + 0x28, 0x5c); // 0xa0 + 0x5c = 0xfc
        put_u32(&mut nd0, 0x78 + 0x2c, 1); // 1 signal block
        // Transition @ 0xa8 (0x54 B) -> MT1 @ 0x160 (target_rel at 0xa8+0x48 = 0xf0 -> 0x160 - 0xf0 = 0x70)
        put_u32(&mut nd0, 0xa8, 0x5541_4042); // 1 condition
        put_u32(&mut nd0, 0xa8 + 0x0c, 0x3333_0001);
        put_u32(&mut nd0, 0xa8 + 0x10, 0x54);
        put_f32(&mut nd0, 0xa8 + 0x1c, 0.25);
        put_i32(&mut nd0, 0xa8 + 0x48, 0x70);
        put_u16(&mut nd0, 0xa8 + 0x4c, 3); // OnFlag
        put_u16(&mut nd0, 0xa8 + 0x4e, 1); // negated
        put_u32(&mut nd0, 0xa8 + 0x50, 0xbbbb_0001);
        // Signal block @ 0xfc (0x10 B)
        put_u32(&mut nd0, 0xfc, 0x10);
        // Clip (static clipdict) @ 0x10c
        let dict_h = joaat("synthetic_test_clipdict");
        put_u16(&mut nd0, 0x10c, 11);
        put_u16(&mut nd0, 0x10e, 0);
        put_u32(&mut nd0, 0x110, 0xe71b_d32a);
        put_u32(&mut nd0, 0x114, 0x0000_5569); // mode 1 = static
        put_u32(&mut nd0, 0x118, 1); // clipdict
        put_u32(&mut nd0, 0x11c, dict_h);
        put_u32(&mut nd0, 0x120, 0x4444_0001);
        // Capture @ 0x140 -> child Clip @ 0x10c (rel at 0x14c: 0x10c - 0x14c = -0x40)
        put_u16(&mut nd0, 0x140, 15);
        put_u16(&mut nd0, 0x142, 1);
        put_u32(&mut nd0, 0x144, 0x2572_81ca);
        put_u32(&mut nd0, 0x148, 2);
        put_i32(&mut nd0, 0x14c, -0x40);
        put_u32(&mut nd0, 0x150, 0x5555_0001);

        // MT1 @ 0x160: header 0x30 (0x160..0x190), BlendN @ 0x190 (flags 0x04880018 -> 2 kids at +0x1c/+0x20),
        // Identity @ 0x1d0 (8 B), ParamClip @ 0x1d8 (0x2c B).
        put_u16(&mut nd0, 0x160, 22);
        put_u32(&mut nd0, 0x164, 0x1111_0002);
        put_u32(&mut nd0, 0x168, 0x28); // 0x160 + 8 + 0x28 = 0x190 (BlendN)
        nd0[0x160 + 0x12] = 3;
        put_u32(&mut nd0, 0x160 + 0x24, 0x0c);
        put_u32(&mut nd0, 0x160 + 0x28, 0x08);
        put_u32(&mut nd0, 0x160 + 0x2c, 0);
        // BlendN @ 0x190 (flags 0x04880018: 2 children at +0x1c = 0x1ac, +0x20 = 0x1b0)
        put_u16(&mut nd0, 0x190, 10);
        put_u32(&mut nd0, 0x194, 0xb956_ec76);
        put_u32(&mut nd0, 0x198, 0x0488_0018);
        put_i32(&mut nd0, 0x1ac, 0x1d0 - 0x1ac); // Identity @ 0x1d0
        put_i32(&mut nd0, 0x1b0, 0x1d8 - 0x1b0); // ParamClip @ 0x1d8
        // Identity @ 0x1d0
        put_u16(&mut nd0, 0x1d0, 18);
        put_u32(&mut nd0, 0x1d4, 0xc39b_293a);
        // ParamClip @ 0x1d8
        put_u16(&mut nd0, 0x1d8, 11);
        put_u32(&mut nd0, 0x1dc, 0xe71b_d32a);
        put_u32(&mut nd0, 0x1e0, 0x0000_556a); // mode 2 = param
        put_u32(&mut nd0, 0x1e4, 0x6666_0001);

        // Network 1 (inline subnetwork with tail_flag = 2): MotionTree -> Identity
        let mut nd1 = vec![0u8; 0x38];
        put_u16(&mut nd1, 0x00, 22);
        put_u32(&mut nd1, 0x04, 0x33b1_a2bb);
        put_u32(&mut nd1, 0x08, 0x28);
        nd1[0x12] = 1;
        put_u32(&mut nd1, 0x24, 0x0c);
        put_u32(&mut nd1, 0x28, 0x08);
        put_u16(&mut nd1, 0x30, 18);
        put_u32(&mut nd1, 0x34, 0xf8ad_11f4);

        let mut tail10 = [0u8; 10];
        tail10[0..2].copy_from_slice(&1u16.to_le_bytes());
        tail10[2..6].copy_from_slice(&0x7777_0001u32.to_le_bytes());
        tail10[6..10].copy_from_slice(&0x8888_0002u32.to_le_bytes());

        let mut raw = wrap_move_block(0xcafe_0001, &[0xaaaa_0001], &[0xbbbb_0001], 0, &[(0x6666_0001, 2)], [0u8; 10], &nd0);
        raw.extend_from_slice(&wrap_move_block(0xcafe_0002, &[], &[], 2, &[(0x9999_0001, 0)], tail10, &nd1));

        let mut lookup = MoveLookup::default();
        lookup.clip_dicts.insert(dict_h, "synthetic_test_clipdict".into());

        assert!(is_move_file(&raw));
        let parsed = parse_file(&raw, Some(&lookup)).expect("parse synthetic MoVE");
        assert_eq!(parsed.network_count, 2);

        let n0 = &parsed.networks[0];
        assert_eq!(n0.root_type, "StateMachine");
        assert_eq!(n0.edge_errors, 0);
        assert_eq!(n0.node_count, 8); // SM + MT0 + Clip + Capture + MT1 + BlendN + Identity + ParamClip
        let sm = n0.nodes.iter().find(|n| n.offset == 0).unwrap();
        assert_eq!(sm.states.len(), 2);
        assert_eq!(sm.entry_rules.len(), 1);
        assert_eq!(sm.entry_rules[0].condition_type, Some("OnRequest"));
        let mt0 = n0.nodes.iter().find(|n| n.offset == 0x78).unwrap();
        assert_eq!(mt0.transitions.len(), 1);
        assert!((mt0.transitions[0].duration - 0.25).abs() < 1e-6);
        assert_eq!(mt0.transitions[0].first_condition_type, Some("OnFlag"));
        assert_eq!(mt0.transitions[0].first_condition_flags, Some(1));
        assert_eq!(mt0.signal_block_count, Some(1));
        let static_clip = n0.nodes.iter().find(|n| n.offset == 0x10c).unwrap();
        assert_eq!(static_clip.clip.as_ref().unwrap().dict_name.as_deref(), Some("synthetic_test_clipdict"));
        let param_clip = n0.nodes.iter().find(|n| n.offset == 0x1d8).unwrap();
        assert_eq!(param_clip.clip.as_ref().unwrap().param_hash.as_deref(), Some("66660001"));

        let n1 = &parsed.networks[1];
        assert_eq!(n1.root_type, "MotionTree");
        assert_eq!(n1.edge_errors, 0);
        assert_eq!(n1.output_ref.as_ref().unwrap().node_hash, "77770001");
        assert_eq!(n1.output_ref.as_ref().unwrap().target_hash, "88880002");
    }

    #[test]
    fn rejects_invalid_or_truncated_move() {
        assert!(!is_move_file(b"NOPE"));
        assert!(parse_file(b"MoVE\x12\x00\x00\x00", None).is_err());
        let mut bad = vec![0u8; 64];
        bad[0..4].copy_from_slice(MAGIC);
        put_u32(&mut bad, 4, VERSION);
        put_u32(&mut bad, 0x18, 9999);
        assert!(parse_file(&bad, None).is_err());
    }
}
