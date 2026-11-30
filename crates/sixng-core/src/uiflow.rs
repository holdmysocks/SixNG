//! Native UI flow graph, screen/view definitions, audio feedback contexts, and
//! Bink 2 movie subtitle timelines (`sixng ui-flow`).
//!
//! Decodes the structured `RBF0` binary XML databases in `data.rpf`:
//! - `rage__fwuiFlowBlock`: hierarchical UI navigation state machine (`ID`,
//!   `EntryPoints`, `ExitPoints`, recursive `FlowRoot` nodes with `State` type
//!   and `LinkMap` transitions).
//! - `UIScreen`: screen definitions (`Name`, `Screen/ID`, `InputContextType`,
//!   `BehaviorSet/Behaviors`, `BindingSet/LinkRequests`).
//! - `UIMovieView`: Scaleform `.gfx` view bindings (`Name`, `MovieFileName`,
//!   `DrawPriority`, `TopDraw`).
//! - `uiFeedbackContext`: UI navigation & triggered audio feedback mappings
//!   (`ID`, `DefaultSoundSet`, `NavigationFeedbackList`, `TriggeredFeedbackList`).
//! - `CMovieSubtitleContainer`: timed subtitle cues for Bink 2 movies
//!   (`TextBlockName`, `pCutsceneEventArgsList` `CMovieSubtitleEventArg`,
//!   `pCutsceneEventList` `CMovieSubtitleEvent`), joined by basename against
//!   `BINK_FILE` movie paths and exportable as SubRip `.srt`.

use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub enum RbfVal {
    Int(i64),
    Bool(bool),
    Float(f64),
    Vec3([f32; 3]),
    Str(String),
}

impl RbfVal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            RbfVal::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            RbfVal::Int(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            RbfVal::Float(v) => Some(*v),
            RbfVal::Int(v) => Some(*v as f64),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            RbfVal::Bool(v) => Some(*v),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RbfNode {
    pub tag: String,
    pub attrs: BTreeMap<String, RbfVal>,
    pub children: Vec<RbfNode>,
    pub val: Option<RbfVal>,
    pub text: Option<String>,
}

impl RbfNode {
    fn child(&self, tag: &str) -> Option<&RbfNode> {
        self.children.iter().find(|c| c.tag == tag)
    }

    fn child_text(&self, tag: &str) -> Option<String> {
        let c = self.child(tag)?;
        if let Some(t) = &c.text {
            return (!t.is_empty()).then(|| t.clone());
        }
        c.val.as_ref().and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string)
    }

    fn attr_str(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).and_then(RbfVal::as_str)
    }
}

/// Parse an `RBF0` binary XML blob into an [`RbfNode`] tree.
pub fn parse_rbf_tree(d: &[u8]) -> Result<RbfNode> {
    if !d.starts_with(b"RBF0") {
        bail!("not an RBF0 file");
    }
    let mut p = 4usize;
    let mut wide = false;
    let mut names: Vec<String> = Vec::new();

    let read_u16 = |p: &mut usize| -> Result<u16> {
        let b = d.get(*p..*p + 2).ok_or_else(|| anyhow::anyhow!("truncated RBF0 u16 at {:#x}", *p))?;
        *p += 2;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    };
    let read_u32 = |p: &mut usize| -> Result<u32> {
        let b = d.get(*p..*p + 4).ok_or_else(|| anyhow::anyhow!("truncated RBF0 u32 at {:#x}", *p))?;
        *p += 4;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    };
    let read_name = |p: &mut usize, names: &mut Vec<String>, id: usize| -> Result<String> {
        if id == names.len() {
            let len = read_u16(p)? as usize;
            let b = d.get(*p..*p + len).ok_or_else(|| anyhow::anyhow!("truncated RBF0 name at {:#x}", *p))?;
            *p += len;
            let s = String::from_utf8_lossy(b).into_owned();
            names.push(s.clone());
            Ok(s)
        } else {
            names.get(id).cloned().ok_or_else(|| anyhow::anyhow!("bad RBF0 name id {id}"))
        }
    };
    let read_val = |p: &mut usize, ty: u8, wide: bool| -> Result<RbfVal> {
        match ty {
            1 => {
                if wide {
                    let b = d.get(*p..*p + 8).ok_or_else(|| anyhow::anyhow!("truncated i64"))?;
                    *p += 8;
                    Ok(RbfVal::Int(i64::from_le_bytes(b.try_into().unwrap())))
                } else {
                    let b = d.get(*p..*p + 4).ok_or_else(|| anyhow::anyhow!("truncated i32"))?;
                    *p += 4;
                    Ok(RbfVal::Int(i32::from_le_bytes(b.try_into().unwrap()) as i64))
                }
            }
            2 => Ok(RbfVal::Bool(false)),
            3 => Ok(RbfVal::Bool(true)),
            4 => {
                if wide {
                    let b = d.get(*p..*p + 8).ok_or_else(|| anyhow::anyhow!("truncated f64"))?;
                    *p += 8;
                    Ok(RbfVal::Float(f64::from_le_bytes(b.try_into().unwrap())))
                } else {
                    let b = d.get(*p..*p + 4).ok_or_else(|| anyhow::anyhow!("truncated f32"))?;
                    *p += 4;
                    Ok(RbfVal::Float(f32::from_le_bytes(b.try_into().unwrap()) as f64))
                }
            }
            5 => {
                let b = d.get(*p..*p + 12).ok_or_else(|| anyhow::anyhow!("truncated vec3"))?;
                *p += 12;
                let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
                Ok(RbfVal::Vec3([f(0), f(4), f(8)]))
            }
            6 => {
                let len = read_u16(p)? as usize;
                let b = d.get(*p..*p + len).ok_or_else(|| anyhow::anyhow!("truncated str"))?;
                *p += len;
                Ok(RbfVal::Str(String::from_utf8_lossy(b).into_owned()))
            }
            _ => bail!("unknown RBF0 value type {ty}"),
        }
    };

    let mut stack: Vec<RbfNode> = Vec::new();
    let mut root: Option<RbfNode> = None;

    while p < d.len() {
        let tok = read_u16(&mut p)?;
        match tok {
            0xfffb => {
                let ver = read_u16(&mut p)?;
                wide = ver >= 1;
            }
            0xffff => {
                let Some(node) = stack.pop() else {
                    bail!("unexpected RBF0 close token");
                };
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                    break;
                }
            }
            0xfffd => {
                let len = read_u32(&mut p)? as usize;
                let b = d.get(p..p + len).ok_or_else(|| anyhow::anyhow!("truncated RBF0 text"))?;
                p += len;
                let trimmed = b.strip_suffix(&[0]).unwrap_or(b);
                if let Some(top) = stack.last_mut() {
                    top.text = Some(String::from_utf8_lossy(trimmed).into_owned());
                }
            }
            t if t >= 0xfff0 => bail!("unknown RBF0 token {t:#06x}"),
            t => {
                let ty = (t >> 12) as u8;
                let id = (t & 0x0fff) as usize;
                let tag = read_name(&mut p, &mut names, id)?;
                if ty == 0 {
                    let _zero = read_u32(&mut p)?;
                    let ac = read_u16(&mut p)? as usize;
                    let mut attrs = BTreeMap::new();
                    for _ in 0..ac {
                        let atok = read_u16(&mut p)?;
                        let aty = (atok >> 12) as u8;
                        let aid = (atok & 0x0fff) as usize;
                        let aname = read_name(&mut p, &mut names, aid)?;
                        let aval = read_val(&mut p, aty, wide)?;
                        attrs.insert(aname, aval);
                    }
                    stack.push(RbfNode { tag, attrs, ..Default::default() });
                } else {
                    let val = read_val(&mut p, ty, wide)?;
                    let node = RbfNode { tag, val: Some(val), ..Default::default() };
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                        break;
                    }
                }
            }
        }
    }

    root.ok_or_else(|| anyhow::anyhow!("empty RBF0 document"))
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FlowLink {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub immediate: Option<bool>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FlowNode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_type: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<FlowLink>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<FlowNode>,
}

impl FlowNode {
    fn count_nodes(&self) -> usize {
        1 + self.children.iter().map(FlowNode::count_nodes).sum::<usize>()
    }
    fn count_links(&self) -> usize {
        self.links.len() + self.children.iter().map(FlowNode::count_links).sum::<usize>()
    }
    fn collect_state_types(&self, out: &mut BTreeMap<String, usize>) {
        if let Some(st) = &self.state_type {
            *out.entry(st.clone()).or_insert(0) += 1;
        }
        for c in &self.children {
            c.collect_state_types(out);
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FlowBlock {
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entry_points: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exit_points: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<FlowNode>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UiScreen {
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_context: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub behaviors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<String>,
    pub child_count: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UiMovieView {
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub movie_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draw_priority: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_draw: Option<bool>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NavFeedback {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TriggeredFeedback {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UiFeedbackContext {
    pub entry_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_sound_set: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub navigation: Vec<NavFeedback>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub triggered: Vec<TriggeredFeedback>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MovieSubtitleCue {
    pub start_sec: f64,
    pub duration_sec: f64,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub event_id: i64,
    pub object_id: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MovieSubtitles {
    pub entry_id: String,
    pub text_block: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_movie: Option<String>,
    pub cues: Vec<MovieSubtitleCue>,
}

fn fmt_srt_time(secs: f64) -> String {
    let ms_total = (secs.max(0.0) * 1000.0).round() as u64;
    let ms = ms_total % 1000;
    let s = (ms_total / 1000) % 60;
    let m = (ms_total / 60_000) % 60;
    let h = ms_total / 3_600_000;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

impl MovieSubtitles {
    /// Format this container's timed cues as a SubRip (`.srt`) subtitle file.
    /// Uses `duration_sec` when positive, otherwise falls back to the gap to
    /// the next cue (clamped to `[0.5, 4.0]` seconds).
    pub fn format_srt(&self) -> String {
        let mut out = String::new();
        for (i, c) in self.cues.iter().enumerate() {
            let end = if c.duration_sec > 0.05 {
                c.start_sec + c.duration_sec
            } else if let Some(nxt) = self.cues.get(i + 1) {
                let gap = (nxt.start_sec - c.start_sec).clamp(0.5, 4.0);
                c.start_sec + gap
            } else {
                c.start_sec + 2.0
            };
            out.push_str(&format!("{}\n{} --> {}\n", i + 1, fmt_srt_time(c.start_sec), fmt_srt_time(end)));
            if let Some(actor) = &c.actor {
                out.push_str(&format!("[{actor}] {}\n\n", c.label));
            } else {
                out.push_str(&format!("{}\n\n", c.label));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UiFlowSummary {
    pub rbf_files: usize,
    pub flow_blocks: usize,
    pub flow_nodes: usize,
    pub flow_links: usize,
    pub flow_state_types: usize,
    pub screens: usize,
    pub movie_views: usize,
    pub unique_gfx_movies: usize,
    pub feedback_contexts: usize,
    pub feedback_nav_rules: usize,
    pub feedback_trigger_rules: usize,
    pub movie_subtitle_containers: usize,
    pub movie_subtitle_cues: usize,
    pub matched_bink_movies: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UiFlowCatalog {
    pub archive: String,
    pub summary: UiFlowSummary,
    pub rbf_root_counts: BTreeMap<String, usize>,
    pub flow_state_types: BTreeMap<String, usize>,
    pub flow_blocks: Vec<FlowBlock>,
    pub screens: Vec<UiScreen>,
    pub movie_views: Vec<UiMovieView>,
    pub feedback_contexts: Vec<UiFeedbackContext>,
    pub movie_subtitles: Vec<MovieSubtitles>,
}

fn parse_flow_node(node: &RbfNode) -> FlowNode {
    let id = node.child_text("ID");
    let state_type = node
        .child("State")
        .and_then(|st| st.attr_str("type"))
        .map(str::to_string);
    let mut links = Vec::new();
    if let Some(lm) = node.child("LinkMap") {
        for item in &lm.children {
            let key = item.attr_str("key").map(str::to_string);
            let target_path = item.child_text("TargetPath");
            let link_type = item.child_text("LinkType");
            let immediate = item.child("Immediate").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_bool);
            if target_path.is_some() || key.is_some() {
                links.push(FlowLink { key, target_path, link_type, immediate });
            }
        }
    }
    let mut children = Vec::new();
    if let Some(ch) = node.child("Children") {
        for item in &ch.children {
            children.push(parse_flow_node(item));
        }
    }
    FlowNode { id, state_type, links, children }
}

pub fn decode_flow_block(entry_id: &str, root: &RbfNode) -> FlowBlock {
    let id = root.child_text("ID");
    let collect_items = |tag: &str| -> Vec<String> {
        root.child(tag)
            .map(|n| {
                n.children
                    .iter()
                    .filter_map(|it| it.text.clone().or_else(|| it.child_text("ID")).or_else(|| it.attr_str("key").map(str::to_string)))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let entry_points = collect_items("EntryPoints");
    let exit_points = collect_items("ExitPoints");
    let flow_root = root.child("FlowRoot").map(parse_flow_node);
    FlowBlock { entry_id: entry_id.to_string(), id, entry_points, exit_points, root: flow_root }
}

pub fn decode_ui_screen(entry_id: &str, root: &RbfNode) -> UiScreen {
    let name = root.child_text("Name");
    let screen_id = root.child("Screen").and_then(|s| s.child_text("ID"));
    let input_context = root.child_text("InputContextType");
    let mut behaviors = Vec::new();
    if let Some(bs) = root.child("BehaviorSet").and_then(|b| b.child("Behaviors")) {
        for it in &bs.children {
            if let Some(ty) = it.attr_str("type") {
                behaviors.push(ty.to_string());
            }
        }
    }
    let mut bindings = Vec::new();
    if let Some(bs) = root.child("BindingSet").and_then(|b| b.child("LinkRequests")) {
        for it in &bs.children {
            if let Some(mp) = it.child_text("MemberPath") {
                bindings.push(mp);
            }
        }
    }
    let child_count = root.child("Children").map(|c| c.children.len()).unwrap_or(0);
    UiScreen { entry_id: entry_id.to_string(), name, screen_id, input_context, behaviors, bindings, child_count }
}

pub fn decode_ui_movie_view(entry_id: &str, root: &RbfNode) -> UiMovieView {
    let name = root.child_text("Name");
    let movie_file = root.child_text("MovieFileName");
    let draw_priority = root.child("DrawPriority").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_i64);
    let top_draw = root.child("TopDraw").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_bool);
    UiMovieView { entry_id: entry_id.to_string(), name, movie_file, draw_priority, top_draw }
}

pub fn decode_feedback_context(entry_id: &str, root: &RbfNode) -> UiFeedbackContext {
    let id = root.child_text("ID");
    let default_sound_set = root.child_text("DefaultSoundSet");
    let mut navigation = Vec::new();
    if let Some(nl) = root.child("NavigationFeedbackList") {
        for it in &nl.children {
            navigation.push(NavFeedback {
                input_style: it.child_text("InputStyle"),
                direction: it.child_text("Direction"),
                sound: it.child_text("sound"),
            });
        }
    }
    let mut triggered = Vec::new();
    if let Some(tl) = root.child("TriggeredFeedbackList") {
        for it in &tl.children {
            triggered.push(TriggeredFeedback {
                trigger: it.child_text("trigger"),
                condition: it.child_text("condition"),
                sound: it.child_text("sound"),
            });
        }
    }
    UiFeedbackContext { entry_id: entry_id.to_string(), id, default_sound_set, navigation, triggered }
}

pub fn decode_movie_subtitles(entry_id: &str, root: &RbfNode, bink_basenames: &HashMap<String, String>) -> MovieSubtitles {
    let text_block = root.child_text("TextBlockName").unwrap_or_default();
    let matched_movie = bink_basenames.get(&text_block.to_ascii_lowercase()).cloned();
    let args: Vec<(String, Option<String>, f64)> = root
        .child("pCutsceneEventArgsList")
        .map(|l| {
            l.children
                .iter()
                .map(|it| {
                    let label = it.child_text("cName").unwrap_or_default();
                    let actor = it.child_text("m_cOptionalActor");
                    let dur = it
                        .child("fSubtitleDuration")
                        .and_then(|n| n.val.as_ref())
                        .and_then(RbfVal::as_f64)
                        .unwrap_or(0.0);
                    (label, actor, dur)
                })
                .collect()
        })
        .unwrap_or_default();

    let mut cues = Vec::new();
    if let Some(el) = root.child("pCutsceneEventList") {
        for it in &el.children {
            let start_sec = it.child("fTime").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_f64).unwrap_or(0.0);
            let event_id = it.child("iEventId").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_i64).unwrap_or(0);
            let arg_idx = it.child("iEventArgsIndex").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_i64).unwrap_or(-1);
            let object_id = it.child("iObjectId").and_then(|n| n.val.as_ref()).and_then(RbfVal::as_i64).unwrap_or(0);
            if arg_idx >= 0 {
                if let Some((label, actor, dur)) = args.get(arg_idx as usize) {
                    if !label.is_empty() {
                        cues.push(MovieSubtitleCue {
                            start_sec,
                            duration_sec: *dur,
                            label: label.clone(),
                            actor: actor.clone(),
                            event_id,
                            object_id,
                        });
                    }
                }
            }
        }
    }
    cues.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
    MovieSubtitles { entry_id: entry_id.to_string(), text_block, matched_movie, cues }
}

/// Build a lowercase basename (without `.bk2`/`.bik`) -> normalized relative
/// path map from `BINK_FILE` movie paths.
pub fn bink_basename_map(paths: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for p in paths {
        let base = p.rsplit('/').next().unwrap_or(p);
        let low = base.to_ascii_lowercase();
        let stem = low.strip_suffix(".bk2").or_else(|| low.strip_suffix(".bik")).unwrap_or(&low);
        if !stem.is_empty() {
            map.entry(stem.to_string()).or_insert_with(|| p.clone());
        }
    }
    map
}

/// Extract the full [`UiFlowCatalog`] from an indexed archive (typically
/// `data.rpf`), matching `CMovieSubtitleContainer` text blocks against Bink 2
/// movie paths from indexed content XMLs.
pub fn extract_from_archive(game_root: &Path, work_dir: &Path, archive: &crate::game::ArchiveInfo) -> Result<UiFlowCatalog> {
    let ix = crate::scan::load_index(&crate::scan::index_path(&work_dir.join("index"), &archive.id))?;
    let bink_paths = crate::bink::collect_xml_paths(game_root, work_dir);
    let bink_map = bink_basename_map(&bink_paths);

    let rbf_entries: Vec<&crate::scan::Entry> = ix
        .entries
        .iter()
        .filter(|e| e.kind == crate::classify::Kind::Rbf)
        .collect();

    let parsed: Vec<(String, RbfNode)> = rbf_entries
        .par_iter()
        .filter_map(|e| {
            let bytes = crate::scan::read_entry(&archive.path, e).ok()?;
            let root = parse_rbf_tree(&bytes).ok()?;
            Some((e.id.clone(), root))
        })
        .collect();

    let mut cat = UiFlowCatalog { archive: archive.id.clone(), ..Default::default() };
    cat.summary.rbf_files = parsed.len();

    for (eid, root) in &parsed {
        *cat.rbf_root_counts.entry(root.tag.clone()).or_insert(0) += 1;
        match root.tag.as_str() {
            "rage__fwuiFlowBlock" => cat.flow_blocks.push(decode_flow_block(eid, root)),
            "UIScreen" => cat.screens.push(decode_ui_screen(eid, root)),
            "UIMovieView" => cat.movie_views.push(decode_ui_movie_view(eid, root)),
            "uiFeedbackContext" => cat.feedback_contexts.push(decode_feedback_context(eid, root)),
            "CMovieSubtitleContainer" => cat.movie_subtitles.push(decode_movie_subtitles(eid, root, &bink_map)),
            _ => {}
        }
    }

    cat.flow_blocks.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.entry_id.cmp(&b.entry_id)));
    cat.screens.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    cat.movie_views.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    cat.feedback_contexts.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.entry_id.cmp(&b.entry_id)));
    cat.movie_subtitles.sort_by(|a, b| a.text_block.cmp(&b.text_block).then_with(|| a.entry_id.cmp(&b.entry_id)));

    let mut gfx_set = HashSet::new();
    for fb in &cat.flow_blocks {
        if let Some(r) = &fb.root {
            cat.summary.flow_nodes += r.count_nodes();
            cat.summary.flow_links += r.count_links();
            r.collect_state_types(&mut cat.flow_state_types);
        }
    }
    for mv in &cat.movie_views {
        if let Some(f) = &mv.movie_file {
            gfx_set.insert(f.to_ascii_lowercase());
        }
    }

    cat.summary.flow_blocks = cat.flow_blocks.len();
    cat.summary.flow_state_types = cat.flow_state_types.len();
    cat.summary.screens = cat.screens.len();
    cat.summary.movie_views = cat.movie_views.len();
    cat.summary.unique_gfx_movies = gfx_set.len();
    cat.summary.feedback_contexts = cat.feedback_contexts.len();
    cat.summary.feedback_nav_rules = cat.feedback_contexts.iter().map(|f| f.navigation.len()).sum();
    cat.summary.feedback_trigger_rules = cat.feedback_contexts.iter().map(|f| f.triggered.len()).sum();
    cat.summary.movie_subtitle_containers = cat.movie_subtitles.len();
    cat.summary.movie_subtitle_cues = cat.movie_subtitles.iter().map(|m| m.cues.len()).sum();
    cat.summary.matched_bink_movies = cat.movie_subtitles.iter().filter(|m| m.matched_movie.is_some()).count();

    Ok(cat)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RbfBuilder {
        buf: Vec<u8>,
        names: HashMap<String, u16>,
    }

    impl RbfBuilder {
        fn new() -> Self {
            let mut buf = b"RBF0".to_vec();
            buf.extend_from_slice(&0xfffbu16.to_le_bytes());
            buf.extend_from_slice(&1u16.to_le_bytes()); // v1 (8-byte numbers)
            Self { buf, names: HashMap::new() }
        }
        fn name_id(&mut self, name: &str) -> (u16, bool) {
            if let Some(&id) = self.names.get(name) {
                (id, false)
            } else {
                let id = self.names.len() as u16;
                self.names.insert(name.to_string(), id);
                (id, true)
            }
        }
        fn push_name(&mut self, name: &str, ty: u16) {
            let (id, is_new) = self.name_id(name);
            self.buf.extend_from_slice(&((ty << 12) | id).to_le_bytes());
            if is_new {
                self.buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
                self.buf.extend_from_slice(name.as_bytes());
            }
        }
        fn open(&mut self, tag: &str, attrs: &[(&str, &str)]) {
            self.push_name(tag, 0);
            self.buf.extend_from_slice(&0u32.to_le_bytes());
            self.buf.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
            for (k, v) in attrs {
                self.push_name(k, 6);
                self.buf.extend_from_slice(&(v.len() as u16).to_le_bytes());
                self.buf.extend_from_slice(v.as_bytes());
            }
        }
        fn close(&mut self) {
            self.buf.extend_from_slice(&0xffffu16.to_le_bytes());
        }
        fn text_elem(&mut self, tag: &str, txt: &str) {
            self.open(tag, &[]);
            self.buf.extend_from_slice(&0xfffdu16.to_le_bytes());
            self.buf.extend_from_slice(&((txt.len() + 1) as u32).to_le_bytes());
            self.buf.extend_from_slice(txt.as_bytes());
            self.buf.push(0);
            self.close();
        }
        fn int_elem(&mut self, tag: &str, v: i64) {
            self.push_name(tag, 1);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        fn float_elem(&mut self, tag: &str, v: f64) {
            self.push_name(tag, 4);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        fn bool_elem(&mut self, tag: &str, v: bool) {
            self.push_name(tag, if v { 3 } else { 2 });
        }
    }

    #[test]
    fn parses_synthetic_flow_block_and_movie_subtitles() {
        // 1. FlowBlock
        let mut b = RbfBuilder::new();
        b.open("rage__fwuiFlowBlock", &[]);
        b.text_elem("ID", "example_flow");
        b.open("EntryPoints", &[]);
        b.text_elem("Item", "start");
        b.close();
        b.open("FlowRoot", &[]);
        b.text_elem("ID", "root");
        b.open("State", &[("type", "rage__StateFlowblockHost")]);
        b.close();
        b.open("LinkMap", &[]);
        b.open("Item", &[("key", "go_next")]);
        b.text_elem("TargetPath", "root/child_a");
        b.bool_elem("Immediate", true);
        b.close();
        b.close();
        b.open("Children", &[]);
        b.open("Item", &[]);
        b.text_elem("ID", "child_a");
        b.open("State", &[("type", "StateUIObjectStreamedSceneHost")]);
        b.close();
        b.close();
        b.close();
        b.close();
        b.close();

        let tree = parse_rbf_tree(&b.buf).unwrap();
        let fb = decode_flow_block("data@0", &tree);
        assert_eq!(fb.id.as_deref(), Some("example_flow"));
        assert_eq!(fb.entry_points, vec!["start"]);
        let r = fb.root.unwrap();
        assert_eq!(r.count_nodes(), 2);
        assert_eq!(r.count_links(), 1);
        assert_eq!(r.links[0].target_path.as_deref(), Some("root/child_a"));
        assert_eq!(r.links[0].immediate, Some(true));

        // 2. MovieSubtitles + SRT output + Bink movie match
        let mut s = RbfBuilder::new();
        s.open("CMovieSubtitleContainer", &[]);
        s.text_elem("TextBlockName", "SAMPLE_CLIP");
        s.open("pCutsceneEventArgsList", &[]);
        s.open("Item", &[("type", "CMovieSubtitleEventArg")]);
        s.text_elem("cName", "DUMMY_0");
        s.float_elem("fSubtitleDuration", 0.0);
        s.close();
        s.open("Item", &[("type", "CMovieSubtitleEventArg")]);
        s.text_elem("cName", "LINE_01");
        s.text_elem("m_cOptionalActor", "HOST");
        s.float_elem("fSubtitleDuration", 2.5);
        s.close();
        s.close();
        s.open("pCutsceneEventList", &[]);
        s.open("Item", &[("type", "CMovieSubtitleEvent")]);
        s.float_elem("fTime", 1.25);
        s.int_elem("iEventId", 30);
        s.int_elem("iEventArgsIndex", 1);
        s.int_elem("iObjectId", 1);
        s.close();
        s.close();
        s.close();

        let stree = parse_rbf_tree(&s.buf).unwrap();
        let bmap = bink_basename_map(&["cat/SAMPLE_CLIP.bk2".to_string()]);
        let subs = decode_movie_subtitles("data@100", &stree, &bmap);
        assert_eq!(subs.text_block, "SAMPLE_CLIP");
        assert_eq!(subs.matched_movie.as_deref(), Some("cat/SAMPLE_CLIP.bk2"));
        assert_eq!(subs.cues.len(), 1);
        assert_eq!(subs.cues[0].label, "LINE_01");
        assert_eq!(subs.cues[0].actor.as_deref(), Some("HOST"));
        let srt = subs.format_srt();
        assert!(srt.contains("00:00:01,250 --> 00:00:03,750"));
        assert!(srt.contains("[HOST] LINE_01"));
    }
}
