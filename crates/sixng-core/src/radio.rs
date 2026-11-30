//! Radio station, playlist, track metadata and playable stream catalog
//! (`sixng radio`).
//!
//! Decodes the `Music` (`schema 86`) audio metadata graph in `audio.rpf` and
//! links its tracks to `Sounds` (`schema 166`) streaming durations and Opus
//! audio banks, plus station names recovered dynamically from the archive's
//! pack manifest (`Core.RadioStation.*`) and `data.rpf` localized text tables.
//!
//! ## `schema 86` tail relocation layout (after hash-sorted `ObjIndex`)
//!
//! - `Sec0`: `u32 count` + `count * 4` B internal relocation file offsets (`- 8`
//!   gives the data-block offset of a `u32` object index in offset order).
//! - `Sec1`, `Sec2`: `u32 count` + `count * 4` B each.
//! - `Sec3`: `u32 count` + `count * 8` B external reference table `(u32 hash, u32 kind)`
//!   (`kind=4`: `schema 86` object, `kind=2`: `Sounds` `schema 166` object,
//!   `kind=1`: `GameObjects` `schema 581`).
//! - `Sec4`: `u32 count` + `count * 4` B external relocation file offsets (`- 8`
//!   gives the data-block offset of a `u32` index into `Sec3`).
//!
//! ## Decoded `schema 86` object classes
//!
//! - `cls=16` (`RadioStationSettings`): `+0x08` station hash; `+0x3c` `u32 n1`
//!   followed by `n1 * 12` B `(ref -> cls=17, u32 cond, u32 flags)`; then
//!   `u32 n2` followed by `n2 * 8` B category-rule pairs; then `u32 n3`
//!   followed by `n3 * 12` B trailing rules.
//! - `cls=17` (`RadioStationTrackList`): `+0x08` category ref (`cls=28`);
//!   `+0x44` optional `cls=2` sound-set ref; `+0x48` `u32 count` followed by
//!   `count * 4` B direct `cls=15` track refs.
//! - `cls=2` (track/sound-set list): `+0x08` `u32 count` followed by
//!   `count * 4` B `cls=15` track refs.
//! - `cls=15` (`RadioTrackSettings`, 20 B): `+0x08` track hash; `+0x0c`
//!   external `kind=2` `Sounds` ref; `+0x10` optional `cls=12` song metadata ref.
//! - `cls=12` (song metadata): `+0x0c..+0x4c` 64-byte NUL-padded ASCII title
//!   key; `+0x60` `u32 artist_count` followed by `artist_count * 8` B
//!   `(ref -> cls=7, u32 flags)`.
//! - `cls=7` (artist metadata, 76 B): `+0x05..+0x45` 64-byte NUL-padded ASCII
//!   artist key; `+0x48` ref to `cls=2`.

use crate::audiometa::{self, AudioMeta, SCHEMA_MUSIC, SCHEMA_SOUNDS};
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// External reference table kind: a `Sounds` (`schema 166`) object.
const EXT_SOUNDS: u32 = 2;

/// Joaat (case-insensitive, lower-case) hash used across RAGE audio metadata.
pub fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for b in s.bytes() {
        h = h.wrapping_add(b.to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Debug, Clone, Serialize)]
pub struct RadioSummary {
    pub stations: usize,
    pub named_stations: usize,
    pub localized_stations: usize,
    pub tracklists: usize,
    pub orphan_tracklists: usize,
    pub unique_tracks: usize,
    pub music_tracks: usize,
    pub song_metadata: usize,
    pub artists: usize,
    pub tracks_with_duration: usize,
    pub tracks_with_streams: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RadioCatalog {
    pub archive: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema86_entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sounds_entry: Option<String>,
    pub summary: RadioSummary,
    pub stations: Vec<RadioStation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub orphan_tracklists: Vec<RadioTrackList>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RadioStation {
    pub hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub tracklists: Vec<RadioTrackList>,
    pub category_rules: usize,
    pub extra_rules: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RadioTrackList {
    pub hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound_set_hash: Option<String>,
    pub tracks: Vec<RadioTrack>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RadioTrack {
    pub hash: String,
    pub sound_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_key: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artists: Vec<String>,
    /// Linked `(bank_offset_hex, stream_id_hex)` streams reachable in the
    /// archive's audio banks through `Sounds` (`schema 166`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<(String, String)>,
}

struct ObjSlice {
    hash: u32,
    offset: usize,
    size: usize,
    class: u8,
}

#[derive(Clone, Copy)]
enum RefVal {
    Internal(usize),
    External(u32, u32),
}

struct Schema86<'a> {
    data: &'a [u8],
    objs: Vec<ObjSlice>,
    hash_to_idx: HashMap<u32, usize>,
    int_rel: HashSet<usize>,
    ext_tab: Vec<(u32, u32)>,
    ext_rel: HashSet<usize>,
}

impl<'a> Schema86<'a> {
    fn parse(b: &'a [u8]) -> Result<Self> {
        if !audiometa::is_audio_meta(b) {
            bail!("not an audio metadata file");
        }
        let u = |o: usize| -> Result<u32> {
            b.get(o..o + 4)
                .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
                .ok_or_else(|| anyhow::anyhow!("truncated schema 86 at {o:#x}"))
        };
        let schema = u(0)?;
        if schema != SCHEMA_MUSIC {
            bail!("expected audio metadata schema {SCHEMA_MUSIC}, got {schema}");
        }
        let data_len = u(4)? as usize;
        let data = b.get(8..8 + data_len).ok_or_else(|| anyhow::anyhow!("schema 86 data past EOF"))?;
        let mut p = 8 + data_len;
        for _ in 0..2 {
            let len = u(p)? as usize;
            if len < 4 {
                bail!("bad table length {len} at {p:#x}");
            }
            p = p.checked_add(4 + len).ok_or_else(|| anyhow::anyhow!("table offset overflow"))?;
        }
        let obj_n = u(p)? as usize;
        p += 4;
        if obj_n > 1 << 20 || p.saturating_add(obj_n.saturating_mul(8)) > b.len() {
            bail!("bad object count {obj_n}");
        }
        let mut idx: Vec<(u32, usize)> = (0..obj_n)
            .map(|i| Ok((u(p + i * 8)?, u(p + i * 8 + 4)? as usize)))
            .collect::<Result<_>>()?;
        p += obj_n * 8;
        if idx.iter().any(|&(_, o)| o >= data_len) {
            bail!("schema 86 object offset past data block");
        }
        idx.sort_by_key(|x| x.1);
        let mut objs = Vec::with_capacity(obj_n);
        let mut hash_to_idx = HashMap::with_capacity(obj_n);
        for i in 0..obj_n {
            let (h, off) = idx[i];
            let next = if i + 1 < obj_n { idx[i + 1].1 } else { data_len };
            let size = next.saturating_sub(off);
            let class = data[off];
            objs.push(ObjSlice { hash: h, offset: off, size, class });
            hash_to_idx.insert(h, i);
        }

        // Tail relocation tables:
        // Sec0 (internal relocs, 4 B), Sec1 (4 B), Sec2 (4 B),
        // Sec3 (external refs, 8 B), Sec4 (external relocs, 4 B).
        let int_n = u(p)? as usize;
        p += 4;
        if p.saturating_add(int_n.saturating_mul(4)) > b.len() {
            bail!("truncated schema 86 Sec0 internal relocations");
        }
        let mut int_rel = HashSet::with_capacity(int_n);
        for i in 0..int_n {
            if let Some(doff) = (u(p + i * 4)? as usize).checked_sub(8) {
                if doff + 4 <= data_len {
                    int_rel.insert(doff);
                }
            }
        }
        p += int_n * 4;

        for _ in 0..2 {
            let c = u(p)? as usize;
            p = p.checked_add(4 + c.saturating_mul(4)).ok_or_else(|| anyhow::anyhow!("tail section overflow"))?;
            if p > b.len() {
                bail!("truncated schema 86 tail section");
            }
        }

        let ext_n = u(p)? as usize;
        p += 4;
        if p.saturating_add(ext_n.saturating_mul(8)) > b.len() {
            bail!("truncated schema 86 Sec3 external reference table");
        }
        let mut ext_tab = Vec::with_capacity(ext_n);
        for i in 0..ext_n {
            ext_tab.push((u(p + i * 8)?, u(p + i * 8 + 4)?));
        }
        p += ext_n * 8;

        let erel_n = u(p)? as usize;
        p += 4;
        if p.saturating_add(erel_n.saturating_mul(4)) > b.len() {
            bail!("truncated schema 86 Sec4 external relocations");
        }
        let mut ext_rel = HashSet::with_capacity(erel_n);
        for i in 0..erel_n {
            if let Some(doff) = (u(p + i * 4)? as usize).checked_sub(8) {
                if doff + 4 <= data_len {
                    ext_rel.insert(doff);
                }
            }
        }

        Ok(Self { data, objs, hash_to_idx, int_rel, ext_tab, ext_rel })
    }

    fn u32_at(&self, doff: usize) -> Option<u32> {
        self.data.get(doff..doff + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
    }

    fn ref_at(&self, doff: usize) -> Option<RefVal> {
        let v = self.u32_at(doff)? as usize;
        if self.ext_rel.contains(&doff) {
            let &(h, k) = self.ext_tab.get(v)?;
            Some(RefVal::External(h, k))
        } else if self.int_rel.contains(&doff) {
            (v < self.objs.len()).then_some(RefVal::Internal(v))
        } else {
            None
        }
    }

    fn target_obj(&self, doff: usize) -> Option<usize> {
        match self.ref_at(doff)? {
            RefVal::Internal(i) => Some(i),
            RefVal::External(h, _) => self.hash_to_idx.get(&h).copied(),
        }
    }

    fn ascii_field(&self, start: usize, max_len: usize) -> Option<String> {
        let slice = self.data.get(start..start + max_len)?;
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let raw = &slice[..end];
        if raw.is_empty() || !raw.iter().all(|&c| (0x20..0x7f).contains(&c)) {
            return None;
        }
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

/// Parse `Core.RadioStation.<name>` pack identifiers from an archive's audio
/// pack list text file and build a `station_hash -> recovered_name` lookup.
pub fn parse_pack_station_names(text: &str) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((_, rest)) = line.split_once("RadioStation.") else { continue };
        let st = rest.trim().trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        if st.is_empty() {
            continue;
        }
        let low = st.to_ascii_lowercase();
        let compact = low.replace('_', "");
        for cand in [
            format!("radio_{low}"),
            low.clone(),
            format!("radio_station_{low}"),
            format!("rs_{low}"),
            format!("{low}_fm"),
            format!("radio_{low}_fm"),
            compact,
        ] {
            out.entry(joaat(&cand)).or_insert_with(|| cand);
        }
    }
    out
}

/// Map generic RAGE radio track category hashes (such as `radio_track_category_music`)
/// to their engine category name.
pub fn well_known_category_name(hash: u32) -> Option<&'static str> {
    const MUSIC: &str = "radio_track_category_music";
    if hash == joaat(MUSIC) {
        Some(MUSIC)
    } else {
        None
    }
}

fn decode_artist(s: &Schema86<'_>, idx: usize) -> Option<String> {
    let o = s.objs.get(idx)?;
    if o.class != 7 || o.size < 69 {
        return None;
    }
    s.ascii_field(o.offset + 5, 64)
}

fn decode_song_meta(s: &Schema86<'_>, idx: usize) -> Option<(String, Vec<String>)> {
    let o = s.objs.get(idx)?;
    if o.class != 12 || o.size < 0x64 {
        return None;
    }
    let title = s.ascii_field(o.offset + 0x0c, 64)?;
    let n = s.u32_at(o.offset + 0x60)? as usize;
    let mut artists = Vec::new();
    if 0x64 + n.saturating_mul(8) <= o.size {
        for i in 0..n {
            if let Some(ai) = s.target_obj(o.offset + 0x64 + i * 8) {
                if let Some(name) = decode_artist(s, ai) {
                    artists.push(name);
                }
            }
        }
    }
    Some((title, artists))
}

fn decode_track(
    s: &Schema86<'_>,
    idx: usize,
    sound_streams: &HashMap<u32, Vec<(String, String)>>,
    durations_ms: &HashMap<u32, u32>,
) -> Option<RadioTrack> {
    let o = s.objs.get(idx)?;
    if o.class != 15 || o.size < 20 {
        return None;
    }
    let sound_hash = match s.ref_at(o.offset + 0x0c)? {
        RefVal::External(h, EXT_SOUNDS) => h,
        RefVal::External(h, _) => h,
        RefVal::Internal(ti) => s.objs.get(ti)?.hash,
    };
    let (title_key, artists) = s
        .target_obj(o.offset + 0x10)
        .and_then(|mi| decode_song_meta(s, mi))
        .map(|(t, a)| (Some(t), a))
        .unwrap_or((None, Vec::new()));
    let duration_ms = durations_ms.get(&sound_hash).copied();
    let streams = sound_streams.get(&sound_hash).cloned().unwrap_or_default();
    Some(RadioTrack {
        hash: format!("{:08x}", o.hash),
        sound_hash: format!("{sound_hash:08x}"),
        duration_ms,
        title_key,
        artists,
        streams,
    })
}

fn decode_tracklist(
    s: &Schema86<'_>,
    idx: usize,
    sound_streams: &HashMap<u32, Vec<(String, String)>>,
    durations_ms: &HashMap<u32, u32>,
) -> Option<RadioTrackList> {
    let o = s.objs.get(idx)?;
    if o.class != 17 || o.size < 0x4c {
        return None;
    }
    let cat_hash = s.ref_at(o.offset + 0x08).map(|r| match r {
        RefVal::External(h, _) => h,
        RefVal::Internal(i) => s.objs[i].hash,
    });
    let mut tracks = Vec::new();
    let mut sound_set_hash = None;
    if let Some(set_idx) = s.target_obj(o.offset + 0x44) {
        let so = &s.objs[set_idx];
        if so.class == 2 && so.size >= 12 {
            sound_set_hash = Some(format!("{:08x}", so.hash));
            let n = s.u32_at(so.offset + 8).unwrap_or(0) as usize;
            if 12 + n.saturating_mul(4) <= so.size {
                for i in 0..n {
                    if let Some(ti) = s.target_obj(so.offset + 12 + i * 4) {
                        if let Some(tr) = decode_track(s, ti, sound_streams, durations_ms) {
                            tracks.push(tr);
                        }
                    }
                }
            }
        }
    }
    let direct_n = s.u32_at(o.offset + 0x48).unwrap_or(0) as usize;
    if 0x4c + direct_n.saturating_mul(4) <= o.size {
        for i in 0..direct_n {
            if let Some(ti) = s.target_obj(o.offset + 0x4c + i * 4) {
                if let Some(tr) = decode_track(s, ti, sound_streams, durations_ms) {
                    tracks.push(tr);
                }
            }
        }
    }
    Some(RadioTrackList {
        hash: format!("{:08x}", o.hash),
        category_hash: cat_hash.map(|h| format!("{h:08x}")),
        category: cat_hash.and_then(well_known_category_name).map(str::to_string),
        sound_set_hash,
        tracks,
    })
}

/// Build a [`RadioCatalog`] from raw `schema 86` bytes plus optional parsed
/// `Sounds` (`schema 166`) metadata, `cls=8` streaming durations, pack names,
/// and localized display names.
pub fn build_catalog(
    archive: &str,
    schema86_entry: Option<String>,
    sounds_entry: Option<String>,
    schema86_bytes: &[u8],
    sounds: Option<&AudioMeta>,
    durations_ms: &HashMap<u32, u32>,
    pack_names: &HashMap<u32, String>,
    display_names: &HashMap<u32, String>,
) -> Result<RadioCatalog> {
    let s = Schema86::parse(schema86_bytes)?;
    let mut sound_streams: HashMap<u32, Vec<(String, String)>> = HashMap::new();
    if let Some(sm) = sounds {
        for o in &sm.objects {
            if !o.streams.is_empty() {
                if let Ok(h) = u32::from_str_radix(&o.hash, 16) {
                    sound_streams.insert(h, o.streams.clone());
                }
            }
        }
    }

    let mut stations = Vec::new();
    let mut seen_tracklists = HashSet::new();
    for (_idx, o) in s.objs.iter().enumerate() {
        if o.class != 16 || o.size < 0x44 {
            continue;
        }
        let n1 = s.u32_at(o.offset + 0x3c).unwrap_or(0) as usize;
        let p2 = 0x40 + n1.saturating_mul(12);
        if p2 + 4 > o.size {
            continue;
        }
        let mut tracklists = Vec::new();
        for i in 0..n1 {
            if let Some(tli) = s.target_obj(o.offset + 0x40 + i * 12) {
                if let Some(tl) = decode_tracklist(&s, tli, &sound_streams, durations_ms) {
                    seen_tracklists.insert(tli);
                    tracklists.push(tl);
                }
            }
        }
        let n2 = s.u32_at(o.offset + p2).unwrap_or(0) as usize;
        let p3 = p2 + 4 + n2.saturating_mul(8);
        let n3 = if p3 + 4 <= o.size { s.u32_at(o.offset + p3).unwrap_or(0) as usize } else { 0 };
        stations.push(RadioStation {
            hash: format!("{:08x}", o.hash),
            name: pack_names.get(&o.hash).cloned(),
            display_name: display_names.get(&o.hash).cloned(),
            tracklists,
            category_rules: n2,
            extra_rules: n3,
        });
    }

    stations.sort_by(|a, b| {
        a.display_name
            .is_none()
            .cmp(&b.display_name.is_none())
            .then_with(|| a.name.is_none().cmp(&b.name.is_none()))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.hash.cmp(&b.hash))
    });

    let mut orphan_tracklists = Vec::new();
    for (idx, o) in s.objs.iter().enumerate() {
        if o.class == 17 && !seen_tracklists.contains(&idx) {
            if let Some(tl) = decode_tracklist(&s, idx, &sound_streams, durations_ms) {
                orphan_tracklists.push(tl);
            }
        }
    }

    let mut unique_tracks = HashSet::new();
    let mut music_tracks = HashSet::new();
    let mut with_duration = HashSet::new();
    let mut with_streams = HashSet::new();
    let all_tls = stations.iter().flat_map(|st| st.tracklists.iter()).chain(orphan_tracklists.iter());
    for tl in all_tls {
        for tr in &tl.tracks {
            unique_tracks.insert(tr.hash.clone());
            if tr.title_key.is_some() {
                music_tracks.insert(tr.hash.clone());
            }
            if tr.duration_ms.is_some() {
                with_duration.insert(tr.hash.clone());
            }
            if !tr.streams.is_empty() {
                with_streams.insert(tr.hash.clone());
            }
        }
    }

    let summary = RadioSummary {
        stations: stations.len(),
        named_stations: stations.iter().filter(|st| st.name.is_some()).count(),
        localized_stations: stations.iter().filter(|st| st.display_name.is_some()).count(),
        tracklists: stations.iter().map(|st| st.tracklists.len()).sum::<usize>() + orphan_tracklists.len(),
        orphan_tracklists: orphan_tracklists.len(),
        unique_tracks: unique_tracks.len(),
        music_tracks: music_tracks.len(),
        song_metadata: s.objs.iter().filter(|o| o.class == 12).count(),
        artists: s.objs.iter().filter(|o| o.class == 7).count(),
        tracks_with_duration: with_duration.len(),
        tracks_with_streams: with_streams.len(),
    };

    Ok(RadioCatalog { archive: archive.to_string(), schema86_entry, sounds_entry, summary, stations, orphan_tracklists })
}

/// Look up localized English strings for `want` label hashes in `data.rpf`
/// (first matching `0x7a` text table in archive order is American English).
fn localized_names(game_root: &Path, work_dir: &Path, want: &[u32]) -> HashMap<u32, String> {
    if want.is_empty() {
        return HashMap::new();
    }
    let Ok(ix) = crate::scan::load_index(&crate::scan::index_path(&work_dir.join("index"), "data.rpf")) else {
        return HashMap::new();
    };
    let path = game_root.join("data.rpf");
    if !path.exists() {
        return HashMap::new();
    }
    // Global UI text tables (holding radio station names) are multi-megabyte 0x7a
    // resources (e.g. >1 MiB, 36k+ strings, one copy per language; the first in
    // archive order is American English). Scanning >= 512 KiB tables first avoids
    // decompressing 15,000+ small mission/dialogue tables.
    let mut tables: Vec<(u64, Vec<(u32, String)>)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a" && (512 * 1024..=64 << 20).contains(&e.usize))
        .filter_map(|e| {
            let b = crate::scan::read_entry(&path, e).ok()?;
            if !crate::text::is_text_table(&b) {
                return None;
            }
            let t = crate::text::parse(&b).ok()?;
            let hits: Vec<(u32, String)> = want.iter().filter_map(|h| t.get(h).map(|s| (*h, crate::text::plain(s)))).collect();
            (!hits.is_empty()).then_some((e.off, hits))
        })
        .collect();
    tables.sort_by_key(|t| t.0);
    let mut out = HashMap::new();
    for (_, hits) in tables {
        for (h, s) in hits {
            if !s.trim().is_empty() {
                out.entry(h).or_insert(s);
            }
        }
    }
    out
}

/// Extract the full [`RadioCatalog`] from an indexed audio archive (typically
/// `audio.rpf`), automatically linking `schema 166` `Sounds`, audio bank
/// streams, pack manifest station names, and `data.rpf` display names.
pub fn extract_from_archive(game_root: &Path, work_dir: &Path, archive: &crate::game::ArchiveInfo) -> Result<RadioCatalog> {
    let ix = crate::scan::load_index(&crate::scan::index_path(&work_dir.join("index"), &archive.id))?;
    let mut schema86: Option<(String, Vec<u8>)> = None;
    let mut sounds_raw: Option<(String, Vec<u8>)> = None;
    let mut pack_names: HashMap<u32, String> = HashMap::new();

    for e in &ix.entries {
        if e.kind == crate::classify::Kind::Text && e.usize <= 256 * 1024 {
            if let Ok(b) = crate::scan::read_entry(&archive.path, e) {
                let txt = String::from_utf8_lossy(&b);
                if txt.contains("RadioStation.") {
                    pack_names.extend(parse_pack_station_names(&txt));
                }
            }
            continue;
        }
        if e.kind != crate::classify::Kind::Bin {
            continue;
        }
        let Ok(b) = crate::scan::read_entry(&archive.path, e) else { continue };
        if !audiometa::is_audio_meta(&b) {
            continue;
        }
        let sc = u32::from_le_bytes(b[0..4].try_into().unwrap());
        if sc == SCHEMA_MUSIC && schema86.as_ref().is_none_or(|(_, prev)| b.len() > prev.len()) {
            schema86 = Some((e.id.clone(), b));
        } else if sc == SCHEMA_SOUNDS && sounds_raw.as_ref().is_none_or(|(_, prev)| b.len() > prev.len()) {
            sounds_raw = Some((e.id.clone(), b));
        }
    }

    let Some((s86_id, s86_bytes)) = schema86 else {
        bail!("no schema {SCHEMA_MUSIC} music metadata found in {}", archive.id);
    };

    // Collect station hashes for localized English display-name lookup.
    let parsed_s86 = Schema86::parse(&s86_bytes)?;
    let station_hashes: Vec<u32> = parsed_s86.objs.iter().filter(|o| o.class == 16).map(|o| o.hash).collect();
    let display_names = localized_names(game_root, work_dir, &station_hashes);

    // Optional Sounds (schema 166) parse + bank link + cls=8 durations.
    let banks: Vec<(u64, HashSet<u32>)> = crate::audio::load_index(work_dir, &archive.id)
        .map(|aix| aix.banks.into_iter().map(|b| (b.off, b.streams.into_iter().map(|s| s.id).collect())).collect())
        .unwrap_or_default();
    let known_streams: HashSet<u32> = banks.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    let mut sounds_id = None;
    let mut sounds_meta = None;
    let mut durations = HashMap::new();
    if let Some((sid, sbytes)) = sounds_raw {
        if let Ok(mut sm) = audiometa::parse_with(&sbytes, (!known_streams.is_empty()).then_some(&known_streams)) {
            if !banks.is_empty() {
                audiometa::link(&mut sm, &banks);
            }
            durations = audiometa::streaming_durations_ms(&sbytes, &sm);
            sounds_id = Some(sid);
            sounds_meta = Some(sm);
        }
    }

    build_catalog(
        &archive.id,
        Some(s86_id),
        sounds_id,
        &s86_bytes,
        sounds_meta.as_ref(),
        &durations,
        &pack_names,
        &display_names,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_u32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    fn push_ascii_64(v: &mut Vec<u8>, s: &str) {
        let mut buf = [0u8; 64];
        let bytes = s.as_bytes();
        buf[..bytes.len().min(64)].copy_from_slice(&bytes[..bytes.len().min(64)]);
        v.extend_from_slice(&buf);
    }

    /// Build a minimal synthetic `schema 86` file containing:
    /// - 1 `cls=16` station (`radio_example_fm`)
    /// - 2 `cls=17` tracklists: one via `cls=2` sound-set, one direct `cls=15`
    /// - 2 `cls=15` tracks (1 music track with `cls=12` song + `cls=7` artist, 1 DJ segment)
    fn synthetic_schema86() -> (Vec<u8>, u32, u32, u32) {
        let h_station = joaat("radio_example_fm");
        let h_tl_music = joaat("tl_music");
        let h_tl_dj = joaat("tl_dj");
        let h_cat_music = joaat("radio_track_category_music");
        let h_set = joaat("set_music");
        let h_track1 = joaat("trk_song_01");
        let h_track2 = joaat("trk_dj_01");
        let h_snd1 = 0x1111_2222u32;
        let h_snd2 = 0x3333_4444u32;
        let h_song = joaat("song_01");
        let h_artist = joaat("artist_01");

        // External table: (hash, kind)
        let ext_tab: Vec<(u32, u32)> = vec![
            (h_tl_music, 4), // 0
            (h_tl_dj, 4),    // 1
            (h_cat_music, 4),// 2
            (h_set, 4),      // 3
            (h_track1, 4),   // 4
            (h_track2, 4),   // 5
            (h_snd1, 2),     // 6
            (h_snd2, 2),     // 7
            (h_song, 4),     // 8
            (h_artist, 4),   // 9
        ];

        let mut data = Vec::new();
        // First word of every audio metadata data block is MAGIC.
        push_u32(&mut data, audiometa::MAGIC);
        let mut obj_idx: Vec<(u32, u32)> = Vec::new();
        let mut ext_rel_doffs: Vec<u32> = Vec::new();

        // 1. cls=16 station (0x40 + 2*12 + 4 + 0 + 4 = 0x60 bytes)
        let off_st = data.len() as u32;
        obj_idx.push((h_station, off_st));
        data.push(16);
        data.resize(off_st as usize + 8, 0);
        push_u32(&mut data, h_station);
        data.resize(off_st as usize + 0x3c, 0);
        push_u32(&mut data, 2); // n1 = 2 tracklists
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 0); // ext[0] = h_tl_music
        push_u32(&mut data, u32::MAX);
        push_u32(&mut data, 0);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 1); // ext[1] = h_tl_dj
        push_u32(&mut data, u32::MAX);
        push_u32(&mut data, 0);
        push_u32(&mut data, 0); // n2 = 0 category rules
        push_u32(&mut data, 0); // n3 = 0 extra rules

        // 2. cls=17 music tracklist using cls=2 sound-set at +0x44 (0x4c bytes)
        let off_tl1 = data.len() as u32;
        obj_idx.push((h_tl_music, off_tl1));
        data.push(17);
        data.resize(off_tl1 as usize + 8, 0);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 2); // ext[2] = h_cat_music
        data.resize(off_tl1 as usize + 0x44, 0);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 3); // ext[3] = h_set
        push_u32(&mut data, 0); // direct_count = 0

        // 3. cls=17 DJ tracklist with 1 direct cls=15 track at +0x4c (0x50 bytes)
        let off_tl2 = data.len() as u32;
        obj_idx.push((h_tl_dj, off_tl2));
        data.push(17);
        data.resize(off_tl2 as usize + 0x44, 0);
        push_u32(&mut data, u32::MAX);
        push_u32(&mut data, 1); // direct_count = 1
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 5); // ext[5] = h_track2

        // 4. cls=2 sound-set with 1 cls=15 track (16 bytes)
        let off_set = data.len() as u32;
        obj_idx.push((h_set, off_set));
        data.push(2);
        data.resize(off_set as usize + 8, 0);
        push_u32(&mut data, 1);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 4); // ext[4] = h_track1

        // 5. cls=15 music track (20 bytes)
        let off_t1 = data.len() as u32;
        obj_idx.push((h_track1, off_t1));
        data.push(15);
        data.resize(off_t1 as usize + 8, 0);
        push_u32(&mut data, h_track1);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 6); // ext[6] = h_snd1
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 8); // ext[8] = h_song

        // 6. cls=15 DJ track without song metadata (20 bytes)
        let off_t2 = data.len() as u32;
        obj_idx.push((h_track2, off_t2));
        data.push(15);
        data.resize(off_t2 as usize + 8, 0);
        push_u32(&mut data, h_track2);
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 7); // ext[7] = h_snd2
        push_u32(&mut data, u32::MAX);

        // 7. cls=12 song metadata (0x64 + 8 = 108 bytes)
        let off_song = data.len() as u32;
        obj_idx.push((h_song, off_song));
        data.push(12);
        data.resize(off_song as usize + 8, 0);
        push_u32(&mut data, h_song);
        push_ascii_64(&mut data, "EXAMPLE_SONG_KEY");
        data.resize(off_song as usize + 0x60, 0xff);
        push_u32(&mut data, 1); // 1 artist
        ext_rel_doffs.push(data.len() as u32);
        push_u32(&mut data, 9); // ext[9] = h_artist
        push_u32(&mut data, 0);

        // 8. cls=7 artist metadata (76 bytes)
        let off_art = data.len() as u32;
        obj_idx.push((h_artist, off_art));
        data.extend_from_slice(&[7, 0xaa, 0xaa, 0xaa, 0xaa]);
        push_ascii_64(&mut data, "EXAMPLE_ARTIST");
        data.resize(off_art as usize + 76, 0);

        // Assemble full file
        let mut file = Vec::new();
        push_u32(&mut file, SCHEMA_MUSIC);
        push_u32(&mut file, data.len() as u32);
        file.extend_from_slice(&data);
        // Two empty tables (len=4, count=0 each)
        for _ in 0..2 {
            push_u32(&mut file, 4);
            push_u32(&mut file, 0);
        }
        // ObjIndex
        push_u32(&mut file, obj_idx.len() as u32);
        for (h, o) in &obj_idx {
            push_u32(&mut file, *h);
            push_u32(&mut file, *o);
        }
        // Sec0, Sec1, Sec2 empty
        for _ in 0..3 {
            push_u32(&mut file, 0);
        }
        // Sec3 external refs
        push_u32(&mut file, ext_tab.len() as u32);
        for &(h, k) in &ext_tab {
            push_u32(&mut file, h);
            push_u32(&mut file, k);
        }
        // Sec4 external relocation file offsets (+8)
        push_u32(&mut file, ext_rel_doffs.len() as u32);
        for doff in ext_rel_doffs {
            push_u32(&mut file, doff + 8);
        }

        (file, h_station, h_snd1, h_snd2)
    }

    #[test]
    fn parses_synthetic_schema86_radio_catalog() {
        let (blob, h_station, h_snd1, h_snd2) = synthetic_schema86();
        let pack_names = parse_pack_station_names("Core.RadioStation.Example_FM\nCore.Speech.Ped\n");
        let mut display = HashMap::new();
        display.insert(h_station, "Example FM".to_string());
        let mut durs = HashMap::new();
        durs.insert(h_snd1, 215_000);
        durs.insert(h_snd2, 12_500);

        let sounds = AudioMeta {
            schema: SCHEMA_SOUNDS,
            data_len: 0,
            table_counts: [0, 0],
            objects: vec![audiometa::Object {
                hash: format!("{h_snd1:08x}"),
                streams: vec![("1000".to_string(), "abcd".to_string())],
                ..Default::default()
            }],
            classes: std::collections::BTreeMap::new(),
        };

        let cat = build_catalog("audio.rpf", None, None, &blob, Some(&sounds), &durs, &pack_names, &display).unwrap();
        assert_eq!(cat.summary.stations, 1);
        assert_eq!(cat.summary.named_stations, 1);
        assert_eq!(cat.summary.localized_stations, 1);
        assert_eq!(cat.summary.tracklists, 2);
        assert_eq!(cat.summary.unique_tracks, 2);
        assert_eq!(cat.summary.music_tracks, 1);
        assert_eq!(cat.summary.tracks_with_duration, 2);
        assert_eq!(cat.summary.tracks_with_streams, 1);

        let st = &cat.stations[0];
        assert_eq!(st.name.as_deref(), Some("radio_example_fm"));
        assert_eq!(st.display_name.as_deref(), Some("Example FM"));
        assert_eq!(st.tracklists.len(), 2);
        assert_eq!(st.tracklists[0].category.as_deref(), Some("radio_track_category_music"));
        assert_eq!(st.tracklists[0].tracks[0].title_key.as_deref(), Some("EXAMPLE_SONG_KEY"));
        assert_eq!(st.tracklists[0].tracks[0].artists, vec!["EXAMPLE_ARTIST"]);
        assert_eq!(st.tracklists[0].tracks[0].duration_ms, Some(215_000));
        assert_eq!(st.tracklists[0].tracks[0].streams, vec![("1000".to_string(), "abcd".to_string())]);
        assert_eq!(st.tracklists[1].tracks[0].title_key, None);
        assert_eq!(st.tracklists[1].tracks[0].duration_ms, Some(12_500));
    }

    #[test]
    fn rejects_non_music_schema() {
        let mut bad = vec![0u8; 32];
        bad[0..4].copy_from_slice(&166u32.to_le_bytes());
        bad[4..8].copy_from_slice(&4u32.to_le_bytes());
        bad[8..12].copy_from_slice(&audiometa::MAGIC.to_le_bytes());
        assert!(Schema86::parse(&bad).is_err());
    }
}
