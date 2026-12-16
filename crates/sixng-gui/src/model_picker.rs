//! Model picker for the model viewer: every drawable / fragment in the
//! indexed archives, grouped by category, searchable, with recents and
//! favourites. Click (or ↑/↓) loads a model.

use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sixng_core::export::Workspace;
use sixng_core::scan::ArchiveIndex;

/// Archives with models (drawables `dr`, fragments `ft`).
/// `data` holds the weapons and their parts.
const ARCHIVES: &[&str] = &["levels", "packs", "data"];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cat {
    All,
    Vehicles,
    VehicleParts,
    Wheels,
    Weapons,
    WeaponParts,
    People,
    Animals,
    Props,
    Vegetation,
    Interiors,
    Buildings,
    Unnamed,
}

pub const CATS: &[(Cat, &str)] = &[
    (Cat::All, "All"),
    (Cat::Vehicles, "Vehicles"),
    (Cat::VehicleParts, "Vehicle parts"),
    (Cat::Wheels, "Wheels"),
    (Cat::Weapons, "Weapons"),
    (Cat::WeaponParts, "Weapon parts"),
    (Cat::People, "People"),
    (Cat::Animals, "Animals"),
    (Cat::Props, "Props"),
    (Cat::Vegetation, "Vegetation"),
    (Cat::Interiors, "Interiors"),
    (Cat::Buildings, "Buildings & map"),
    (Cat::Unnamed, "Unnamed"),
];

pub struct Item {
    pub id: String,
    pub name: String,
    pub lname: String,
    pub rtype: &'static str,
    pub cat: Cat,
    pub bytes: u64,
    /// LOD / batch copy (`_lod`, `_slod2`, `batchlod`, `_mid` ...).
    pub variant: bool,
}

fn is_variant(n: &str) -> bool {
    let n = n.trim_end_matches(|c: char| c.is_ascii_digit());
    [
        "_lod",
        "_slod",
        "batchlod",
        "_batch_lod",
        "_batch_slod",
        "_mid",
        "_lo",
    ]
    .iter()
    .any(|s| n.ends_with(s))
}

fn categorise(name: Option<&str>, rtype: &str, vehicle_re: &regex::Regex) -> Cat {
    let Some(n) = name else { return Cat::Unnamed };
    let n = n.to_ascii_lowercase();
    if crate::assemble::is_animal(&n) {
        return Cat::Animals;
    }
    if crate::assemble::is_ped_part(&n) || crate::assemble::is_whole_ped(&n) {
        return Cat::People;
    }
    if n.starts_with("rim_") || n.starts_with("tyre_") || n.starts_with("wheel_") {
        Cat::Wheels
    } else if n.starts_with("w_") || n.starts_with("wpn_") {
        // a weapon's own model, a single-model attachment or kit item, or a
        // placeholder shape; the parts of a weapon are listed with the props
        if sixng_core::weapon::is_weapon(&n) || !n.starts_with("w_") || n.starts_with("w_preset_") || n.starts_with("w_root_") {
            Cat::Weapons
        } else {
            Cat::WeaponParts
        }
    } else if n.starts_with("prop_")
        || n.starts_with("p_")
        || n.starts_with("prefab_")
        || n.starts_with("le_")
    {
        Cat::Props
    } else if rtype == "ft" && n.starts_with("cmn_") {
        Cat::VehicleParts
    } else if rtype == "ft" && !vehicle_re.is_match(&n) {
        // refined after all names are known (vehicle vs part), see refine_vehicles
        Cat::Vehicles
    } else if n.starts_with("veg_") || n.contains("_tree") || n.contains("_bush") {
        Cat::Vegetation
    } else if n.starts_with("int_") || n.starts_with("v_") || n.contains("_int_") {
        Cat::Interiors
    } else {
        Cat::Buildings
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Saved {
    recents: Vec<String>,
    favourites: Vec<String>,
    #[serde(default)]
    raw_names: bool,
}

pub struct ModelPicker {
    items: Option<Arc<Vec<Item>>>,
    pending: Arc<Mutex<Option<Result<Vec<Item>, String>>>>,
    loading: bool,
    /// Last load failed: wait for Retry instead of reloading every frame.
    failed: bool,
    pub status: String,
    pub cat: Cat,
    pub search: String,
    pub favs_only: bool,
    pub hide_variants: bool,
    /// Show the models' own names instead of friendly ones.
    pub raw_names: bool,
    /// The game's display names: lower-case model name -> name.
    friendly: Option<Arc<HashMap<String, String>>>,
    filtered: Vec<u32>,
    dirty: bool,
    /// Index into `filtered` of the current model.
    pub cursor: Option<usize>,
    scroll_to_cursor: bool,
    /// Place of every item in the alphabetical order of the names shown
    /// (not the raw model names), with whether the game's names were
    /// loaded when it was worked out.
    name_rank: Option<(bool, Arc<Vec<u32>>)>,
    /// Where the list was scrolled to and how tall it was, last frame.
    list_view: (f32, f32),
    counts: HashMap<Cat, usize>,
    by_id: HashMap<String, u32>,
    recents: Vec<String>,
    favourites: Vec<String>,
    settings: PathBuf,
    /// One-click indexing of missing archives: (stage text, done, total, finished result).
    indexing: Option<Arc<Mutex<(String, u64, u64, Option<Result<(), String>>)>>>,
    /// PRNG state for picking random models from the current filtered list.
    rng_state: u64,
}

impl ModelPicker {
    pub fn new(work: &str) -> Self {
        let settings = Path::new(work).join("gui_models.json");
        let saved: Saved = std::fs::read(&settings)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        ModelPicker {
            items: None,
            pending: Arc::new(Mutex::new(None)),
            loading: false,
            failed: false,
            indexing: None,
            status: String::new(),
            cat: Cat::Vehicles,
            search: String::new(),
            favs_only: false,
            hide_variants: true,
            raw_names: saved.raw_names,
            friendly: None,
            filtered: Vec::new(),
            dirty: true,
            cursor: None,
            scroll_to_cursor: false,
            name_rank: None,
            list_view: (0.0, 0.0),
            counts: HashMap::new(),
            by_id: HashMap::new(),
            recents: saved.recents,
            favourites: saved.favourites,
            settings,
            rng_state: 0,
        }
    }

    /// The full model list once loaded (shared with the Library).
    pub fn items(&self) -> Option<Arc<Vec<Item>>> {
        self.items.clone()
    }

    pub fn count(&self, c: Cat) -> usize {
        self.counts.get(&c).copied().unwrap_or(0)
    }

    pub fn is_favourite(&self, id: &str) -> bool {
        self.favourites.iter().any(|f| f == id)
    }

    pub fn toggle_favourite(&mut self, id: &str) {
        if self.is_favourite(id) {
            self.favourites.retain(|f| f != id);
        } else {
            self.favourites.push(id.to_string());
        }
        self.save();
        self.dirty = true;
    }

    pub fn recents(&self) -> &[String] {
        &self.recents
    }

    pub fn favourites(&self) -> &[String] {
        &self.favourites
    }

    pub fn loaded(&self) -> bool {
        self.items.is_some() || self.failed
    }

    /// Select a category by its label (case-insensitive prefix), for automation.
    pub fn set_cat(&mut self, s: &str) {
        let s = s.to_ascii_lowercase();
        if let Some((c, _)) = CATS
            .iter()
            .find(|(_, l)| l.to_ascii_lowercase().starts_with(&s))
        {
            self.cat = *c;
            self.dirty = true;
        }
    }

    fn save(&self) {
        let s = Saved {
            recents: self.recents.clone(),
            favourites: self.favourites.clone(),
            raw_names: self.raw_names,
        };
        if let Ok(b) = serde_json::to_vec_pretty(&s) {
            let _ = sixng_core::atomic::write(&self.settings, b);
        }
    }

    /// Load the archive indexes on a worker thread (shared with the viewer's cache).
    pub fn ensure_loaded(
        &mut self,
        ws: Workspace,
        idx: Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
        ctx: &egui::Context,
    ) {
        if let Some(r) = self.pending.lock().unwrap().take() {
            self.loading = false;
            match r {
                Ok(v) => {
                    self.counts.clear();
                    for it in &v {
                        *self.counts.entry(it.cat).or_default() += 1;
                    }
                    self.counts.insert(Cat::All, v.len());
                    self.by_id = v
                        .iter()
                        .enumerate()
                        .map(|(i, it)| (it.id.clone(), i as u32))
                        .collect();
                    self.status = format!("{} models in {}", v.len(), ARCHIVES.join(" + "));
                    self.items = Some(Arc::new(v));
                    self.dirty = true;
                }
                Err(e) => {
                    self.status = format!("model list unavailable: {e}");
                    self.failed = true;
                }
            }
        }
        if self.items.is_some() || self.loading || self.failed {
            return;
        }
        self.loading = true;
        self.status = "reading archive indexes …".into();
        let slot = self.pending.clone();
        let ctx = ctx.clone();
        let work = ws.work.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let logp = std::path::Path::new(&work).join("gui.log");
            let log = |m: &str| {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&logp)
                {
                    let _ = writeln!(f, "[model list {:.1}s] {m}", t0.elapsed().as_secs_f32());
                }
            };
            log("start");
            // a panic must not leave the list spinning forever
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let vehicle_re = regex::Regex::new(sixng_core::export::NON_VEHICLE_FT).unwrap();
                let mut v = Vec::new();
                let mut errs = Vec::new();
                let mut outfits: std::collections::BTreeMap<String, u64> =
                    std::collections::BTreeMap::new();
                let mut ped_lod0_winners: HashMap<String, String> = HashMap::new();
                for a in ARCHIVES {
                    log(&format!("loading index {a}"));
                    match crate::model_view::index_for(&ws, a, &idx) {
                        Ok((archive_info, ix)) => {
                            log(&format!("index {a}: {} entries", ix.entries.len()));
                            let mut ped_dup_entries: HashMap<String, Vec<usize>> = HashMap::new();
                            for (ei, e) in ix.entries.iter().enumerate() {
                                let rtype: &'static str = match e.rtype.as_deref() {
                                    Some("dr" | "dd") => "dr",
                                    Some("ft") => "ft",
                                    _ => continue,
                                };
                                let choices: Vec<(String, Option<&str>)> = if e.members.is_empty() {
                                    vec![(e.id.clone(), e.name.as_deref())]
                                } else {
                                    e.members
                                        .iter()
                                        .map(|name| {
                                            (format!("{}#{name}", e.id), Some(name.as_str()))
                                        })
                                        .collect()
                                };
                                for (id, source_name) in choices {
                                    let name = source_name
                                        .map(str::to_string)
                                        .unwrap_or_else(|| format!("unnamed_{:x}", e.off));
                                    let lname = name.to_ascii_lowercase();
                                    let cat = categorise(source_name, rtype, &vehicle_re);
                                    // animals: only the roots (their parts are put together in the viewer);
                                    // people: pieces of a named character are shown through its outfit
                                    // entry below; generic pieces (masks, costumes, `char_` items) have
                                    // no outfit, so they stay listed unless they are real LOD copies
                                    let variant = match cat {
                                        Cat::Animals => rtype == "dr" || lname.contains("_bounds"),
                                        Cat::People => {
                                            !crate::assemble::is_whole_ped(&lname)
                                                && (crate::assemble::outfit_prefix(&lname)
                                                    .is_some()
                                                    || is_variant(&lname))
                                        }
                                        _ => source_name.is_some() && is_variant(&lname),
                                    };
                                    if *a == "packs"
                                        && cat == Cat::People
                                        && !variant
                                        && e.members.is_empty()
                                        && e.rtype.as_deref() == Some("dr")
                                    {
                                        ped_dup_entries.entry(lname.clone()).or_default().push(ei);
                                    }
                                    if let Some(p) = crate::assemble::outfit_prefix(&lname) {
                                        *outfits.entry(p).or_insert(0) += e.usize;
                                    }
                                    v.push(Item {
                                        cat,
                                        variant,
                                        lname,
                                        name,
                                        id,
                                        rtype,
                                        bytes: e.usize,
                                    });
                                }
                            }
                            if *a == "packs" {
                                ped_lod0_winners = load_or_build_ped_lod0_winners(
                                    &ws,
                                    &archive_info,
                                    &ix,
                                    &ped_dup_entries,
                                    &log,
                                );
                            }
                            let arch = a.to_string();
                            for (p, bytes) in std::mem::take(&mut outfits) {
                                v.push(Item {
                                    cat: Cat::People,
                                    variant: false,
                                    lname: p.clone(),
                                    name: p.clone(),
                                    id: format!("{arch}.rpf#outfit:{p}"),
                                    rtype: "outfit",
                                    bytes,
                                });
                            }
                        }
                        Err(e) => errs.push(format!("{a}: {e:#}")),
                    }
                }
                // every model of the game's outfit list that no drawable prefix
                // names: characters made of shared parts only (`cs_mandy`), and
                // the models whose name is not known (`ped_0x…`)
                match sixng_core::pedlook::listed_models(&ws.game) {
                    Ok(models) => {
                        let have: std::collections::HashSet<String> = v.iter().filter(|it| it.rtype == "outfit").map(|it| it.lname.clone()).collect();
                        let mut added = 0;
                        // the name the game shows, beside the model name ("cs_mandy (Mandy)"),
                        // so a character is found by either
                        let shown: std::collections::HashMap<String, String> = models.iter().filter_map(|m| m.display.clone().map(|d| (m.name.clone(), d))).collect();
                        for it in v.iter_mut().filter(|it| it.rtype == "outfit") {
                            if let Some(d) = shown.get(&it.lname) {
                                it.name = format!("{} ({d})", it.name);
                                it.lname = it.name.to_lowercase();
                            }
                        }
                        for m in models {
                            if have.contains(&m.name) || sixng_core::outfit::is_animal(&m.name) {
                                continue;
                            }
                            added += 1;
                            let label = match &m.display {
                                Some(d) => format!("{} ({d})", m.name),
                                None => m.name.clone(),
                            };
                            v.push(Item {
                                cat: Cat::People,
                                variant: false,
                                lname: label.to_lowercase(),
                                id: format!("packs.rpf#outfit:{}", m.name),
                                name: label,
                                rtype: "outfit",
                                bytes: 0,
                            });
                        }
                        log(&format!("ped model list: {added} models added"));
                    }
                    Err(e) => log(&format!("ped model list: {e}")),
                }
                v.sort_by(|a, b| a.lname.cmp(&b.lname));
                // Generic ped pieces come as several archive entries with one name
                // (their LOD copies). Multi-LOD packed copies (LOD1+LOD2) can have a
                // larger raw `usize` than the true single-LOD high copy (LOD0), so
                // prefer the per-LOD geometry winner from `dedupe_lod0` when present
                // and fall back to largest `bytes` otherwise.
                mark_duplicate_people_variants(&mut v, &ped_lod0_winners);
                refine_vehicles(&mut v);
                if v.is_empty() {
                    Err(if errs.is_empty() {
                        "no indexed models (run the setup or index the archives on the Jobs page first)".into()
                    } else {
                        errs.join("; ")
                    })
                } else {
                    Ok(v)
                }
            }));
            let r = r.unwrap_or_else(|p| {
                Err(format!(
                    "model list crashed: {}",
                    p.downcast_ref::<String>()
                        .cloned()
                        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default()
                ))
            });
            log(&match &r {
                Ok(v) => format!("done: {} models", v.len()),
                Err(e) => format!("error: {e}"),
            });
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            ctx.request_repaint();
        });
    }

    fn refilter(&mut self, current: Option<&str>) {
        let Some(items) = &self.items else { return };
        let terms: Vec<String> = self
            .search
            .to_ascii_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        self.filtered = items
            .iter()
            .enumerate()
            .filter(|(_, it)| self.cat == Cat::All || it.cat == self.cat)
            .filter(|(_, it)| {
                let friendly = if terms.is_empty() { None } else { self.game_name(it).map(|n| n.to_lowercase()) };
                terms
                    .iter()
                    .all(|t| it.lname.contains(t.as_str()) || it.id.contains(t.as_str()) || friendly.as_ref().is_some_and(|f| f.contains(t.as_str())))
            })
            .filter(|(_, it)| !self.favs_only || self.favourites.contains(&it.id))
            .filter(|(_, it)| !self.hide_variants || !it.variant)
            .map(|(i, _)| i as u32)
            .collect();
        // The items come in the order of their raw model names. With the
        // friendly names on show the list is in the order of those instead
        // ("Bravado '19 Buffalo" under B, not under its model name).
        if !self.raw_names {
            let loaded = self.friendly.is_some();
            if self.name_rank.as_ref().is_none_or(|r| r.0 != loaded || r.1.len() != items.len()) {
                let mut order: Vec<(String, u32)> = items.iter().enumerate().map(|(i, it)| (self.shown(it).to_lowercase(), i as u32)).collect();
                order.sort();
                let mut rank = vec![0u32; items.len()];
                for (place, (_, i)) in order.iter().enumerate() {
                    rank[*i as usize] = place as u32;
                }
                self.name_rank = Some((loaded, Arc::new(rank)));
            }
            if let Some((_, rank)) = &self.name_rank {
                let rank = rank.clone();
                self.filtered.sort_by_key(|i| rank[*i as usize]);
            }
        }
        self.cursor = current.and_then(|c| {
            self.filtered
                .iter()
                .position(|&i| items[i as usize].id == c)
        });
        self.dirty = false;
    }

    /// Record a model as opened (recents) and point the cursor at it.
    pub fn opened(&mut self, id: &str) {
        self.recents.retain(|r| r != id);
        self.recents.insert(0, id.to_string());
        self.recents.truncate(20);
        self.save();
        if let Some(items) = &self.items {
            self.cursor = self
                .filtered
                .iter()
                .position(|&i| items[i as usize].id == id);
        }
    }

    fn name_of(&self, id: &str) -> String {
        // a recents entry may carry a choice on top of the entry id (`…#finish=…`)
        let (base, extra) = crate::library::query_parts(id);
        match (&self.items, self.by_id.get(base)) {
            (Some(items), Some(&i)) => {
                let n = self.shown(&items[i as usize]);
                extra.map_or(n.clone(), |x| format!("{n} ({x})"))
            }
            _ => base.to_string(),
        }
    }

    /// Hand over the game's display names (lower-case model name -> name).
    pub fn set_friendly(&mut self, names: Arc<HashMap<String, String>>) {
        self.friendly = Some(names);
        self.dirty = true;
    }

    pub fn has_friendly(&self) -> bool {
        self.friendly.is_some()
    }

    /// The game's own name of a vehicle model (`buffalo6_hi` and `buffalo6`
    /// -> "Bravado '19 Buffalo").
    fn game_name(&self, it: &Item) -> Option<&str> {
        if it.cat != Cat::Vehicles {
            return None;
        }
        let f = self.friendly.as_ref()?;
        let base = it.lname.strip_suffix("_hi").unwrap_or(&it.lname);
        f.get(base).map(|s| s.as_str())
    }

    /// The name a model is listed under: the game's own name where it has
    /// one, else the model name tidied up; the model name itself with
    /// "raw names" on.
    pub fn shown(&self, it: &Item) -> String {
        if self.raw_names {
            return it.name.clone();
        }
        match self.game_name(it) {
            // the standard-detail copy of a vehicle is told apart from its _hi model
            Some(n) if it.lname.ends_with("_hi") => n.to_string(),
            Some(n) => format!("{n} (standard detail)"),
            None if it.cat == Cat::Vehicles && !it.lname.ends_with("_hi") => format!("{} (standard detail)", tidy_name(&it.name)),
            None => {
                let f = self.friendly.as_deref();
                derived_name(&it.lname, it.cat, &|v| f.and_then(|f| f.get(v)).cloned())
            }
        }
    }

    /// Whether the current filtered list has any models to navigate.
    pub fn has_filtered(&self) -> bool {
        self.items.is_some() && !self.filtered.is_empty()
    }

    /// Previous / next model in the current list (for ↑/↓ and the toolbar).
    pub fn step(&mut self, d: i64) -> Option<String> {
        let items = self.items.as_ref()?;
        if self.filtered.is_empty() {
            return None;
        }
        let n = self.filtered.len() as i64;
        let c = match self.cursor {
            Some(c) => (c as i64 + d).clamp(0, n - 1),
            None => {
                if d >= 0 {
                    0
                } else {
                    n - 1
                }
            }
        } as usize;
        if Some(c) == self.cursor {
            return None;
        }
        self.cursor = Some(c);
        self.scroll_to_cursor = true;
        Some(items[self.filtered[c] as usize].id.clone())
    }

    /// Pick a random model from the current filtered list, avoiding repeating
    /// the current cursor when more than one model is shown.
    pub fn random(&mut self) -> Option<String> {
        if self.rng_state == 0 {
            let ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0x9e37_79b9_7f4a_7c15);
            self.rng_state = ns | 1;
        }
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        self.random_with_seed(x)
    }

    /// Deterministic random pick from `filtered` using `seed` (skips `cursor`
    /// when `filtered.len() > 1`).
    pub fn random_with_seed(&mut self, seed: u64) -> Option<String> {
        let items = self.items.as_ref()?;
        let n = self.filtered.len();
        if n == 0 {
            return None;
        }
        let idx = if n == 1 {
            0
        } else if let Some(cur) = self.cursor.filter(|&c| c < n) {
            let r = (seed % (n as u64 - 1)) as usize;
            if r >= cur { r + 1 } else { r }
        } else {
            (seed % n as u64) as usize
        };
        self.cursor = Some(idx);
        self.scroll_to_cursor = true;
        Some(items[self.filtered[idx] as usize].id.clone())
    }

    /// Draw the picker. Returns an entry id to open.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ws: Workspace,
        idx: Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
        current: Option<&str>,
    ) -> Option<String> {
        let ctx = ui.ctx().clone();
        self.ensure_loaded(ws.clone(), idx, &ctx);
        let mut open = None;
        ui.heading("Models");
        if self.items.is_none() {
            ui.horizontal(|ui| {
                if self.loading {
                    ui.spinner();
                }
                ui.label(&self.status);
            });
            if let Some(job) = self.indexing.clone() {
                let j = job.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match j.3 {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(&j.0);
                        });
                        if j.2 > 0 {
                            ui.add(
                                egui::ProgressBar::new(j.1 as f32 / j.2 as f32).show_percentage(),
                            );
                        }
                        ctx.request_repaint_after(std::time::Duration::from_millis(200));
                        return None;
                    }
                    Some(Ok(())) => {
                        self.indexing = None;
                        self.failed = false;
                        return None;
                    }
                    Some(Err(e)) => {
                        self.indexing = None;
                        self.status = format!("Indexing failed: {e}");
                    }
                }
            }
            if self.failed {
                if ui.button("⚙ Index archives").on_hover_text("Index levels.rpf and packs.rpf (whichever are missing; ~3 min for levels), then load the list").clicked() {
                    let job = Arc::new(Mutex::new(("starting …".to_string(), 0, 0, None)));
                    self.indexing = Some(job.clone());
                    let c = ctx.clone();
                    std::thread::spawn(move || {
                        let r = (|| -> Result<(), String> {
                            for want in ARCHIVES {
                                let Some(a) = ws.archives().into_iter().find(|a| a.id.strip_suffix(".rpf").unwrap_or(&a.id) == *want) else {
                                    return Err(format!("{want}.rpf not found in the game folder"));
                                };
                                if ws.is_indexed(&a) {
                                    continue;
                                }
                                let j2 = job.clone();
                                let c2 = c.clone();
                                let id = a.id.clone();
                                let pr: sixng_core::export::Progress = Arc::new(move |stage, d, t| {
                                    *j2.lock().unwrap_or_else(|e| e.into_inner()) = (format!("Indexing {id}.rpf: {stage}"), d, t, None);
                                    c2.request_repaint();
                                });
                                ws.ensure_index(&a, false, true, pr).map_err(|e| e.to_string())?;
                            }
                            Ok(())
                        })();
                        job.lock().unwrap_or_else(|e| e.into_inner()).3 = Some(r);
                        c.request_repaint();
                    });
                }
                ui.label(
                    egui::RichText::new(format!(
                        "Work folder: {}",
                        self.settings
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ))
                    .small()
                    .weak(),
                );
                if ui.button("Retry").clicked() {
                    self.failed = false;
                }
            }
            return None;
        }
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✖").on_hover_text("clear").clicked() {
                    self.search.clear();
                    self.dirty = true;
                }
                let w = ui.available_width().max(60.0);
                let h = ui.spacing().interact_size.y;
                let r = ui.add_sized(
                    [w, h],
                    egui::TextEdit::singleline(&mut self.search).hint_text("search names / ids"),
                );
                if r.changed() {
                    self.dirty = true;
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            for (c, label) in CATS {
                let n = self.counts.get(c).copied().unwrap_or(0);
                if n == 0 && *c != Cat::All {
                    continue;
                }
                if ui
                    .selectable_label(self.cat == *c, format!("{label} {n}"))
                    .clicked()
                {
                    self.cat = *c;
                    self.dirty = true;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(&mut self.favs_only, "★ favourites only")
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(&mut self.raw_names, "raw names")
                .on_hover_text("List models under their own names (buffalo6_hi) instead of friendly ones (Bravado '19 Buffalo). Friendly names are the game's own text for vehicles and the tidied model name for everything else; search finds both, and the hover text always has the model name and id.")
                .changed()
            {
                self.save();
                // the order follows the names on show
                self.dirty = true;
            }
            if ui
                .checkbox(&mut self.hide_variants, "hide LOD copies")
                .on_hover_text("Hide _lod, _slod, batch-LOD and _mid copies")
                .changed()
            {
                self.dirty = true;
            }
        });
        if self.dirty {
            self.refilter(current);
        }
        // recents
        if !self.recents.is_empty() {
            egui::CollapsingHeader::new(format!("Recent ({})", self.recents.len()))
                .id_salt("picker_recent")
                .show(ui, |ui| {
                    for id in self.recents.clone().iter().take(10) {
                        if ui
                            .add(egui::Button::selectable(current == Some(id.as_str()), self.name_of(id)).truncate())
                            .on_hover_text(id)
                            .clicked()
                        {
                            open = Some(id.clone());
                        }
                    }
                });
        }
        ui.label(
            egui::RichText::new(format!(
                "{} shown · Up / Down arrow keys step through the list",
                self.filtered.len()
            ))
            .small()
            .weak(),
        );
        ui.separator();
        let items = self.items.clone().unwrap();
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let mut toggle_fav: Option<String> = None;
        let scroll_to = if self.scroll_to_cursor {
            self.cursor
        } else {
            None
        };
        self.scroll_to_cursor = false;
        let mut sa = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if let Some(c) = scroll_to {
            // Scroll only as far as it takes to keep the row on screen: a
            // row already in view leaves the list where it is, one above
            // or below comes in at that edge (with a row to spare).
            let pitch = row_h + ui.spacing().item_spacing.y;
            let (off, view) = self.list_view;
            let (top, bottom) = (c as f32 * pitch, c as f32 * pitch + row_h);
            if view <= 0.0 {
                sa = sa.vertical_scroll_offset((top - 120.0).max(0.0));
            } else if top - pitch < off {
                sa = sa.vertical_scroll_offset((top - pitch).max(0.0));
            } else if bottom + pitch > off + view {
                sa = sa.vertical_scroll_offset((bottom + pitch - view).max(0.0));
            }
        }
        let out = sa.id_salt("picker_list").show_rows(ui, row_h, self.filtered.len(), |ui, range| {
            for r in range {
                let it = &items[self.filtered[r] as usize];
                ui.horizontal(|ui| {
                    let fav = self.favourites.contains(&it.id);
                    if ui
                        .add(
                            egui::Button::new(if fav { "★" } else { "☆" })
                                .small()
                                .frame(false),
                        )
                        .on_hover_text("favourite")
                        .clicked()
                    {
                        toggle_fav = Some(it.id.clone());
                    }
                    let sel = current == Some(it.id.as_str()) || self.cursor == Some(r);
                    let tag = if it.rtype == "ft" { "frag" } else { "draw" };
                    let resp = ui
                        .add(egui::Button::selectable(sel, self.shown(it)).truncate())
                        .on_hover_text(format!(
                            "{}\n{}\n{} · {:.1} MB",
                            it.name,
                            it.id,
                            tag,
                            it.bytes as f64 / 1e6
                        ));
                    if resp.clicked() {
                        self.cursor = Some(r);
                        open = Some(it.id.clone());
                        // A clicked row keeps the keyboard focus, and egui
                        // moves focus with the arrow keys and scrolls to
                        // the focused widget: the list then jumped about
                        // while Up / Down also stepped the cursor. The
                        // arrow keys belong to the cursor alone.
                        resp.surrender_focus();
                    }
                });
            }
        });
        self.list_view = (out.state.offset.y, out.inner_rect.height());
        if let Some(id) = toggle_fav {
            if let Some(p) = self.favourites.iter().position(|f| *f == id) {
                self.favourites.remove(p);
            } else {
                self.favourites.push(id);
            }
            self.save();
            if self.favs_only {
                self.dirty = true;
            }
        }
        open
    }
}

/// Kinds of weapon by the second word of a weapon model's name (`w_pi_…`).
const WEAPON_KINDS: &[(&str, &str)] = &[
    ("pi", "Pistol"), ("rv", "Revolver"), ("smg", "SMG"), ("ar", "Assault rifle"), ("sg", "Shotgun"), ("sr", "Sniper rifle"), ("mg", "Machine gun"),
    ("lr", "Launcher"), ("me", "Melee"), ("ex", "Explosive"), ("at", "Attachment"), ("ammo", "Ammo"), ("kit", "Kit"), ("preset", "Preset"), ("sports", "Sports"),
];

/// A readable name made from a model's own name where the game has no text
/// for it (`name` in lower case; `vehicle` gives a vehicle model's display
/// name):
/// - a vehicle part takes its vehicle's name: `buffalo6_spoiler_03` ->
///   "Bravado '19 Buffalo · spoiler 03";
/// - a weapon is "<kind>: <Name> <NN>" from `w_<kind>_<name>_<NN>`, and a
///   weapon part adds " · <slot> <NN>": `w_pi_duke_01_barrel_02` ->
///   "Pistol: Duke 01 · barrel 02";
/// - wheels read "Rim: …" / "Tyre: …";
/// - a detail suffix becomes words: `_mid` -> "(mid detail)", `_lod` and
///   `_slod2` -> "(LOD)"; `_hi` is dropped.
/// Everything else is the name with underscores as spaces. These are
/// derived, not the game's own names.
pub fn derived_name(name: &str, cat: Cat, vehicle: &dyn Fn(&str) -> Option<String>) -> String {
    let (base, detail) = if let Some(b) = name.strip_suffix("_hi") {
        (b, "")
    } else if let Some(b) = name.strip_suffix("_mid") {
        (b, " (mid detail)")
    } else if let Some(i) = name.rfind("_lod").or_else(|| name.rfind("_slod")).filter(|i| name[*i + 1..].trim_start_matches("slod").trim_start_matches("lod").chars().all(|c| c.is_ascii_digit())) {
        (&name[..i], " (LOD)")
    } else {
        (name, "")
    };
    let words = |s: &str| s.replace('_', " ");
    let cap = |s: &str| {
        let mut c = s.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    };
    let body = match cat {
        Cat::VehicleParts | Cat::Vehicles => {
            // the longest leading part of the name that is a vehicle with a display name
            let cut = base.match_indices('_').map(|(i, _)| i).rev().find_map(|i| vehicle(&base[..i]).map(|d| (d, &base[i + 1..])));
            match cut {
                Some((d, rest)) => format!("{d} · {}", words(rest)),
                None => words(base),
            }
        }
        Cat::Weapons | Cat::WeaponParts if base.starts_with("w_") => {
            let mut p = base[2..].splitn(2, '_');
            let (kind, rest) = (p.next().unwrap_or(""), p.next().unwrap_or(""));
            match WEAPON_KINDS.iter().find(|k| k.0 == kind) {
                Some((_, label)) if !rest.is_empty() => {
                    // the weapon's own name ends at its first number; a part's slot follows
                    let toks: Vec<&str> = rest.split('_').collect();
                    let end = toks.iter().position(|t| t.chars().all(|c| c.is_ascii_digit())).map_or(toks.len(), |i| i + 1);
                    let own = cap(&toks[..end].join(" "));
                    if end < toks.len() {
                        format!("{label}: {own} · {}", toks[end..].join(" "))
                    } else {
                        format!("{label}: {own}")
                    }
                }
                _ => words(base),
            }
        }
        Cat::Wheels => match base.split_once('_') {
            Some(("rim", r)) => format!("Rim: {}", words(r)),
            Some(("tyre", r)) => format!("Tyre: {}", words(r)),
            _ => words(base),
        },
        _ => words(base),
    };
    format!("{body}{detail}")
}

/// A model name made readable: underscores become spaces and the `_hi`
/// suffix goes (`prop_bench_01a` -> "prop bench 01a").
pub fn tidy_name(n: &str) -> String {
    let n = n.strip_suffix("_hi").or_else(|| n.strip_suffix("_HI")).unwrap_or(n);
    n.replace('_', " ")
}

const PED_LOD0_CACHE_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct PedLod0Cache {
    version: u32,
    archive: String,
    entries: usize,
    winners: HashMap<String, String>,
}

/// Rank duplicate-name generic ped drawables in `archive` by true highest-detail
/// LOD0 geometry (`sixng_core::outfit::dedupe_lod0`) and cache the winning entry
/// IDs under `<work>/index/ped_lod0_v1.json` so subsequent launches load in <5 ms.
fn load_or_build_ped_lod0_winners(
    ws: &Workspace,
    archive: &sixng_core::game::ArchiveInfo,
    ix: &ArchiveIndex,
    dup_entries: &HashMap<String, Vec<usize>>,
    log: &dyn Fn(&str),
) -> HashMap<String, String> {
    let cache_path = ws.index_dir().join("ped_lod0_v1.json");
    if let Ok(bytes) = std::fs::read(&cache_path) {
        if let Ok(cached) = serde_json::from_slice::<PedLod0Cache>(&bytes) {
            if cached.version == PED_LOD0_CACHE_VERSION
                && cached.archive == archive.id
                && cached.entries == ix.entries.len()
            {
                log(&format!("ped LOD0 cache hit: {} ranked names", cached.winners.len()));
                return cached.winners;
            }
        }
    }
    if !archive.path.is_file() {
        return HashMap::new();
    }
    let groups: Vec<(&String, Vec<&sixng_core::scan::Entry>)> = dup_entries
        .iter()
        .filter(|(_, idxs)| idxs.len() > 1)
        .filter_map(|(lname, idxs)| {
            let mut copies: Vec<&sixng_core::scan::Entry> = idxs
                .iter()
                .filter_map(|&ei| ix.entries.get(ei))
                .collect();
            if copies.len() < 2 {
                return None;
            }
            copies.sort_by_key(|e| (std::cmp::Reverse(e.usize), e.off));
            let max_u = copies[0].usize;
            // Always keep at least the top 2 copies plus any copy >= 25% of largest,
            // skipping tiny LOD3 entries to keep the one-time scan fast.
            let mut trimmed: Vec<&sixng_core::scan::Entry> = copies
                .iter()
                .enumerate()
                .filter(|&(rank, e)| rank < 2 || e.usize.saturating_mul(4) >= max_u)
                .map(|(_, &e)| e)
                .collect();
            if trimmed.len() < 2 {
                trimmed = copies;
            }
            Some((lname, trimmed))
        })
        .collect();
    if groups.is_empty() {
        return HashMap::new();
    }
    use rayon::prelude::*;
    log(&format!("ranking {} duplicate ped drawable groups by LOD0 detail", groups.len()));
    let winners: HashMap<String, String> = groups
        .par_iter()
        .filter_map(|(lname, copies)| {
            let ranked = sixng_core::outfit::dedupe_lod0(
                archive,
                copies.iter().map(|&e| ((*lname).clone(), e)),
            );
            ranked.get(*lname).map(|best| ((*lname).clone(), best.id.clone()))
        })
        .collect();
    let payload = PedLod0Cache {
        version: PED_LOD0_CACHE_VERSION,
        archive: archive.id.clone(),
        entries: ix.entries.len(),
        winners: winners.clone(),
    };
    if let Ok(json) = serde_json::to_vec(&payload) {
        let _ = std::fs::create_dir_all(ws.index_dir());
        let _ = sixng_core::atomic::write(&cache_path, json);
    }
    log(&format!("ped LOD0 cache built: {} ranked names", winners.len()));
    winners
}

/// Deduplicate duplicate-name `Cat::People` non-outfit items by marking every
/// copy other than the winning LOD0 entry as `variant = true`.
///
/// When `preferred_ids` names an entry ID for `it.lname` (from `dedupe_lod0`),
/// that entry wins even if a packed multi-LOD copy has larger raw `bytes`;
/// otherwise falls back to the largest `bytes` copy.
pub(crate) fn mark_duplicate_people_variants(
    v: &mut [Item],
    preferred_ids: &HashMap<String, String>,
) {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, it) in v.iter().enumerate() {
        if it.cat == Cat::People && !it.variant && it.rtype != "outfit" {
            groups.entry(it.lname.clone()).or_default().push(i);
        }
    }
    for (lname, idxs) in groups {
        if idxs.len() < 2 {
            continue;
        }
        let winner = preferred_ids
            .get(&lname)
            .and_then(|want_id| idxs.iter().copied().find(|&i| v[i].id == *want_id))
            .unwrap_or_else(|| {
                let mut best = idxs[0];
                for &i in &idxs[1..] {
                    if v[best].bytes < v[i].bytes {
                        best = i;
                    }
                }
                best
            });
        for i in idxs {
            if i != winner {
                v[i].variant = true;
            }
        }
    }
}

/// Split fragment "vehicles" into vehicles and their parts. A vehicle is a
/// fragment with a `<name>_hi` sibling whose name is one word or one word
/// plus a short suffix (`sandking_4dr`); everything else in that group is a
/// mod / damage part (bonnets, aerials, cages ...). About 240 vehicles.
fn refine_vehicles(v: &mut [Item]) {
    use std::collections::HashSet;
    let names: HashSet<String> = v
        .iter()
        .filter(|i| i.cat == Cat::Vehicles)
        .map(|i| i.lname.clone())
        .collect();
    let shape_ok = |n: &str| {
        let parts: Vec<&str> = n.split('_').collect();
        parts.len() == 1
            || (parts.len() == 2
                && parts[1].len() <= 4
                && !["roof", "mast", "horn", "mod"].contains(&parts[1]))
    };
    let vehicles: HashSet<String> = names
        .iter()
        .filter(|n| !n.ends_with("_hi") && names.contains(&format!("{n}_hi")) && shape_ok(n))
        .cloned()
        .collect();
    for it in v.iter_mut().filter(|i| i.cat == Cat::Vehicles) {
        let stem = it
            .lname
            .strip_suffix("_hi")
            .or_else(|| it.lname.strip_suffix("_mid"))
            .unwrap_or(&it.lname);
        if !vehicles.contains(stem) {
            it.cat = Cat::VehicleParts;
        }
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn derived_names() {
        let veh = |v: &str| (v == "buffalo6").then(|| "Bravado '19 Buffalo".to_string());
        assert_eq!(derived_name("buffalo6_spoiler_03_hi", Cat::VehicleParts, &veh), "Bravado '19 Buffalo · spoiler 03");
        assert_eq!(derived_name("comet7_spoiler_histr_37", Cat::VehicleParts, &veh), "comet7 spoiler histr 37");
        assert_eq!(derived_name("w_pi_duke_01_hi", Cat::Weapons, &veh), "Pistol: Duke 01");
        assert_eq!(derived_name("w_pi_duke_01_barrel_02", Cat::WeaponParts, &veh), "Pistol: Duke 01 · barrel 02");
        assert_eq!(derived_name("w_xx_thing", Cat::Weapons, &veh), "w xx thing");
        assert_eq!(derived_name("rim_uni_10_sports_003_hi", Cat::Wheels, &veh), "Rim: uni 10 sports 003");
        assert_eq!(derived_name("prop_am_bench_01a_mid", Cat::Props, &veh), "prop am bench 01a (mid detail)");
        assert_eq!(derived_name("lo_rvr_bridge_slod2", Cat::Buildings, &veh), "lo rvr bridge (LOD)");
        assert_eq!(derived_name("veg_tree_slodge", Cat::Vegetation, &veh), "veg tree slodge");
    }

    #[test]
    fn step_and_random_navigate_filtered_list() {
        let mut p = ModelPicker::new("__nonexistent_test_dir__");
        let items: Vec<Item> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|n| Item {
                id: format!("levels.rpf@{n}"),
                name: n.into(),
                lname: n.into(),
                rtype: "dr",
                cat: Cat::Props,
                bytes: 100,
                variant: false,
            })
            .collect();
        p.items = Some(Arc::new(items));
        p.filtered = vec![0, 1, 2, 3];

        assert!(p.has_filtered());
        assert_eq!(p.step(1).as_deref(), Some("levels.rpf@a"));
        assert_eq!(p.step(1).as_deref(), Some("levels.rpf@b"));
        assert_eq!(p.step(-1).as_deref(), Some("levels.rpf@a"));
        // Clamps at start
        assert_eq!(p.step(-1), None);

        // Random never repeats current cursor when len > 1
        for seed in 0..20u64 {
            let prev = p.cursor;
            let got = p.random_with_seed(seed).unwrap();
            assert_ne!(p.cursor, prev);
            assert!(p.scroll_to_cursor);
            assert!(got.starts_with("levels.rpf@"));
        }

        // Single item always picks index 0; empty list returns None
        p.filtered = vec![2];
        p.cursor = Some(0);
        assert_eq!(p.random_with_seed(42).as_deref(), Some("levels.rpf@c"));
        p.filtered.clear();
        assert!(!p.has_filtered());
        assert_eq!(p.random_with_seed(42), None);
    }

    #[test]
    fn mark_duplicate_people_variants_prefers_lod0_winner_over_larger_packed_copy() {
        let mut items = vec![
            // Packed multi-LOD copy (LOD1+LOD2): larger raw byte count than true LOD0.
            Item {
                id: "packs.rpf@1000".into(),
                name: "jacket_sample_000_full".into(),
                lname: "jacket_sample_000_full".into(),
                rtype: "dr",
                cat: Cat::People,
                bytes: 1_880_000,
                variant: false,
            },
            // True single-LOD high copy (LOD0): slightly smaller on disk, highest LOD0 detail.
            Item {
                id: "packs.rpf@2000".into(),
                name: "jacket_sample_000_full".into(),
                lname: "jacket_sample_000_full".into(),
                rtype: "dr",
                cat: Cat::People,
                bytes: 1_710_000,
                variant: false,
            },
            // Low LOD3 copy.
            Item {
                id: "packs.rpf@3000".into(),
                name: "jacket_sample_000_full".into(),
                lname: "jacket_sample_000_full".into(),
                rtype: "dr",
                cat: Cat::People,
                bytes: 420_000,
                variant: false,
            },
            // Unranked duplicate falls back cleanly to largest `bytes`.
            Item {
                id: "packs.rpf@4000".into(),
                name: "hat_sample_000_full".into(),
                lname: "hat_sample_000_full".into(),
                rtype: "dr",
                cat: Cat::People,
                bytes: 200_000,
                variant: false,
            },
            Item {
                id: "packs.rpf@5000".into(),
                name: "hat_sample_000_full".into(),
                lname: "hat_sample_000_full".into(),
                rtype: "dr",
                cat: Cat::People,
                bytes: 600_000,
                variant: false,
            },
        ];
        let mut preferred = HashMap::new();
        preferred.insert("jacket_sample_000_full".to_string(), "packs.rpf@2000".to_string());

        mark_duplicate_people_variants(&mut items, &preferred);

        assert!(items[0].variant, "larger packed multi-LOD copy must be demoted to variant");
        assert!(!items[1].variant, "true LOD0 winner must stay primary");
        assert!(items[2].variant, "LOD3 copy must be demoted to variant");
        assert!(items[3].variant, "smaller unranked copy must be demoted");
        assert!(!items[4].variant, "largest unranked copy stays primary fallback");
    }
}
