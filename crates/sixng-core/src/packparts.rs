//! Ped parts in the content packs (`pack/<name>/<name>.rpf`).
//!
//! A few ped drawables are not in packs.rpf but in a content pack.
//! core_restofworld holds:
//! * the anatomical inserts: `bodynipplesgen_fr1_000_regular_ws00_full` and
//!   `bodygenitalsgen_<fit>_<nnn>_regular_ws00_full` (fits `fr1`, `fb1`,
//!   `fo1`, `mr1`), each with `_alt_00` to `_alt_02`;
//! * invisible stand-ins for underwear (`invisible_brabalcony_fr1_000`, …);
//! * some piercings, tights and underwear, and a second `mc1` body.
//!
//! Wardrobe items in packs.rpf name them by asset GUID
//! (`meta7a::asset_id` of the drawable name), like any other item. The
//! female body skins have no nipples painted in, and no lower-body skin has
//! genitals painted in: the game draws those parts with these inserts.
//!
//! An entry's offset is only unique inside its archive, so the copies kept
//! here carry [`KEY_BIT`] in `off`. That makes `off` a part key, not a file
//! offset; loading reads the entry's streams, and [`archive_of`] gives the
//! archive an entry belongs to by its id.

use crate::game::ArchiveInfo;
use crate::scan::Entry;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

/// Set in the `off` of every entry of [`PackParts`]: no archive is that large.
pub const KEY_BIT: u64 = 1 << 62;

#[derive(Debug, Default)]
pub struct PackParts {
    /// The content packs that have ped drawables.
    pub archives: Vec<ArchiveInfo>,
    /// Their ped drawables, one per name (the highest-detail LOD0 copy), with
    /// [`KEY_BIT`] in `off`.
    pub entries: Vec<Entry>,
    /// All same-name LOD copies for each entry in [`Self::entries`] (parallel
    /// to `entries`, each copy carrying [`KEY_BIT`] in `off`).
    copies: Vec<Vec<Entry>>,
    by_guid: HashMap<u64, usize>,
    by_name: HashMap<String, usize>,
}

impl PackParts {
    /// The drawable an asset GUID names.
    pub fn by_guid(&self, guid: u64) -> Option<&Entry> {
        self.by_guid.get(&guid).map(|&i| &self.entries[i])
    }

    /// A drawable by its lower-case name.
    pub fn by_name(&self, name: &str) -> Option<&Entry> {
        self.by_name.get(name).map(|&i| &self.entries[i])
    }

    /// All same-name LOD copies of content-pack entry `e` (each carrying [`KEY_BIT`]).
    pub fn copies_of(&self, e: &Entry) -> Option<&[Entry]> {
        let name = e.name.as_deref()?;
        let &i = self.by_name.get(&name.to_ascii_lowercase())?;
        Some(self.copies[i].as_slice())
    }

    /// The table from archives and their entries (`off` as in the index).
    ///
    /// Retains every same-name LOD copy of each content-pack ped drawable and
    /// selects the true `LOD0` copy as the primary entry in [`Self::entries`]
    /// via per-LOD complexity ranking (`outfit::rank_entries_lods`) whenever
    /// multiple copies exist on disk — preventing 2-LOD mid copies with larger
    /// total `usize` from displacing 1-LOD high copies.
    pub fn from_entries(sets: Vec<(ArchiveInfo, Vec<Entry>)>) -> Self {
        Self::from_entries_with_picker(sets, |a, copies| {
            if copies.len() > 1 && a.path.is_file() {
                let refs: Vec<&Entry> = copies.iter().collect();
                if let Some(&(best, _)) = crate::outfit::rank_entries_lods(a, &refs).first() {
                    if let Some(pos) = copies.iter().position(|c| c.off == best.off) {
                        return pos;
                    }
                }
            }
            copies
                .iter()
                .enumerate()
                .max_by_key(|(_, c)| (c.usize, std::cmp::Reverse(c.off)))
                .map_or(0, |(i, _)| i)
        })
    }

    fn from_entries_with_picker<F>(sets: Vec<(ArchiveInfo, Vec<Entry>)>, pick_lod0: F) -> Self
    where
        F: Fn(&ArchiveInfo, &[Entry]) -> usize + Sync,
    {
        use rayon::prelude::*;
        let mut t = PackParts::default();
        for (a, list) in sets {
            let mut grouped: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
            for e in list {
                if e.rtype.as_deref() != Some("dr") {
                    continue;
                }
                let Some(n) = e.name.as_ref().map(|s| s.to_ascii_lowercase()) else {
                    continue;
                };
                if !crate::outfit::is_ped_part(&n) || t.by_name.contains_key(&n) {
                    continue;
                }
                grouped.entry(n).or_default().push(e);
            }
            if grouped.is_empty() {
                continue;
            }
            let groups: Vec<(String, Vec<Entry>)> = grouped.into_iter().collect();
            let chosen_indices: Vec<usize> = groups
                .par_iter()
                .map(|(_, copies)| pick_lod0(&a, copies))
                .collect();
            for ((n, mut copies), primary_idx) in groups.into_iter().zip(chosen_indices) {
                for c in &mut copies {
                    c.off |= KEY_BIT;
                }
                let idx = primary_idx.min(copies.len() - 1);
                let primary = copies[idx].clone();
                let slot = t.entries.len();
                t.by_guid.insert(crate::meta7a::asset_id(&n), slot);
                t.by_name.insert(n, slot);
                t.entries.push(primary);
                t.copies.push(copies);
            }
            t.archives.push(a);
        }
        t
    }
}

static TABLE: OnceLock<PackParts> = OnceLock::new();

/// The ped drawables of the content packs that are indexed (read once from
/// their indexes in `<work>/index`). Empty when none is indexed.
pub fn get(game_root: &Path) -> &'static PackParts {
    TABLE.get_or_init(|| {
        let Some(work) = crate::names::work_dir() else { return PackParts::default() };
        let index = work.join("index");
        let sets = crate::game::discover(game_root)
            .into_iter()
            .filter(|a| a.id.starts_with("pack/") && a.container == "rpf9")
            .filter_map(|a| {
                let ix = crate::scan::load_index(&crate::scan::index_path(&index, &a.id)).ok()?;
                (ix.tool_version == crate::INDEX_VERSION).then_some((a, ix.entries))
            })
            .collect();
        PackParts::from_entries(sets)
    })
}

/// The table, when [`get`] has filled it.
pub fn loaded() -> Option<&'static PackParts> {
    TABLE.get()
}

/// The archive an entry belongs to: `a`, unless the entry's id names one of
/// the content packs of [`get`].
pub fn archive_of<'a>(a: &'a ArchiveInfo, e: &Entry) -> Cow<'a, ArchiveInfo> {
    let id = e.id.split('#').next().unwrap_or("").rsplit_once('@').map_or("", |x| x.0);
    if id.is_empty() || id.eq_ignore_ascii_case(&a.id) {
        return Cow::Borrowed(a);
    }
    match TABLE.get().and_then(|t| t.archives.iter().find(|x| x.id.eq_ignore_ascii_case(id))) {
        Some(x) => Cow::Owned(x.clone()),
        None => Cow::Borrowed(a),
    }
}

/// Whether a part key is a content-pack entry of [`get`].
pub fn is_pack_key(off: u64) -> bool {
    off & KEY_BIT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(archive: &str, off: u64, name: &str, usize: u64) -> Entry {
        Entry { id: format!("{archive}@{off:x}"), off, csize: usize / 2, usize, streams: vec![[off, usize / 2, usize]], kind: crate::classify::Kind::RageObj, sub: String::new(), ext: "rsc".into(), name: Some(name.into()), rtype: Some("dr".into()), members: vec![] }
    }

    fn archive(id: &str) -> ArchiveInfo {
        ArchiveInfo { id: id.into(), path: id.into(), size: 0, container: "rpf9".into() }
    }

    #[test]
    fn guid_and_name_lookup_with_part_keys() {
        let pack = "pack/core_restofworld/core_restofworld.rpf";
        let n = "bodynipplesgen_fr1_000_regular_ws00_full";
        let t = PackParts::from_entries(vec![(archive(pack), vec![entry(pack, 0xb47010, n, 3712), entry(pack, 0xb43010, n, 14976), entry(pack, 0x1000, "cvar_am_kidney_01a", 10)])]);
        // one entry per name, the largest copy, keyed apart from packs.rpf offsets
        assert_eq!(t.entries.len(), 1);
        let e = t.by_guid(crate::meta7a::asset_id(n)).unwrap();
        assert_eq!(e.off, 0xb43010 | KEY_BIT);
        assert!(is_pack_key(e.off) && !is_pack_key(0xb43010));
        // loading reads the streams, which keep the file offset
        assert_eq!(e.streams[0][0], 0xb43010);
        assert_eq!(t.by_name(n).unwrap().id, format!("{pack}@b43010"));
        assert!(t.by_name("cvar_am_kidney_01a").is_none());
        // all same-name copies are retained (each carrying KEY_BIT) for full LOD chains
        let copies = t.copies_of(e).unwrap();
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|c| is_pack_key(c.off)));
    }

    #[test]
    fn pack_parts_picks_smaller_usize_high_lod0_over_larger_two_lod_mid_copy() {
        let pack = "pack/core_restofworld/core_restofworld.rpf";
        let n = "basebottomstights_fr1_006_stockings_hw_high_full";
        let mid = entry(pack, 0xab4010, n, 366_336);
        let high = entry(pack, 0xad7010, n, 289_520);
        let low = entry(pack, 0xaf5010, n, 95_216);
        // Simulate per-LOD complexity ranking: 1-LOD high copy (3361 verts)
        // outranks 2-LOD mid copy (2368 + 1809 verts, larger total usize) and
        // 1-LOD low copy (792 verts).
        let t = PackParts::from_entries_with_picker(
            vec![(archive(pack), vec![mid.clone(), high.clone(), low.clone()])],
            |_a, copies| {
                let mut variants = Vec::new();
                for (i, c) in copies.iter().enumerate() {
                    match c.off {
                        0xab4010 => {
                            variants.push((i, 0usize, 2368u64, 14_384u64, 142_208u64, c.usize, c.off));
                            variants.push((i, 1usize, 1809u64, 9_840u64, 108_668u64, c.usize, c.off));
                        }
                        0xad7010 => variants.push((i, 0usize, 3361u64, 22_344u64, 201_000u64, c.usize, c.off)),
                        _ => variants.push((i, 0usize, 792u64, 4_800u64, 48_000u64, c.usize, c.off)),
                    }
                }
                let ranked = crate::outfit::rank_lod_variants(&variants);
                assert_eq!(ranked, vec![(1, 0), (0, 0), (0, 1), (2, 0)]);
                ranked[0].0
            },
        );
        assert_eq!(t.entries.len(), 1);
        let primary = t.by_name(n).unwrap();
        assert_eq!(primary.id, format!("{pack}@ad7010"));
        assert_eq!(t.by_guid(crate::meta7a::asset_id(n)).unwrap().id, format!("{pack}@ad7010"));
        assert_eq!(t.copies_of(primary).unwrap().len(), 3);
    }

    #[test]
    fn archive_of_keeps_the_main_archive() {
        let packs = archive("packs.rpf");
        let e = entry("packs.rpf", 0x63b7010, "hand_fr1_000_nude_cull", 10);
        assert_eq!(archive_of(&packs, &e).id, "packs.rpf");
    }
}
