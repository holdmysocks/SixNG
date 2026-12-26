//! Ped looks: the outfits of a character model, from the wardrobe data.
//!
//! A named character owns only a few drawables (`cs_ali`: head, eyes, a hair
//! placeholder, a piercing). What it wears is data:
//!
//! * One packs.rpf PSO (struct `a5ea6310`) maps joaat(model name) to the
//!   model's outfits, in order: variation id, outfit type, body scale. 2,717
//!   models are listed (characters and animals).
//! * Each model has one wardrobe meta resource (`wardrobe`) with those
//!   variations. An outfit variation lists its garments and includes other
//!   variations by id: the head set (head, eyes, teeth), the body set (the
//!   skin meshes `hand_*` = upper body and `feet_*` = lower body), brows and
//!   lashes, and a body-shape preset.
//!
//! `look` flattens that into parts per outfit. The first outfit of the list
//! is used as the default look (nothing marks a default; it is the first one
//! the game lists).
//!
//! Which drawable an item uses: the one its asset GUID names (the GUID is
//! the name id, `meta7a::asset_id`, of the item's drawable with `_full`;
//! not for heads, whose GUID names the base head template); else the name
//! the item's tags give (heads, hair, brows), else the drawable that shares
//! most of the item's textures, where ties go to the model's own fit
//! (`fr1`) and to `_full` meshes. Items found by none of these get no part.
//!
//! The model table is built once from the packs.rpf index and cached as
//! `<work>/index/ped_models.json`.
use crate::game::ArchiveInfo;
use crate::meta7a::{joaat, Meta};
use crate::resource::Resource;
use crate::scan::ArchiveIndex;
use crate::wardrobe::{Part, PartTint, Variation};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const CACHE_VERSION: u32 = 5;
const VARIATION: u32 = 0xa9d5_7751;
const LIST_ITEM: u32 = 0xa5ea_6310;

/// One model of the outfit list: its wardrobe resource and its outfits in
/// the stored order (variation id, outfit type, body scale).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRow {
    pub resource: u64,
    pub outfits: Vec<(u32, u32, f32)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Models {
    version: u32,
    /// joaat(model name) -> row
    pub by_model: BTreeMap<u32, ModelRow>,
    /// joaat(drawable name or name prefix) -> wardrobe resources with an
    /// item that names that head (tag `4bfd27dd`) or that strand-hair
    /// placeholder (tag `023e5a2f`, the name without `_full`). Many characters are listed under
    /// a model name that is not their drawable prefix (`cs_lucia_*`); their
    /// head finds their wardrobe.
    #[serde(default)]
    pub heads: BTreeMap<u32, Vec<u64>>,
    /// Character name of the ped model table (a packs PSO, record struct
    /// `eb66d086`, field `dc3dfe39`) -> the models (`Name`) that carry it.
    /// `player_story000_00` carries joaat("lucia"), `player_story000_01`
    /// joaat("jason"); for 47 of 114 `cs_` models it is the model name
    /// without `cs_`.
    #[serde(default)]
    pub aliases: BTreeMap<u32, Vec<u32>>,
    /// Name id (`meta7a::asset_id`) of a drawable of a character prefix the
    /// list does not have (`cs_roxy_jacketfur_…`) -> the wardrobe resources
    /// with an item naming it. Such a prefix can be a clothing set that
    /// another model wears (`cs_nastydimez_roxyrashad`).
    #[serde(default)]
    pub parts: BTreeMap<u64, Vec<u64>>,
}

fn build(packs: &Path, ix: &ArchiveIndex) -> Models {
    use crate::classify::Kind;
    // outfit lists, in order
    let mut lists: BTreeMap<u32, Vec<(u32, u32, f32)>> = BTreeMap::new();
    let mut aliases: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for e in ix.entries.iter().filter(|e| e.kind == Kind::Pso) {
        let Ok(b) = crate::scan::read_entry(packs, e) else { continue };
        // the ped model table: character name -> models
        const MODEL_INFO: u32 = 0xeb66_d086;
        if b.windows(4).any(|w| w == MODEL_INFO.to_le_bytes() || w == MODEL_INFO.to_be_bytes()) {
            if let Some(p) = crate::pso::parse(&b) {
                let j = p.to_json();
                let f = crate::meta7a::field_name;
                for (k, objs) in j["objects"].as_object().into_iter().flatten() {
                    if !k.ends_with("eb66d086") {
                        continue;
                    }
                    for o in objs.as_array().into_iter().flatten() {
                        if let (Some(name), Some(alias)) = (o["Name"].as_u64(), o[f(0xdc3d_fe39)].as_u64().filter(|&x| x != 0)) {
                            let v = aliases.entry(alias as u32).or_default();
                            if !v.contains(&(name as u32)) {
                                v.push(name as u32);
                            }
                        }
                    }
                }
            }
        }
        if !b.windows(4).any(|w| w == LIST_ITEM.to_le_bytes() || w == LIST_ITEM.to_be_bytes()) {
            continue;
        }
        let Some(p) = crate::pso::parse(&b) else { continue };
        let j = p.to_json();
        let f = crate::meta7a::field_name;
        for (k, objs) in j["objects"].as_object().into_iter().flatten() {
            if !k.starts_with("78262a67") {
                continue;
            }
            for o in objs.as_array().into_iter().flatten() {
                let Some(model) = o["Key"].as_u64() else { continue };
                let v: Vec<(u32, u32, f32)> = o["Item"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|it| Some((it[f(0xfc7e_aa76)].as_u64()? as u32, it[f(0xfee1_82a6)].as_u64()? as u32, it[f(0x3cba_3fe6)].as_f64().unwrap_or(0.0) as f32)))
                    .collect();
                if !v.is_empty() {
                    lists.insert(model as u32, v);
                }
            }
        }
    }
    // the drawables of character prefixes the list does not have, by name id
    let targets: HashSet<u64> = ix
        .entries
        .iter()
        .filter(|e| e.rtype.as_deref() == Some("dr"))
        .filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase()))
        .filter(|n| crate::outfit::outfit_prefix(n).is_some_and(|p| !lists.contains_key(&joaat(&p))))
        .map(|n| crate::meta7a::asset_id(&n))
        .collect();
    let parts_found: std::sync::Mutex<Vec<(u64, u64)>> = Default::default();
    // variation id -> wardrobe resources that define it (false), and head
    // drawable hash -> resources whose items name it (true)
    let found: Vec<(bool, u32, u64)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a")
        .flat_map_iter(|e| {
            let mut v = Vec::new();
            let Ok(r) = Resource::load_meta(packs, e) else { return v };
            let Some(m) = Meta::parse(&r) else { return v };
            let f = crate::meta7a::field_name;
            let k = f(0x6512_1749);
            let vars = m.objects(VARIATION);
            if !vars.is_empty() && !targets.is_empty() {
                // item names: the 64-bit name ids anywhere in the resource
                let mut hit: Vec<(u64, u64)> = r.sys.chunks_exact(8).chain(r.gfx.chunks_exact(8)).map(|c| u64::from_le_bytes(c.try_into().unwrap())).filter(|h| targets.contains(h)).map(|h| (h, e.off)).collect();
                hit.sort();
                hit.dedup();
                if !hit.is_empty() {
                    parts_found.lock().unwrap().extend(hit);
                }
            }
            for &o in &vars {
                if let Some(id) = m.scalars(VARIATION, o, &[]).get(&k).and_then(|x| x.as_u64()) {
                    v.push((false, id as u32, e.off));
                }
            }
            if !vars.is_empty() {
                for o in m.objects(0xf795_e8ba) {
                    let Some(p) = m.object(0xf795_e8ba, o, 1) else { continue };
                    for t in p[f(0x12f8_5293)].as_array().into_iter().flatten().filter(|t| matches!(t["Key"].as_u64(), Some(0x4bfd_27dd) | Some(0x023e_5a2f) | Some(0x2cd3_1b46))) {
                        v.extend(t["Item"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).map(|h| (true, h as u32, e.off)));
                    }
                }
            }
            v
        })
        .collect();
    let mut by_var: HashMap<u32, Vec<u64>> = HashMap::new();
    let mut heads: BTreeMap<u32, Vec<u64>> = BTreeMap::new();
    for (head, id, off) in found {
        if head {
            let v = heads.entry(id).or_default();
            if !v.contains(&off) {
                v.push(off);
            }
        } else {
            by_var.entry(id).or_default().push(off);
        }
    }
    let mut by_model = BTreeMap::new();
    for (model, outfits) in lists {
        // the resource that holds most of the model's variations
        let mut n: BTreeMap<u64, usize> = BTreeMap::new();
        for (v, _, _) in &outfits {
            for off in by_var.get(v).into_iter().flatten() {
                *n.entry(*off).or_insert(0) += 1;
            }
        }
        if let Some((&resource, _)) = n.iter().max_by_key(|(off, c)| (**c, std::cmp::Reverse(**off))) {
            by_model.insert(model, ModelRow { resource, outfits });
        }
    }
    let mut parts: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for (h, off) in parts_found.into_inner().unwrap() {
        parts.entry(h).or_default().push(off);
    }
    Models { version: CACHE_VERSION, by_model, heads, aliases, parts }
}

/// The model table (built from the packs.rpf index on first use, about ten
/// seconds, then cached in the work directory).
pub fn models(game_root: &Path) -> Result<&'static Models, String> {
    static T: crate::names::WorkCache<Models> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("ped_models.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<Models>(&b) {
                if t.version == CACHE_VERSION && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
        let t = build(&game_root.join("packs.rpf"), &ix);
        if t.by_model.is_empty() {
            return Err("no outfit lists found in packs.rpf".into());
        }
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
}

/// Names for the models of the outfit list. The list stores only
/// joaat(model name), so a name is known only when a candidate hashes to a
/// listed model. Candidates come from the packs.rpf index (every name and
/// every `_` prefix of one: `cs_ali_head_…` gives `cs_ali`), from the name
/// dictionary, and from the game's text tables (capitalised words and runs
/// of two or three, lower-cased and joined with `_`, behind the ped model
/// prefixes: "Phil Cassidy" gives `cs_phil_cassidy`). A text or dictionary
/// candidate counts only with a ped model prefix; with about 13 million
/// candidates against 2,713 models, around eight names are expected to be
/// chance hits.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ModelNames {
    version: u32,
    /// joaat(model name) -> name
    pub names: BTreeMap<u32, String>,
    /// Names that may be chance hash hits: an ambient-style name
    /// (`a_f_y_<word>_NN`) made from a text word, with no second model on
    /// the same word. A control run with prefixes no ped model has finds as
    /// many such single hits as the real prefixes do.
    #[serde(default)]
    pub uncertain: std::collections::BTreeSet<u32>,
    /// joaat(model name) -> the character's name as the game shows it
    /// ("Mandy"). A character table of data.rpf (a PSO, record struct
    /// `691f01d2`) gives a text label (`f249cb70`) per character name
    /// (`Name`); a model's character name is the one the ped model table
    /// gives it (`Models::aliases`), else its own name without `cs_`. The
    /// string is taken from the text table that reads most like English
    /// (which table is which language is not stored).
    #[serde(default)]
    pub display: BTreeMap<u32, String>,
}

const NAMES_VERSION: u32 = 6;

/// Minimal subset of a cached cutscene catalog needed for ped model recovery.
/// Deserialised without checking `cutscene::CATALOG_VERSION` so older cached
/// catalogs remain usable whenever their `dicts` and `files` lists are present.
#[derive(Debug, Default, Deserialize)]
struct SceneCatalog {
    #[serde(default)]
    dicts: Vec<SceneDict>,
    #[serde(default)]
    files: Vec<SceneFileSummary>,
}

#[derive(Debug, Default, Deserialize)]
struct SceneDict {
    #[serde(default)]
    clips: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SceneFileSummary {
    #[serde(default)]
    objects: Vec<SceneObjectSummary>,
}

#[derive(Debug, Default, Deserialize)]
struct SceneObjectSummary {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    model: Option<u64>,
}

/// The cached story cutscene catalog (`sixng cutscenes` or the Scenes tab
/// builds it), when there is one.
fn cutscene_catalog(work: &Path) -> Option<SceneCatalog> {
    let b = std::fs::read(catalog_path(work)).ok()?;
    serde_json::from_slice::<SceneCatalog>(&b).ok().filter(|c| !c.dicts.is_empty() || !c.files.is_empty())
}

fn catalog_path(work: &Path) -> std::path::PathBuf {
    crate::cutscene::cache_path(&work.join("index"), crate::cutscene::STORY_ARCHIVE)
}

/// The 64-bit model ids of a catalog's scene-file peds.
fn scene_peds(c: &SceneCatalog) -> HashSet<u64> {
    c.files.iter().flat_map(|f| &f.objects).filter(|o| o.kind == "ped").filter_map(|o| o.model).collect()
}

/// The words of a name for candidate model names: lower case, at least three
/// letters, digits cut off the end (`afinal_goon3` -> `afinal`, `goon`).
fn name_words(n: &str) -> impl Iterator<Item = String> + '_ {
    n.split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && w.len() <= 20 && w.bytes().all(|c| c.is_ascii_lowercase()))
}

/// Model names from the handles of cutscene clips (`arnold_rubio`,
/// `chart_bachelor2`): the handle, or the handle without its number, with or
/// without `cs_`, names a listed model (`listed(joaat)`) that has no name yet.
/// A name whose 64-bit id is also a scene file's ped model is certain; the
/// others go to `uncertain`.
fn names_from_scenes(c: &SceneCatalog, listed: impl Fn(u32) -> bool, names: &mut BTreeMap<u32, String>, uncertain: &mut std::collections::BTreeSet<u32>) {
    let peds = scene_peds(c);
    let mut handles: Vec<String> = c.dicts.iter().flat_map(|d| &d.clips).map(|cl| crate::cutscene::split_clip_name(cl).0.to_ascii_lowercase()).collect();
    handles.sort();
    handles.dedup();
    for h in &handles {
        let base = h.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('_');
        for stem in [h.as_str(), base] {
            for cand in [stem.to_string(), format!("cs_{stem}")] {
                let j = joaat(&cand);
                if !cand.contains('_') || !listed(j) || names.contains_key(&j) {
                    continue;
                }
                if !peds.contains(&crate::meta7a::asset_id(&cand)) {
                    uncertain.insert(j);
                }
                names.insert(j, cand);
            }
        }
    }
}
const CHARACTER: u32 = 0x691f_01d2;
const DISPLAY_LABEL: u32 = 0xf249_cb70;

/// A name shaped like a ped model's: `cs_…`, `ig_…`, `player_…`,
/// `a_f_y_…` / `a_f_x_…` (kind, sex, age) or an animal root.
pub fn is_model_name(n: &str) -> bool {
    let b = n.as_bytes();
    ["cs_", "csb_", "hc_", "ig_", "mp_", "player_"].iter().any(|p| n.starts_with(p))
        || (b.len() > 6 && b[1] == b'_' && b[3] == b'_' && b[5] == b'_' && b"agsu".contains(&b[0]) && b"fm".contains(&b[2]) && b"ymoxki".contains(&b[4]))
        || crate::outfit::is_animal(n)
}

#[inline]
fn joaat_step(mut h: u32, bytes: &[u8]) -> u32 {
    for &c in bytes {
        h = h.wrapping_add(c.to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h
}

#[inline]
fn joaat_finish(mut h: u32) -> u32 {
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Compact 16 KB L1-resident bloom prefilter over listed 32-bit model hashes.
struct KeySet {
    keys: HashSet<u32>,
    bloom: [u64; 2048],
}

impl KeySet {
    fn new(keys: impl IntoIterator<Item = u32>) -> Self {
        let keys: HashSet<u32> = keys.into_iter().collect();
        let mut bloom = [0u64; 2048];
        for &h in &keys {
            let idx = (h as usize) & 0x1ffff;
            bloom[idx >> 6] |= 1u64 << (idx & 63);
        }
        Self { keys, bloom }
    }

    #[inline]
    fn contains(&self, h: u32) -> bool {
        let idx = (h as usize) & 0x1ffff;
        (self.bloom[idx >> 6] & (1u64 << (idx & 63))) != 0 && self.keys.contains(&h)
    }
}

/// Extract lowercase single words, frequent adjacent 2-word glued compounds,
/// and short slot-candidate tokens from text strings (English-looking tables
/// when present, otherwise all tables).
fn extract_text_vocab<'a>(tables: &'a [crate::text::Table]) -> (HashMap<String, u32>, HashSet<String>, HashSet<String>) {
    let english: Vec<&crate::text::Table> = tables.iter().filter(|tb| tb.strings.values().filter(|s| s.contains(" the ")).count() >= 5).collect();
    let chosen: Vec<&crate::text::Table> = if english.is_empty() { tables.iter().collect() } else { english };
    let (word_counts, glued_counts, short_tokens) = chosen
        .par_iter()
        .map(|tb| {
            let mut wc: HashMap<String, u32> = HashMap::new();
            let mut gc: HashMap<String, u32> = HashMap::new();
            let mut short: HashSet<String> = HashSet::new();
            let mut tokens: Vec<String> = Vec::new();
            for raw in tb.strings.values() {
                let s = crate::text::plain(raw);
                tokens.clear();
                let mut cur = String::new();
                for ch in s.chars() {
                    if ch == '\'' {
                        continue;
                    }
                    if ch.is_ascii_alphabetic() {
                        cur.push(ch.to_ascii_lowercase());
                    } else if !cur.is_empty() {
                        if cur.len() >= 2 {
                            tokens.push(std::mem::take(&mut cur));
                        } else {
                            cur.clear();
                        }
                    }
                }
                if cur.len() >= 2 {
                    tokens.push(cur);
                }
                for w in &tokens {
                    if w.len() <= 14 {
                        short.insert(w.clone());
                    }
                    if (3..=24).contains(&w.len()) {
                        *wc.entry(w.clone()).or_insert(0) += 1;
                    }
                }
                for pair in tokens.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if (3..=14).contains(&a.len()) && (3..=14).contains(&b.len()) && (6..=26).contains(&(a.len() + b.len())) {
                        let mut g = String::with_capacity(a.len() + b.len());
                        g.push_str(a);
                        g.push_str(b);
                        *gc.entry(g).or_insert(0) += 1;
                    }
                }
            }
            (wc, gc, short)
        })
        .reduce(
            || (HashMap::new(), HashMap::new(), HashSet::new()),
            |(mut w1, mut g1, mut s1), (w2, g2, s2)| {
                for (k, v) in w2 {
                    *w1.entry(k).or_insert(0) += v;
                }
                for (k, v) in g2 {
                    *g1.entry(k).or_insert(0) += v;
                }
                s1.extend(s2);
                (w1, g1, s1)
            },
        );
    let glued: HashSet<String> = glued_counts.into_iter().filter_map(|(k, c)| (c >= 2).then_some(k)).collect();
    (word_counts, glued, short_tokens)
}

/// Parse a 6-token (`{k}_{s}_{age}_{reg}_{stem}_{nn}`) or 9-token
/// (`{k}_{s}_{age}_{reg}_{arch}_{style}_{body}_{tier}_{nn}`) structured ped
/// model name into its dynamic slot tokens.
fn parse_structured_seed(
    n: &str,
    regions: &mut HashSet<String>,
    service_stems: &mut HashSet<String>,
    ambient_arches: &mut HashSet<String>,
    styles: &mut HashSet<String>,
    bodies: &mut HashSet<String>,
    tiers: &mut HashSet<String>,
) {
    let parts: Vec<&str> = n.split('_').collect();
    if parts.len() != 6 && parts.len() != 9 {
        return;
    }
    let valid_prefix = parts[0].len() == 1
        && b"agsu".contains(&parts[0].as_bytes()[0])
        && parts[1].len() == 1
        && b"fm".contains(&parts[1].as_bytes()[0])
        && parts[2].len() == 1
        && b"ymoxki".contains(&parts[2].as_bytes()[0])
        && parts[3].len() == 2
        && parts[3].bytes().all(|c| c.is_ascii_lowercase())
        && parts.last().is_some_and(|nn| nn.len() == 2 && nn.bytes().all(|c| c.is_ascii_digit()));
    if !valid_prefix {
        return;
    }
    regions.insert(parts[3].to_string());
    if parts.len() == 6 {
        if (3..=26).contains(&parts[4].len()) && parts[4].bytes().all(|c| c.is_ascii_lowercase()) {
            service_stems.insert(parts[4].to_string());
        }
    } else if parts[4..8].iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_lowercase())) {
        ambient_arches.insert(parts[4].to_string());
        styles.insert(parts[5].to_string());
        bodies.insert(parts[6].to_string());
        tiers.insert(parts[7].to_string());
    }
}

/// Record a confirmed model name (never marking it uncertain; clears any
/// prior uncertain flag on that hash).
fn insert_confirmed(names: &mut BTreeMap<u32, String>, uncertain: &mut std::collections::BTreeSet<u32>, h: u32, name: String) {
    if !names.contains_key(&h) || uncertain.contains(&h) {
        uncertain.remove(&h);
        names.insert(h, name);
    }
}

/// Expand sequential `_00`, `_01`, ... suffixes for a base name, stopping
/// after two consecutive misses so expansion stays O(1) per family and avoids
/// false-positive tail probes.
fn expand_sequential(keys: &KeySet, base: &str, out: &mut Vec<(u32, String)>) {
    let h_base = joaat_step(0, base.as_bytes());
    let mut misses = 0u8;
    for n in 0..16u8 {
        let suf = [b'_', b'0' + (n / 10), b'0' + (n % 10)];
        let h = joaat_finish(joaat_step(h_base, &suf));
        if keys.contains(h) {
            out.push((h, format!("{base}_{n:02}")));
            misses = 0;
        } else {
            misses += 1;
            if misses >= 2 {
                break;
            }
        }
    }
}

/// Self-discovering recovery for 6-token (`s_{f,m}_{age}_{reg}_{role}_{nn}`)
/// and 9-token (`a_{f,m}_{age}_{reg}_{arch}_{style}_{body}_{tier}_{nn}`)
/// structured ped model names. All region codes, role/archetype stems, style,
/// body-size and tier tokens are discovered dynamically from the game's own
/// indexed word pools and verified by multi-hit structural confirmation (or
/// 64-bit `scene_peds` match) so expected false positives stay < 0.05.
fn recover_structured_ped_names(
    keys: &KeySet,
    peds: &HashSet<u64>,
    vocab: &[String],
    core_words: &[String],
    short_tokens: &[String],
    names: &mut BTreeMap<u32, String>,
    uncertain: &mut std::collections::BTreeSet<u32>,
) {
    let mut regions: HashSet<String> = HashSet::new();
    let mut service_stems: HashSet<String> = HashSet::new();
    let mut ambient_arches: HashSet<String> = HashSet::new();
    let mut styles: HashSet<String> = HashSet::new();
    let mut bodies: HashSet<String> = HashSet::new();
    let mut tiers: HashSet<String> = HashSet::new();

    // Stage 0: seed slot vocabularies from any already-recovered 6/9-token names.
    for n in names.values() {
        parse_structured_seed(n, &mut regions, &mut service_stems, &mut ambient_arches, &mut styles, &mut bodies, &mut tiers);
    }

    // Stage 1a: discover 2-letter region codes dynamically without needing a
    // cutscene catalog by probing `s_{f,m}_x_<cc>_<w>_00` over `core_words`.
    let all_cc: Vec<[u8; 2]> = (b'a'..=b'z').flat_map(|a| (b'a'..=b'z').map(move |b| [a, b])).collect();
    let boot_regions: Vec<String> = all_cc
        .par_iter()
        .filter_map(|&[a, b]| {
            let pf = [b's', b'_', b'f', b'_', b'x', b'_', a, b, b'_'];
            let pm = [b's', b'_', b'm', b'_', b'x', b'_', a, b, b'_'];
            let hf0 = joaat_step(0, &pf);
            let hm0 = joaat_step(0, &pm);
            let mut paired = 0usize;
            for w in core_words {
                let hf = joaat_finish(joaat_step(joaat_step(hf0, w.as_bytes()), b"_00"));
                if keys.contains(hf) {
                    let hm = joaat_finish(joaat_step(joaat_step(hm0, w.as_bytes()), b"_00"));
                    if keys.contains(hm) {
                        paired += 1;
                        if paired >= 2 {
                            return Some(String::from_utf8(vec![a, b]).unwrap());
                        }
                    }
                }
            }
            None
        })
        .collect();
    regions.extend(boot_regions);

    // Stage 1b: 6-token service role scan across full `vocab`.
    if !regions.is_empty() {
        let mut reg_list: Vec<String> = regions.iter().cloned().collect();
        reg_list.sort();
        let reg_states: Vec<(&str, u32, u32)> = reg_list
            .iter()
            .map(|r| {
                let hf = joaat_step(0, format!("s_f_x_{r}_").as_bytes());
                let hm = joaat_step(0, format!("s_m_x_{r}_").as_bytes());
                (r.as_str(), hf, hm)
            })
            .collect();
        let svc_hits: Vec<(String, Vec<(u32, String)>)> = vocab
            .par_iter()
            .filter_map(|w| {
                let wb = w.as_bytes();
                let mut confirmed = false;
                let mut exact = Vec::new();
                for &(r, hf0, hm0) in &reg_states {
                    let hf = joaat_finish(joaat_step(joaat_step(hf0, wb), b"_00"));
                    let hm = joaat_finish(joaat_step(joaat_step(hm0, wb), b"_00"));
                    let hit_f = keys.contains(hf);
                    let hit_m = keys.contains(hm);
                    if hit_f && hit_m {
                        confirmed = true;
                    } else if hit_f && !peds.is_empty() {
                        let cand = format!("s_f_x_{r}_{w}_00");
                        if peds.contains(&crate::meta7a::asset_id(&cand)) {
                            confirmed = true;
                            exact.push((hf, cand));
                        }
                    } else if hit_m && !peds.is_empty() {
                        let cand = format!("s_m_x_{r}_{w}_00");
                        if peds.contains(&crate::meta7a::asset_id(&cand)) {
                            confirmed = true;
                            exact.push((hm, cand));
                        }
                    }
                }
                confirmed.then(|| (w.clone(), exact))
            })
            .collect();
        for (w, exact) in svc_hits {
            service_stems.insert(w);
            for (h, n) in exact {
                insert_confirmed(names, uncertain, h, n);
            }
        }
        // Check all 676 two-letter region codes against confirmed service stems.
        if !service_stems.is_empty() {
            let svc_seed: Vec<String> = service_stems.iter().cloned().collect();
            let extra_svc_regs: Vec<String> = all_cc
                .par_iter()
                .filter_map(|&[a, b]| {
                    let cc = [a, b];
                    let cc_str = std::str::from_utf8(&cc).unwrap();
                    if regions.contains(cc_str) {
                        return None;
                    }
                    let hf0 = joaat_step(0, &[b's', b'_', b'f', b'_', b'x', b'_', a, b, b'_']);
                    let hm0 = joaat_step(0, &[b's', b'_', b'm', b'_', b'x', b'_', a, b, b'_']);
                    let mut hit_stems = 0usize;
                    let mut paired = false;
                    for w in &svc_seed {
                        let wb = w.as_bytes();
                        let hf = keys.contains(joaat_finish(joaat_step(joaat_step(hf0, wb), b"_00")));
                        let hm = keys.contains(joaat_finish(joaat_step(joaat_step(hm0, wb), b"_00")));
                        if hf && hm {
                            paired = true;
                        }
                        if hf || hm {
                            hit_stems += 1;
                        }
                    }
                    (paired || hit_stems >= 2).then(|| cc_str.to_string())
                })
                .collect();
            regions.extend(extra_svc_regs);
        }
    }

    // Stage 1c: expand confirmed 6-token service stems across active (k, age) pairs.
    if !service_stems.is_empty() && !regions.is_empty() {
        let mut reg_list: Vec<String> = regions.iter().cloned().collect();
        reg_list.sort();
        let mut svc_list: Vec<String> = service_stems.iter().cloned().collect();
        svc_list.sort();
        let mut ka_active: Vec<(char, char)> = vec![('s', 'x')];
        for k in "agsu".chars() {
            for age in "ymoxki".chars() {
                if (k, age) == ('s', 'x') {
                    continue;
                }
                let mut matched = 0usize;
                'stem_loop: for w in &svc_list {
                    for r in &reg_list {
                        for s in ['f', 'm'] {
                            let base = format!("{k}_{s}_{age}_{r}_{w}_00");
                            if keys.contains(joaat(&base)) {
                                matched += 1;
                                if matched >= 2 {
                                    break 'stem_loop;
                                }
                            }
                        }
                    }
                }
                if matched >= 2 {
                    ka_active.push((k, age));
                }
            }
        }
        let expanded: Vec<(u32, String)> = svc_list
            .par_iter()
            .flat_map_iter(|w| {
                let mut v = Vec::new();
                for &(k, age) in &ka_active {
                    for s in ['f', 'm'] {
                        for r in &reg_list {
                            let base = format!("{k}_{s}_{age}_{r}_{w}");
                            expand_sequential(keys, &base, &mut v);
                        }
                    }
                }
                v
            })
            .collect();
        let mut expanded = expanded;
        expanded.sort();
        for (h, n) in expanded {
            insert_confirmed(names, uncertain, h, n);
        }
    }

    if regions.is_empty() {
        return;
    }

    // Stage 2: 9-token ambient slot & archetype self-discovery.
    // Generic English fallback seeds are only used when no 9-token handles
    // were present in the cutscene catalog / existing names.
    if styles.is_empty() {
        styles.insert("mixed".to_string());
    }
    if bodies.is_empty() {
        bodies.insert("mixed".to_string());
    }
    if tiers.is_empty() {
        for t in ["low", "mid", "high"] {
            tiers.insert(t.to_string());
        }
    }

    // Helper: scan a stem list for 9-token ambient archetypes using matched
    // (f, m) pairs, matched multi-tier pairs, >= 3 distinct hits, or 64-bit
    // scene_peds confirmation (combined E[FP] < 0.001).
    let scan_ambient_arches = |stems: &[String], regs: &[String], sts: &[String], bds: &[String], tis: &[String]| -> (Vec<String>, Vec<(u32, String)>) {
        let prefixes: Vec<(usize, u8, u32)> = regs
            .iter()
            .enumerate()
            .flat_map(|(ri, r)| {
                [(0u8, format!("a_f_x_{r}_")), (1u8, format!("a_m_x_{r}_"))]
                    .into_iter()
                    .map(move |(si, p)| (ri, si, joaat_step(0, p.as_bytes())))
            })
            .collect();
        let suffixes: Vec<(usize, usize, usize, Vec<u8>)> = sts
            .iter()
            .enumerate()
            .flat_map(|(sti, st)| {
                bds.iter().enumerate().flat_map(move |(bdi, bd)| {
                    tis.iter().enumerate().map(move |(tii, ti)| (sti, bdi, tii, format!("_{st}_{bd}_{ti}_00").into_bytes()))
                })
            })
            .collect();
        let hits: Vec<(String, Vec<(u32, String)>)> = stems
            .par_iter()
            .filter_map(|w| {
                let wb = w.as_bytes();
                let mut found: Vec<(u8, usize, usize, usize, usize, u32)> = Vec::new();
                for &(ri, si, hp) in &prefixes {
                    let h1 = joaat_step(hp, wb);
                    for &(sti, bdi, tii, ref sb) in &suffixes {
                        let h = joaat_finish(joaat_step(h1, sb));
                        if keys.contains(h) {
                            found.push((si, ri, sti, bdi, tii, h));
                        }
                    }
                }
                if found.is_empty() {
                    return None;
                }
                let mut confirmed = found.len() >= 3;
                if !confirmed && found.len() >= 2 {
                    'pair: for i in 0..found.len() {
                        for j in (i + 1)..found.len() {
                            let a = found[i];
                            let b = found[j];
                            // Rule 1: same (reg, style, body, tier) hits both f and m
                            let fm_pair = a.0 != b.0 && a.1 == b.1 && a.2 == b.2 && a.3 == b.3 && a.4 == b.4;
                            // Rule 2: same (sex, reg, style, body) hits two distinct tiers
                            let tier_pair = a.0 == b.0 && a.1 == b.1 && a.2 == b.2 && a.3 == b.3 && a.4 != b.4;
                            if fm_pair || tier_pair {
                                confirmed = true;
                                break 'pair;
                            }
                        }
                    }
                }
                let mut exact = Vec::new();
                if !confirmed && !peds.is_empty() {
                    for &(si, ri, sti, bdi, tii, h) in &found {
                        let sex = if si == 0 { 'f' } else { 'm' };
                        let cand = format!("a_{sex}_x_{}_{w}_{}_{}_{}_00", regs[ri], sts[sti], bds[bdi], tis[tii]);
                        if peds.contains(&crate::meta7a::asset_id(&cand)) {
                            confirmed = true;
                            exact.push((h, cand));
                        }
                    }
                }
                confirmed.then(|| (w.clone(), exact))
            })
            .collect();
        let mut arches = Vec::with_capacity(hits.len());
        let mut exact_all = Vec::new();
        for (w, ex) in hits {
            arches.push(w);
            exact_all.extend(ex);
        }
        (arches, exact_all)
    };

    // Stage 2a: seed archetypes from `core_words` using initial slot seeds.
    let mut reg_list: Vec<String> = regions.iter().cloned().collect();
    reg_list.sort();
    let mut style_list: Vec<String> = styles.iter().cloned().collect();
    style_list.sort();
    let mut body_list: Vec<String> = bodies.iter().cloned().collect();
    body_list.sort();
    let mut tier_list: Vec<String> = tiers.iter().cloned().collect();
    tier_list.sort();

    let (seed_arches, seed_exact) = scan_ambient_arches(core_words, &reg_list, &style_list, &body_list, &tier_list);
    ambient_arches.extend(seed_arches);
    for (h, n) in seed_exact {
        insert_confirmed(names, uncertain, h, n);
    }

    if ambient_arches.is_empty() {
        return;
    }

    // Stage 2b-2c: fixed-point slot and archetype discovery (up to 3 rounds).
    // Discovering new styles/bodies/regions/tiers unlocks additional archetypes,
    // which in turn can unlock remaining regional/style/body/tier tokens.
    let slot_confirmed = |found: &[(usize, u8, usize, usize)], pair_budget: usize| -> bool {
        // tuple: (arch_idx, sex 0/1, group_key_excluding_sex_and_tier, tier_idx)
        if found.len() < 2 {
            return false;
        }
        let mut fm_pairs = 0usize;
        let mut tier_pairs = 0usize;
        let mut arches: HashSet<usize> = HashSet::new();
        for &(ai, _, _, _) in found {
            arches.insert(ai);
        }
        for i in 0..found.len() {
            for j in (i + 1)..found.len() {
                let a = found[i];
                let b = found[j];
                if a.0 == b.0 && a.2 == b.2 {
                    if a.1 != b.1 && a.3 == b.3 {
                        fm_pairs += 1;
                    } else if a.1 == b.1 && a.3 != b.3 {
                        tier_pairs += 1;
                    }
                }
            }
        }
        if pair_budget <= 500 {
            fm_pairs >= 1 || tier_pairs >= 1 || (arches.len() >= 2 && found.len() >= 2)
        } else {
            fm_pairs >= 2 || tier_pairs >= 2 || found.len() >= 3 || (arches.len() >= 2 && (fm_pairs >= 1 || tier_pairs >= 1))
        }
    };

    for _round in 0..3 {
        let prev_counts = (regions.len(), styles.len(), bodies.len(), tiers.len(), ambient_arches.len());
        let mut arch_seed: Vec<String> = ambient_arches.iter().cloned().collect();
        arch_seed.sort();

        // Regions (slot 3): all 676 two-letter codes across confirmed archetypes.
        let mut reg_suffixes: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        for (sti, st) in style_list.iter().enumerate() {
            for (bdi, bd) in body_list.iter().enumerate() {
                let grp = sti * body_list.len() + bdi;
                for (tii, ti) in tier_list.iter().enumerate() {
                    reg_suffixes.push((grp, tii, format!("_{st}_{bd}_{ti}_00").into_bytes()));
                }
            }
        }
        let reg_pair_budget = arch_seed.len() * reg_suffixes.len();
        let extra_regions: Vec<String> = all_cc
            .par_iter()
            .filter_map(|&[a, b]| {
                let cc = [a, b];
                let cc_str = std::str::from_utf8(&cc).unwrap();
                if regions.contains(cc_str) {
                    return None;
                }
                let mut found: Vec<(usize, u8, usize, usize)> = Vec::new();
                for (ai, arch) in arch_seed.iter().enumerate() {
                    for (si, s) in [b'f', b'm'].into_iter().enumerate() {
                        let pre = [b'a', b'_', s, b'_', b'x', b'_', a, b, b'_'];
                        let h1 = joaat_step(joaat_step(0, &pre), arch.as_bytes());
                        for (grp, tii, sb) in &reg_suffixes {
                            if keys.contains(joaat_finish(joaat_step(h1, sb))) {
                                found.push((ai, si as u8, *grp, *tii));
                            }
                        }
                    }
                }
                slot_confirmed(&found, reg_pair_budget.min(500)).then(|| cc_str.to_string())
            })
            .collect();
        regions.extend(extra_regions);
        reg_list = regions.iter().cloned().collect();
        reg_list.sort();

        // Styles (slot 5): probe `short_tokens` across confirmed archetypes.
        let mut style_pre: Vec<(usize, u8, usize, u32)> = Vec::new();
        for (ai, arch) in arch_seed.iter().enumerate() {
            for (ri, r) in reg_list.iter().enumerate() {
                for (si, s) in ['f', 'm'].into_iter().enumerate() {
                    style_pre.push((ai, si as u8, ri, joaat_step(0, format!("a_{s}_x_{r}_{arch}_").as_bytes())));
                }
            }
        }
        let mut style_suf: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        for (bdi, bd) in body_list.iter().enumerate() {
            for (tii, ti) in tier_list.iter().enumerate() {
                style_suf.push((bdi, tii, format!("_{bd}_{ti}_00").into_bytes()));
            }
        }
        let style_pair_budget = (style_pre.len() / 2) * style_suf.len();
        let bd_len = body_list.len().max(1);
        let extra_styles: Vec<String> = short_tokens
            .par_iter()
            .filter(|tok| !styles.contains(tok.as_str()))
            .filter_map(|tok| {
                let tb = tok.as_bytes();
                let mut found: Vec<(usize, u8, usize, usize)> = Vec::new();
                for &(ai, si, ri, hp) in &style_pre {
                    let h1 = joaat_step(hp, tb);
                    for (bdi, tii, sb) in &style_suf {
                        if keys.contains(joaat_finish(joaat_step(h1, sb))) {
                            found.push((ai, si, ri * bd_len + bdi, *tii));
                        }
                    }
                }
                slot_confirmed(&found, style_pair_budget).then(|| tok.clone())
            })
            .collect();
        styles.extend(extra_styles);
        style_list = styles.iter().cloned().collect();
        style_list.sort();

        // Body sizes (slot 6): probe `short_tokens` across confirmed archetypes and discovered styles.
        let st_len = style_list.len().max(1);
        let mut body_pre: Vec<(usize, u8, usize, u32)> = Vec::new();
        for (ai, arch) in arch_seed.iter().enumerate() {
            for (ri, r) in reg_list.iter().enumerate() {
                for (sti, st) in style_list.iter().enumerate() {
                    let grp = ri * st_len + sti;
                    for (si, s) in ['f', 'm'].into_iter().enumerate() {
                        body_pre.push((ai, si as u8, grp, joaat_step(0, format!("a_{s}_x_{r}_{arch}_{st}_").as_bytes())));
                    }
                }
            }
        }
        let body_suf: Vec<(usize, Vec<u8>)> = tier_list.iter().enumerate().map(|(tii, ti)| (tii, format!("_{ti}_00").into_bytes())).collect();
        let body_pair_budget = (body_pre.len() / 2) * body_suf.len();
        let extra_bodies: Vec<String> = short_tokens
            .par_iter()
            .filter(|tok| !bodies.contains(tok.as_str()))
            .filter_map(|tok| {
                let tb = tok.as_bytes();
                let mut found: Vec<(usize, u8, usize, usize)> = Vec::new();
                for &(ai, si, grp, hp) in &body_pre {
                    let h1 = joaat_step(hp, tb);
                    for (tii, sb) in &body_suf {
                        if keys.contains(joaat_finish(joaat_step(h1, sb))) {
                            found.push((ai, si, grp, *tii));
                        }
                    }
                }
                slot_confirmed(&found, body_pair_budget).then(|| tok.clone())
            })
            .collect();
        bodies.extend(extra_bodies);
        body_list = bodies.iter().cloned().collect();
        body_list.sort();

        // Tiers (slot 7): probe `short_tokens` across confirmed archetypes and discovered (styles, bodies).
        let bd_len2 = body_list.len().max(1);
        let mut tier_pre: Vec<(usize, u8, usize, u32)> = Vec::new();
        for (ai, arch) in arch_seed.iter().enumerate() {
            for (ri, r) in reg_list.iter().enumerate() {
                for (sti, st) in style_list.iter().enumerate() {
                    for (bdi, bd) in body_list.iter().enumerate() {
                        let grp = (ri * st_len + sti) * bd_len2 + bdi;
                        for (si, s) in ['f', 'm'].into_iter().enumerate() {
                            tier_pre.push((ai, si as u8, grp, joaat_step(0, format!("a_{s}_x_{r}_{arch}_{st}_{bd}_").as_bytes())));
                        }
                    }
                }
            }
        }
        let tier_pair_budget = tier_pre.len() / 2;
        let extra_tiers: Vec<String> = short_tokens
            .par_iter()
            .filter(|tok| !tiers.contains(tok.as_str()))
            .filter_map(|tok| {
                let mut sb = Vec::with_capacity(tok.len() + 3);
                sb.extend_from_slice(tok.as_bytes());
                sb.extend_from_slice(b"_00");
                let mut found: Vec<(usize, u8, usize, usize)> = Vec::new();
                for &(ai, si, grp, hp) in &tier_pre {
                    if keys.contains(joaat_finish(joaat_step(hp, &sb))) {
                        found.push((ai, si, grp, 0));
                    }
                }
                slot_confirmed(&found, tier_pair_budget).then(|| tok.clone())
            })
            .collect();
        tiers.extend(extra_tiers);
        tier_list = tiers.iter().cloned().collect();
        tier_list.sort();

        // Full archetype scan across full `vocab` with all discovered slots.
        let (full_arches, full_exact) = scan_ambient_arches(vocab, &reg_list, &style_list, &body_list, &tier_list);
        ambient_arches.extend(full_arches);
        for (h, n) in full_exact {
            insert_confirmed(names, uncertain, h, n);
        }

        if (regions.len(), styles.len(), bodies.len(), tiers.len(), ambient_arches.len()) == prev_counts {
            break;
        }
    }

    // Stage 3: discover active (k, age) pairs for 9-token models and expand
    // all confirmed archetypes with sequential numbering.
    let mut arch_list: Vec<String> = ambient_arches.iter().cloned().collect();
    arch_list.sort();
    let mut exp_suffixes: Vec<String> = Vec::new();
    for st in &style_list {
        for bd in &body_list {
            for ti in &tier_list {
                exp_suffixes.push(format!("_{st}_{bd}_{ti}"));
            }
        }
    }
    let mut ka_active: Vec<(char, char)> = vec![('a', 'x')];
    for k in "agsu".chars() {
        for age in "ymoxki".chars() {
            if (k, age) == ('a', 'x') {
                continue;
            }
            let mut matched_arches = 0usize;
            'ka_arch: for arch in &arch_list {
                let mut hit = false;
                'ka_one: for r in &reg_list {
                    for s in ['f', 'm'] {
                        let hp = joaat_step(0, format!("{k}_{s}_{age}_{r}_{arch}").as_bytes());
                        for suf in &exp_suffixes {
                            let h = joaat_finish(joaat_step(joaat_step(hp, suf.as_bytes()), b"_00"));
                            if keys.contains(h) {
                                hit = true;
                                break 'ka_one;
                            }
                        }
                    }
                }
                if hit {
                    matched_arches += 1;
                    if matched_arches >= 2 {
                        break 'ka_arch;
                    }
                }
            }
            if matched_arches >= 2 {
                ka_active.push((k, age));
            }
        }
    }

    let mut expanded: Vec<(u32, String)> = arch_list
        .par_iter()
        .flat_map_iter(|arch| {
            let mut v = Vec::new();
            for &(k, age) in &ka_active {
                for s in ['f', 'm'] {
                    for r in &reg_list {
                        let head = format!("{k}_{s}_{age}_{r}_{arch}");
                        let h_head = joaat_step(0, head.as_bytes());
                        for suf in &exp_suffixes {
                            // Fast check `_00` and `_01` before allocating `base`
                            let h_suf = joaat_step(h_head, suf.as_bytes());
                            let h0 = joaat_finish(joaat_step(h_suf, b"_00"));
                            let h1 = joaat_finish(joaat_step(h_suf, b"_01"));
                            if keys.contains(h0) || keys.contains(h1) {
                                let base = format!("{head}{suf}");
                                expand_sequential(keys, &base, &mut v);
                            }
                        }
                    }
                }
            }
            v
        })
        .collect();
    expanded.sort();
    for (h, n) in expanded {
        insert_confirmed(names, uncertain, h, n);
    }
}

/// Name stems a line of text may hold: its capitalised words and runs of
/// two or three of them, lower-cased and joined with `_` ("Phil Cassidy" ->
/// `phil`, `cassidy`, `phil_cassidy`).
pub fn text_name_stems(s: &str, out: &mut HashSet<String>) {
    let mut run: Vec<String> = Vec::new();
    let mut flush = |run: &mut Vec<String>| {
        for i in 0..run.len() {
            for k in 1..=3.min(run.len() - i) {
                out.insert(run[i..i + k].join("_"));
            }
        }
        run.clear();
    };
    for piece in s.split(' ') {
        let w: String = piece.chars().filter(|c| *c != '\'').collect();
        let core = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let ok = core.len() > 1 && core.len() < 24 && core.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && core.chars().all(|c| c.is_ascii_alphanumeric());
        if ok {
            run.push(core.to_ascii_lowercase());
        }
        // punctuation after the word, or a word that is no name, ends the run
        if !ok || w.ends_with(|c: char| !c.is_ascii_alphanumeric()) {
            flush(&mut run);
        }
    }
    flush(&mut run);
}

fn build_names(game_root: &Path, work: &Path, t: &Models, ix: &ArchiveIndex) -> ModelNames {
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    let keys = &t.by_model;
    // names and name prefixes of the index
    let mut seen: HashSet<&str> = HashSet::new();
    let mut words: HashSet<String> = HashSet::new();
    let mut short_set: HashSet<String> = HashSet::new();
    for e in &ix.entries {
        let Some(n) = e.name.as_deref() else { continue };
        if !seen.insert(n) {
            continue;
        }
        let n = n.to_ascii_lowercase();
        let cuts = n.match_indices('_').map(|(i, _)| i).skip(1).chain(std::iter::once(n.len()));
        // single words of the names, for the ambient forms below
        for w in n.split('_').filter(|w| w.bytes().all(|c| c.is_ascii_alphabetic())) {
            if (2..=14).contains(&w.len()) && !short_set.contains(w) {
                short_set.insert(w.to_string());
            }
            if w.len() >= 3 && !words.contains(w) {
                words.insert(w.to_string());
            }
        }
        for c in cuts {
            let p = &n[..c];
            // `hc_cs_x` and `hc_x` parts belong to the models `cs_x` and `x`
            for cand in [Some(p), p.strip_prefix("hc_"), p.strip_prefix("hc_cs_")].into_iter().flatten() {
                for cand in [cand.to_string(), format!("cs_{cand}")] {
                    let h = joaat(&cand);
                    if keys.contains_key(&h) && cand.contains('_') {
                        names.entry(h).or_insert(cand);
                    }
                }
            }
        }
    }
    let mut uncertain = std::collections::BTreeSet::new();
    // the 64-bit model ids of the scene files' peds, and the words of the
    // scenes' clip handles (`afinal_goon3` -> `afinal`, `goon`)
    let mut peds: HashSet<u64> = HashSet::new();
    let mut more_words: HashSet<String> = HashSet::new();
    if let Some(c) = cutscene_catalog(work) {
        names_from_scenes(&c, |h| keys.contains_key(&h), &mut names, &mut uncertain);
        peds = scene_peds(&c);
        for d in &c.dicts {
            for cl in &d.clips {
                more_words.extend(name_words(crate::cutscene::split_clip_name(cl).0));
            }
        }
    }
    // the words of the name dictionary's names
    if let Ok(d) = std::fs::read(crate::names::dict_path(work)).map_err(|_| ()).and_then(|b| serde_json::from_slice::<crate::names::Dict>(&b).map_err(|_| ())) {
        for (n, _) in d.names.values().flatten() {
            more_words.extend(name_words(n));
        }
    }
    for w in &more_words {
        if (2..=14).contains(&w.len()) {
            short_set.insert(w.clone());
        }
    }
    more_words.retain(|w| !words.contains(w));
    // the name dictionary
    for &h in keys.keys() {
        if !names.contains_key(&h) {
            if let Some((n, _)) = crate::names::all(h).into_iter().find(|(n, _)| is_model_name(&n.to_ascii_lowercase())) {
                names.insert(h, n.to_ascii_lowercase());
            }
        }
    }
    // Ambient forms (`g_m_m_<word>_NN`) and numbered story models
    // (`cs_<word>_NN`): a hit counts when the same word also hits behind
    // another prefix (`g_f_m_` beside `g_m_m_`), which chance does not
    // produce. Several numbers behind one prefix prove nothing: models come
    // in numbered families, and one chance match of the hash state before
    // the number hits the whole family. A single hit from a text word is
    // kept, with the narrow number range only, and marked uncertain.
    let mut ambient: Vec<String> = Vec::new();
    for k in "agsu".chars() {
        for s in "fm".chars() {
            for age in "ymo".chars() {
                ambient.push(format!("{k}_{s}_{age}_"));
            }
        }
    }
    let numbered: Vec<String> = (0..10).map(|n| format!("_{n:02}")).collect();
    let mut display: BTreeMap<u32, String> = BTreeMap::new();
    let mut grouped = |stems: &HashSet<String>, names: &mut BTreeMap<u32, String>, with_cs: bool, keep_single: bool| {
        let found: Vec<(String, u32, String, bool)> = stems
            .par_iter()
            .flat_map_iter(|stem| {
                let mut v = Vec::new();
                for p in ambient.iter().map(String::as_str).chain(with_cs.then_some("cs_")) {
                    for suffix in std::iter::once("").chain(numbered.iter().map(String::as_str)) {
                        // `cs_<word>` alone is covered by the other sources
                        if p == "cs_" && suffix.is_empty() {
                            continue;
                        }
                        let cand = format!("{p}{stem}{suffix}");
                        let h = joaat(&cand);
                        if keys.contains_key(&h) {
                            v.push((stem.clone(), h, cand, matches!(suffix, "" | "_00" | "_01" | "_02")));
                        }
                    }
                }
                v
            })
            .collect();
        let mut per_stem: HashMap<&str, HashSet<&str>> = HashMap::new();
        for (stem, _, n, _) in &found {
            per_stem.entry(stem.as_str()).or_default().insert(n.find(stem.as_str()).map_or("", |i| &n[..i]));
        }
        let mut count: HashMap<&str, usize> = HashMap::new();
        for (stem, _, _, _) in &found {
            *count.entry(stem.as_str()).or_insert(0) += 1;
        }
        let mut found: Vec<&(String, u32, String, bool)> = found.iter().collect();
        found.sort();
        for (stem, h, n, narrow) in found {
            // the few index words make a chance family hit unlikely (about 0.05 expected)
            let several = per_stem[stem.as_str()].len() > 1 || (with_cs && count[stem.as_str()] > 1);
            if names.contains_key(h) || !(several || keep_single && *narrow) {
                continue;
            }
            names.insert(*h, n.clone());
            if !several {
                uncertain.insert(*h);
            }
        }
    };
    grouped(&words, &mut names, true, false);
    grouped(&more_words, &mut names, true, false);
    let mut text_word_counts: HashMap<String, u32> = HashMap::new();
    let mut text_glued: HashSet<String> = HashSet::new();
    // the text tables of data.rpf, when it is indexed
    let ixp = crate::scan::index_path(&work.join("index"), "data.rpf");
    if let Ok(dix) = crate::scan::load_index(&ixp) {
        let path = game_root.join("data.rpf");
        let a = ArchiveInfo { id: "data.rpf".into(), size: std::fs::metadata(&path).map_or(0, |m| m.len()), container: "rpf9".into(), path };
        if let Ok((tables, _)) = crate::text::read_all(&a, &dix.entries, &[], crate::export::no_progress()) {
            let (wc, gc, es) = extract_text_vocab(&tables);
            text_word_counts = wc;
            text_glued = gc;
            short_set.extend(es);
            let stems: HashSet<String> = tables
                .par_iter()
                .map(|t| {
                    let mut s = HashSet::new();
                    t.strings.values().for_each(|x| text_name_stems(&crate::text::plain(x), &mut s));
                    s
                })
                .reduce(HashSet::new, |mut a, b| {
                    a.extend(b);
                    a
                });
            let prefixes: Vec<String> = ["cs_", "hc_cs_", "hc_", "ig_", "csb_"].iter().map(|s| s.to_string()).collect();
            grouped(&stems, &mut names, false, true);
            let found: Vec<(u32, String)> = stems
                .par_iter()
                .flat_map_iter(|stem| {
                    let mut v = Vec::new();
                    for p in &prefixes {
                        for suffix in ["", "_00", "_01", "_02"] {
                            let cand = format!("{p}{stem}{suffix}");
                            let h = joaat(&cand);
                            if keys.contains_key(&h) {
                                v.push((h, cand));
                            }
                        }
                    }
                    v
                })
                .collect();
            let mut found = found;
            found.sort();
            for (h, n) in found {
                names.entry(h).or_insert(n);
            }
            // display names: character name -> label, label -> text
            let f = crate::meta7a::field_name;
            let labels: HashMap<u32, u32> = dix
                .entries
                .par_iter()
                .filter(|e| e.kind == crate::classify::Kind::Pso && e.usize >= 1 << 16)
                .flat_map_iter(|e| {
                    let mut v = Vec::new();
                    let Some(p) = crate::scan::read_entry(&a.path, e).ok().and_then(|b| crate::pso::parse(&b)) else { return v };
                    let m = p.meta();
                    for o in m.objects(CHARACTER) {
                        let Some(r) = m.object(CHARACTER, o, 1) else { continue };
                        if let (Some(name), Some(label)) = (r["Name"].as_u64(), r[f(DISPLAY_LABEL)].as_u64().filter(|l| *l != 0)) {
                            v.push((name as u32, label as u32));
                        }
                    }
                    v
                })
                .collect();
            let wanted: HashSet<u32> = labels.values().copied().collect();
            // per label the string of the most English-looking table that has it
            let mut text: HashMap<u32, (usize, String)> = HashMap::new();
            for tb in &tables {
                if !tb.strings.keys().any(|h| wanted.contains(h)) {
                    continue;
                }
                let score = tb.strings.values().filter(|s| s.contains(" the ")).count() + 1;
                for (h, s) in tb.strings.iter().filter(|(h, _)| wanted.contains(h)) {
                    let s = crate::text::plain(s);
                    if !s.is_empty() && text.get(h).is_none_or(|x| x.0 < score) {
                        text.insert(*h, (score, s));
                    }
                }
            }
            let shown = |character: u32| labels.get(&character).and_then(|l| text.get(l)).map(|x| x.1.clone());
            for (character, models) in &t.aliases {
                if let Some(s) = shown(*character) {
                    for m in models.iter().filter(|m| keys.contains_key(m)) {
                        display.entry(*m).or_insert_with(|| s.clone());
                    }
                }
            }
            for &m in keys.keys() {
                let own = names.get(&m).and_then(|n| n.strip_prefix("cs_")).map(joaat);
                if let Some(s) = own.and_then(&shown).or_else(|| shown(m)) {
                    display.entry(m).or_insert(s);
                }
            }
        }
    }
    // Structured 6-token service (`s_{f,m}_{age}_{reg}_{role}_{nn}`) and
    // 9-token ambient (`a_{f,m}_{age}_{reg}_{arch}_{style}_{body}_{tier}_{nn}`)
    // model names discovered dynamically from the indexed word pools.
    let key_set = KeySet::new(keys.keys().copied());
    let mut core_set: HashSet<String> = words.iter().chain(more_words.iter()).cloned().collect();
    for (w, &c) in &text_word_counts {
        if c >= 5 {
            core_set.insert(w.clone());
        }
    }
    let mut vocab_set: HashSet<String> = words.iter().chain(more_words.iter()).cloned().collect();
    vocab_set.extend(text_word_counts.into_keys());
    vocab_set.extend(text_glued);
    let mut core_words: Vec<String> = core_set.into_iter().collect();
    core_words.sort();
    let mut full_vocab: Vec<String> = vocab_set.into_iter().collect();
    full_vocab.sort();
    let mut short_tokens: Vec<String> = short_set.into_iter().collect();
    short_tokens.sort();
    recover_structured_ped_names(&key_set, &peds, &full_vocab, &core_words, &short_tokens, &mut names, &mut uncertain);
    // A candidate whose 64-bit id is also a scene file's ped model is that
    // model, whatever its form (`cs_felixtheten`, `g_m_m_cashcity_00`).
    if !peds.is_empty() {
        let mut prefixes: Vec<String> = Vec::new();
        for k in "agsu".chars() {
            for s in "fm".chars() {
                for age in "ymoxki".chars() {
                    prefixes.push(format!("{k}_{s}_{age}_"));
                }
            }
        }
        prefixes.extend(["cs_", "csb_", "ig_", "hc_cs_", "hc_"].map(String::from));
        let prefix_states: Vec<(&str, u32)> = prefixes.iter().map(|p| (p.as_str(), joaat_step(0, p.as_bytes()))).collect();
        let suffixes: Vec<String> = std::iter::once(String::new()).chain((0..13).map(|n| format!("_{n:02}"))).collect();
        let found: Vec<(u32, String)> = words
            .par_iter()
            .chain(more_words.par_iter())
            .flat_map_iter(|stem| {
                let sb = stem.as_bytes();
                let mut v = Vec::new();
                for &(p, hp) in &prefix_states {
                    let h1 = joaat_step(hp, sb);
                    for x in &suffixes {
                        let h = joaat_finish(joaat_step(h1, x.as_bytes()));
                        if key_set.contains(h) {
                            let cand = format!("{p}{stem}{x}");
                            if peds.contains(&crate::meta7a::asset_id(&cand)) {
                                v.push((h, cand));
                            }
                        }
                    }
                }
                v
            })
            .collect();
        for (h, n) in found {
            insert_confirmed(&mut names, &mut uncertain, h, n);
        }
    }
    uncertain.retain(|h| names.contains_key(h));
    ModelNames { version: NAMES_VERSION, names, uncertain, display }
}

/// The model name table (built on first use, about twenty seconds when
/// data.rpf is indexed, then cached as `<work>/index/ped_model_names.json`).
pub fn model_names(game_root: &Path) -> Result<&'static ModelNames, String> {
    static T: crate::names::WorkCache<ModelNames> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let t = models(game_root)?;
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("ped_model_names.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let dxp = crate::scan::index_path(&work.join("index"), "data.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(n) = serde_json::from_slice::<ModelNames>(&b) {
                if n.version == NAMES_VERSION && stamp(&cache) >= stamp(&ixp) && stamp(&cache) >= stamp(&dxp) && stamp(&cache) >= stamp(&catalog_path(&work)) {
                    return Ok(n);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
        let n = build_names(game_root, &work, t, &ix);
        if let Ok(b) = serde_json::to_vec(&n) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(n)
    })
}

/// One model of the outfit list, for listing.
#[derive(Clone, Debug, Serialize)]
pub struct ListedModel {
    /// The model's name, or `ped_0x<hash>` when no name is known; `look`
    /// and `outfit:` take either.
    pub name: String,
    pub hash: String,
    pub named: bool,
    /// The character's name as the game shows it, where the data gives one.
    pub display: Option<String>,
    /// The name may be a chance hash hit (`ModelNames::uncertain`).
    pub uncertain: bool,
    pub outfits: usize,
}

/// Every model of the outfit list, named where a name is known, sorted by
/// name (the unnamed ones last).
pub fn listed_models(game_root: &Path) -> Result<Vec<ListedModel>, String> {
    let t = models(game_root)?;
    let n = model_names(game_root)?;
    let mut v: Vec<ListedModel> = t
        .by_model
        .iter()
        .map(|(h, row)| {
            let name = n.names.get(h);
            ListedModel { name: name.cloned().unwrap_or_else(|| format!("ped_0x{h:08x}")), hash: format!("{h:08x}"), named: name.is_some(), display: n.display.get(h).cloned(), uncertain: n.uncertain.contains(h), outfits: row.outfits.len() }
        })
        .collect();
    v.sort_by(|a, b| (!a.named, &a.name).cmp(&(!b.named, &b.name)));
    Ok(v)
}

/// The model hash a name stands for: `ped_0x<hash>` / `0x<hash>` as
/// written, else joaat of the name.
pub fn model_hash(model: &str) -> u32 {
    let m = model.strip_prefix("ped_").unwrap_or(model);
    m.strip_prefix("0x").filter(|x| x.len() <= 8).and_then(|x| u32::from_str_radix(x, 16).ok()).unwrap_or_else(|| joaat(model))
}

/// One ped model (named character or unnamed `ped_0x<hash>`) that uses a
/// clothing drawable, texture, or strand hair groom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PedUser {
    /// Model name (e.g. `cs_ali`) or `ped_0x<hash>` when unnamed.
    pub name: String,
    /// 8-digit lowercase hex joaat hash of the ped model.
    pub hash: String,
    /// True when `name` is a known model name (false for `ped_0x<hash>`).
    pub named: bool,
    /// Character display name as the game shows it, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// Wardrobe resource offset (`packs.rpf`) that owns the model.
    pub resource: u64,
}

const PED_USAGE_VERSION: u32 = 1;

/// Reverse lookup index mapping every 64-bit drawable / wardrobe-item asset ID
/// (`meta7a::asset_id`) found in a wardrobe `0x7a` resource to the sorted
/// wardrobe resource offsets (`packs.rpf`) that reference it. Built once from
/// `packs.rpf` (~2 seconds) and cached as `<work>/index/ped_usage.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct PedUsageIndex {
    version: u32,
    /// 64-bit asset_id / GUID -> sorted wardrobe resource offsets (`packs.rpf`)
    by_asset_id: HashMap<u64, Vec<u64>>,
    /// lowercase drawable name -> sorted extra GUIDs from `asset_drawables_v2.json`
    /// whose items resolved to that drawable when GUID != `asset_id(drawable)`.
    #[serde(default)]
    drawable_guids: HashMap<String, Vec<u64>>,
}

struct ReverseState {
    /// wardrobe resource offset -> sorted ped model hashes (`Models::by_model`)
    by_resource: HashMap<u64, Vec<u32>>,
    usage: PedUsageIndex,
    /// groom offset (densest, LOD chain, or shared) -> `(asset_guid, placeholder_lower)`
    groom_to_assets: HashMap<u64, Vec<(u64, String)>>,
}

fn normalize_drawable_query(name: &str) -> String {
    let s = name.trim();
    let s = s.rsplit_once('#').map_or(s, |(_, tail)| tail);
    let s = s.rsplit_once('/').map_or(s, |(_, tail)| tail);
    let s = s.rsplit_once('\\').map_or(s, |(_, tail)| tail);
    let mut low = s.to_ascii_lowercase();
    if let Some(stripped) = low.strip_suffix(".dr") {
        low = stripped.to_string();
    }
    low
}

fn build_ped_usage(packs: &Path, ix: &ArchiveIndex, work: &Path, owned_resources: &HashSet<u64>) -> PedUsageIndex {
    let mut targets: HashSet<u64> = HashSet::new();
    for e in &ix.entries {
        if e.rtype.as_deref() != Some("dr") {
            continue;
        }
        let Some(n) = e.name.as_deref() else { continue };
        let low = n.to_ascii_lowercase();
        targets.insert(crate::meta7a::asset_id(&low));
    }
    let mut drawable_guids: HashMap<String, Vec<u64>> = HashMap::new();
    let ad_path = work.join("index").join("asset_drawables_v2.json");
    if let Ok(b) = std::fs::read(&ad_path) {
        if let Ok(ad) = serde_json::from_slice::<AssetDrawables>(&b) {
            // Only index unambiguous 1:1 GUID -> drawable entries. Multi-drawable
            // GUIDs (such as shared body/head slot GUIDs spanning hundreds of
            // heads) would attribute every ped in that slot to a single drawable.
            for (guid_hex, list) in &ad.by_guid {
                if list.len() != 1 {
                    continue;
                }
                let Ok(guid) = u64::from_str_radix(guid_hex, 16) else { continue };
                if guid == 0 {
                    continue;
                }
                targets.insert(guid);
                let low = list[0].0.to_ascii_lowercase();
                if crate::meta7a::asset_id(&low) != guid {
                    let v = drawable_guids.entry(low).or_default();
                    if !v.contains(&guid) {
                        v.push(guid);
                    }
                }
            }
        }
    }
    for v in drawable_guids.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    let hl_path = work.join("index").join("hair_links.json");
    if let Ok(b) = std::fs::read(&hl_path) {
        if let Ok(hl) = serde_json::from_slice::<crate::hairlink::HairLinks>(&b) {
            for guid_hex in hl.links.keys() {
                if let Some(g) = u64::from_str_radix(guid_hex, 16).ok().filter(|&x| x != 0) {
                    targets.insert(g);
                }
            }
        }
    }

    let pairs: Vec<(u64, u64)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a" && (owned_resources.is_empty() || owned_resources.contains(&e.off)))
        .flat_map_iter(|e| {
            let mut hit = Vec::new();
            let Ok(r) = Resource::load_meta(packs, e) else { return hit };
            let Some(m) = Meta::parse(&r) else { return hit };
            if m.objects(VARIATION).is_empty() {
                return hit;
            }
            for c in r.sys.chunks_exact(8).chain(r.gfx.chunks_exact(8)) {
                let h = u64::from_le_bytes(c.try_into().unwrap());
                if targets.contains(&h) {
                    hit.push((h, e.off));
                }
            }
            hit.sort_unstable();
            hit.dedup();
            hit
        })
        .collect();

    let mut by_asset_id: HashMap<u64, Vec<u64>> = HashMap::new();
    for (h, off) in pairs {
        by_asset_id.entry(h).or_default().push(off);
    }
    for v in by_asset_id.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    PedUsageIndex { version: PED_USAGE_VERSION, by_asset_id, drawable_guids }
}

fn load_groom_asset_map(work: &Path) -> HashMap<u64, Vec<(u64, String)>> {
    let mut map: HashMap<u64, Vec<(u64, String)>> = HashMap::new();
    let hl_path = work.join("index").join("hair_links.json");
    let Ok(b) = std::fs::read(&hl_path) else { return map };
    let Ok(hl) = serde_json::from_slice::<crate::hairlink::HairLinks>(&b) else { return map };
    for (guid_hex, links) in &hl.links {
        let guid = u64::from_str_radix(guid_hex, 16).unwrap_or(0);
        for link in links {
            let ph = link.placeholder.to_ascii_lowercase();
            let mut offs: Vec<u64> = Vec::new();
            offs.extend(&link.grooms);
            for ch in &link.chains {
                offs.extend(ch);
            }
            offs.extend(&link.shared);
            offs.sort_unstable();
            offs.dedup();
            for off in offs {
                let v = map.entry(off).or_default();
                if !v.iter().any(|(g, p)| *g == guid && *p == ph) {
                    v.push((guid, ph.clone()));
                }
            }
        }
    }
    map
}

fn reverse_state(game_root: &Path) -> Result<&'static ReverseState, String> {
    static T: crate::names::WorkCache<ReverseState> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let m = models(game_root)?;
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let mut by_resource: HashMap<u64, Vec<u32>> = HashMap::new();
        for (&model_hash, row) in &m.by_model {
            by_resource.entry(row.resource).or_default().push(model_hash);
        }
        for v in by_resource.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        let owned: HashSet<u64> = by_resource.keys().copied().collect();
        let cache = work.join("index").join("ped_usage.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let adp = work.join("index").join("asset_drawables_v2.json");
        let hlp = work.join("index").join("hair_links.json");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|md| md.modified()).ok();
        let usage = if let Ok(b) = std::fs::read(&cache) {
            if let Ok(u) = serde_json::from_slice::<PedUsageIndex>(&b) {
                if u.version == PED_USAGE_VERSION && stamp(&cache) >= stamp(&ixp) && stamp(&cache) >= stamp(&adp) && stamp(&cache) >= stamp(&hlp) {
                    Some(u)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let usage = match usage {
            Some(u) => u,
            None => {
                let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
                let u = build_ped_usage(&game_root.join("packs.rpf"), &ix, &work, &owned);
                if let Ok(b) = serde_json::to_vec(&u) {
                    let _ = crate::atomic::write(&cache, b);
                }
                u
            }
        };
        let groom_to_assets = load_groom_asset_map(&work);
        Ok(ReverseState { by_resource, usage, groom_to_assets })
    })
}

/// Pure helper mapping wardrobe resource offsets to sorted, deduplicated
/// [`PedUser`] records (named models first alphabetically, then unnamed
/// `ped_0x<hash>` models by hash).
fn resolve_ped_users(by_resource: &HashMap<u64, Vec<u32>>, names: Option<&ModelNames>, resources: &[u64]) -> Vec<PedUser> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut out: Vec<PedUser> = Vec::new();
    for &res in resources {
        let Some(models) = by_resource.get(&res) else { continue };
        for &h in models {
            if !seen.insert(h) {
                continue;
            }
            let known = names.and_then(|n| n.names.get(&h));
            let display = names.and_then(|n| n.display.get(&h)).cloned();
            out.push(PedUser {
                name: known.cloned().unwrap_or_else(|| format!("ped_0x{h:08x}")),
                hash: format!("{h:08x}"),
                named: known.is_some(),
                display,
                resource: res,
            });
        }
    }
    out.sort_by(|a, b| (!a.named, &a.name, &a.hash).cmp(&(!b.named, &b.name, &b.hash)));
    out
}

fn collect_drawable_resources(m: &Models, usage: &PedUsageIndex, drawable_name: &str, out: &mut Vec<u64>) {
    let low = normalize_drawable_query(drawable_name);
    if low.is_empty() {
        return;
    }
    let aid = crate::meta7a::asset_id(&low);
    if let Some(v) = usage.by_asset_id.get(&aid) {
        out.extend(v);
    }
    if !low.ends_with("_full") {
        let full_id = crate::meta7a::asset_id(&format!("{low}_full"));
        if let Some(v) = usage.by_asset_id.get(&full_id) {
            out.extend(v);
        }
    }
    if let Some(guids) = usage.drawable_guids.get(&low) {
        for &g in guids {
            if let Some(v) = usage.by_asset_id.get(&g) {
                out.extend(v);
            }
        }
    }
    if let Some(v) = m.parts.get(&aid) {
        out.extend(v);
    }
    if let Some(v) = m.heads.get(&joaat(&low)) {
        out.extend(v);
    }
    if let Some(base) = low.strip_suffix("_full") {
        if let Some(v) = m.heads.get(&joaat(base)) {
            out.extend(v);
        }
    }
}

/// Resolve a slice of `packs.rpf` wardrobe resource offsets to every ped model
/// (both named characters and unnamed `ped_0x<hash>` models) that owns one.
pub fn peds_for_wardrobe_resources(game_root: &Path, resources: &[u64]) -> Result<Vec<PedUser>, String> {
    let rev = reverse_state(game_root)?;
    let names = model_names(game_root).ok();
    Ok(resolve_ped_users(&rev.by_resource, names, resources))
}

/// Every ped model (named and unnamed `ped_0x<hash>`) whose wardrobe uses a
/// given clothing, accessory, head, or hair placeholder drawable name.
pub fn peds_using_drawable(game_root: &Path, drawable_name: &str) -> Result<Vec<PedUser>, String> {
    let m = models(game_root)?;
    let rev = reverse_state(game_root)?;
    let mut resources: Vec<u64> = Vec::new();
    collect_drawable_resources(m, &rev.usage, drawable_name, &mut resources);
    resources.sort_unstable();
    resources.dedup();
    let names = model_names(game_root).ok();
    Ok(resolve_ped_users(&rev.by_resource, names, &resources))
}

/// One ped model and the outfit / variation labels within it that wear a given
/// [`DrawableVariant`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DrawableVariantUser {
    pub ped: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    pub named: bool,
    /// Human-readable 1-based outfit/variation labels (e.g. `"Outfit 1"`, `"Var 34"`).
    pub outfits: Vec<String>,
}

/// One visually distinct texture / preset / tint / decoration variation of a
/// standalone clothing or accessory drawable across the peds that wear it.
#[derive(Clone, Debug, Serialize)]
pub struct DrawableVariant {
    /// Resolved `LookPart` carrying all styling channels (`skins`, `decorations`,
    /// `tint`, `preset`, `preset_colours`, `colour`, `colour_tag`, `tex_remap`).
    pub part: LookPart,
    /// Peds wearing this exact visual variation (named peds first).
    pub users: Vec<DrawableVariantUser>,
    /// Compact summary of the active styling channels (e.g. `"tint fcef23e3:0.0.0 · 1 decal"`).
    pub summary: String,
    /// Compact picker label combining the primary ped, outfit range, extra ped
    /// count, and styling summary.
    pub label: String,
}

/// Deduplicated variation set for a standalone drawable across its `Used by` peds.
#[derive(Clone, Debug, Default, Serialize)]
pub struct DrawableVariantSet {
    pub variants: Vec<DrawableVariant>,
    pub scanned_resources: usize,
    pub total_resources: usize,
}

/// Maximum number of unique wardrobe `0x7a` resources scanned per standalone
/// drawable to keep background discovery under ~1 second even on generic
/// undershirts worn by hundreds of peds.
const MAX_VARIANT_RESOURCES: usize = 48;

fn drawable_stem(name: &str) -> &str {
    if let Some(s) = name.strip_suffix("_full") {
        return s;
    }
    if let Some(s) = name.strip_suffix("_undertshirt") {
        return s;
    }
    if let Some((s, tail)) = name.rsplit_once("_cull_") {
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return s;
        }
    }
    name
}

/// Whether two lowercase drawable names refer to the same piece or its
/// `_full` / `_cull_NN` / `_undertshirt` twin.
pub fn same_or_cull_twin_name(a: &str, b: &str) -> bool {
    let al = normalize_drawable_query(a);
    let bl = normalize_drawable_query(b);
    al == bl || drawable_stem(&al) == drawable_stem(&bl)
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct VariantSig {
    skins: Vec<(String, String)>,
    decorations: Vec<String>,
    tint: Option<(String, [u8; 3])>,
    preset: Option<String>,
    preset_colours: Vec<Option<[u8; 3]>>,
    colour: Option<[u8; 4]>,
    colour_tag: Option<&'static str>,
    tex_remap: Vec<(String, String)>,
}

fn variant_signature(p: &LookPart) -> VariantSig {
    let mut decorations = p.decorations.clone();
    decorations.sort();
    decorations.dedup();
    let mut tex_remap = p.tex_remap.clone();
    tex_remap.sort();
    VariantSig {
        skins: p.skins.clone(),
        decorations,
        tint: p.tint.as_ref().map(|t| (t.palette.clone(), t.rows)),
        preset: p.preset.clone(),
        preset_colours: p.preset_colours.clone(),
        colour: p.colour,
        colour_tag: p.colour_tag,
        tex_remap,
    }
}

fn variant_has_styling(p: &LookPart) -> bool {
    !p.skins.is_empty()
        || !p.decorations.is_empty()
        || p.tint.is_some()
        || p.preset.is_some()
        || p.preset_colours.iter().any(Option::is_some)
        || p.colour.is_some()
        || !p.tex_remap.is_empty()
}

/// Short human-readable summary of a `LookPart`'s active styling channels.
pub fn variant_summary(p: &LookPart) -> String {
    let mut bits: Vec<String> = Vec::new();
    if let Some(tag) = p.colour_tag {
        bits.push(tag.to_string());
    } else if let Some(c) = p.colour {
        bits.push(format!("#{:02x}{:02x}{:02x}", c[1], c[2], c[3]));
    }
    if let Some(t) = &p.tint {
        bits.push(format!("tint {}", t.spec));
    }
    if let Some(pr) = &p.preset {
        bits.push(format!("preset {pr}"));
    }
    if let Some((alb, _)) = p.skins.iter().find(|(a, _)| a.chars().any(|ch| ch != '0')) {
        let short = &alb[..alb.len().min(8)];
        bits.push(format!("skin {short}…"));
    }
    if !p.decorations.is_empty() {
        let n = p.decorations.len();
        bits.push(if n == 1 { "1 decal".into() } else { format!("{n} decals") });
    }
    if !p.tex_remap.is_empty() {
        let n = p.tex_remap.len();
        bits.push(if n == 1 { "1 tex remap".into() } else { format!("{n} tex remaps") });
    }
    if bits.is_empty() {
        "default material".into()
    } else {
        bits.join(" · ")
    }
}

fn compact_outfit_labels(labels: &[String]) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let mut outfit_nums: Vec<usize> = Vec::new();
    let mut other: Vec<&str> = Vec::new();
    for l in labels {
        if let Some(n) = l.strip_prefix("Outfit ").and_then(|s| s.parse::<usize>().ok()) {
            if !outfit_nums.contains(&n) {
                outfit_nums.push(n);
            }
        } else if !other.contains(&l.as_str()) {
            other.push(l.as_str());
        }
    }
    outfit_nums.sort_unstable();
    let mut parts: Vec<String> = Vec::new();
    if !outfit_nums.is_empty() {
        let mut ranges: Vec<String> = Vec::new();
        let mut start = outfit_nums[0];
        let mut prev = start;
        for &n in &outfit_nums[1..] {
            if n == prev + 1 {
                prev = n;
            } else {
                ranges.push(if start == prev { format!("{start}") } else { format!("{start}–{prev}") });
                start = n;
                prev = n;
            }
        }
        ranges.push(if start == prev { format!("{start}") } else { format!("{start}–{prev}") });
        let prefix = if outfit_nums.len() == 1 { "outfit" } else { "outfits" };
        parts.push(format!("{prefix} {}", ranges.join(",")));
    }
    if !other.is_empty() {
        if other.len() <= 2 {
            parts.push(other.join(", "));
        } else {
            parts.push(format!("{}, +{} vars", other[0], other.len() - 1));
        }
    }
    parts.join(", ")
}

/// Pure deduplicator for [`drawable_variants`]: given `(ped_users_sharing_resource,
/// matched_parts_with_outfit_labels)` rows, merges identical visual signatures
/// across all peds, sorts named peds first, and builds compact display labels.
pub(crate) fn collect_drawable_variants_from(
    rows: Vec<(Vec<PedUser>, Vec<(String, LookPart)>)>,
    scanned_resources: usize,
    total_resources: usize,
) -> DrawableVariantSet {
    let mut by_sig: HashMap<VariantSig, (LookPart, Vec<DrawableVariantUser>)> = HashMap::new();
    let mut order: Vec<VariantSig> = Vec::new();
    for (peds, matches) in rows {
        if peds.is_empty() || matches.is_empty() {
            continue;
        }
        // Group matched outfit labels by visual signature within this resource
        let mut per_res: Vec<(VariantSig, LookPart, Vec<String>)> = Vec::new();
        for (outfit_label, part) in matches {
            if !variant_has_styling(&part) {
                continue;
            }
            let sig = variant_signature(&part);
            if let Some((_, _, labels)) = per_res.iter_mut().find(|(s, _, _)| *s == sig) {
                if !labels.contains(&outfit_label) {
                    labels.push(outfit_label);
                }
            } else {
                per_res.push((sig, part, vec![outfit_label]));
            }
        }
        for (sig, part, labels) in per_res {
            let entry = by_sig.entry(sig.clone()).or_insert_with(|| {
                order.push(sig.clone());
                (part, Vec::new())
            });
            for ped in &peds {
                if let Some(existing) = entry.1.iter_mut().find(|u| u.ped == ped.name) {
                    for l in &labels {
                        if !existing.outfits.contains(l) {
                            existing.outfits.push(l.clone());
                        }
                    }
                } else {
                    entry.1.push(DrawableVariantUser {
                        ped: ped.name.clone(),
                        display: ped.display.clone(),
                        named: ped.named,
                        outfits: labels.clone(),
                    });
                }
            }
        }
    }
    let mut variants: Vec<DrawableVariant> = order
        .into_iter()
        .filter_map(|sig| by_sig.remove(&sig))
        .map(|(part, mut users)| {
            users.sort_by(|a, b| b.named.cmp(&a.named).then_with(|| a.ped.cmp(&b.ped)));
            let summary = variant_summary(&part);
            let primary = &users[0];
            let ped_lbl = match &primary.display {
                Some(d) => format!("{d} ({})", primary.ped),
                None => primary.ped.clone(),
            };
            let outfit_str = compact_outfit_labels(&primary.outfits);
            let extra = if users.len() > 1 { format!(" +{} peds", users.len() - 1) } else { String::new() };
            let where_str = if outfit_str.is_empty() {
                format!("{ped_lbl}{extra}")
            } else {
                format!("{ped_lbl} ({outfit_str}){extra}")
            };
            let label = format!("{where_str} · {summary}");
            DrawableVariant { part, users, summary, label }
        })
        .collect();
    // Deterministic ordering: named-ped variants first, then more widely used variants, then label
    variants.sort_by(|a, b| {
        let an = a.users.first().is_some_and(|u| u.named);
        let bn = b.users.first().is_some_and(|u| u.named);
        bn.cmp(&an)
            .then_with(|| b.users.len().cmp(&a.users.len()))
            .then_with(|| a.label.cmp(&b.label))
    });
    DrawableVariantSet { variants, scanned_resources, total_resources }
}

/// Merge styled variants from the master player/shop clothing catalog
/// (`shops::ShopCatalog`) into `set`, deduplicating against any NPC/story ped
/// variants already collected via [`variant_signature`].
///
/// NPC/story ped variants stay first in `set.variants` (preserving existing
/// `--variant` numbering); distinct catalog-only presets, tints, albedo swaps,
/// and garment graphic prints (`peddeco` decals) are appended deterministically.
pub(crate) fn merge_catalog_variants(
    set: &mut DrawableVariantSet,
    target_drawable: &str,
    catalog_items: &[&crate::shops::CatalogItem],
    bound_slots: (Option<u64>, Option<u64>),
) {
    if catalog_items.is_empty() {
        return;
    }
    let mut seen: HashSet<VariantSig> = set
        .variants
        .iter()
        .map(|v| variant_signature(&v.part))
        .collect();
    let mut added: Vec<DrawableVariant> = Vec::new();
    for item in catalog_items {
        if item.kind != crate::shops::CatalogKind::Clothing {
            continue;
        }
        let Some(ref st) = item.styling else {
            continue;
        };
        let dname = item.drawable.clone().unwrap_or_else(|| target_drawable.to_string());
        let tex_remap: Vec<(String, String)> =
            crate::shops::resolve_tex_remap_from_slots(&st.skins, bound_slots.0, bound_slots.1)
                .into_iter()
                .map(|(old, new)| (format!("{old:016x}"), format!("{new:016x}")))
                .collect();
        let state = item
            .states
            .first()
            .map(|s| s.state_id.clone())
            .filter(|s| !s.is_empty() && s != "00000000");
        let part = LookPart {
            slot: slot_of(&dname),
            drawable: dname,
            item: item.id.clone(),
            state,
            strands: false,
            guid: item.asset_guid.clone(),
            tint: st.to_part_tint(),
            colour: st.colour,
            colour_tag: st.static_colour_tag(),
            hair_preset: st.hair_preset.clone(),
            hair_colour_set: st.hair_colour_set.clone(),
            material_map_preset: st.material_map_preset.clone(),
            layer_set: None,
            preset_colours: st.preset_colours.clone(),
            preset: st.preset.clone(),
            tex_remap,
            skins: st.skins.clone(),
            decorations: st.decorations.clone(),
            skin_tone: None,
            skin_overlays: Vec::new(),
            rig_presets: item.rig_presets.clone(),
            rig_asset_guids: item.rig_asset_guids.clone(),
            found_by: "catalog",
            category: item.category.clone(),
            layer: item.layer.clone(),
            hides: item.hides.clone(),
            hides_sub: item.hides_sub.clone(),
            hair_state: None,
            skin_from: None,
            state_guids: Vec::new(),
        };
        if !variant_has_styling(&part) {
            continue;
        }
        let sig = variant_signature(&part);
        if !seen.insert(sig) {
            continue;
        }
        let summary = variant_summary(&part);
        let in_shop = item.price.is_some() || !item.stores.is_empty() || !item.shop_types.is_empty();
        let src = match (in_shop, item.price) {
            (true, Some(p)) => format!("Shop · {} (${p})", item.label),
            (true, None) => format!("Shop · {}", item.label),
            (false, _) => format!("Catalog · {}", item.label),
        };
        let label = format!("{src} · {summary}");
        added.push(DrawableVariant { part, users: Vec::new(), summary, label });
    }
    added.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.part.item.cmp(&b.part.item)));
    set.variants.extend(added);
}

/// Fallback slot inspector when `<work>/index/texture_users.jsonl.gz` has not
/// been built yet: reads unique single-slot `(diffusetex, bumptex)` directly
/// from the matching drawable entry in `packs.rpf`.
fn fallback_drawable_bound_slots(a: &ArchiveInfo, ix: &ArchiveIndex, target: &str) -> (Option<u64>, Option<u64>) {
    let entry = ix
        .entries
        .iter()
        .find(|e| {
            e.rtype.as_deref() == Some("dr")
                && e.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(target))
        })
        .or_else(|| {
            ix.entries.iter().find(|e| {
                e.rtype.as_deref() == Some("dr")
                    && e.name.as_deref().is_some_and(|n| same_or_cull_twin_name(n, target))
            })
        });
    let Some(e) = entry else {
        return (None, None);
    };
    let Ok(r) = Resource::load_sys(&a.path, e) else {
        return (None, None);
    };
    let shaders = crate::drawable::find_shaders(&r);
    let unique_param = |param_hash: &str| -> Option<u64> {
        let mut own: Vec<u64> = shaders
            .iter()
            .flat_map(|s| s.textures.iter())
            .filter(|t| t.param_hash == param_hash)
            .filter_map(|t| u64::from_str_radix(&t.hash64, 16).ok())
            .filter(|&h| h != 0)
            .collect();
        own.sort_unstable();
        own.dedup();
        (own.len() == 1).then(|| own[0])
    };
    (unique_param("c8e8c282"), unique_param("1e77bf4c"))
}

/// Collect all distinct texture / preset / tint / decoration variations of a
/// standalone clothing or accessory drawable across the peds that wear it and
/// the master player/shop clothing catalog (`shops::ShopCatalog`).
///
/// Groups `peds_using_drawable` by unique wardrobe `0x7a` resource offset first
/// (scanning up to [`MAX_VARIANT_RESOURCES`] unique resources in parallel), then
/// merges distinct styled catalog variants (presets, tints, albedo swaps, and
/// garment graphic prints) so shop/player-only garments and prints appear even
/// when worn by zero NPC peds.
pub fn drawable_variants(
    game_root: &Path,
    a: &ArchiveInfo,
    ix: &ArchiveIndex,
    drawable_name: &str,
) -> Result<DrawableVariantSet, String> {
    static CACHE: OnceLock<std::sync::Mutex<(u64, bool, HashMap<String, DrawableVariantSet>)>> = OnceLock::new();
    let gen = crate::names::work_dir_gen();
    let shops_cat = crate::names::work_dir().and_then(|w| crate::shops::ShopCatalog::get_if_loaded(&w));
    let has_shops = shops_cat.is_some();
    let target = normalize_drawable_query(drawable_name);
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new((gen, has_shops, HashMap::new())));
    {
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != gen || g.1 != has_shops {
            g.0 = gen;
            g.1 = has_shops;
            g.2.clear();
        }
        if let Some(hit) = g.2.get(&target).cloned() {
            return Ok(hit);
        }
    }
    let peds = peds_using_drawable(game_root, drawable_name)?;
    let mut out = if peds.is_empty() {
        DrawableVariantSet::default()
    } else {
        let mut by_res: BTreeMap<u64, Vec<PedUser>> = BTreeMap::new();
        for p in peds {
            by_res.entry(p.resource).or_default().push(p);
        }
        let mut groups: Vec<(u64, Vec<PedUser>)> = by_res.into_iter().collect();
        // Prioritize resources owned by named story characters first, then by user count.
        groups.sort_by(|a, b| {
            let an = a.1.iter().any(|u| u.named);
            let bn = b.1.iter().any(|u| u.named);
            bn.cmp(&an).then_with(|| b.1.len().cmp(&a.1.len())).then_with(|| a.0.cmp(&b.0))
        });
        let total_resources = groups.len();
        groups.truncate(MAX_VARIANT_RESOURCES);
        let scanned_resources = groups.len();
        let rows: Vec<(Vec<PedUser>, Vec<(String, LookPart)>)> = groups
            .into_par_iter()
            .filter_map(|(_, users)| {
                let rep = users.iter().find(|u| u.named).or_else(|| users.first())?;
                // Skip `approx_body_skins` BC7 mip decoding & `dressed_first` — variation
                // scanning only reads each wardrobe item's own styling channels.
                let l = look_raw(game_root, a, ix, &rep.name).ok()?;
                let mut matches: Vec<(String, LookPart)> = Vec::new();
                for (oi, o) in l.outfits.into_iter().enumerate() {
                    let lbl = format!("Outfit {}", oi + 1);
                    for p in o.parts {
                        if !p.strands && same_or_cull_twin_name(&p.drawable, &target) {
                            matches.push((lbl.clone(), p));
                        }
                    }
                }
                for (vi, o) in l.other_variations.into_iter().enumerate() {
                    let lbl = format!("Var {}", vi + 1);
                    for p in o.parts {
                        if !p.strands && same_or_cull_twin_name(&p.drawable, &target) {
                            matches.push((lbl.clone(), p));
                        }
                    }
                }
                (!matches.is_empty()).then_some((users, matches))
            })
            .collect();
        collect_drawable_variants_from(rows, scanned_resources, total_resources)
    };
    if let Some(cat) = shops_cat {
        let citems = cat.items_for_drawable(&target);
        if !citems.is_empty() {
            let mut bound_slots = crate::names::work_dir()
                .map(|w| crate::shops::bound_drawable_slots(&w, &target))
                .unwrap_or((None, None));
            if bound_slots.0.is_none() && bound_slots.1.is_none() {
                bound_slots = fallback_drawable_bound_slots(a, ix, &target);
            }
            merge_catalog_variants(&mut out, &target, &citems, bound_slots);
        }
    }
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 != gen || g.1 != has_shops {
        g.0 = gen;
        g.1 = has_shops;
        g.2.clear();
    }
    g.2.insert(target, out.clone());
    Ok(out)
}

/// Every ped model (named and unnamed `ped_0x<hash>`) that uses a given 64-bit
/// `.ttpf` texture hash — checking both direct wardrobe-item texture references
/// (`wardrobe_textures.json`: skin, eyes, wardrobe overrides) and drawable-bound
/// materials (`texture_users.jsonl.gz` -> drawable -> wardrobe).
pub fn peds_using_texture(game_root: &Path, texture_hash: u64) -> Result<Vec<PedUser>, String> {
    let m = models(game_root)?;
    let rev = reverse_state(game_root)?;
    let mut resources: Vec<u64> = Vec::new();
    if let Ok(wt) = wardrobe_textures(game_root) {
        if let Some(list) = wt.by_texture.get(&texture_hash) {
            resources.extend(list.iter().map(|&(off, _)| off));
        }
    }
    if let Some(work) = crate::names::work_dir() {
        if let Ok(tu) = tex_users(&work) {
            let mut seen_models: HashSet<u32> = HashSet::new();
            for mat_idx in tu.users(texture_hash) {
                for &mo in &tu.material_models[mat_idx as usize] {
                    if !seen_models.insert(mo) {
                        continue;
                    }
                    let (id, name) = &tu.models[mo as usize];
                    if id.starts_with("packs.rpf@") && !name.is_empty() {
                        collect_drawable_resources(m, &rev.usage, name, &mut resources);
                    }
                }
            }
        }
    }
    resources.sort_unstable();
    resources.dedup();
    let names = model_names(game_root).ok();
    Ok(resolve_ped_users(&rev.by_resource, names, &resources))
}

/// Every ped model (named and unnamed `ped_0x<hash>`) whose wardrobe uses a
/// given strand hair/beard/brow/body-hair groom resource offset (`packs.rpf`),
/// matching densest pieces, LOD chains, and shared pieces via `hair_links.json`.
pub fn peds_using_groom(game_root: &Path, groom_off: u64) -> Result<Vec<PedUser>, String> {
    let m = models(game_root)?;
    let rev = reverse_state(game_root)?;
    let mut resources: Vec<u64> = Vec::new();
    if let Some(assets) = rev.groom_to_assets.get(&groom_off) {
        for (guid, placeholder) in assets {
            if *guid != 0 {
                if let Some(v) = rev.usage.by_asset_id.get(guid) {
                    resources.extend(v);
                }
            }
            if !placeholder.is_empty() {
                collect_drawable_resources(m, &rev.usage, placeholder, &mut resources);
            }
        }
    }
    resources.sort_unstable();
    resources.dedup();
    let names = model_names(game_root).ok();
    Ok(resolve_ped_users(&rev.by_resource, names, &resources))
}

/// Textures the wardrobe data names: store hash -> (wardrobe resource, head
/// drawable hash or 0). Ped skin has no texture bound in its drawables: a
/// head's face, the body's normal, detail and mask maps and the eyes'
/// colour are named only by wardrobe items (`States` -> `Asset`), so the
/// texture-users index, built from model materials, does not know them.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct WardrobeTextures {
    version: u32,
    pub by_texture: HashMap<u64, Vec<(u64, u32)>>,
}

/// The wardrobe texture table (built from the packs.rpf index on first use,
/// about a minute, then cached as `<work>/index/wardrobe_textures.json`).
pub fn wardrobe_textures(game_root: &Path) -> Result<&'static WardrobeTextures, String> {
    static T: crate::names::WorkCache<WardrobeTextures> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("wardrobe_textures.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<WardrobeTextures>(&b) {
                if t.version == 2 && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let ix = crate::scan::load_index(&ixp).map_err(|e| format!("packs.rpf index ({}): {e}; index packs.rpf first", ixp.display()))?;
        let packs = game_root.join("packs.rpf");
        fn hashes(v: &serde_json::Value, out: &mut Vec<u64>) {
            match v {
                serde_json::Value::Array(a) => a.iter().for_each(|x| hashes(x, out)),
                serde_json::Value::Object(m) => m.values().for_each(|x| hashes(x, out)),
                serde_json::Value::String(s) if s.len() == 16 => out.extend(u64::from_str_radix(s, 16).ok().filter(|&h| h != 0)),
                _ => {}
            }
        }
        let found: Vec<(u64, u64, u32)> = ix
            .entries
            .par_iter()
            .filter(|e| e.sub == "7a")
            .flat_map_iter(|e| {
                let mut v = Vec::new();
                let Ok(r) = Resource::load_meta(&packs, e) else { return v };
                let Some(m) = Meta::parse(&r) else { return v };
                if m.objects(VARIATION).is_empty() {
                    return v;
                }
                let f = crate::meta7a::field_name;
                for o in m.objects(0xf795_e8ba) {
                    let Some(p) = m.object(0xf795_e8ba, o, 4) else { continue };
                    let head = p[f(0x12f8_5293)].as_array().into_iter().flatten().filter(|t| t["Key"].as_u64() == Some(0x4bfd_27dd)).find_map(|t| t["Item"].as_array()?.first()?.as_u64()).unwrap_or(0) as u32;
                    let mut hs = Vec::new();
                    hashes(&p[f(0xebac_f18c)], &mut hs);
                    hs.sort();
                    hs.dedup();
                    v.extend(hs.into_iter().map(|h| (h, e.off, head)));
                }
                v
            })
            .collect();
        let mut by_texture: HashMap<u64, Vec<(u64, u32)>> = HashMap::new();
        for (h, off, head) in found {
            let v = by_texture.entry(h).or_default();
            if !v.contains(&(off, head)) {
                v.push((off, head));
            }
        }
        if by_texture.is_empty() {
            return Err("no wardrobe textures found in packs.rpf".into());
        }
        let t = WardrobeTextures { version: 2, by_texture };
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
}

/// One variation's skinned items: drawable when found, GUID, skins.
type BodySet = Vec<(Option<String>, Option<String>, Vec<(String, String)>)>;

/// A body item on a whole-body mesh: (mesh, its fit, skins).
type Worn<'a> = (String, String, &'a [(String, String)]);

/// Key -> skin lists with how often they are worn (`AssetDrawables::body`).
pub type SkinCounts = HashMap<String, Vec<(Vec<(String, String)>, u32)>>;

/// Drawables by asset GUID, over every wardrobe resource: an item names
/// its drawable by GUID only (`States` -> `Asset` -> `Drawable`), and the
/// drawable is found through the item's textures. Where an item's own
/// textures lead to no model, another wardrobe's item with the same GUID
/// often does resolve; this table carries that answer over.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AssetDrawables {
    version: u32,
    /// GUID (hex) -> the drawables its items resolved to, with how often.
    pub by_guid: HashMap<String, Vec<(String, u32)>>,
    /// Whole-body skin mesh (`hand_mr1_000_nude_cull` …) -> the skin lists
    /// (colour, normal; item first) of the body items that wear it, with how
    /// often.
    #[serde(default)]
    pub body: SkinCounts,
    /// "<mesh> <its first colour texture> <other mesh>" -> the skin lists
    /// the other whole-body mesh wears in the same body set, with how often:
    /// which lower body goes with an upper body and the other way round.
    #[serde(default)]
    pub body_pairs: SkinCounts,
}

impl AssetDrawables {
    /// The drawable of a GUID: one of the character's fit before the
    /// others, then the one most items agree on.
    pub fn pick(&self, guid: &str, fit: Option<&str>, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let has_fit = |n: &str| fit.is_some_and(|f| n.split('_').any(|t| t == f));
        self.by_guid.get(guid)?.iter().filter(|(n, _)| exists(n)).max_by(|a, b| has_fit(&a.0).cmp(&has_fit(&b.0)).then(a.1.cmp(&b.1)).then(b.0.cmp(&a.0))).map(|x| x.0.clone())
    }
}

/// The asset table (built from every wardrobe resource on first use, a
/// few minutes, then cached as `<work>/index/asset_drawables_v2.json`; version 1, without the body skins, was `asset_drawables.json`, which older builds still use).
pub fn asset_drawables(a: &ArchiveInfo, ix: &ArchiveIndex) -> Result<&'static AssetDrawables, String> {
    static T: crate::names::WorkCache<AssetDrawables> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let work = crate::names::work_dir().ok_or("no work directory")?;
        let cache = work.join("index").join("asset_drawables_v2.json");
        let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
        let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Ok(b) = std::fs::read(&cache) {
            if let Ok(t) = serde_json::from_slice::<AssetDrawables>(&b) {
                if t.version == 6 && stamp(&cache) >= stamp(&ixp) {
                    return Ok(t);
                }
            }
        }
        let tu = tex_users(&work)?;
        let pre = crate::wardrobe::prefixes(ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::RageObj).filter_map(|e| e.name.as_deref()));
        let names: HashSet<String> = ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase())).collect();
        let exists = |n: &str| names.contains(n);
        // per resource: (GUID, drawable) of each item, and per variation its
        // skinned items (drawable when found, GUID, skins)
        // a GUID is the name id of the item's own drawable (as in `look_row`)
        let ids: HashMap<u64, &String> = names.iter().map(|n| (crate::meta7a::asset_id(n), n)).collect();
        type Found = (Vec<(String, String)>, Vec<BodySet>);
        let per: Vec<Found> = ix
            .entries
            .par_iter()
            .filter(|e| e.sub == "7a")
            .map(|e| {
                let (mut v, mut sets) = (Vec::new(), Vec::new());
                let Ok(r) = Resource::load_meta(&a.path, e) else { return (v, sets) };
                let Some(m) = Meta::parse(&r) else { return (v, sets) };
                if m.objects(VARIATION).is_empty() {
                    return (v, sets);
                }
                // each item once per resource, whatever the number of outfits that wear it
                let mut seen = HashSet::new();
                for var in crate::wardrobe::variations(&m, &pre, tu, &a.id) {
                    let mut set: BodySet = Vec::new();
                    for p in &var.parts {
                        let d = choose(p, None, &exists).map(|x| x.0);
                        if !p.skins.is_empty() {
                            let own = p.guid.as_deref().and_then(|g| ids.get(&u64::from_str_radix(g, 16).ok()?)).map(|n| (*n).clone());
                            set.push((own.or_else(|| d.clone()), p.guid.clone(), p.skins.clone()));
                        }
                        let Some(g) = p.guid.as_ref().filter(|_| seen.insert(p.item.clone())) else { continue };
                        if let Some(d) = d {
                            v.push((g.clone(), d));
                        }
                    }
                    if !set.is_empty() {
                        sets.push(set);
                    }
                }
                (v, sets)
            })
            .collect();
        let mut sets = Vec::new();
        let mut found = Vec::new();
        for (v, s) in per {
            found.extend(v);
            sets.extend(s);
        }
        let mut by_guid: HashMap<String, Vec<(String, u32)>> = HashMap::new();
        for (g, d) in found {
            let v = by_guid.entry(g).or_default();
            match v.iter_mut().find(|x| x.0 == d) {
                Some(x) => x.1 += 1,
                None => v.push((d, 1)),
            }
        }
        if by_guid.is_empty() {
            return Err("no wardrobe item of packs.rpf resolved to a drawable".into());
        }
        let mut t = AssetDrawables { version: 6, by_guid, ..Default::default() };
        let (body, body_pairs) = body_skin_table(&t, &sets, &exists);
        t.body = body;
        t.body_pairs = body_pairs;
        if let Ok(b) = serde_json::to_vec(&t) {
            let _ = crate::atomic::write(&cache, b);
        }
        Ok(t)
    })
}

/// The whole-body skins of the body sets: per variation, its items on a
/// whole-body mesh (found by name or textures, else through the GUID table),
/// counted per mesh and per upper/lower pair.
fn body_skin_table(t: &AssetDrawables, sets: &[BodySet], exists: &dyn Fn(&str) -> bool) -> (SkinCounts, SkinCounts) {
    fn add(m: &mut SkinCounts, k: String, skins: &[(String, String)]) {
        let v = m.entry(k).or_default();
        match v.iter_mut().find(|x| x.0 == skins) {
            Some(x) => x.1 += 1,
            None => v.push((skins.to_vec(), 1)),
        }
    }
    let (mut body, mut pairs) = (HashMap::new(), HashMap::new());
    for set in sets {
        // every whole-body mesh an item may be: the one its textures match
        // (often another fit's: a `nude_cull` mesh is never matched by
        // textures) and those of its GUID, as the mesh a look adds
        let norm = |d: &str| -> Option<(String, String)> {
            let w = item_word(d);
            if !matches!(w, "hand" | "feet") {
                return None;
            }
            let fit = d.split('_').find(|x| crate::outfit::is_fit(x))?;
            Some((whole_body(w, fit, exists).unwrap_or_else(|| d.to_string()), fit.to_string()))
        };
        let mut worn: Vec<Worn> = Vec::new();
        for (d, g, skins) in set {
            let guid = g.as_deref().and_then(|g| t.by_guid.get(g)).into_iter().flatten().map(|x| x.0.as_str());
            for (m, fit) in d.as_deref().into_iter().chain(guid).filter_map(norm) {
                if !worn.iter().any(|x| x.0 == m && x.2 == skins.as_slice()) {
                    worn.push((m, fit, skins.as_slice()));
                }
            }
        }
        for (d, _, skins) in &worn {
            add(&mut body, d.clone(), skins);
        }
        for (d, fit, skins) in &worn {
            for (o, ofit, other) in &worn {
                if fit == ofit && item_word(o) != item_word(d) {
                    add(&mut pairs, format!("{d} {} {o}", skins[0].0), other);
                }
            }
        }
    }
    for v in body.values_mut().chain(pairs.values_mut()) {
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    }
    (body, pairs)
}

/// Whether the outfit list has this model (a character prefix such as
/// `cs_ali`); false when the table is not available.
pub fn has_model(game_root: &Path, model: &str) -> bool {
    models(game_root).is_ok_and(|t| t.by_model.contains_key(&joaat(&model.to_ascii_lowercase())))
}

/// The models whose wardrobe names a head of this character prefix
/// (`cs_lucia` → the heads `cs_lucia_head_*`), for characters the outfit
/// list has under another model name.
fn rows_by_head<'a>(t: &'a Models, ix: &ArchiveIndex, prefix: &str) -> Vec<&'a ModelRow> {
    let p = format!("{prefix}_head_");
    let mut res: Vec<u64> = ix
        .entries
        .iter()
        .filter_map(|e| e.name.as_ref())
        .map(|n| n.to_ascii_lowercase())
        .filter(|n| n.starts_with(&p))
        .flat_map(|n| t.heads.get(&joaat(&n)).cloned().unwrap_or_default())
        .collect();
    res.sort();
    res.dedup();
    t.by_model.values().filter(|r| res.contains(&r.resource)).collect()
}

/// One part of an outfit.
#[derive(Debug, Clone, Serialize)]
pub struct LookPart {
    /// Outfit slot: head, eyes, teeth, body upper, body lower, hair, brows,
    /// lashes, beard, top, outer, bottom, feet, full, or an accessory word.
    pub slot: String,
    pub drawable: String,
    /// Wardrobe item id (hex).
    pub item: String,
    /// Active wardrobe state hash (`StateName`, 8-hex) when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The drawable is a strand-hair placeholder (3 vertices): the hair is
    /// the groom asset `guid`.
    pub strands: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint: Option<PartTint>,
    /// Flat colour of the item's state (ARGB), when it stores one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour: Option<[u8; 4]>,
    /// Colour word of the item's colour tag (black, blue, khaki …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_tag: Option<&'static str>,
    /// Hair colour preset of a hair, brow, lash or beard item (hex): the key
    /// of `hairtone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_preset: Option<String>,
    /// Direct hair colour set override on a hair item variant (tag `3938f375`,
    /// hex), e.g. `MultiColor_Brown_Blonde_000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_colour_set: Option<String>,
    /// Strand `MatMap` preset of a hair, beard, or lash item (tag `2cd31b46`,
    /// hex): keys `hair_tables.json["material_map_presets"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_map_preset: Option<String>,
    /// Painted hair layer set of a strand item (tag `023e5a2f`, hex): the key of the head skin's hair layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_set: Option<String>,
    /// Base colour (sRGB) per sub-material from the item's garment preset
    /// (`matlib`); empty when the item names none or it is not in the
    /// library.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preset_colours: Vec<Option<[u8; 3]>>,
    /// The item's garment preset (hex): the key of `matlib` for its tiles
    /// and tint-mask layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tex_remap: Vec<(String, String)>,
    /// Colour and normal textures the item names (hex), item first: used for
    /// heads, whose drawables bind no face texture.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skins: Vec<(String, String)>,
    /// How the drawable was found: "name" (the item's tags name it),
    /// "textures" (it shares most of the item's textures), "head" (the eyes
    /// named after the head) or "default" (the whole skin mesh of the fit,
    /// added when the outfit resolves no body).
    pub found_by: &'static str,
    /// Whole-body meshes added as "default" only: their skin is an
    /// approximation from other characters' body sets ("paired": the one
    /// worn with the other body part's skin; "tone": the one whose colour is
    /// nearest the face's; "common": the most worn one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin_from: Option<&'static str>,
    /// The item's category (plural word or hex), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Layer of the item's state (hex): the layer its own vertex regions
    /// belong to (`wardrobe::Part::layer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Hide masks of the item's state: layer id (hex) -> 256-bit set over
    /// that layer's regions (`wardrobe::Part::hides`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides_sub: Vec<(String, u32, String)>,
    /// Hair only: the item state used because of the outfit's headwear
    /// (`hathairalt`, `helmethairalt` …; `guid` is that state's asset), and
    /// the headwear that asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_state: Option<String>,
    /// Hair only: the asset of each state the item has (state name hex ->
    /// GUID).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_guids: Vec<(String, String)>,
    /// Decorations baked into this part's colour texture (hex names of
    /// `peddeco` records), in the order the outfit's items list them: the
    /// ones whose category is this part's item category, or for skin
    /// categories the part in that slot (`peddeco::skin_slot`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decorations: Vec<String>,
    /// The outfit's skin tone (hex name, `peddeco::SKIN_TONE_TAG`) on parts
    /// that have decorations or skin overlays (head makeup and Mode 4/5
    /// chromophore shifts start from it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_tone: Option<String>,
    /// Skin-overlay presets (`skinoverlay::TAG`, `8a641355` / `f2cbcb23` hex
    /// name and opacity scale `0.0..=1.0` from `9a289423[ae947435]`) assigned
    /// to this part by body zone (`0` = head, `1` = body upper + nipples,
    /// `2` = body lower + genitals).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skin_overlays: Vec<(String, f32)>,
    /// State-level rig-preset hashes (`PropertyTags` key `0x179c8d5c`), hex.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_presets: Vec<String>,
    /// Auxiliary rig/deform asset GUIDs (`Asset.b70a22c1` key `0x46e1a048`), hex.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_asset_guids: Vec<String>,
}

/// The hair states to try, in order, under a piece of headwear, from the
/// item word of its drawable (`hatbeanie…`, `helmetmotor`, `masksdiving`,
/// `wrapbandana`). The state names are the game's (joaat of each is a state
/// of hair items); that this headwear picks that state is read from the
/// names, not from a rule in the data.
pub fn hair_states_under(word: &str) -> &'static [&'static str] {
    if word.starts_with("helmet") {
        &["helmethairalt", "hairhidden"]
    } else if word.contains("beanie") {
        &["beaniehairalt", "hathairalt"]
    } else if word.contains("bandana") {
        &["bandanahairalt"]
    } else if word.starts_with("hat") {
        &["hathairalt"]
    } else if word.starts_with("mask") {
        &["maskhairalt"]
    } else {
        &[]
    }
}

/// `hair_states_under`, with the state the outfit asks of the headwear
/// item (hex joaat): a cap worn backwards (cap state `hatcapbackwards`)
/// first asks the hair for `capbackwardshairalt`. Both names are joaat
/// matches of the state hashes (1465a09b, b411d8df); that one picks the
/// other is read from the names.
pub fn hair_states_worn(word: &str, state: Option<&str>) -> Vec<&'static str> {
    let mut v = Vec::new();
    if state.is_some_and(|s| u32::from_str_radix(s, 16).ok() == Some(joaat("hatcapbackwards"))) {
        v.push("capbackwardshairalt");
    }
    v.extend_from_slice(hair_states_under(word));
    v
}

#[derive(Debug, Clone, Serialize)]
pub struct Outfit {
    /// Variation id (hex).
    pub id: String,
    pub outfit_type: String,
    pub scale: f32,
    /// Made from the main garments ("jacket track, pants track").
    pub label: String,
    /// Body-shape preset name (`BodyShapePreset` variation), when included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_shape: Option<String>,
    /// The body-shape preset's items (hex; `bodyshape::preset_items`): the
    /// `PRESET_ITEM_KEYS` tags of the body-shape kits its preset variations
    /// include, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub body_preset_items: Vec<String>,
    pub parts: Vec<LookPart>,
    /// Strand colour sets the outfit's colour items give per item category (category hash, set name hash; hex).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub strand_colours: Vec<(String, String)>,
    /// Broad hair-colour family tags (`0x7b0e292d`) per item category (category hash, family hash; hex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strand_colour_families: Vec<(String, String)>,
    /// Items of the outfit that resolved to no drawable (item id, slot hash).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<String>,
    /// Items left out on purpose (item id, why): first-person-only meshes
    /// and the anatomical body layer, which clothing always covers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_shown: Vec<String>,
    /// The wardrobe variations this outfit is made of (hex): the outfit's
    /// own first, then those it includes (head set, body set, brows …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variations: Vec<String>,
}

/// Why an item that resolved to no shown drawable is left out on purpose:
/// the first-person arms (its GUID or every texture match is an `_fp`
/// drawable) or the anatomical body layer (category `2a7a13a4`).
fn not_shown_reason(p: &Part, by_guid: &HashMap<u64, &String>) -> Option<&'static str> {
    let fp = |n: &str| n.ends_with("_fp") || n.contains("_fp_");
    let named = p.guid.as_deref().and_then(|g| u64::from_str_radix(g, 16).ok()).and_then(|g| by_guid.get(&g));
    if named.is_some_and(|n| fp(n)) || (named.is_none() && !p.candidates.is_empty() && p.candidates.keys().all(|n| fp(n))) {
        return Some("first-person view only");
    }
    // The items of this category name by GUID
    // `bodygenitalsgen_mr1_000_regular_ws00_full`, its `_alt_00` and a
    // hidden placeholder: drawables of a content pack (core_restofworld,
    // `packparts`). The same layer is also stored under another category
    // (`c8bc4e01`, `cs_raina`'s nude outfit:
    // `bodygenitalsgen_fb1_008_regular_ws00_full`). With that pack indexed
    // they resolve and are drawn; they only get here when it is not.
    let layer = p.guid.as_deref().and_then(|g| u64::from_str_radix(g, 16).ok()).is_some_and(|g| body_layer_ids().contains(&g));
    if p.category.as_deref() == Some("2a7a13a4") || layer {
        return Some("anatomical body layer of the core_restofworld content pack, which is not indexed");
    }
    None
}

/// The drawable an item's asset GUID names, with how it was found: a
/// drawable of the wardrobe's own archive (`main`) first, then one of the
/// content packs (`pack`, see `packparts`). Not for heads (their GUID names
/// the base head template) nor first-person meshes.
fn guid_drawable(guid: &str, main: impl Fn(u64) -> Option<String>, pack: impl Fn(u64) -> Option<String>) -> Option<(String, &'static str)> {
    let g = u64::from_str_radix(guid, 16).ok()?;
    let (n, how) = match main(g) {
        Some(n) => (n, "asset id (name)"),
        None => (pack(g)?, "asset id (content pack)"),
    };
    (slot_of(&n) != "head" && !n.ends_with("_fp") && !n.contains("_fp_")).then_some((n, how))
}

/// The first-person mesh an item's asset GUID names (`hand_fr1_000_nude_cull_fp`,
/// the arms seen in first person), if it names one. Such an item is not
/// drawn: its third-person look is another item. Matched by its textures
/// instead it lands on the whole upper body with the first-person hands
/// texture (pale and streaky over the chest: `cs_lucia`'s default outfit).
fn first_person_drawable(guid: &str, main: impl Fn(u64) -> Option<String>, pack: impl Fn(u64) -> Option<String>) -> Option<String> {
    let g = u64::from_str_radix(guid, 16).ok()?;
    main(g).or_else(|| pack(g)).filter(|n| n.ends_with("_fp") || n.contains("_fp_"))
}

/// Why a drawable is not drawn although an item names it: the content
/// pack's invisible stand-ins (`invisible_brabalcony_fr1_000_…`, the bra of
/// Lucia's body-detail set; the texture match finds the visible bra).
fn invisible_reason(drawable: &str) -> Option<String> {
    drawable.starts_with("invisible_").then(|| format!("invisible in the game: the item names {drawable}"))
}

/// Slots of the anatomical inserts (`packparts`): skin meshes drawn over the
/// body, with the body's skin.
pub fn is_skin_insert(slot: &str) -> bool {
    matches!(slot, "nipples" | "genitals")
}

/// Asset ids of the anatomical body layer drawables
/// (`bodygenitalsgen_<fit>_<nnn>_regular_ws00_full`, `_alt_00` to `_alt_02`;
/// ten of them are in core_restofworld, of fits `fr1`, `fb1`, `fo1` and
/// `mr1`), over every fit-shaped tag and numbers 000 to 031.
fn body_layer_ids() -> &'static HashSet<u64> {
    static T: OnceLock<HashSet<u64>> = OnceLock::new();
    T.get_or_init(|| {
        let mut s = HashSet::new();
        for sex in ['m', 'f'] {
            for kind in 'a'..='z' {
                for d in '0'..='9' {
                    for n in 0..32 {
                        let base = format!("bodygenitalsgen_{sex}{kind}{d}_{n:03}_regular_ws00_full");
                        for suffix in ["", "_alt_00", "_alt_01", "_alt_02"] {
                            s.insert(crate::meta7a::asset_id(&format!("{base}{suffix}")));
                        }
                    }
                }
            }
        }
        s
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Look {
    pub model: String,
    /// Wardrobe resource (`packs.rpf@<hex>`).
    pub resource: String,
    /// Fit tag of the model's head (`fr1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fit: Option<String>,
    pub outfits: Vec<Outfit>,
    /// Variations of the model's wardrobe that no listed outfit reaches,
    /// with their resolved parts (head, eyes and the default skin are not
    /// added to them). Empty when the wardrobe is another character's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_variations: Vec<Outfit>,
    /// How the outfits were found when no stored link names this model: a
    /// head-shape match or a wardrobe that names its hair.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Strand-hair item words (3-vertex placeholder drawables).
pub fn is_strand_word(w: &str) -> bool {
    ["hair", "beard", "brows", "lashes", "bodyhair", "chesthair", "armpithair", "leghair", "genitalhair", "chin", "chops", "wigs", "stubble"].iter().any(|p| w.starts_with(p))
}

/// Item word of a ped drawable name: the token before the fit tag
/// (`cs_ali_hairdreadlocks_fr1_…` → `hairdreadlocks`, `hand_fr1_…` → `hand`).
pub fn item_word(name: &str) -> &str {
    let t: Vec<&str> = name.split('_').collect();
    match t.iter().position(|x| crate::outfit::is_fit(x)) {
        Some(i) if i > 0 => t[i - 1],
        _ => t[0],
    }
}

/// Sentinel layer id (`joaat("self")`) in `Part::hides` (`35ff19d7`): each
/// part's own self-cull mask applied to its own vertex stream 13 byte 1
/// (`region2`). Used by body upper/lower (`hand_*_nude_cull` region 10 =
/// waist overlap strip) and by garments/accessories with hideable sub-parts
/// (multi-piercing combos, ring sets, necklaces, shoe variants, shorts, etc.).
pub const SELF_HIDE_LAYER: &str = "275822c4";

/// Layer id for under-shirt neckwear (`189c9bf8`), whose `_undertshirt` twin
/// drops the tucked chest loop when a closed-collar top hides front-chest
/// regions 18 & 19.
pub const UNDER_SHIRT_NECKWEAR_LAYER: &str = "189c9bf8";

/// Front-chest region indices (1-based) on [`UNDER_SHIRT_NECKWEAR_LAYER`]:
/// closed-collar tops hide both regions while open-collar shirts and tank tops
/// leave them visible.
const NECKWEAR_FRONT_CHEST_REGIONS: [u32; 2] = [18, 19];

/// Garments of one outfit to draw as their `_cull_00` or `_undertshirt` twin:
/// those another part of the outfit hides regions of (a t-shirt under an open
/// shirt -> `_cull_00`, or an under-shirt necklace hidden across front-chest
/// regions 18 & 19 by a closed-collar top -> `_undertshirt`). `exists` says
/// whether a drawable name is in the archive. Returns `_full` name -> twin name.
pub fn cull_twins(parts: &[LookPart], exists: impl Fn(&str) -> bool) -> HashMap<String, String> {
    parts
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let stem = p.drawable.strip_suffix("_full")?;
            let layer = p.layer.as_deref().filter(|&l| l != SELF_HIDE_LAYER)?;
            let masks: Vec<&str> = parts
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .flat_map(|(_, q)| q.hides.iter())
                .filter(|h| h.0 == layer && h.1.chars().any(|c| c != '0'))
                .map(|h| h.1.as_str())
                .collect();
            if masks.is_empty() {
                return None;
            }
            let cull = format!("{stem}_cull_00");
            if exists(&cull) {
                return Some((p.drawable.clone(), cull));
            }
            if layer == UNDER_SHIRT_NECKWEAR_LAYER
                && NECKWEAR_FRONT_CHEST_REGIONS
                    .iter()
                    .all(|&r| masks.iter().any(|m| crate::wardrobe::mask_has(m, r)))
            {
                let under = format!("{stem}_undertshirt");
                if exists(&under) {
                    return Some((p.drawable.clone(), under));
                }
            }
            None
        })
        .collect()
}

/// Like [`hidden_masks_for_lod`], splitting cross-layer hide masks into
/// `(non_footwear_cross, footwear_cross, self_masks)` so exporters can gate
/// footwear-sourced cross-layer masks on non-skin garments to vertices at or
/// below the footwear top rim (preventing over-culling when a boot's pant-cull
/// region extends above the boot shaft on alternate-cut trousers).
pub fn hidden_masks_for_lod_split(parts: &[LookPart], i: usize, lod: usize) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut cross_other = Vec::new();
    let mut cross_feet = Vec::new();
    if let Some(layer) = parts[i].layer.as_deref().filter(|&l| l != SELF_HIDE_LAYER) {
        for (j, q) in parts.iter().enumerate() {
            if j == i {
                continue;
            }
            let dst = if q.slot == "feet" { &mut cross_feet } else { &mut cross_other };
            dst.extend(q.hides.iter().filter(|h| h.0 == layer).map(|h| h.1.clone()));
        }
        if lod > 0 {
            let target = lod.min(3) as u32;
            let best_key = parts
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .flat_map(|(_, q)| q.hides_sub.iter())
                .filter(|h| h.0 == layer && h.1 >= 1 && h.1 <= target)
                .map(|h| h.1)
                .max();
            if let Some(k) = best_key {
                for (j, q) in parts.iter().enumerate() {
                    if j == i {
                        continue;
                    }
                    let dst = if q.slot == "feet" { &mut cross_feet } else { &mut cross_other };
                    dst.extend(q.hides_sub.iter().filter(|h| h.0 == layer && h.1 == k).map(|h| h.2.clone()));
                }
            }
        }
    }
    let self_masks: Vec<String> = parts[i].hides.iter().filter(|h| h.0 == SELF_HIDE_LAYER).map(|h| h.1.clone()).collect();
    (cross_other, cross_feet, self_masks)
}

/// The hide masks over part `i` of an outfit at LOD `lod` (0 = high detail,
/// 1..=3 = lower LODs):
/// - First element (stream 13 byte 0): cross-layer masks other parts give this
///   part's `layer` (`35ff19d7` base LOD 0 masks, OR'd with `3b7601de`
///   `hides_sub` overrides at the highest available key `1..=3` `<= lod`).
/// - Second element (stream 13 byte 1 / `region2`): this part's own `self`
///   (`275822c4`) masks from its own `hides` list.
pub fn hidden_masks_for_lod(parts: &[LookPart], i: usize, lod: usize) -> (Vec<String>, Vec<String>) {
    let (mut cross, feet, self_masks) = hidden_masks_for_lod_split(parts, i, lod);
    cross.extend(feet);
    (cross, self_masks)
}

/// The hide masks over part `i` of an outfit at LOD 0 (`hidden_masks_for_lod`).
pub fn hidden_masks(parts: &[LookPart], i: usize) -> (Vec<String>, Vec<String>) {
    hidden_masks_for_lod(parts, i, 0)
}

/// Outfit slot of a ped drawable name.
pub fn slot_of(name: &str) -> String {
    let w = item_word(name);
    if w == "head" {
        return if name.contains("_eyes") { "eyes" } else { "head" }.to_string();
    }
    match w {
        "hand" => return "body upper".into(),
        "feet" => return "body lower".into(),
        _ => {}
    }
    for (p, s) in [("bodynipples", "nipples"), ("bodygenitals", "genitals"), ("bracelet", "bracelet"), ("teethaccs", "teeth accessory"), ("teeth", "teeth"), ("eyecaps", "eyecaps"), ("bodyhair", "body hair"), ("hair", "hair"), ("wigs", "hair"), ("beard", "beard"), ("brows", "brows"), ("lashes", "lashes")] {
        if w.starts_with(p) {
            return s.to_string();
        }
    }
    // one-piece swimwear and bodysuits cover like a one-piece garment, the
    // sports base layers like a top or a bottom
    for (p, s) in [("swimsuit", "full"), ("bodysuit", "full"), ("lingeriebodysuit", "full"), ("basebottoms", "bottom"), ("basetops", "top")] {
        if w.starts_with(p) {
            return s.to_string();
        }
    }
    crate::outfit::slot_word(w)
}

/// Whether equipping a garment in `new_slot` replaces an existing worn part in
/// `existing_slot` (matching slot-swap rules for custom outfits in CLI & GUI).
///
/// Base body/head parts (`body upper`, `body lower`, `head`, `eyes`, `teeth`,
/// `eyecaps`, `nipples`, `genitals`) are never displaced. Full-body garments
/// (`full`) mutually replace `top` and `bottom`.
pub fn slots_conflict(new_slot: &str, existing_slot: &str) -> bool {
    if matches!(
        existing_slot,
        "body upper" | "body lower" | "head" | "eyes" | "teeth" | "eyecaps" | "nipples" | "genitals"
    ) {
        return false;
    }
    if new_slot == existing_slot {
        return true;
    }
    (new_slot == "full" && matches!(existing_slot, "top" | "bottom"))
        || (matches!(new_slot, "top" | "bottom") && existing_slot == "full")
}

/// Like [`slots_conflict`], respecting distinct retail `layer` hashes on
/// upper-body garments (`top`): e.g. a Layer-1 undershirt (`15793985`) and a
/// Layer-2 open overshirt (`752a6eba`) or midlayer (`bbfa031c`) both map to
/// coarse slot `"top"`, yet wear together cleanly in RAGE (triggering `_cull_00`
/// on the undershirt via [`cull_twins`]).
///
/// Two `"top"` garments with distinct non-empty retail `layer` hashes (excluding
/// [`SELF_HIDE_LAYER`]) do NOT conflict. Same-layer or unlayered items fall back
/// to [`slots_conflict`].
pub fn slots_conflict_with_layers(
    new_slot: &str,
    new_layer: Option<&str>,
    existing_slot: &str,
    existing_layer: Option<&str>,
) -> bool {
    if !slots_conflict(new_slot, existing_slot) {
        return false;
    }
    if new_slot == "top" && existing_slot == "top" {
        fn norm(l: Option<&str>) -> Option<&str> {
            l.map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(SELF_HIDE_LAYER))
        }
        if let (Some(nl), Some(el)) = (norm(new_layer), norm(existing_layer)) {
            if !nl.eq_ignore_ascii_case(el) {
                return false;
            }
        }
    }
    true
}

/// The garment word of a wardrobe item category (the category is the
/// joaat of a plural word; given as that word or as hex), for the
/// categories whose missing model leaves a character visibly undressed.
pub fn garment_category(category: &str) -> Option<&'static str> {
    ["shirts", "tshirts", "tanktops", "hoodies", "jackets", "pants", "shorts", "skirts", "dresses", "shoes", "boots"].into_iter().find(|w| category == *w || category == format!("{:08x}", joaat(w)))
}

pub(crate) fn tex_users(work: &Path) -> Result<&'static crate::texusers::TexUsers, String> {
    static T: crate::names::WorkCache<crate::texusers::TexUsers> = crate::names::WorkCache::new();
    T.get_or_try_init(|| {
        let p = work.join("index").join("texture_users.jsonl.gz");
        crate::texusers::TexUsers::load(&p).map_err(|e| format!("texture-users index ({}): {e:#}; build it with `sixng texture-users` (Textures tab, Build index)", p.display()))
    })
}

/// The drawable for a wardrobe part (see the module notes).
fn choose(p: &Part, fit: Option<&str>, exists: &dyn Fn(&str) -> bool) -> Option<(String, &'static str)> {
    if let Some(n) = p.named.as_ref().filter(|n| exists(n)) {
        return Some((n.clone(), "name"));
    }
    let usable = |n: &str| exists(n) && !n.contains("_cull") && !n.ends_with("_fp") && !n.contains("_fp_");
    let top = p.candidates.iter().filter(|(n, _)| usable(n)).map(|(_, c)| *c).max()?;
    let has_fit = |n: &str| fit.is_some_and(|f| n.split('_').any(|t| t == f));
    let best = p.candidates.iter().filter(|(n, c)| **c == top && usable(n)).max_by(|a, b| has_fit(a.0).cmp(&has_fit(b.0)).then(a.0.ends_with("_full").cmp(&b.0.ends_with("_full"))).then(b.0.cmp(a.0)))?;
    // strand placeholders all share two marker textures: only a name finds one
    if is_strand_word(item_word(best.0)) {
        return None;
    }
    // Body skin: the `nude_cull` mesh of the same fit carries the region of
    // every vertex (mesh stream 13), which the hide masks of the clothes
    // address; the `_full` mesh has none.
    if matches!(item_word(best.0), "hand" | "feet") {
        if let Some(cull) = best.0.strip_suffix("_full").map(|b| format!("{b}_nude_cull")).filter(|n| exists(n)) {
            return Some((cull, "textures"));
        }
    }
    Some((best.0.clone(), "textures"))
}

/// The whole skin mesh of a fit (`hand` = upper body, `feet` = lower body):
/// the `nude_cull` one, whose vertices carry the regions that clothes hide,
/// else `_full`.
fn whole_body(word: &str, fit: &str, exists: &dyn Fn(&str) -> bool) -> Option<String> {
    ["nude_cull", "full", "nude_full"].iter().map(|s| format!("{word}_{fit}_000_{s}")).find(|n| exists(n))
}

fn pretty(word: &str) -> String {
    // "jackettrack" -> "jacket track" for the known garment stems
    const STEMS: &[&str] = &[
        "tshirt", "tanktop", "sweatshirt", "shirt", "hoodie", "jacket", "coat", "blazer", "pants", "shorts", "skirt", "dress", "shoes", "boots", "fullbody", "swimsuit", "undies", "bra", "basetops", "basebottoms", "vest", "gilet", "bodysuit", "blouse", "leggings",
    ];
    match STEMS.iter().filter(|s| word.starts_with(**s) && word.len() > s.len() && !word.starts_with("bracelet")).max_by_key(|s| s.len()) {
        Some(s) => format!("{} {}", s, &word[s.len()..]),
        None => word.to_string(),
    }
}

/// Lightweight cached `look_uncached` (skips `approx_body_skins` BC7 mip
/// decoding and `dressed_first`), used by [`drawable_variants`] to scan
/// garment styling without decoding body skin textures.
fn look_raw(game_root: &Path, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Result<Look, String> {
    static RAW_CACHE: OnceLock<Mutex<(u64, HashMap<String, Result<Look, String>>)>> = OnceLock::new();
    let gen = crate::names::work_dir_gen();
    let cache = RAW_CACHE.get_or_init(|| Mutex::new((gen, HashMap::new())));
    let key = model.to_ascii_lowercase();
    {
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != gen {
            g.0 = gen;
            g.1.clear();
        }
        if let Some(r) = g.1.get(&key) {
            return r.clone();
        }
    }
    let r = look_uncached(game_root, a, ix, &key);
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 != gen {
        g.0 = gen;
        g.1.clear();
    }
    g.1.insert(key, r.clone());
    r
}

/// The outfits of a model (`cs_ali`, `player_story000_00` …).
pub fn look(game_root: &Path, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Result<Look, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Result<Look, String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = model.to_ascii_lowercase();
    if let Some(r) = cache.lock().unwrap().get(&key) {
        return r.clone();
    }
    let r = look_uncached(game_root, a, ix, &key).map(|l| approx_body_skins(game_root, a, ix, l)).map(dressed_first);
    cache.lock().unwrap().insert(key, r.clone());
    r
}

/// Mean colour (sRGB, 0..1) of a stored texture from a small mip.
fn mean_rgb(set: &crate::ttpf::TtpfSet, hash: u64) -> Option<[f32; 3]> {
    let (s, t) = set.get(hash)?;
    let l = t.layout()?;
    let best = s.best_mip(t)? as usize;
    let mut m = best;
    while m + 1 < l.mips.len() && (t.width >> (m + 1)) >= 32 && (t.height >> (m + 1)) >= 32 {
        m += 1;
    }
    let decode = |m: usize| {
        let (a, b) = l.mip_span(m);
        let part = s.read(t.virt + a, b - a).ok()?;
        let mut buf = vec![0u8; a as usize];
        buf.extend_from_slice(&part);
        crate::ttpf::decode_rgba(t, &buf, m as u32).ok()
    };
    let (rgba, _, _) = decode(m).or_else(|| decode(best))?;
    let mut c = [0f64; 3];
    for px in rgba.chunks_exact(4) {
        for k in 0..3 {
            c[k] += px[k] as f64;
        }
    }
    let n = (rgba.len() / 4).max(1) as f64 * 255.0;
    Some(c.map(|x| (x / n) as f32))
}

/// Whole-body meshes added as "default" (no body set resolved) carry no
/// skin of their own. They get one from the body sets of other characters
/// (`AssetDrawables::body`): the skin worn with the other body part's skin
/// when that part has one, else the one whose mean colour is nearest the
/// face texture's (then the other part is paired with it). A mesh no body
/// set wears (`feet_mk1`) keeps none.
fn approx_body_skins(game_root: &Path, a: &ArchiveInfo, ix: &ArchiveIndex, mut l: Look) -> Look {
    let open = |p: &LookPart| p.found_by == "default" && p.skins.is_empty();
    if !l.outfits.iter().chain(&l.other_variations).any(|o| o.parts.iter().any(open)) {
        return l;
    }
    let Ok(t) = asset_drawables(a, ix) else { return l };
    let set = crate::ttpf::global(game_root);
    let hex = |s: &str| u64::from_str_radix(s, 16).unwrap_or(0);
    let stored = |s: &[(String, String)]| s.iter().any(|(al, _)| set.get(hex(al)).is_some());
    let mut means: HashMap<u64, Option<[f32; 3]>> = HashMap::new();
    let mut mean = |h: u64| *means.entry(h).or_insert_with(|| mean_rgb(set, h));
    for o in l.outfits.iter_mut().chain(l.other_variations.iter_mut()) {
        if !o.parts.iter().any(open) {
            continue;
        }
        // the face: the head item's skin, else the head skin table's choice
        let face = o.parts.iter().find(|p| p.slot == "head").and_then(|h| {
            let own = h.skins.iter().map(|x| hex(&x.0)).find(|&x| set.get(x).is_some());
            own.or_else(|| crate::headskin::get(game_root).ok()?.choose(&h.drawable, 0, |x| set.get(x).is_some()).map(|c| c.skin.albedo))
        });
        let face = face.and_then(&mut mean);
        for _ in 0..2 {
            // pair with the other body part's skin
            for i in 0..o.parts.len() {
                if !open(&o.parts[i]) {
                    continue;
                }
                let d = o.parts[i].drawable.clone();
                let other = o.parts.iter().filter(|q| matches!(q.slot.as_str(), "body upper" | "body lower") && q.slot != o.parts[i].slot && !q.skins.is_empty()).find_map(|q| t.body_pairs.get(&format!("{} {} {d}", q.drawable, q.skins[0].0)));
                if let Some(s) = other.and_then(|v| v.iter().find(|x| stored(&x.0))) {
                    o.parts[i].skins = s.0.clone();
                    o.parts[i].skin_from = Some("paired");
                }
            }
            // nothing to pair with: the upper body first, by the face's tone
            let Some(i) = (0..o.parts.len()).filter(|&i| open(&o.parts[i])).min_by_key(|&i| o.parts[i].slot != "body upper") else { break };
            let cands: Vec<&(Vec<(String, String)>, u32)> = t.body.get(&o.parts[i].drawable).into_iter().flatten().filter(|x| stored(&x.0)).collect();
            if cands.is_empty() {
                break;
            }
            let dist = |c: &[f32; 3], f: &[f32; 3]| (0..3).map(|k| (c[k] - f[k]).powi(2)).sum::<f32>();
            let by_tone = face.and_then(|f| {
                cands
                    .iter()
                    .filter_map(|x| Some((*x, mean(x.0.iter().map(|s| hex(&s.0)).find(|&h| set.get(h).is_some())?)?)))
                    .min_by(|a, b| dist(&a.1, &f).total_cmp(&dist(&b.1, &f)))
                    .map(|x| x.0)
            });
            let (pick, how) = match by_tone {
                Some(x) => (x, "tone"),
                None => (cands[0], "common"),
            };
            o.parts[i].skins = pick.0.clone();
            o.parts[i].skin_from = Some(how);
        }
    }
    l
}

/// The outfit list's order is kept, except that the first outfit (the one
/// shown when a character is opened) is a dressed one when there is one:
/// for about twenty characters the first listed outfit resolves to
/// accessories and skin only while later ones have clothes.
fn dressed_first(mut l: Look) -> Look {
    let has = |o: &Outfit, s: &str| o.parts.iter().any(|p| p.slot == s);
    // underwear alone is not a bottom
    let bottom = |o: &Outfit| o.parts.iter().any(|p| p.slot == "bottom" && !item_word(&p.drawable).starts_with("undies"));
    let dressed = |o: &Outfit| has(o, "full") || (has(o, "top") || has(o, "outer")) && bottom(o);
    if l.outfits.first().is_some_and(|o| !dressed(o)) {
        // of the dressed ones, the first with shoes when one has them
        let pick = l.outfits.iter().position(|o| dressed(o) && has(o, "feet")).or_else(|| l.outfits.iter().position(dressed));
        if let Some(i) = pick {
            let o = l.outfits.remove(i);
            l.outfits.insert(0, o);
            let say = "The first listed outfit has no clothes in the data read here, so the first dressed one is shown first.";
            l.note = Some(match l.note.take() {
                Some(n) => format!("{n} {say}"),
                None => say.to_string(),
            });
        }
    }
    l
}

fn look_uncached(game_root: &Path, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Result<Look, String> {
    let t = models(game_root)?;
    if let Some(row) = t.by_model.get(&model_hash(model)) {
        return look_row(t, a, ix, model, row, false);
    }
    // listed under another model name: the models whose wardrobe names this
    // character's head, and of their outfits those that wear it
    let rows = rows_by_head(t, ix, model);
    let mut out: Option<Look> = None;
    let mut last_err = None;
    for row in rows {
        match look_row(t, a, ix, model, row, true) {
            Ok(l) => match &mut out {
                Some(o) => o.outfits.extend(l.outfits.into_iter().filter(|x| !o.outfits.iter().any(|y| y.id == x.id)).collect::<Vec<_>>()),
                None => out = Some(l),
            },
            Err(e) => last_err = Some(e),
        }
    }
    if let Some(l) = out {
        return Ok(l);
    }
    // A clothing set that another model's wardrobe wears (`cs_roxy` ->
    // `cs_nastydimez_roxyrashad`)
    if let Some(l) = look_by_parts(t, a, ix, model) {
        return Ok(l);
    }
    // The ped model table names a model after this character: `cs_lucia`
    // -> the one model whose character name is joaat("lucia"). That model's
    // outfits, with this character's own head when it has one.
    if let Some(l) = look_by_alias(t, a, ix, model) {
        return Ok(l);
    }
    // The character casting table in data.rpf maps the character's short name
    // to a listed model id (`cs_mischa` -> `cs_mattia`, `cs_blair` -> a
    // shared model).
    if let Some(l) = look_by_cast(game_root, t, a, ix, model) {
        return Ok(l);
    }
    // A head no wardrobe names: the character whose head has the nearest shape
    if let Some(l) = look_by_head_shape(t, a, ix, model) {
        return Ok(l);
    }
    // no outfit data at all (cutscene-only models): its own parts, or for a
    // head with nothing to wear, stand-in clothes
    own_look(a, ix, model)
        .or_else(|| look_stand_in(t, a, ix, model))
        .ok_or_else(|| last_err.unwrap_or_else(|| format!("{model} is not in the game's outfit list, and no wardrobe names its head")))
}

/// Stand-in clothes for a character that is only a head (`cs_connie`,
/// `cs_vern`): nothing in the files says what it wears, so it is shown in
/// the outfits of the listed model whose head is nearest in shape, among
/// the heads of the same fit and ethnicity code (and the same age letter,
/// `_m` / `_o` / `_y` / `_k`, when there are enough), crowd heads included.
/// The character keeps its own head, eyes, hair and other parts of its own
/// (Connie's bandana, Mischa's piercing), each in place of the stand-in's
/// part of the same slot. The note says it is a stand-in.
fn look_stand_in(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let drs = crate::outfit::dedupe(ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| {
        let n = e.name.as_ref()?.to_ascii_lowercase();
        (item_word(&n) == "head" && !n.contains("_eye") && !n.contains("_earring")).then_some((n, e))
    }));
    let own_p = format!("{model}_head_");
    let Some((own_name, own_e)) = drs.iter().find(|(n, _)| n.starts_with(&own_p)) else {
        return look_stand_in_hair(t, a, ix, model);
    };
    // "head_fr1_lat_" and the age letter after the number
    let tail = &own_name[own_name.rfind("head_")?..];
    let seg: Vec<&str> = tail.split('_').collect();
    let code = format!("{}_{}_{}_", seg.first()?, seg.get(1)?, seg.get(2)?);
    let age = seg.get(4).copied().unwrap_or("");
    let age_of = |n: &str| n.rfind("head_").and_then(|i| n[i..].split('_').nth(4).map(str::to_string)).unwrap_or_default();
    let listed = |n: &String| t.heads.contains_key(&joaat(n)) || t.heads.contains_key(&joaat(n.trim_end_matches("_full")));
    let mut cands: Vec<(&String, &&crate::scan::Entry)> = drs.iter().filter(|(n, _)| n.contains(&code) && !n.starts_with(&own_p) && listed(n)).collect();
    if cands.iter().filter(|(n, _)| age_of(n) == age).count() >= 5 {
        cands.retain(|(n, _)| age_of(n) == age);
    }
    let own = mesh_points(a, own_e)?;
    let own: Vec<[f32; 3]> = own.into_iter().step_by(5).collect();
    let mut dist: Vec<(f32, &String)> = cands
        .par_iter()
        .filter_map(|(n, e)| {
            let p: Vec<[f32; 3]> = mesh_points(a, e)?.into_iter().step_by(2).collect();
            if p.len() < 1000 {
                return None;
            }
            let sum: f32 = own.iter().map(|q| p.iter().map(|r| (q[0] - r[0]).powi(2) + (q[1] - r[1]).powi(2) + (q[2] - r[2]).powi(2)).fold(f32::MAX, f32::min).sqrt()).sum();
            Some((sum / own.len() as f32, *n))
        })
        .collect();
    dist.sort_by(|x, y| x.0.total_cmp(&y.0));
    // the character's own parts besides the head: eyes, hair, accessories
    let own_parts: Vec<String> = crate::outfit::outfit_options(ix, model).into_iter().map(|o| o.name).filter(|n| n != own_name && !n.contains("_eyecap")).collect();
    let own_eyes = own_parts.iter().find(|n| n.starts_with(&own_p) && n.contains("_eyes")).cloned();
    // one per slot, the first in name order (a hair has `_m` / `_p` forms)
    let mut extras: Vec<&String> = Vec::new();
    for n in own_parts.iter().filter(|n| !n.starts_with(&own_p)) {
        if !extras.iter().any(|x| slot_of(x) == slot_of(n)) {
            extras.push(n);
        }
    }
    for (d, head) in &dist {
        // the listed models whose wardrobe names this head
        let res: Vec<u64> = [head.as_str(), head.trim_end_matches("_full")].iter().flat_map(|n| t.heads.get(&joaat(n)).cloned().unwrap_or_default()).collect();
        // a model with everyday clothes (not only swimwear, diving gear or nothing)
        let Some(mut l) = t.by_model.values().filter(|r| res.contains(&r.resource)).find_map(|row| look_row(t, a, ix, model, row, false).ok().filter(|l| l.outfits.iter().any(everyday))) else { continue };
        // everyday outfits first, of those the ones that wear this head
        l.outfits.sort_by_key(|o| (!everyday(o), !o.parts.iter().any(|p| &p.drawable == *head)));
        for o in &mut l.outfits {
            for p in &mut o.parts {
                if p.slot == "head" {
                    p.drawable = own_name.clone();
                    p.skins.clear();
                    p.found_by = "own";
                } else if p.slot == "eyes" {
                    if let Some(e) = &own_eyes {
                        p.drawable = e.clone();
                        p.skins.clear();
                        p.found_by = "own";
                    }
                }
            }
            for x in &extras {
                let slot = slot_of(x);
                let strands = is_strand_word(item_word(x));
                o.parts.retain(|p| p.slot != slot);
                o.parts.push(LookPart { decorations: vec![], skin_tone: None, skin_overlays: vec![], rig_presets: vec![], rig_asset_guids: vec![], strands, slot, drawable: (*x).clone(), item: String::new(), state: None, guid: strands.then(|| format!("{:016x}", crate::meta7a::asset_id(x))), tint: None, colour: None, colour_tag: None, hair_preset: None, hair_colour_set: None, material_map_preset: None, layer_set: None, skin_from: None, preset_colours: vec![], preset: None, tex_remap: vec![], skins: vec![], found_by: "own", category: None, layer: None, hides: vec![], hides_sub: vec![], hair_state: None, state_guids: vec![] });
            }
        }
        l.other_variations.clear();
        let other = crate::outfit::outfit_prefix(head).unwrap_or_else(|| head.to_string());
        let who = t.by_model.iter().find(|(_, r)| r.resource == l_resource(&l)).map(|(h, _)| model_names(&crate::export::game_root(a)).ok().and_then(|m| m.names.get(h).cloned()).unwrap_or_else(|| format!("ped_0x{h:08x}")));
        l.note = Some(format!(
            "Stand-in clothes: the game files give {model} only a head, and nothing links it to an outfit. It is shown in the outfits of {} (whose head {other} is nearest in shape, {:.1} mm mean distance), with its own head{}. Not the character's real clothes.",
            who.unwrap_or_else(|| "the model".into()),
            d * 1000.0,
            if extras.is_empty() { String::new() } else { format!(" and parts ({})", extras.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
        ));
        l.model = model.to_string();
        return Some(l);
    }
    None
}

/// Stand-in for a character that is only a hair (`cs_byron_dugal`: a
/// mohawk): the first listed model of the hair's fit (in model hash order)
/// with an everyday outfit that wears a hair of the same item word
/// (`hairmohawk`), or failing that the first with an everyday outfit. That
/// model's outfits and head, with this character's own hair in place of
/// the model's.
fn look_stand_in_hair(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let own: Vec<String> = crate::outfit::outfit_options(ix, model).into_iter().map(|o| o.name).collect();
    let hair = own.iter().find(|n| slot_of(n) == "hair")?.clone();
    let fit = hair.split('_').find(|x| crate::outfit::is_fit(x))?.to_string();
    let word = item_word(&hair).to_string();
    let wears = |o: &Outfit| o.parts.iter().any(|p| p.slot == "hair" && item_word(&p.drawable) == word);
    let mut rows: Vec<(&u32, &ModelRow)> = t.by_model.iter().collect();
    rows.sort_by_key(|(h, _)| **h);
    let mut first: Option<(u32, Look)> = None;
    let mut best: Option<(u32, Look)> = None;
    for (h, row) in rows {
        let Ok(l) = look_row(t, a, ix, model, row, false) else { continue };
        if l.fit.as_deref() != Some(fit.as_str()) || !l.outfits.iter().any(everyday) {
            continue;
        }
        if l.outfits.iter().any(|o| everyday(o) && wears(o)) {
            best = Some((*h, l));
            break;
        }
        if first.is_none() {
            first = Some((*h, l));
        }
    }
    let matched = best.is_some();
    let (h, mut l) = best.or(first)?;
    l.outfits.sort_by_key(|o| (!everyday(o), !wears(o)));
    for o in &mut l.outfits {
        o.parts.retain(|p| p.slot != "hair");
        o.parts.push(LookPart { decorations: vec![], skin_tone: None, skin_overlays: vec![], rig_presets: vec![], rig_asset_guids: vec![], strands: true, slot: "hair".into(), drawable: hair.clone(), item: String::new(), state: None, guid: Some(format!("{:016x}", crate::meta7a::asset_id(&hair))), tint: None, colour: None, colour_tag: None, hair_preset: None, hair_colour_set: None, material_map_preset: None, layer_set: None, skin_from: None, preset_colours: vec![], preset: None, tex_remap: vec![], skins: vec![], found_by: "own", category: None, layer: None, hides: vec![], hides_sub: vec![], hair_state: None, state_guids: vec![] });
    }
    l.other_variations.clear();
    let who = model_names(&crate::export::game_root(a)).ok().and_then(|m| m.names.get(&h).cloned()).unwrap_or_else(|| format!("ped_0x{h:08x}"));
    l.note = Some(format!(
        "Stand-in: the game files give {model} only a hair ({hair}), no head, and nothing links it to an outfit. It is shown as {who}{}, with its own hair. Not the character's real head or clothes.",
        if matched { format!(", a model that wears a {word} hair too") } else { String::new() }
    ));
    l.model = model.to_string();
    Some(l)
}

/// An outfit of everyday clothes: a top (or outer layer) and a bottom, no
/// mask, no swimwear (`undies swimming`, `bra bikini`).
fn everyday(o: &Outfit) -> bool {
    let has = |s: &str| o.parts.iter().any(|p| p.slot == s);
    let swim = o.parts.iter().any(|p| ["undiesswimming", "brabikini", "undiesgstring", "shortsswim", "swimsuit"].contains(&item_word(&p.drawable)));
    (has("top") || has("outer")) && has("bottom") && !has("mask") && !swim
}

/// The wardrobe resource offset of a look (`packs.rpf@<hex>`).
fn l_resource(l: &Look) -> u64 {
    l.resource.rsplit('@').next().and_then(|h| u64::from_str_radix(h.split_whitespace().next().unwrap_or(""), 16).ok()).unwrap_or(0)
}

/// Vertex positions of a drawable's largest mesh.
/// Vertex positions of a drawable's largest mesh (RAGE model space).
pub fn mesh_points(a: &ArchiveInfo, e: &crate::scan::Entry) -> Option<Vec<[f32; 3]>> {
    let r = Resource::load(&a.path, e).ok()?;
    crate::headdelta::meshes(&r).into_iter().map(|m| m.0).max_by_key(|p| p.len())
}

/// True when a display-name alias character (e.g. a cutscene prefix mapped to
/// a playable protagonist model) should keep the base model's blendshape hero
/// head as default — exposing the alias's own non-blendshape variant head as an
/// alternate in `other_variations` — rather than replacing a full-blendshape
/// hero head with a 0-blendshape cutscene head.
fn should_prefer_base_head(is_display_alias: bool, base_has_nets: bool, own_has_nets: bool) -> bool {
    is_display_alias && base_has_nets && !own_has_nets
}

/// For a character the outfit list has under another model: the model
/// whose character name in the ped model table is this prefix without its
/// first word (`cs_lucia` -> "lucia" -> `player_story000_00`), when exactly
/// one model carries that name. The character's own head and eyes replace
/// the model's when it has them, except when a display-name alias's own head
/// lacks facial blendshapes while the base model's hero head has them (in
/// which case both heads are exposed, defaulting to the blendshape hero head).
fn look_by_alias(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let short = model.split_once('_')?.1;
    // the one model the table names after the character; else the listed
    // model this one is a variant of: a second head of the same person
    // (`hc_cs_chuck` -> `cs_chuck`) or the same person under a crowd-style
    // name (`u_f_o_rhonda` -> `cs_rhonda`)
    let by_name = match t.aliases.get(&joaat(short)).map(Vec::as_slice) {
        Some([target]) => Some((*target, short.to_string())),
        _ => None,
    };
    let is_display_alias = by_name.is_some();
    let variant = || {
        let words: Vec<&str> = model.split('_').collect();
        let mut c = Vec::new();
        if let Some(rest) = model.strip_prefix("hc_") {
            c.push(rest.to_string());
        }
        if words.len() >= 4 && words[0].len() == 1 && words[1].len() == 1 && words[2].len() == 1 {
            c.push(format!("cs_{}", words[3..].join("_")));
        }
        c.into_iter().find(|n| t.by_model.contains_key(&joaat(n))).map(|n| (joaat(&n), n))
    };
    let (target, short) = by_name.or_else(variant)?;
    let short = short.as_str();
    let row = t.by_model.get(&target)?;
    let mut l = look_row(t, a, ix, model, row, false).ok()?;
    let names: Vec<String> = ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase())).filter(|n| n.starts_with(&format!("{model}_head_"))).collect();
    let head = names.iter().filter(|n| !n.contains("_eye") && !n.contains("_earring")).min().cloned();
    let eyes = head.as_ref().and_then(|h| [format!("{}_eyes_full", h.trim_end_matches("_full")), format!("{}_eyes", h.trim_end_matches("_full"))].into_iter().find(|n| names.contains(n)));
    let was_head = l.outfits.first().and_then(|o| o.parts.iter().find(|p| p.slot == "head")).cloned();
    let was_eyes = l.outfits.first().and_then(|o| o.parts.iter().find(|p| p.slot == "eyes")).cloned();
    let was = was_head.as_ref().map(|p| crate::outfit::outfit_prefix(&p.drawable).unwrap_or_default()).unwrap_or_default();
    let prefer_base = match (&head, &was_head) {
        (Some(h), Some(base)) => should_prefer_base_head(
            is_display_alias,
            !crate::facegraph::nets_for_head(a, &base.drawable).is_empty(),
            !crate::facegraph::nets_for_head(a, h).is_empty(),
        ),
        _ => false,
    };
    let mut alt_parts: Vec<LookPart> = Vec::new();
    if prefer_base {
        if let (Some(h), Some(base)) = (&head, &was_head) {
            if base.drawable != *h {
                let mut alt_h = base.clone();
                alt_h.drawable = h.clone();
                alt_h.skins.clear();
                alt_h.found_by = "own";
                alt_parts.push(alt_h);
                if let (Some(e), Some(be)) = (&eyes, &was_eyes) {
                    if be.drawable != *e {
                        let mut alt_e = be.clone();
                        alt_e.drawable = e.clone();
                        alt_e.found_by = "own";
                        alt_parts.push(alt_e);
                    }
                }
            }
        }
    } else {
        if let (Some(h), Some(base)) = (&head, &was_head) {
            if base.drawable != *h {
                alt_parts.push(base.clone());
                if let (Some(e), Some(be)) = (&eyes, &was_eyes) {
                    if be.drawable != *e {
                        alt_parts.push(be.clone());
                    }
                }
            }
        }
        for o in &mut l.outfits {
            for p in &mut o.parts {
                match (p.slot.as_str(), &head, &eyes) {
                    ("head", Some(h), _) => {
                        p.drawable = h.clone();
                        p.skins.clear();
                        p.found_by = "own";
                    }
                    ("eyes", Some(_), Some(e)) => {
                        p.drawable = e.clone();
                        p.found_by = "own";
                    }
                    _ => {}
                }
            }
        }
    }
    if !alt_parts.is_empty() {
        l.other_variations.push(Outfit {
            id: "alt_head".into(),
            outfit_type: String::new(),
            scale: 1.0,
            label: "alternate head".into(),
            body_shape: None,
            body_preset_items: Vec::new(),
            parts: alt_parts,
            strand_colours: Vec::new(),
            strand_colour_families: Vec::new(),
            unresolved: Vec::new(),
            not_shown: Vec::new(),
            variations: Vec::new(),
        });
    }
    l.note = Some(match (&head, prefer_base) {
        (Some(h), true) => format!("{model} is not in the outfit list under its own name. The outfits and blendshape hero head of the model named after \"{short}\" ({was}) are shown; {h} is available as an alternate head in Parts."),
        (Some(_), false) => format!("{model} is not in the outfit list under its own name. The outfits of the model named after \"{short}\" ({was}) are shown with this character's own head."),
        (None, _) => format!("{model} has no head of its own and is not in the outfit list. The outfits and head of the model named after \"{short}\" ({was}) are shown."),
    });
    Some(l)
}

const PED_MODEL_INFO: u32 = 0xeb66_d086;
const PED_MODEL_ID: u32 = 0xe91f_a78e;
const CAST_TABLE: u32 = 0x0617_a7e1;
const CAST_ENTRIES: u32 = 0xa840_7c78;

fn parse_hex_u64(v: &serde_json::Value) -> Option<u64> {
    v.as_str().and_then(|s| u64::from_str_radix(s, 16).ok()).filter(|&x| x != 0)
}

/// Extract `model_id (e91fa78e u64) -> model_hash (Name u32)` from a decoded
/// `packs.rpf` ped model table PSO (`eb66d086`).
fn parse_model_ids(j: &serde_json::Value, out: &mut HashMap<u64, u32>) {
    let f = crate::meta7a::field_name;
    let id_key = f(PED_MODEL_ID);
    for (k, objs) in j["objects"].as_object().into_iter().flatten() {
        if !k.ends_with("eb66d086") {
            continue;
        }
        for o in objs.as_array().into_iter().flatten() {
            if let (Some(name), Some(id)) = (o["Name"].as_u64(), parse_hex_u64(&o[&id_key])) {
                out.insert(id, name as u32);
            }
        }
    }
}

/// Extract `joaat(character_name) -> (target_model_hash, shared_count)` from a
/// decoded `data.rpf` character-casting PSO (`0617a7e1` -> `a8407c78`),
/// joining each entry's 64-bit `Model` id through `model_ids`.
fn parse_cast_table(j: &serde_json::Value, model_ids: &HashMap<u64, u32>) -> HashMap<u32, (u32, usize)> {
    let f = crate::meta7a::field_name;
    let list_key = f(CAST_ENTRIES);
    let mut raw: Vec<(u32, u64)> = Vec::new();
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for (k, objs) in j["objects"].as_object().into_iter().flatten() {
        if !k.ends_with("0617a7e1") {
            continue;
        }
        for o in objs.as_array().into_iter().flatten() {
            for ent in o[&list_key].as_array().into_iter().flatten() {
                if let (Some(key), Some(mid)) = (ent["key"].as_u64(), parse_hex_u64(&ent["value"]["Model"])) {
                    raw.push((key as u32, mid));
                    *counts.entry(mid).or_insert(0) += 1;
                }
            }
        }
    }
    let mut out = HashMap::new();
    for (key, mid) in raw {
        if let Some(&target) = model_ids.get(&mid) {
            out.entry(key).or_insert((target, counts[&mid]));
        }
    }
    out
}

/// Look up a character's short-name hash in the character-casting table of
/// `data.rpf` (`0617a7e1`) joined with the ped model table of `packs.rpf`
/// (`eb66d086`): `joaat(short_name) -> (model_hash, shared_count)`. Loaded
/// lazily only when a character is absent from the outfit list and ped alias
/// table; does not cache an empty result so indexing `data.rpf` mid-session
/// takes effect without a restart.
fn character_cast_entry(game_root: &Path, packs: &Path, ix: &ArchiveIndex, key: u32) -> Option<(u32, usize)> {
    static CAST: Mutex<Option<HashMap<u32, (u32, usize)>>> = Mutex::new(None);
    if let Some(m) = CAST.lock().unwrap().as_ref() {
        return m.get(&key).copied();
    }
    let work = crate::names::work_dir()?;
    let ixp = crate::scan::index_path(&work.join("index"), "data.rpf");
    let dix = crate::scan::load_index(&ixp).ok()?;
    let mut model_ids: HashMap<u64, u32> = HashMap::new();
    for e in ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso) {
        let Ok(b) = crate::scan::read_entry(packs, e) else { continue };
        if !b.windows(4).any(|w| w == PED_MODEL_INFO.to_le_bytes() || w == PED_MODEL_INFO.to_be_bytes()) {
            continue;
        }
        if let Some(p) = crate::pso::parse(&b) {
            parse_model_ids(&p.to_json(), &mut model_ids);
        }
    }
    if model_ids.is_empty() {
        return None;
    }
    let data_path = game_root.join("data.rpf");
    let mut loaded = HashMap::new();
    for e in dix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso && e.usize >= 1 << 16) {
        let Ok(b) = crate::scan::read_entry(&data_path, e) else { continue };
        if !b.windows(4).any(|w| w == CAST_TABLE.to_le_bytes() || w == CAST_TABLE.to_be_bytes()) {
            continue;
        }
        if let Some(p) = crate::pso::parse(&b) {
            let m = parse_cast_table(&p.to_json(), &model_ids);
            if !m.is_empty() {
                loaded = m;
                break;
            }
        }
    }
    if loaded.is_empty() {
        return None;
    }
    let hit = loaded.get(&key).copied();
    *CAST.lock().unwrap() = Some(loaded);
    hit
}

/// For a character absent from the outfit list whose short name is cast to a
/// listed model in `data.rpf`'s character-casting table (`0617a7e1`): that
/// model's outfits, with this character's own head, eyes, and extra parts
/// (such as `cs_mischa` -> `cs_mattia` and `cs_blair` -> its cast model).
fn look_by_cast(game_root: &Path, t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let short = model.split_once('_')?.1;
    let (target, shared) = character_cast_entry(game_root, &a.path, ix, joaat(short))?;
    let row = t.by_model.get(&target)?;
    let mut l = look_row(t, a, ix, model, row, false).ok()?;
    let own_p = format!("{model}_head_");
    let head = crate::outfit::dedupe(ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| {
        let n = e.name.as_ref()?.to_ascii_lowercase();
        (n.starts_with(&own_p) && item_word(&n) == "head" && !n.contains("_eye") && !n.contains("_earring")).then_some((n, e))
    }))
    .into_iter()
    .map(|(n, _)| n)
    .min();
    let own_parts: Vec<String> = crate::outfit::outfit_options(ix, model)
        .into_iter()
        .map(|o| o.name)
        .filter(|n| head.as_deref() != Some(n.as_str()) && !n.contains("_eyecap"))
        .collect();
    let own_eyes = own_parts.iter().find(|n| n.starts_with(&own_p) && n.contains("_eyes")).cloned();
    let mut extras: Vec<&String> = Vec::new();
    for n in own_parts.iter().filter(|n| !n.starts_with(&own_p)) {
        if !extras.iter().any(|x| slot_of(x) == slot_of(n)) {
            extras.push(n);
        }
    }
    for o in &mut l.outfits {
        for p in &mut o.parts {
            if p.slot == "head" {
                if let Some(h) = &head {
                    p.drawable = h.clone();
                    p.skins.clear();
                    p.found_by = "own";
                }
            } else if p.slot == "eyes" {
                if let Some(e) = &own_eyes {
                    p.drawable = e.clone();
                    p.skins.clear();
                    p.found_by = "own";
                }
            }
        }
        for x in &extras {
            let slot = slot_of(x);
            let strands = is_strand_word(item_word(x));
            o.parts.retain(|p| p.slot != slot);
            o.parts.push(LookPart {
                decorations: vec![],
                skin_tone: None,
                skin_overlays: vec![],
                rig_presets: vec![],
                rig_asset_guids: vec![],
                strands,
                slot,
                drawable: (*x).clone(),
                item: String::new(),
                state: None,
                guid: strands.then(|| format!("{:016x}", crate::meta7a::asset_id(x))),
                tint: None,
                colour: None,
                colour_tag: None,
                hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
                layer_set: None,
                skin_from: None,
                preset_colours: vec![],
                preset: None,
                tex_remap: vec![],
                skins: vec![],
                found_by: "own",
                category: None,
                layer: None,
                hides: vec![],
                hides_sub: vec![],
                hair_state: None,
                state_guids: vec![],
            });
        }
    }
    l.other_variations.clear();
    l.model = model.to_string();
    let who = model_names(game_root).ok().and_then(|m| m.names.get(&target).cloned()).unwrap_or_else(|| format!("ped_0x{target:08x}"));
    let extra_str = if extras.is_empty() {
        String::new()
    } else {
        format!(" and parts ({})", extras.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))
    };
    let own_str = match head {
        Some(_) => format!("this character's own head{extra_str}"),
        None => format!("this character's own parts{extra_str}"),
    };
    l.note = Some(if shared > 3 {
        format!("{model} is not in the outfit list under its own name. The character casting table maps \"{short}\" to {who} (a shared model used by {shared} characters), so that model's outfits are shown with {own_str}.")
    } else {
        format!("{model} is not in the outfit list under its own name. The character casting table maps \"{short}\" to {who}, so {who}'s outfits are shown with {own_str}.")
    });
    Some(l)
}

/// For a character prefix the outfit list does not have, whose own parts
/// a listed model's wardrobe names (`Models::parts`): that model's outfits,
/// those that wear this prefix's parts first. `cs_roxy` is a head-less set
/// of clothes; `cs_nastydimez_roxyrashad` wears them.
fn look_by_parts(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let p = format!("{model}_");
    let own: HashSet<String> = ix
        .entries
        .iter()
        .filter(|e| e.rtype.as_deref() == Some("dr"))
        .filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase()))
        .filter(|n| n.starts_with(&p) && crate::outfit::outfit_prefix(n).as_deref() == Some(model))
        .collect();
    let mut res: Vec<u64> = own.iter().flat_map(|n| t.parts.get(&crate::meta7a::asset_id(n)).cloned().unwrap_or_default()).collect();
    res.sort();
    res.dedup();
    // of the models in those resources, the one with most outfits wearing these parts
    let wears = |o: &Outfit| o.parts.iter().filter(|x| own.contains(&x.drawable)).count();
    // A model counts as wearing this set when an outfit wears the prefix's
    // own head, or (for a head-less set such as cs_roxy) two of its parts.
    // One shared accessory is not enough: a crowd ped wears
    // cs_mischa_piercing with a generic head.
    let heads: HashSet<&String> = own.iter().filter(|n| n.contains("_head_")).collect();
    let is_set = |o: &Outfit| if heads.is_empty() { wears(o) >= 2 } else { o.parts.iter().any(|x| heads.contains(&x.drawable)) };
    let names = model_names(&crate::export::game_root(a)).ok();
    let mut best: Option<(usize, Look, String)> = None;
    for (h, row) in t.by_model.iter().filter(|(_, r)| res.contains(&r.resource)) {
        let Ok(l) = look_row(t, a, ix, model, row, false) else { continue };
        let n = l.outfits.iter().filter(|o| is_set(o)).count();
        if n > 0 && best.as_ref().is_none_or(|b| n > b.0) {
            let name = names.and_then(|m| m.names.get(h).cloned()).unwrap_or_else(|| format!("ped_0x{h:08x}"));
            best = Some((n, l, name));
        }
    }
    let (_, mut l, other) = best?;
    // stable: the outfits that wear most of this prefix's parts first
    l.outfits.sort_by_key(|o| std::cmp::Reverse(wears(o)));
    l.model = model.to_string();
    l.note = Some(format!("{model} is not in the outfit list. Its parts are worn by the outfits of {other}, so that model's outfits are shown, those with these parts first."));
    Some(l)
}

/// For a character whose head no wardrobe names (`cs_lucia`): the outfits
/// of the character whose head has the nearest shape, worn with this
/// character's own head. Candidates are the heads of the same fit and
/// ethnicity code (`_head_fr1_lat_`) that a wardrobe names. The match
/// counts only when it stands out: the nearest head is at most 0.6 of the
/// candidates' median distance, among at least five. At 0.8 it linked
/// unrelated people (`cs_vern` to `cs_kai` at 0.69, `hc_jasonsmom` to a
/// hotel guest at 0.75), so the bar is where only `u_m_m_deal_dook` ->
/// `cs_dook` (0.52) passes. A shape match is evidence, not a stored link;
/// the look says so.
fn look_by_head_shape(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let drs = crate::outfit::dedupe(ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| {
        let n = e.name.as_ref()?.to_ascii_lowercase();
        (item_word(&n) == "head" && !n.contains("_eye") && !n.contains("_earring")).then_some((n, e))
    }));
    let own_p = format!("{model}_head_");
    let (own_name, own_e) = drs.iter().find(|(n, _)| n.starts_with(&own_p))?;
    // "_head_fr1_lat_"
    let i = own_name.find("_head_")?;
    let code: String = own_name[i..].split('_').take(4).collect::<Vec<_>>().join("_") + "_";
    let own = mesh_points(a, own_e)?;
    let own: Vec<[f32; 3]> = own.into_iter().step_by(5).collect();
    let cands: Vec<(&String, &&crate::scan::Entry)> = drs.iter().filter(|(n, _)| n.contains(&code) && !n.starts_with(&own_p) && (t.heads.contains_key(&joaat(n)) || t.heads.contains_key(&joaat(n.trim_end_matches("_full"))))).collect();
    let mut dist: Vec<(f32, &String)> = cands
        .par_iter()
        .filter_map(|(n, e)| {
            let p: Vec<[f32; 3]> = mesh_points(a, e)?.into_iter().step_by(2).collect();
            if p.len() < 1000 {
                return None;
            }
            let sum: f32 = own.iter().map(|q| p.iter().map(|r| (q[0] - r[0]).powi(2) + (q[1] - r[1]).powi(2) + (q[2] - r[2]).powi(2)).fold(f32::MAX, f32::min).sqrt()).sum();
            Some((sum / own.len() as f32, *n))
        })
        .collect();
    dist.sort_by(|x, y| x.0.total_cmp(&y.0));
    if dist.len() < 5 {
        return None;
    }
    let median = dist[dist.len() / 2].0;
    // the nearest head that stands out and whose character has outfits
    for (d, name) in dist.iter().take(1).filter(|(d, _)| *d <= 0.6 * median) {
        let Some(other) = crate::outfit::outfit_prefix(name) else { continue };
        let Ok(mut l) = look_uncached_listed(t, a, ix, &other) else { continue };
        let own_eyes = [format!("{}_eyes_full", own_name.trim_end_matches("_full")), format!("{}_eyes", own_name.trim_end_matches("_full"))].into_iter().find(|n| ix.entries.iter().any(|e| e.name.as_ref().is_some_and(|x| x.eq_ignore_ascii_case(n))));
        for o in &mut l.outfits {
            for p in &mut o.parts {
                if p.slot == "head" {
                    p.drawable = own_name.clone();
                    p.skins.clear();
                    p.found_by = "own";
                } else if p.slot == "eyes" {
                    if let Some(e) = &own_eyes {
                        p.drawable = e.clone();
                        p.found_by = "own";
                    }
                }
            }
        }
        l.other_variations.clear();
        l.note = Some(format!("{model} is not in the outfit data. Its head is nearest in shape to the head of {other} ({:.1} mm mean distance; the median over {} heads of that kind is {:.1} mm), so that character's outfits are shown with this head. A shape match, not a stored link.", d * 1000.0, dist.len(), median * 1000.0));
        l.model = model.to_string();
        return Some(l);
    }
    None
}

/// The outfits of a character by its stored links only (model name, or a
/// wardrobe that names its head).
fn look_uncached_listed(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Result<Look, String> {
    if let Some(row) = t.by_model.get(&joaat(model)) {
        return look_row(t, a, ix, model, row, false);
    }
    rows_by_head(t, ix, model).into_iter().find_map(|row| look_row(t, a, ix, model, row, true).ok()).ok_or_else(|| "no outfits".to_string())
}

/// A look made of a character's own drawables, for models the outfit data
/// does not cover (`cs_lucia`, `cs_ghost`): one part per slot as
/// `outfit::outfit_options` picks them, its own hair placeholders, and the
/// whole skin meshes of the head's fit when it has clothes of its own but no
/// body. None for a head on its own (crowd heads): no data says what goes
/// under it.
fn own_look(a: &ArchiveInfo, ix: &ArchiveIndex, model: &str) -> Option<Look> {
    let opts = crate::outfit::outfit_options(ix, model);
    let names: HashSet<String> = ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase())).collect();
    let exists = |n: &str| names.contains(n);
    let mut parts: Vec<LookPart> = Vec::new();
    let plain = |slot: String, drawable: String, found_by: &'static str| LookPart { decorations: vec![], skin_tone: None, skin_overlays: vec![], rig_presets: vec![], rig_asset_guids: vec![], strands: is_strand_word(item_word(&drawable)), slot, drawable, item: String::new(), state: None, guid: None, tint: None, colour: None, colour_tag: None, hair_preset: None, hair_colour_set: None, material_map_preset: None, layer_set: None, preset_colours: vec![], preset: None, tex_remap: vec![], skins: vec![], found_by, category: None, layer: None, hides: vec![], hides_sub: vec![], hair_state: None, skin_from: None, state_guids: vec![] };
    for o in opts.iter().filter(|o| o.default || is_strand_word(item_word(&o.name))) {
        let slot = slot_of(&o.name);
        // one hair, one beard …: the first of each
        if slot == "eyecaps" || parts.iter().any(|p| p.slot == slot && p.strands) {
            continue;
        }
        parts.push(plain(slot, o.name.clone(), "own"));
    }
    let head = parts.iter().find(|p| p.slot == "head")?;
    let fit = head.drawable.split('_').find(|t| crate::outfit::is_fit(t)).map(str::to_string);
    let has = |s: &str| parts.iter().any(|p| p.slot == s);
    // enough clothes of its own to stand on a bare body
    let clothed = has("full") || ((has("top") || has("outer")) && has("bottom"));
    if !clothed {
        return None;
    }
    for (slot, w) in [("body upper", "hand"), ("body lower", "feet")] {
        if !parts.iter().any(|p| p.slot == slot) {
            if let Some(n) = fit.as_deref().and_then(|f| whole_body(w, f, &exists)) {
                parts.push(plain(slot.to_string(), n, "default"));
            }
        }
    }
    let main: Vec<String> = parts.iter().filter(|p| ["full", "outer", "top", "bottom"].contains(&p.slot.as_str())).map(|p| pretty(item_word(&p.drawable))).collect();
    Some(Look { model: model.to_string(), resource: format!("{} (own parts: the outfit data does not cover this model)", a.id), fit, outfits: vec![Outfit { id: String::new(), outfit_type: String::new(), scale: 0.0, label: format!("own parts: {}", main.join(", ")), body_shape: None, body_preset_items: vec![], parts, strand_colours: vec![], strand_colour_families: vec![], unresolved: vec![], not_shown: vec![], variations: vec![] }], other_variations: vec![], note: Some("The outfit data does not cover this model: it is shown in its own parts.".into()) })
}

/// The outfits of one model row. `own_head`: keep only the outfits whose
/// head is a drawable of `model` (the row was found through that head).
fn look_row(t: &Models, a: &ArchiveInfo, ix: &ArchiveIndex, model: &str, row: &ModelRow, own_head: bool) -> Result<Look, String> {
    static PRE: OnceLock<HashMap<u32, (String, String)>> = OnceLock::new();
    let work = crate::names::work_dir().ok_or("no work directory")?;
    let tu = tex_users(&work)?;
    let pre = PRE.get_or_init(|| crate::wardrobe::prefixes(ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::RageObj).filter_map(|e| e.name.as_deref())));
    let e = ix.entries.iter().find(|e| e.off == row.resource).ok_or("wardrobe resource not in the index")?;
    let r = Resource::load_meta(&a.path, e).map_err(|e| format!("{e:#}"))?;
    let m = Meta::parse(&r).ok_or("wardrobe resource is not a meta resource")?;
    let vars = crate::wardrobe::variations(&m, pre, tu, &a.id);
    let by_id: HashMap<&str, &Variation> = vars.iter().map(|v| (v.id.as_str(), v)).collect();
    let names: HashSet<String> = ix.entries.iter().filter(|e| e.rtype.as_deref() == Some("dr")).filter_map(|e| e.name.as_ref().map(|n| n.to_ascii_lowercase())).collect();
    let exists = |n: &str| names.contains(n);
    // An item's asset GUID is the name id (`meta7a::asset_id`) of its own
    // drawable, `_full` included (`shortswork_mr1_001_regular_mw_long_full`),
    // as for hair assets (`hairlink`).
    let by_guid: HashMap<u64, &String> = names.iter().map(|n| (crate::meta7a::asset_id(n), n)).collect();
    // GUIDs that name a drawable of a content pack (the anatomical inserts,
    // invisible underwear stand-ins …): `packparts`
    let packs = crate::packparts::get(&crate::export::game_root(a));
    let pack_name = |g: u64| packs.by_guid(g).and_then(|e| e.name.as_ref()).map(|n| n.to_ascii_lowercase());
    // an outfit with everything it includes (head set, body set, brows …)
    fn collect<'a>(v: &'a Variation, by_id: &HashMap<&str, &'a Variation>, seen: &mut HashSet<String>, out: &mut Vec<&'a Variation>) {
        if !seen.insert(v.id.clone()) {
            return;
        }
        out.push(v);
        for i in &v.includes {
            if let Some(n) = by_id.get(i.as_str()) {
                collect(n, by_id, seen, out);
            }
        }
    }
    let mut fit: Option<String> = None;
    let mut flat: Vec<(&(u32, u32, f32), Vec<&Variation>)> = Vec::new();
    for o in &row.outfits {
        let Some(v) = by_id.get(format!("{:08x}", o.0).as_str()) else { continue };
        let mut vs = Vec::new();
        collect(v, &by_id, &mut HashSet::new(), &mut vs);
        if fit.is_none() {
            fit = vs.iter().flat_map(|v| &v.parts).filter_map(|p| p.named.as_deref()).filter(|n| item_word(n) == "head").find_map(|n| n.split('_').find(|t| crate::outfit::is_fit(t)).map(str::to_string));
        }
        flat.push((o, vs));
    }
    if flat.is_empty() {
        return Err(format!("none of the {} outfits of {model} is in its wardrobe resource", row.outfits.len()));
    }
    // The model's own head, for outfits whose head item does not resolve
    // (`cs_maleek_rivers`: the item names nothing found, and the texture
    // link then picked another head's eyes).
    let self_head = names.iter().filter(|n| n.starts_with(&format!("{model}_head_")) && !n.contains("_eye") && !n.contains("_earring")).min().cloned();
    if fit.is_none() {
        fit = self_head.as_deref().and_then(|n| n.split('_').find(|t| crate::outfit::is_fit(t)).map(str::to_string));
    }
    // garment preset colours (the clothing material library of data.rpf)
    static PRESETS: OnceLock<Option<crate::matlib::Index>> = OnceLock::new();
    let presets = PRESETS.get_or_init(|| crate::matlib::Index::load_or_build(&crate::export::Workspace::new(crate::export::game_root(a), &work)).ok()).as_ref();
    // Items whose own textures find no model: the answer of another
    // wardrobe's item with the same asset GUID. Built only when needed.
    // The wardrobe's variations that no listed outfit reaches (alternative
    // garments, unused sets), each on its own. Not when the wardrobe was
    // found through this character's head: it is another model's.
    let reached: HashSet<&str> = flat.iter().flat_map(|(_, vs)| vs.iter()).map(|v| v.id.as_str()).collect();
    // Nor when another listed model keeps its outfits in the same resource.
    let shared = t.by_model.values().filter(|r| r.resource == row.resource).count() > 1;
    let extra: Vec<&Variation> = if own_head || shared { vec![] } else { vars.iter().filter(|v| !reached.contains(v.id.as_str())).collect() };
    let n_listed = flat.len();
    let mut flat: Vec<(Option<&(u32, u32, f32)>, Vec<&Variation>)> = flat.into_iter().map(|(o, vs)| (Some(o), vs)).collect();
    flat.extend(extra.into_iter().map(|v| (None, vec![v])));
    let needs_assets = flat.iter().flat_map(|(_, vs)| vs.iter()).flat_map(|v| &v.parts).any(|p| p.guid.is_some() && choose(p, fit.as_deref(), &exists).is_none());
    let assets = if needs_assets { asset_drawables(a, ix).ok() } else { None };
    let mut outfits = Vec::new();
    let mut other_variations = Vec::new();
    // Skin decorations (tattoos, makeup, body marks) and garment prints (shirt
    // logos, patches, patterns): every item of the outfit's variations can list
    // some. Skin decorations go on the part with the matching item category or
    // skin slot; garment prints go on the item that lists them (when present in
    // `parts` with a compatible category), else on the part with the matching
    // item category.
    let game_root = crate::export::game_root(a);
    let decorations = crate::peddeco::get(&game_root);
    let overlays = crate::skinoverlay::get(&game_root);
    let assign_decorations = |parts: &mut Vec<LookPart>, cats: &HashMap<String, u32>, vs: &[&Variation]| {
        if let Some(cat) = decorations {
            // a name is a record or a set of records ([`crate::peddeco::SET`])
            let mut seen = HashSet::new();
            for vp in vs.iter().flat_map(|v| &v.parts) {
                for h in vp.decorations.iter().filter_map(|n| u32::from_str_radix(n, 16).ok()) {
                    for d in cat.records(h).into_iter().filter(|d| seen.insert(d.name)) {
                        let at = if let Some(slot) = crate::peddeco::skin_slot(d.category) {
                            parts.iter().position(|p| cats.get(&p.drawable) == Some(&d.category)).or_else(|| parts.iter().position(|p| p.slot == slot))
                        } else {
                            (!vp.item.is_empty())
                                .then(|| parts.iter().position(|p| p.item == vp.item && (d.category == 0 || cats.get(&p.drawable) == Some(&d.category))))
                                .flatten()
                                .or_else(|| (d.category != 0).then(|| parts.iter().position(|p| cats.get(&p.drawable) == Some(&d.category))).flatten())
                        };
                        if let Some(i) = at {
                            parts[i].decorations.push(format!("{:08x}", d.name));
                        }
                    }
                }
            }
        }
        // Skin-overlay presets (`skinoverlay::TAG`, e.g. areolae/nipples,
        // genital tinting, freckles, moles): carried by wardrobe items or
        // variations and routed to matching skin parts by body zone (0 = head,
        // 1 = body upper + nipples, 2 = body lower + genitals).
        if let Some(ov_tab) = overlays {
            let ov_key = format!("{:08x}", crate::skinoverlay::TAG);
            let op_key = format!("{:08x}", crate::skinoverlay::OPACITY_KEY);
            let mut seen_ov = HashSet::new();
            let pair_tags = |tags: &std::collections::BTreeMap<String, Vec<String>>| -> Vec<(String, f32)> {
                let Some(presets) = tags.get(&ov_key) else { return Vec::new() };
                let ops = tags.get(&op_key);
                presets
                    .iter()
                    .enumerate()
                    .map(|(i, hex)| {
                        let pct = ops
                            .and_then(|v| v.get(i).or_else(|| v.first()))
                            .and_then(|s| s.parse::<f32>().ok())
                            .map_or(1.0, |p| (p / 100.0).clamp(0.0, 1.0));
                        (hex.clone(), pct)
                    })
                    .collect()
            };
            let raw_ovs = vs.iter().flat_map(|v| {
                v.parts
                    .iter()
                    .flat_map(|p| pair_tags(&p.tags))
                    .chain(pair_tags(&v.tags))
            });
            for (hex, opacity) in raw_ovs {
                if opacity <= 0.0 {
                    continue;
                }
                let Ok(h) = u32::from_str_radix(&hex, 16) else { continue };
                if !seen_ov.insert(h) {
                    continue;
                }
                let zones = ov_tab.zones_of(h);
                if zones.is_empty() {
                    continue;
                }
                let hex_norm = format!("{h:08x}");
                for p in parts.iter_mut() {
                    if let Some(z) = crate::hairtone::part_skin_zone(&p.drawable, &p.slot) {
                        if zones.contains(&z) {
                            p.skin_overlays.push((hex_norm.clone(), opacity));
                        }
                    }
                }
            }
        }
        // the skin tone: the first item (a skin-tone item) or variation (the
        // kit) that names one
        let key = format!("{:08x}", crate::peddeco::SKIN_TONE_TAG);
        let tone = vs.iter().find_map(|v| v.parts.iter().find_map(|p| p.tags.get(&key)).or_else(|| v.tags.get(&key))).and_then(|t| t.first().cloned());
        for p in parts.iter_mut().filter(|p| !p.decorations.is_empty() || !p.skin_overlays.is_empty()) {
            p.skin_tone = tone.clone();
        }
    };
    for (o, vs) in flat {
        let mut cats: HashMap<String, u32> = HashMap::new();
        // the item state the outfit asks of each part (hex)
        let mut worn_states: HashMap<String, String> = HashMap::new();
        let listed = o.is_some();
        let mut parts: Vec<LookPart> = Vec::new();
        let mut unresolved = Vec::new();
        let mut not_shown = Vec::new();
        // the game applies the kits in include order (each kit's items
        // gathered from its own parent chain in key order) and sets each rig
        // input to the item's value, so a later item wins
        let (body_shape, body_preset_items) = collect_body_preset_items(&vs, |h| crate::bodyshape::item_sets_body_shape(&game_root, h));
        let mut strand_colours: Vec<(String, String)> = Vec::new();
        let mut strand_colour_families: Vec<(String, String)> = Vec::new();
        for v in &vs {
            for p in &v.parts {
                if let Some(c) = p.strand_colour.clone() {
                    if !strand_colours.iter().any(|x| x.0 == c.0) {
                        if let Some(fam) = p.strand_colour_family.clone() {
                            strand_colour_families.push((c.0.clone(), fam));
                        }
                        strand_colours.push(c);
                    }
                }
            }
            for p in &v.parts {
                let by_asset = || Some((assets?.pick(p.guid.as_deref()?, fit.as_deref(), &exists)?, "asset id"));
                // The drawable the GUID names, first: the texture and name
                // matches below pick a sibling variant (open / closed
                // jacket, hood up / down, another piercing) for about one
                // item in eight. Not for a head: its GUID names the base
                // head template (`head_mr1_base_000_m_full`); the face is
                // the head the item names.
                let own = || guid_drawable(p.guid.as_deref()?, |g| by_guid.get(&g).map(|n| (*n).clone()), &pack_name);
                if let Some(n) = p.guid.as_deref().and_then(|g| first_person_drawable(g, |g| by_guid.get(&g).map(|n| (*n).clone()), &pack_name)) {
                    not_shown.push(format!("{} (first person only: the item names {n})", p.item));
                    continue;
                }
                let Some((drawable, found_by)) = own().or_else(|| choose(p, fit.as_deref(), &exists)).or_else(by_asset) else {
                    // items without textures or names are settings, not parts;
                    // a garment that names a model by GUID is a part whose
                    // model was not found
                    let garment = p.guid.as_ref().and(p.category.as_deref()).and_then(garment_category);
                    if let Some(why) = not_shown_reason(p, &by_guid) {
                        not_shown.push(format!("{} ({why})", p.item));
                    } else if let Some(g) = garment {
                        unresolved.push(format!("{} ({g}: its model is not found)", p.item));
                    } else if p.named.is_some() || !p.candidates.is_empty() {
                        unresolved.push(format!("{} ({})", p.item, p.category.clone().unwrap_or_default()));
                    }
                    continue;
                };
                // an invisible stand-in draws nothing (Lucia's body-detail bra)
                if let Some(why) = invisible_reason(&drawable) {
                    not_shown.push(format!("{} ({why})", p.item));
                    continue;
                }
                let mut drawable = drawable;
                let slot = slot_of(&drawable);
                // The skin meshes come cut to the garment (`hand_fr1_000_tshirt_a02`);
                // which cut goes with which garment is not decoded, so the whole
                // one is used and the clothes cover it.
                if slot.starts_with("body ") && !slot.contains("hair") {
                    let w = item_word(&drawable);
                    if let Some(whole) = fit.as_deref().and_then(|f| whole_body(w, f, &exists)) {
                        drawable = whole;
                    }
                }
                // eye caps and hidden-polygon helpers are not shown
                if slot == "eyecaps" || slot.contains("hiddenpoly") || parts.iter().any(|x| x.drawable == drawable) {
                    continue;
                }
                let slot_is_hair = slot == "hair";
                cats.insert(drawable.clone(), p.category_hash);
                worn_states.insert(drawable.clone(), p.state.clone());
                let part_state = (!p.state.is_empty() && p.state != "00000000").then(|| p.state.clone());
                parts.push(LookPart { decorations: vec![], skin_tone: None, skin_overlays: vec![], rig_presets: p.rig_presets.clone(), rig_asset_guids: p.rig_asset_guids.clone(), strands: is_strand_word(item_word(&drawable)), slot, drawable, item: p.item.clone(), state: part_state, guid: p.guid.clone(), tint: p.tint.clone(), colour: p.colour, colour_tag: p.colour_tag, hair_preset: p.hair_preset.clone(), hair_colour_set: p.hair_colour_set.clone(), material_map_preset: p.material_map_preset.clone(), layer_set: p.layer_set.clone(), preset: p.preset.clone(), preset_colours: p.preset.as_deref().and_then(|h| presets?.colours(h)).map(|v| v.into_iter().map(|c| c.map(|c| [c[0], c[1], c[2]])).collect()).unwrap_or_default(), tex_remap: p.tex_remap.clone(), skins: p.skins.clone(), found_by, category: p.category.clone(), layer: p.layer.clone(), hides: p.hides.clone(), hides_sub: p.hides_sub.clone(), hair_state: None, skin_from: None, state_guids: if slot_is_hair { p.state_guids.clone() } else { vec![] } });
            }
        }
        let plain = |slot: &str, drawable: String, found_by: &'static str| LookPart { decorations: vec![], skin_tone: None, skin_overlays: vec![], rig_presets: vec![], rig_asset_guids: vec![], slot: slot.into(), drawable, item: String::new(), state: None, strands: false, guid: None, tint: None, colour: None, colour_tag: None, hair_preset: None, hair_colour_set: None, material_map_preset: None, layer_set: None, preset_colours: vec![], preset: None, tex_remap: vec![], skins: vec![], found_by, category: None, layer: None, hides: vec![], hides_sub: vec![], hair_state: None, skin_from: None, state_guids: vec![] };
        // another variation of the wardrobe: only what it holds itself
        if !listed {
            let main: Vec<String> = parts.iter().filter(|p| ["full", "outer", "top", "bottom"].contains(&p.slot.as_str())).map(|p| pretty(item_word(&p.drawable))).collect();
            let v = vs[0];
            assign_decorations(&mut parts, &cats, &vs);
            if !parts.is_empty() || !unresolved.is_empty() || !not_shown.is_empty() {
                other_variations.push(Outfit { id: v.id.clone(), outfit_type: String::new(), scale: 0.0, label: if main.is_empty() { format!("variation {}", v.id) } else { main.join(", ") }, body_shape, body_preset_items, parts, strand_colours, strand_colour_families, unresolved, not_shown, variations: vec![v.id.clone()] });
            }
            continue;
        }
        let o = o.expect("listed");
        // A legacy outfit (`legacypedcs_…_fullbody` with `legacyheadcs_…`):
        // one mesh is the whole clothed body and one the head with its
        // hair. The character's own head and the bare body skin are not
        // added to it; they would show through.
        let legacy = |w: &str| parts.iter().any(|p| item_word(&p.drawable).starts_with(w));
        let (legacy_body, legacy_head) = (parts.iter().any(|p| item_word(&p.drawable).starts_with("legacyped") && p.drawable.contains("_fullbody")), legacy("legacyhead"));
        if let (false, false, false, Some(h)) = (parts.iter().any(|p| p.slot == "head"), legacy_body, legacy_head, &self_head) {
            parts.push(plain("head", h.clone(), "own"));
        }
        // The eyes that go with the head (`<head>_eyes_full`): the item's
        // textures are shared by every eye mesh, so the texture link can
        // pick another head's.
        let head_eyes = parts.iter().find(|p| p.slot == "head").and_then(|h| {
            let stem = h.drawable.strip_suffix("_full").unwrap_or(&h.drawable);
            [format!("{stem}_eyes_full"), format!("{stem}_eyes")].into_iter().find(|n| exists(n))
        });
        if let Some(n) = head_eyes {
            match parts.iter_mut().find(|p| p.slot == "eyes") {
                Some(e) if e.drawable != n => {
                    e.drawable = n;
                    e.found_by = "head";
                }
                Some(_) => {}
                None => parts.push(plain("eyes", n, "head")),
            }
        }
        // Headwear: the hair item's state for it names the hair asset worn
        // under it (a flattened or shortened one, or the hidden one).
        let wanted: Vec<(&'static str, String)> = parts.iter().flat_map(|p| hair_states_worn(item_word(&p.drawable), worn_states.get(&p.drawable).map(String::as_str)).into_iter().map(|s| (s, p.drawable.clone()))).collect();
        for h in parts.iter_mut().filter(|p| p.slot == "hair") {
            let found = wanted.iter().find_map(|(s, by)| {
                let key = format!("{:08x}", joaat(s));
                h.state_guids.iter().find(|g| g.0 == key).map(|g| (*s, by.clone(), g.1.clone()))
            });
            if let Some((s, by, g)) = found {
                h.hair_state = Some(format!("{s} (under {by})"));
                h.guid = Some(g);
            }
        }
        // No body set resolved (it is in a shared resource for many
        // characters): the whole skin meshes of the fit.
        if parts.iter().any(|p| p.slot == "head") && !legacy_body {
            for (slot, w) in [("body upper", "hand"), ("body lower", "feet")] {
                if !parts.iter().any(|p| p.slot == slot) {
                    if let Some(n) = fit.as_deref().and_then(|f| whole_body(w, f, &exists)) {
                        parts.push(plain(slot, n, "default"));
                    }
                }
            }
        }
        assign_decorations(&mut parts, &cats, &vs);
        let main: Vec<String> = parts.iter().filter(|p| ["full", "outer", "top", "bottom"].contains(&p.slot.as_str())).map(|p| pretty(item_word(&p.drawable))).collect();
        outfits.push(Outfit {
            id: format!("{:08x}", o.0),
            outfit_type: format!("{:08x}", o.1),
            scale: o.2,
            label: if main.is_empty() { format!("outfit {}", outfits.len() + 1) } else { main.join(", ") },
            body_shape,
            body_preset_items,
            parts,
            strand_colours,
            strand_colour_families,
            unresolved,
            not_shown,
            variations: vs.iter().map(|v| v.id.clone()).collect(),
        });
    }
    debug_assert_eq!(outfits.len(), n_listed);
    if own_head {
        let p = format!("{model}_");
        // its own head, or its own legacy head or body (which stand in for the head)
        outfits.retain(|o| o.parts.iter().any(|x| x.drawable.starts_with(&p) && (x.slot == "head" || item_word(&x.drawable).starts_with("legacy"))));
        if outfits.is_empty() {
            return Err(format!("{model} is not in the game's outfit list, and no listed outfit of the wardrobe that names its head wears that head"));
        }
    }
    Ok(Look { model: model.to_string(), resource: format!("{}@{:x}", a.id, row.resource), fit, outfits, other_variations, note: None })
}

/// Gather an outfit's body-shape profile word (`c2cfc00a`) and `anim.rpf`
/// preset item hashes from its flattened variations:
/// 1. Included `BodyShapePreset` variations contribute their profile word and
///    all `PRESET_ITEM_KEYS` tags on their parts in include order.
/// 2. Any variation's own `PropertyTags` or non-`BodyShapePreset` parts can
///    also carry `PRESET_ITEM_KEYS` (specifically `179c8d5c`) setting
///    body-shape controls (such as `gcheadscale` or per-outfit body overrides).
///    Those are filtered by `sets_body` so non-body-shape (garment/accessory)
///    rig presets are excluded, and appended after included `BodyShapePreset`
///    items so outfit-level overrides win.
fn collect_body_preset_items(vs: &[&Variation], sets_body: impl Fn(&str) -> bool) -> (Option<String>, Vec<String>) {
    let mut body_shape = None;
    let mut items: Vec<String> = Vec::new();
    let mut extra: Vec<String> = Vec::new();
    let keys: [String; 5] = crate::bodyshape::PRESET_ITEM_KEYS.map(|k| format!("{k:08x}"));
    for v in vs {
        let is_bsp = v.tags.values().flatten().any(|w| w == "BodyShapePreset");
        if is_bsp {
            if let Some(w) = v.tags.get("c2cfc00a").and_then(|w| w.first()) {
                body_shape = Some(w.clone());
            }
            for p in &v.parts {
                for k in &keys {
                    items.extend(p.tags.get(k).into_iter().flatten().cloned());
                }
            }
        } else {
            for p in &v.parts {
                for k in &keys {
                    for h in p.tags.get(k).into_iter().flatten() {
                        if sets_body(h) && !extra.contains(h) {
                            extra.push(h.clone());
                        }
                    }
                }
            }
        }
        for k in &keys {
            for h in v.tags.get(k).into_iter().flatten() {
                if sets_body(h) && !extra.contains(h) {
                    extra.push(h.clone());
                }
            }
        }
    }
    for h in extra {
        if !items.contains(&h) {
            items.push(h);
        }
    }
    (body_shape, items)
}

/// Localized Barbershop / Clothing display name for a [`LookPart`], preferring
/// an exact catalog item id match before falling back to the drawable stem.
pub fn display_name_for_part<'a>(part: &LookPart, shops: &'a crate::shops::ShopCatalog) -> Option<&'a str> {
    if !part.item.is_empty() {
        if let Some(name) = shops.display_name_for_item(&part.item) {
            return Some(name);
        }
    }
    shops.display_name_for_drawable(&part.drawable)
}

fn enrich_part_object_json(obj: &mut serde_json::Map<String, serde_json::Value>, shops: &crate::shops::ShopCatalog) {
    let by_item = obj
        .get("item")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .and_then(|id| shops.display_name_for_item(id));
    let by_drawable = obj
        .get("drawable")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .and_then(|d| shops.display_name_for_drawable(d));
    if let Some(name) = by_item.or(by_drawable) {
        obj.insert("display_name".into(), serde_json::Value::String(name.to_string()));
    }
}

/// Enrich serialized `pedlook::Look` JSON (`sixng ped-look`) with localized
/// `"display_name"` fields from [`crate::shops::ShopCatalog`] on every outfit
/// part whose item or drawable has a Barbershop / Clothing display name.
pub fn attach_shop_display_names_to_look_json(val: &mut serde_json::Value, shops: &crate::shops::ShopCatalog) {
    for key in ["outfits", "other_variations"] {
        let Some(arr) = val.get_mut(key).and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for outfit in arr {
            let Some(parts) = outfit.get_mut("parts").and_then(|v| v.as_array_mut()) else {
                continue;
            };
            for part in parts {
                if let Some(obj) = part.as_object_mut() {
                    enrich_part_object_json(obj, shops);
                }
            }
        }
    }
}

/// Enrich serialized `pedset::PartSet` JSON (`sixng ped-parts`) with localized
/// `"display_name"` fields from [`crate::shops::ShopCatalog`] on parts and
/// their variants.
pub fn attach_shop_display_names_to_parts_json(val: &mut serde_json::Value, shops: &crate::shops::ShopCatalog) {
    let Some(parts) = val.get_mut("parts").and_then(|v| v.as_array_mut()) else {
        return;
    };
    for part in parts {
        let Some(obj) = part.as_object_mut() else { continue };
        enrich_part_object_json(obj, shops);
        if let Some(variants) = obj.get_mut("variants").and_then(|v| v.as_array_mut()) {
            for var in variants {
                if let Some(vobj) = var.as_object_mut() {
                    if let Some(name) = vobj
                        .get("item")
                        .and_then(|v| v.as_str())
                        .and_then(|id| shops.display_name_for_item(id))
                    {
                        vobj.insert("display_name".into(), serde_json::Value::String(name.to_string()));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cap_worn_backwards_asks_for_the_backwards_hair_first() {
        use super::{hair_states_worn, joaat};
        // the state names are the joaat matches of the hashes the data holds
        assert_eq!(joaat("hatcapbackwards"), 0x1465_a09b);
        assert_eq!(joaat("capbackwardshairalt"), 0xb411_d8df);
        assert_eq!(hair_states_worn("hatcapcasual", Some("1465a09b")), ["capbackwardshairalt", "hathairalt"]);
        assert_eq!(hair_states_worn("hatcapcasual", Some("44e21c90")), ["hathairalt"]);
        assert_eq!(hair_states_worn("tshirt", None), Vec::<&str>::new());
    }

    #[test]
    fn cull_twins_and_masks_follow_the_hide_masks() {
        let part = |d: &str, layer: Option<&str>, hides: Vec<(&str, &str)>, hides_sub: Vec<(&str, u32, &str)>| LookPart {
            decorations: vec![],
            skin_tone: None,
            skin_overlays: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            slot: "top".into(),
            drawable: d.into(),
            item: String::new(),
            state: None,
            strands: false,
            guid: None,
            tint: None,
            colour: None,
            colour_tag: None,
            hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
            preset_colours: vec![],
            preset: None,
            tex_remap: vec![],
            skins: vec![],
            found_by: "x",
            category: None,
            layer: layer.map(str::to_string),
            hides: hides.into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            hides_sub: hides_sub.into_iter().map(|(a, k, b)| (a.to_string(), k, b.to_string())).collect(),
            hair_state: None,
            state_guids: vec![],
            layer_set: None,
            skin_from: None,
        };
        let parts = vec![
            part("tshirt_mr1_000_full", Some("15793985"), vec![], vec![]),
            part("shirt_mr1_000_full", Some("752a6eba"), vec![("15793985", "0a00"), (SELF_HIDE_LAYER, "0001")], vec![("15793985", 1, "0010"), ("15793985", 2, "0020")]),
            part("pants_mr1_000_full", Some("a9e764eb"), vec![("15793985", "0000")], vec![]),
            part("piercing_mr1_000_full", None, vec![(SELF_HIDE_LAYER, "0400")], vec![]),
        ];
        let twins = cull_twins(&parts, |n| n.ends_with("_cull_00"));
        assert_eq!(twins.len(), 1);
        assert_eq!(twins["tshirt_mr1_000_full"], "tshirt_mr1_000_cull_00");
        assert!(cull_twins(&parts, |_| false).is_empty());
        // LOD 0: cross-layer hides only; self mask belongs to the part that declares it
        let (own, self_m) = hidden_masks(&parts, 0);
        assert_eq!(own, ["0a00", "0000"]);
        assert!(self_m.is_empty());
        // Self mask applies to the declaring garment/accessory itself, never leaking onto body skin
        assert_eq!(hidden_masks(&parts, 1), (Vec::<String>::new(), vec!["0001".to_string()]));
        assert_eq!(hidden_masks(&parts, 3), (Vec::<String>::new(), vec!["0400".to_string()]));
        let mut body = parts.clone();
        body[0].slot = "body upper".into();
        body[0].hides.push((SELF_HIDE_LAYER.into(), "0200".into()));
        assert_eq!(hidden_masks(&body, 0).1, ["0200"]);
        // LOD 1..3: base LOD 0 mask OR'd with highest available hides_sub key <= lod
        assert_eq!(hidden_masks_for_lod(&parts, 0, 0).0, ["0a00", "0000"]);
        assert_eq!(hidden_masks_for_lod(&parts, 0, 1).0, ["0a00", "0000", "0010"]);
        assert_eq!(hidden_masks_for_lod(&parts, 0, 2).0, ["0a00", "0000", "0020"]);

        // Closed-collar top hiding regions 18 & 19 (bits 17 & 18 = 0x00060000) swaps
        // an under-shirt necklace on layer 189c9bf8 to its `_undertshirt` twin,
        // while an open-collar / tank mask (shoulder bits only) keeps `_full`.
        let closed_neck = vec![
            part("chain_mr1_000_full", Some(UNDER_SHIRT_NECKWEAR_LAYER), vec![], vec![]),
            part("crewneck_mr1_000_full", Some("15793985"), vec![(UNDER_SHIRT_NECKWEAR_LAYER, "00060000")], vec![]),
        ];
        let utwins = cull_twins(&closed_neck, |n| n == "chain_mr1_000_undertshirt");
        assert_eq!(utwins.get("chain_mr1_000_full").map(String::as_str), Some("chain_mr1_000_undertshirt"));

        let tank_neck = vec![
            part("chain_mr1_000_full", Some(UNDER_SHIRT_NECKWEAR_LAYER), vec![], vec![]),
            part("tank_mr1_000_full", Some("15793985"), vec![(UNDER_SHIRT_NECKWEAR_LAYER, "01000000")], vec![]),
        ];
        assert!(cull_twins(&tank_neck, |n| n == "chain_mr1_000_undertshirt").is_empty());

        // Twin matching & slot conflict helpers
        assert!(same_or_cull_twin_name("chain_mr1_000_full", "chain_mr1_000_undertshirt"));
        assert!(slots_conflict("top", "top"));
        assert!(slots_conflict("full", "top"));
        assert!(slots_conflict("bottom", "full"));
        assert!(!slots_conflict("outer", "top"));
        assert!(!slots_conflict("top", "body upper"));
        assert!(!slots_conflict("hat", "head"));

        // Layer-aware conflict resolution: distinct retail top layers coexist
        // (undershirt 15793985 + open overshirt 752a6eba + open hoodie bbfa031c),
        // while same-layer or unlayered tops still replace cleanly.
        assert!(!slots_conflict_with_layers("top", Some("752a6eba"), "top", Some("15793985")));
        assert!(!slots_conflict_with_layers("top", Some("bbfa031c"), "top", Some("752a6eba")));
        assert!(slots_conflict_with_layers("top", Some("15793985"), "top", Some("15793985")));
        assert!(slots_conflict_with_layers("top", Some("752a6eba"), "top", Some("752a6eba")));
        assert!(slots_conflict_with_layers("top", None, "top", Some("15793985")));
        assert!(slots_conflict_with_layers("full", Some("15793985"), "top", Some("752a6eba")));
        assert!(!slots_conflict_with_layers("top", Some("752a6eba"), "body upper", Some("b4d9d470")));
        assert_eq!(hidden_masks_for_lod(&parts, 0, 3).0, ["0a00", "0000", "0020"]);
    }

    use super::*;

    #[test]
    fn body_skin_pairs() {
        let sk = |a: &str| vec![(a.to_string(), "n".to_string())];
        let mut t = AssetDrawables::default();
        t.by_guid.insert("g1".into(), vec![("feet_mr1_000_nude_cull".into(), 1)]);
        let exists = |_: &str| true;
        let sets = vec![
            // upper found by textures, lower only through its GUID
            vec![(Some("hand_mr1_000_nude_cull".to_string()), None, sk("u1")), (None, Some("g1".to_string()), sk("l1")), (Some("top_mr1_001_full".to_string()), None, sk("x"))],
            vec![(Some("hand_mr1_000_nude_cull".to_string()), None, sk("u1")), (Some("feet_mr1_000_nude_cull".to_string()), None, sk("l1"))],
            vec![(Some("hand_mr1_000_nude_cull".to_string()), None, sk("u2"))],
        ];
        let (body, pairs) = body_skin_table(&t, &sets, &exists);
        // clothes are not whole-body meshes
        assert_eq!(body.len(), 2);
        assert_eq!(body["hand_mr1_000_nude_cull"], vec![(sk("u1"), 2), (sk("u2"), 1)]);
        assert_eq!(pairs["hand_mr1_000_nude_cull u1 feet_mr1_000_nude_cull"], vec![(sk("l1"), 2)]);
        assert_eq!(pairs["feet_mr1_000_nude_cull l1 hand_mr1_000_nude_cull"], vec![(sk("u1"), 2)]);
        assert!(!pairs.keys().any(|k| k.contains(" u2 ")));
    }

    #[test]
    fn model_names_from_scene_handles() {
        use crate::cutscene::{Catalog, FileObject, SceneDict as CutsceneDict, SceneFile, CATALOG_VERSION};
        use crate::meta7a::asset_id;
        let d = CutsceneDict { name: "cin@x_p1_t01".into(), id: "a.rpf@10".into(), clips: ["boss_face", "guard2", "lucia"].map(String::from).to_vec(), sections: 0, section_ids: vec![], adopted_sections: 0, streamed: vec![], unjoined: vec![], windows_streamed: 0, windows_missing: 0 };
        // the scene file records the boss's model; the guard's is not recorded
        let f = SceneFile { id: "a.rpf@20".into(), states: vec![], objects: vec![FileObject { key: joaat("boss"), kind: "ped".into(), model: Some(asset_id("cs_boss")) }], audio: vec![], timeline: vec![], fsm: vec![], fsm_start: vec![], subtitles: vec![] };
        let c = Catalog { version: CATALOG_VERSION, archive: "a.rpf".into(), dicts: vec![d], files: vec![f] };
        let sc: SceneCatalog = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        let listed: HashSet<u32> = ["cs_boss", "cs_guard", "player_story000_00"].iter().map(|n| joaat(n)).collect();
        let (mut names, mut uncertain) = (BTreeMap::new(), std::collections::BTreeSet::new());
        names.insert(joaat("player_story000_00"), "player_story000_00".to_string());
        names_from_scenes(&sc, |h| listed.contains(&h), &mut names, &mut uncertain);
        assert_eq!(names.get(&joaat("cs_boss")).map(String::as_str), Some("cs_boss"));
        // `guard2` without its number
        assert_eq!(names.get(&joaat("cs_guard")).map(String::as_str), Some("cs_guard"));
        assert_eq!(uncertain.iter().copied().collect::<Vec<_>>(), vec![joaat("cs_guard")]);
        // `lucia` names no listed model
        assert_eq!(names.len(), 3);

        // Older catalog versions (e.g. v4) with extra/missing fields still deserialize cleanly.
        let legacy_json = serde_json::json!({
            "version": 4,
            "archive": "legacy.rpf",
            "dicts": [{ "name": "cin@old", "clips": ["pilot_face"], "legacy_extra": 123 }],
            "files": [{ "id": "legacy@1", "objects": [{ "key": 1, "kind": "ped", "model": asset_id("cs_pilot") }] }]
        });
        let legacy: SceneCatalog = serde_json::from_value(legacy_json).unwrap();
        let mut legacy_names = BTreeMap::new();
        let mut legacy_unc = std::collections::BTreeSet::new();
        let pilot_hash = joaat("cs_pilot");
        names_from_scenes(&legacy, |h| h == pilot_hash, &mut legacy_names, &mut legacy_unc);
        assert_eq!(legacy_names.get(&pilot_hash).map(String::as_str), Some("cs_pilot"));
        assert!(legacy_unc.is_empty());
    }

    #[test]
    fn model_names_from_text_and_hashes() {
        let mut s = HashSet::new();
        text_name_stems("Talk to Phil Cassidy. Then meet Mandy at the bar", &mut s);
        for want in ["phil", "cassidy", "phil_cassidy", "mandy", "talk", "then"] {
            assert!(s.contains(want), "{want}");
        }
        // a sentence end and a lower-case word both end a run
        assert!(!s.contains("cassidy_then") && !s.contains("mandy_at"));
        assert!(is_model_name("cs_mandy") && is_model_name("a_f_o_beach_00") && is_model_name("crb_eagle_bald_m_00"));
        assert!(is_model_name("s_f_x_zz_alpha_00") && is_model_name("a_m_k_zz_beta_00") && is_model_name("a_f_i_zz_beta_00"));
        assert!(!is_model_name("contact") && !is_model_name("a_x_o_beach"));
        assert_eq!(model_hash("ped_0x7fd5440d"), 0x7fd5_440d);
        assert_eq!(model_hash("0x0007f78b"), 0x7f78b);
        assert_eq!(model_hash("cs_mandy"), joaat("cs_mandy"));
        // incremental joaat matches one-shot joaat
        let h_inc = joaat_finish(joaat_step(joaat_step(joaat_step(0, b"a_f_x_zz_"), b"gamma"), b"_retro_tall_elite_00"));
        assert_eq!(h_inc, joaat("a_f_x_zz_gamma_retro_tall_elite_00"));
    }

    #[test]
    fn structured_ped_recovery_discovers_regions_slots_and_rejects_unconfirmed_singles() {
        use crate::meta7a::asset_id;
        // Purely synthetic model universe (zero real game names/hashes):
        // - 6-token service pairs in region `zz` (bootstraps `zz` with no cutscene catalog!)
        // - 6-token single-sex hit confirmed by 64-bit `scene_peds` (`solorole`)
        // - 6-token unconfirmed single-sex chance hit (`lonewolf`, must be rejected)
        // - 9-token ambient archetypes discovering region `qq`, style `retro`,
        //   body `tall`, tier `elite`, plus single-sex multi-tier (`epsilon`)
        // - 9-token unconfirmed single hit (`stray`, must be rejected)
        let listed_names = [
            // Service pairs (bootstrap region `zz`) + sequential _01/_02
            "s_f_x_zz_alpha_00",
            "s_m_x_zz_alpha_00",
            "s_f_x_zz_alpha_01",
            "s_f_x_zz_beta_00",
            "s_m_x_zz_beta_00",
            // Service single confirmed by 64-bit scene_peds
            "s_f_x_zz_solorole_00",
            // Service single NOT in scene_peds -> must be rejected
            "s_f_x_zz_lonewolf_00",
            // Ambient seed archetypes (`gamma`, `delta`) with base slots + discovered slots (`qq`, `retro`, `tall`, `elite`)
            "a_f_x_zz_gamma_mixed_mixed_low_00",
            "a_m_x_zz_gamma_mixed_mixed_low_00",
            "a_f_x_zz_delta_mixed_mixed_mid_00",
            "a_m_x_zz_delta_mixed_mixed_mid_00",
            // Second region `qq` across 2 confirmed archetypes
            "a_f_x_qq_gamma_mixed_mixed_low_00",
            "a_m_x_qq_delta_mixed_mixed_mid_00",
            // Style `retro` across 2 confirmed archetypes
            "a_f_x_zz_gamma_retro_mixed_low_00",
            "a_m_x_zz_delta_retro_mixed_mid_00",
            // Body `tall` across 2 confirmed archetypes
            "a_f_x_zz_gamma_retro_tall_low_00",
            "a_m_x_zz_delta_retro_tall_mid_00",
            // Tier `elite` across 2 confirmed archetypes
            "a_f_x_zz_gamma_retro_tall_elite_00",
            "a_m_x_zz_delta_retro_tall_elite_00",
            "a_f_x_zz_gamma_retro_tall_elite_01",
            // Single-sex multi-tier archetype discovered in full vocab pass
            "a_f_x_zz_epsilon_retro_mixed_low_00",
            "a_f_x_zz_epsilon_retro_mixed_mid_00",
            // Unconfirmed ambient single hit -> must be rejected
            "a_m_x_zz_stray_mixed_mixed_low_00",
        ];
        let key_set = KeySet::new(listed_names.iter().map(|n| joaat(n)));
        let peds: HashSet<u64> = [asset_id("s_f_x_zz_solorole_00")].into_iter().collect();
        let core_words: Vec<String> = ["alpha", "beta", "gamma", "delta"].into_iter().map(String::from).collect();
        let vocab: Vec<String> = ["alpha", "beta", "solorole", "lonewolf", "gamma", "delta", "epsilon", "stray"].into_iter().map(String::from).collect();
        let short_tokens: Vec<String> = ["mixed", "retro", "tall", "low", "mid", "high", "elite", "noise"].into_iter().map(String::from).collect();

        let mut names = BTreeMap::new();
        let mut uncertain = std::collections::BTreeSet::new();
        recover_structured_ped_names(&key_set, &peds, &vocab, &core_words, &short_tokens, &mut names, &mut uncertain);

        for expected in [
            "s_f_x_zz_alpha_00",
            "s_m_x_zz_alpha_00",
            "s_f_x_zz_alpha_01",
            "s_f_x_zz_beta_00",
            "s_m_x_zz_beta_00",
            "s_f_x_zz_solorole_00",
            "a_f_x_zz_gamma_mixed_mixed_low_00",
            "a_m_x_zz_gamma_mixed_mixed_low_00",
            "a_f_x_zz_delta_mixed_mixed_mid_00",
            "a_m_x_zz_delta_mixed_mixed_mid_00",
            "a_f_x_qq_gamma_mixed_mixed_low_00",
            "a_m_x_qq_delta_mixed_mixed_mid_00",
            "a_f_x_zz_gamma_retro_mixed_low_00",
            "a_m_x_zz_delta_retro_mixed_mid_00",
            "a_f_x_zz_gamma_retro_tall_low_00",
            "a_m_x_zz_delta_retro_tall_mid_00",
            "a_f_x_zz_gamma_retro_tall_elite_00",
            "a_m_x_zz_delta_retro_tall_elite_00",
            "a_f_x_zz_gamma_retro_tall_elite_01",
            "a_f_x_zz_epsilon_retro_mixed_low_00",
            "a_f_x_zz_epsilon_retro_mixed_mid_00",
        ] {
            assert_eq!(names.get(&joaat(expected)).map(String::as_str), Some(expected), "missing {expected}");
        }
        assert!(!names.contains_key(&joaat("s_f_x_zz_lonewolf_00")), "unconfirmed service single should be rejected");
        assert!(!names.contains_key(&joaat("a_m_x_zz_stray_mixed_mixed_low_00")), "unconfirmed ambient single should be rejected");
        assert!(uncertain.is_empty());
    }

    #[test]
    fn body_layer_by_guid() {
        // the GUID of `cs_raina`'s nude-outfit item, stored under a category
        // other than the body layer's
        assert!(body_layer_ids().contains(&0xf25c_e576_de83_479d));
        assert!(body_layer_ids().contains(&crate::meta7a::asset_id("bodygenitalsgen_mr1_000_regular_ws00_full_alt_01")));
        assert!(!body_layer_ids().contains(&crate::meta7a::asset_id("shortswork_mr1_001_regular_mw_long_full")));
    }

    #[test]
    fn swimwear_and_garment_categories() {
        assert_eq!(slot_of("swimsuitplunge_fr1_000_slim_full"), "full");
        assert_eq!(slot_of("bodysuitbaby_mi1_000_regular_full"), "full");
        assert_eq!(slot_of("basebottomssports_fr1_000_slim_full"), "bottom");
        assert_eq!(garment_category("d7c6badd"), Some("shoes"));
        assert_eq!(garment_category("skirts"), Some("skirts"));
        assert_eq!(garment_category("864b03ae"), None);
    }

    #[test]
    fn asset_table_prefers_the_fit_then_the_count() {
        let mut t = AssetDrawables::default();
        t.by_guid.insert("ab".into(), vec![("shoes_mr1_000_low_fh_full".into(), 9), ("shoes_fr1_000_low_fh_full".into(), 2), ("shoes_fr1_001_low_fh_full".into(), 5), ("gone_fr1_000_full".into(), 50)]);
        let exists = |n: &str| !n.starts_with("gone");
        assert_eq!(t.pick("ab", Some("fr1"), &exists).as_deref(), Some("shoes_fr1_001_low_fh_full"));
        assert_eq!(t.pick("ab", None, &exists).as_deref(), Some("shoes_mr1_000_low_fh_full"));
        assert_eq!(t.pick("cd", Some("fr1"), &exists), None);
    }

    #[test]
    fn slots_and_words() {
        assert_eq!(item_word("cs_ali_hairdreadlocks_fr1_000_curly_l05_f02_sb_n_full"), "hairdreadlocks");
        assert_eq!(slot_of("cs_ali_head_fr1_afr_000_m_eyes_full"), "eyes");
        assert_eq!(slot_of("cs_ali_head_fr1_afr_000_m_full"), "head");
        assert_eq!(slot_of("hand_fr1_000_full"), "body upper");
        assert_eq!(slot_of("feet_fr1_000_full"), "body lower");
        assert_eq!(slot_of("jackettrack_fr1_001_regular_h_hl_long_full"), "outer");
        assert_eq!(slot_of("shoessneakers_fr1_031_mid_fh_full"), "feet");
        assert_eq!(slot_of("teethaccsgrills_mr1_004_regular_ws00_full"), "teeth accessory");
        assert_eq!(slot_of("teethmodular_mr1_000_regular_ws00_full"), "teeth");
        assert_eq!(slot_of("braceletchain_fr1_004_small_ws00_full"), "bracelet");
        assert_eq!(slot_of("brabalcony_fr1_000_regular_ws00_full"), "top");
        assert_eq!(slot_of("browsangle_fr1_000_medium_n_full"), "brows");
        assert!(is_strand_word("hairafro") && !is_strand_word("hand"));
        assert_eq!(pretty("jackettrack"), "jacket track");
        assert_eq!(pretty("tshirtcrewneck"), "tshirt crewneck");
    }

    #[test]
    fn choose_prefers_name_then_fit() {
        let mut p = Part { item: "1".into(), category: None, name: None, drawable: None, tex_remap: vec![], tags: Default::default(), tint: None, named: None, guid: None, colour: None, colour_tag: None, hair_preset: None, hair_colour_set: None, material_map_preset: None, layer_set: None, strand_colour: None, strand_colour_family: None, preset: None, state: String::new(), skins: vec![], decorations: vec![], category_hash: 0, candidates: Default::default(), layer: None, hides: vec![], hides_sub: vec![], state_guids: vec![], rig_presets: vec![], rig_asset_guids: vec![] };
        p.candidates.insert("hand_fc1_000_full".into(), 3);
        p.candidates.insert("hand_fr1_000_full".into(), 3);
        p.candidates.insert("hand_fr1_000_nude_cull".into(), 3);
        p.candidates.insert("hand_fr1_000_tshirt_a02".into(), 3);
        let all = |_: &str| true;
        assert_eq!(choose(&p, Some("fr1"), &all).unwrap().0, "hand_fr1_000_nude_cull");
        let no_cull = |n: &str| !n.contains("_cull");
        assert_eq!(choose(&p, Some("fr1"), &no_cull).unwrap().0, "hand_fr1_000_full");
        p.named = Some("x_head_fr1_000_full".into());
        assert_eq!(choose(&p, Some("fr1"), &all).unwrap(), ("x_head_fr1_000_full".to_string(), "name"));
        // strand placeholders are found by name only
        let mut h = p.clone();
        h.named = None;
        h.candidates = [("browsflat_mi1_000_short_n_full".to_string(), 2)].into_iter().collect();
        assert!(choose(&h, Some("fr1"), &all).is_none());
    }

    #[test]
    fn guid_names_a_content_pack_insert_and_invisible_items_are_not_drawn() {
        let nip = "bodynipplesgen_fr1_000_regular_ws00_full";
        let g = crate::meta7a::asset_id(nip);
        let hex = format!("{g:016x}");
        let none = |_: u64| None::<String>;
        let pack = |x: u64| (x == g).then(|| nip.to_string());
        // not in the main archive: found in the pack
        assert_eq!(guid_drawable(&hex, none, pack), Some((nip.to_string(), "asset id (content pack)")));
        // the main archive comes first
        let main = |x: u64| (x == g).then(|| "hand_fr1_000_nude_cull".to_string());
        assert_eq!(guid_drawable(&hex, main, pack).unwrap().1, "asset id (name)");
        // heads and first-person meshes are left to the other rules
        assert!(guid_drawable(&hex, |_| Some("head_fr1_base_000_m_full".into()), none).is_none());
        assert!(guid_drawable(&hex, none, |_| Some("tshirt_mr1_000_fp".into())).is_none());
        assert!(guid_drawable("not hex", none, pack).is_none());
        assert_eq!(slot_of(nip), "nipples");
        assert_eq!(slot_of("bodygenitalsgen_mr1_000_regular_ws00_full_alt_00"), "genitals");
        assert_eq!(slot_of("bodyhair_mr1_000_full"), "body hair");
        assert!(is_skin_insert("nipples") && is_skin_insert("genitals") && !is_skin_insert("body upper"));
        assert!(invisible_reason("invisible_brabalcony_fr1_000_regular_ws00_full").is_some());
        assert!(invisible_reason("brabalcony_fr1_000_regular_ws00_full").is_none());
    }

    #[test]
    fn items_naming_a_first_person_mesh_are_not_drawn() {
        let fp = "hand_fr1_000_nude_cull_fp";
        let g = crate::meta7a::asset_id(fp);
        let hex = format!("{g:016x}");
        let main = |x: u64| (x == g).then(|| fp.to_string());
        let none = |_: u64| None::<String>;
        assert_eq!(first_person_drawable(&hex, main, none).as_deref(), Some(fp));
        assert!(first_person_drawable(&hex, |_| Some("hand_fr1_000_nude_cull".into()), none).is_none());
        assert!(first_person_drawable(&hex, none, none).is_none());
        // and the GUID lookup leaves it to this rule
        assert!(guid_drawable(&hex, main, none).is_none());
    }

    #[test]
    fn cast_table_joins_character_key_to_model_info() {
        let model_info = serde_json::json!({
            "objects": {
                "e80f5c6beb66d086": [
                    { "Name": 0x1111_2222u64, "e91fa78e": "0123456789abcdef" },
                    { "Name": 0x3333_4444u64, "e91fa78e": "fedcba9876543210" },
                    { "Name": 0x5555_6666u64, "e91fa78e": "0000000000000000" }
                ]
            }
        });
        let mut ids = HashMap::new();
        parse_model_ids(&model_info, &mut ids);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids.get(&0x0123_4567_89ab_cdef), Some(&0x1111_2222));

        let cast_pso = serde_json::json!({
            "objects": {
                "71e2c6730617a7e1": [{
                    "a8407c78": [
                        { "key": joaat("alpha"), "value": { "Model": "0123456789abcdef" } },
                        { "key": joaat("beta"),  "value": { "Model": "0123456789abcdef" } },
                        { "key": joaat("gamma"), "value": { "Model": "fedcba9876543210" } },
                        { "key": joaat("gone"),  "value": { "Model": "aaaaaaaaaaaaaaaa" } }
                    ]
                }]
            }
        });
        let cast = parse_cast_table(&cast_pso, &ids);
        assert_eq!(cast.get(&joaat("alpha")), Some(&(0x1111_2222, 2)));
        assert_eq!(cast.get(&joaat("beta")), Some(&(0x1111_2222, 2)));
        assert_eq!(cast.get(&joaat("gamma")), Some(&(0x3333_4444, 1)));
        assert!(!cast.contains_key(&joaat("gone")));
    }

    #[test]
    fn collect_body_preset_items_includes_variation_and_non_bsp_body_overrides() {
        let empty_part = |tags: BTreeMap<String, Vec<String>>| crate::wardrobe::Part {
            item: "1".into(),
            category: None,
            name: None,
            drawable: None,
            tex_remap: vec![],
            tags,
            tint: None,
            named: None,
            guid: None,
            colour: None,
            colour_tag: None,
            hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: None,
            strand_colour: None,
            strand_colour_family: None,
            preset: None,
            state: "0".into(),
            skins: vec![],
            decorations: vec![],
            category_hash: 0,
            candidates: BTreeMap::new(),
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            state_guids: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        // Root outfit variation carries an outfit-level 179c8d5c body override (6fa91f56)
        // plus an unrelated garment rig preset (deadbeef), and a non-BSP part with gcheadscale (ed10e0d7).
        let root = Variation {
            id: "5d262bb0".into(),
            scale: serde_json::Value::Null,
            tags: BTreeMap::from([("179c8d5c".into(), vec!["deadbeef".into(), "6fa91f56".into()])]),
            parts: vec![empty_part(BTreeMap::from([("179c8d5c".into(), vec!["ed10e0d7".into(), "cafebabe".into()])]))],
            includes: vec!["9a87447a".into()],
        };
        // Included BodyShapePreset variation carries base preset 63c708e9.
        let bsp = Variation {
            id: "9a87447a".into(),
            scale: serde_json::Value::Null,
            tags: BTreeMap::from([
                ("2d497cdb".into(), vec!["BodyShapePreset".into()]),
                ("c2cfc00a".into(), vec!["Average".into()]),
            ]),
            parts: vec![empty_part(BTreeMap::from([("36313cc7".into(), vec!["63c708e9".into()])]))],
            includes: vec![],
        };
        let sets_body = |h: &str| matches!(h, "6fa91f56" | "ed10e0d7");
        let (word, items) = collect_body_preset_items(&[&root, &bsp], sets_body);
        assert_eq!(word.as_deref(), Some("Average"));
        // Base BodyShapePreset comes first; outfit-level overrides follow so they win; non-body presets are excluded.
        assert_eq!(items, vec!["63c708e9".to_string(), "ed10e0d7".to_string(), "6fa91f56".to_string()]);
    }

    #[test]
    fn alias_prefers_base_blendshape_hero_head_over_non_blendshape_cutscene_head() {
        // Display-name alias (e.g. cutscene prefix mapped to playable protagonist) keeps the
        // blendshape hero head when the alias head itself has no blendshapes.
        assert!(should_prefer_base_head(true, true, false));
        // If the alias head also has blendshapes, keep the alias's own head.
        assert!(!should_prefer_base_head(true, true, true));
        // If neither has blendshapes, keep the alias's own head.
        assert!(!should_prefer_base_head(true, false, false));
        // Non-display-name variants (e.g. `hc_cs_*` / `u_*`) keep their own variant head.
        assert!(!should_prefer_base_head(false, true, false));
    }

    #[test]
    fn reverse_ped_usage_resolves_named_unnamed_and_drawable_variants() {
        assert_eq!(normalize_drawable_query("packs.rpf#Jacket_FR1_000_Full.dr"), "jacket_fr1_000_full");
        assert_eq!(normalize_drawable_query("dir/Boots_001"), "boots_001");

        let mut by_resource: HashMap<u64, Vec<u32>> = HashMap::new();
        by_resource.insert(0x1000, vec![0xaaaa_1111, 0xbbbb_2222]);
        by_resource.insert(0x2000, vec![0xcccc_3333]);
        let mut mn = ModelNames::default();
        mn.names.insert(0xbbbb_2222, "cs_beta".into());
        mn.display.insert(0xbbbb_2222, "Beta".into());
        mn.names.insert(0xcccc_3333, "cs_alpha".into());

        // Named models sort first alphabetically, then unnamed `ped_0x<hash>` models.
        let users = resolve_ped_users(&by_resource, Some(&mn), &[0x1000, 0x2000, 0x1000]);
        assert_eq!(users.len(), 3);
        assert_eq!(users[0].name, "cs_alpha");
        assert!(users[0].named);
        assert_eq!(users[1].name, "cs_beta");
        assert_eq!(users[1].display.as_deref(), Some("Beta"));
        assert_eq!(users[2].name, "ped_0xaaaa1111");
        assert!(!users[2].named);
        assert_eq!(users[2].resource, 0x1000);

        // collect_drawable_resources matches by asset_id, `_full` suffix, extra GUIDs, and heads tag.
        let mut usage = PedUsageIndex::default();
        usage.by_asset_id.insert(crate::meta7a::asset_id("jacket_fr1_000_full"), vec![0x1000]);
        usage.by_asset_id.insert(0xdead_beef_cafe_0001, vec![0x2000]);
        usage.drawable_guids.insert("jacket_fr1_000_full".into(), vec![0xdead_beef_cafe_0001]);
        let mut m = Models { version: CACHE_VERSION, by_model: BTreeMap::new(), heads: BTreeMap::new(), aliases: BTreeMap::new(), parts: BTreeMap::new() };
        m.heads.insert(joaat("jacket_fr1_000"), vec![0x3000]);
        let mut res = Vec::new();
        collect_drawable_resources(&m, &usage, "jacket_fr1_000_full", &mut res);
        res.sort_unstable();
        res.dedup();
        assert_eq!(res, vec![0x1000, 0x2000, 0x3000]);
    }

    #[test]
    fn drawable_variants_deduplicates_across_peds_and_formats_labels() {
        assert!(same_or_cull_twin_name("badge_f_000_full", "badge_f_000_cull_00"));
        assert!(!same_or_cull_twin_name("badge_f_000_full", "badge_f_001_full"));
        assert_eq!(compact_outfit_labels(&["Outfit 1".into(), "Outfit 2".into(), "Outfit 3".into(), "Outfit 5".into()]), "outfits 1–3,5");

        let mk_part = |skin: &str, deco: Option<&str>, tint_spec: Option<(&str, [u8; 3])>| LookPart {
            slot: "badge".into(),
            drawable: "badge_f_000_full".into(),
            item: "1".into(),
            state: Some("0000aa01".into()),
            strands: false,
            guid: None,
            tint: tint_spec.map(|(pal, rows)| crate::wardrobe::PartTint {
                spec: format!("{pal}:{}.{}.{}", rows[0], rows[1], rows[2]),
                palette: pal.into(),
                palette_name: None,
                rows,
                from_item: "1".into(),
                default_palette: false,
            }),
            colour: None,
            colour_tag: None,
            hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: None,
            preset_colours: vec![],
            preset: None,
            tex_remap: vec![],
            skins: vec![(skin.into(), "0".into())],
            decorations: deco.map(|d| vec![d.into()]).unwrap_or_default(),
            skin_tone: None,
            skin_overlays: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            found_by: "test",
            category: None,
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            hair_state: None,
            skin_from: None,
            state_guids: vec![],
        };
        let ped_a = PedUser { name: "ped_0x11111111".into(), hash: "11111111".into(), named: false, display: None, resource: 0x100 };
        let ped_b = PedUser { name: "cs_officer".into(), hash: "22222222".into(), named: true, display: Some("Officer".into()), resource: 0x200 };
        let v1 = mk_part("aaaa111122223333", None, Some(("11223344", [0, 0, 0])));
        let v2 = mk_part("bbbb444455556666", Some("99887766"), None);
        let set = collect_drawable_variants_from(
            vec![
                (vec![ped_a], vec![("Outfit 1".into(), v1.clone()), ("Outfit 2".into(), v1.clone())]),
                (vec![ped_b], vec![("Outfit 1".into(), v1.clone()), ("Outfit 3".into(), v2)]),
            ],
            2,
            2,
        );
        assert_eq!(set.variants.len(), 2);
        // Both variants are used by named `cs_officer`, so variant 0 (shared by 2 peds) sorts first.
        assert_eq!(set.variants[0].users.len(), 2);
        assert_eq!(set.variants[0].users[0].ped, "cs_officer");
        assert_eq!(set.variants[0].part.state.as_deref(), Some("0000aa01"));
        let ser = serde_json::to_value(&set.variants[0].part).expect("serialize LookPart");
        assert_eq!(ser["state"].as_str(), Some("0000aa01"));
        assert!(set.variants[0].label.contains("Officer (cs_officer)"));
        assert!(set.variants[0].label.contains("+1 peds"));
        assert!(set.variants[0].summary.contains("tint 11223344:0.0.0"));
        assert!(set.variants[1].summary.contains("1 decal"));
    }

    #[test]
    fn merge_catalog_variants_dedups_npc_and_adds_shop_presets_and_prints() {
        use crate::shops::{CatalogItem, CatalogKind, ItemStyling};

        // Start with an empty set (simulating a catalog-only garment worn by 0 NPCs)
        let mut empty_set = DrawableVariantSet::default();
        let dup_item = CatalogItem {
            id: "00000101".into(),
            id_hash: 0x101,
            kind: CatalogKind::Clothing,
            label: "Jacket Racing".into(),
            label_hash: None,
            slot: "Tops".into(),
            category: Some("jackets".into()),
            fit: "female".into(),
            drawable: Some("jackettest_fr1_000_full".into()),
            asset_guid: None,
            styling: Some(ItemStyling {
                preset: Some("11223344".into()),
                decorations: vec!["aabbccdd".into()],
                colour_tag: Some("blue".into()),
                ..Default::default()
            }),
            grooms: vec![],
            texture: None,
            textures: vec![],
            price: Some(325),
            stores: vec![0],
            shop_types: vec![0],
            menu_categories: vec![],
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            states: vec![],
        };
        let dup_clone = CatalogItem { id: "00000102".into(), id_hash: 0x102, ..dup_item.clone() };
        let second_print = CatalogItem {
            id: "00000103".into(),
            id_hash: 0x103,
            label: "Jacket Flame".into(),
            styling: Some(ItemStyling {
                preset: Some("55667788".into()),
                decorations: vec!["eeff0011".into(), "eeff0022".into()],
                ..Default::default()
            }),
            price: None,
            stores: vec![],
            shop_types: vec![],
            ..dup_item.clone()
        };
        merge_catalog_variants(&mut empty_set, "jackettest_fr1_000_full", &[&dup_item, &dup_clone, &second_print], (None, None));
        assert_eq!(empty_set.variants.len(), 2, "duplicate visual signature must collapse");
        assert!(empty_set.variants.iter().any(|v| v.label.contains("Shop · Jacket Racing ($325)") && v.summary.contains("1 decal")));
        assert!(empty_set.variants.iter().any(|v| v.label.contains("Catalog · Jacket Flame") && v.summary.contains("2 decals")));

        // Verify catalog `skins` resolve `tex_remap` against bound diffuse/bump slots and
        // deduplicate cleanly against an identical NPC variant that already has `tex_remap`.
        let npc_part = LookPart {
            slot: "full".into(),
            drawable: "garmenttest_mr1_000_full".into(),
            item: "00000200".into(),
            state: None,
            strands: false,
            guid: None,
            tint: Some(crate::wardrobe::PartTint {
                spec: "11223344:0.0.0".into(),
                palette: "11223344".into(),
                palette_name: None,
                rows: [0, 0, 0],
                from_item: "00000200".into(),
                default_palette: false,
            }),
            colour: Some([0, 21, 21, 21]),
            colour_tag: None,
            hair_preset: None,
            hair_colour_set: None,
            material_map_preset: None,
            layer_set: None,
            preset_colours: vec![],
            preset: None,
            tex_remap: vec![("9999000011112222".into(), "aaaa111122223333".into())],
            skins: vec![("aaaa111122223333".into(), "0".into())],
            decorations: vec![],
            skin_tone: None,
            skin_overlays: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            found_by: "name",
            category: None,
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            hair_state: None,
            skin_from: None,
            state_guids: vec![],
        };
        let npc_summary = variant_summary(&npc_part);
        let mut with_npc = DrawableVariantSet {
            variants: vec![DrawableVariant {
                part: npc_part.clone(),
                users: vec![],
                summary: npc_summary.clone(),
                label: format!("NPC · {npc_summary}"),
            }],
            scanned_resources: 1,
            total_resources: 1,
        };
        let matching_cat = CatalogItem {
            id: "00000201".into(),
            id_hash: 0x201,
            kind: CatalogKind::Clothing,
            label: "Garment Dark".into(),
            label_hash: None,
            slot: "Full".into(),
            category: None,
            fit: "male".into(),
            drawable: Some("garmenttest_mr1_000_full".into()),
            asset_guid: None,
            styling: Some(ItemStyling {
                tint_palette: Some("11223344".into()),
                tint_rows: Some([0, 0, 0]),
                tint_from_item: Some("00000201".into()),
                colour: Some([0, 21, 21, 21]),
                skins: vec![("aaaa111122223333".into(), "0".into())],
                ..Default::default()
            }),
            grooms: vec![],
            texture: None,
            textures: vec![],
            price: None,
            stores: vec![],
            shop_types: vec![],
            menu_categories: vec![],
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            states: vec![],
        };
        let distinct_cat = CatalogItem {
            id: "00000202".into(),
            id_hash: 0x202,
            label: "Garment Alt".into(),
            styling: Some(ItemStyling {
                skins: vec![("bbbb444455556666".into(), "0".into())],
                ..Default::default()
            }),
            ..matching_cat.clone()
        };
        merge_catalog_variants(
            &mut with_npc,
            "garmenttest_mr1_000_full",
            &[&matching_cat, &distinct_cat],
            (Some(0x9999_0000_1111_2222), None),
        );
        // Matching catalog item deduplicated against NPC variant; distinct catalog item added with tex_remap!
        assert_eq!(with_npc.variants.len(), 2, "matching catalog variant must dedup against NPC variant");
        assert_eq!(
            with_npc.variants[1].part.tex_remap,
            vec![("9999000011112222".to_string(), "bbbb444455556666".to_string())]
        );
        assert!(with_npc.variants[1].summary.contains("1 tex remap"));
    }

    #[test]
    fn attach_shop_display_names_enriches_look_and_parts_json() {
        use crate::shops::{CatalogItem, CatalogKind, ShopCatalog};
        let mut sc = ShopCatalog::default();
        sc.items.push(CatalogItem {
            id: "00001002".into(),
            id_hash: 0x0000_1002,
            kind: CatalogKind::Barbershop,
            label: "Short Wave".into(),
            label_hash: Some("cafe0002".into()),
            slot: "Hair".into(),
            category: Some("hair".into()),
            fit: "female".into(),
            drawable: Some("hairtest_fr1_001_full".into()),
            asset_guid: None,
            styling: None,
            grooms: vec![],
            texture: None,
            textures: vec![],
            price: Some(130),
            stores: vec![],
            shop_types: vec![],
            menu_categories: vec![],
            layer: None,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            states: vec![],
        });
        // Re-index through roundtrip
        let sc: ShopCatalog = {
            let bytes = serde_json::to_vec(&sc).unwrap();
            let mut parsed: ShopCatalog = serde_json::from_slice(&bytes).unwrap();
            let dir = std::env::temp_dir().join(format!("sixng_pedlook_disp_{}", std::process::id()));
            let _ = std::fs::create_dir_all(dir.join("index"));
            parsed.version = crate::shops::VERSION;
            std::fs::write(ShopCatalog::path(&dir), serde_json::to_vec(&parsed).unwrap()).unwrap();
            let loaded = ShopCatalog::load(&dir).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            loaded
        };

        let mut look_json = serde_json::json!({
            "outfits": [{
                "parts": [
                    { "slot": "hair", "drawable": "hairtest_fr1_001_full", "item": "00001002" },
                    { "slot": "head", "drawable": "head_000_full", "item": "" }
                ]
            }]
        });
        super::attach_shop_display_names_to_look_json(&mut look_json, &sc);
        assert_eq!(look_json["outfits"][0]["parts"][0]["display_name"], "Short Wave");
        assert!(look_json["outfits"][0]["parts"][1].get("display_name").is_none());

        let mut parts_json = serde_json::json!({
            "parts": [{
                "drawable": "hairtest_fr1_001_full",
                "variants": [{ "item": "00001002" }]
            }]
        });
        super::attach_shop_display_names_to_parts_json(&mut parts_json, &sc);
        assert_eq!(parts_json["parts"][0]["display_name"], "Short Wave");
        assert_eq!(parts_json["parts"][0]["variants"][0]["display_name"], "Short Wave");
    }
}
