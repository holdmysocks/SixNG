//! Story flow tags, mission names, and mission story order.
//!
//! Two kinds of protected metadata in the story pack (read through the RPF9
//! table of contents at run time, with no game names or order stored here):
//!
//! 1. **Ambient-rule files (RBF)** name the content tags the story flow sets,
//!    as text: one per finished mission, `Flow<Arc words><Mission words>Complete`.
//!    A scene name starts with the mission id, `<arc>_<mission>`, whose parts
//!    are short forms of those words (letters left out, none added or reordered).
//!    [`match_names`] pairs the two by that rule.
//! 2. **The story flow graph and content node catalog (PSO)** store the
//!    directed activation graph of story nodes (root `bddc5950`: node map,
//!    outgoing activation links, chapter-tag nodes, and per-node content UUIDs)
//!    together with the content catalog (`d74d16e6` / `199c43cd`: UUID ->
//!    mission id hash, group hash, and node type hash). [`compute_flow_entries`]
//!    condenses the activation graph into strongly connected components, computes
//!    the topological story progression from the graph root (with entry-BFS
//!    ordering inside multi-strand hub components), derives chapter boundaries
//!    from `FlowChapterN` tag nodes, and [`match_order`] pairs the result with
//!    scene mission ids by lowercase joaat.

use crate::export::Workspace;
use crate::meta7a::joaat;
use crate::pso::{self, Pso};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

/// Protected files larger than this are not ambient-rule files.
const MAX_RULE_FILE: u64 = 1 << 20;
/// Protected PSO files larger than this are not the story flow graph or content catalog.
const MAX_FLOW_PSO: u64 = 16 << 20;
const CACHE_VERSION: u32 = 1;
const ORDER_CACHE_VERSION: u32 = 1;

/// Struct and member hashes of the story flow PSO files.
mod flow_hashes {
    /// Content node catalog root (`d74d16e6`) and its 224-byte node records (`199c43cd`).
    pub const CONTENT_NODE: u32 = 0x199c_43cd;
    pub const NODE_UUID: u32 = 0xe30a_73b2;
    pub const NODE_ID: u32 = 0xf862_8ad3;
    pub const NODE_GROUP: u32 = 0xcf0f_5c35;
    pub const NODE_TYPE: u32 = 0xf60c_0503;
    /// Node type hash for main story missions in the content catalog.
    pub const MAIN_MISSION_TYPE: u32 = 0x303b_6e25;

    /// Story flow graph root (`bddc5950`) and its sub-structs.
    pub const FLOW_GRAPH_ROOT: u32 = 0xbddc_5950;
    pub const GRAPH_ROOT_NODE: u32 = 0x671d_4ee2;
    pub const GRAPH_NODES_MAP: u32 = 0xe492_ee45;
    pub const GRAPH_NODE_PROPS: u32 = 0xeab9_e422;

    /// SwissTable group fields (control bytes and slot array) and map entry key/value.
    pub const MAP_CTRL: u32 = 0xb879_4c89;
    pub const MAP_SLOTS: u32 = 0x93c4_95af;
    pub const ENTRY_KEY: u32 = 0x6098_a50e;
    pub const ENTRY_VALUE: u32 = 0x063f_a3f2;

    /// Flow node (`362fb68d`) -> port container (`7b503542`) -> port map (`dfa67420`)
    /// -> port lists (`33f9f692`), where `50c89589` holds outgoing activation targets.
    pub const NODE_PORTS_CONTAINER: u32 = 0xd900_0d42;
    pub const PORTS_MAP: u32 = 0xdfa6_7420;
    pub const PORT_ACTIVATE: u32 = 0x50c8_9589;

    /// Node property table (`a16a1668`): hash properties and UUID properties.
    pub const PROPS_HASH: u32 = 0x1626_2cbf;
    pub const PROPS_UUID: u32 = 0xb35d_bac1;
}

/// Names for missions and arcs, keyed by their scene-name ids
/// (`mny_kidnp`, and its arc `mny`).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Names {
    pub arcs: BTreeMap<String, String>,
    pub missions: BTreeMap<String, String>,
}

impl Names {
    /// "Arc: Mission", "Arc" or nothing, for a mission id.
    pub fn label(&self, mission: &str) -> Option<String> {
        let arc = mission.rsplit_once('_').map(|(a, _)| a).unwrap_or(mission);
        match (self.arcs.get(arc), self.missions.get(mission)) {
            (Some(a), Some(m)) => Some(format!("{a}: {m}")),
            (Some(a), None) => Some(a.clone()),
            (None, Some(m)) => Some(m.clone()),
            (None, None) => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    tags: Vec<String>,
}

/// The flow tags of the story pack: from `<work>/index/story_flow_tags.json`,
/// or read from the pack (a few seconds; needs the game executable for the
/// table of contents) and then cached.
pub fn tags(ws: &Workspace) -> Result<Vec<String>> {
    let path = ws.index_dir().join("story_flow_tags.json");
    if let Ok(b) = std::fs::read(&path) {
        if let Ok(c) = serde_json::from_slice::<Cache>(&b) {
            if c.version == CACHE_VERSION {
                return Ok(c.tags);
            }
        }
    }
    let a = ws.resolve(crate::cutscene::STORY_ARCHIVE)?;
    let tags = read_tags(&ws.game, &a.path)?;
    std::fs::create_dir_all(ws.index_dir())?;
    crate::atomic::write(&path, serde_json::to_vec(&Cache { version: CACHE_VERSION, tags: tags.clone() })?)?;
    Ok(tags)
}

/// Mission and arc names for the given mission ids, from the story pack.
pub fn names(ws: &Workspace, missions: &[String]) -> Result<Names> {
    Ok(match_names(&tags(ws)?, missions))
}

/// Every `Flow…` tag named in the protected RBF files of an archive and
/// the archives stored in it.
pub fn read_tags(game: &Path, archive: &Path) -> Result<Vec<String>> {
    use crate::rpf9toc;
    let mut cipher = crate::gamecipher::open(game)?;
    let mut f = std::fs::File::open(archive).with_context(|| format!("open {}", archive.display()))?;
    let mut out = BTreeSet::new();
    let mut todo = vec![0u64];
    while let Some(base) = todo.pop() {
        let toc = rpf9toc::open_toc(cipher.as_mut(), &mut f, base).with_context(|| format!("table of contents at {base:#x}"))?;
        if !toc.has_entries() {
            continue;
        }
        let files = toc.files()?;
        for e in &files {
            if e.crypto.is_none() || e.resource.is_some() || e.unpacked > MAX_RULE_FILE {
                continue;
            }
            let Ok((d, _)) = rpf9toc::read_file(cipher.as_mut(), &mut f, base, e) else { continue };
            if let Ok((xml, _)) = crate::rbf::to_xml(&d) {
                out.extend(flow_tags_in(&xml));
            }
        }
        todo.extend(rpf9toc::nested_archives(&mut f, base, &files).into_iter().map(|o| base + o));
    }
    Ok(out.into_iter().collect())
}

/// The `Flow…` names in a text: tag ids and rule keys.
pub fn flow_tags_in(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let b = text.as_bytes();
    let mut i = 0;
    while let Some(k) = text[i..].find("Flow") {
        let s = i + k;
        let e = s + text[s..].bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'_').count();
        let boundary = s == 0 || !(b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'_');
        if boundary && e > s + 4 && b[s + 4].is_ascii_uppercase() {
            out.insert(text[s..e].to_string());
        }
        i = e.max(s + 4);
    }
    out
}

/// Words of a CamelCase name; a run of capitals is one word, except for
/// its last letter when a lower-case letter follows (`CSCStunt` → CSC,
/// Stunt). Digits stay with the word before them.
pub fn words(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out: Vec<String> = Vec::new();
    for i in 0..c.len() {
        let up = c[i].is_ascii_uppercase();
        let starts = i == 0
            || (up && (c[i - 1].is_ascii_lowercase() || c[i - 1].is_ascii_digit()))
            || (up && c[i - 1].is_ascii_uppercase() && c.get(i + 1).is_some_and(|n| n.is_ascii_lowercase()));
        if starts || out.is_empty() {
            out.push(String::new());
        }
        out.last_mut().unwrap().push(c[i]);
    }
    out
}

/// Whether `short` is `long` with letters left out, starting with its
/// first letter.
fn short_form(short: &str, long: &str) -> bool {
    let (s, l) = (short.to_ascii_lowercase(), long.to_ascii_lowercase());
    if s.is_empty() || s.as_bytes()[0] != l.as_bytes().first().copied().unwrap_or(0) {
        return false;
    }
    let mut it = l.chars();
    s.chars().all(|ch| it.any(|x| x == ch))
}

/// How many words, from the first, `short` spends its letters on when it
/// is a short form of the words joined (letters matched as early as they
/// can be); `None` when it is not.
fn words_spanned(short: &str, w: &[String]) -> Option<usize> {
    if !short_form(short, &w.concat()) {
        return None;
    }
    let mut it = w.iter().enumerate().flat_map(|(i, x)| x.chars().map(move |c| (i, c.to_ascii_lowercase())));
    let mut last = 0;
    for ch in short.to_ascii_lowercase().chars() {
        last = it.by_ref().find(|&(_, x)| x == ch)?.0;
    }
    Some(last + 1)
}

/// The words of a finished-mission tag (`FlowAbcDefComplete` → Abc, Def).
fn mission_words(tag: &str) -> Option<Vec<String>> {
    let body = tag.strip_prefix("Flow")?;
    let body = body.strip_suffix("AICondition").unwrap_or(body);
    let body = ["Completed", "Complete", "Completet"].iter().find_map(|s| body.strip_suffix(s))?;
    let w = words(body);
    (w.len() >= 2).then_some(w)
}

/// Pair finished-mission tags with mission ids (`<arc>_<mission>`, the arc
/// one or more parts). The arc parts, joined, are a short form of the tag's
/// first words, and the mission part a short form of a later run of words.
/// When several ids fit a tag, the one whose mission letters fall in the
/// fewest words wins; a tie names none. Only pairs where the id then has
/// one tag are kept. An id that starts another id (`abc` of `abc_def`) is
/// an arc, not a mission.
///
/// Where an arc's words end: for an arc with two or more matched tags, at
/// the end of the words the tags share (`Harbor` in HarborBoatRace and
/// HarborNightSwim); for one tag, where its mission part starts.
pub fn match_names(tags: &[String], missions: &[String]) -> Names {
    struct Fit<'a> {
        id: &'a str,
        w: Vec<String>,
        /// Fewest words the arc can take.
        arc_min: usize,
        /// The word where the mission part starts.
        start: usize,
        /// Words the mission letters fall in.
        span: usize,
    }
    let all: BTreeSet<&str> = missions.iter().map(|s| s.as_str()).collect();
    let is_arc = |m: &str| all.range::<str, _>((std::ops::Bound::Excluded(m), std::ops::Bound::Unbounded)).next().is_some_and(|n| n.strip_prefix(m).is_some_and(|r| r.starts_with('_')));
    let ids: BTreeSet<&str> = all.iter().copied().filter(|m| m.contains('_') && !is_arc(m)).collect();
    let mut seen = BTreeSet::new();
    let mut fits: Vec<Fit> = Vec::new();
    for t in tags {
        let Some(w) = mission_words(t) else { continue };
        if !seen.insert(w.clone()) {
            continue;
        }
        let mut found = Vec::new();
        for &id in &ids {
            let (arc, short) = id.rsplit_once('_').unwrap();
            let arc_letters: String = arc.split('_').collect();
            let Some(j) = (1..w.len()).find(|&j| short_form(&arc_letters, &w[..j].concat())) else { continue };
            // The start whose letters fall in the fewest words; the later one on a tie.
            if let Some((k, span)) = (j..w.len()).filter_map(|k| words_spanned(short, &w[k..]).map(|n| (k, n))).min_by_key(|&(k, n)| (n, std::cmp::Reverse(k))) {
                found.push(Fit { id, w: w.clone(), arc_min: j, start: k, span });
            }
        }
        let Some(best) = found.iter().map(|f| f.span).min() else { continue };
        found.retain(|f| f.span == best);
        if found.len() == 1 {
            fits.extend(found);
        }
    }
    let mut per_id: BTreeMap<&str, usize> = BTreeMap::new();
    for f in &fits {
        *per_id.entry(f.id).or_default() += 1;
    }
    fits.retain(|f| per_id[f.id] == 1);
    let mut by_arc: BTreeMap<&str, Vec<&Fit>> = BTreeMap::new();
    for f in &fits {
        by_arc.entry(f.id.rsplit_once('_').unwrap().0).or_default().push(f);
    }
    let mut names = Names::default();
    for (arc, fs) in by_arc {
        let lo = fs.iter().map(|f| f.arc_min).max().unwrap();
        let hi = fs.iter().map(|f| f.start).min().unwrap();
        let split: Vec<usize> = if fs.len() == 1 {
            vec![fs[0].start]
        } else {
            let shared = (0..fs[0].w.len()).take_while(|&i| fs.iter().all(|f| f.w.get(i) == fs[0].w.get(i))).count();
            let j = shared.min(hi);
            if j >= lo { vec![j; fs.len()] } else { fs.iter().map(|f| f.arc_min).collect() }
        };
        let mut votes: BTreeMap<String, usize> = BTreeMap::new();
        for (f, &j) in fs.iter().zip(&split) {
            names.missions.insert(f.id.to_string(), f.w[j..].join(" "));
            *votes.entry(f.w[..j].join(" ")).or_default() += 1;
        }
        if let Some((a, _)) = votes.into_iter().max_by(|x, y| x.1.cmp(&y.1).then(y.0.cmp(&x.0))) {
            names.arcs.insert(arc.to_string(), a);
        }
    }
    names
}

/// One reachable content node ordered by the story flow graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowEntry {
    /// Content node id hash (`f8628ad3`).
    pub id_hash: u32,
    /// Content node group / mission hash (`cf0f5c35`).
    pub group_hash: u32,
    /// Content node type hash (`f60c0503`).
    pub node_type: u32,
    /// True when `node_type == MAIN_MISSION_TYPE` (`303b6e25`).
    pub is_main: bool,
    /// Story chapter derived from `FlowChapterN` tag nodes (`0` = Prologue, `1..` = Chapter N).
    pub chapter: u8,
    /// Longest main-mission step depth from the graph root in the condensed SCC DAG.
    pub step: u32,
    /// Longest SCC hop depth from the graph root in the condensed SCC DAG.
    pub depth: u32,
    /// BFS distance from entry nodes inside a non-trivial hub SCC (`0` for singleton SCCs).
    pub sub_depth: u32,
}

/// Story position of one cutscene mission id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionOrder {
    pub mission: String,
    /// 1-based position among main story missions (`None` for side/ambient activities).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_rank: Option<usize>,
    /// 1-based position across all ordered missions (main story first, then side activities).
    pub rank: usize,
    /// Story chapter (`0` = Prologue, `1..` = Chapter N).
    pub chapter: u8,
    pub is_main: bool,
    pub step: u32,
    pub depth: u32,
    pub sub_depth: u32,
}

/// Story order for cutscene mission ids, keyed by mission id (`<arc>_<mission>`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoryOrder {
    pub missions: BTreeMap<String, MissionOrder>,
    /// Mission ids in story order: main story missions first, then side/ambient activities.
    pub sequence: Vec<String>,
    pub main_count: usize,
    pub side_count: usize,
}

/// Human-readable chapter label (`0` -> `"Prologue"`, `k` -> `"Chapter k"`).
pub fn chapter_label(chapter: u8) -> String {
    if chapter == 0 {
        "Prologue".to_string()
    } else {
        format!("Chapter {chapter}")
    }
}

impl StoryOrder {
    pub fn mission(&self, mission: &str) -> Option<&MissionOrder> {
        self.missions.get(mission)
    }

    /// Short story-position label for UI/search (e.g. `"Chapter 2, #17"`,
    /// `"Prologue, #1"`, or `"Chapter 1 (side)"`).
    pub fn label(&self, mission: &str) -> Option<String> {
        let m = self.missions.get(mission)?;
        let ch = chapter_label(m.chapter);
        Some(match m.main_rank {
            Some(r) => format!("{ch}, #{r}"),
            None => format!("{ch} (side)"),
        })
    }

    /// Sort key placing main story missions in chronological story order,
    /// followed by side/ambient activities in unlock order, and finally
    /// unordered missions alphabetically.
    pub fn sort_key(&self, mission: &str) -> (u8, usize) {
        match self.missions.get(mission) {
            Some(m) if m.is_main => (0, m.rank),
            Some(m) => (1, m.rank),
            None => (2, usize::MAX),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct OrderCache {
    version: u32,
    entries: Vec<FlowEntry>,
}

/// Reachable content entries ordered by the story pack's flow graph: from
/// `<work>/index/story_flow_order.json`, or read from the pack's protected PSO
/// files (about 1–2 seconds; needs the game executable for the table of
/// contents) and then cached.
pub fn flow_entries(ws: &Workspace) -> Result<Vec<FlowEntry>> {
    let path = ws.index_dir().join("story_flow_order.json");
    if let Ok(b) = std::fs::read(&path) {
        if let Ok(c) = serde_json::from_slice::<OrderCache>(&b) {
            if c.version == ORDER_CACHE_VERSION {
                return Ok(c.entries);
            }
        }
    }
    let a = ws.resolve(crate::cutscene::STORY_ARCHIVE)?;
    let entries = read_flow_entries(&ws.game, &a.path)?;
    std::fs::create_dir_all(ws.index_dir())?;
    crate::atomic::write(&path, serde_json::to_vec(&OrderCache { version: ORDER_CACHE_VERSION, entries: entries.clone() })?)?;
    Ok(entries)
}

/// Mission story order for the given cutscene mission ids, from the story pack.
pub fn order(ws: &Workspace, missions: &[String]) -> Result<StoryOrder> {
    Ok(match_order(&flow_entries(ws)?, missions))
}

/// Content catalog record (`199c43cd`).
#[derive(Debug, Clone, Copy)]
pub struct ContentNode {
    pub id_hash: u32,
    pub group_hash: u32,
    pub node_type: u32,
}

/// Parsed story flow graph (`bddc5950`).
#[derive(Debug, Default)]
pub struct FlowGraph {
    pub root_id: i32,
    pub nodes: Vec<i32>,
    pub edges: HashMap<i32, Vec<i32>>,
    pub node_uuids: HashMap<i32, Vec<[u8; 16]>>,
    /// Chapter number (`1..=20`) -> node id setting `FlowChapter<N>`.
    pub chapter_nodes: BTreeMap<u8, i32>,
}

fn pso_pool_ref(pso: &Pso, v: u64) -> Option<(u32, usize)> {
    let bi = (v & 0xFFF) as usize;
    let off = (v >> 20) as usize;
    let &(h, size, base) = pso.blocks.get(bi.checked_sub(1)?)?;
    (off < size as usize && base != usize::MAX && base + off <= pso.res.sys.len()).then_some((h, base + off))
}

fn member_off(pso: &Pso, struct_hash: u32, field_hash: u32) -> Option<(usize, u32)> {
    let sd = pso.structs.get(&struct_hash)?;
    let m = sd.members.iter().find(|m| m.hash == field_hash)?;
    Some((m.off as usize, m.extra))
}

fn read_bytes16(sys: &[u8], off: usize) -> Option<[u8; 16]> {
    sys.get(off..off + 16)?.try_into().ok()
}

fn read_i32_array(pso: &Pso, off: usize) -> Vec<i32> {
    let r = &pso.res;
    if off + 16 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u32(off + 4) as usize;
    if cnt == 0 || cnt > 100_000 {
        return Vec::new();
    }
    let Some((_, base)) = pso_pool_ref(pso, r.u64(off + 8)) else { return Vec::new() };
    if base + cnt * 4 > r.sys.len() {
        return Vec::new();
    }
    (0..cnt).map(|i| r.u32(base + 4 * i) as i32).collect()
}

/// Iterate entries of a `ty=0x71` (113) PSO map: `{u64 1, u64 pool_ref, u16 count, u16 cap}`.
fn read_map71(pso: &Pso, off: usize) -> Vec<(u32, usize)> {
    let r = &pso.res;
    if off + 20 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u16(off + 16) as usize;
    if cnt == 0 || cnt > 100_000 {
        return Vec::new();
    }
    let Some((entry_hash, base)) = pso_pool_ref(pso, r.u64(off + 8)) else { return Vec::new() };
    let esz = pso.structs.get(&entry_hash).map_or(0, |s| s.size as usize);
    if esz == 0 || base + cnt * esz > r.sys.len() {
        return Vec::new();
    }
    (0..cnt).map(|i| (entry_hash, base + i * esz)).collect()
}

/// Parse the content node catalog PSO (`199c43cd` records: UUID -> id/group/type hashes).
pub fn parse_content_catalog(pso: &Pso) -> Option<HashMap<[u8; 16], ContentNode>> {
    use flow_hashes::*;
    let sd = pso.structs.get(&CONTENT_NODE)?;
    let size = sd.size as usize;
    if size < 0x20 {
        return None;
    }
    let (uuid_off, _) = member_off(pso, CONTENT_NODE, NODE_UUID)?;
    let (id_off, _) = member_off(pso, CONTENT_NODE, NODE_ID)?;
    let (group_off, _) = member_off(pso, CONTENT_NODE, NODE_GROUP)?;
    let (type_off, _) = member_off(pso, CONTENT_NODE, NODE_TYPE)?;

    let mut out = HashMap::new();
    for &(bh, blen, boff) in &pso.blocks {
        if bh != CONTENT_NODE || boff == usize::MAX {
            continue;
        }
        let n = (blen as usize) / size;
        for i in 0..n {
            let o = boff + i * size;
            if o + size > pso.res.sys.len() {
                break;
            }
            let Some(uuid) = read_bytes16(&pso.res.sys, o + uuid_off) else { continue };
            let id_hash = pso.res.u32(o + id_off);
            let group_hash = pso.res.u32(o + group_off);
            let node_type = pso.res.u32(o + type_off);
            out.insert(uuid, ContentNode { id_hash, group_hash, node_type });
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Parse the story flow graph PSO (`bddc5950` root).
pub fn parse_flow_graph(pso: &Pso) -> Option<FlowGraph> {
    use flow_hashes::*;
    let &(_, _, root_off) = pso.blocks.iter().find(|&&(h, _, o)| h == FLOW_GRAPH_ROOT && o != usize::MAX)?;
    let (root_node_off, _) = member_off(pso, FLOW_GRAPH_ROOT, GRAPH_ROOT_NODE)?;
    let (nodes_map_off, _) = member_off(pso, FLOW_GRAPH_ROOT, GRAPH_NODES_MAP)?;
    let (props_off, props_struct) = member_off(pso, FLOW_GRAPH_ROOT, GRAPH_NODE_PROPS)?;

    let r = &pso.res;
    if root_off + nodes_map_off + 16 > r.sys.len() {
        return None;
    }
    let root_id = r.u32(root_off + root_node_off) as i32;
    let groups = r.u32(root_off + nodes_map_off) as usize;
    let Some((group_hash, map_base)) = pso_pool_ref(pso, r.u64(root_off + nodes_map_off + 8)) else {
        return None;
    };
    let group_sz = pso.structs.get(&group_hash)?.size as usize;
    let (ctrl_off, _) = member_off(pso, group_hash, MAP_CTRL)?;
    let (slots_off, _) = member_off(pso, group_hash, MAP_SLOTS)?;
    let slots_member = pso.structs.get(&group_hash)?.members.iter().find(|m| m.hash == MAP_SLOTS)?;
    let slot_el = pso.structs.get(&group_hash)?.members.get(slots_member.reference as usize)?;
    let slot_hash = slot_el.extra;
    let slot_sz = pso.structs.get(&slot_hash)?.size as usize;
    let (slot_key_off, _) = member_off(pso, slot_hash, ENTRY_KEY)?;
    let (slot_val_off, node_struct) = member_off(pso, slot_hash, ENTRY_VALUE)?;
    let (ports_cont_off, ports_cont_struct) = member_off(pso, node_struct, NODE_PORTS_CONTAINER)?;
    let (ports_map_off, _) = member_off(pso, ports_cont_struct, PORTS_MAP)?;

    let mut nodes = Vec::new();
    let mut edges: HashMap<i32, Vec<i32>> = HashMap::new();
    for g in 0..groups {
        let go = map_base + g * group_sz;
        if go + group_sz > r.sys.len() {
            break;
        }
        let Some(ctrl) = r.sys.get(go + ctrl_off..go + ctrl_off + 16) else { break };
        for (s, &cb) in ctrl.iter().enumerate() {
            if cb >= 0x80 {
                continue;
            }
            let so = go + slots_off + s * slot_sz;
            if so + slot_sz > r.sys.len() {
                continue;
            }
            let nid = r.u32(so + slot_key_off) as i32;
            let no = so + slot_val_off;
            nodes.push(nid);
            let mut out = Vec::new();
            for (pe_hash, pe_off) in read_map71(pso, no + ports_cont_off + ports_map_off) {
                let Some((pv_off, pv_struct)) = member_off(pso, pe_hash, ENTRY_VALUE) else { continue };
                let Some((act_off, _)) = member_off(pso, pv_struct, PORT_ACTIVATE) else { continue };
                out.extend(read_i32_array(pso, pe_off + pv_off + act_off));
            }
            edges.insert(nid, out);
        }
    }
    if nodes.is_empty() {
        return None;
    }

    // Chapter marker hashes: FlowChapter1..FlowChapter20 (computed dynamically).
    let chapter_hashes: HashMap<u32, u8> = (1u8..=20).map(|k| (joaat(&format!("FlowChapter{k}")), k)).collect();
    let mut chapter_nodes = BTreeMap::new();
    if let Some((hash_props_off, _)) = member_off(pso, props_struct, PROPS_HASH) {
        for (outer_h, outer_off) in read_map71(pso, root_off + props_off + hash_props_off) {
            let Some((ov_off, _)) = member_off(pso, outer_h, ENTRY_VALUE) else { continue };
            for (inner_h, inner_off) in read_map71(pso, outer_off + ov_off) {
                let Some((ik_off, _)) = member_off(pso, inner_h, ENTRY_KEY) else { continue };
                let Some((iv_off, _)) = member_off(pso, inner_h, ENTRY_VALUE) else { continue };
                let nid = r.u32(inner_off + ik_off) as i32;
                let hv = r.u32(inner_off + iv_off);
                if let Some(&ch) = chapter_hashes.get(&hv) {
                    chapter_nodes.entry(ch).or_insert(nid);
                }
            }
        }
    }

    let mut node_uuids: HashMap<i32, Vec<[u8; 16]>> = HashMap::new();
    if let Some((uuid_props_off, _)) = member_off(pso, props_struct, PROPS_UUID) {
        for (outer_h, outer_off) in read_map71(pso, root_off + props_off + uuid_props_off) {
            let Some((ov_off, _)) = member_off(pso, outer_h, ENTRY_VALUE) else { continue };
            for (inner_h, inner_off) in read_map71(pso, outer_off + ov_off) {
                let Some((ik_off, _)) = member_off(pso, inner_h, ENTRY_KEY) else { continue };
                let Some((iv_off, _)) = member_off(pso, inner_h, ENTRY_VALUE) else { continue };
                let nid = r.u32(inner_off + ik_off) as i32;
                if let Some(u) = read_bytes16(&r.sys, inner_off + iv_off) {
                    node_uuids.entry(nid).or_default().push(u);
                }
            }
        }
    }

    Some(FlowGraph { root_id, nodes, edges, node_uuids, chapter_nodes })
}

/// Iterative Tarjan's strongly connected components algorithm on dense node
/// indices `0..n`. Returns components (each a list of dense indices).
fn tarjan_scc(n: usize, adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut index_counter = 0usize;
    let mut index = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut sccs = Vec::new();
    let mut call_stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..n {
        if index[start] != usize::MAX {
            continue;
        }
        index[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, ei)) = call_stack.last_mut() {
            let v = *v;
            if *ei < adj[v].len() {
                let w = adj[v][*ei];
                *ei += 1;
                if index[w] == usize::MAX {
                    index[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] && index[w] < lowlink[v] {
                    lowlink[v] = index[w];
                }
            } else {
                call_stack.pop();
                if let Some(&(p, _)) = call_stack.last() {
                    if lowlink[v] < lowlink[p] {
                        lowlink[p] = lowlink[v];
                    }
                }
                if lowlink[v] == index[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(comp);
                }
            }
        }
    }
    sccs
}

/// Compute ordered [`FlowEntry`] records from the content node catalog and
/// story flow graph.
pub fn compute_flow_entries(catalog: &HashMap<[u8; 16], ContentNode>, graph: &FlowGraph) -> Vec<FlowEntry> {
    use flow_hashes::MAIN_MISSION_TYPE;

    // Dense index 0..n for all graph nodes.
    let mut nid_to_idx: HashMap<i32, usize> = HashMap::with_capacity(graph.nodes.len());
    for (i, &nid) in graph.nodes.iter().enumerate() {
        nid_to_idx.entry(nid).or_insert(i);
    }
    let n = graph.nodes.len();
    let Some(&root_idx) = nid_to_idx.get(&graph.root_id) else {
        return Vec::new();
    };

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (&u_nid, targets) in &graph.edges {
        let Some(&u) = nid_to_idx.get(&u_nid) else { continue };
        for &v_nid in targets {
            if let Some(&v) = nid_to_idx.get(&v_nid) {
                adj[u].push(v);
            }
        }
    }

    // Condense to SCC DAG.
    let sccs = tarjan_scc(n, &adj);
    let mut node_scc = vec![0usize; n];
    for (si, comp) in sccs.iter().enumerate() {
        for &v in comp {
            node_scc[v] = si;
        }
    }
    let mut dag: Vec<Vec<usize>> = vec![Vec::new(); sccs.len()];
    for (u, nbrs) in adj.iter().enumerate() {
        let su = node_scc[u];
        for &v in nbrs {
            let sv = node_scc[v];
            if su != sv {
                dag[su].push(sv);
            }
        }
    }
    for nbrs in &mut dag {
        nbrs.sort_unstable();
        nbrs.dedup();
    }

    // Restrict to SCCs reachable from root_id.
    let root_scc = node_scc[root_idx];
    let mut reachable = vec![false; sccs.len()];
    let mut q = VecDeque::new();
    reachable[root_scc] = true;
    q.push_back(root_scc);
    while let Some(u) = q.pop_front() {
        for &v in &dag[u] {
            if !reachable[v] {
                reachable[v] = true;
                q.push_back(v);
            }
        }
    }

    // Kahn topological sort on reachable SCCs.
    let mut indeg = vec![0usize; sccs.len()];
    for (u, nbrs) in dag.iter().enumerate() {
        if !reachable[u] {
            continue;
        }
        for &v in nbrs {
            if reachable[v] {
                indeg[v] += 1;
            }
        }
    }
    let mut topo = Vec::new();
    let mut kq = VecDeque::new();
    for (u, &deg) in indeg.iter().enumerate() {
        if reachable[u] && deg == 0 {
            kq.push_back(u);
        }
    }
    while let Some(u) = kq.pop_front() {
        topo.push(u);
        for &v in &dag[u] {
            if reachable[v] {
                indeg[v] -= 1;
                if indeg[v] == 0 {
                    kq.push_back(v);
                }
            }
        }
    }

    // Mark SCCs containing a main story mission node (`303b6e25`).
    let mut scc_has_main = vec![false; sccs.len()];
    for (&nid, uuids) in &graph.node_uuids {
        let Some(&u) = nid_to_idx.get(&nid) else { continue };
        if uuids.iter().any(|uuid| catalog.get(uuid).is_some_and(|c| c.node_type == MAIN_MISSION_TYPE)) {
            scc_has_main[node_scc[u]] = true;
        }
    }

    // Longest (main_mission_steps, total_scc_hops) from root.
    let mut step = vec![0u32; sccs.len()];
    let mut depth = vec![0u32; sccs.len()];
    for &u in &topo {
        let w = u32::from(scc_has_main[u]);
        for &v in &dag[u] {
            if step[u] + w > step[v] {
                step[v] = step[u] + w;
            }
            if depth[u] + 1 > depth[v] {
                depth[v] = depth[u] + 1;
            }
        }
    }

    // Within any non-trivial hub SCC, order nodes by BFS distance from its entries.
    let mut sub_depth = vec![0u32; n];
    for comp in &sccs {
        if comp.len() <= 1 {
            continue;
        }
        let cset: HashSet<usize> = comp.iter().copied().collect();
        let mut entries: Vec<usize> = Vec::new();
        for (u, nbrs) in adj.iter().enumerate() {
            if cset.contains(&u) {
                continue;
            }
            for &v in nbrs {
                if cset.contains(&v) {
                    entries.push(v);
                }
            }
        }
        entries.sort_unstable();
        entries.dedup();
        let mut dist: HashMap<usize, u32> = HashMap::new();
        let mut bq = VecDeque::new();
        for e in entries {
            dist.insert(e, 0);
            bq.push_back(e);
        }
        while let Some(u) = bq.pop_front() {
            let d = dist[&u];
            for &v in &adj[u] {
                if cset.contains(&v) && !dist.contains_key(&v) {
                    dist.insert(v, d + 1);
                    bq.push_back(v);
                }
            }
        }
        for &v in comp {
            sub_depth[v] = dist.get(&v).copied().unwrap_or(u32::MAX);
        }
    }

    // Chapter start boundaries from reachable `FlowChapter<N>` marker nodes.
    let mut chapter_bounds: Vec<(u32, u32, u8)> = graph
        .chapter_nodes
        .iter()
        .filter_map(|(&ch, &nid)| {
            let u = *nid_to_idx.get(&nid)?;
            let si = node_scc[u];
            reachable[si].then_some((step[si], depth[si], ch))
        })
        .collect();
    chapter_bounds.sort_unstable();
    let chapter_of = |st: u32, dp: u32| -> u8 {
        let mut ch = 0u8;
        for &(bs, bd, k) in &chapter_bounds {
            if (st, dp) >= (bs, bd) {
                ch = k;
            }
        }
        ch
    };

    // Emit one FlowEntry per reachable content node reference.
    let mut entries = Vec::new();
    for (&nid, uuids) in &graph.node_uuids {
        let Some(&u) = nid_to_idx.get(&nid) else { continue };
        let si = node_scc[u];
        if !reachable[si] {
            continue;
        }
        let st = step[si];
        let dp = depth[si];
        let sd = sub_depth[u];
        let ch = chapter_of(st, dp);
        for uuid in uuids {
            let Some(cn) = catalog.get(uuid) else { continue };
            entries.push(FlowEntry {
                id_hash: cn.id_hash,
                group_hash: cn.group_hash,
                node_type: cn.node_type,
                is_main: cn.node_type == MAIN_MISSION_TYPE,
                chapter: ch,
                step: st,
                depth: dp,
                sub_depth: sd,
            });
        }
    }
    entries.sort_by_key(|e| (!e.is_main, e.chapter, e.step, e.depth, e.sub_depth, e.id_hash, e.group_hash));
    entries.dedup();
    entries
}

/// Read the story flow graph and content catalog from the protected PSO files
/// of `archive` (`pack/story000/story000.rpf`) and compute the ordered flow
/// entries.
pub fn read_flow_entries(game: &Path, archive: &Path) -> Result<Vec<FlowEntry>> {
    use crate::rpf9toc;
    let mut cipher = crate::gamecipher::open(game)?;
    let mut f = std::fs::File::open(archive).with_context(|| format!("open {}", archive.display()))?;
    let mut catalog: Option<HashMap<[u8; 16], ContentNode>> = None;
    let mut graph: Option<FlowGraph> = None;
    let mut todo = vec![0u64];
    while let Some(base) = todo.pop() {
        let toc = rpf9toc::open_toc(cipher.as_mut(), &mut f, base).with_context(|| format!("table of contents at {base:#x}"))?;
        if !toc.has_entries() {
            continue;
        }
        let files = toc.files()?;
        for e in &files {
            if e.crypto.is_none() || e.resource.is_some() || e.unpacked > MAX_FLOW_PSO {
                continue;
            }
            let Ok((d, _)) = rpf9toc::read_file(cipher.as_mut(), &mut f, base, e) else { continue };
            if !pso::is_pso(&d) {
                continue;
            }
            let Some(p) = pso::parse(&d) else { continue };
            if catalog.is_none() && p.structs.contains_key(&flow_hashes::CONTENT_NODE) {
                catalog = parse_content_catalog(&p);
            }
            if graph.is_none() && p.structs.contains_key(&flow_hashes::FLOW_GRAPH_ROOT) {
                graph = parse_flow_graph(&p);
            }
            if catalog.is_some() && graph.is_some() {
                break;
            }
        }
        if catalog.is_some() && graph.is_some() {
            break;
        }
        todo.extend(rpf9toc::nested_archives(&mut f, base, &files).into_iter().map(|o| base + o));
    }
    let catalog = catalog.context("content node catalog PSO not found in story archive")?;
    let graph = graph.context("story flow graph PSO not found in story archive")?;
    Ok(compute_flow_entries(&catalog, &graph))
}

/// Pair ordered [`FlowEntry`] records with cutscene mission ids (`<arc>_<mission>`).
///
/// Exact lowercase joaat against `id_hash` or `group_hash` is preferred; if a
/// mission id has no exact hit, generic single-letter/digit branch variants
/// (`_a`..`_d`, `_1`..`_4`) are checked so multi-branch finales map cleanly
/// without hardcoding any mission names.
pub fn match_order(entries: &[FlowEntry], missions: &[String]) -> StoryOrder {
    const BRANCH_SUFFIXES: &[&str] = &["_a", "_b", "_c", "_d", "_1", "_2", "_3", "_4"];

    // Index entries by id_hash and group_hash.
    let mut by_id: HashMap<u32, Vec<&FlowEntry>> = HashMap::new();
    let mut by_group: HashMap<u32, Vec<&FlowEntry>> = HashMap::new();
    for e in entries {
        by_id.entry(e.id_hash).or_default().push(e);
        if e.group_hash != 0 && e.group_hash != e.id_hash {
            by_group.entry(e.group_hash).or_default().push(e);
        }
    }

    let best_for_hash = |h: u32| -> Option<&FlowEntry> {
        let mut best: Option<(u8, bool, u8, u32, u32, u32, &FlowEntry)> = None;
        for (src_prio, list) in [(0u8, by_id.get(&h)), (1u8, by_group.get(&h))] {
            let Some(list) = list else { continue };
            for &e in list {
                let key = (!e.is_main, src_prio, e.chapter, e.step, e.depth, e.sub_depth);
                if best.as_ref().is_none_or(|b| key < (b.1, b.0, b.2, b.3, b.4, b.5)) {
                    best = Some((src_prio, !e.is_main, e.chapter, e.step, e.depth, e.sub_depth, e));
                }
            }
        }
        best.map(|b| b.6)
    };

    let mut matched: Vec<(String, &FlowEntry)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for m in missions {
        let id = m.to_ascii_lowercase();
        if !seen.insert(id.clone()) {
            continue;
        }
        let hit = best_for_hash(joaat(&id)).or_else(|| {
            BRANCH_SUFFIXES
                .iter()
                .filter_map(|suf| best_for_hash(joaat(&format!("{id}{suf}"))))
                .min_by_key(|e| (!e.is_main, e.chapter, e.step, e.depth, e.sub_depth))
        });
        if let Some(e) = hit {
            matched.push((id, e));
        }
    }

    matched.sort_by(|(am, ae), (bm, be)| {
        (!ae.is_main, ae.chapter, ae.step, ae.depth, ae.sub_depth, am)
            .cmp(&(!be.is_main, be.chapter, be.step, be.depth, be.sub_depth, bm))
    });

    let mut out = StoryOrder::default();
    let mut main_idx = 0usize;
    for (idx, (id, e)) in matched.into_iter().enumerate() {
        let main_rank = if e.is_main {
            main_idx += 1;
            out.main_count += 1;
            Some(main_idx)
        } else {
            out.side_count += 1;
            None
        };
        out.sequence.push(id.clone());
        out.missions.insert(
            id.clone(),
            MissionOrder {
                mission: id,
                main_rank,
                rank: idx + 1,
                chapter: e.chapter,
                is_main: e.is_main,
                step: e.step,
                depth: e.depth,
                sub_depth: e.sub_depth,
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn camel_case_words() {
        assert_eq!(words("HarborBoatRace"), s(&["Harbor", "Boat", "Race"]));
        assert_eq!(words("XYZRadioTower2"), s(&["XYZ", "Radio", "Tower2"]));
        assert_eq!(words("Ch5Full"), s(&["Ch5", "Full"]));
    }

    #[test]
    fn tags_in_text() {
        let t = "<TagId>FlowHarborBoatRaceComplete</TagId><Item key=\"FlowHarborBoatRaceCompleteAICondition\"> Flowers NoFlowX";
        assert_eq!(flow_tags_in(t).into_iter().collect::<Vec<_>>(), s(&["FlowHarborBoatRaceComplete", "FlowHarborBoatRaceCompleteAICondition"]));
    }

    #[test]
    fn mission_ids_take_the_tag_they_shorten() {
        let tags = s(&[
            "FlowHarborBoatRaceComplete",
            "FlowHarborBoatRaceCompleteAICondition",
            "FlowHarborNightSwimCompleted",
            "FlowXYZRadioTowerComplete",
            "FlowChapter2Complete",
            "FlowShopSoda",
        ]);
        let ids = s(&["hbr_race", "hbr_swim", "hbr_dock", "x_yz_tower", "ch_two"]);
        let n = match_names(&tags, &ids);
        assert_eq!(n.missions.get("hbr_race").map(String::as_str), Some("Boat Race"));
        assert_eq!(n.missions.get("hbr_swim").map(String::as_str), Some("Night Swim"));
        assert_eq!(n.missions.get("x_yz_tower").map(String::as_str), Some("Tower"));
        assert!(!n.missions.contains_key("hbr_dock"));
        assert!(!n.missions.contains_key("ch_two"));
        assert_eq!(n.arcs.get("hbr").map(String::as_str), Some("Harbor"));
        assert_eq!(n.arcs.get("x_yz").map(String::as_str), Some("XYZ Radio"));
        assert_eq!(n.label("hbr_race").as_deref(), Some("Harbor: Boat Race"));
        assert_eq!(n.label("hbr_dock").as_deref(), Some("Harbor"));
        assert_eq!(n.label("zz_q"), None);
    }

    #[test]
    fn a_tag_that_fits_two_ids_names_neither() {
        let tags = s(&["FlowHarborRaceComplete"]);
        let n = match_names(&tags, &s(&["hbr_race", "har_race"]));
        assert!(n.missions.is_empty());
    }

    #[test]
    fn the_tighter_fit_wins_and_arc_ids_are_not_missions() {
        // `hbr_hrt` spreads over Heavy Rescue Truck; `hbr_truck` is one word.
        let tags = s(&["FlowHarborHeavyRescueTruckComplete", "FlowHarborOtherJobComplete"]);
        let n = match_names(&tags, &s(&["hbr_hrt", "hbr_truck", "hbr", "hbr_oth", "hbr_oth_job"]));
        assert_eq!(n.missions.get("hbr_truck").map(String::as_str), Some("Truck"));
        assert_eq!(n.missions.get("hbr_oth_job").map(String::as_str), Some("Job"));
        assert!(!n.missions.contains_key("hbr_hrt"));
        // `hbr_oth` is the arc of `hbr_oth_job`.
        assert!(!n.missions.contains_key("hbr_oth"));
    }

    #[test]
    fn an_arc_ends_where_its_tags_part() {
        let tags = s(&["FlowXYZTowerRadioPitchComplete", "FlowXYZTowerRadioLaunchPartyComplete", "FlowSoloArcPrepBigJobComplete"]);
        let n = match_names(&tags, &s(&["x_yzt_pitch", "x_yzt_party", "sol_job"]));
        assert_eq!(n.arcs.get("x_yzt").map(String::as_str), Some("XYZ Tower Radio"));
        assert_eq!(n.missions.get("x_yzt_party").map(String::as_str), Some("Launch Party"));
        assert_eq!(n.missions.get("x_yzt_pitch").map(String::as_str), Some("Pitch"));
        // One tag: the arc ends where the mission part starts.
        assert_eq!(n.arcs.get("sol").map(String::as_str), Some("Solo Arc Prep Big"));
        assert_eq!(n.missions.get("sol_job").map(String::as_str), Some("Job"));
    }

    #[test]
    fn flow_graph_orders_chapters_main_missions_hub_scc_and_side_activities() {
        let u = |b: u8| [b; 16];
        let mut catalog = HashMap::new();
        catalog.insert(u(1), ContentNode { id_hash: joaat("hbr_intro"), group_hash: joaat("hbr_intro"), node_type: flow_hashes::MAIN_MISSION_TYPE });
        catalog.insert(u(2), ContentNode { id_hash: joaat("hbr_race"), group_hash: joaat("hbr_race"), node_type: flow_hashes::MAIN_MISSION_TYPE });
        catalog.insert(u(3), ContentNode { id_hash: joaat("hbr_hub_a"), group_hash: joaat("hbr_hub_a"), node_type: flow_hashes::MAIN_MISSION_TYPE });
        catalog.insert(u(4), ContentNode { id_hash: joaat("hbr_hub_b"), group_hash: joaat("hbr_hub_b"), node_type: flow_hashes::MAIN_MISSION_TYPE });
        catalog.insert(u(5), ContentNode { id_hash: 0xdead_beef, group_hash: joaat("hbr_final_b"), node_type: flow_hashes::MAIN_MISSION_TYPE });
        catalog.insert(u(6), ContentNode { id_hash: joaat("hbr_side"), group_hash: joaat("hbr_side"), node_type: 0x9258_e032 });

        // root(1) -> intro(2) -> ch1_gate(3) -> {ch1_tag(100), race(4), side(9)}
        // race(4) -> ch2_gate(5) -> {ch2_tag(101), hub_a(6)}
        // hub_a(6) -> hub_b(7) -> hub_a(6) (2-node cycle / hub SCC)
        // hub_b(7) -> final(8)
        let mut edges = HashMap::new();
        edges.insert(1, vec![2]);
        edges.insert(2, vec![3]);
        edges.insert(3, vec![100, 4, 9]);
        edges.insert(4, vec![5]);
        edges.insert(5, vec![101, 6]);
        edges.insert(6, vec![7]);
        edges.insert(7, vec![6, 8]);

        let mut node_uuids = HashMap::new();
        node_uuids.insert(2, vec![u(1)]);
        node_uuids.insert(4, vec![u(2)]);
        node_uuids.insert(6, vec![u(3)]);
        node_uuids.insert(7, vec![u(4)]);
        node_uuids.insert(8, vec![u(5)]);
        node_uuids.insert(9, vec![u(6)]);

        let mut chapter_nodes = BTreeMap::new();
        chapter_nodes.insert(1, 100);
        chapter_nodes.insert(2, 101);

        let graph = FlowGraph {
            root_id: 1,
            nodes: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 100, 101],
            edges,
            node_uuids,
            chapter_nodes,
        };

        let entries = compute_flow_entries(&catalog, &graph);
        let order = match_order(&entries, &s(&["hbr_final", "hbr_hub_b", "hbr_side", "hbr_race", "hbr_intro", "hbr_hub_a", "zz_unknown"]));
        assert_eq!(order.main_count, 5);
        assert_eq!(order.side_count, 1);
        assert_eq!(order.sequence, s(&["hbr_intro", "hbr_race", "hbr_hub_a", "hbr_hub_b", "hbr_final", "hbr_side"]));
        assert_eq!(order.label("hbr_intro").as_deref(), Some("Prologue, #1"));
        assert_eq!(order.label("hbr_race").as_deref(), Some("Chapter 1, #2"));
        assert_eq!(order.label("hbr_hub_a").as_deref(), Some("Chapter 2, #3"));
        assert_eq!(order.label("hbr_hub_b").as_deref(), Some("Chapter 2, #4"));
        assert_eq!(order.label("hbr_final").as_deref(), Some("Chapter 2, #5"));
        assert_eq!(order.label("hbr_side").as_deref(), Some("Chapter 1 (side)"));
        assert_eq!(order.label("zz_unknown"), None);
        assert!(order.sort_key("hbr_intro") < order.sort_key("hbr_final"));
        assert!(order.sort_key("hbr_final") < order.sort_key("hbr_side"));
        assert!(order.sort_key("hbr_side") < order.sort_key("zz_unknown"));
    }

    #[test]
    fn parse_content_catalog_reads_synthetic_pso() {
        // Minimal valid PSO containing one 0x20-byte CONTENT_NODE (199c43cd) record.
        let mut lsch = Vec::new();
        // Struct entry (32B): hash64, info(0), 0, 8x0xaa, size=0x20, 0, mc=4
        lsch.extend_from_slice(&(flow_hashes::CONTENT_NODE as u64).to_le_bytes());
        lsch.extend_from_slice(&0u64.to_le_bytes());
        lsch.extend_from_slice(&[0xaa; 8]);
        lsch.extend_from_slice(&0x20u32.to_le_bytes());
        lsch.extend_from_slice(&0u16.to_le_bytes());
        lsch.extend_from_slice(&4u16.to_le_bytes());
        // 4 members (16B each): hash, off, ty, sub, ref, extra
        for &(h, off, ty) in &[
            (flow_hashes::NODE_UUID, 0x00u32, 13u8),
            (flow_hashes::NODE_ID, 0x10u32, 74u8),
            (flow_hashes::NODE_GROUP, 0x18u32, 74u8),
            (flow_hashes::NODE_TYPE, 0x1cu32, 74u8),
        ] {
            lsch.extend_from_slice(&h.to_le_bytes());
            lsch.extend_from_slice(&off.to_le_bytes());
            lsch.extend_from_slice(&[ty, 0, 0, 0]);
            lsch.extend_from_slice(&0u32.to_le_bytes());
        }

        // PSIN section: 8B header + 16B block table + 8B padding (to 16B align @0x20) + 32B record.
        let mut psin_body = Vec::new();
        psin_body.extend_from_slice(&flow_hashes::CONTENT_NODE.to_le_bytes());
        psin_body.extend_from_slice(&0x20u32.to_le_bytes());
        psin_body.extend_from_slice(&[0xaa; 8]);
        // Offset in `sys` is 8 + 16 = 24 -> pad 8 bytes to 32.
        psin_body.extend_from_slice(&[0u8; 8]);
        let uuid = [0x42u8; 16];
        psin_body.extend_from_slice(&uuid);
        psin_body.extend_from_slice(&joaat("hbr_race").to_le_bytes());
        psin_body.extend_from_slice(&0u32.to_le_bytes());
        psin_body.extend_from_slice(&joaat("hbr_race").to_le_bytes());
        psin_body.extend_from_slice(&flow_hashes::MAIN_MISSION_TYPE.to_le_bytes());

        let mut pso_bytes = Vec::new();
        pso_bytes.extend_from_slice(b"PSIN");
        pso_bytes.extend_from_slice(&((8 + psin_body.len()) as u32).to_be_bytes());
        pso_bytes.extend_from_slice(&psin_body);
        pso_bytes.extend_from_slice(b"LSCH");
        pso_bytes.extend_from_slice(&((8 + lsch.len()) as u32).to_be_bytes());
        pso_bytes.extend_from_slice(&lsch);

        let p = pso::parse(&pso_bytes).expect("synthetic PSO parses");
        let cat = parse_content_catalog(&p).expect("content catalog parses");
        let cn = cat.get(&uuid).expect("uuid present");
        assert_eq!(cn.id_hash, joaat("hbr_race"));
        assert_eq!(cn.group_hash, joaat("hbr_race"));
        assert_eq!(cn.node_type, flow_hashes::MAIN_MISSION_TYPE);
    }
}
