//! Hair on people: which strand grooms are a human hair asset (GUID).
//!
//! The link is stored, in three steps, and read exactly when the archive's
//! table of contents can be read (`gamecipher`):
//!
//! 1. A hair asset's GUID is the name id (`meta7a::asset_id`, the first
//!    half of MurmurHash3 x64 128) of its 3-vertex placeholder drawable,
//!    `_full` included (`hairlob_fr1_018_straight_l08_non_sm_n_full`).
//!    1,854 of the 1,879 assets of the piece table are named this way.
//! 2. The piece table (`furlink::piece_table`) lists, per asset GUID, the
//!    ids of its groom pieces. A piece id is the name id of the piece's
//!    file: the placeholder's name without `_full`, then a piece word
//!    (`…_sb_n_base`, `_hairline`, `_babyhair`, `_tail`, `_fringe` …).
//! 3. The table of contents gives every file its name id (column
//!    `rpf9toc::COL_FILE_ID`), so a piece id leads to one groom file.
//!    6,232 of the 6,238 ids of the table are files of the archive; 5,711
//!    of them are grooms (the rest are other files of the same resource
//!    type, listed for hats, shoes and animals).
//!
//! Only a piece's densest groom has an id in the table. Its LODs are
//! files of their own, `<piece>_lod1` …, so they are read by name too
//! once the piece's name is known: the placeholder's name without `_full`
//! and one of the piece words (`PIECE_WORDS`) whose name id is the
//! table's id. 2,859 of the 3,419 distinct groom pieces of the named
//! human assets are named so; a search over two- and three-word compounds
//! found no word for the rest. The LODs of the rest are attached by bones and falling strand
//! counts (`chains`), the one inferred part of an exact table; on the
//! named pieces that rule agrees with the names on 4,200 of 4,253 and
//! gave too few or too many LODs on the others.
//!
//! Without the table of contents (another platform, another game build)
//! the table is inferred instead, as before; all of that is a guess from
//! names, order and geometry:
//!
//! 1. Over all hair / fur assets the piece table has about as many
//!    distinct ids as the archive has groom pieces (5,591 against 5,599).
//! 2. The asset registries (PSO files, record struct `20e0f6ed`, type
//!    `2d4958cf` = 30 for hair / fur) carry a tag list (`e3da9c8b`) per
//!    asset. The tags are joaat hashes of the words of the asset's name:
//!    `hair`, `lob`, `wavy`, `l08`, `non`, `sf`, `n`, or the whole stem for
//!    a character's own asset (`cs_andrea_hairlob`). The body fit (`fr1`,
//!    `mr1`) and the number are not among them.
//! 3. An asset is matched to the placeholders made of the same words. A
//!    wardrobe item (tag `023e5a2f`, the placeholder prefix) settles some
//!    of the ties; many items name a stand-in placeholder of another
//!    style, which is ignored.
//! 4. packs.rpf stores resources in name order and a groom file is named
//!    after its asset: the pieces of the placeholders follow each other in
//!    placeholder order, each asset taking as many pieces as it has ids
//!    not listed by an earlier asset.
//! 5. Geometry pins the walk: strand roots of women's hair end at z 0.72,
//!    men's at 0.82; beards, brows and body hair sit elsewhere; the length
//!    word (`l01`..`l09`) follows the longest strand (20 mm .. 490 mm); the
//!    side word (`sl` / `sr`) follows the way the strands lean.
//!
//! The walk is a hidden Markov chain over the placeholders (name order)
//! and the pieces (archive order). An asset takes its count of pieces, one
//! more or fewer, or none; pieces of unknown assets may lie between. The
//! confidence of a link is the posterior probability of exactly that asset
//! on exactly that run of pieces. It is a model probability, not a
//! measured error rate, and against the exact table it is often wrong:
//! files are missing and unlisted pieces lie between, and one of either
//! shifts every asset after it.
//!
//! The table is built once (seconds when exact, about a minute when
//! inferred) and cached as `<work>/index/hair_links.json`.

use crate::classify::Kind;
use crate::groom::GroomInfo;
use crate::meta7a::{joaat, Meta};
use crate::resource::Resource;
use anyhow::{anyhow, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

const CACHE_VERSION: u32 = 7;
const ITEM: u32 = 0xf795_e8ba;
const TAG_PLACEHOLDER: u32 = 0x023e_5a2f;
const STATE_BASE: u32 = 0x44e2_1c90;
const REGISTRY_RECORD: u32 = 0x20e0_f6ed;
const TYPE_HAIR: i64 = 30;
/// The registry record's asset type field (named `shaderId` in the
/// executable's parser table).
const FIELD_TYPE: u32 = 0x2d49_58cf;
/// Registry tag list holding the words of the asset's name.
const PROP_WORDS: u32 = 0xe3da_9c8b;
/// Fur slots (body, head): tags of animal assets.
const FUR_SLOTS: [u32; 2] = [0xbf48_3c65, 0x3438_22c2];
/// Placeholder words that make a hair placeholder (the word before the fit).
const STRAND: [&str; 13] = ["hair", "beard", "brows", "lashes", "bodyhair", "chesthair", "armpithair", "leghair", "genitalhair", "chin", "chops", "wigs", "stubble"];
/// Part words, longest first.
const CATS: [&str; 12] = ["armpithair", "bodyhair", "chesthair", "leghair", "genitalhair", "hair", "beard", "brows", "lashes", "chin", "chops", "wigs"];
/// Walk penalties (log): one piece more or fewer than listed, none at all,
/// one piece of no known asset. Fewer is the likelier: a listed piece whose
/// data another piece already has is stored once, under the other.
const ONE_MORE: f64 = -4.5;
const ONE_FEWER: f64 = -2.0;
const ABSENT: f64 = -4.0;
const GAP: f64 = -3.0;
/// Longest strand (metres) by length word and its spread (log): measured on
/// the characters' own assets, whose names alternate beard / hair and
/// women / men and so place themselves.
const HAIR_LEN: [(f64, f64); 9] = [(0.020, 0.65), (0.046, 0.65), (0.103, 0.55), (0.147, 0.55), (0.234, 0.33), (0.282, 0.30), (0.328, 0.30), (0.409, 0.33), (0.492, 0.30)];
const BEARD_LEN: [(f64, f64); 8] = [(0.020, 0.4), (0.023, 0.3), (0.024, 0.3), (0.027, 0.4), (0.033, 0.4), (0.045, 0.5), (0.08, 0.6), (0.2, 0.6)];
/// Lean of the strands sideways (tip minus root, metres) by side word.
const LEAN_X: [(&str, f64, f64); 5] = [("sl", 0.016, 0.010), ("sr", -0.017, 0.012), ("sm", 0.0, 0.006), ("sb", 0.0, 0.006), ("sf", 0.0, 0.006)];
/// Lean backwards for swept back / forward.
const LEAN_Y: [(&str, f64, f64); 2] = [("sb", 0.043, 0.032), ("sf", 0.005, 0.026)];

/// One placement of an asset: its placeholder and its grooms. In an exact
/// table every asset has one placement of confidence 1.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Link {
    /// Placeholder drawable (`cs_ali_hairdreadlocks_fr1_000_curly_l05_f02_sb_n_full`).
    pub placeholder: String,
    /// Body fit of the placeholder (`fr1`, `mr1`, …).
    pub fit: String,
    /// hair / beard / brows / lashes / body; other for strands on clothing.
    pub part: String,
    /// 1 in an exact table. In an inferred one, the posterior probability
    /// of this asset on exactly these pieces (0..1).
    pub confidence: f32,
    /// Densest groom of each piece (archive offsets). Empty when the walk
    /// found the asset's files missing.
    pub grooms: Vec<u64>,
    /// The LOD chain of each piece, densest first (same order as `grooms`).
    pub chains: Vec<Vec<u64>>,
    /// Pieces the table lists for the asset that an earlier asset owns and
    /// the walk placed there with confidence 0.5 or more.
    pub shared: Vec<u64>,
    /// Pieces the table lists for this asset alone (the walk may have
    /// taken one more or fewer).
    pub listed: usize,
    /// Listed pieces that are neither in `grooms` nor in `shared`.
    pub missing: usize,
    /// Assets made of the same words that compete for this placeholder.
    pub rivals: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HairLinks {
    version: u32,
    pub note: String,
    /// The links were read (table of contents), not inferred.
    #[serde(default)]
    pub exact: bool,
    /// Asset GUID (16 hex digits) -> placements, most probable first.
    pub links: BTreeMap<String, Vec<Link>>,
    /// Exact table: every groom of the archive in its LOD chain (densest
    /// first, chains in archive order), read by name where the piece is
    /// named (`chains`). Empty when inferred.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lods: Vec<Vec<u64>>,
}

impl HairLinks {
    /// Set the catalog's `chain` and `lod` from `lods` (exact table); the
    /// catalog's own are inferred from neighbours. Grooms of no chain, and
    /// every groom when the table is inferred, keep theirs.
    pub fn relabel(&self, cat: &mut [GroomInfo]) {
        if self.lods.is_empty() {
            return;
        }
        let at: HashMap<u64, (u32, u32)> = self.lods.iter().enumerate().flat_map(|(c, ch)| ch.iter().enumerate().map(move |(l, o)| (*o, (c as u32 + 1, l as u32)))).collect();
        for g in cat {
            if let Some(&(c, l)) = at.get(&g.off) {
                g.chain = c;
                g.lod = l;
            }
        }
    }

    /// The grooms of hair asset `guid`: the most probable placement that
    /// has grooms, among those of body fit `fit` when given (`fr1` for a
    /// woman's head, `mr1` for a man's) and any otherwise. Check
    /// `confidence` before use: under 0.5 the pieces are a guess.
    pub fn resolve(&self, guid: u64, fit: Option<&str>) -> Option<&Link> {
        let v = self.links.get(&format!("{guid:016x}"))?;
        let has = |l: &&Link| !l.grooms.is_empty();
        fit.and_then(|f| v.iter().filter(has).find(|l| l.fit == f)).or_else(|| v.iter().find(has))
    }

    /// The placement made under a placeholder drawable (`cs_lucia_hairbob_…
    /// _full`), for a character whose hair is known only by its own
    /// placeholder: the most probable one that has grooms.
    pub fn by_placeholder(&self, name: &str) -> Option<&Link> {
        let n = name.trim_end_matches("_full");
        self.links.values().flatten().filter(|l| !l.grooms.is_empty() && l.placeholder.trim_end_matches("_full") == n).max_by(|a, b| a.confidence.total_cmp(&b.confidence))
    }

    /// The grooms of a link that no other asset claims with a higher
    /// confidence. Placements are each asset's own best, so two neighbours
    /// in the archive can both claim the piece between them; it goes to the
    /// stronger claim. Pieces an asset lists as shared with others stay.
    pub fn uncontested(&self, link: &Link) -> Vec<u64> {
        link.grooms
            .iter()
            .copied()
            .filter(|g| link.shared.contains(g) || !self.links.values().flatten().any(|o| o.confidence > link.confidence && o.placeholder != link.placeholder && o.grooms.contains(g) && !o.shared.contains(g)))
            .collect()
    }
}

struct HairLinksCache {
    /// Cached loaded table keyed by `(work_dir, archive_id)`.
    loaded: Option<(std::path::PathBuf, String, &'static HairLinks)>,
    /// Last non-blocking probe miss `(work_dir, archive_id, cache_mtime, ixp_mtime)`
    /// so missing/stale/corrupt `hair_links.json` is not re-read on every load.
    probe_miss: Option<(
        std::path::PathBuf,
        String,
        Option<std::time::SystemTime>,
        Option<std::time::SystemTime>,
    )>,
    /// Last blocking build failure `(work_dir, archive_id, ixp_mtime, error)` so a
    /// failing scan is not repeated from scratch on every subsequent model load.
    last_err: Option<(
        std::path::PathBuf,
        String,
        Option<std::time::SystemTime>,
        String,
    )>,
}

fn hair_links_cache() -> &'static Mutex<HairLinksCache> {
    static CACHE: std::sync::OnceLock<Mutex<HairLinksCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(HairLinksCache {
            loaded: None,
            probe_miss: None,
            last_err: None,
        })
    })
}

fn file_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Strictly non-blocking lookup of `<work>/index/hair_links.json`:
/// - Uses `try_lock()` so callers never stall behind a background hair-link build.
/// - Reads an already-cached, `CACHE_VERSION`-current, mtime-fresh `hair_links.json`
///   from disk if present, caching both hits and misses in memory.
/// - Never scans `packs.rpf`, never builds `grooms_packs.json`, and never runs
///   `build_exact` or `build_inferred`.
pub fn get_if_loaded(work: &Path, a: &crate::game::ArchiveInfo) -> Option<&'static HairLinks> {
    let mut guard = hair_links_cache().try_lock().ok()?;
    if let Some((ref cw, ref ca, t)) = guard.loaded {
        if cw == work && ca == &a.id {
            return Some(t);
        }
    }
    let cache = work.join("index").join("hair_links.json");
    let ixp = crate::scan::index_path(&work.join("index"), &a.id);
    let cache_mtime = file_mtime(&cache);
    let ixp_mtime = file_mtime(&ixp);
    if cache_mtime.is_none() || (ixp_mtime.is_some() && cache_mtime < ixp_mtime) {
        guard.probe_miss = Some((work.to_path_buf(), a.id.clone(), cache_mtime, ixp_mtime));
        return None;
    }
    if let Some((ref mw, ref ma, mc, mi)) = guard.probe_miss {
        if mw == work && ma == &a.id && mc == cache_mtime && mi == ixp_mtime {
            return None;
        }
    }
    let loaded = std::fs::read(&cache)
        .ok()
        .and_then(|b| serde_json::from_slice::<HairLinks>(&b).ok())
        .filter(|t| t.version == CACHE_VERSION);
    match loaded {
        Some(t) => {
            let leaked: &'static HairLinks = Box::leak(Box::new(t));
            guard.loaded = Some((work.to_path_buf(), a.id.clone(), leaked));
            guard.probe_miss = None;
            guard.last_err = None;
            Some(leaked)
        }
        None => {
            guard.probe_miss = Some((work.to_path_buf(), a.id.clone(), cache_mtime, ixp_mtime));
            None
        }
    }
}

/// The table (built on first use, then cached in the work directory). A
/// cached inferred table is a fallback, not an answer: each run tries the
/// stored link again first and replaces the cache when it can be read
/// (a table inferred once, by a version or on a setup that could not read
/// it, would otherwise stay in use).
pub fn get(work: &Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<&'static HairLinks, String> {
    let mut guard = hair_links_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((ref cw, ref ca, t)) = guard.loaded {
        if cw == work && ca == &a.id {
            return Ok(t);
        }
    }
    let cache = work.join("index").join("hair_links.json");
    let ixp = crate::scan::index_path(&work.join("index"), &a.id);
    let ixp_mtime = file_mtime(&ixp);
    if let Some((ref ew, ref ea, ei, ref err)) = guard.last_err {
        if ew == work && ea == &a.id && ei == ixp_mtime {
            return Err(err.clone());
        }
    }
    let save = |t: &HairLinks| {
        if let Ok(b) = serde_json::to_vec(t) {
            let _ = crate::atomic::write(&cache, b);
        }
    };
    let loaded = if let Ok(b) = std::fs::read(&cache) {
        if let Ok(t) = serde_json::from_slice::<HairLinks>(&b) {
            if t.version == CACHE_VERSION && file_mtime(&cache) >= ixp_mtime {
                if t.exact {
                    Some(t)
                } else {
                    Some(match build_exact(work, a, all) {
                        Ok(x) => {
                            save(&x);
                            x
                        }
                        Err(_) => t,
                    })
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let t = match loaded {
        Some(t) => t,
        None => match build(work, a, all) {
            Ok(t) => {
                save(&t);
                t
            }
            Err(e) => {
                let msg = e.to_string();
                guard.last_err = Some((work.to_path_buf(), a.id.clone(), ixp_mtime, msg.clone()));
                return Err(msg);
            }
        },
    };
    let leaked: &'static HairLinks = Box::leak(Box::new(t));
    guard.loaded = Some((work.to_path_buf(), a.id.clone(), leaked));
    guard.probe_miss = None;
    guard.last_err = None;
    Ok(leaked)
}

/// A hair placeholder name taken apart.
#[derive(Debug, Clone, PartialEq)]
pub struct Placeholder {
    pub name: String,
    /// Everything before the fit (`hairlob`, `cs_andrea_hairlob`).
    pub stem: String,
    pub fit: String,
    /// The stem belongs to a character or model (more than one word).
    pub own: bool,
    /// Words of the name: part, style and what follows the number.
    pub words: BTreeSet<String>,
    pub part: &'static str,
}

fn is_fit(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 3 && (b[0] == b'm' || b[0] == b'f') && b[1].is_ascii_lowercase() && b[2].is_ascii_digit()
}

/// Take a placeholder name apart; None when it is not a hair placeholder
/// (no fit word, an animal, or another kind of part before the fit).
pub fn placeholder(name: &str) -> Option<Placeholder> {
    let t: Vec<&str> = name.split('_').collect();
    let i = t.iter().position(|x| is_fit(x)).filter(|&i| i >= 1 && i + 1 < t.len())?;
    let last = t[i - 1];
    if name.starts_with("cr") || !STRAND.iter().any(|s| last.starts_with(s)) {
        return None;
    }
    let stem = t[..i].join("_");
    let mut rest: Vec<&str> = t[i + 2..].to_vec();
    if rest.last() == Some(&"full") {
        rest.pop();
    }
    let cat = CATS.iter().find(|c| last.starts_with(**c)).copied();
    let mut words: BTreeSet<String> = rest.iter().filter(|w| !w.is_empty()).map(|w| w.to_string()).collect();
    match cat {
        Some(c) => {
            words.insert(c.to_string());
            if last.len() > c.len() {
                words.insert(last[c.len()..].to_string());
            }
        }
        // a part word the registries do not use: never equal to an asset's words
        None => {
            words.insert(format!("?{last}"));
        }
    }
    let part = part_of(&words, &stem);
    Some(Placeholder { name: name.to_string(), stem, fit: t[i].to_string(), own: i > 1, words, part })
}

fn part_of(words: &BTreeSet<String>, stem: &str) -> &'static str {
    let has = |k: &str| words.contains(k) || stem.contains(k);
    if ["armpithair", "bodyhair", "chesthair", "leghair", "genitalhair"].iter().any(|k| has(k)) {
        "body"
    } else if has("lashes") {
        "lashes"
    } else if has("brows") {
        "brows"
    } else if has("beard") || stem.contains("chin") || stem.contains("chops") || stem.contains("mustache") {
        "beard"
    } else {
        "hair"
    }
}

/// What the walk looks at in one groom piece (its densest LOD).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Shape {
    pub root_box: [[f32; 3]; 2],
    /// Mean root y.
    pub root_y: f32,
    /// Longest and median strand (metres along the strand).
    pub len_max: f32,
    pub len_med: f32,
    pub strands: u32,
    /// Mean tip minus mean root (x, y).
    pub lean: [f32; 2],
}

impl Shape {
    pub fn of(g: &crate::groom::Groom, root_box: [[f32; 3]; 2]) -> Shape {
        let k = g.points_per_strand.max(1);
        let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        let mut lens = Vec::with_capacity(g.strands);
        let (mut root, mut tip) = ([0f64; 3], [0f64; 3]);
        for s in 0..g.strands {
            let Some(p) = g.points.get(s * k..(s + 1) * k) else { break };
            lens.push(p.windows(2).map(|w| d(w[0], w[1])).sum::<f32>());
            for q in 0..3 {
                root[q] += p[0][q] as f64;
                tip[q] += p[k - 1][q] as f64;
            }
        }
        let n = lens.len().max(1) as f64;
        lens.sort_by(|a, b| a.total_cmp(b));
        Shape {
            root_box,
            root_y: (root[1] / n) as f32,
            len_max: lens.last().copied().unwrap_or(0.0),
            len_med: lens.get(lens.len() / 2).copied().unwrap_or(0.0),
            strands: g.strands as u32,
            lean: [((tip[0] - root[0]) / n) as f32, ((tip[1] - root[1]) / n) as f32],
        }
    }
    fn on_head(&self) -> bool {
        self.root_box[0][2] > 0.40 && self.root_box[1][2] < 0.90 && self.root_box[1][0] - self.root_box[0][0] < 0.30
    }
}

/// How well a piece suits a part of a body fit: about 0.5 for a fit, down
/// to -4 for a piece that cannot be it (body hair on a head, a man's scalp
/// for a woman's style).
pub fn suits(part: &str, fit: &str, f: &Shape) -> f64 {
    if part == "body" {
        return if f.on_head() { -4.0 } else { 0.5 };
    }
    if !f.on_head() {
        return -4.0;
    }
    let sex = if fit == "fr1" { 'f' } else if fit == "mr1" { 'm' } else { '?' };
    let (top, low) = (f.root_box[1][2], f.root_box[0][2]);
    match part {
        "hair" => match sex {
            'm' if top >= 0.745 => 0.5,
            'm' if f.root_y < -0.05 => -2.0,
            'm' => -0.3,
            'f' if top > 0.745 => -2.5,
            'f' if top >= 0.66 => 0.5,
            'f' => -0.3,
            _ => 0.0,
        },
        "beard" => {
            if top < 0.78 && f.root_y < -0.04 && low < 0.66 { 0.5 } else { -2.0 }
        }
        _ => {
            // brows, lashes: a short strip on the face
            let strip = f.len_max < 0.04 && f.root_y < -0.05 && f.root_box[1][0] - f.root_box[0][0] < 0.2 && top - low < 0.08;
            match sex {
                _ if !strip => -2.5,
                'f' => if top < 0.67 { 0.6 } else { -2.5 },
                'm' => if top > 0.68 && top < 0.78 { 0.6 } else { -2.5 },
                _ => 0.0,
            }
        }
    }
}

/// An asset that may sit at a placeholder.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub guid: u64,
    /// Ids no asset of an earlier placeholder lists, in table order.
    pub new: Vec<u64>,
    /// Length word (1..=9).
    pub length: Option<u8>,
    /// Side word (`sl`, `sr`, `sm`, `sb`, `sf`).
    pub side: Option<&'static str>,
}

/// One step of the walk: a placeholder and the assets that may be it.
/// `free` marks the step after which any number of pieces may be skipped
/// (the animals between `chops…` and `cs_…`).
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub name: String,
    pub part: &'static str,
    pub fit: String,
    pub cands: Vec<Candidate>,
    pub free: bool,
}

/// Where the walk puts one candidate of a slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub post: f64,
    pub start: usize,
    pub count: usize,
}

fn lae(a: f64, b: f64) -> f64 {
    if a == f64::NEG_INFINITY {
        b
    } else if b == f64::NEG_INFINITY {
        a
    } else {
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        hi + (lo - hi).exp().ln_1p()
    }
}

/// Walk the slots (name order) over the pieces (archive order): for every
/// slot and candidate the most probable run of pieces and its posterior.
/// The walk starts at the first piece and may end anywhere.
pub fn walk(slots: &[Slot], shapes: &[Shape]) -> Vec<Vec<Placed>> {
    let b = shapes.len();
    let n = slots.len();
    // prefix sums: suitability per (part, fit), lean weights
    let mut pre: HashMap<(&str, &str), Vec<f64>> = HashMap::new();
    for s in slots {
        pre.entry((s.part, s.fit.as_str())).or_insert_with(|| {
            let mut v = vec![0.0; b + 1];
            for q in 0..b {
                v[q + 1] = v[q] + suits(s.part, &s.fit, &shapes[q]);
            }
            v
        });
    }
    // options of a slot: (candidate, pieces, penalty)
    let options = |s: &Slot| -> Vec<(usize, usize, f64)> {
        let mut o = Vec::new();
        for (ci, c) in s.cands.iter().enumerate() {
            let k = c.new.len();
            if k == 0 {
                o.push((ci, 0, 0.0));
                continue;
            }
            o.extend([(ci, k, 0.0), (ci, k + 1, ONE_MORE), (ci, 0, ABSENT)]);
            if k >= 2 {
                o.push((ci, k - 1, ONE_FEWER));
            }
        }
        if s.cands.is_empty() {
            o.push((usize::MAX, 0, 0.0));
        }
        o
    };
    // emission of an option at every start
    let emit = |s: &Slot, ci: usize, k: usize, pen: f64| -> Vec<f64> {
        if k > b {
            return Vec::new();
        }
        let pr = &pre[&(s.part, s.fit.as_str())];
        let c = s.cands.get(ci);
        (0..=b - k).map(|p| pen + pr[p + k] - pr[p] + run_terms(s, c, &shapes[p..p + k])).collect()
    };
    let em: Vec<Vec<(usize, usize, Vec<f64>)>> = slots.par_iter().map(|s| options(s).into_iter().map(|(ci, k, pen)| (ci, k, emit(s, ci, k, pen))).filter(|x| x.1 <= b).collect()).collect();
    // forward: fw[i][p] = slots[..i] placed, the last ending at p; fg = after gap pieces
    let mut start = vec![f64::NEG_INFINITY; b + 1];
    start[0] = 0.0;
    let mut fw = vec![start];
    let mut fg: Vec<Vec<f64>> = Vec::with_capacity(n);
    for i in 0..n {
        let mut g = fw[i].clone();
        let step = if i > 0 && slots[i - 1].free { 0.0 } else { GAP };
        for p in 1..=b {
            g[p] = lae(g[p], g[p - 1] + step);
        }
        let mut nx = vec![f64::NEG_INFINITY; b + 1];
        for (_, k, e) in &em[i] {
            for p in 0..=b - k {
                nx[p + k] = lae(nx[p + k], g[p] + e[p]);
            }
        }
        fg.push(g);
        fw.push(nx);
    }
    // backward: bw[i][p] = slots[i..] placed from p on (gap pieces first)
    let mut bw = vec![Vec::new(); n + 1];
    bw[n] = vec![0.0f64; b + 1];
    for i in (0..n).rev() {
        let mut cur = vec![f64::NEG_INFINITY; b + 1];
        for (_, k, e) in &em[i] {
            for p in 0..=b - k {
                cur[p] = lae(cur[p], e[p] + bw[i + 1][p + k]);
            }
        }
        // gap pieces before slot i's run
        let step = if i > 0 && slots[i - 1].free { 0.0 } else { GAP };
        for p in (0..b).rev() {
            cur[p] = lae(cur[p], cur[p + 1] + step);
        }
        bw[i] = cur;
    }
    let z = fw[n].iter().fold(f64::NEG_INFINITY, |a, &x| lae(a, x));
    (0..n)
        .map(|i| {
            let nc = slots[i].cands.len();
            let mut best = vec![Placed { post: 0.0, start: 0, count: 0 }; nc];
            for (ci, k, e) in &em[i] {
                if *ci == usize::MAX {
                    continue;
                }
                for p in 0..=b - k {
                    let v = (fg[i][p] + e[p] + bw[i + 1][p + k] - z).exp();
                    if v > best[*ci].post {
                        best[*ci] = Placed { post: v, start: p, count: *k };
                    }
                }
            }
            best
        })
        .collect()
}

/// Length and side terms of a run of pieces for a slot's candidate: the
/// longest strand against the length word, the strand-weighted lean
/// against the side word (hair only).
fn run_terms(s: &Slot, c: Option<&Candidate>, run: &[Shape]) -> f64 {
    if run.is_empty() {
        return 0.0;
    }
    let bell = |x: f64, mu: f64, sd: f64| (-0.5 * ((x - mu) / sd).powi(2)).max(-3.0);
    let mut e = 0.0;
    let len = c.and_then(|c| c.length).and_then(|l| match s.part {
        "hair" => HAIR_LEN.get(l as usize - 1),
        "beard" => BEARD_LEN.get(l as usize - 1),
        _ => None,
    });
    if let Some(&(mu, sd)) = len {
        let m = run.iter().map(|f| f.len_max).fold(1e-3f32, f32::max) as f64;
        e += bell(m.ln(), mu.ln(), sd);
    }
    if let Some(sw) = c.and_then(|c| c.side).filter(|_| s.part == "hair") {
        let w: Vec<f64> = run.iter().map(|f| f.strands as f64 * f.len_med as f64 + 1e-9).collect();
        let den: f64 = w.iter().sum();
        let lx = run.iter().zip(&w).map(|(f, w)| w * f.lean[0] as f64).sum::<f64>() / den;
        let ly = run.iter().zip(&w).map(|(f, w)| w * f.lean[1] as f64).sum::<f64>() / den;
        if let Some(&(_, mu, sd)) = LEAN_X.iter().find(|x| x.0 == sw) {
            e += bell(lx, mu, sd);
        }
        if let Some(&(_, mu, sd)) = LEAN_Y.iter().find(|x| x.0 == sw) {
            e += bell(ly, mu, sd);
        }
    }
    e
}

/// A field of a decoded meta object: under its name when the name
/// dictionary is loaded, under its hash otherwise.
fn fld<'a>(v: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    v.get(name).or_else(|| fld_h(v, crate::names::joaat_exact(name)))
}

/// A field by its hash, under the name the dictionaries give it (the JSON
/// is written with `field_name`, so a hash named later, such as `2d4958cf`
/// = `shaderId`, no longer appears as hex) or as hex.
fn fld_h(v: &serde_json::Value, h: u32) -> Option<&serde_json::Value> {
    v.get(crate::meta7a::field_name(h)).or_else(|| v.get(format!("{h:08x}")))
}

/// Asset registries: GUID -> (type, name-word hashes), from every PSO file
/// with registry records.
fn registry(archive: &Path, all: &[crate::scan::Entry]) -> HashMap<u64, Vec<u32>> {
    registry_props(archive, all, &[PROP_WORDS]).into_iter().map(|(g, mut p)| (g, p.remove(&PROP_WORDS).unwrap_or_default())).collect()
}

/// Of every hair / fur asset in the registries (PSO files, record struct
/// `20e0f6ed`, type 30): the values of the asked properties (a property is
/// a key with a list of name hashes). An asset lacking a property has no
/// entry for it.
pub(crate) fn registry_props(archive: &Path, all: &[crate::scan::Entry], keys: &[u32]) -> HashMap<u64, HashMap<u32, Vec<u32>>> {
    registry_props_filtered(archive, all, Some(TYPE_HAIR), keys)
}

/// Of every asset in the registries (PSO files, record struct `20e0f6ed`,
/// any asset type): the values of the asked properties.
pub(crate) fn registry_props_any(archive: &Path, all: &[crate::scan::Entry], keys: &[u32]) -> HashMap<u64, HashMap<u32, Vec<u32>>> {
    registry_props_filtered(archive, all, None, keys)
}

fn registry_props_filtered(archive: &Path, all: &[crate::scan::Entry], kind: Option<i64>, keys: &[u32]) -> HashMap<u64, HashMap<u32, Vec<u32>>> {
    let found: Vec<Vec<(u64, HashMap<u32, Vec<u32>>)>> = all
        .par_iter()
        .filter(|e| e.kind == Kind::Pso)
        .filter_map(|e| {
            let b = crate::scan::read_entry(archive, e).ok()?;
            if !b.windows(4).any(|x| x == REGISTRY_RECORD.to_le_bytes() || x == REGISTRY_RECORD.to_be_bytes()) {
                return None;
            }
            let j = crate::pso::parse(&b)?.to_json();
            let mut out = Vec::new();
            for objs in j.get("objects")?.as_object()?.values() {
                for o in objs.as_array().into_iter().flatten() {
                    for rec in o.as_object().into_iter().flat_map(|m| m.values()).filter_map(|v| v.as_array()).flatten() {
                        let (Some(key), Some(item)) = (fld(rec, "Key").and_then(|k| k.as_str()), fld(rec, "Item")) else { continue };
                        if item.get("_struct").and_then(|s| s.as_str()) != Some("20e0f6ed") {
                            continue;
                        }
                        if let Some(want) = kind {
                            if fld_h(item, FIELD_TYPE).and_then(|t| t.as_i64()) != Some(want) {
                                continue;
                            }
                        }
                        let Ok(guid) = u64::from_str_radix(key, 16) else { continue };
                        let mut props: HashMap<u32, Vec<u32>> = HashMap::new();
                        for p in fld(item, "properties").and_then(|p| p.as_array()).into_iter().flatten() {
                            let Some(k) = fld(p, "Key").and_then(|k| k.as_u64()).map(|k| k as u32).filter(|k| keys.contains(k)) else { continue };
                            props.entry(k).or_default().extend(fld(p, "Item").and_then(|i| i.as_array()).into_iter().flatten().filter_map(|x| x.as_u64().map(|x| x as u32)));
                        }
                        if !props.is_empty() || kind.is_some() {
                            out.push((guid, props));
                        }
                    }
                }
            }
            Some(out)
        })
        .collect();
    found.into_iter().flatten().collect()
}

/// Wardrobe items: hair asset GUID (the item's "base" state) -> hashes of
/// the placeholder prefixes its items name.
fn wardrobe_tags(archive: &Path, all: &[crate::scan::Entry]) -> HashMap<u64, BTreeSet<u32>> {
    let found: Vec<Vec<(u64, u32)>> = all
        .par_iter()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .filter_map(|e| {
            let r = Resource::load_meta(archive, e).ok()?;
            if !r.sys.windows(4).any(|x| x == TAG_PLACEHOLDER.to_le_bytes()) {
                return None;
            }
            let m = Meta::parse(&r)?;
            let mut out = Vec::new();
            for o in m.objects(ITEM) {
                let Some(it) = m.object(ITEM, o, 4) else { continue };
                let tags: Vec<u32> = it
                    .get(&crate::meta7a::field_name(0x12f8_5293))
                    .or_else(|| it.get("12f85293"))
                    .and_then(|t| t.as_array())
                    .into_iter()
                    .flatten()
                    .filter(|t| fld(t, "Key").and_then(|k| k.as_u64()) == Some(TAG_PLACEHOLDER as u64))
                    .flat_map(|t| fld(t, "Item").and_then(|i| i.as_array()).into_iter().flatten())
                    .filter_map(|x| x.as_u64().map(|x| x as u32))
                    .collect();
                if tags.is_empty() {
                    continue;
                }
                for st in fld(&it, "States").and_then(|s| s.as_array()).into_iter().flatten() {
                    if fld(st, "StateName").and_then(|n| n.as_u64()) != Some(STATE_BASE as u64) {
                        continue;
                    }
                    let Some(g) = fld_h(st, 0xe7cb_9e1b).and_then(|x| fld_h(x, 0x41ac_f8eb)).and_then(|g| g.as_str()).and_then(|g| u64::from_str_radix(g, 16).ok()).filter(|&g| g != 0) else { continue };
                    out.extend(tags.iter().map(|&t| (g, t)));
                }
            }
            Some(out)
        })
        .collect();
    let mut out: HashMap<u64, BTreeSet<u32>> = HashMap::new();
    for (g, t) in found.into_iter().flatten() {
        out.entry(g).or_default().insert(t);
    }
    out
}

/// The words of an asset: (own stem, words). None for animal fur and
/// assets without words.
fn asset_words(tags: &[u32], stems: &HashMap<u32, String>, words: &HashMap<u32, String>) -> Option<(String, BTreeSet<String>)> {
    if tags.is_empty() || tags.iter().any(|t| FUR_SLOTS.contains(t)) {
        return None;
    }
    let own: Vec<&String> = tags.iter().filter_map(|t| stems.get(t)).collect();
    if own.iter().any(|s| s.starts_with("cr")) {
        return None;
    }
    let w: BTreeSet<String> = tags.iter().filter(|t| !stems.contains_key(t)).filter_map(|t| words.get(t)).cloned().collect();
    Some((own.first().map(|s| s.to_string()).unwrap_or_default(), w))
}

/// Placeholders an asset may be: those made of the same words (under the
/// asset's own stem when it has one); for a character's asset whose words
/// differ, the placeholders of exactly its stem.
fn candidates<'a>(own: &str, words: &BTreeSet<String>, phs: &'a [Placeholder]) -> Vec<&'a Placeholder> {
    if own.is_empty() {
        return phs.iter().filter(|p| !p.own && p.words == *words).collect();
    }
    let pre = format!("{own}_");
    let under: Vec<&Placeholder> = phs.iter().filter(|p| p.stem == own || p.stem.starts_with(&pre)).collect();
    let exact: Vec<&Placeholder> = under.iter().copied().filter(|p| p.words == *words).collect();
    if !exact.is_empty() {
        exact
    } else if under.iter().all(|p| p.stem == own) {
        under
    } else {
        Vec::new()
    }
}

/// The game folder of an archive: its path without its id.
fn game_root(a: &crate::game::ArchiveInfo) -> std::path::PathBuf {
    let mut p = a.path.clone();
    for _ in Path::new(&a.id).components() {
        p.pop();
    }
    p
}

/// Piece words of groom files: a piece is `<placeholder without _full>_<word>`,
/// the word also with a number (`WORD_NUMBERS`: `base2`, `top_02`). Read
/// off the piece files the table of contents names, and for fur from a
/// search over two-word compounds (`leg_front`, `earsflyaways`).
const PIECE_WORDS: &[&str] = &[
    "accessory", "accs", "arms", "baby", "babyhair", "babyhair_back", "babyhair_front", "babyhairback", "back", "back_base", "back_crown", "back_filler",
    "backbase", "backlegflyaways", "bangs", "base", "base_babyhair", "base_back", "base_bottom", "base_braids", "base_clumps", "base_filler",
    "base_fillerfront", "base_flyaways", "base_fringe", "base_front", "base_full", "base_hairline", "base_nape", "base_pony", "base_ponytail", "base_top",
    "baseback", "basebottom", "basecap", "baseclumps", "basefill", "basefiller", "baseflyaways", "basefront", "basehair", "baselower", "basetop", "beard",
    "beard_hairline", "beardbase", "beardline", "beardstache", "belly", "bellyflyaway", "bellyflyaways", "body", "body_front", "body_lower", "body_rear",
    "bodyback", "bodybacklower", "bodyclump", "bodyclumps", "bodyfiller", "bodyflyaways", "bodyfront", "bodyfrontlower", "bodyfuzz", "bodymiddle",
    "bodypom", "bodyupper", "bot", "bottom", "bottom_base", "bottom_braids", "bottom_clumps", "bottom_filler", "bottom_hairline", "bottom_transition",
    "bottombase", "braid", "braid_base", "braid_filler", "braidbase", "braidbun", "braidbunloose", "braidleft", "braidloose", "braidright", "braidroots",
    "braids", "braids_bottom", "braids_filler", "braids_fringe", "braids_loose", "braids_tie", "braids_top", "braidsback", "braidsbase",
    "braidsbaseshort", "braidsbody", "braidsbun", "braidsfront", "braidshort", "braidsides", "braidsloose", "braidsshort", "braidtip", "brow", "brows",
    "btm", "bun", "bun_braid", "bun_clumps", "bun_flyaways", "bun_loose", "bunbase", "buncurls", "bunfiller", "bunloose", "buntips", "buzz", "buzz_base",
    "buzz_cap", "buzz_filler", "buzzfiller", "cap", "cap_front", "chest", "chestpom", "chin", "chop", "clump", "clumps", "clumps_right", "crown", "curls",
    "curls_base", "curly", "curly_base", "detail", "ear", "ear_flyaways", "earflyaway", "earflyaways", "ears", "earsflyaway", "earsflyaways", "earspom",
    "eyeflyaways", "eyelashes", "faceflyaways", "fade", "fade_filler", "fade_top", "fadelower", "fadetop", "feet", "feetflyaways", "fill", "filler",
    "filler_back", "filler_braids", "filler_cap", "filler_front", "filler_pony", "fillerfront", "flyaway", "flyawaybody", "flyaways", "flyaways_top",
    "flyawaytail", "fringe", "fringe_braids", "fringe_filler", "fringe_hairline", "fringefiller", "front", "front_clumps", "front_filler", "full",
    "full_beard", "fullbody", "fuzz", "hairline", "hairtie", "hands", "head", "head_clump", "head_ears", "head_flyaways", "head_long", "head_neck",
    "head_short", "head_top", "head_whiskers", "headclump", "headclumps", "headfiller", "headflyaway", "headflyaways", "headflyawayshairline", "headlong",
    "headneck", "headpom", "headshort", "heart", "hooves", "left", "leg", "leg_back", "leg_front", "legback", "legflyaways", "legfront", "legs",
    "legs_back", "legs_front", "legsback", "legsbacklower", "legsflyaways", "legsfront", "legsfrontlower", "legshort", "legsmoss", "line", "long",
    "loose", "loosefront", "loosetop", "lower", "lowerbodyflyaways", "lowerflyaways", "main", "mainleft", "mane", "mid", "middle", "moss", "moustache",
    "mustache", "mustache_base", "nape", "nape_filler", "neck", "neck_head", "neckfiller", "neckflyaways", "necklower", "paws", "peach", "pony",
    "pony_base", "pony_flyaways", "pony_tie", "ponybase", "ponytail", "ponytail_base", "ponytail_braids", "ponytail_clumps", "ponytail_filler",
    "ponytail_flyaways", "ponytail_tie", "ponytailbase", "ponytailfront", "ponytailtie", "ponytie", "rear", "rearlegflyaways", "rearpom", "right",
    "roots", "shoe", "short", "short_base", "shoulder", "side", "sideburn", "sideburns", "sidecurls", "sidehair", "sides", "strands", "strip", "tail",
    "tailflyaway", "tailflyaways", "tailheart", "tailpom", "tie", "top", "top_back", "top_base", "top_braids", "top_clumps", "top_filler", "top_flyaways",
    "top_front", "top_full", "topbase", "topclumps", "topfill", "topfiller", "topflyaways", "tophair", "transition", "tube", "upper", "whisker",
    "whiskers"
];
const WORD_NUMBERS: [&str; 7] = ["", "1", "2", "3", "4", "_2", "_02"];

/// Pieces `furlink::pieces` folded into the piece before them. A piece
/// has one, three or four files (densest and LODs); a chain of two or of
/// five and more files nearly always holds the start of the next piece. It
/// is cut where the root boxes of two neighbouring files differ most, and
/// the parts again while they are of such a length.
fn split_odd_chains(pcs: Vec<crate::furlink::Piece>, cat: &[GroomInfo]) -> Vec<crate::furlink::Piece> {
    let info: HashMap<u64, &GroomInfo> = cat.iter().map(|g| (g.off, g)).collect();
    let gap = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| (0..3).map(|k| (a[0][k] - b[0][k]).abs().max((a[1][k] - b[1][k]).abs())).fold(0f32, f32::max);
    let mut out = Vec::with_capacity(pcs.len());
    let mut todo: Vec<crate::furlink::Piece> = pcs.into_iter().rev().collect();
    while let Some(p) = todo.pop() {
        let n = p.lods.len();
        let files: Option<Vec<&GroomInfo>> = p.lods.iter().map(|o| info.get(o).copied()).collect();
        let cut = match files {
            // LODs thin out: a file with no fewer strands than the one before starts a piece
            Some(g) if (1..n).any(|j| g[j].strands >= g[j - 1].strands) => (1..n).find(|&j| g[j].strands >= g[j - 1].strands),
            Some(g) if n == 2 || n >= 5 => (1..n).max_by(|&x, &y| gap(&g[x - 1].root_box, &g[x].root_box).total_cmp(&gap(&g[y - 1].root_box, &g[y].root_box))),
            _ => None,
        };
        match cut {
            Some(j) => {
                let second = info[&p.lods[j]];
                let b = crate::furlink::Piece { lods: p.lods[j..].to_vec(), strands: second.strands, root_box: second.root_box };
                let a = crate::furlink::Piece { lods: p.lods[..j].to_vec(), ..p };
                todo.push(b);
                todo.push(a);
            }
            None => out.push(p),
        }
    }
    out
}

/// LODs that `furlink::pieces` left as pieces of their own: a piece with
/// the root box of one of the three pieces before it (to half a
/// millimetre), the same bones and fewer strands joins it.
fn join_split_lods(pcs: Vec<crate::furlink::Piece>, cat: &[GroomInfo]) -> Vec<crate::furlink::Piece> {
    let bones: HashMap<u64, &Vec<String>> = cat.iter().map(|g| (g.off, &g.bones)).collect();
    let same = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| (0..3).all(|k| (a[0][k] - b[0][k]).abs() < 5e-4 && (a[1][k] - b[1][k]).abs() < 5e-4);
    let mut out: Vec<crate::furlink::Piece> = Vec::with_capacity(pcs.len());
    for p in pcs {
        let n = out.len();
        let hit = (1..=3.min(n)).map(|k| n - k).find(|&i| {
            let q = &out[i];
            same(&q.root_box, &p.root_box) && p.strands < q.strands && bones.get(&q.lods[0]) == bones.get(&p.lods[0])
        });
        match hit {
            Some(i) => out[i].lods.extend(p.lods),
            None => out.push(p),
        }
    }
    out
}

/// Every piece id a placeholder's pieces may have (`<base>_<word><number>`,
/// base = the name without `_full`) -> the placeholders (indices) it names.
fn piece_owners(phs: &[Placeholder]) -> HashMap<u64, Vec<usize>> {
    let ids: Vec<Vec<u64>> = phs
        .par_iter()
        .map(|p| {
            let b = p.name.trim_end_matches("_full");
            PIECE_WORDS.iter().flat_map(|w| WORD_NUMBERS.iter().map(move |n| crate::meta7a::asset_id(&format!("{b}_{w}{n}")))).collect()
        })
        .collect();
    let mut out: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, v) in ids.into_iter().enumerate() {
        for id in v {
            let e = out.entry(id).or_default();
            if !e.contains(&i) {
                e.push(i);
            }
        }
    }
    out
}

/// The placeholders that name the most of an asset's piece ids (none when
/// no id is named).
fn named_placeholders(ids: &[u64], owners: &HashMap<u64, Vec<usize>>) -> Vec<usize> {
    let mut n: BTreeMap<usize, usize> = BTreeMap::new();
    for id in ids.iter().collect::<BTreeSet<_>>() {
        for &i in owners.get(id).into_iter().flatten() {
            *n.entry(i).or_default() += 1;
        }
    }
    let top = n.values().copied().max().unwrap_or(0);
    n.into_iter().filter(|x| x.1 == top && top > 0).map(|x| x.0).collect()
}

/// Name the listed piece ids (`ids`) that are `<base>_<word>` for one of
/// the placeholder bases (names without `_full`): id -> piece name.
pub fn piece_names<'a>(bases: impl IntoIterator<Item = &'a str>, ids: &HashSet<u64>) -> HashMap<u64, String> {
    let mut out = HashMap::new();
    for b in bases {
        for w in PIECE_WORDS {
            for n in WORD_NUMBERS {
                let name = format!("{b}_{w}{n}");
                let id = crate::meta7a::asset_id(&name);
                if ids.contains(&id) {
                    out.entry(id).or_insert(name);
                }
            }
        }
    }
    out
}

/// The LOD chain of a named piece: its densest groom `start`, then the
/// grooms `<name>_lod1`, `_lod2` … by name id (`file`), up to the first
/// that is none or is another piece's start.
pub fn lod_files(name: &str, start: u64, file: impl Fn(&u64) -> Option<u64>, starts: &HashSet<u64>) -> Vec<u64> {
    let mut c = vec![start];
    for k in 1..=9 {
        match file(&crate::meta7a::asset_id(&format!("{name}_lod{k}"))) {
            Some(o) if !c.contains(&o) && !starts.contains(&o) => c.push(o),
            _ => break,
        }
    }
    c
}

/// Group the catalog's grooms (archive order) into pieces when the densest
/// groom of every listed piece is known (`starts`): densest groom -> its
/// LOD chain. A piece whose chain was read by name (`known`, densest ->
/// chain) keeps it, and its LODs join no other piece. Any other groom that
/// is no start joins one of the last three other pieces by
/// `furlink::pieces`' rule (same bones, fewer strands than the piece's
/// last LOD, and for a piece further back the same root box) or stands
/// alone.
pub fn chains(cat: &[GroomInfo], starts: &HashSet<u64>, known: &HashMap<u64, Vec<u64>>) -> HashMap<u64, Vec<u64>> {
    let close = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| (0..3).all(|k| (a[0][k] - b[0][k]).abs() < 0.002 && (a[1][k] - b[1][k]).abs() < 0.002);
    let read: HashSet<u64> = known.values().flatten().copied().collect();
    let mut done: HashMap<u64, Vec<u64>> = HashMap::new();
    // (LODs, index of the densest in `cat`, strands of the last LOD)
    let mut out: Vec<(Vec<u64>, usize, u32)> = Vec::new();
    for (i, g) in cat.iter().enumerate() {
        if let Some(c) = known.get(&g.off) {
            done.insert(g.off, c.clone());
            continue;
        }
        if read.contains(&g.off) {
            continue;
        }
        let n = out.len();
        let hit = if starts.contains(&g.off) {
            None
        } else {
            (1..=3.min(n)).find(|&back| {
                let (_, first, last) = &out[n - back];
                cat[*first].bones == g.bones && g.strands < *last && (back == 1 || close(&cat[*first].root_box, &g.root_box))
            })
        };
        match hit {
            Some(back) => {
                let e = &mut out[n - back];
                e.0.push(g.off);
                e.2 = g.strands;
            }
            None => out.push((vec![g.off], i, g.strands)),
        }
    }
    out.into_iter().map(|e| (e.0[0], e.0)).chain(done).collect()
}

/// Build the table: exactly when the table of contents can be read,
/// inferred otherwise.
pub fn build(work: &Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<HairLinks> {
    match build_exact(work, a, all) {
        Ok(t) => Ok(t),
        Err(e) => {
            let mut t = build_inferred(work, a, all)?;
            t.note = format!("{} The stored link could not be read: {e:#}.", t.note);
            Ok(t)
        }
    }
}

/// The stored link: placeholder name -> GUID, piece table, file ids of the
/// table of contents.
pub fn build_exact(work: &Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<HairLinks> {
    // Check cipher + archive TOC availability FIRST (<1 ms) so non-TOC installs
    // never spend 50+ seconds scanning `packs.rpf` grooms before failing.
    let mut cipher = crate::gamecipher::open(&game_root(a))?;
    let mut f = std::fs::File::open(&a.path)?;
    let ids = crate::rpf9toc::file_ids(cipher.as_mut(), &mut f)?;
    let cat: Vec<GroomInfo> = crate::groom::catalog_cached(work, a, all)?;
    if cat.is_empty() {
        return Err(anyhow!("no grooms in {}", a.id));
    }
    let table = crate::furlink::piece_table(&a.path, all);
    if table.is_empty() {
        return Err(anyhow!("groom piece table not found in {}", a.id));
    }
    let grooms: HashSet<u64> = cat.iter().map(|g| g.off).collect();
    let file = |id: &u64| ids.get(id).into_iter().flatten().copied().find(|o| grooms.contains(o));
    let starts: HashSet<u64> = table.values().flatten().filter_map(file).collect();
    if starts.is_empty() {
        return Err(anyhow!("no groom of {} has an id of the piece table", a.id));
    }
    let names: HashMap<u64, String> = all.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_deref()).map(|n| n.to_ascii_lowercase()).map(|n| (crate::meta7a::asset_id(&n), n)).collect();
    let listed: HashSet<u64> = table.values().flatten().copied().collect();
    let pieces = piece_names(table.keys().filter_map(|g| names.get(g)).map(|n| n.trim_end_matches("_full")), &listed);
    let known: HashMap<u64, Vec<u64>> = pieces.iter().filter_map(|(id, n)| file(id).map(|s| (s, lod_files(n, s, file, &starts)))).collect();
    let lods = chains(&cat, &starts, &known);
    let mut every: Vec<Vec<u64>> = lods.values().cloned().collect();
    every.sort_unstable_by_key(|c| c[0]);
    let mut links: BTreeMap<String, Vec<Link>> = BTreeMap::new();
    for (guid, list) in &table {
        let name = names.get(guid).map(|s| s.as_str()).unwrap_or("");
        // animals: their fur is `furlink`'s
        if name.starts_with("cr") {
            continue;
        }
        let mut own: Vec<u64> = list.iter().filter_map(file).collect();
        own.sort_unstable();
        own.dedup();
        if own.is_empty() {
            continue;
        }
        let ph = placeholder(name);
        links.insert(
            format!("{guid:016x}"),
            vec![Link {
                placeholder: name.to_string(),
                fit: ph.as_ref().map(|p| p.fit.clone()).or_else(|| name.split('_').find(|t| is_fit(t)).map(|t| t.to_string())).unwrap_or_default(),
                part: match &ph {
                    Some(p) => p.part,
                    // a name that is no hair placeholder: strands on a hat, a mask, a costume
                    None if !name.is_empty() && !["hair", "beard", "mustache", "brows", "lashes"].iter().any(|k| name.contains(k)) => "other",
                    None => part_of(&BTreeSet::new(), name),
                }
                .to_string(),
                confidence: 1.0,
                chains: own.iter().map(|o| lods.get(o).cloned().unwrap_or_else(|| vec![*o])).collect(),
                shared: Vec::new(),
                listed: list.len(),
                missing: list.len() - list.iter().filter(|id| file(id).is_some()).count(),
                rivals: 0,
                grooms: own,
            }],
        );
    }
    Ok(HairLinks {
        version: CACHE_VERSION,
        note: "Read from the game: an asset's GUID is the name id of its placeholder, the piece table lists its pieces by the name ids of their files, and the table of contents gives each file its id. missing = listed pieces that are no groom file of the archive. A piece's LODs are read by name (`<piece>_lodN`) when its piece word is known, else attached by bones and strand counts.".into(),
        exact: true,
        links,
        lods: every,
    })
}

/// The inferred table: registries, wardrobe items, piece table, groom
/// shapes, then the walk.
pub fn build_inferred(work: &Path, a: &crate::game::ArchiveInfo, all: &[crate::scan::Entry]) -> Result<HairLinks> {
    let cat: Vec<GroomInfo> = crate::groom::catalog_cached(work, a, all)?;
    let pcs = join_split_lods(split_odd_chains(crate::furlink::pieces(&cat), &cat), &cat);
    if pcs.is_empty() {
        return Err(anyhow!("no grooms in {}", a.id));
    }
    let table = crate::furlink::piece_table(&a.path, all);
    if table.is_empty() {
        return Err(anyhow!("groom piece table not found in {}", a.id));
    }
    // names: placeholders, word and stem dictionaries
    let names: BTreeSet<String> = all.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_deref()).map(|n| n.to_ascii_lowercase()).collect();
    let phs: Vec<Placeholder> = names.iter().filter_map(|n| placeholder(n)).collect();
    let mut words: HashMap<u32, String> = HashMap::new();
    let mut stems: HashMap<u32, String> = HashMap::new();
    for n in all.iter().filter_map(|e| e.name.as_deref()) {
        let n = n.to_ascii_lowercase();
        let t: Vec<&str> = n.split('_').collect();
        for (i, w) in t.iter().enumerate() {
            words.entry(joaat(w)).or_insert_with(|| w.to_string());
            if i >= 1 {
                let s = t[..=i].join("_");
                stems.entry(joaat(&s)).or_insert(s);
            }
        }
    }
    for p in &phs {
        for w in &p.words {
            words.entry(joaat(w)).or_insert_with(|| w.clone());
        }
    }
    // assets and the placeholders each may be
    let reg = registry(&a.path, all);
    if reg.is_empty() {
        return Err(anyhow!("no hair assets in the registries of {}", a.id));
    }
    let ward = wardrobe_tags(&a.path, all);
    let index: HashMap<&str, usize> = phs.iter().enumerate().map(|(i, p)| (p.name.as_str(), i)).collect();
    let named = piece_owners(&phs);
    let mut at: BTreeMap<u64, (Vec<usize>, BTreeSet<String>)> = BTreeMap::new();
    for (guid, tags) in &reg {
        // piece ids named under a placeholder settle it
        let by_name = named_placeholders(table.get(guid).map(|v| v.as_slice()).unwrap_or(&[]), &named);
        let Some((own, w)) = asset_words(tags, &stems, &words).or_else(|| (!by_name.is_empty()).then(|| (String::new(), BTreeSet::new()))) else { continue };
        let mut c: Vec<usize> = if by_name.is_empty() { candidates(&own, &w, &phs).iter().map(|p| index[p.name.as_str()]).collect() } else { by_name };
        // a wardrobe item naming exactly one of them settles it
        if let Some(t) = ward.get(guid) {
            let named: Vec<usize> = c.iter().copied().filter(|&i| t.iter().any(|h| *h == joaat(&phs[i].name) || *h == joaat(phs[i].name.trim_end_matches("_full")))).collect();
            if named.len() == 1 {
                c = named;
            }
        }
        if !c.is_empty() {
            at.insert(*guid, (c, w));
        }
    }
    if std::env::var_os("SIXNG_DEBUG_HAIR").is_some() {
        let worded = reg.iter().filter(|(_, t)| asset_words(t, &stems, &words).is_some()).count();
        eprintln!("[hair] {} placeholders, {} hair assets ({} human with words, {} matched to a placeholder), {} assets in wardrobe items, {} table assets, {} pieces", phs.len(), reg.len(), worded, at.len(), ward.len(), table.len(), pcs.len());
        if let Some((g, t)) = reg.iter().find(|(_, t)| t.len() > 6) {
            eprintln!("[hair] e.g. {g:016x}: {:?} -> {:?}", t.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>(), asset_words(t, &stems, &words));
        }
    }
    // an id belongs to the asset with the earliest placeholder that lists it
    let first: HashMap<u64, usize> = at.iter().map(|(g, (c, _))| (*g, *c.iter().min().unwrap())).collect();
    let mut owner: HashMap<u64, usize> = HashMap::new();
    for (g, &m) in &first {
        for id in table.get(g).into_iter().flatten() {
            let e = owner.entry(*id).or_insert(m);
            *e = (*e).min(m);
        }
    }
    let mut slots: Vec<Slot> = phs.iter().map(|p| Slot { name: p.name.clone(), part: p.part, fit: p.fit.clone(), cands: Vec::new(), free: false }).collect();
    for (g, (c, w)) in &at {
        let new: Vec<u64> = table.get(g).into_iter().flatten().copied().filter(|id| owner[id] == first[g]).collect();
        let length = w.iter().find_map(|t| t.strip_prefix("l0").and_then(|d| d.parse::<u8>().ok()).filter(|d| (1..=9).contains(d) && t.len() == 3));
        let side = LEAN_X.iter().map(|x| x.0).find(|s| w.contains(*s));
        for &i in c {
            slots[i].cands.push(Candidate { guid: *g, new: new.clone(), length, side });
        }
    }
    // Discover clothing-with-fur drawables before the HMM walk so the walk
    // allows free gaps where non-STRAND garment grooms sit in archive order
    // (just like `"cr"` for animals), preventing adjacent hair slots from
    // being pulled onto belt/costume/glove/mask/shoe grooms.
    let asset_sets = crate::hairsets::get(work, a, all);
    let garment_drawables = discover_garment_drawables(all, &table, asset_sets);
    // the animals lie between the last name before "cr" and the first after
    if let Some(i) = phs.iter().rposition(|p| p.name.as_str() < "cr") {
        slots[i].free = true;
    }
    for name in garment_drawables.keys() {
        if let Some(i) = phs.iter().rposition(|p| p.name.as_str() < name.as_str()) {
            slots[i].free = true;
        }
    }
    // shapes of the pieces
    let by_off: HashMap<u64, &crate::scan::Entry> = all.iter().map(|e| (e.off, e)).collect();
    let shapes: Vec<Shape> = pcs
        .par_iter()
        .map(|p| {
            by_off
                .get(&p.lods[0])
                .and_then(|e| Resource::load(&a.path, e).ok())
                .and_then(|r| crate::groom::parse(&r).ok())
                .map(|g| Shape::of(&g, p.root_box))
                .unwrap_or(Shape { root_box: p.root_box, strands: p.strands, ..Default::default() })
        })
        .collect();
    let placed = walk(&slots, &shapes);
    if let Ok(pat) = std::env::var("SIXNG_DEBUG_HAIR") {
        for g in pat.split(',').filter_map(|x| u64::from_str_radix(x, 16).ok()) {
            let hit = reg.iter().find(|(k, _)| **k == g || **k >> 32 == g);
            eprintln!("[hair] asset {g:x}: reg {:?} words {:?} at {:?} table {:?}", hit.map(|(k, t)| (format!("{k:016x}"), t.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>())), hit.and_then(|(_, t)| asset_words(t, &stems, &words)), hit.and_then(|(k, _)| at.get(k)).map(|(c, _)| c.iter().map(|&i| phs[i].name.clone()).collect::<Vec<_>>()), hit.and_then(|(k, _)| table.get(k)).map(|v| v.len()));
        }
        let distinct: BTreeSet<u64> = table.values().flatten().copied().collect();
        let hairids: BTreeSet<u64> = reg.iter().filter_map(|(k, _)| table.get(k)).flatten().copied().collect();
        let atids: BTreeSet<u64> = at.keys().filter_map(|k| table.get(k)).flatten().copied().collect();
        eprintln!("[hair] ids: {} distinct in table, {} of hair assets, {} of matched assets; pieces {}", distinct.len(), hairids.len(), atids.len(), pcs.len());
        for g in pat.split(',').filter_map(|x| u64::from_str_radix(x, 16).ok()) {
            if let Some((k, _)) = reg.iter().find(|(k, _)| **k >> 32 == g) {
                eprintln!("[hair] ids {k:016x}: {:x?}", table.get(k));
            }
        }
        let _ = std::fs::write("hair_reg.json", serde_json::to_vec(&reg.iter().map(|(k, t)| (format!("{k:016x}"), t.clone())).collect::<BTreeMap<_, _>>()).unwrap());
        let key = pat.split(',').next().unwrap_or("");
        for (i, (s, pl)) in slots.iter().zip(&placed).enumerate() {
            if key.is_empty() || !s.name.contains(key) {
                continue;
            }
            eprintln!("[hair] slot {i} {}", s.name);
            for (c, p) in s.cands.iter().zip(pl) {
                let ids = table.get(&c.guid).map(|v| v.as_slice()).unwrap_or(&[]);
                let other: Vec<String> = ids.iter().filter(|id| !c.new.contains(id)).map(|id| phs[owner[id]].name.clone()).collect::<BTreeSet<_>>().into_iter().collect();
                eprintln!("[hair]   {:016x} ids {} new {} post {:.3} start {} count {} off {:x?} others {:?}", c.guid, ids.len(), c.new.len(), p.post, p.start, p.count, pcs.get(p.start).map(|q| q.lods[0]), other);
            }
        }
        if let Ok(r) = std::env::var("SIXNG_DEBUG_HAIR_RANGE") {
            let v: Vec<usize> = r.split(',').filter_map(|x| x.parse().ok()).collect();
            for q in v[0]..v[1].min(pcs.len()) {
                let sh = &shapes[q];
                eprintln!("[hair] piece {q} off {:x} strands {} len {:.3}/{:.3} top {:.3} y {:.3} lean {:.2?} lods {:x?}", pcs[q].lods[0], sh.strands, sh.len_med, sh.len_max, sh.root_box[1][2], sh.root_y, sh.lean, pcs[q].lods);
            }
        }
    }
    // ids placed with their owner
    let mut id_piece: HashMap<u64, usize> = HashMap::new();
    for (s, pl) in slots.iter().zip(&placed) {
        let Some((c, p)) = s.cands.iter().zip(pl).max_by(|x, y| x.1.post.total_cmp(&y.1.post)) else { continue };
        if p.post >= 0.5 && p.count == c.new.len() {
            for (j, id) in c.new.iter().enumerate() {
                id_piece.entry(*id).or_insert(p.start + j);
            }
        }
    }
    let mut links: BTreeMap<String, Vec<Link>> = BTreeMap::new();
    for (s, pl) in slots.iter().zip(&placed) {
        for (c, p) in s.cands.iter().zip(pl) {
            let run = p.start..p.start + p.count;
            let ids = table.get(&c.guid).map(|v| v.as_slice()).unwrap_or(&[]);
            let shared: Vec<u64> = ids.iter().filter(|id| !c.new.contains(id)).filter_map(|id| id_piece.get(id)).filter(|q| !run.contains(q)).map(|&q| pcs[q].lods[0]).collect();
            let missing = (ids.len()).saturating_sub(p.count + shared.len());
            links.entry(format!("{:016x}", c.guid)).or_default().push(Link {
                placeholder: s.name.clone(),
                fit: s.fit.clone(),
                part: s.part.to_string(),
                confidence: p.post as f32,
                grooms: run.clone().map(|q| pcs[q].lods[0]).collect(),
                chains: run.map(|q| pcs[q].lods.clone()).collect(),
                shared,
                listed: c.new.len(),
                missing,
                rivals: s.cands.len() - 1,
            });
        }
    }
    infer_garment_links(a, &garment_drawables, &cat, &pcs, &table, &slots, &placed, &by_off, &mut links);
    for v in links.values_mut() {
        v.sort_by(|x, y| y.confidence.total_cmp(&x.confidence));
    }
    Ok(HairLinks {
        version: CACHE_VERSION,
        exact: false,
        lods: Vec::new(),
        note: "Inferred from name words, archive order, piece counts and geometry; not the stored link. confidence = model posterior of this asset on exactly these pieces. Under 0.5 treat the grooms as a guess; rivals > 0 = assets of the same words that could not be told apart.".into(),
        links,
    })
}

/// Group catalog grooms in `slice` into LOD chains (densest first) when the
/// table of contents is unavailable: a groom attaches to the most recent piece
/// with identical bones, matching root box (within 2 mm), and fewer strands.
fn group_garment_pieces(slice: &[GroomInfo], skip: &HashSet<u64>) -> Vec<(Vec<u64>, Vec<String>, [[f32; 3]; 2], u32)> {
    let close = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| {
        (0..3).all(|k| (a[0][k] - b[0][k]).abs() < 0.002 && (a[1][k] - b[1][k]).abs() < 0.002)
    };
    // (lods, bones, root_box, last_strands)
    let mut out: Vec<(Vec<u64>, Vec<String>, [[f32; 3]; 2], u32)> = Vec::new();
    for g in slice {
        if skip.contains(&g.off) {
            continue;
        }
        if let Some(p) = out
            .iter_mut()
            .rev()
            .find(|p| p.1 == g.bones && close(&p.2, &g.root_box) && g.strands < p.3)
        {
            p.0.push(g.off);
            p.3 = g.strands;
        } else {
            out.push((vec![g.off], g.bones.clone(), g.root_box, g.strands));
        }
    }
    out
}

/// Discover all non-animal, non-STRAND drawables whose name GUID is listed in
/// both the groom piece table and the strand asset sets (`hairsets`), picking
/// the highest-LOD (largest) archive entry per lowercase name. Requiring a
/// strand colour/parameter set filters out hats, helmets, hoodies, and wraps
/// whose piece-table entries are non-groom physics resources.
fn discover_garment_drawables<'a>(
    all: &'a [crate::scan::Entry],
    table: &HashMap<u64, Vec<u64>>,
    asset_sets: &crate::hairsets::AssetSets,
) -> BTreeMap<String, &'a crate::scan::Entry> {
    let mut best: BTreeMap<String, &'a crate::scan::Entry> = BTreeMap::new();
    for e in all.iter().filter(|e| e.rtype.as_deref() == Some("dr")) {
        let Some(raw) = e.name.as_deref() else { continue };
        let name = raw.to_ascii_lowercase();
        if name.starts_with("cr")
            || placeholder(&name).is_some()
            || ["hair", "beard", "mustache", "brows", "lashes"].iter().any(|k| name.contains(k))
        {
            continue;
        }
        let guid = crate::meta7a::asset_id(&name);
        if !table.get(&guid).is_some_and(|v| !v.is_empty()) || asset_sets.of(guid).is_none() {
            continue;
        }
        best.entry(name)
            .and_modify(|cur| {
                if e.usize > cur.usize {
                    *cur = e;
                }
            })
            .or_insert(e);
    }
    best
}

/// Sampled RAGE-space surface points, bounding box, and skeleton bone names of
/// a drawable, used to fit clothing-with-fur groom roots when the TOC cannot
/// be read.
fn drawable_surface(archive: &Path, entry: &crate::scan::Entry) -> Option<(Vec<[f32; 3]>, [[f32; 3]; 2], HashSet<String>)> {
    let r = Resource::load(archive, entry).ok()?;
    let bufs = crate::drawable::find_buffers(&r);
    let geoms = crate::drawable::find_geometries(&r, &bufs);
    let slice = |i: usize| {
        let b = &bufs[i];
        let end = (b.gfx_off + b.bytes).min(r.gfx.len() as u64) as usize;
        &r.gfx[(b.gfx_off as usize).min(end)..end]
    };
    let mut pts: Vec<[f32; 3]> = Vec::new();
    for g in &geoms {
        let Some(h) = bufs.get(g.vertex_buffer).and_then(|b| b.mesh_blob.as_ref()) else { continue };
        let m = crate::drawable::decode_mesh(slice(g.vertex_buffer), h, slice(g.index_buffer));
        if m.positions.is_empty() {
            continue;
        }
        pts.extend(crate::furlink::skin_points(&m.positions, &m.indices));
    }
    if pts.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in &pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let step = (pts.len() / 6_000).max(1);
    if step > 1 {
        pts = pts.into_iter().step_by(step).collect();
    }
    let bones: HashSet<String> = crate::drawable::find_skeletons(&r)
        .into_iter()
        .flatten()
        .filter(|b| !b.name.is_empty())
        .map(|b| b.name.to_ascii_lowercase())
        .collect();
    Some((pts, [lo, hi], bones))
}

/// True when a groom piece's named `SKEL_*` bones are compatible with a
/// drawable's skeleton. Clothing drawables store `SKEL_*` and `GM_*` bones
/// rather than body muscle/helper bones (`BM_*`, `MH_*`, `RB_*`), so we only
/// check `SKEL_*` bones (rejecting quadruped-only bones such as `SKEL_Neck7`
/// or `SKEL_Tail*` against human garments).
fn bones_compatible(groom_bones: &[String], drawable_bones: &HashSet<String>) -> bool {
    if drawable_bones.is_empty() {
        return true;
    }
    let mut total = 0usize;
    let mut matched = 0usize;
    for b in groom_bones {
        if b.starts_with("SKEL_") {
            total += 1;
            if drawable_bones.contains(&b.to_ascii_lowercase()) {
                matched += 1;
            }
        }
    }
    total == 0 || matched * 4 >= total * 3
}

/// Monotonic sequence DP placing `drawables` (with expected piece counts
/// `listed`) onto contiguous runs of `kept` pieces in archive order, allowing
/// `listed` (preferred), `listed - 1` (one missing piece), or `listed + 1`
/// pieces per drawable and skipping unmatched gap pieces.
fn monotonic_assign(dists: &[Vec<f32>], listed: &[usize]) -> Vec<Vec<usize>> {
    let m = listed.len();
    let n = dists.len();
    if m == 0 || n == 0 {
        return vec![Vec::new(); m];
    }
    const INF: f64 = 1e18;
    // dp[i][p] = min cost placing drawables 0..i using pieces from 0..p
    let mut dp = vec![vec![INF; n + 1]; m + 1];
    // back[i][p] = (prev_p, count_taken) — count_taken == usize::MAX means skipped piece p-1
    let mut back = vec![vec![(0usize, usize::MAX); n + 1]; m + 1];
    dp[0][0] = 0.0;
    for p in 1..=n {
        // Small cost to skip leading unrelated pieces before drawable 0
        dp[0][p] = dp[0][p - 1] + 0.008;
        back[0][p] = (p - 1, usize::MAX);
    }
    for i in 0..m {
        let k = listed[i];
        let mut opts: Vec<(usize, f64)> = Vec::new();
        if k > 0 {
            for cnt in 1..=k {
                opts.push((cnt, 0.025 * (k - cnt) as f64));
            }
            opts.push((k + 1, 0.060));
        }
        // Prefix sum of piece-to-drawable distances for drawable i
        let mut pref = vec![0.0f64; n + 1];
        for p in 0..n {
            let d = dists[p][i];
            let c = if d <= 0.16 { d as f64 } else { 0.50 };
            pref[p + 1] = pref[p] + c;
        }
        for p in 0..=n {
            // Option: skip a gap piece after placing drawable i (only between drawables, or trailing)
            if p > 0 && dp[i + 1][p - 1] < INF {
                let gap = if i + 1 == m { 0.004 } else { 0.045 };
                let cand = dp[i + 1][p - 1] + gap;
                if cand < dp[i + 1][p] {
                    dp[i + 1][p] = cand;
                    back[i + 1][p] = (p - 1, usize::MAX);
                }
            }
            if dp[i][p] >= INF {
                continue;
            }
            for &(cnt, pen) in &opts {
                if p + cnt <= n {
                    let cand = dp[i][p] + pen + (pref[p + cnt] - pref[p]);
                    if cand < dp[i + 1][p + cnt] {
                        dp[i + 1][p + cnt] = cand;
                        back[i + 1][p + cnt] = (p, cnt);
                    }
                }
            }
        }
    }
    // Pick best ending position p (allowing trailing unrelated pieces like mustaches after masks)
    let mut best_p = n;
    let mut best_cost = INF;
    for p in 0..=n {
        if dp[m][p] < best_cost {
            best_cost = dp[m][p];
            best_p = p;
        }
    }
    let mut out = vec![Vec::new(); m];
    if best_cost >= INF {
        return out;
    }
    let mut i = m;
    let mut p = best_p;
    while i > 0 {
        let (prev_p, cnt) = back[i][p];
        if cnt == usize::MAX {
            p = prev_p;
        } else {
            out[i - 1] = (prev_p..p).collect();
            p = prev_p;
            i -= 1;
        }
    }
    out
}

/// Median Euclidean distance from `roots` to the nearest point in `pts`.
fn root_median_dist(roots: &[[f32; 3]], pts: &[[f32; 3]]) -> f32 {
    if roots.is_empty() || pts.is_empty() {
        return f32::MAX;
    }
    let mut d: Vec<f32> = roots
        .iter()
        .map(|r| {
            pts.iter()
                .map(|p| {
                    let dx = r[0] - p[0];
                    let dy = r[1] - p[1];
                    let dz = r[2] - p[2];
                    dx * dx + dy * dy + dz * dz
                })
                .fold(f32::MAX, f32::min)
                .sqrt()
        })
        .collect();
    d.sort_by(|a, b| a.total_cmp(b));
    d[d.len() / 2]
}

/// Minimum-cost bipartite matching of `rows` (left) to `cols` (right), where
/// `rows <= cols` is NOT required: matches `min(rows, cols)` pairs minimizing
/// the sum of `cost[r][c]`. Returns `Some(col)` for each matched row.
fn min_cost_assign(cost: &[Vec<f64>]) -> Vec<Option<usize>> {
    let nr = cost.len();
    let nc = cost.first().map_or(0, Vec::len);
    if nr == 0 || nc == 0 {
        return vec![None; nr];
    }
    // Hungarian algorithm on the smaller side (rows <= cols). If nr > nc, transpose.
    if nr > nc {
        let trans: Vec<Vec<f64>> = (0..nc).map(|c| (0..nr).map(|r| cost[r][c]).collect()).collect();
        let col_to_row = min_cost_assign(&trans);
        let mut row_to_col = vec![None; nr];
        for (c, r_opt) in col_to_row.into_iter().enumerate() {
            if let Some(r) = r_opt {
                row_to_col[r] = Some(c);
            }
        }
        return row_to_col;
    }
    // 1-indexed Hungarian algorithm (nr <= nc)
    let mut u = vec![0.0f64; nr + 1];
    let mut v = vec![0.0f64; nc + 1];
    let mut p = vec![0usize; nc + 1];
    let mut way = vec![0usize; nc + 1];
    for i in 1..=nr {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; nc + 1];
        let mut used = vec![false; nc + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=nc {
                if !used[j] {
                    let cur = cost[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=nc {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut out = vec![None; nr];
    for j in 1..=nc {
        if p[j] > 0 {
            out[p[j] - 1] = Some(j - 1);
        }
    }
    out
}

/// Infer links for clothing-with-fur drawables (`part == "other"`) when the
/// archive table of contents cannot be read: every non-animal, non-STRAND
/// drawable listed in both the groom piece table and `hairsets` is bracketed
/// alphabetically between the placed human hair slots and fitted to the
/// bracket's unclaimed groom pieces by skeleton compatibility and
/// strand-root-to-mesh distance.
#[allow(clippy::too_many_arguments)]
fn infer_garment_links(
    a: &crate::game::ArchiveInfo,
    best_dr: &BTreeMap<String, &crate::scan::Entry>,
    cat: &[GroomInfo],
    pcs: &[crate::furlink::Piece],
    table: &HashMap<u64, Vec<u64>>,
    slots: &[Slot],
    placed: &[Vec<Placed>],
    by_off: &HashMap<u64, &crate::scan::Entry>,
    links: &mut BTreeMap<String, Vec<Link>>,
) {
    if best_dr.is_empty() {
        return;
    }

    // 1. Build catalog index map, claimed-groom set, and confident human hair anchors.
    let cat_pos: HashMap<u64, usize> = cat.iter().enumerate().map(|(i, g)| (g.off, i)).collect();
    let mut claimed: HashSet<u64> = HashSet::new();
    let mut anchors: Vec<(&str, usize, usize)> = Vec::new();
    for (s, pl) in slots.iter().zip(placed) {
        let Some((_, p)) = s.cands.iter().zip(pl).max_by(|x, y| x.1.post.total_cmp(&y.1.post)) else { continue };
        if p.post < 0.5 || p.count == 0 {
            continue;
        }
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for q in p.start..p.start + p.count {
            if let Some(piece) = pcs.get(q) {
                for &off in &piece.lods {
                    claimed.insert(off);
                    if let Some(&idx) = cat_pos.get(&off) {
                        lo = lo.min(idx);
                        hi = hi.max(idx);
                    }
                }
            }
        }
        if lo <= hi {
            anchors.push((s.name.as_str(), lo, hi));
        }
    }

    // 2. Group clothing-with-fur drawables sharing the same alphabetical bracket (lo..hi).
    let mut brackets: BTreeMap<(usize, usize), Vec<(String, u64, usize, &crate::scan::Entry)>> = BTreeMap::new();
    for (name, &entry) in best_dr {
        let guid = crate::meta7a::asset_id(name);
        let listed = table.get(&guid).map_or(0, Vec::len);
        let lo = anchors
            .iter()
            .rev()
            .find(|(an, _, _)| *an < name.as_str())
            .map_or(0, |(_, _, hi)| hi + 1);
        let hi = anchors
            .iter()
            .find(|(an, _, _)| *an > name.as_str())
            .map_or(cat.len(), |(_, lo, _)| *lo);
        if lo < hi {
            brackets.entry((lo, hi)).or_default().push((name.clone(), guid, listed, entry));
        }
    }

    // 3. For each bracket, group unclaimed grooms into LOD chains, fit to drawable surfaces,
    //    and assign pieces with globally optimal min-cost matching.
    for ((lo, hi), drawables) in brackets {
        let grouped = group_garment_pieces(&cat[lo..hi], &claimed);
        if grouped.is_empty() {
            continue;
        }
        let surfaces: Vec<Option<(Vec<[f32; 3]>, [[f32; 3]; 2], HashSet<String>)>> = drawables
            .par_iter()
            .map(|(_, _, _, e)| drawable_surface(&a.path, e))
            .collect();
        let box_fits = |rb: &[[f32; 3]; 2], db: &[[f32; 3]; 2]| {
            let m = 0.15;
            (0..3).all(|k| rb[0][k] >= db[0][k] - m && rb[1][k] <= db[1][k] + m)
        };
        let total_listed: usize = drawables.iter().map(|(_, _, l, _)| *l).sum();
        // Wide brackets that also span unrelated animal grooms (`cr*`) use a tighter
        // surface distance threshold than compact garment-only brackets (shoes/masks
        // where tall boot cuffs or wig caps can sit 5-8 cm off the underlying mesh).
        let max_dist: f32 = if grouped.len() > total_listed.saturating_mul(2) + 30 {
            0.045
        } else {
            0.16
        };
        // Keep only pieces whose root_box and bones match at least one drawable in this bracket.
        let cand_idx: Vec<usize> = grouped
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                surfaces
                    .iter()
                    .flatten()
                    .any(|(_, db, bones)| box_fits(&p.2, db) && bones_compatible(&p.1, bones))
            })
            .map(|(i, _)| i)
            .collect();
        if cand_idx.is_empty() {
            continue;
        }
        // Sample strand roots for each candidate piece in parallel.
        let cand_roots: Vec<Vec<[f32; 3]>> = cand_idx
            .par_iter()
            .map(|&pi| {
                let off = grouped[pi].0[0];
                let Some(e) = by_off.get(&off) else { return Vec::new() };
                let Ok(res) = Resource::load(&a.path, e) else { return Vec::new() };
                let Ok(g) = crate::groom::parse(&res) else { return Vec::new() };
                let k = g.points_per_strand.max(1);
                let step = (g.strands / 48).max(1);
                (0..g.strands).step_by(step).filter_map(|s| g.points.get(s * k).copied()).collect()
            })
            .collect();
        // Compute (piece, drawable) median root distances in parallel, dropping pieces > 3.5 cm from all drawables.
        let raw_dists: Vec<Vec<f32>> = cand_idx
            .par_iter()
            .zip(&cand_roots)
            .map(|(&pi, roots)| {
                let rb = &grouped[pi].2;
                let gb = &grouped[pi].1;
                surfaces
                    .iter()
                    .map(|surf| match surf {
                        Some((pts, db, bones)) if box_fits(rb, db) && bones_compatible(gb, bones) => {
                            root_median_dist(roots, pts)
                        }
                        _ => f32::MAX,
                    })
                    .collect()
            })
            .collect();
        let cand_len = cand_idx.len();
        let kept: Vec<(usize, Vec<f32>)> = cand_idx
            .into_iter()
            .zip(raw_dists)
            .filter(|(_, ds)| ds.iter().copied().fold(f32::MAX, f32::min) <= max_dist)
            .collect();
        if std::env::var_os("SIXNG_DEBUG_HAIR").is_some() {
            eprintln!(
                "[hair] garment bracket [{lo}..{hi}]: {} drawables, {} grouped, {} cand, {} kept (max_dist={max_dist})",
                drawables.len(),
                grouped.len(),
                cand_len,
                kept.len()
            );
        }
        if kept.is_empty() {
            continue;
        }

        let mut per_dr: Vec<Vec<(usize, f32)>> = vec![Vec::new(); drawables.len()];

        // Special coherent LOD-tier partition for 2-drawable brackets whose pieces
        // cleanly split into multi-LOD (> 1 LOD file) vs single-LOD (1 LOD file)
        // matching the two drawables' exact listed piece counts (e.g. interleaved
        // mascot costume/tail/glove pairs where one item stores full LOD chains
        // and the other stores single-LOD grooms). For wide brackets that also
        // contain animals after the garment block, check the leading `k0 + k1`
        // matching pieces as well.
        let mut solved_by_lod = false;
        if drawables.len() == 2 {
            let (k0, k1) = (drawables[0].2, drawables[1].2);
            let want = k0 + k1;
            if kept.len() >= want {
                let prefix = &kept[..want];
                let multi: Vec<usize> = (0..want).filter(|&r| grouped[prefix[r].0].0.len() > 1).collect();
                let single: Vec<usize> = (0..want).filter(|&r| grouped[prefix[r].0].0.len() == 1).collect();
                if !multi.is_empty() && !single.is_empty() {
                    let score_pair = |g0: &[usize], g1: &[usize]| -> f64 {
                        let d0: f64 = g0.iter().map(|&r| prefix[r].1[0].min(10.0) as f64).sum();
                        let d1: f64 = g1.iter().map(|&r| prefix[r].1[1].min(10.0) as f64).sum();
                        let ord = if g0.first() < g1.first() { 0.0 } else { 0.001 };
                        d0 + d1 + ord
                    };
                    let mut best_opt: Option<(f64, &Vec<usize>, &Vec<usize>)> = None;
                    if multi.len() == k0 && single.len() == k1 {
                        let s = score_pair(&multi, &single);
                        best_opt = Some((s, &multi, &single));
                    }
                    if single.len() == k0 && multi.len() == k1 {
                        let s = score_pair(&single, &multi);
                        if best_opt.is_none_or(|b| s < b.0) {
                            best_opt = Some((s, &single, &multi));
                        }
                    }
                    if let Some((_, g0, g1)) = best_opt {
                        for &r in g0 {
                            per_dr[0].push((prefix[r].0, prefix[r].1[0]));
                        }
                        for &r in g1 {
                            per_dr[1].push((prefix[r].0, prefix[r].1[1]));
                        }
                        solved_by_lod = true;
                    }
                }
            }
        }

        if !solved_by_lod {
            // Preserve strict alphabetical archive-order contiguity across drawables
            // in the bracket (handles masks, shoes, and any other sequential group
            // without cross-swapping pieces between similarly-shaped items).
            let dist_mat: Vec<Vec<f32>> = kept.iter().map(|(_, ds)| ds.clone()).collect();
            let listed_vec: Vec<usize> = drawables.iter().map(|(_, _, l, _)| *l).collect();
            let seq = monotonic_assign(&dist_mat, &listed_vec);
            let mut matched_total = 0usize;
            for (di, rows) in seq.into_iter().enumerate() {
                for r in rows {
                    let d = kept[r].1[di];
                    if d <= max_dist {
                        per_dr[di].push((kept[r].0, d));
                        matched_total += 1;
                    }
                }
            }
            if matched_total == 0 {
                // Fallback to unconstrained min-cost assignment if monotonic DP found no fit.
                let mut slot_owner: Vec<usize> = Vec::new();
                for (di, (_, _, listed, _)) in drawables.iter().enumerate() {
                    for _ in 0..*listed {
                        slot_owner.push(di);
                    }
                }
                let n_pcs = kept.len();
                let n_slots = slot_owner.len();
                if n_slots > 0 {
                    let cost: Vec<Vec<f64>> = kept
                        .iter()
                        .enumerate()
                        .map(|(r, (_, ds))| {
                            let p_frac = r as f64 / n_pcs.max(1) as f64;
                            slot_owner
                                .iter()
                                .enumerate()
                                .map(|(c, &di)| {
                                    let d = ds[di];
                                    let base = if d.is_finite() { d as f64 } else { 10.0 };
                                    let s_frac = c as f64 / n_slots.max(1) as f64;
                                    base + 0.002 * (p_frac - s_frac).abs()
                                })
                                .collect()
                        })
                        .collect();
                    let assign = min_cost_assign(&cost);
                    for (r, slot_opt) in assign.into_iter().enumerate() {
                        if let Some(c) = slot_opt {
                            let di = slot_owner[c];
                            let d = kept[r].1[di];
                            if d <= max_dist {
                                per_dr[di].push((kept[r].0, d));
                            }
                        }
                    }
                }
            }
        }

        for (di, (name, guid, listed, _)) in drawables.into_iter().enumerate() {
            let mut assigned = std::mem::take(&mut per_dr[di]);
            if assigned.is_empty() {
                continue;
            }
            assigned.sort_by_key(|(pi, _)| *pi);
            let worst = assigned.iter().map(|(_, d)| *d).fold(0.0f32, f32::max);
            let conf = if assigned.len() == listed && worst <= 0.025 {
                0.95
            } else if worst <= 0.035 {
                0.80
            } else {
                0.60
            };
            let grooms: Vec<u64> = assigned.iter().map(|(pi, _)| grouped[*pi].0[0]).collect();
            let chains: Vec<Vec<u64>> = assigned.iter().map(|(pi, _)| grouped[*pi].0.clone()).collect();
            let missing = listed.saturating_sub(grooms.len());
            let fit = name.split('_').find(|t| is_fit(t)).unwrap_or_default().to_string();
            links.entry(format!("{guid:016x}")).or_default().push(Link {
                placeholder: name,
                fit,
                part: "other".to_string(),
                confidence: conf,
                grooms,
                chains,
                shared: Vec::new(),
                listed,
                missing,
                rivals: 0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry's type field is found whether the JSON names it (the
    /// parser table calls `2d4958cf` `shaderId`) or writes it as hex, and
    /// so are fields asked for by name.
    #[test]
    fn registry_fields_by_hash() {
        let named = serde_json::json!({ crate::meta7a::field_name(FIELD_TYPE): 30, "Key": "ab" });
        let hex = serde_json::json!({ "2d4958cf": 30 });
        assert_eq!(fld_h(&named, FIELD_TYPE).and_then(|t| t.as_i64()), Some(TYPE_HAIR));
        assert_eq!(fld_h(&hex, FIELD_TYPE).and_then(|t| t.as_i64()), Some(TYPE_HAIR));
        assert_eq!(fld(&named, "Key").and_then(|k| k.as_str()), Some("ab"));
    }

    #[test]
    fn names() {
        let p = placeholder("cs_andrea_hairlob_fr1_000_wavy_l08_non_sf_n_full").unwrap();
        assert_eq!((p.stem.as_str(), p.fit.as_str(), p.own, p.part), ("cs_andrea_hairlob", "fr1", true, "hair"));
        assert_eq!(p.words.iter().map(|s| s.as_str()).collect::<Vec<_>>(), ["hair", "l08", "lob", "n", "non", "sf", "wavy"]);
        let p = placeholder("beardgoatee_mr1_001_straight_l02_n_full").unwrap();
        assert_eq!((p.own, p.part), (false, "beard"));
        assert!(p.words.contains("goatee") && p.words.contains("beard"));
        assert_eq!(placeholder("armpithairfull_mr1_003_curly_regular_full").unwrap().part, "body");
        assert!(placeholder("crm_cat_feral_m_00_fur_body_short_00").is_none());
        assert!(placeholder("head_fr1_lat_018_m_full").is_none());
    }

    fn shape(top: f32, y: f32, len: f32) -> Shape {
        Shape { root_box: [[-0.08, -0.1, top - 0.15], [0.08, 0.08, top]], root_y: y, len_max: len, len_med: len / 2.0, strands: 100, lean: [0.0, 0.0] }
    }

    #[test]
    fn chains_by_starts() {
        let g = |off: u64, strands: u32, bones: &[&str]| GroomInfo { off, id: String::new(), strands, root_triangles: 0, bones: bones.iter().map(|b| b.to_string()).collect(), root_box: [[0.0; 3], [0.1; 3]], category: String::new(), chain: 0, lod: 0 };
        // x, x_fluff (fewer strands, same bones: a piece of its own), x_fluff_lod1, x_lod1, y
        let cat = [g(1, 100, &["a"]), g(2, 60, &["a"]), g(3, 30, &["a"]), g(4, 50, &["a"]), g(5, 40, &["b"])];
        let none = HashMap::new();
        let c = chains(&cat, &HashSet::from([1, 2, 5]), &none);
        assert_eq!(c[&1], [1, 4]);
        assert_eq!(c[&2], [2, 3]);
        assert_eq!(c[&5], [5]);
        // without the ids x_fluff reads as a LOD of x
        assert_eq!(chains(&cat, &HashSet::new(), &none)[&1], [1, 2, 3]);
        // x's LODs read by name: 3 and 4, though 3 follows x_fluff; x_fluff keeps none
        let c = chains(&cat, &HashSet::from([1, 2, 5]), &HashMap::from([(1, vec![1, 3, 4])]));
        assert_eq!(c[&1], [1, 3, 4]);
        assert_eq!(c[&2], [2]);
        assert_eq!(c[&5], [5]);
    }

    #[test]
    fn pieces_and_lods_by_name() {
        let base = "hairlob_fr1_018_straight_l08_non_sm_n";
        let id = |n: &str| crate::meta7a::asset_id(n);
        let ids = HashSet::from([id(&format!("{base}_base")), id(&format!("{base}_top_02")), 7]);
        let p = piece_names([base], &ids);
        assert_eq!(p.len(), 2);
        assert_eq!(p[&id(&format!("{base}_top_02"))], format!("{base}_top_02"));
        // files by id: the piece 100, lod1 101, lod2 102; lod3 is another piece's start
        let name = format!("{base}_base");
        let files: HashMap<u64, u64> = HashMap::from([(id(&name), 100), (id(&format!("{name}_lod1")), 101), (id(&format!("{name}_lod2")), 102), (id(&format!("{name}_lod3")), 200)]);
        let file = |i: &u64| files.get(i).copied();
        assert_eq!(lod_files(&name, 100, file, &HashSet::from([100, 200])), [100, 101, 102]);
    }

    fn groom(off: u64, strands: u32, top: f32) -> GroomInfo {
        GroomInfo { off, id: String::new(), strands, root_triangles: 0, bones: vec!["h".into()], root_box: [[0.0; 3], [0.1, 0.1, top]], category: String::new(), chain: 0, lod: 0 }
    }

    fn piece(cat: &[GroomInfo], offs: &[u64]) -> crate::furlink::Piece {
        let g = cat.iter().find(|g| g.off == offs[0]).unwrap();
        crate::furlink::Piece { lods: offs.to_vec(), strands: g.strands, root_box: g.root_box }
    }

    /// Chains of two or of five files are cut where the root box jumps; a
    /// file with no fewer strands than the one before starts a piece.
    #[test]
    fn odd_chains_split() {
        // a one-file piece (1) folded before a four-file piece (2..5)
        let cat = [groom(1, 300, 0.7), groom(2, 160, 0.6), groom(3, 100, 0.6), groom(4, 60, 0.6), groom(5, 35, 0.6)];
        let out = split_odd_chains(vec![piece(&cat, &[1, 2, 3, 4, 5])], &cat);
        assert_eq!(out.iter().map(|p| p.lods.clone()).collect::<Vec<_>>(), [vec![1], vec![2, 3, 4, 5]]);
        assert_eq!((out[1].strands, out[1].root_box[1][2]), (160, 0.6));
        // four files that thin out stay one piece
        assert_eq!(split_odd_chains(vec![piece(&cat, &[2, 3, 4, 5])], &cat).len(), 1);
        // lashes: one file each, strands up again; the two-file parts are cut too
        let cat = [groom(1, 360, 0.6), groom(2, 250, 0.6), groom(3, 340, 0.6), groom(4, 280, 0.6)];
        let out = split_odd_chains(vec![piece(&cat, &[1, 2, 3, 4])], &cat);
        assert_eq!(out.iter().map(|p| p.lods.clone()).collect::<Vec<_>>(), [vec![1], vec![2], vec![3], vec![4]]);
    }

    /// A piece with the root box of one of the three before it and fewer
    /// strands is a LOD of it; another box stays a piece.
    #[test]
    fn split_lods_join() {
        let cat = [groom(1, 120, 0.7), groom(2, 70, 0.6), groom(3, 75, 0.7), groom(4, 60, 0.5)];
        let pcs = cat.iter().map(|g| piece(&cat, &[g.off])).collect();
        let out = join_split_lods(pcs, &cat);
        assert_eq!(out.iter().map(|p| p.lods.clone()).collect::<Vec<_>>(), [vec![1, 3], vec![2], vec![4]]);
    }

    #[test]
    fn relabel_by_lods() {
        let g = |off: u64| GroomInfo { off, id: String::new(), strands: 1, root_triangles: 0, bones: Vec::new(), root_box: [[0.0; 3], [0.1; 3]], category: String::new(), chain: 9, lod: 9 };
        let mut cat = [g(1), g(2), g(3), g(4)];
        let t = HairLinks { lods: vec![vec![1, 3], vec![2]], ..Default::default() };
        t.relabel(&mut cat);
        assert_eq!(cat.iter().map(|g| (g.chain, g.lod)).collect::<Vec<_>>(), [(1, 0), (2, 0), (1, 1), (9, 9)]);
    }

    #[test]
    fn walk_by_fit_and_length() {
        // a woman's long style (3 pieces), a man's beard (1), a man's short
        // style (2); a piece of no asset in front
        let cand = |g: u64, n: usize, l: u8| Candidate { guid: g, new: (0..n as u64).map(|i| g * 100 + i).collect(), length: Some(l), side: None };
        let slot = |name: &str, part: &'static str, fit: &str, c: Vec<Candidate>| Slot { name: name.into(), part, fit: fit.into(), cands: c, free: false };
        let slots = [slot("a", "hair", "fr1", vec![cand(1, 3, 8)]), slot("b", "beard", "mr1", vec![cand(2, 1, 2)]), slot("c", "hair", "mr1", vec![cand(3, 2, 3)])];
        let body = Shape { root_box: [[-0.2, 0.0, 0.2], [0.2, 0.1, 0.3]], ..shape(0.3, 0.0, 0.02) };
        let beard = Shape { root_box: [[-0.07, -0.16, 0.54], [0.07, -0.04, 0.66]], ..shape(0.66, -0.1, 0.02) };
        let shapes = [body, shape(0.71, 0.0, 0.4), shape(0.71, 0.0, 0.1), shape(0.70, 0.0, 0.3), beard, shape(0.82, 0.0, 0.1), shape(0.81, 0.0, 0.05)];
        let p = walk(&slots, &shapes);
        assert_eq!((p[0][0].start, p[0][0].count), (1, 3));
        assert_eq!((p[1][0].start, p[1][0].count), (4, 1));
        assert_eq!((p[2][0].start, p[2][0].count), (5, 2));
        assert!(p.iter().all(|x| x[0].post > 0.8), "{p:?}");
    }

    #[test]
    fn min_cost_assign_and_garment_grouping() {
        // Interleaved multi-LOD and single-LOD garment grooms group cleanly by (bones, root_box, decreasing strands).
        let g = |off: u64, strands: u32, bones: &[&str], top: f32| GroomInfo {
            off,
            id: String::new(),
            strands,
            root_triangles: 0,
            bones: bones.iter().map(|b| b.to_string()).collect(),
            root_box: [[0.0, 0.0, top - 0.1], [0.1, 0.1, top]],
            category: String::new(),
            chain: 0,
            lod: 0,
        };
        let cat = [
            g(10, 300, &["a", "b"], 0.2),
            g(11, 180, &["a", "b"], 0.2),
            g(20, 120, &["a"], 0.1), // interleaved piece
            g(12, 90, &["a", "b"], 0.2), // LOD2 of 10
        ];
        let grouped = group_garment_pieces(&cat, &HashSet::new());
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].0, vec![10, 11, 12]);
        assert_eq!(grouped[1].0, vec![20]);

        // Optimal bipartite assignment with more rows than cols picks the minimum-cost subset.
        let cost = vec![
            vec![0.50, 0.01],
            vec![0.02, 0.40],
            vec![0.90, 0.80],
        ];
        assert_eq!(min_cost_assign(&cost), vec![Some(1), Some(0), None]);

        // Monotonic DP preserves archive order, handles a missing listed piece, and ignores trailing unrelated pieces.
        let dists = vec![
            vec![0.002, 0.010],
            vec![0.003, 0.010],
            vec![0.010, 0.002],
            vec![0.250, 0.250], // trailing unrelated piece (> 0.16 m)
        ];
        assert_eq!(monotonic_assign(&dists, &[2, 2]), vec![vec![0, 1], vec![2]]);

        // Human muscle/helper bones pass while quadruped-only SKEL_* bones are rejected.
        let human: HashSet<String> = ["skel_pelvis", "skel_head", "skel_spine0"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(bones_compatible(&["BM_pelvis".into(), "MH_L_Butt".into()], &human));
        assert!(!bones_compatible(&["SKEL_Neck6".into(), "SKEL_Neck7".into()], &human));
    }

    #[test]
    fn get_if_loaded_is_nonblocking_and_build_exact_short_circuits_without_cipher() {
        let base = std::env::temp_dir().join(format!(
            "sixng_hairlink_nonblock_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let work_missing = base.join("missing");
        let work_valid = base.join("valid");
        let work_stale = base.join("stale");
        let game_dir = base.join("game");
        std::fs::create_dir_all(work_missing.join("index")).unwrap();
        std::fs::create_dir_all(work_valid.join("index")).unwrap();
        std::fs::create_dir_all(work_stale.join("index")).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();

        let archive = crate::game::ArchiveInfo {
            id: "packs.rpf".into(),
            path: game_dir.join("packs.rpf"),
            size: 0,
            container: "rpf9".into(),
        };

        // 1. Missing hair_links.json -> None immediately, never creates files.
        assert!(get_if_loaded(&work_missing, &archive).is_none());
        assert!(!work_missing.join("index").join("hair_links.json").exists());
        assert!(!work_missing.join("index").join("grooms_packs.json").exists());

        // 2. build_exact fails immediately without cipher before touching groom catalog.
        let t0 = std::time::Instant::now();
        assert!(build_exact(&work_missing, &archive, &[]).is_err());
        assert!(t0.elapsed() < std::time::Duration::from_secs(1));
        assert!(!work_missing.join("index").join("grooms_packs.json").exists());

        // 3. Valid CACHE_VERSION hair_links.json -> Some immediately without archive I/O.
        let sample = HairLinks {
            version: CACHE_VERSION,
            note: "synthetic".into(),
            exact: false,
            links: BTreeMap::from([(
                "0000000000000001".into(),
                vec![Link {
                    placeholder: "sample_mr1_000_hat_full".into(),
                    fit: "mr1".into(),
                    part: "other".into(),
                    confidence: 1.0,
                    grooms: vec![0x1000],
                    chains: vec![vec![0x1000]],
                    shared: vec![],
                    listed: 1,
                    missing: 0,
                    rivals: 0,
                }],
            )]),
            lods: vec![],
        };
        let sample_bytes = serde_json::to_vec(&sample).unwrap();
        std::fs::write(
            work_valid.join("index").join("hair_links.json"),
            &sample_bytes,
        )
        .unwrap();

        // 4. Mutex contention -> get_if_loaded returns None immediately via try_lock().
        {
            let _held = hair_links_cache().lock().unwrap_or_else(|e| e.into_inner());
            assert!(get_if_loaded(&work_valid, &archive).is_none());
        }

        let loaded = get_if_loaded(&work_valid, &archive).expect("loads cached v7 hair_links.json");
        assert!(loaded.by_placeholder("sample_mr1_000_hat_full").is_some());

        // 5. Wrong cache version -> None immediately (no rebuild).
        let mut bad = sample;
        bad.version = CACHE_VERSION - 1;
        std::fs::write(
            work_stale.join("index").join("hair_links.json"),
            serde_json::to_vec(&bad).unwrap(),
        )
        .unwrap();
        assert!(get_if_loaded(&work_stale, &archive).is_none());

        // 6. Stale mtime (hair_links.json older than packs.json) -> None immediately.
        let work_older = base.join("older");
        std::fs::create_dir_all(work_older.join("index")).unwrap();
        let hl_old = work_older.join("index").join("hair_links.json");
        std::fs::write(&hl_old, &sample_bytes).unwrap();
        let older_time = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&hl_old)
            .unwrap()
            .set_modified(older_time)
            .unwrap();
        let ixp = crate::scan::index_path(&work_older.join("index"), &archive.id);
        std::fs::write(&ixp, b"{}").unwrap();
        assert!(get_if_loaded(&work_older, &archive).is_none());

        // 7. get() caches a failed build error for the same (work, archive, ixp_mtime).
        let first_err = get(&work_missing, &archive, &[]).expect_err("empty archive fails");
        let second_err = get(&work_missing, &archive, &[]).expect_err("cached error returns immediately");
        assert_eq!(first_err, second_err);

        let _ = std::fs::remove_dir_all(&base);
    }
}
