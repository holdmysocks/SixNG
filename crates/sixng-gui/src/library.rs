//! Library: the home screen. Models by category as thumbnail grids, an item
//! page with a Files panel and Export on demand, recents and favourites.
//! Map and Textures are entries too (they switch tabs).

use crate::model_picker::{Cat, Item, CATS};
use crate::model_view::ModelView;
use crate::thumbs::Thumbs;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub enum Action {
    OpenModel(String),
    ShowMap,
    ShowTextures,
    ShowAudio,
    /// queue `sixng <args>` as a job
    Job(String, Vec<String>),
    OpenJobs,
    /// the Scenes tab filtered to a character (outfit prefix)
    OpenScenes(String),
}

#[derive(Clone, PartialEq)]
enum View {
    Home,
    Category(Cat),
    Item(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExportLod {
    All,
    Level(usize),
}

impl ExportLod {
    const CHOICES: [ExportLod; 5] = [
        ExportLod::Level(0),
        ExportLod::Level(1),
        ExportLod::Level(2),
        ExportLod::Level(3),
        ExportLod::All,
    ];

    fn label(self) -> &'static str {
        match self {
            ExportLod::All => "All LODs",
            ExportLod::Level(0) => "LOD 0 (High)",
            ExportLod::Level(1) => "LOD 1 (Med)",
            ExportLod::Level(2) => "LOD 2 (Low-Med)",
            ExportLod::Level(3) => "LOD 3 (Low)",
            ExportLod::Level(_) => "LOD",
        }
    }

    fn as_option(self) -> Option<usize> {
        match self {
            ExportLod::All => None,
            ExportLod::Level(n) => Some(n),
        }
    }

    fn cli_arg(self) -> String {
        match self {
            ExportLod::All => "all".into(),
            ExportLod::Level(n) => n.to_string(),
        }
    }
}

pub struct Library {
    view: View,
    back: Vec<View>,
    search: String,
    hide_variants: bool,
    filtered: Vec<u32>,
    filter_key: (Option<Cat>, String, bool, usize),
    pub thumbs: Thumbs,
    tile: f32,
    can_render_thumbnails: bool,
    /// part ids of put-together models (animals, characters), by item id
    parts: std::collections::HashMap<String, Option<Vec<String>>>,
    /// Selected LOD level for character (`#outfit:`) exports (default: LOD 0).
    character_export_lod: ExportLod,
    /// Selected LOD level for other model exports (default: All LODs).
    model_export_lod: ExportLod,
    /// Also write Wavefront `.obj` + `.mtl` alongside `.glb` on Library exports.
    export_obj: bool,
    /// User-selectable options for assembled MLO interior exports (`sixng interior-export`).
    interior_opts: InteriorExportOptions,
    /// Async reverse ped-usage lookup for the currently viewed clothing/ped-part drawable.
    ped_users_key: Option<String>,
    ped_users: Option<Result<Vec<sixng_core::pedlook::PedUser>, String>>,
    ped_users_slot: crate::model_view::PedUsersSlot<String>,
    ped_users_show_all: bool,
}

/// Full option set for GUI `sixng interior-export` (1:1 parity with CLI flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InteriorExportOptions {
    pub all_entity_sets: bool,
    pub world: bool,
    pub portals: bool,
    pub collision: bool,
    pub probes: bool,
    pub lights: bool,
    pub textures: bool,
}

impl Default for InteriorExportOptions {
    fn default() -> Self {
        Self {
            all_entity_sets: false,
            world: false,
            portals: false,
            collision: false,
            probes: false,
            lights: true,
            textures: true,
        }
    }
}

/// Build CLI args for `sixng interior-export` (assembled MLO interior GLB/OBJ
/// with placed props, rooms, optional entity sets, world transform, portals,
/// collision, reflection probes, lights, and textures).
pub(crate) fn build_interior_export_args(
    query: &str,
    archive: &str,
    out_root: &str,
    lod: Option<usize>,
    opts: InteriorExportOptions,
    obj: bool,
) -> Vec<String> {
    let mut args = vec![
        "interior-export".into(),
        query.into(),
        "--archive".into(),
        archive.into(),
        "-o".into(),
        out_root.into(),
    ];
    if let Some(n) = lod {
        args.extend(["--lod".into(), n.to_string()]);
    }
    if opts.all_entity_sets {
        args.push("--all-entity-sets".into());
    }
    if opts.world {
        args.push("--world".into());
    }
    if opts.portals {
        args.push("--portals".into());
    }
    if opts.collision {
        args.push("--collision".into());
    }
    if opts.probes {
        args.push("--probes".into());
    }
    if !opts.lights {
        args.push("--no-lights".into());
    }
    if !opts.textures {
        args.push("--no-textures".into());
    }
    if obj {
        args.push("--obj".into());
    }
    args
}

/// Readable name from a model name: `phoenix_hi` → "Phoenix",
/// `prop_am_parking_valet_01a` → "Parking valet 01a". Game display names are
/// not decoded, so this is a best effort from the model name.
pub fn display_name(name: &str) -> String {
    if let Some(p) = crate::assemble::pretty_name(name) {
        return p;
    }
    let mut n = name.to_ascii_lowercase();
    for s in ["_hi", "_mid", "_lo"] {
        if let Some(x) = n.strip_suffix(s) {
            n = x.to_string();
        }
    }
    for p in ["prop_am_", "prop_", "p_", "veg_", "int_", "w_", "wpn_"] {
        if let Some(x) = n.strip_prefix(p) {
            n = x.to_string();
            break;
        }
    }
    let s = n.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => name.to_string(),
    }
}

/// A recents or favourites entry is the query a model was opened with: an
/// entry id, sometimes followed by what was chosen on top of it
/// (`data.rpf@12fd1010#finish=963ad5a5:9b638b47,…`, `…#look=…`). Returns
/// the entry id and a word for the choice.
pub fn query_parts(q: &str) -> (&str, Option<&'static str>) {
    let base = match q.find('#') {
        Some(i) if q[..i].contains('@') => &q[..i],
        _ => q,
    };
    let rest = &q[base.len()..];
    let extra = if rest.contains("#finish=") {
        Some("finish")
    } else if rest.contains("#look=") {
        Some("look")
    } else if rest.is_empty() {
        None
    } else {
        Some("custom")
    };
    (base, extra)
}

/// Title and subtitle of a recents or favourites entry: the item's
/// readable name (with the choice in brackets) and its model name; an
/// entry that is not in the index keeps its id as the title.
pub fn query_label(items: &[Item], q: &str) -> (String, String) {
    let (base, extra) = query_parts(q);
    match items.iter().find(|it| it.id == base) {
        Some(it) => {
            let n = display_name(&it.name);
            (extra.map_or(n.clone(), |x| format!("{n} ({x})")), it.name.clone())
        }
        None => (base.to_string(), "not in the index".to_string()),
    }
}

/// One line of text at `pos`, cut to `width` with an ellipsis.
fn text_clipped(ui: &egui::Ui, pos: egui::Pos2, text: &str, font: egui::FontId, color: egui::Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos, galley, color);
}

fn item_preview_placeholder(pending: bool) -> &'static str {
    if pending {
        "Rendering preview…"
    } else {
        "No preview — click Open in 3D viewer"
    }
}

fn cat_label(c: Cat) -> &'static str {
    CATS.iter().find(|x| x.0 == c).map(|x| x.1).unwrap_or("?")
}

/// The archive part of an entry id: "levels.rpf@1a2b" → "levels.rpf".
fn archive_of(id: &str) -> &str {
    id.split('@').next().unwrap_or(id)
}

fn dir_has_prefix_file(dir: &Path, prefix: &str) -> bool {
    let want = prefix.to_ascii_lowercase();
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| {
                        let low = n.to_ascii_lowercase();
                        low == format!("{want}.glb")
                            || low.starts_with(&format!("{want}_"))
                            || low.starts_with(&format!("{want}."))
                    })
        })
}

/// Export folder of a model under an output root, if it was exported.
pub fn export_dir(out: &Path, id: &str) -> Option<PathBuf> {
    if let Some((_, rest)) = id.split_once("#outfit:") {
        let prefix = rest.split('#').next().unwrap_or(rest);
        let sub = out
            .join("characters")
            .join(crate::model_view::export_sanitize(prefix));
        if sub.is_dir() {
            return Some(sub);
        }
        let legacy = out.join("characters");
        if dir_has_prefix_file(&legacy, prefix) {
            return Some(legacy);
        }
        return None;
    }
    let (id, member) = id
        .split_once('#')
        .map_or((id, None), |(id, member)| (id, Some(member)));
    let (a, off) = id.split_once('@')?;
    let d = out.join("models").join(sixng_core::game::index_stem(a));
    if let Some(member) = member {
        let off = u64::from_str_radix(off.trim_start_matches("0x"), 16).ok()?;
        let path = d.join(format!(
            "{}_{off:x}_member",
            crate::model_view::export_sanitize(member)
        ));
        return path.is_dir().then_some(path);
    }
    let suffix = format!("_{}", off.to_ascii_lowercase());
    std::fs::read_dir(&d)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_dir()
                && p.file_name()
                    .map_or(false, |f| f.to_string_lossy().ends_with(&suffix))
        })
}

/// Resolve the exported folder for an item in Library (checks category
/// per-model subfolders first, then legacy flat folders, then `models/`).
pub(crate) fn item_export_dir(out: &Path, id: &str, name: &str, cat: Option<Cat>) -> Option<PathBuf> {
    if id.contains("#outfit:") {
        return export_dir(out, id);
    }
    match cat {
        Some(Cat::Vehicles) => {
            let model = crate::vehicle_db::model_key(name);
            if !model.is_empty() {
                let sub = out
                    .join("vehicles")
                    .join(crate::model_view::export_sanitize(&model));
                if sub.is_dir() {
                    return Some(sub);
                }
                let legacy = out.join("vehicles");
                if dir_has_prefix_file(&legacy, &model) {
                    return Some(legacy);
                }
            }
        }
        Some(Cat::Weapons) => {
            let stem = sixng_core::weaponexport::strip_lod_stem(name);
            if !stem.is_empty() {
                let sub = out
                    .join("weapons")
                    .join(crate::model_view::export_sanitize(&stem));
                if sub.is_dir() {
                    return Some(sub);
                }
                let legacy = out.join("weapons");
                if dir_has_prefix_file(&legacy, &stem) {
                    return Some(legacy);
                }
            }
        }
        Some(Cat::Interiors) => {
            let sub = out
                .join("interiors")
                .join(crate::model_view::export_sanitize(name));
            if sub.is_dir() {
                return Some(sub);
            }
        }
        _ => {}
    }
    export_dir(out, id)
}

impl Library {
    pub fn new(game: &str, work: &str, thumb_budget_mb: u64) -> Self {
        Library {
            view: View::Home,
            back: Vec::new(),
            search: String::new(),
            hide_variants: true,
            filtered: Vec::new(),
            filter_key: (None, String::new(), true, 0),
            thumbs: Thumbs::new(game, work, thumb_budget_mb),
            tile: 150.0,
            can_render_thumbnails: false,
            parts: Default::default(),
            character_export_lod: ExportLod::Level(0),
            model_export_lod: ExportLod::All,
            export_obj: false,
            interior_opts: InteriorExportOptions::default(),
            ped_users_key: None,
            ped_users: None,
            ped_users_slot: Arc::new(std::sync::Mutex::new(None)),
            ped_users_show_all: false,
        }
    }

    pub fn show_item(&mut self, id: &str) {
        self.go(View::Item(id.to_string()));
    }

    fn go(&mut self, v: View) {
        if self.view != v {
            self.back.push(self.view.clone());
            self.view = v;
        }
    }

    pub fn idle(&self) -> bool {
        self.thumbs.queued() == 0
    }

    fn thumbnail(&mut self, ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
        if self.can_render_thumbnails {
            self.thumbs.get(ctx, id)
        } else {
            self.thumbs.get_cached(ctx, id)
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        render_state: Option<&eframe::egui_wgpu::RenderState>,
        mv: &mut ModelView,
        out_root: &str,
    ) -> Option<Action> {
        let ctx = ui.ctx().clone();
        let ws = sixng_core::export::Workspace::new(&mv.game, &mv.work);
        mv.picker.ensure_loaded(ws, mv.indexes.clone(), &ctx);
        self.can_render_thumbnails = render_state.is_some();
        if self.can_render_thumbnails {
            self.thumbs.pump(&ctx, render_state, &mv.indexes);
            if self.thumbs.queued() > 0 {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        let mut act = None;
        // header: back, breadcrumb, search
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.back.is_empty(), egui::Button::new("◀ Back"))
                .clicked()
            {
                if let Some(v) = self.back.pop() {
                    self.view = v;
                }
            }
            if ui.button("🏠 Library").clicked() {
                self.go(View::Home);
            }
            match &self.view {
                View::Category(c) => {
                    ui.label(format!("› {}", cat_label(*c)));
                }
                View::Item(id) => {
                    let title = mv.picker.items().map_or_else(|| id.clone(), |items| query_label(&items, id).0);
                    ui.label(format!("› {title}")).on_hover_text(id);
                }
                View::Home => {}
            }
            ui.separator();
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search all models (Ctrl+K)")
                    .desired_width(260.0),
            );
            if r.changed() && !self.search.is_empty() && self.view == View::Home {
                self.go(View::Category(Cat::All));
            }
            if self.can_render_thumbnails && self.thumbs.queued() > 0 {
                ui.spinner();
                ui.label(
                    egui::RichText::new(format!(
                        "rendering thumbnails ({} queued)",
                        self.thumbs.queued()
                    ))
                    .small(),
                );
            } else if self.thumbs.over_budget() {
                ui.label(egui::RichText::new("thumbnail budget full (Settings)").small());
            } else if !self.can_render_thumbnails {
                ui.label(
                    egui::RichText::new("3D thumbnails are unavailable on this renderer").small(),
                );
            }
        });
        ui.separator();
        let Some(items) = mv.picker.items() else {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                if mv.picker.status.is_empty() {
                    ui.spinner();
                }
                ui.label(&mv.picker.status);
                ui.label("The Library lists the models in the indexed archives. If nothing is indexed yet, run the setup (Settings → Run setup again) or index the archives on the Jobs page.");
                if ui.button("Open Jobs").clicked() {
                    act = Some(Action::OpenJobs);
                }
            });
            return act;
        };
        match self.view.clone() {
            View::Home => self.home(ui, &items, mv, &mut act),
            View::Category(c) => self.grid(ui, &items, c, mv),
            View::Item(id) => self.item(ui, &items, &id, mv, out_root, &mut act),
        }
        act
    }

    fn card(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        sub: &str,
        thumb: Option<egui::TextureHandle>,
    ) -> bool {
        let size = egui::vec2(200.0, 170.0);
        let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
        let vis = ui.style().interact(&r);
        let p = ui.painter();
        p.rect_filled(
            rect,
            8.0,
            if r.hovered() {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                ui.visuals().faint_bg_color
            },
        );
        let img = egui::Rect::from_min_size(
            rect.min + egui::vec2(8.0, 8.0),
            egui::vec2(size.x - 16.0, 110.0),
        );
        if let Some(t) = thumb {
            let s = t.size_vec2();
            let k = (img.width() / s.x).min(img.height() / s.y);
            let r2 = egui::Rect::from_center_size(img.center(), s * k);
            p.image(
                t.id(),
                r2,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            p.rect_filled(img, 6.0, ui.visuals().extreme_bg_color);
            let glyph = match title {
                "Map" => "🗺",
                "Textures" => "🖼",
                "Unnamed" => "❓",
                _ => "",
            };
            if !glyph.is_empty() {
                p.text(
                    img.center(),
                    egui::Align2::CENTER_CENTER,
                    glyph,
                    egui::FontId::proportional(48.0),
                    ui.visuals().weak_text_color(),
                );
            }
        }
        // both lines stay inside the card: a long name ends in an ellipsis and shows in full on hover
        let w = size.x - 20.0;
        text_clipped(ui, rect.min + egui::vec2(10.0, 126.0), title, egui::FontId::proportional(16.0), vis.text_color(), w);
        text_clipped(ui, rect.min + egui::vec2(10.0, 148.0), sub, egui::FontId::proportional(12.0), ui.visuals().weak_text_color(), w);
        let clicked = r.clicked();
        r.on_hover_text(format!("{title}\n{sub}"));
        clicked
    }

    fn home(
        &mut self,
        ui: &mut egui::Ui,
        items: &Arc<Vec<Item>>,
        mv: &mut ModelView,
        act: &mut Option<Action>,
    ) {
        let ctx = ui.ctx().clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            let logo = crate::banner(&ctx);
            let s = logo.size_vec2();
            ui.image((logo.id(), s * (64.0 / s.y)));
            ui.add_space(6.0);
            ui.heading("Browse");
            ui.horizontal_wrapped(|ui| {
                for (c, label) in CATS.iter().copied() {
                    if c == Cat::All || c == Cat::Unnamed {
                        continue;
                    }
                    // first non-variant item of the category as the cover
                    let cover = items
                        .iter()
                        .find(|it| it.cat == c && !it.variant)
                        .map(|it| it.id.clone());
                    let thumb = cover.and_then(|id| self.thumbnail(&ctx, &id));
                    if self.card(ui, label, &format!("{} models", mv.picker.count(c)), thumb) {
                        self.go(View::Category(c));
                    }
                }
                if self.card(ui, "Map", "2D and 3D map", None) {
                    *act = Some(Action::ShowMap);
                }
                if self.card(ui, "Textures", "every texture store", None) {
                    *act = Some(Action::ShowTextures);
                }
                if self.card(ui, "Audio", "sound banks: play and export", None) {
                    *act = Some(Action::ShowAudio);
                }
                if self.card(
                    ui,
                    "Unnamed",
                    &format!(
                        "{} models without a recovered name",
                        mv.picker.count(Cat::Unnamed)
                    ),
                    None,
                ) {
                    self.go(View::Category(Cat::Unnamed));
                }
            });
            for (title, ids) in [
                ("Recently opened", mv.picker.recents().to_vec()),
                ("Favourites", mv.picker.favourites().to_vec()),
            ] {
                if ids.is_empty() {
                    continue;
                }
                ui.add_space(10.0);
                ui.heading(title);
                ui.horizontal_wrapped(|ui| {
                    for id in ids.iter().take(12) {
                        // an entry is the query the model was opened with (`…#finish=…`): name it by its item
                        let (title, sub) = query_label(&items, id);
                        let t = self.thumbnail(&ctx, query_parts(id).0);
                        if self.card(ui, &title, &sub, t) {
                            self.go(View::Item(id.clone()));
                        }
                    }
                });
            }
        });
    }

    fn refilter(&mut self, items: &[Item], c: Cat) {
        let key = (
            Some(c),
            self.search.clone(),
            self.hide_variants,
            items.len(),
        );
        if key == self.filter_key {
            return;
        }
        let terms: Vec<String> = self
            .search
            .to_ascii_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        self.filtered = items
            .iter()
            .enumerate()
            .filter(|(_, it)| c == Cat::All || it.cat == c)
            .filter(|(_, it)| !self.hide_variants || !it.variant)
            .filter(|(_, it)| {
                terms
                    .iter()
                    .all(|t| it.lname.contains(t.as_str()) || it.id.contains(t.as_str()))
            })
            .map(|(i, _)| i as u32)
            .collect();
        self.filter_key = key;
    }

    fn grid(&mut self, ui: &mut egui::Ui, items: &Arc<Vec<Item>>, c: Cat, mv: &mut ModelView) {
        self.refilter(items, c);
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.heading(cat_label(c));
            ui.label(format!("{} models", self.filtered.len()));
            ui.checkbox(&mut self.hide_variants, "hide LOD copies");
            ui.add(egui::Slider::new(&mut self.tile, 100.0..=260.0).text("tile size"));
        });
        if c == Cat::Vehicles {
            ui.label(egui::RichText::new("Names come from the model names; the game's display names are not decoded yet.").small().weak());
        }
        let tile = self.tile;
        let cols = ((ui.available_width() + 8.0) / (tile + 8.0))
            .floor()
            .max(1.0) as usize;
        let rows = self.filtered.len().div_ceil(cols);
        let row_h = tile + 40.0;
        let mut open = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show_rows(ui, row_h, rows, |ui, range| {
                for r in range {
                    ui.horizontal(|ui| {
                        for k in 0..cols {
                            let Some(&i) = self.filtered.get(r * cols + k) else {
                                break;
                            };
                            let it = &items[i as usize];
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(tile, row_h - 8.0),
                                egui::Sense::click(),
                            );
                            let p = ui.painter();
                            p.rect_filled(
                                rect,
                                6.0,
                                if resp.hovered() {
                                    ui.visuals().widgets.hovered.bg_fill
                                } else {
                                    ui.visuals().faint_bg_color
                                },
                            );
                            let img = egui::Rect::from_min_size(
                                rect.min + egui::vec2(4.0, 4.0),
                                egui::vec2(tile - 8.0, tile - 8.0),
                            );
                            match self.thumbnail(&ctx, &it.id) {
                                Some(t) => {
                                    p.image(
                                        t.id(),
                                        img,
                                        egui::Rect::from_min_max(
                                            egui::pos2(0.0, 0.0),
                                            egui::pos2(1.0, 1.0),
                                        ),
                                        egui::Color32::WHITE,
                                    );
                                }
                                None => {
                                    p.rect_filled(img, 4.0, ui.visuals().extreme_bg_color);
                                    let msg = if self.thumbs.is_pending(&it.id) {
                                        "…"
                                    } else {
                                        "no preview"
                                    };
                                    p.text(
                                        img.center(),
                                        egui::Align2::CENTER_CENTER,
                                        msg,
                                        egui::FontId::proportional(12.0),
                                        ui.visuals().weak_text_color(),
                                    );
                                }
                            }
                            let fav = if mv.picker.is_favourite(&it.id) {
                                "★ "
                            } else {
                                ""
                            };
                            text_clipped(ui, egui::pos2(rect.min.x + 6.0, img.max.y + 4.0), &format!("{fav}{}", display_name(&it.name)), egui::FontId::proportional(13.0), ui.visuals().text_color(), tile - 12.0);
                            text_clipped(ui, egui::pos2(rect.min.x + 6.0, img.max.y + 20.0), &it.name, egui::FontId::proportional(10.0), ui.visuals().weak_text_color(), tile - 12.0);
                            if resp
                                .on_hover_text(format!("{}\n{}", it.name, it.id))
                                .clicked()
                            {
                                open = Some(it.id.clone());
                            }
                        }
                    });
                }
            });
        if let Some(id) = open {
            self.go(View::Item(id));
        }
    }

    fn item(
        &mut self,
        ui: &mut egui::Ui,
        items: &Arc<Vec<Item>>,
        id: &str,
        mv: &mut ModelView,
        out_root: &str,
        act: &mut Option<Action>,
    ) {
        let ctx = ui.ctx().clone();
        // `id` may be a query with a choice on top (`…#finish=…`): the item, its parts and its thumbnail go by the entry id
        let query = id;
        let id = query_parts(query).0;
        let it = items.iter().find(|it| it.id == id);
        let name = it.map(|i| i.name.clone()).unwrap_or_else(|| id.to_string());
        let parts = self
            .parts
            .entry(id.to_string())
            .or_insert_with(|| {
                crate::model_view::assembly_ids(
                    &sixng_core::export::Workspace::new(&mv.game, &mv.work),
                    &mv.indexes,
                    id,
                )
            })
            .clone();
        // follow the parts chosen in the viewer, when it shows this model
        let parts = mv.selected_parts(id).or(parts);
        ui.horizontal_top(|ui| {
            let t = self.thumbnail(&ctx, id);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(320.0, 320.0), egui::Sense::hover());
            match t {
                Some(t) => {
                    ui.painter().image(t.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                }
                None => {
                    ui.painter().rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
                    let msg = item_preview_placeholder(self.thumbs.is_pending(id));
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        msg,
                        egui::FontId::proportional(13.0),
                        ui.visuals().weak_text_color(),
                    );
                }
            }
            ui.vertical(|ui| {
                ui.heading(display_name(&name));
                ui.label(egui::RichText::new(&name).monospace());
                egui::Grid::new("item_info").num_columns(2).show(ui, |ui| {
                    ui.label("Entry");
                    ui.label(egui::RichText::new(id).monospace());
                    ui.end_row();
                    if let Some(it) = it {
                        ui.label("Category");
                        ui.label(cat_label(it.cat));
                        ui.end_row();
                        ui.label("Type");
                        ui.label(match it.rtype {
                            "ft" if crate::assemble::is_animal(&it.lname) => "animal (put together from its parts)",
                            "ft" => "fragment (skinned / breakable)",
                            "outfit" => "character (default outfit put together from its parts)",
                            _ => "drawable",
                        });
                        ui.end_row();
                        ui.label("Size");
                        ui.label(crate::human(it.bytes));
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("🧊 Open in 3D viewer").clicked() {
                        *act = Some(Action::OpenModel(query.to_string()));
                    }
                    if let Some((_, p)) = id.split_once("#outfit:") {
                        if ui.button("🎬 Open in scenes").on_hover_text("The Scenes tab, filtered to every cutscene with this character in the cast").clicked() {
                            *act = Some(Action::OpenScenes(p.split('#').next().unwrap_or(p).to_string()));
                        }
                    }
                    let fav = mv.picker.is_favourite(id);
                    if ui.button(if fav { "★ Favourite" } else { "☆ Add to favourites" }).clicked() {
                        mv.picker.toggle_favourite(id);
                    }
                });
                // A character exports as one rigged GLB of the outfit and body shape the viewer shows
                // (`sixng outfit`), not as its own default parts, one file each: those leave out the
                // clothes the outfit takes from shared items, the tints and the body shape.
                if id.contains("#outfit:") {
                    ui.horizontal_wrapped(|ui| {
                        let hover = if mv.shows_look_of(id) {
                            format!("Queues a job: the outfit, body shape, face variant, pose, facial expressions, animation clip and active strand hair shown in the 3D viewer as a rigged GLB (glTF + textures) in {out_root}/characters/<character>/ at the selected LOD level")
                        } else {
                            format!("Queues a job: the character's first outfit in its own body-shape preset as a rigged GLB (glTF + textures) in {out_root}/characters/<character>/ at the selected LOD level. Open it in the 3D viewer to pick another outfit, body shape, pose, expression, clip or hair first.")
                        };
                        if ui.button("⬇ Export (glTF + textures)").on_hover_text(hover).clicked() {
                            if let Some((file, args)) = mv.outfit_export(id, out_root, self.character_export_lod.as_option(), self.export_obj) {
                                *act = Some(Action::Job(format!("export {file}"), args));
                            }
                        }
                        egui::ComboBox::from_id_salt("char_export_lod")
                            .selected_text(self.character_export_lod.label())
                            .width(120.0)
                            .show_ui(ui, |ui| {
                                for choice in ExportLod::CHOICES {
                                    ui.selectable_value(&mut self.character_export_lod, choice, choice.label());
                                }
                            })
                            .response
                            .on_hover_text("LOD level to export (0 = highest detail, 3 = lowest poly for older engines; All LODs writes one GLB per available level).");
                        ui.checkbox(&mut self.export_obj, "+ OBJ")
                            .on_hover_text("Also write Wavefront .obj + .mtl beside the GLB (mesh and materials only; OBJ has no skeleton or animation).");
                        ui.checkbox(&mut mv.export_raw_textures, "+ Raw tex")
                            .on_hover_text("Also save original unbaked mip-0 source textures into raw_textures/ beside the exported model (--raw-textures).");
                        crate::model_view::tex_format_combo_ui(ui, "lib_char_export_tex_fmt", &mut mv.export_tex_png, &mut mv.export_tex_dds);
                        crate::model_view::bake_res_combo_ui(ui, "lib_char_export_bake_res", &mut mv.export_bake_res);
                        crate::model_view::outfit_export_options_ui(
                            ui,
                            "lib_char_export",
                            &mut mv.export_rig_mode,
                            &mut mv.export_cloth,
                            &mut mv.export_hair_abc,
                        );
                    });
                } else if it.is_some_and(|i| i.cat == Cat::Vehicles) && {
                    let _ = mv.vehicles.get(&mv.game, &mv.work, ui.ctx());
                    mv.can_vehicle_export(&name)
                } {
                    ui.horizontal_wrapped(|ui| {
                        let hover = if mv.shows_vehicle(&name) {
                            format!("Queues a job: the assembled vehicle as shown in the 3D viewer (configuration, parts, paint, wheels, brakes and livery) as a rigged GLB (glTF + textures) in {out_root}/vehicles/<vehicle>/ at the selected LOD level")
                        } else {
                            format!("Queues a job: the assembled vehicle (configuration 1 with its parts, wheels, brakes and paint) as a rigged GLB (glTF + textures) in {out_root}/vehicles/<vehicle>/ at the selected LOD level. Open it in the 3D viewer to pick another configuration, parts, paint, wheels or livery first.")
                        };
                        if ui.button("⬇ Export (glTF + textures)").on_hover_text(hover).clicked() {
                            if let Some((file, args)) = mv.vehicle_export(id, &name, out_root, self.model_export_lod.as_option(), self.export_obj) {
                                *act = Some(Action::Job(format!("export {file}"), args));
                            }
                        }
                        egui::ComboBox::from_id_salt("veh_export_lod")
                            .selected_text(self.model_export_lod.label())
                            .width(120.0)
                            .show_ui(ui, |ui| {
                                for choice in ExportLod::CHOICES {
                                    ui.selectable_value(&mut self.model_export_lod, choice, choice.label());
                                }
                            })
                            .response
                            .on_hover_text("LOD level to export (0 = highest detail / _hi, 3 = lowest poly; All LODs writes one GLB per available level).");
                        ui.checkbox(&mut self.export_obj, "+ OBJ")
                            .on_hover_text("Also write Wavefront .obj + .mtl beside the GLB (mesh and materials only; OBJ has no skeleton or animation).");
                        ui.checkbox(&mut mv.export_raw_textures, "+ Raw tex")
                            .on_hover_text("Also save original unbaked mip-0 source textures into raw_textures/ beside the exported model (--raw-textures).");
                        crate::model_view::tex_format_combo_ui(ui, "lib_veh_export_tex_fmt", &mut mv.export_tex_png, &mut mv.export_tex_dds);
                        crate::model_view::bake_res_combo_ui(ui, "lib_veh_export_bake_res", &mut mv.export_bake_res);
                    });
                } else {
                if it.is_some_and(|i| i.cat == Cat::Interiors) {
                    ui.horizontal_wrapped(|ui| {
                        let hover = format!(
                            "Queues `sixng interior-export`: exports the full assembled MLO interior (shell + all placed room props at their exact transforms) to {out_root}/interiors/<name>/"
                        );
                        if ui.button("🏠 Export Assembled Interior (GLB + props)").on_hover_text(hover).clicked() {
                            let arch = archive_of(id);
                            let args = build_interior_export_args(
                                &name,
                                arch,
                                out_root,
                                self.model_export_lod.as_option(),
                                self.interior_opts,
                                self.export_obj,
                            );
                            *act = Some(Action::Job(format!("export interior {name}"), args));
                        }
                        ui.checkbox(&mut self.interior_opts.all_entity_sets, "+ entity sets")
                            .on_hover_text("Include all optional MLO entity sets under separate EntitySet_* nodes (--all-entity-sets)");
                        ui.checkbox(&mut self.interior_opts.world, "world space")
                            .on_hover_text("Place the assembled interior at its world transform instead of local origin (--world)");
                        ui.checkbox(&mut self.interior_opts.portals, "+ portals")
                            .on_hover_text("Include translucent MLO portal quads under a Portals scene node (--portals)");
                        ui.checkbox(&mut self.interior_opts.collision, "+ collision")
                            .on_hover_text("Include linked interior physics collision mesh under a Collision scene node (--collision)");
                        ui.checkbox(&mut self.interior_opts.probes, "+ probes")
                            .on_hover_text("Include translucent room reflection-probe boxes under ReflectionProbes (--probes)");
                        ui.checkbox(&mut self.interior_opts.lights, "lights")
                            .on_hover_text("Include MLO punctual lights (KHR_lights_punctual); uncheck to pass --no-lights");
                        ui.checkbox(&mut self.interior_opts.textures, "textures")
                            .on_hover_text("Decode and write PNG textures; uncheck for fast geometry-only export (--no-textures)");
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    let (ids, hover) = match &parts {
                        Some(p) => (p.join(","), format!("Queues a job: extract the {} parts to {out_root} at the selected LOD level (one glTF each, in the same bind pose, so they line up when imported together)", p.len())),
                        None => (id.to_string(), format!("Queues a job: extract to {out_root} at the selected LOD level")),
                    };
                    if ui.button("⬇ Export (glTF + textures)").on_hover_text(hover).clicked() {
                        let first = parts.as_ref().and_then(|p| p.first().cloned()).unwrap_or_else(|| id.to_string());
                        let tex_arg = crate::model_view::tex_cli_arg(mv.export_tex_png, mv.export_tex_dds);
                        let mut args = vec!["extract".into(), archive_of(&first).into(), "--id".into(), ids, "-o".into(), out_root.into(), "--tex".into(), tex_arg.into()];
                        args.extend(["--lod".into(), self.model_export_lod.cli_arg()]);
                        args.extend(mv.extract_extra_args(id, &name));
                        if self.export_obj {
                            args.push("--obj".into());
                        }
                        if mv.export_raw_textures {
                            args.push("--raw-textures".into());
                        }
                        if let Some(br) = crate::model_view::bake_res_cli_arg(mv.export_bake_res) {
                            args.extend(["--bake-res".into(), br.into()]);
                        }
                        *act = Some(Action::Job(format!("export {name}"), args));
                    }
                    egui::ComboBox::from_id_salt("model_export_lod")
                        .selected_text(self.model_export_lod.label())
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for choice in [ExportLod::All, ExportLod::Level(0), ExportLod::Level(1), ExportLod::Level(2), ExportLod::Level(3)] {
                                ui.selectable_value(&mut self.model_export_lod, choice, choice.label());
                            }
                        })
                        .response
                        .on_hover_text("LOD level to export (0 = highest detail, 3 = lowest poly for older engines; All LODs exports every available LOD).");
                    ui.checkbox(&mut self.export_obj, "+ OBJ")
                        .on_hover_text("Also write Wavefront .obj + .mtl beside each exported .glb (mesh and materials only).");
                    ui.checkbox(&mut mv.export_raw_textures, "+ Raw tex")
                        .on_hover_text("Also save original unbaked mip-0 source textures into raw_textures/ beside the exported model (--raw-textures).");
                    crate::model_view::tex_format_combo_ui(ui, "lib_model_export_tex_fmt", &mut mv.export_tex_png, &mut mv.export_tex_dds);
                    crate::model_view::bake_res_combo_ui(ui, "lib_model_export_bake_res", &mut mv.export_bake_res);
                    let is_standalone_ped = it.is_some_and(|i| i.cat == Cat::People)
                        || sixng_core::outfit::is_ped_part(&name)
                        || mv.loaded.as_ref().is_some_and(|l| l.is_ped_piece() && l.source.contains(id));
                    if is_standalone_ped {
                        crate::model_view::rig_mode_combo_ui(
                            ui,
                            "lib_model_export_rig_mode",
                            &mut mv.export_rig_mode,
                        );
                    }
                });
                }
            });
        });
        if !id.contains("#outfit:")
            && !mv.game.is_empty()
            && !name.is_empty()
            && it.is_none_or(|i| matches!(i.cat, Cat::People | Cat::Props | Cat::Unnamed))
        {
            if let Some((done_key, res)) = self.ped_users_slot.lock().unwrap().take() {
                if done_key == name {
                    self.ped_users = Some(res);
                }
            }
            if self.ped_users_key.as_deref() != Some(name.as_str()) {
                self.ped_users_key = Some(name.clone());
                self.ped_users = None;
                self.ped_users_show_all = false;
                let game = PathBuf::from(&mv.game);
                let slot = self.ped_users_slot.clone();
                let ctx_bg = ctx.clone();
                let req = name.clone();
                std::thread::spawn(move || {
                    let res = sixng_core::pedlook::peds_using_drawable(&game, &req);
                    *slot.lock().unwrap() = Some((req, res));
                    ctx_bg.request_repaint();
                });
            }
            let is_people = it.is_some_and(|i| i.cat == Cat::People);
            match &self.ped_users {
                None => {
                    if is_people {
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Checking which peds use this piece …");
                        });
                    }
                    ctx.request_repaint();
                }
                Some(Err(e)) => {
                    if is_people {
                        ui.separator();
                        ui.weak(format!("Ped usage lookup unavailable: {e}"));
                    }
                }
                Some(Ok(peds)) if peds.is_empty() => {
                    if is_people {
                        ui.separator();
                        ui.weak("No ped wardrobe references this drawable directly.");
                    }
                }
                Some(Ok(peds)) => {
                    ui.separator();
                    let summary = crate::model_view::ped_users_summary(peds);
                    let mut open_ped = None;
                    egui::CollapsingHeader::new(format!("Used by {summary}"))
                        .id_salt(("lib_ped_users", &name))
                        .default_open(true)
                        .show(ui, |ui| {
                            open_ped = crate::model_view::ped_users_links_ui(
                                ui,
                                ("lib_ped_users_scroll", &name),
                                peds,
                                &mut self.ped_users_show_all,
                                180.0,
                            );
                        });
                    if let Some(ped) = open_ped {
                        *act = Some(Action::OpenModel(ped));
                    }
                }
            }
        }
        ui.separator();
        ui.heading("Files");
        let direct_dir = item_export_dir(Path::new(out_root), id, &name, it.map(|i| i.cat));
        if let Some(p) = &parts {
            if let Some(dir) = &direct_dir {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(dir.display().to_string()).monospace());
                    if ui
                        .small_button(format!("Show in {}", crate::FILE_MANAGER))
                        .clicked()
                    {
                        crate::open_path(dir);
                    }
                    if ui.small_button("Copy path").clicked() {
                        ui.ctx().copy_text(dir.display().to_string());
                    }
                });
            }
            ui.label(format!("Put together from {} parts:", p.len()));
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    egui::Grid::new("item_parts")
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            for pid in p {
                                let pname = items
                                    .iter()
                                    .find(|i| &i.id == pid)
                                    .map(|i| i.name.clone())
                                    .unwrap_or_else(|| pid.clone());
                                ui.label(egui::RichText::new(&pname).monospace());
                                match export_dir(Path::new(out_root), pid) {
                                    Some(dir) => {
                                        if ui
                                            .small_button(format!(
                                                "Show in {}",
                                                crate::FILE_MANAGER
                                            ))
                                            .clicked()
                                        {
                                            crate::open_path(&dir);
                                        }
                                        if ui.small_button("Copy path").clicked() {
                                            ui.ctx().copy_text(dir.display().to_string());
                                        }
                                    }
                                    None => {
                                        ui.weak("not exported yet");
                                        ui.label("");
                                    }
                                }
                                ui.end_row();
                            }
                        });
                });
            return;
        }
        match direct_dir {
            None => {
                ui.label(format!("Not exported yet to {out_root}. Use Export above; the files appear here when the job finishes."));
            }
            Some(dir) => {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(dir.display().to_string()).monospace());
                    if ui
                        .small_button(format!("Show in {}", crate::FILE_MANAGER))
                        .clicked()
                    {
                        crate::open_path(&dir);
                    }
                    if ui.small_button("Copy path").clicked() {
                        ui.ctx().copy_text(dir.display().to_string());
                    }
                });
                let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
                    .map(|rd| {
                        rd.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_file())
                            .collect()
                    })
                    .unwrap_or_default();
                files.sort();
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        egui::Grid::new("item_files")
                            .num_columns(4)
                            .striped(true)
                            .show(ui, |ui| {
                                for f in files {
                                    let n = f
                                        .file_name()
                                        .map(|x| x.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    ui.label(egui::RichText::new(&n).monospace());
                                    ui.label(crate::human(
                                        std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0),
                                    ));
                                    if ui.small_button("Open").clicked() {
                                        crate::open_path(&f);
                                    }
                                    if ui.small_button("Show").clicked() {
                                        crate::reveal(&f);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.label(egui::RichText::new("Textures referenced by the model are in the output's textures/ folder (see model.json).").small().weak());
            }
        }
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;

    fn item(id: &str, name: &str) -> Item {
        Item { id: id.into(), name: name.into(), lname: name.to_ascii_lowercase(), rtype: "dr", cat: Cat::Weapons, bytes: 0, variant: false }
    }

    #[test]
    fn a_recents_entry_is_named_by_its_item_not_by_its_query() {
        assert_eq!(query_parts("data.rpf@12fd1010"), ("data.rpf@12fd1010", None));
        assert_eq!(query_parts("data.rpf@12fd1010#finish=963ad5a5:9b638b47,74e3d185:0b55a901"), ("data.rpf@12fd1010", Some("finish")));
        assert_eq!(query_parts("packs.rpf@c7d48010#look=aa:bb"), ("packs.rpf@c7d48010", Some("look")));
        assert_eq!(query_parts("data.rpf@1#other=1"), ("data.rpf@1", Some("custom")));
        // an outfit id has its `#` before any `@`: it is not a suffix
        assert_eq!(query_parts("packs#outfit:player_story000_00"), ("packs#outfit:player_story000_00", None));
        let items = [item("data.rpf@12fd1010", "w_pi_duke_01")];
        assert_eq!(query_label(&items, "data.rpf@12fd1010#finish=963ad5a5:9b638b47"), ("Pi duke 01 (finish)".to_string(), "w_pi_duke_01".to_string()));
        assert_eq!(query_label(&items, "data.rpf@12fd1010").0, "Pi duke 01");
        assert_eq!(query_label(&items, "data.rpf@12495010#finish=1:2"), ("data.rpf@12495010".to_string(), "not in the index".to_string()));
    }

    #[test]
    fn build_interior_export_args_preserves_all_options() {
        let opts = InteriorExportOptions {
            all_entity_sets: true,
            world: true,
            portals: true,
            collision: true,
            probes: true,
            lights: false,
            textures: false,
        };
        let args = build_interior_export_args(
            "int_delights_shell",
            "levels",
            "/tmp/out",
            Some(1),
            opts,
            true,
        );
        assert_eq!(args[0], "interior-export");
        assert_eq!(args[1], "int_delights_shell");
        let val = |flag: &str| args.iter().position(|x| x == flag).map(|i| args[i + 1].as_str());
        assert_eq!(val("--archive"), Some("levels"));
        assert_eq!(val("-o"), Some("/tmp/out"));
        assert_eq!(val("--lod"), Some("1"));
        assert!(args.iter().any(|x| x == "--all-entity-sets"));
        assert!(args.iter().any(|x| x == "--world"));
        assert!(args.iter().any(|x| x == "--portals"));
        assert!(args.iter().any(|x| x == "--collision"));
        assert!(args.iter().any(|x| x == "--probes"));
        assert!(args.iter().any(|x| x == "--no-lights"));
        assert!(args.iter().any(|x| x == "--no-textures"));
        assert!(args.iter().any(|x| x == "--obj"));

        // Default options omit negative flags (--no-lights / --no-textures) and opt-in layers.
        let def_args = build_interior_export_args(
            "int_delights_shell",
            "levels",
            "/tmp/out",
            None,
            InteriorExportOptions::default(),
            false,
        );
        assert!(!def_args.iter().any(|x| x == "--no-lights" || x == "--no-textures" || x == "--portals" || x == "--collision" || x == "--probes"));
    }

    #[test]
    fn item_preview_placeholder_explains_pending_and_missing_states() {
        assert!(item_preview_placeholder(true).contains("Rendering"));
        assert!(item_preview_placeholder(false).contains("Open in 3D viewer"));
    }

    #[test]
    fn item_export_dir_prefers_per_model_subfolders_with_legacy_fallback() {
        let root = std::env::temp_dir().join(format!(
            "sixng_lib_export_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let chars_flat = root.join("characters");
        std::fs::create_dir_all(&chars_flat).unwrap();
        std::fs::write(chars_flat.join("cs_sample_outfit1.glb"), b"glb").unwrap();
        assert_eq!(
            item_export_dir(&root, "packs.rpf#outfit:cs_sample", "cs_sample", Some(Cat::People)),
            Some(chars_flat.clone())
        );

        let chars_sub = chars_flat.join("cs_sample");
        std::fs::create_dir_all(&chars_sub).unwrap();
        assert_eq!(
            item_export_dir(&root, "packs.rpf#outfit:cs_sample", "cs_sample", Some(Cat::People)),
            Some(chars_sub)
        );

        let veh_sub = root.join("vehicles").join("phoenix");
        std::fs::create_dir_all(&veh_sub).unwrap();
        assert_eq!(
            item_export_dir(&root, "levels.rpf@1234", "phoenix_hi", Some(Cat::Vehicles)),
            Some(veh_sub)
        );

        let wpn_sub = root.join("weapons").join("w_pi_duke_01");
        std::fs::create_dir_all(&wpn_sub).unwrap();
        assert_eq!(
            item_export_dir(&root, "data.rpf@5678", "w_pi_duke_01_hi", Some(Cat::Weapons)),
            Some(wpn_sub)
        );

        std::fs::remove_dir_all(&root).unwrap();
    }
}
