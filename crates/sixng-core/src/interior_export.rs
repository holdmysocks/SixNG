//! Assembled MLO interior scene exporter (`sixng interior-export`).
//!
//! Discovers interior (`CMloArchetypeDef` / `0x10506455`) resources in an
//! archive (default `levels.rpf`), resolves every placed prop and shell model
//! across all indexed archives, decodes each unique drawable once with its
//! PBR textures and per-instance `tint_row` palette variants, and writes a
//! single assembled scene:
//!
//! - `<out>/interiors/<slug>/<slug>.glb` — true glTF 2.0 instanced scene with
//!   room (`Room_*`) and entity-set (`EntitySet_*`) hierarchy nodes and shared
//!   meshes/textures.
//! - `<out>/interiors/<slug>/<slug>.obj` + `.mtl` — optional Wavefront OBJ+MTL
//!   with every placed instance transformed into scene space (`--obj`).
//! - `<out>/interiors/<slug>/scene.json` — interior manifest (rooms, portals,
//!   entity sets, world instances, placed entities, and export statistics).

use crate::bounds;
use crate::classify::Kind;
use crate::export::{self, ExportOptions, ExportedItem, LodSelection, ModelResolver, Workspace};
use crate::game::ArchiveInfo;
use crate::gltf::{self, Material, NodeGroup, SceneAsset, SceneInstance, SceneLight, SceneLightKind, SceneRootTransform, TriPrim};
use crate::lights::{self, Light, LightSet};
use crate::meta7a::{self, Entity, Meta, Mlo, MloInstance};
use crate::resource::Resource;
use crate::scan::{ArchiveIndex, Entry};
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// One placed world instance of an MLO interior (`CMloInstanceDef`).
#[derive(Debug, Clone, Serialize)]
pub struct WorldInstanceInfo {
    pub map_id: String,
    pub position: [f32; 3],
    pub rotation_world: [f32; 4],
    pub gltf: meta7a::GltfTransform,
    pub bbox_world: [[f32; 3]; 2],
}

/// Summary of one discoverable MLO interior archetype in an archive.
#[derive(Debug, Clone, Serialize)]
pub struct InteriorCatalogEntry {
    pub file_id: String,
    pub archetype_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archetype_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_name: Option<String>,
    pub display_name: String,
    pub entity_count: usize,
    pub room_count: usize,
    pub portal_count: usize,
    pub entity_set_count: usize,
    pub rooms: Vec<String>,
    pub entity_sets: Vec<String>,
    /// Sample of resolved model names inside this interior (shell + notable props).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sample_models: Vec<String>,
    pub bbox: [[f32; 3]; 2],
    pub world_instances: Vec<WorldInstanceInfo>,
    /// All unique lowercase model names in this interior (for search matching, not serialized).
    #[serde(skip)]
    pub search_models: Vec<String>,
}

/// Options controlling `export_interior`.
#[derive(Debug, Clone)]
pub struct InteriorExportOptions {
    pub out: PathBuf,
    /// Optional room filters (case-insensitive substring match against room name, hash, or index).
    pub rooms: Vec<String>,
    /// Optional entity-set filters to include (case-insensitive substring match against name or hash).
    pub entity_sets: Vec<String>,
    /// Include all entity sets (default false: base interior entities only).
    pub all_entity_sets: bool,
    /// Include `render: false` proxy/placeholder entities (default false).
    pub include_proxies: bool,
    /// Place the assembled interior in RAGE world space using a `CMloInstanceDef` transform.
    pub world: bool,
    /// Which world instance index to use when `--world` is set (default 0).
    pub instance: usize,
    /// Also write Wavefront `.obj` + `.mtl`.
    pub obj: bool,
    /// Skip decoding/writing PNG textures (geometry-only fast export).
    pub no_textures: bool,
    /// Include MLO punctual lights as `KHR_lights_punctual` nodes in GLB (default true).
    pub include_lights: bool,
    /// Include translucent MLO portal quads under a `Portals` group node.
    pub include_portals: bool,
    /// Include linked interior physics collision mesh under a `Collision` group node.
    pub include_collision: bool,
    /// Optional explicit bounds entry ID (e.g. `levels.rpf@<hex>`) for `--collision`.
    pub collision_id: Option<String>,
    /// Include translucent room reflection-probe boxes (`7bef699e`) under `ReflectionProbes`.
    pub include_probes: bool,
    /// Desired LOD selection (default `LodSelection::Default` = highest-detail LOD).
    pub lod: LodSelection,
}

impl Default for InteriorExportOptions {
    fn default() -> Self {
        Self {
            out: PathBuf::from("out"),
            rooms: Vec::new(),
            entity_sets: Vec::new(),
            all_entity_sets: false,
            include_proxies: false,
            world: false,
            instance: 0,
            obj: false,
            no_textures: false,
            include_lights: true,
            include_portals: false,
            include_collision: false,
            collision_id: None,
            include_probes: false,
            lod: LodSelection::Default,
        }
    }
}

/// Report returned by `export_interior`.
#[derive(Debug, Clone, Serialize)]
pub struct InteriorExportResult {
    pub file_id: String,
    pub archetype_hash: String,
    pub display_name: String,
    pub slug: String,
    pub coordinate_space: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world_instance: Option<WorldInstanceInfo>,
    pub total_entities: usize,
    pub placed_instances: usize,
    pub unique_models: usize,
    pub mesh_variants: usize,
    pub triangles: usize,
    pub vertices: usize,
    pub lights_exported: usize,
    pub portals_exported: usize,
    pub probes_exported: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collision_id: Option<String>,
    pub collision_triangles: usize,
    pub skipped_proxies: BTreeMap<String, usize>,
    pub skipped_entity_sets: BTreeMap<String, usize>,
    pub skipped_by_room_filter: usize,
    pub unresolved_models: usize,
    pub decode_failed_models: usize,
    pub rooms: Vec<String>,
    pub available_entity_sets: Vec<String>,
    pub glb_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub obj_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtl_file: Option<String>,
    pub manifest_file: String,
}

fn hex8(h: u32) -> String {
    format!("{h:08x}")
}

fn lookup_field(h: u32) -> Option<String> {
    crate::names::lookup(h, crate::names::Ctx::Field)
}

fn xform_pt(inst: &MloInstance, p: [f32; 3]) -> [f32; 3] {
    let v = crate::lights::rotate(inst.rotation_world, p);
    [inst.position[0] + v[0], inst.position[1] + v[1], inst.position[2] + v[2]]
}

fn xform_bbox(inst: &MloInstance, bb: [[f32; 3]; 2]) -> [[f32; 3]; 2] {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for ix in 0..2 {
        for iy in 0..2 {
            for iz in 0..2 {
                let p = xform_pt(inst, [bb[ix][0], bb[iy][1], bb[iz][2]]);
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
    }
    [lo, hi]
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_us = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "interior".to_string()
    } else if trimmed.len() > 80 {
        trimmed[..80].trim_matches('_').to_string()
    } else {
        trimmed
    }
}

fn pick_shell_name(ents: &[Entity], mlo: &Mlo) -> Option<String> {
    let idxs: Vec<usize> = if mlo.entities.is_empty() {
        (0..ents.len()).collect()
    } else {
        mlo.entities.clone()
    };
    let mut best_shell: Option<&str> = None;
    let mut best_int: Option<&str> = None;
    let mut first_renderable: Option<&str> = None;
    for &i in &idxs {
        let Some(e) = ents.get(i) else { continue };
        let Some(name) = e.name.as_deref() else { continue };
        let low = name.to_ascii_lowercase();
        if e.render == Some(false) {
            continue;
        }
        if first_renderable.is_none() {
            first_renderable = Some(name);
        }
        if low.contains("shell") && best_shell.is_none() {
            best_shell = Some(name);
        }
        if (low.starts_with("int_") || low.contains("_int_") || low.contains("_mlo")) && best_int.is_none() {
            best_int = Some(name);
        }
    }
    best_shell
        .or(best_int)
        .or(first_renderable)
        .map(|s| s.to_string())
}

fn room_label(index: usize, name_hash: u32) -> String {
    match lookup_field(name_hash) {
        Some(n) => format!("Room_{n}"),
        None => format!("Room_{index:02}_{name_hash:08x}"),
    }
}

fn entity_set_label(name_hash: u32) -> String {
    match lookup_field(name_hash) {
        Some(n) => format!("EntitySet_{n}"),
        None => format!("EntitySet_{name_hash:08x}"),
    }
}

fn catalog_entry_from_meta(
    file_id: &str,
    m: &Meta,
    mlo: &Mlo,
    model_names: &HashMap<u32, (String, String)>,
    world_instances: Vec<WorldInstanceInfo>,
) -> InteriorCatalogEntry {
    let arch_hash = hex8(mlo.name);
    let arch_name = lookup_field(mlo.name);
    let mf = meta7a::map_file(m.r, model_names);
    let ents: &[Entity] = mf.as_ref().map(|x| x.entities.as_slice()).unwrap_or(&[]);
    let shell_name = pick_shell_name(ents, mlo);
    let display_name = arch_name
        .clone()
        .or_else(|| shell_name.clone())
        .unwrap_or_else(|| arch_hash.clone());
    let rooms: Vec<String> = mlo
        .room_defs
        .iter()
        .enumerate()
        .map(|(i, r)| lookup_field(r.name).unwrap_or_else(|| format!("room_{i:02}_{:08x}", r.name)))
        .collect();
    let entity_sets: Vec<String> = mlo
        .entity_sets
        .iter()
        .map(|s| lookup_field(s.name).unwrap_or_else(|| hex8(s.name)))
        .collect();

    let mut seen = HashSet::new();
    let mut search_models = Vec::new();
    let mut sample_models = Vec::new();
    for e in ents {
        if let Some(n) = e.name.as_deref() {
            let low = n.to_ascii_lowercase();
            if seen.insert(low.clone()) {
                if sample_models.len() < 10 && e.render != Some(false) {
                    sample_models.push(n.to_string());
                }
                search_models.push(low);
            }
        }
    }

    InteriorCatalogEntry {
        file_id: file_id.to_string(),
        archetype_hash: arch_hash,
        archetype_name: arch_name,
        shell_name,
        display_name,
        entity_count: if mlo.entities.is_empty() { ents.len() } else { mlo.entities.len() },
        room_count: mlo.room_defs.len(),
        portal_count: mlo.portals.len(),
        entity_set_count: mlo.entity_sets.len(),
        rooms,
        entity_sets,
        sample_models,
        bbox: mlo.bbox,
        world_instances,
        search_models,
    }
}

/// Read interior file IDs from `<work>/index/interior_entities.jsonl` when
/// available (read-only) so `scan_catalog` only parses the ~1.7 K interior
/// metas instead of all ~188 K map metas.
fn indexed_interior_file_ids(ws: &Workspace, archive_id: &str) -> Option<HashSet<String>> {
    let p = ws.index_dir().join("interior_entities.jsonl");
    let text = fs::read_to_string(p).ok()?;
    let prefix = format!("{archive_id}@");
    let mut ids = HashSet::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(sp) = v["space"].as_str() else { continue };
        if sp != "interior" && sp != "world+interior" {
            continue;
        }
        if let Some(id) = v["map"].as_str() {
            if id.starts_with(&prefix) {
                ids.insert(id.to_string());
            }
        }
    }
    (!ids.is_empty()).then_some(ids)
}

fn candidate_out_dirs<'a>(out_dir: Option<&'a Path>, ws: &'a Workspace) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = out_dir {
        dirs.push(d.to_path_buf());
    }
    let work_out = ws.work.join("out");
    if !dirs.iter().any(|d| d == &work_out) {
        dirs.push(work_out);
    }
    dirs
}

/// Read placed world instances from `<out>/placements/<archive>/interiors.jsonl`
/// (or `<work>/out/...`) when already exported, keyed by lowercase 8-hex archetype hash.
fn load_world_instances_jsonl(dirs: &[PathBuf], archive_id: &str) -> HashMap<String, Vec<WorldInstanceInfo>> {
    let stem = archive_id.trim_end_matches(".rpf");
    let Some(path) = dirs
        .iter()
        .map(|d| d.join("placements").join(stem).join("interiors.jsonl"))
        .find(|p| p.exists())
    else {
        return HashMap::new();
    };
    let Ok(f) = File::open(path) else { return HashMap::new() };
    let mut map: HashMap<String, Vec<WorldInstanceInfo>> = HashMap::new();
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let (Some(arch), Some(map_id)) = (v["archetype"].as_str(), v["map"].as_str()) else { continue };
        let Ok(position) = serde_json::from_value::<[f32; 3]>(v["position"].clone()) else { continue };
        let Ok(rotation_world) = serde_json::from_value::<[f32; 4]>(v["rotation_world"].clone()) else { continue };
        let gltf = meta7a::gltf_transform(
            position,
            [-rotation_world[0], -rotation_world[1], -rotation_world[2], rotation_world[3]],
            1.0,
            1.0,
        );
        let bbox_world = serde_json::from_value::<[[f32; 3]; 2]>(v["bbox_world"].clone())
            .or_else(|_| {
                serde_json::from_value::<[[f32; 3]; 2]>(v["bbox"].clone()).map(|bb| {
                    let inst = MloInstance {
                        archetype: 0,
                        position,
                        rotation_world,
                        gltf: gltf.clone(),
                    };
                    xform_bbox(&inst, bb)
                })
            })
            .unwrap_or([[0.0; 3]; 2]);
        map.entry(arch.to_ascii_lowercase()).or_default().push(WorldInstanceInfo {
            map_id: map_id.to_string(),
            position,
            rotation_world,
            gltf,
            bbox_world,
        });
    }
    map
}

/// Scan an archive (`levels.rpf`) for all `CMloArchetypeDef` interiors and
/// their placed `CMloInstanceDef` world transforms.
///
/// Uses `<work>/index/interior_entities.jsonl` (read-only) when present to
/// skip non-interior metas (~100x faster).
pub fn scan_catalog(
    ws: &Workspace,
    archive: &ArchiveInfo,
    entries: &[&Entry],
    model_names: &HashMap<u32, (String, String)>,
    out_dir: Option<&Path>,
) -> Vec<InteriorCatalogEntry> {
    crate::names::set_work_dir(&ws.work);
    let indexed_ids = indexed_interior_file_ids(ws, &archive.id);
    let dirs = candidate_out_dirs(out_dir, ws);
    let preloaded_wins = load_world_instances_jsonl(&dirs, &archive.id);
    let metas: Vec<&Entry> = entries
        .iter()
        .copied()
        .filter(|e| {
            e.kind == Kind::Resource
                && e.sub == "7a"
                && indexed_ids.as_ref().is_none_or(|ids| ids.contains(&e.id))
        })
        .collect();

    // Parallel scan: keep only metas that actually contain MLO archetypes or instances.
    struct RawHit {
        id: String,
        off: u64,
        mlos: Vec<Mlo>,
        instances: Vec<MloInstance>,
        entry_models: Vec<(u32, String, bool)>,
    }

    let hits: Vec<RawHit> = metas
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&archive.path, e).ok()?;
            let m = Meta::parse(&r)?;
            let has_mlo = !m.objects(meta7a::MLO_ARCHETYPE).is_empty();
            let has_inst = !m.objects(meta7a::MLO_INSTANCE).is_empty();
            if !has_mlo && !has_inst {
                return None;
            }
            let mlos = if has_mlo { meta7a::mlos(&m) } else { Vec::new() };
            let instances = if has_inst { meta7a::mlo_instances(&m) } else { Vec::new() };
            let mut entry_models = Vec::new();
            if has_mlo {
                for &o in &m.objects(meta7a::ENTITY) {
                    let a = r.u32(o + 0x44);
                    if let Some((nm, _)) = model_names.get(&a) {
                        let proxy = meta7a::render_hint(Some(nm.as_str()), true).is_some();
                        entry_models.push((a, nm.clone(), proxy));
                    }
                }
            }
            Some(RawHit { id: e.id.clone(), off: e.off, mlos, instances, entry_models })
        })
        .collect();

    let mut inst_by_arch: HashMap<u32, Vec<(String, MloInstance)>> = HashMap::new();
    for h in &hits {
        for inst in &h.instances {
            inst_by_arch
                .entry(inst.archetype)
                .or_default()
                .push((h.id.clone(), inst.clone()));
        }
    }

    let mut out: Vec<(u64, InteriorCatalogEntry)> = Vec::new();
    for h in hits {
        for mlo in h.mlos {
            let arch_hash = hex8(mlo.name);
            let arch_name = lookup_field(mlo.name);
            let mut best_shell: Option<String> = None;
            let mut best_int: Option<String> = None;
            let mut first_renderable: Option<String> = None;
            let mut seen = HashSet::new();
            let mut search_models = Vec::new();
            let mut sample_models = Vec::new();
            for (_, nm, is_proxy) in &h.entry_models {
                let low = nm.to_ascii_lowercase();
                if !is_proxy {
                    if first_renderable.is_none() {
                        first_renderable = Some(nm.clone());
                    }
                    if low.contains("shell") && best_shell.is_none() {
                        best_shell = Some(nm.clone());
                    }
                    if (low.starts_with("int_") || low.contains("_int_") || low.contains("_mlo")) && best_int.is_none() {
                        best_int = Some(nm.clone());
                    }
                }
                if seen.insert(low.clone()) {
                    if !is_proxy && sample_models.len() < 10 {
                        sample_models.push(nm.clone());
                    }
                    search_models.push(low);
                }
            }
            let shell_name = best_shell.or(best_int).or(first_renderable);
            let display_name = arch_name
                .clone()
                .or_else(|| shell_name.clone())
                .unwrap_or_else(|| arch_hash.clone());
            let rooms: Vec<String> = mlo
                .room_defs
                .iter()
                .enumerate()
                .map(|(i, r)| lookup_field(r.name).unwrap_or_else(|| format!("room_{i:02}_{:08x}", r.name)))
                .collect();
            let entity_sets: Vec<String> = mlo
                .entity_sets
                .iter()
                .map(|s| lookup_field(s.name).unwrap_or_else(|| hex8(s.name)))
                .collect();
            let mut world_instances: Vec<WorldInstanceInfo> = inst_by_arch
                .get(&mlo.name)
                .into_iter()
                .flatten()
                .map(|(map_id, inst)| WorldInstanceInfo {
                    map_id: map_id.clone(),
                    position: inst.position,
                    rotation_world: inst.rotation_world,
                    gltf: inst.gltf.clone(),
                    bbox_world: xform_bbox(inst, mlo.bbox),
                })
                .collect();
            if world_instances.is_empty() {
                if let Some(pre) = preloaded_wins.get(&arch_hash) {
                    world_instances = pre.clone();
                }
            }

            out.push((
                h.off,
                InteriorCatalogEntry {
                    file_id: h.id.clone(),
                    archetype_hash: arch_hash,
                    archetype_name: arch_name,
                    shell_name,
                    display_name,
                    entity_count: mlo.entities.len().max(h.entry_models.len()),
                    room_count: mlo.room_defs.len(),
                    portal_count: mlo.portals.len(),
                    entity_set_count: mlo.entity_sets.len(),
                    rooms,
                    entity_sets,
                    sample_models,
                    bbox: mlo.bbox,
                    world_instances,
                    search_models,
                },
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.archetype_hash.cmp(&b.1.archetype_hash)));
    out.into_iter().map(|(_, e)| e).collect()
}

/// Filter a catalog by an optional case-insensitive substring query matching
/// file ID, archetype hash/name, shell/display name, room names, entity-set
/// names, or model names placed inside the interior.
pub fn filter_catalog<'a>(catalog: &'a [InteriorCatalogEntry], query: Option<&str>) -> Vec<&'a InteriorCatalogEntry> {
    let Some(q) = query.map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return catalog.iter().collect();
    };
    let ql = q.to_ascii_lowercase();
    catalog
        .iter()
        .filter(|c| {
            c.file_id.to_ascii_lowercase().contains(&ql)
                || c.archetype_hash.eq_ignore_ascii_case(&ql)
                || c.display_name.to_ascii_lowercase().contains(&ql)
                || c.archetype_name.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&ql))
                || c.shell_name.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains(&ql))
                || c.rooms.iter().any(|r| r.to_ascii_lowercase().contains(&ql))
                || c.entity_sets.iter().any(|s| s.to_ascii_lowercase().contains(&ql))
                || c.search_models.iter().any(|m| m.contains(&ql))
        })
        .collect()
}

fn find_direct_entry<'a>(entries: &'a [Entry], query: &str) -> Option<&'a Entry> {
    let q = query.trim();
    if let Some(e) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(q)) {
        return Some(e);
    }
    let hex_str = q.strip_prefix("0x").or_else(|| q.strip_prefix("0X")).unwrap_or(q);
    if !hex_str.is_empty() && hex_str.len() <= 16 && hex_str.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Ok(off) = u64::from_str_radix(hex_str, 16) {
            if let Some(e) = entries.iter().find(|e| e.kind == Kind::Resource && e.sub == "7a" && e.off == off) {
                return Some(e);
            }
        }
    }
    None
}

fn find_world_instances_for_arch(archive: &ArchiveInfo, entries: &[Entry], archetype: u32, mlo_bbox: [[f32; 3]; 2]) -> Vec<WorldInstanceInfo> {
    let metas: Vec<&Entry> = entries
        .iter()
        .filter(|e| e.kind == Kind::Resource && e.sub == "7a")
        .collect();
    let mut found: Vec<(u64, WorldInstanceInfo)> = metas
        .par_iter()
        .flat_map_iter(|e| {
            let Ok(r) = Resource::load_sys(&archive.path, e) else { return Vec::new() };
            let Some(m) = Meta::parse(&r) else { return Vec::new() };
            if m.objects(meta7a::MLO_INSTANCE).is_empty() {
                return Vec::new();
            }
            meta7a::mlo_instances(&m)
                .into_iter()
                .filter(|inst| inst.archetype == archetype)
                .map(|inst| {
                    (
                        e.off,
                        WorldInstanceInfo {
                            map_id: e.id.clone(),
                            position: inst.position,
                            rotation_world: inst.rotation_world,
                            gltf: inst.gltf.clone(),
                            bbox_world: xform_bbox(&inst, mlo_bbox),
                        },
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort_by_key(|(off, _)| *off);
    found.into_iter().map(|(_, w)| w).collect()
}

fn pick_lod_groups(built: &export::BuiltDrawable, sel: &LodSelection) -> Vec<NodeGroup> {
    let avail: Vec<usize> = built
        .lod_groups
        .iter()
        .enumerate()
        .filter(|(_, gs)| gs.iter().any(|g| !g.prims.is_empty()))
        .map(|(i, _)| i)
        .collect();
    if avail.is_empty() {
        return built.part_groups.clone();
    }
    let chosen = match sel {
        LodSelection::Default | LodSelection::All => avail[0],
        LodSelection::Only(want) => {
            if let Some(&w) = want.iter().find(|w| avail.contains(w)) {
                w
            } else {
                let target = want.first().copied().unwrap_or(0);
                *avail.iter().min_by_key(|&&a| a.abs_diff(target)).unwrap_or(&avail[0])
            }
        }
    };
    built.lod_groups[chosen].clone()
}

/// Transform a RAGE Z-up `TriPrim` by an entity's interior-local transform
/// (and optional world MLO instance transform) for merged Wavefront OBJ output.
pub(crate) fn transform_prim_rage(
    prim: &TriPrim,
    pos: [f32; 3],
    rot_world: [f32; 4],
    scale_xy: f32,
    scale_z: f32,
    world: Option<([f32; 3], [f32; 4])>,
    mat_offset: usize,
) -> TriPrim {
    let sxy = if scale_xy.is_finite() && scale_xy.abs() > 1e-6 { scale_xy } else { 1.0 };
    let sz = if scale_z.is_finite() && scale_z.abs() > 1e-6 { scale_z } else { 1.0 };
    let inv_sxy = 1.0 / sxy;
    let inv_sz = 1.0 / sz;

    let xform_pos = |v: [f32; 3]| -> [f32; 3] {
        let scaled = [v[0] * sxy, v[1] * sxy, v[2] * sz];
        let r = crate::lights::rotate(rot_world, scaled);
        let p = [r[0] + pos[0], r[1] + pos[1], r[2] + pos[2]];
        match world {
            Some((wp, wq)) => {
                let wr = crate::lights::rotate(wq, p);
                [wr[0] + wp[0], wr[1] + wp[1], wr[2] + wp[2]]
            }
            None => p,
        }
    };
    let xform_nrm = |n: [f32; 3]| -> [f32; 3] {
        let scaled = [n[0] * inv_sxy, n[1] * inv_sxy, n[2] * inv_sz];
        let r = crate::lights::rotate(rot_world, scaled);
        let r = match world {
            Some((_, wq)) => crate::lights::rotate(wq, r),
            None => r,
        };
        let len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt();
        if len > 1e-6 {
            [r[0] / len, r[1] / len, r[2] / len]
        } else {
            [0.0, 0.0, 1.0]
        }
    };

    let mut out = prim.clone();
    out.positions = prim.positions.iter().map(|&v| xform_pos(v)).collect();
    out.normals = prim.normals.as_ref().map(|ns| ns.iter().map(|&n| xform_nrm(n)).collect());
    out.tangents = None;
    out.material = prim.material.map(|m| m + mat_offset);
    out
}

fn srgb_to_linear(u: u8) -> f32 {
    let c = u as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn parse_rgb_hex(hex: &str) -> [f32; 3] {
    if hex.len() >= 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(255);
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(255);
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(255);
        [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)]
    } else {
        [1.0, 1.0, 1.0]
    }
}

fn tc_modifier_names(ws: &Workspace) -> HashMap<u32, String> {
    let Ok(a) = ws.resolve("common") else { return HashMap::new() };
    let Ok(ix) = ws.load_index(&a) else { return HashMap::new() };
    let entries: Vec<&Entry> = ix.entries.iter().collect();
    let Ok(d) = crate::timecycle::decode(&a.path, &entries) else { return HashMap::new() };
    d.modifiers
        .iter()
        .filter_map(|m| m["name"].as_str())
        .map(|n| (meta7a::joaat(n), n.to_string()))
        .collect()
}

/// Stream-read pre-exported archetype light sets from `<out>/lights/<archive>/sets.jsonl`
/// (or `<work>/out/...`) when present, filtering strictly to `wanted_arches` so
/// large `sets.jsonl` files (~500 MB) scan in <0.5 s with minimal memory.
fn load_archetype_light_sets_jsonl(
    dirs: &[PathBuf],
    archive_id: &str,
    wanted_arches: &HashSet<u32>,
) -> HashMap<u32, Vec<Light>> {
    if wanted_arches.is_empty() {
        return HashMap::new();
    }
    let stem = archive_id.trim_end_matches(".rpf");
    let Some(path) = dirs
        .iter()
        .map(|d| d.join("lights").join(stem).join("sets.jsonl"))
        .find(|p| p.exists())
    else {
        return HashMap::new();
    };
    let Ok(f) = File::open(path) else { return HashMap::new() };
    let mut reader = BufReader::with_capacity(256 * 1024, f);
    let mut line = String::new();
    let mut map: HashMap<u32, Vec<Light>> = HashMap::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if line.contains("\"owner\":\"archetype\"") {
            if let Some(pos) = line.find("\"archetype\":\"") {
                let hex_start = pos + 13;
                if let Some(arch_s) = line.get(hex_start..hex_start + 8) {
                    if let Ok(arch) = u32::from_str_radix(arch_s, 16) {
                        // First archetype definition wins (matches `export_lights`:
                        // the same archetype can appear in multiple map files).
                        if wanted_arches.contains(&arch) && !map.contains_key(&arch) {
                            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                                if let Some(arr) = v["lights"].as_array() {
                                    let mut ls = Vec::with_capacity(arr.len());
                                    for lv in arr {
                                        let pos = serde_json::from_value::<[f32; 3]>(lv["position"].clone()).unwrap_or([0.0; 3]);
                                        let dir = serde_json::from_value::<[f32; 3]>(lv["direction"].clone()).unwrap_or([0.0, 0.0, -1.0]);
                                        let tan = serde_json::from_value::<[f32; 3]>(lv["tangent"].clone()).unwrap_or([1.0, 0.0, 0.0]);
                                        let ext = serde_json::from_value::<[f32; 3]>(lv["extents"].clone()).unwrap_or([0.0; 3]);
                                        ls.push(Light {
                                            position: pos,
                                            colour: lv["colour"].as_str().unwrap_or("ffffff").to_string(),
                                            colour2: lv["colour2"].as_str().unwrap_or("ffffff").to_string(),
                                            colour3: lv["colour3"].as_str().unwrap_or("ffffff").to_string(),
                                            direction: dir,
                                            tangent: tan,
                                            v0: [0.0; 4],
                                            light_type: lv["light_type"].as_u64().unwrap_or(1) as u32,
                                            intensity: lv["intensity"].as_f64().unwrap_or(1.0) as f32,
                                            range: lv["range"].as_f64().unwrap_or(0.0) as f32,
                                            falloff_exponent: lv["falloff_exponent"].as_f64().unwrap_or(8.0) as f32,
                                            corona_size: lv["corona_size"].as_f64().unwrap_or(0.0) as f32,
                                            corona_intensity: lv["corona_intensity"].as_f64().unwrap_or(0.0) as f32,
                                            vol_intensity: lv["vol_intensity"].as_f64().unwrap_or(0.0) as f32,
                                            flashiness: lv["flashiness"].as_u64().unwrap_or(0) as u8,
                                            light_fade_distance: lv["light_fade_distance"].as_u64().unwrap_or(0) as u8,
                                            shadow_fade_distance: lv["shadow_fade_distance"].as_u64().unwrap_or(0) as u8,
                                            cone_inner: lv["cone_inner"].as_f64().unwrap_or(0.0) as f32,
                                            cone_outer: lv["cone_outer"].as_f64().unwrap_or(45.0) as f32,
                                            time_flags: lv["time_flags"].as_str().unwrap_or("ffffff").to_string(),
                                            night_only: lv["night_only"].as_bool().unwrap_or(false),
                                            extents: ext,
                                            fields: BTreeMap::new(),
                                        });
                                    }
                                    if !ls.is_empty() {
                                        map.insert(arch, ls);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        line.clear();
    }
    map
}

fn build_scene_light(
    name: String,
    entity_index: usize,
    room: Option<&str>,
    entity: &Entity,
    l: &Light,
) -> (SceneLight, Value) {
    let sxy = if entity.scale_xy.is_finite() && entity.scale_xy.abs() > 1e-6 { entity.scale_xy } else { 1.0 };
    let sz = if entity.scale_z.is_finite() && entity.scale_z.abs() > 1e-6 { entity.scale_z } else { 1.0 };
    let local_p = [l.position[0] * sxy, l.position[1] * sxy, l.position[2] * sz];
    let rot_p = lights::rotate(entity.rotation_world, local_p);
    let p_rage = [
        entity.position[0] + rot_p[0],
        entity.position[1] + rot_p[1],
        entity.position[2] + rot_p[2],
    ];
    let d_rage = lights::rotate(entity.rotation_world, l.direction);
    let translation = [p_rage[0], p_rage[2], -p_rage[1]];
    let dir_yup = [d_rage[0], d_rage[2], -d_rage[1]];
    let rotation = gltf::neg_z_to_dir_quat(dir_yup);
    let color = parse_rgb_hex(&l.colour);
    let kind = if l.light_type == 2 {
        SceneLightKind::Spot {
            inner_cone_rad: l.cone_inner.to_radians(),
            outer_cone_rad: l.cone_outer.to_radians(),
        }
    } else {
        SceneLightKind::Point
    };
    let type_name = match l.light_type {
        1 => "point",
        2 => "spot",
        4 => "capsule",
        _ => "other",
    };
    let extras = json!({
        "entity_index": entity_index,
        "room": room,
        "rage_light_type": type_name,
        "colour_hex": l.colour,
        "time_flags": l.time_flags,
        "night_only": l.night_only,
        "falloff_exponent": l.falloff_exponent,
        "corona_size": l.corona_size,
        "corona_intensity": l.corona_intensity,
        "vol_intensity": l.vol_intensity,
        "extents": l.extents,
    });
    let manifest_row = json!({
        "name": name,
        "entity_index": entity_index,
        "room": room,
        "type": type_name,
        "position": p_rage,
        "direction": d_rage,
        "gltf_translation": translation,
        "gltf_rotation": rotation,
        "colour": l.colour,
        "color_linear": color,
        "intensity": l.intensity,
        "range": l.range,
        "cone_inner_deg": l.cone_inner,
        "cone_outer_deg": l.cone_outer,
        "time_flags": l.time_flags,
        "night_only": l.night_only,
    });
    (
        SceneLight {
            name,
            group: "Lights".to_string(),
            kind,
            color,
            intensity: l.intensity,
            range: l.range,
            translation,
            rotation,
            extras,
        },
        manifest_row,
    )
}

fn build_portal_prim(name: &str, corners: &[[f32; 3]]) -> Option<TriPrim> {
    if corners.len() < 3 || !corners.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let e1 = [corners[1][0] - corners[0][0], corners[1][1] - corners[0][1], corners[1][2] - corners[0][2]];
    let e2 = [corners[2][0] - corners[0][0], corners[2][1] - corners[0][1], corners[2][2] - corners[0][2]];
    let nx = e1[1] * e2[2] - e1[2] * e2[1];
    let ny = e1[2] * e2[0] - e1[0] * e2[2];
    let nz = e1[0] * e2[1] - e1[1] * e2[0];
    let nlen = (nx * nx + ny * ny + nz * nz).sqrt();
    if nlen < 1e-6 {
        return None;
    }
    let n = [nx / nlen, ny / nlen, nz / nlen];
    let mut indices = Vec::with_capacity((corners.len() - 2) * 3);
    for i in 1..corners.len() - 1 {
        indices.extend_from_slice(&[0u32, i as u32, (i + 1) as u32]);
    }
    Some(TriPrim {
        name: name.to_string(),
        positions: corners.to_vec(),
        normals: Some(vec![n; corners.len()]),
        tangents: None,
        uvs: Vec::new(),
        colors: None,
        colors1: None,
        regions: None,
        tint: None,
        indices,
        material: Some(0),
        joints: None,
        weights: None,
        joints1: None,
        weights1: None,
        morphs: Vec::new(),
    })
}

fn build_obb_prim(name: &str, min_ext: [f32; 3], max_ext: [f32; 3], rot: [f32; 4]) -> Option<TriPrim> {
    if !min_ext.iter().chain(max_ext.iter()).all(|v| v.is_finite()) {
        return None;
    }
    let lo = [min_ext[0].min(max_ext[0]), min_ext[1].min(max_ext[1]), min_ext[2].min(max_ext[2])];
    let hi = [min_ext[0].max(max_ext[0]), min_ext[1].max(max_ext[1]), min_ext[2].max(max_ext[2])];
    if (hi[0] - lo[0]) < 1e-4 && (hi[1] - lo[1]) < 1e-4 && (hi[2] - lo[2]) < 1e-4 {
        return None;
    }
    let center = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let half = [(hi[0] - lo[0]) * 0.5, (hi[1] - lo[1]) * 0.5, (hi[2] - lo[2]) * 0.5];
    let corners: [[f32; 3]; 8] = [
        [-half[0], -half[1], -half[2]],
        [half[0], -half[1], -half[2]],
        [half[0], half[1], -half[2]],
        [-half[0], half[1], -half[2]],
        [-half[0], -half[1], half[2]],
        [half[0], -half[1], half[2]],
        [half[0], half[1], half[2]],
        [-half[0], half[1], half[2]],
    ];
    let qlen = (rot[0] * rot[0] + rot[1] * rot[1] + rot[2] * rot[2] + rot[3] * rot[3]).sqrt();
    let q = if qlen.is_finite() && qlen > 1e-6 {
        [rot[0] / qlen, rot[1] / qlen, rot[2] / qlen, rot[3] / qlen]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let pts: Vec<[f32; 3]> = corners
        .iter()
        .map(|&c| {
            let r = lights::rotate(q, c);
            [center[0] + r[0], center[1] + r[1], center[2] + r[2]]
        })
        .collect();
    let faces: [[usize; 4]; 6] = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
    ];
    let mut positions = Vec::with_capacity(24);
    let mut normals = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for f in faces {
        let base = positions.len() as u32;
        let a = pts[f[0]];
        let b = pts[f[1]];
        let c = pts[f[2]];
        let d = pts[f[3]];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        let nz = e1[0] * e2[1] - e1[1] * e2[0];
        let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
        let n = [nx / nl, ny / nl, nz / nl];
        positions.extend_from_slice(&[a, b, c, d]);
        normals.extend_from_slice(&[n; 4]);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Some(TriPrim {
        name: name.to_string(),
        positions,
        normals: Some(normals),
        tangents: None,
        uvs: Vec::new(),
        colors: None,
        colors1: None,
        regions: None,
        tint: None,
        indices,
        material: Some(0),
        joints: None,
        weights: None,
        joints1: None,
        weights1: None,
        morphs: Vec::new(),
    })
}

fn bbox_iou(a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]) -> f32 {
    let vol = |bb: &[[f32; 3]; 2]| (0..3).map(|k| (bb[1][k] - bb[0][k]).max(0.0)).product::<f32>();
    let inter: f32 = (0..3)
        .map(|k| (a[1][k].min(b[1][k]) - a[0][k].max(b[0][k])).max(0.0))
        .product();
    let u = vol(a) + vol(b) - inter;
    if u > 1e-6 { inter / u } else { 0.0 }
}

fn bbox_close(a: &[[f32; 3]; 2], b: &[[f32; 3]; 2], tol: f32) -> bool {
    (0..2).all(|i| (0..3).all(|k| (a[i][k] - b[i][k]).abs() < tol))
}

fn resolve_interior_collision_id(
    archive: &ArchiveInfo,
    ix: &ArchiveIndex,
    dirs: &[PathBuf],
    arch_hash: &str,
    mlo_bbox: &[[f32; 3]; 2],
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(id) = explicit {
        return Some(id.to_string());
    }
    let stem = archive.id.trim_end_matches(".rpf");
    // 1. Check pre-exported interiors.jsonl (`collision_linked.id` or `collision[0]`).
    let arch_needle = format!("\"archetype\":\"{}\"", arch_hash.to_ascii_lowercase());
    for d in dirs {
        if let Ok(f) = File::open(d.join("placements").join(stem).join("interiors.jsonl")) {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                if !line.contains(&arch_needle) {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(cid) = v["collision_linked"]["id"].as_str() {
                    return Some(cid.to_string());
                }
                if let Some(cid) = v["collision"].as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) {
                    return Some(cid.to_string());
                }
            }
        }
    }
    // 2. Check pre-exported collision/index.jsonl by streaming bbox match / IoU.
    for d in dirs {
        if let Ok(f) = File::open(d.join("collision").join(stem).join("index.jsonl")) {
            let mut best: Option<(f32, String)> = None;
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let (Some(id), Ok(bb)) = (v["id"].as_str(), serde_json::from_value::<[[f32; 3]; 2]>(v["bbox"].clone())) else {
                    continue;
                };
                if bbox_close(&bb, mlo_bbox, 0.25) {
                    return Some(id.to_string());
                }
                let sc = bbox_iou(&bb, mlo_bbox);
                if sc > 0.35 && best.as_ref().is_none_or(|b| sc > b.0) {
                    best = Some((sc, id.to_string()));
                }
            }
            if let Some((_, id)) = best {
                return Some(id);
            }
        }
    }
    // 3. Direct parallel fallback scan of untyped unnamed RageObj bounds headers.
    let unnamed: Vec<&Entry> = ix
        .entries
        .iter()
        .filter(|e| e.kind == Kind::RageObj && e.name.is_none() && e.rtype.is_none())
        .collect();
    let best = unnamed
        .par_iter()
        .filter_map(|e| {
            let r = Resource::load_sys(&archive.path, e).ok()?;
            if r.sys.len() < 0x70 {
                return None;
            }
            let ty = r.sys[0x10];
            if ty != 5 && ty != 6 {
                return None;
            }
            let bb = [
                [r.f32(0x30), r.f32(0x34), r.f32(0x38)],
                [r.f32(0x20), r.f32(0x24), r.f32(0x28)],
            ];
            if bbox_close(&bb, mlo_bbox, 0.25) {
                return Some((2.0f32, e.id.clone()));
            }
            let sc = bbox_iou(&bb, mlo_bbox);
            (sc > 0.45).then(|| (sc, e.id.clone()))
        })
        .reduce_with(|a, b| if a.0 >= b.0 { a } else { b });
    best.map(|(_, id)| id)
}

fn build_collision_asset(coll_id: &str, coll: &bounds::Collision) -> (SceneAsset, usize) {
    let mut prims = Vec::new();
    let mut total_tris = 0usize;
    for (&mat_id, (positions, indices)) in &coll.by_mat {
        if positions.is_empty() || indices.len() < 3 {
            continue;
        }
        // Compute flat face normals for clean shading in 3D viewers.
        let mut flat_pos = Vec::with_capacity(indices.len());
        let mut flat_nrm = Vec::with_capacity(indices.len());
        let mut flat_idx = Vec::with_capacity(indices.len());
        for tri in indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                continue;
            }
            let (a, b, c) = (positions[i0], positions[i1], positions[i2]);
            let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let nx = e1[1] * e2[2] - e1[2] * e2[1];
            let ny = e1[2] * e2[0] - e1[0] * e2[2];
            let nz = e1[0] * e2[1] - e1[1] * e2[0];
            let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
            let n = [nx / nl, ny / nl, nz / nl];
            let base = flat_pos.len() as u32;
            flat_pos.extend_from_slice(&[a, b, c]);
            flat_nrm.extend_from_slice(&[n; 3]);
            flat_idx.extend_from_slice(&[base, base + 1, base + 2]);
            total_tris += 1;
        }
        if !flat_idx.is_empty() {
            prims.push(TriPrim {
                name: format!("coll_mat_{mat_id:04x}"),
                positions: flat_pos,
                normals: Some(flat_nrm),
                tangents: None,
                uvs: Vec::new(),
                colors: None,
                colors1: None,
                regions: None,
                tint: None,
                indices: flat_idx,
                material: Some(0),
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: Vec::new(),
            });
        }
    }
    let mat = Material {
        name: "interior_collision".into(),
        base_color_uri: None,
        normal_uri: None,
        gltf: json!({
            "alphaMode": "BLEND",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.95, 0.55, 0.15, 0.30],
                "metallicFactor": 0.0,
                "roughnessFactor": 0.85,
            }
        }),
        extras: json!({"layer": "collision", "source": coll_id}),
    };
    (
        SceneAsset {
            name: format!("collision_{coll_id}"),
            groups: vec![NodeGroup { name: "collision".into(), prims }],
            materials: vec![mat],
        },
        total_tris,
    )
}

/// Export an assembled MLO interior (shell + room props in place) as a single
/// instanced `.glb` (plus optional `.obj`/`.mtl` and `scene.json`).
pub fn export_interior(
    ws: &Workspace,
    archive: &ArchiveInfo,
    ix: &ArchiveIndex,
    query: &str,
    opts: &InteriorExportOptions,
) -> Result<InteriorExportResult> {
    crate::names::set_work_dir(&ws.work);
    let model_names = export::model_names(ws);

    let out_dirs = candidate_out_dirs(Some(&opts.out), ws);

    // 1. Resolve target interior file + MLO archetype + world instances.
    let (target_entry, target_arch_hash, world_instances): (&Entry, Option<u32>, Vec<WorldInstanceInfo>) =
        if let Some(direct) = find_direct_entry(&ix.entries, query) {
            let r = Resource::load_sys(&archive.path, direct)?;
            let m = Meta::parse(&r).ok_or_else(|| anyhow!("{} is not a valid 0x7a meta resource", direct.id))?;
            let mlos = meta7a::mlos(&m);
            let mlo = mlos
                .first()
                .ok_or_else(|| anyhow!("{} contains no MLO interior archetype (CMloArchetypeDef)", direct.id))?;
            let wins = if opts.world {
                let pre = load_world_instances_jsonl(&out_dirs, &archive.id);
                if let Some(v) = pre.get(&hex8(mlo.name)).filter(|v| !v.is_empty()) {
                    v.clone()
                } else {
                    find_world_instances_for_arch(archive, &ix.entries, mlo.name, mlo.bbox)
                }
            } else {
                Vec::new()
            };
            (direct, Some(mlo.name), wins)
        } else {
            let entries_ref: Vec<&Entry> = ix.entries.iter().collect();
            let catalog = scan_catalog(ws, archive, &entries_ref, &model_names, Some(&opts.out));
            // Exact archetype hash / exact display_name / exact archetype_name / exact shell_name first.
            let qtrim = query.trim();
            let exact: Vec<&InteriorCatalogEntry> = catalog
                .iter()
                .filter(|c| {
                    c.archetype_hash.eq_ignore_ascii_case(qtrim)
                        || c.display_name.eq_ignore_ascii_case(qtrim)
                        || c.archetype_name.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(qtrim))
                        || c.shell_name.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(qtrim))
                })
                .collect();
            let matches = if !exact.is_empty() {
                exact
            } else {
                filter_catalog(&catalog, Some(qtrim))
            };
            match matches.len() {
                0 => bail!(
                    "no MLO interior matching {:?} in {} (run `sixng interior-export --list` to browse interiors)",
                    query,
                    archive.id
                ),
                1 => {
                    let hit = matches[0];
                    let entry = ix
                        .entries
                        .iter()
                        .find(|e| e.id == hit.file_id)
                        .ok_or_else(|| anyhow!("interior entry {} missing from archive index", hit.file_id))?;
                    let arch = u32::from_str_radix(&hit.archetype_hash, 16).ok();
                    (entry, arch, hit.world_instances.clone())
                }
                n => {
                    let mut preview = String::new();
                    for c in matches.iter().take(12) {
                        preview.push_str(&format!(
                            "\n  {}  {}  (arch {}, {} entities, {} rooms)",
                            c.file_id, c.display_name, c.archetype_hash, c.entity_count, c.room_count
                        ));
                    }
                    if n > 12 {
                        preview.push_str(&format!("\n  ... and {} more", n - 12));
                    }
                    bail!(
                        "query {:?} matched {} interiors; pass an exact file id (e.g. `levels.rpf@<hex>`) or narrow the query:{preview}",
                        query,
                        n
                    );
                }
            }
        };

    // 2. Parse the target interior file's entities, rooms, portals, and entity sets.
    let r = Resource::load_sys(&archive.path, target_entry)?;
    let meta = Meta::parse(&r).ok_or_else(|| anyhow!("failed to parse meta {}", target_entry.id))?;
    let mf = meta7a::map_file(&r, &model_names)
        .ok_or_else(|| anyhow!("{} has no entity list", target_entry.id))?;
    let mlos = meta7a::mlos(&meta);
    let mlo = target_arch_hash
        .and_then(|h| mlos.iter().find(|x| x.name == h))
        .or_else(|| mlos.first())
        .ok_or_else(|| anyhow!("{} contains no MLO interior archetype", target_entry.id))?;

    let catalog_info = catalog_entry_from_meta(&target_entry.id, &meta, mlo, &model_names, world_instances);

    // Map entity index -> room index & entity_set index.
    let mut ent_room: HashMap<usize, usize> = HashMap::new();
    for (ri, rm) in mlo.room_defs.iter().enumerate() {
        for &ei in &rm.entities {
            ent_room.entry(ei).or_insert(ri);
        }
    }
    let mut ent_set: HashMap<usize, usize> = HashMap::new();
    for (si, es) in mlo.entity_sets.iter().enumerate() {
        for &ei in &es.entities {
            ent_set.insert(ei, si);
        }
    }

    // Decide which entity indices belong to this MLO archetype.
    let mlo_entity_set: HashSet<usize> = if mlo.entities.is_empty() && mlo.set_entities.is_empty() {
        (0..mf.entities.len()).collect()
    } else {
        mlo.entities
            .iter()
            .chain(mlo.set_entities.iter())
            .copied()
            .collect()
    };

    let room_filters: Vec<String> = opts.rooms.iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    let set_filters: Vec<String> = opts.entity_sets.iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();

    struct KeptEntity<'a> {
        index: usize,
        entity: &'a Entity,
        group: String,
        room: Option<String>,
        entity_set: Option<String>,
    }

    let mut kept: Vec<KeptEntity<'_>> = Vec::new();
    let mut skipped_proxies: BTreeMap<String, usize> = BTreeMap::new();
    let mut skipped_entity_sets: BTreeMap<String, usize> = BTreeMap::new();
    let mut skipped_by_room_filter = 0usize;
    let mut unresolved_models = 0usize;

    for (idx, ent) in mf.entities.iter().enumerate() {
        if !mlo_entity_set.contains(&idx) {
            continue;
        }
        // Entity-set filter.
        let set_info = ent_set.get(&idx).map(|&si| {
            let es = &mlo.entity_sets[si];
            let name = lookup_field(es.name).unwrap_or_else(|| hex8(es.name));
            (si, es.name, name)
        });
        if let Some((_, hash, ref name)) = set_info {
            let allow = opts.all_entity_sets
                || set_filters.iter().any(|f| {
                    name.to_ascii_lowercase().contains(f) || hex8(hash).eq_ignore_ascii_case(f)
                });
            if !allow {
                *skipped_entity_sets.entry(name.clone()).or_default() += 1;
                continue;
            }
        }

        // Room info + optional room filter.
        let room_info = ent_room.get(&idx).map(|&ri| {
            let rm = &mlo.room_defs[ri];
            let name = lookup_field(rm.name).unwrap_or_else(|| format!("room_{ri:02}_{:08x}", rm.name));
            (ri, rm.name, name)
        });
        if !room_filters.is_empty() {
            let matches_room = match &room_info {
                Some((ri, hash, name)) => room_filters.iter().any(|f| {
                    name.to_ascii_lowercase().contains(f)
                        || hex8(*hash).eq_ignore_ascii_case(f)
                        || ri.to_string() == *f
                }),
                None => room_filters.iter().any(|f| f == "unassigned"),
            };
            if !matches_room {
                skipped_by_room_filter += 1;
                continue;
            }
        }

        // Proxy / unresolved filter.
        if ent.model_id.is_none() {
            unresolved_models += 1;
            if !opts.include_proxies {
                *skipped_proxies.entry("unresolved".to_string()).or_default() += 1;
            }
            continue;
        }
        if !opts.include_proxies && ent.render == Some(false) {
            let reason = ent.render_reason.unwrap_or("proxy").to_string();
            *skipped_proxies.entry(reason).or_default() += 1;
            continue;
        }

        let group = if let Some((_, hash, _)) = set_info {
            entity_set_label(hash)
        } else if let Some((ri, hash, _)) = room_info {
            room_label(ri, hash)
        } else {
            "Room_unassigned".to_string()
        };

        kept.push(KeptEntity {
            index: idx,
            entity: ent,
            group,
            room: room_info.map(|(_, _, n)| n),
            entity_set: set_info.map(|(_, _, n)| n),
        });
    }

    // 3. Prepare output directory & load every referenced archive index once.
    let slug = sanitize_slug(&format!("{}_{:x}", catalog_info.display_name, target_entry.off));
    let scene_dir = opts.out.join("interiors").join(&slug);
    fs::create_dir_all(&scene_dir)?;
    if !opts.no_textures {
        fs::create_dir_all(scene_dir.join("textures"))?;
    }

    let mut unique_model_ids: Vec<String> = Vec::new();
    let mut seen_models: HashSet<String> = HashSet::new();
    for k in &kept {
        if let Some(mid) = &k.entity.model_id {
            if seen_models.insert(mid.clone()) {
                unique_model_ids.push(mid.clone());
            }
        }
    }

    // Group required archives (usually just `levels.rpf`, plus any cross-archive props).
    struct LoadedArchive {
        info: ArchiveInfo,
        index: ArchiveIndex,
        resolver: ModelResolver,
    }
    let mut needed_archives: HashSet<String> = HashSet::new();
    for mid in &unique_model_ids {
        if let Some((aname, _)) = mid.split_once('@') {
            needed_archives.insert(aname.to_string());
        }
    }
    let mut archives_map: HashMap<String, LoadedArchive> = HashMap::new();
    for aname in needed_archives {
        if aname.eq_ignore_ascii_case(&archive.id) {
            let resolver = ModelResolver::new(&ix.entries);
            archives_map.insert(
                aname,
                LoadedArchive { info: archive.clone(), index: ix.clone(), resolver },
            );
        } else if let Ok(ai) = ws.resolve(&aname) {
            if let Ok(aix) = ws.load_index(&ai) {
                let resolver = ModelResolver::new(&aix.entries);
                archives_map.insert(aname, LoadedArchive { info: ai, index: aix, resolver });
            }
        }
    }

    // 4. Decode each unique drawable once in parallel, reusing `export::build_drawable`.
    let eo = ExportOptions {
        out: opts.out.clone(),
        png: !opts.no_textures,
        dds: false,
        raw: false,
        force: false,
        skip_embedded_textures: opts.no_textures,
        lod: opts.lod.clone(),
        obj: false,
        body_shape: Vec::new(),
        head_skin: 0,
        animal_coat: 0,
        paint: None,
        tex_remap: HashMap::new(),
        ped_tints: HashMap::new(),
        part_skins: HashMap::new(),
        part_decorations: HashMap::new(),
        skin_tone: 0,
        part_colours: HashMap::new(),
        part_presets: HashMap::new(),
        part_flat_colours: HashMap::new(),
        part_hidden: HashMap::new(),
        part_layers: HashMap::new(),
    };

    struct DecodedModel {
        model_id: String,
        name: String,
        base_groups: Vec<NodeGroup>,
        built: export::BuiltDrawable,
    }

    let decoded_results: Vec<Option<DecodedModel>> = unique_model_ids
        .par_iter()
        .map(|mid| {
            let (aname, _) = mid.split_once('@')?;
            let la = archives_map.get(aname)?;
            let (base_entry, member) = la.resolver.resolve(&la.index.entries, mid).ok()?;
            let entry_owned = match member {
                Some(mname) => export::member_entry(base_entry, mname).ok()?,
                None => base_entry.clone(),
            };
            let res = Resource::load(&la.info.path, &entry_owned).ok()?;
            let mut info = crate::drawable::describe(&res);
            if let Ok(pix) = crate::shaderfx::ParamIndex::get(&export::game_root(&la.info)) {
                for s in &mut info.shaders {
                    for c in &mut s.constants {
                        c.ty = pix.kind(&s.name_hash, &c.hash).map(|k| crate::shaderfx::member_type(k).to_string());
                    }
                }
            }
            if let Some(mname) = member {
                crate::drawable::select_member(&res, &mut info, mname).ok()?;
            }
            let mut dummy_item = ExportedItem {
                id: entry_owned.id.clone(),
                archive: la.info.id.clone(),
                kind: entry_owned.kind.name(),
                rtype: entry_owned.rtype.clone(),
                name: entry_owned.name.clone(),
                status: "ok".into(),
                files: vec![],
                error: None,
                warnings: vec![],
            };
            let built = export::build_drawable(&la.info, &entry_owned, &res, &info, &scene_dir, member.is_some(), &eo, &mut dummy_item);
            let base_groups = pick_lod_groups(&built, &opts.lod);
            if base_groups.iter().all(|g| g.prims.is_empty()) {
                return None;
            }
            let name = entry_owned
                .name
                .clone()
                .unwrap_or_else(|| export::export_base_name(&entry_owned));
            Some(DecodedModel {
                model_id: mid.clone(),
                name,
                base_groups,
                built,
            })
        })
        .collect();

    let mut decoded_by_id: HashMap<String, DecodedModel> = HashMap::new();
    let mut decode_failed_models = 0usize;
    for res in decoded_results {
        match res {
            Some(dm) => {
                decoded_by_id.insert(dm.model_id.clone(), dm);
            }
            None => decode_failed_models += 1,
        }
    }

    // 5. Build reusable SceneAssets (deduplicated by `(model_id, effective_tint_row)`)
    //    and placed SceneInstances.
    let mut assets: Vec<SceneAsset> = Vec::new();
    let mut asset_key_map: HashMap<(String, u32), usize> = HashMap::new();
    let mut instances: Vec<SceneInstance> = Vec::new();
    let mut placed_manifest: Vec<Value> = Vec::new();

    for k in &kept {
        let Some(mid) = k.entity.model_id.as_deref() else { continue };
        let Some(dm) = decoded_by_id.get(mid) else { continue };

        let tint_row = k.entity.tint_row;
        let asset_idx = if let Some(&existing) = asset_key_map.get(&(mid.to_string(), tint_row)) {
            existing
        } else if tint_row > 0 {
            if let Some(re_tinted) = dm.built.re_tint_groups(&dm.base_groups, tint_row) {
                let idx = assets.len();
                assets.push(SceneAsset {
                    name: format!("{}_tint{}", dm.name, tint_row),
                    groups: re_tinted,
                    materials: dm.built.materials.clone(),
                });
                asset_key_map.insert((mid.to_string(), tint_row), idx);
                idx
            } else {
                // Model has no multi-row palette: reuse tint_row 0 asset.
                if let Some(&base_idx) = asset_key_map.get(&(mid.to_string(), 0)) {
                    asset_key_map.insert((mid.to_string(), tint_row), base_idx);
                    base_idx
                } else {
                    let idx = assets.len();
                    assets.push(SceneAsset {
                        name: dm.name.clone(),
                        groups: dm.base_groups.clone(),
                        materials: dm.built.materials.clone(),
                    });
                    asset_key_map.insert((mid.to_string(), 0), idx);
                    asset_key_map.insert((mid.to_string(), tint_row), idx);
                    idx
                }
            }
        } else {
            let idx = assets.len();
            assets.push(SceneAsset {
                name: dm.name.clone(),
                groups: dm.base_groups.clone(),
                materials: dm.built.materials.clone(),
            });
            asset_key_map.insert((mid.to_string(), 0), idx);
            idx
        };

        let sxy = if k.entity.scale_xy.is_finite() && k.entity.scale_xy.abs() > 1e-6 { k.entity.scale_xy } else { 1.0 };
        let sz = if k.entity.scale_z.is_finite() && k.entity.scale_z.abs() > 1e-6 { k.entity.scale_z } else { 1.0 };
        let mut g_scale = k.entity.gltf.scale;
        if !g_scale[0].is_finite() || g_scale[0].abs() <= 1e-6 { g_scale[0] = sxy; }
        if !g_scale[1].is_finite() || g_scale[1].abs() <= 1e-6 { g_scale[1] = sz; }
        if !g_scale[2].is_finite() || g_scale[2].abs() <= 1e-6 { g_scale[2] = sxy; }

        let inst_name = format!("{}_{:04}", dm.name, k.index);
        let extras = json!({
            "entity_index": k.index,
            "model_id": mid,
            "archetype": hex8(k.entity.archetype),
            "guid": k.entity.guid,
            "tint_row": tint_row,
            "room": k.room,
            "entity_set": k.entity_set,
        });
        instances.push(SceneInstance {
            name: inst_name.clone(),
            asset: asset_idx,
            group: k.group.clone(),
            translation: k.entity.gltf.translation,
            rotation: k.entity.gltf.rotation,
            scale: g_scale,
            extras: extras.clone(),
        });
        placed_manifest.push(json!({
            "index": k.index,
            "node": inst_name,
            "model": dm.name,
            "model_id": mid,
            "archetype": hex8(k.entity.archetype),
            "group": k.group,
            "room": k.room,
            "entity_set": k.entity_set,
            "tint_row": tint_row,
            "position": k.entity.position,
            "rotation_world": k.entity.rotation_world,
            "scale_xy": sxy,
            "scale_z": sz,
            "gltf": k.entity.gltf,
        }));
    }

    if instances.is_empty() {
        bail!(
            "interior {} ({}) produced 0 renderable instances after filters (rooms={:?}, entity_sets={:?}, unresolved={}, decode_failed={})",
            target_entry.id,
            catalog_info.display_name,
            opts.rooms,
            opts.entity_sets,
            unresolved_models,
            decode_failed_models
        );
    }

    let entity_instance_count = instances.len();
    let entity_mesh_variants = assets.len();

    // Compute total instanced entity triangle & vertex counts before optional overlay layers.
    let mut total_tris = 0usize;
    let mut total_verts = 0usize;
    let asset_stats: Vec<(usize, usize)> = assets
        .iter()
        .map(|a| {
            let tris: usize = a.groups.iter().flat_map(|g| &g.prims).map(|p| p.indices.len() / 3).sum();
            let verts: usize = a.groups.iter().flat_map(|g| &g.prims).map(|p| p.positions.len()).sum();
            (tris, verts)
        })
        .collect();
    for inst in &instances {
        let (t, v) = asset_stats[inst.asset];
        total_tris += t;
        total_verts += v;
    }

    // 5b. Interior punctual lights (`KHR_lights_punctual`): entity-owned light
    //     extensions in this interior file + archetype-owned sets from this file
    //     and `<out>/lights/<archive>/sets.jsonl` when available.
    let mut scene_lights: Vec<SceneLight> = Vec::new();
    let mut lights_manifest: Vec<Value> = Vec::new();
    if opts.include_lights {
        let local_sets: Vec<LightSet> = lights::light_sets(&r);
        let mut by_entity_idx: HashMap<usize, Vec<&Light>> = HashMap::new();
        let wanted_arches: HashSet<u32> = kept.iter().map(|k| k.entity.archetype).collect();
        let mut by_arch: HashMap<u32, Vec<Light>> = load_archetype_light_sets_jsonl(&out_dirs, &archive.id, &wanted_arches);
        for ls in &local_sets {
            if ls.owner == "entity" {
                if let Some(ei) = ls.entity_index {
                    by_entity_idx.entry(ei).or_default().extend(ls.lights.iter());
                }
            } else if ls.owner == "archetype" {
                by_arch.entry(ls.archetype).or_insert_with(|| ls.lights.clone());
            }
        }
        let kept_set: HashSet<usize> = kept.iter().map(|k| k.index).collect();
        for (ei, ent) in mf.entities.iter().enumerate() {
            // Attach entity-owned lights to any entity in this MLO (even if its model was a light proxy)
            // while respecting room & entity-set filters when present in `kept`.
            let in_kept = kept_set.contains(&ei);
            let room_name = ent_room.get(&ei).map(|&ri| {
                let rm = &mlo.room_defs[ri];
                lookup_field(rm.name).unwrap_or_else(|| format!("room_{ri:02}_{:08x}", rm.name))
            });
            if let Some(elights) = by_entity_idx.get(&ei) {
                if in_kept || (room_filters.is_empty() && !ent_set.contains_key(&ei)) {
                    for (li, l) in elights.iter().enumerate() {
                        let lname = format!("Light_ent{:04}_{li}", ei);
                        let (sl, mr) = build_scene_light(lname, ei, room_name.as_deref(), ent, l);
                        scene_lights.push(sl);
                        lights_manifest.push(mr);
                    }
                }
            }
            if in_kept {
                if let Some(alights) = by_arch.get(&ent.archetype) {
                    for (li, l) in alights.iter().enumerate() {
                        let lname = format!("Light_arch{:04}_{li}", ei);
                        let (sl, mr) = build_scene_light(lname, ei, room_name.as_deref(), ent, l);
                        scene_lights.push(sl);
                        lights_manifest.push(mr);
                    }
                }
            }
        }
    }

    // 5c. Optional `--portals`: translucent quad meshes under `Portals`.
    let mut portals_exported = 0usize;
    if opts.include_portals && !mlo.portals.is_empty() {
        let portal_mat = Material {
            name: "mlo_portal".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.15, 0.85, 1.0, 0.28],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.4,
                }
            }),
            extras: json!({"layer": "portals"}),
        };
        for (pi, pt) in mlo.portals.iter().enumerate() {
            let pname = format!("Portal_{pi:02}_r{}_to_r{}", pt.room_from, pt.room_to);
            if let Some(prim) = build_portal_prim(&pname, &pt.corners) {
                let aidx = assets.len();
                assets.push(SceneAsset {
                    name: pname.clone(),
                    groups: vec![NodeGroup { name: "portal".into(), prims: vec![prim] }],
                    materials: vec![portal_mat.clone()],
                });
                instances.push(SceneInstance {
                    name: pname,
                    asset: aidx,
                    group: "Portals".to_string(),
                    translation: [0.0, 0.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                    extras: json!({
                        "layer": "portal",
                        "index": pi,
                        "id": format!("{:016x}", pt.id),
                        "room_from": pt.room_from,
                        "room_to": pt.room_to,
                        "flags": pt.flags,
                        "opacity": pt.opacity,
                        "mirror_priority": pt.mirror_priority,
                        "audio_occlusion": (pt.audio_occlusion != 0).then(|| hex8(pt.audio_occlusion)),
                    }),
                });
                portals_exported += 1;
            }
        }
    }

    // 5d. Optional `--probes`: translucent oriented probe boxes (`7bef699e`) under `ReflectionProbes`.
    let mut probes_exported = 0usize;
    if opts.include_probes {
        let probe_mat = Material {
            name: "mlo_reflection_probe".into(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.95, 0.25, 0.90, 0.22],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.5,
                }
            }),
            extras: json!({"layer": "reflection_probes"}),
        };
        for (ri, rm) in mlo.room_defs.iter().enumerate() {
            let rname = lookup_field(rm.name).unwrap_or_else(|| format!("room_{ri:02}_{:08x}", rm.name));
            for (pri, pr) in rm.reflection_probes.iter().enumerate() {
                let pname = format!("Probe_r{ri:02}_{pri:02}_{:016x}", pr.guid);
                if let Some(prim) = build_obb_prim(&pname, pr.min_extents, pr.max_extents, pr.rotation) {
                    let aidx = assets.len();
                    assets.push(SceneAsset {
                        name: pname.clone(),
                        groups: vec![NodeGroup { name: "probe".into(), prims: vec![prim] }],
                        materials: vec![probe_mat.clone()],
                    });
                    instances.push(SceneInstance {
                        name: pname,
                        asset: aidx,
                        group: "ReflectionProbes".to_string(),
                        translation: [0.0, 0.0, 0.0],
                        rotation: [0.0, 0.0, 0.0, 1.0],
                        scale: [1.0, 1.0, 1.0],
                        extras: json!({
                            "layer": "reflection_probe",
                            "room": rname,
                            "guid": format!("{:016x}", pr.guid),
                            "priority": pr.priority,
                            "center_offset": pr.center_offset,
                            "influence_extents": pr.influence_extents,
                        }),
                    });
                    probes_exported += 1;
                }
            }
        }
    }

    // 5e. Optional `--collision`: linked interior physics bounds under `Collision`.
    let mut collision_id_used: Option<String> = None;
    let mut collision_triangles = 0usize;
    if opts.include_collision || opts.collision_id.is_some() {
        if let Some(cid) = resolve_interior_collision_id(
            archive,
            ix,
            &out_dirs,
            &catalog_info.archetype_hash,
            &mlo.bbox,
            opts.collision_id.as_deref(),
        ) {
            if let Some(ce) = ix.entries.iter().find(|e| e.id.eq_ignore_ascii_case(&cid)) {
                if let Ok(cres) = Resource::load_sys(&archive.path, ce) {
                    if let Some(coll) = bounds::decode(&cres) {
                        let (casset, ctris) = build_collision_asset(&ce.id, &coll);
                        if ctris > 0 {
                            let aidx = assets.len();
                            assets.push(casset);
                            instances.push(SceneInstance {
                                name: format!("Collision_{}", ce.id),
                                asset: aidx,
                                group: "Collision".to_string(),
                                translation: [0.0, 0.0, 0.0],
                                rotation: [0.0, 0.0, 0.0, 1.0],
                                scale: [1.0, 1.0, 1.0],
                                extras: json!({
                                    "layer": "collision",
                                    "source_id": ce.id,
                                    "triangles": ctris,
                                    "bbox": coll.bbox,
                                }),
                            });
                            collision_id_used = Some(ce.id.clone());
                            collision_triangles = ctris;
                        }
                    }
                }
            }
        }
    }

    // 6. Optional `--world` MLO instance transform.
    let world_instances_resolved = if opts.world && catalog_info.world_instances.is_empty() {
        find_world_instances_for_arch(archive, &ix.entries, mlo.name, mlo.bbox)
    } else {
        catalog_info.world_instances.clone()
    };
    let selected_world: Option<WorldInstanceInfo> = if opts.world {
        let w = world_instances_resolved.get(opts.instance).cloned().ok_or_else(|| {
            anyhow!(
                "--world requested instance {} but interior {} ({}) has {} placed world instance(s)",
                opts.instance,
                catalog_info.file_id,
                catalog_info.archetype_hash,
                world_instances_resolved.len()
            )
        })?;
        Some(w)
    } else {
        None
    };

    let root_transform = selected_world.as_ref().map(|w| SceneRootTransform {
        translation: w.gltf.translation,
        rotation: w.gltf.rotation,
        scale: w.gltf.scale,
    });

    let coord_space = if selected_world.is_some() { "world" } else { "interior" };
    let scene_extras = json!({
        "interior_file": catalog_info.file_id,
        "archetype": catalog_info.archetype_hash,
        "display_name": catalog_info.display_name,
        "coordinate_space": coord_space,
        "coordinate_system": "glTF Y-up, right-handed, metres (converted from RAGE Z-up via (x, z, -y))",
        "placed_instances": entity_instance_count,
        "unique_models": decoded_by_id.len(),
        "mesh_variants": entity_mesh_variants,
        "lights": scene_lights.len(),
        "portals": portals_exported,
        "reflection_probes": probes_exported,
        "collision_id": collision_id_used,
    });

    let glb_path = scene_dir.join(format!("{slug}.glb"));
    let glb_bytes = gltf::scene_glb_with_lights(
        &catalog_info.display_name,
        &assets,
        &instances,
        &scene_lights,
        root_transform,
        scene_extras,
    );
    crate::atomic::write(&glb_path, &glb_bytes)?;

    // 7. Optional Wavefront `.obj` + `.mtl` (transformed entity geometry merged per room group).
    let (obj_file, mtl_file) = if opts.obj {
        let mut obj_materials: Vec<Material> = Vec::new();
        let mut asset_mat_base: Vec<usize> = Vec::with_capacity(entity_mesh_variants);
        for a in &assets[..entity_mesh_variants] {
            asset_mat_base.push(obj_materials.len());
            obj_materials.extend(a.materials.iter().cloned());
        }
        let world_xform = selected_world.as_ref().map(|w| (w.position, w.rotation_world));
        let mut group_order: Vec<String> = Vec::new();
        let mut group_prims: HashMap<String, Vec<TriPrim>> = HashMap::new();

        for (inst, k) in instances[..entity_instance_count]
            .iter()
            .zip(kept.iter().filter(|k| k.entity.model_id.as_deref().is_some_and(|m| decoded_by_id.contains_key(m))))
        {
            let asset = &assets[inst.asset];
            let mbase = asset_mat_base[inst.asset];
            if !group_prims.contains_key(&inst.group) {
                group_order.push(inst.group.clone());
            }
            let dst = group_prims.entry(inst.group.clone()).or_default();
            for g in &asset.groups {
                for p in &g.prims {
                    if p.positions.is_empty() || p.indices.is_empty() {
                        continue;
                    }
                    let mut tp = transform_prim_rage(
                        p,
                        k.entity.position,
                        k.entity.rotation_world,
                        k.entity.scale_xy,
                        k.entity.scale_z,
                        world_xform,
                        mbase,
                    );
                    tp.name = format!("{}_{}", inst.name, p.name);
                    dst.push(tp);
                }
            }
        }
        let obj_groups: Vec<NodeGroup> = group_order
            .into_iter()
            .filter_map(|gn| {
                let prims = group_prims.remove(&gn)?;
                (!prims.is_empty()).then_some(NodeGroup { name: gn, prims })
            })
            .collect();
        let obj_path = scene_dir.join(format!("{slug}.obj"));
        let (op, mp) = crate::obj::write_obj_mtl(&obj_path, &catalog_info.display_name, &obj_groups, &obj_materials)?;
        (Some(rel_path(&opts.out, &op)), Some(rel_path(&opts.out, &mp)))
    } else {
        (None, None)
    };

    // 8. Write `scene.json` manifest (with resolved room timecycles, probes, portals & lights).
    let tc_names = tc_modifier_names(ws);
    let manifest_path = scene_dir.join("scene.json");
    let manifest = json!({
        "interior_file": catalog_info.file_id,
        "archetype_hash": catalog_info.archetype_hash,
        "archetype_name": catalog_info.archetype_name,
        "shell_name": catalog_info.shell_name,
        "display_name": catalog_info.display_name,
        "coordinate_space": coord_space,
        "bbox": mlo.bbox,
        "world_instance": selected_world,
        "all_world_instances": world_instances_resolved,
        "rooms": mlo.room_defs.iter().enumerate().map(|(ri, rm)| {
            let mut rj = json!({
                "index": ri,
                "name_hash": hex8(rm.name),
                "name": lookup_field(rm.name),
                "bbox": rm.bbox,
                "blend": rm.blend,
                "flags": rm.flags,
                "portal_count": rm.portal_count,
                "floor_id": rm.floor_id,
                "exterior_visibility_depth": rm.exterior_visibility_depth,
                "entities": rm.entities.len(),
                "reflection_probes": rm.reflection_probes.iter().map(|pr| json!({
                    "guid": format!("{:016x}", pr.guid),
                    "priority": pr.priority,
                    "center_offset": pr.center_offset,
                    "min_extents": pr.min_extents,
                    "max_extents": pr.max_extents,
                    "rotation": pr.rotation,
                    "influence_extents": pr.influence_extents,
                })).collect::<Vec<_>>(),
            });
            if rm.timecycle != 0 {
                rj["timecycle_hash"] = json!(hex8(rm.timecycle));
                if let Some(tn) = tc_names.get(&rm.timecycle) {
                    rj["timecycle"] = json!(tn);
                }
            }
            if rm.secondary_timecycle != 0 {
                rj["secondary_timecycle_hash"] = json!(hex8(rm.secondary_timecycle));
                if let Some(tn) = tc_names.get(&rm.secondary_timecycle) {
                    rj["secondary_timecycle"] = json!(tn);
                }
            }
            rj
        }).collect::<Vec<_>>(),
        "portals": mlo.portals.iter().enumerate().map(|(pi, pt)| json!({
            "index": pi,
            "id": format!("{:016x}", pt.id),
            "room_from": pt.room_from,
            "room_to": pt.room_to,
            "flags": pt.flags,
            "mirror_priority": pt.mirror_priority,
            "opacity": pt.opacity,
            "audio_occlusion": (pt.audio_occlusion != 0).then(|| hex8(pt.audio_occlusion)),
            "corners": pt.corners,
            "entities": pt.entities,
        })).collect::<Vec<_>>(),
        "entity_sets": mlo.entity_sets.iter().map(|es| json!({
            "name_hash": hex8(es.name),
            "name": lookup_field(es.name),
            "entities": es.entities.len(),
            "locations": es.locations,
        })).collect::<Vec<_>>(),
        "collision": collision_id_used.as_ref().map(|cid| json!({
            "id": cid,
            "triangles": collision_triangles,
        })),
        "lights": lights_manifest,
        "stats": {
            "total_entities": mlo_entity_set.len(),
            "placed_instances": entity_instance_count,
            "unique_models": decoded_by_id.len(),
            "mesh_variants": entity_mesh_variants,
            "triangles": total_tris,
            "vertices": total_verts,
            "lights_exported": scene_lights.len(),
            "portals_exported": portals_exported,
            "probes_exported": probes_exported,
            "collision_triangles": collision_triangles,
            "skipped_proxies": skipped_proxies,
            "skipped_entity_sets": skipped_entity_sets,
            "skipped_by_room_filter": skipped_by_room_filter,
            "unresolved_models": unresolved_models,
            "decode_failed_models": decode_failed_models,
        },
        "files": {
            "glb": rel_path(&opts.out, &glb_path),
            "obj": obj_file,
            "mtl": mtl_file,
        },
        "entities": placed_manifest,
    });
    crate::atomic::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;

    Ok(InteriorExportResult {
        file_id: catalog_info.file_id,
        archetype_hash: catalog_info.archetype_hash,
        display_name: catalog_info.display_name,
        slug,
        coordinate_space: coord_space.to_string(),
        world_instance: selected_world,
        total_entities: mlo_entity_set.len(),
        placed_instances: entity_instance_count,
        unique_models: decoded_by_id.len(),
        mesh_variants: entity_mesh_variants,
        triangles: total_tris,
        vertices: total_verts,
        lights_exported: scene_lights.len(),
        portals_exported,
        probes_exported,
        collision_id: collision_id_used,
        collision_triangles,
        skipped_proxies,
        skipped_entity_sets,
        skipped_by_room_filter,
        unresolved_models,
        decode_failed_models,
        rooms: catalog_info.rooms,
        available_entity_sets: catalog_info.entity_sets,
        glb_file: rel_path(&opts.out, &glb_path),
        obj_file,
        mtl_file,
        manifest_file: rel_path(&opts.out, &manifest_path),
    })
}

fn rel_path(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gltf::{Material, NodeGroup, SceneAsset, SceneInstance, SceneRootTransform, TriPrim};

    fn unit_tri(mat: Option<usize>) -> TriPrim {
        TriPrim {
            name: "tri".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
            tangents: None,
            uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]],
            colors: None,
            colors1: None,
            regions: None,
            tint: None,
            indices: vec![0, 1, 2],
            material: mat,
            joints: None,
            weights: None,
            joints1: None,
            weights1: None,
            morphs: Vec::new(),
        }
    }

    fn parse_glb_json(bytes: &[u8]) -> Value {
        assert_eq!(&bytes[0..4], b"glTF");
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert_eq!(version, 2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        assert_eq!(&bytes[16..20], b"JSON");
        serde_json::from_slice(&bytes[20..20 + json_len]).unwrap()
    }

    #[test]
    fn scene_glb_instances_shared_meshes_and_dedups_textures() {
        let shared_mat = Material {
            name: "wood".into(),
            base_color_uri: Some("../../textures/ttpf/deadbeef.png".into()),
            normal_uri: Some("../../textures/ttpf/cafebabe.png".into()),
            gltf: json!({"pbrMetallicRoughness": {"roughnessFactor": 0.6}}),
            extras: json!({}),
        };
        let assets = vec![
            SceneAsset {
                name: "shell".into(),
                groups: vec![NodeGroup { name: "g0".into(), prims: vec![unit_tri(Some(0))] }],
                materials: vec![shared_mat.clone()],
            },
            SceneAsset {
                name: "chair".into(),
                groups: vec![NodeGroup { name: "g0".into(), prims: vec![unit_tri(Some(0))] }],
                materials: vec![shared_mat],
            },
        ];
        let instances = vec![
            SceneInstance {
                name: "shell_0000".into(),
                asset: 0,
                group: "Room_main".into(),
                translation: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                extras: json!({"entity_index": 0}),
            },
            SceneInstance {
                name: "chair_0001".into(),
                asset: 1,
                group: "Room_main".into(),
                translation: [2.0, 0.0, -3.0],
                rotation: [0.0, 0.70710677, 0.0, 0.70710677],
                scale: [1.0, 1.0, 1.0],
                extras: json!({"entity_index": 1}),
            },
            SceneInstance {
                name: "chair_0002".into(),
                asset: 1,
                group: "EntitySet_vip".into(),
                translation: [4.0, 0.0, -1.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                extras: json!({"entity_index": 2}),
            },
        ];
        let rt = SceneRootTransform {
            translation: [100.0, 10.0, -200.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        };
        let glb = gltf::scene_glb("test_interior", &assets, &instances, Some(rt), json!({"test": true}));
        let doc = parse_glb_json(&glb);

        // 2 unique meshes instanced across 3 placement nodes.
        assert_eq!(doc["meshes"].as_array().unwrap().len(), 2);
        // 3 instance nodes + 2 group nodes (Room_main, EntitySet_vip) + 1 root node = 6.
        assert_eq!(doc["nodes"].as_array().unwrap().len(), 6);
        // Shared URIs deduplicated to 2 images (deadbeef + cafebabe), not 4.
        assert_eq!(doc["images"].as_array().unwrap().len(), 2);
        assert_eq!(doc["textures"].as_array().unwrap().len(), 2);
        // Both chair instances point to mesh 1.
        assert_eq!(doc["nodes"][1]["mesh"], json!(1));
        assert_eq!(doc["nodes"][2]["mesh"], json!(1));
        // Root node carries world transform.
        let root_idx = doc["scenes"][0]["nodes"][0].as_u64().unwrap() as usize;
        assert_eq!(doc["nodes"][root_idx]["translation"], json!([100.0, 10.0, -200.0]));
    }

    #[test]
    fn transform_prim_rage_applies_scale_rotation_translation_and_world() {
        let p = unit_tri(Some(0));
        // 90 deg CCW around Z in RAGE Z-up: q = (0, 0, sin(45), cos(45))
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let qz90 = [0.0, 0.0, s, s];
        let out = transform_prim_rage(&p, [10.0, 20.0, 30.0], qz90, 2.0, 3.0, Some(([100.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])), 5);
        // Vertex 1 was (1, 0, 0) -> scaled (2, 0, 0) -> rotZ90 (0, 2, 0) -> +pos (10, 22, 30) -> +world (110, 22, 30).
        let v1 = out.positions[1];
        assert!((v1[0] - 110.0).abs() < 1e-4);
        assert!((v1[1] - 22.0).abs() < 1e-4);
        assert!((v1[2] - 30.0).abs() < 1e-4);
        // Normal stayed +Z.
        let n0 = out.normals.as_ref().unwrap()[0];
        assert!((n0[2] - 1.0).abs() < 1e-4);
        assert_eq!(out.material, Some(5));
    }

    #[test]
    fn scene_glb_with_lights_emits_valid_khr_lights_punctual() {
        let assets = vec![SceneAsset {
            name: "room".into(),
            groups: vec![NodeGroup { name: "g0".into(), prims: vec![unit_tri(None)] }],
            materials: vec![],
        }];
        let instances = vec![SceneInstance {
            name: "room_0000".into(),
            asset: 0,
            group: "Room_main".into(),
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            extras: json!({}),
        }];
        let lights = vec![
            SceneLight {
                name: "Light_point".into(),
                group: "Lights".into(),
                kind: SceneLightKind::Point,
                color: [1.0, 0.8, 0.5],
                intensity: 42.0,
                range: 12.0,
                translation: [1.0, 2.5, -3.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                extras: json!({"room": "main"}),
            },
            SceneLight {
                name: "Light_spot".into(),
                group: "Lights".into(),
                kind: SceneLightKind::Spot {
                    inner_cone_rad: 0.3,
                    outer_cone_rad: 0.7,
                },
                color: [0.6, 0.9, 1.0],
                intensity: 80.0,
                range: 15.0,
                translation: [0.0, 3.0, 0.0],
                rotation: gltf::neg_z_to_dir_quat([0.0, -1.0, 0.0]),
                extras: json!({"room": "main"}),
            },
        ];
        let glb = gltf::scene_glb_with_lights("lit_interior", &assets, &instances, &lights, None, json!({}));
        let doc = parse_glb_json(&glb);

        assert!(doc["extensionsUsed"].as_array().unwrap().iter().any(|v| v == "KHR_lights_punctual"));
        let ldefs = doc["extensions"]["KHR_lights_punctual"]["lights"].as_array().unwrap();
        assert_eq!(ldefs.len(), 2);
        assert_eq!(ldefs[0]["type"], "point");
        assert_eq!(ldefs[1]["type"], "spot");
        assert!(ldefs[1]["spot"]["innerConeAngle"].as_f64().unwrap() < ldefs[1]["spot"]["outerConeAngle"].as_f64().unwrap());
        // Verify spotlight node quaternion rotates [0, 0, -1] to [0, -1, 0].
        let q: [f32; 4] = serde_json::from_value(doc["nodes"][2]["rotation"].clone()).unwrap();
        let dir = lights::rotate(q, [0.0, 0.0, -1.0]);
        assert!(dir[0].abs() < 1e-4 && (dir[1] + 1.0).abs() < 1e-4 && dir[2].abs() < 1e-4);
    }

    #[test]
    fn portal_and_probe_helpers_build_valid_geometry() {
        let p = build_portal_prim(
            "portal0",
            &[[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 0.0, 3.0], [0.0, 0.0, 3.0]],
        )
        .expect("portal quad");
        assert_eq!(p.positions.len(), 4);
        assert_eq!(p.indices.len(), 6);

        let b = build_obb_prim("probe0", [-1.0, -2.0, -0.5], [1.0, 2.0, 2.5], [0.0, 0.0, 0.0, 1.0])
            .expect("probe box");
        assert_eq!(b.positions.len(), 24);
        assert_eq!(b.indices.len(), 36);
    }
}
