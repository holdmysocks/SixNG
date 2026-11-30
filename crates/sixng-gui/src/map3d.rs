#![allow(dead_code)]
//! 3D map: a streamed fly-through of the placed models.
//!
//! Entities come from the baked map (`work/map/entities.bin`, see mapbake),
//! bucketed by LOD level, LOD distance and size so a visibility update only
//! visits entities that can be in range. The camera picks entities by LOD
//! band (HD near, then LOD and SLOD1-4 further out), drops props/vegetation
//! by the density setting, anything smaller than the screen-size cut (raised
//! automatically to stay in the triangle and draw-call budget) and anything
//! outside the (widened) view frustum, and draws one GPU model per placed
//! model id with all its instances. Beyond the near ring, placements can
//! instead come from map cells (`map_cells`): one LOD level's placements in
//! one square of the map, merged into a few draws.
//!
//! Models are exported on demand into `work/gui_cache` (same cache as the
//! model viewer) by worker threads, on-screen, big and near first, and
//! evicted least-recently-used. Textures stream: a model first loads with
//! 64 px textures (from reduced copies in `<cache>/lowtex`), then reloads
//! sharper as the camera comes closer. The whole map stays visible through
//! the far field (`world3d`): a quadtree of the baked heights with the 2D
//! map tiles as colour. Overlays: roads and lights as lines, and draggable
//! minimap / stats / inspect windows.
use crate::glb;
use crate::map2d::{self, centre_radius, MapData};
use crate::mapbake::{rflag_names, EntRec, KIND_NAMES, RF_BBOX_UNKNOWN, RF_HIDE};
use crate::mem;
use crate::model_view;
use crate::render3d::{self, Camera, GpuModel, Instance, LineV, Look, Renderer3D};
#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
use crate::render3d_metal4::{GpuModel4, Renderer3D4};
use crate::world3d::{self, World};
use eframe::egui::{self, Color32, Pos2, Stroke};
use eframe::egui_wgpu::{self, wgpu};
use glam::{Mat4, Vec3};
use sixng_core::export::{ExportOptions, Workspace};
use sixng_core::scan::ArchiveIndex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;

pub const LOD_NAMES: [&str; 6] = ["HD", "LOD", "SLOD1", "SLOD2", "SLOD3", "SLOD4"];

/// RAGE (Z-up) -> glTF/renderer (Y-up).
pub fn gl(p: [f32; 3]) -> Vec3 {
    Vec3::new(p[0], p[2], -p[1])
}
/// Renderer (Y-up) -> RAGE (Z-up).
pub fn rage(v: Vec3) -> [f32; 3] {
    [v.x, -v.z, v.y]
}

enum Slot {
    /// `tex`: texture size cap it was loaded with (u32::MAX = untextured).
    Ready {
        gm: GpuModel,
        used: u64,
        tris: usize,
        tex: u32,
    },
    Failed(String),
}

#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
enum Slot4 {
    Ready {
        gm: GpuModel4,
        used: u64,
        tris: usize,
        tex: u32,
    },
    Failed(String),
}

struct Req {
    model: u32,
    id: String,
    prio: f32,
    /// True when the model is already resident and only its textures need
    /// upgrading in place (skips binary geometry read and VB/IB upload).
    upgrade: bool,
}

struct Shared {
    queue: Mutex<Vec<Req>>,
    cv: Condvar,
    inflight: Mutex<HashSet<u32>>,
    stop: AtomicBool,
    /// Results sent by workers but not yet uploaded.
    unread: AtomicUsize,
    /// Texture budget used up or RAM over the soft cap: workers load 64 px.
    tex_over: AtomicBool,
    /// RAM over the hard cap: workers skip loads entirely.
    hard: AtomicBool,
    /// The device takes BC textures: workers block-compress what they load.
    bc: AtomicBool,
}

enum RawLoad {
    Model(glb::Model),
    Textures(glb::ModelTextures),
}

/// (model, texture size cap used, result)
type LoadResult = (u32, u32, Result<WorkerResult, String>);
type RawLoadResult = (u32, u32, Result<RawLoad, String>);

enum WorkerResult {
    Wgpu(Loaded),
    WgpuTex(crate::render3d::PreparedTextures),
    Cpu(glb::Model),
}

/// A model loaded and uploaded by a worker: the frame only books it in.
struct Loaded {
    gm: GpuModel,
    /// Texture keys with their GPU bytes.
    keys: Vec<(String, usize)>,
    tris: usize,
    /// Geometry and texture bytes, meshes / materials / images, upload ms.
    vb: usize,
    tb: usize,
    nm: (usize, usize, usize),
    up_ms: f32,
}

/// GPU objects shared with the workers: device, queue and upload state.
#[derive(Clone)]
struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    up: crate::render3d::Uploader,
}

/// Texture cache (key -> texture, shared between models and with the workers).
type TexCache = Arc<Mutex<HashMap<String, crate::render3d::Tex>>>;

/// Marks a table watchdog site when dropped (see gpu_draw::watch).
struct Watch(usize, usize);

impl Drop for Watch {
    fn drop(&mut self) {
        crate::gpu_draw::watch::at(self.0, self.1);
    }
}

/// Detail settings (the "detail" slider sets them all; each can be tuned).
#[derive(Clone, PartialEq)]
pub struct Detail {
    /// Upper distance of each LOD band: HD, LOD, SLOD1..4 (m).
    pub radii: [f32; 6],
    /// Fraction of props / vegetation kept (0..1).
    pub prop_density: f32,
    pub veg_density: f32,
    /// Skip entities whose bbox radius / distance is below this (screen-size cull).
    pub min_size: f32,
    /// Drawable LOD file used for every model (0 = model.glb).
    pub drawable_lod: usize,
    pub max_tex: u32,
    pub textures: bool,
    /// Most LOD-level placements have no linked model yet (unresolved
    /// archetype hashes), so keep large HD models out to the LOD band and
    /// skip the LOD level instead.
    pub hd_fallback: bool,
}

impl Detail {
    pub fn from_level(d: f32) -> Self {
        let d = d.clamp(0.0, 1.0);
        let hd = 150.0 + 450.0 * d;
        const GB: u64 = 1 << 30;
        let vram = mem::gpu_vram_total().unwrap_or(0);
        let max_tex = if vram >= 12 * GB {
            if d > 0.7 {
                2048
            } else if d >= 0.3 {
                1024
            } else {
                512
            }
        } else if vram >= 8 * GB {
            if d > 0.7 {
                1024
            } else if d >= 0.3 {
                512
            } else {
                256
            }
        } else if d > 0.7 {
            512
        } else {
            256
        };
        Detail {
            radii: [hd, hd * 3.5, hd * 8.0, hd * 14.0, hd * 20.0, hd * 28.0],
            prop_density: 0.25 + 0.75 * d,
            veg_density: 0.15 + 0.85 * d,
            min_size: 0.012 - 0.009 * d,
            drawable_lod: 0,
            max_tex,
            textures: true,
            hd_fallback: false,
        }
    }
}

/// Rockstar-authored default lower distance (m, at unit LOD scale k = 1.0) per LOD tier
/// when `child_lod_dist <= 0`. Matches retail medians across 119k LOD/SLOD placements.
pub const NATIVE_LO: [f32; 6] = [0.0, 130.0, 450.0, 1000.0, 2000.0, 6000.0];
/// Rockstar-authored default upper distance (m, at unit LOD scale k = 1.0) per LOD tier
/// when `lod_dist <= 0`.
pub const NATIVE_HI: [f32; 6] = [175.0, 450.0, 1100.0, 2200.0, 6500.0, 22000.0];
/// Maximum horizon draw distance (m) so SLOD4 (authored out to ~23 km) is never clipped.
pub const MAX_DRAW_DIST: f32 = 25_000.0;

/// Screen-size cull threshold per LOD level: keeps SLOD2..SLOD4 district and horizon
/// meshes visible at all distances while trimming distant small HD/LOD1 objects.
pub fn lod_min_size(min_size: f32, lod: usize) -> f32 {
    if lod >= 3 {
        0.0
    } else if lod == 2 {
        min_size * 0.35
    } else {
        min_size
    }
}

/// `[lo, hi)` draw range (m, at unit LOD scale `k = 1.0`) for an unlinked placement.
/// When `d.hd_fallback` is false (default), honors GTA's native 6-tier
/// `[child_lod_dist, lod_dist]` hierarchy (`HD -> LOD1 -> SLOD1 -> SLOD2 -> SLOD3 -> SLOD4`).
pub fn band_unit(e: &EntRec, rad: f32, d: &Detail, own_only: bool) -> (f32, f32) {
    let l = e.lod.min(5) as usize;
    let k = (d.radii[0] / 330.0).max(1e-3);
    let rn: [f32; 6] = d.radii.map(|r| r / k);
    let rmax_unit = (d.radii[5].max(MAX_DRAW_DIST)) / k;
    if !d.hd_fallback {
        if l == 0 {
            let hi = if e.lod_dist > 0.0 {
                if own_only {
                    e.lod_dist.min(rn[0])
                } else if e.kind <= 1 || rad >= 8.0 {
                    // RAGE authors road/highway/building lod_dist relative to the
                    // bounding sphere surface (e.g. 86 m on a 60 m-radius bridge deck).
                    // Adding surface radius and flooring above NATIVE_LO[1] eliminates
                    // the 99..158 m HD<->LOD1 highway disappearance gap.
                    (e.lod_dist + rad.min(120.0))
                        .max(NATIVE_LO[1] * 1.20)
                        .min(rmax_unit)
                } else {
                    e.lod_dist.min(rmax_unit)
                }
            } else {
                NATIVE_HI[0]
            };
            return (0.0, hi);
        }
        let lo = if l == 1 {
            (if e.child_lod_dist > 0.0 {
                e.child_lod_dist.min(165.0)
            } else {
                NATIVE_LO[1]
            }) * 0.85
        } else {
            (if e.child_lod_dist > 0.0 {
                e.child_lod_dist
            } else {
                NATIVE_LO[l]
            }) * 0.92
        };
        let hi = if e.lod_dist > 0.0 {
            e.lod_dist
        } else {
            NATIVE_HI[l]
        };
        return (lo, hi.max(lo + 50.0).min(rmax_unit));
    }
    // Legacy HD-fallback mode (UI checkbox): skip LOD1, stretch large HD to 1.75x,
    // and start primary SLOD1 where large HD ends.
    let lo = if l == 0 {
        0.0
    } else if l == 2 {
        rn[1].min(rn[0] * 1.75) * 0.92
    } else {
        rn[l - 1] * 0.92
    };
    let hi = if l == 0 && e.lod_dist > 0.0 && own_only {
        e.lod_dist.min(rn[0])
    } else if l == 0 && rad >= 10.0 {
        rn[1].min(rn[0] * 1.75)
    } else {
        rn[l]
    };
    (lo, hi)
}

/// Coverage-fallback inner distance (m, unit scale `k = 1.0`) for an unlinked
/// LOD placement, or `None` when the level does not draw as an inner coverage fallback.
pub fn fb_floor_unit(d: &Detail, l: usize) -> Option<f32> {
    if l == 0 {
        return None;
    }
    if !d.hd_fallback {
        // LOD1 covers [child_lod_dist, lod_dist] directly without flooding the 0..130 m
        // HD ring; SLOD1..4 fill coverage holes up to one tier nearer (never inside 0..120 m).
        if l == 1 {
            None
        } else {
            Some(NATIVE_LO[l - 1] * 0.92)
        }
    } else {
        if l == 1 {
            return None;
        }
        let k = (d.radii[0] / 330.0).max(1e-3);
        let rn: [f32; 6] = d.radii.map(|r| r / k);
        Some(fb_floor(&rn, l))
    }
}

/// Water-plant tiles (`*_waterveg`): flat beds of reed and lily cards
/// that the game draws only out to their own LOD distance (130 m), with
/// coarser water-plant SLODs beyond. Unlinked, they keep that distance
/// instead of the HD fallback's longer one; kept out to about 1 km they
/// drew as flat green squares and diamond patterns over the fields. (The
/// HD ground tiles next to them have the same size and almost the same
/// LOD distance, so only the name tells them apart.)
pub fn own_lod_only(name: &str) -> bool {
    name.ends_with("_waterveg")
}

/// Nearest distance an unlinked LOD of level `l` fills in at as a coverage
/// fallback. SLOD3 and SLOD4 tiles (levels 4 and 5) cover kilometres with
/// flat ground patches and water pieces that the terrain and the finer
/// levels already draw near the camera, so they fill in only one band
/// nearer than their own (from the inner edge of the band two levels
/// finer); the finer levels fill in all the way to the camera.
pub fn fb_floor(radii: &[f32; 6], l: usize) -> f32 {
    if l >= 4 { radii[l - 2] * 0.92 } else { 0.0 }
}

pub struct Auto {
    pub screenshot: Option<PathBuf>,
    pub exit: bool,
    pub frames: u32,
    pub quiet_frames: u32,
    pub ui_shot: Option<PathBuf>,
    pub started: Option<Instant>,
    /// Automation: viewport points (fractions 0..1) to pick and print when the shot is taken.
    pub picks: Vec<[f32; 2]>,
    /// Automation: once the first view has loaded, fly through these legs
    /// ((x, y, height over ground) RAGE, seconds), then wait for loads and
    /// take the shot.
    pub fly: Vec<([f32; 3], f32)>,
    fly_from: Option<(Vec3, Instant)>,
    fly_leg: usize,
    fly_done: bool,
    fly_ms: Vec<f32>,
    /// Per fly frame: share of the wanted on-screen size whose model is not loaded.
    fly_holes: Vec<f32>,
    fly_end: Option<Instant>,
    /// Slowest fly frames: (ms, [ui total, stream, update, upload, apply, terrain, render cpu, draws]).
    fly_slow: Vec<(f32, [f32; 11])>,
    /// Last timed snapshot taken (s after open).
    snap_done: f32,
}

/// Timings for the perf log (open time, frame times).
#[derive(Default)]
struct Perf {
    t_open: Option<Instant>,
    data_s: Option<f32>,
    first_idle_s: Option<f32>,
    /// Every in-range model loaded at least with small textures.
    coarse_s: Option<f32>,
    /// Every on-screen model within 250 m loaded.
    near_s: Option<f32>,
    last_frame: Option<Instant>,
    frame_ms: std::collections::VecDeque<f32>,
    /// Peaks: process RAM, map estimate (bytes).
    peak_ram: u64,
    peak_est: u64,
    /// GPU memory reported by the OS: peak dedicated + shared, peak spill.
    peak_gpu: u64,
    peak_gpu_shared: u64,
    last_tick: Option<Instant>,
}

/// Mean, 99th percentile and worst frame time (ms) of a sample.
fn frame_summary(v: &[f32]) -> (f32, f32, f32) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = s.iter().sum::<f32>() / s.len() as f32;
    (
        mean,
        s[((s.len() as f32 * 0.99) as usize).min(s.len() - 1)],
        *s.last().unwrap(),
    )
}

pub struct Map3D {
    pub game: String,
    pub work: String,
    pub data: Option<Arc<MapData>>,
    pub cam: Camera,
    pub look: Look,
    pub tod: f32,
    /// Weather type of the game's timecycle (`sixng_core::daylight::WEATHERS`).
    pub weather: String,
    /// Start with the sun and moon shadows off (`--no-shadows`).
    pub no_shadows: bool,
    /// The sky of the last (weather, hour), from the timecycle.
    sky_cache: Option<(String, f32, bool, crate::atmo::Sky)>,
    pub detail_level: f32,
    pub detail: Detail,
    pub show_terrain: bool,
    pub show_roads: bool,
    pub show_lights: bool,
    /// Draw the weather's clouds (and their shadows) in the HDR view.
    pub clouds: bool,
    /// Light the HDR view with the placed lights (and their coronas).
    pub placed_lights: bool,
    pub show_minimap: bool,
    pub show_stats: bool,
    pub decal_bias: bool,
    /// Debug: also draw proxies, placeholders and degenerate models.
    pub show_proxies: bool,
    pub sectors: crate::sector_view::SectorView,
    pub kinds: [bool; 6],
    pub lods: [bool; 6],
    pub speed: f32,
    pub auto: Auto,
    pub open_model: Option<String>,
    pub status: String,
    renderer: Option<Renderer3D>,
    cache: HashMap<u32, Slot>,
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    cache4: HashMap<u32, Slot4>,
    tex_cache: TexCache,
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    tex_cache4: HashMap<String, metal_rust::metal::Texture>,
    /// Replaced and evicted models go to a thread that drops them (freeing
    /// many GPU objects takes milliseconds).
    dropper: Option<mpsc::Sender<GpuModel>>,
    /// Estimated GPU bytes of the cached textures.
    tex_bytes: usize,
    children_start: Vec<u32>,
    children_list: Vec<u32>,
    buckets: Vec<Bucket>,
    /// Texture key -> (models using it, estimated bytes).
    tex_refs: HashMap<String, (u32, usize)>,
    /// Model -> texture keys it uses.
    model_texs: HashMap<u32, Vec<String>>,
    /// Models whose in-place texture upgrade fell back (e.g. non-array texture
    /// or material count mismatch); upgraded via full reload instead.
    no_inplace_upgrade: HashSet<u32>,
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    tex_refs4: HashMap<String, (u32, usize)>,
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    model_texs4: HashMap<u32, Vec<String>>,
    /// Nearest distance of each wanted model (m).
    near_dist: HashMap<u32, f32>,
    pub budget: mem::Budget,
    /// User RAM limit in GB (None = automatic, from the installed RAM).
    pub ram_cap_gb: Option<f32>,
    mem: mem::MemInfo,
    /// Process RAM when the map opened, and the map's own memory estimate.
    base_ram: Option<u64>,
    mem_est: u64,
    pressure: u8,
    mem_checked: Option<Instant>,
    tex_keys: Arc<Mutex<HashSet<String>>>,
    shared: Arc<Shared>,
    rx: Option<mpsc::Receiver<LoadResult>>,
    workers_started: bool,
    want: HashMap<u32, Vec<Instance>>,
    visible: Vec<(u32, u32)>, // (entity, model)
    last_eye: Vec3,
    last_detail: Option<Detail>,
    last_kinds: [bool; 6],
    last_lods: [bool; 6],
    last_proxies: bool,
    frame: u64,
    dirty: bool,
    /// Run the visibility pass again next frame (a cell handover ended).
    dirty_next: bool,
    stats: Stats,
    picked: Option<u32>,
    lines_cache: Option<(Vec3, f32, bool, bool, Vec<LineV>, Vec<LineV>)>,
    /// The water maps (fog atlas and water height map), loaded once in the
    /// background: none yet, loading, or ready to upload.
    water_maps: WaterMaps,
    /// The placed lights' camera position, hour and switch at the last
    /// gathering, and a gathered set not yet uploaded.
    lights_key: Option<(Vec3, u32, bool)>,
    lights_new: Option<(Vec<crate::lights::GpuLight>, Vec<u32>, Vec<crate::lights::Glow>)>,
    size: [u32; 2],
    load_opts_lod: usize,
    perf: Perf,
    world: World,
    /// Screen-space error target of the far field (px).
    pub world_tau: f32,
    /// Visible building placements per 128 m cell: (wanted, loaded).
    bld_ready: HashMap<(i32, i32), (u32, u32)>,
    bld_ready_dirty: bool,
    /// Frame of the last draw log (SIXNG_MAP_DRAWLOG).
    draw_log_frame: u64,
    /// Models in range (on screen or not): kept loaded, not evicted first.
    keep: HashSet<u32>,
    last_fwd: Vec3,
    /// Triangle budget; over it the screen-size cut is raised (`size_boost`).
    pub tri_budget: usize,
    pub draw_budget: usize,
    size_boost: f32,
    govern_at: Option<Instant>,
    /// Quality preset index (see QUALITY).
    pub quality: usize,
    /// Camera velocity (RAGE, m/s, smoothed), for loading ahead.
    vel: Vec3,
    vel_at: Option<(Vec3, Instant)>,
    /// Entities drawn after the last visibility update.
    prev_drawn: HashSet<u32>,
    /// Entities kept past their band while their area loads: since when.
    retire: HashMap<u32, Instant>,
    last_update: Option<Instant>,
    /// Eviction ran out of its time slice: continue next frame.
    evict_more: bool,
    /// The over-the-hard-cap shedding ran since the last memory check.
    shed_done: bool,
    /// GPU memory: shared use at open, learned VRAM budget, last (dedicated, shared),
    /// and consecutive checks showing real VRAM spill into system RAM.
    gpu_shared0: Option<u64>,
    gpu_cap: Option<u64>,
    gpu_real: (u64, u64),
    gpu_spill_streak: u8,
    /// Slowest single uploads: (ms, upload ms, replace+drop ms, geometry bytes, texture bytes, meshes, materials, images).
    slow_uploads: Vec<(f32, f32, f32, usize, usize, usize, usize, usize)>,
    /// Placements beyond the near ring, merged per area (map_cells).
    cells: crate::map_cells::Cells,
    /// (children_start, children_list) for the cell index thread.
    children_arc: Arc<(Vec<u32>, Vec<u32>)>,
}

/// Seconds of camera motion to load ahead, and the cap on that distance (m).
/// Luminance (cd/m2) of an emissive surface at emissive strength 1 in the
/// map's HDR frame: lit signs and windows read at night and vanish by day.
const EMISSIVE_NITS: f32 = 6.0;
const LOOKAHEAD_S: f32 = 2.0;
const LOOKAHEAD_MAX: f32 = 800.0;
/// Eviction time slice per frame (ms).
const EVICT_MS: f32 = 3.0;
/// Minimum off-range hot-cache models kept resident when memory pressure is 0
/// (scales up to half of `budget.models` so turning 180° never reloads the world).
const IDLE_MODEL_CAP_MIN: usize = 1200;
/// Growth of shared (system) GPU memory that signals the card is spilling to RAM.
const SPILL: u64 = 1024 << 20;
/// Consecutive 500 ms memory checks of sustained spill required before lowering `gpu_cap`.
const GPU_SPILL_STREAK_REQ: u8 = 3;
/// Longest time an entity stays after leaving its band (s).
const RETIRE_GRACE_S: f32 = 2.5;

/// Per-thread results of a visibility pass.
#[derive(Default)]
struct VisAcc {
    want: HashMap<u32, Vec<Instance>>,
    prio: HashMap<u32, f32>,
    near: HashMap<u32, f32>,
    visible: Vec<(u32, u32)>,
    per_band: [usize; 6],
    n_ent: usize,
    keep: HashSet<u32>,
    visited: usize,
    handoffs: usize,
    hidden: usize,
    grace: Vec<u32>,
    /// Per handing-over cell: placements in range not loaded yet.
    pend: HashMap<u32, u32>,
    /// Placements drawn by their cell.
    in_cells: usize,
    n_fb: usize,
    /// Fallbacks per LOD level, unlinked then linked (debug).
    fb_lvl: [[u32; 6]; 2],
}

impl VisAcc {
    fn merge(mut a: VisAcc, b: VisAcc) -> VisAcc {
        if a.visible.len() < b.visible.len() {
            return VisAcc::merge(b, a);
        }
        for (m, v) in b.want {
            a.want.entry(m).or_default().extend(v);
        }
        for (m, p) in b.prio {
            let x = a.prio.entry(m).or_insert(f32::MAX);
            *x = x.min(p);
        }
        for (m, p) in b.near {
            let x = a.near.entry(m).or_insert(f32::MAX);
            *x = x.min(p);
        }
        a.visible.extend(b.visible);
        for k in 0..6 {
            a.per_band[k] += b.per_band[k];
        }
        a.n_ent += b.n_ent;
        a.keep.extend(b.keep);
        a.visited += b.visited;
        a.handoffs += b.handoffs;
        a.hidden += b.hidden;
        a.grace.extend(b.grace);
        for (c, n) in b.pend {
            *a.pend.entry(c).or_insert(0) += n;
        }
        a.in_cells += b.in_cells;
        a.n_fb += b.n_fb;
        for r in 0..2 {
            for l in 0..6 {
                a.fb_lvl[r][l] += b.fb_lvl[r][l];
            }
        }
        a
    }
}

/// Quality presets: (name, detail, triangle budget (M), terrain error px, max texture px, draw-call budget).
pub const QUALITY: [(&str, f32, f32, f32, u32, usize); 4] = [
    ("low", 0.15, 6.0, 5.0, 128, 2500),
    ("medium", 0.4, 12.0, 3.0, 256, 5000),
    ("high", 0.6, 20.0, 2.0, 512, 8000),
    ("ultra", 0.9, 40.0, 1.5, 1024, 16000),
];

#[derive(Default, Clone)]
struct Stats {
    entities: usize,
    models_wanted: usize,
    /// the model-count cap is full and nothing more may load
    capped: bool,
    /// the last request list was longer than the queue holds
    more_queued: bool,
    models_ready: usize,
    queued: usize,
    inflight: usize,
    failed: usize,
    instances: usize,
    tris: usize,
    per_band: [usize; 6],
    textures: usize,
    upload_ms: f32,
    handoffs: usize,
    hidden: usize,
    tex_gb: f32,
    update_ms: f32,
    /// Entities tested in the last visibility update.
    visited: usize,
    draws: u32,
    render_ms: f32,
    /// Models queued to reload with sharper textures.
    upgrades: usize,
    /// ms: loads + visibility, terrain + overlays.
    phase: [f32; 4],
    /// This frame only (ms): visibility update, instance upload + evict.
    frame_upd: f32,
    frame_apply: f32,
    /// Visibility update, cumulative ms: walk, bookkeeping; then evict ms.
    upd_parts: [f32; 2],
    evict_ms: f32,
    /// Placements drawn by map cells.
    in_cells: usize,
    n_fb: usize,
    fb_lvl: [[u32; 6]; 2],
}

impl Map3D {
    pub fn new(game: &str, work: &str) -> Self {
        let mut look = Look::default();
        look.set_time_of_day(14.0);
        look.fog = 0.00022;
        let mut cam = Camera::default();
        cam.fly = true;
        cam.near = 0.5;
        cam.far = 12000.0;
        cam.fov = 55f32.to_radians();
        cam.eye = gl([-600.0, -60.0, 120.0]);
        cam.yaw = 0.0;
        cam.pitch = 0.35;
        let detail_level = 0.5;
        let mem_now = mem::query();
        let budget = mem::Budget::for_total(mem_now.total);
        if let Some(vram) = mem::gpu_vram_total() {
            eprintln!(
                "[map3d] dedicated VRAM: {:.1} GB (GPU budget {:.1} GB, tex budget {:.1} GB, RAM soft {:.1} GB)",
                mem::gb(vram),
                budget.vram_soft.map_or(0.0, mem::gb),
                mem::gb(budget.textures),
                mem::gb(budget.soft),
            );
        }
        let mut m = Map3D {
            game: game.into(),
            work: work.into(),
            data: None,
            cam,
            look,
            tod: 14.0,
            weather: "sunny".into(),
            no_shadows: false,
            sky_cache: None,
            detail_level,
            detail: Detail::from_level(detail_level),
            show_terrain: true,
            show_roads: false,
            show_lights: false,
            clouds: true,
            placed_lights: true,
            show_minimap: true,
            show_stats: true,
            decal_bias: true,
            show_proxies: false,
            sectors: crate::sector_view::SectorView::new(game, work),
            children_start: Vec::new(),
            children_list: Vec::new(),
            buckets: Vec::new(),
            kinds: [true; 6],
            lods: [true; 6],
            speed: 1.0,
            auto: Auto {
                screenshot: None,
                exit: false,
                frames: 0,
                quiet_frames: 0,
                ui_shot: None,
                started: None,
                picks: Vec::new(),
                fly: Vec::new(),
                fly_from: None,
                fly_leg: 0,
                fly_done: false,
                fly_ms: Vec::new(),
                fly_holes: Vec::new(),
                fly_end: None,
                fly_slow: Vec::new(),
                snap_done: 0.0,
            },
            open_model: None,
            status: String::new(),
            renderer: None,
            cache: HashMap::new(),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            cache4: HashMap::new(),
            tex_cache: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            tex_cache4: HashMap::new(),
            dropper: None,
            tex_bytes: 0,
            tex_refs: HashMap::new(),
            model_texs: HashMap::new(),
            no_inplace_upgrade: HashSet::new(),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            tex_refs4: HashMap::new(),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            model_texs4: HashMap::new(),
            near_dist: HashMap::new(),
            budget,
            ram_cap_gb: None,
            mem: mem_now,
            base_ram: None,
            mem_est: 0,
            pressure: 0,
            mem_checked: None,
            tex_keys: Arc::new(Mutex::new(HashSet::new())),
            shared: Arc::new(Shared {
                queue: Mutex::new(Vec::new()),
                cv: Condvar::new(),
                inflight: Mutex::new(HashSet::new()),
                stop: AtomicBool::new(false),
                unread: AtomicUsize::new(0),
                tex_over: AtomicBool::new(false),
                hard: AtomicBool::new(false),
                bc: AtomicBool::new(false),
            }),
            rx: None,
            workers_started: false,
            want: HashMap::new(),
            visible: Vec::new(),
            last_eye: Vec3::splat(f32::MAX),
            last_detail: None,
            last_kinds: [true; 6],
            last_lods: [true; 6],
            last_proxies: false,
            frame: 0,
            dirty: true,
            dirty_next: false,
            stats: Stats::default(),
            picked: None,
            lines_cache: None,
            water_maps: WaterMaps::Idle,
            lights_key: None,
            lights_new: None,
            size: [16, 16],
            load_opts_lod: 0,
            perf: Perf::default(),
            world: World::new(Path::new(work).join("map")),
            world_tau: 2.5,
            bld_ready: HashMap::new(),
            bld_ready_dirty: true,
            draw_log_frame: 0,
            keep: HashSet::new(),
            last_fwd: Vec3::Z,
            tri_budget: 20_000_000,
            draw_budget: 8000,
            size_boost: 1.0,
            govern_at: None,
            quality: 2,
            vel: Vec3::ZERO,
            vel_at: None,
            prev_drawn: HashSet::new(),
            retire: HashMap::new(),
            last_update: None,
            slow_uploads: Vec::new(),
            evict_more: false,
            shed_done: false,
            gpu_shared0: None,
            gpu_cap: budget.vram_soft,
            gpu_real: (0, 0),
            gpu_spill_streak: 0,
            cells: crate::map_cells::Cells::new(),
            children_arc: Arc::new((Vec::new(), Vec::new())),
        };
        m.set_quality(2);
        m
    }

    pub fn cache_dir(&self) -> PathBuf {
        Path::new(&self.work).join(crate::GUI_CACHE)
    }

    /// Put the camera above (x, y) RAGE, `h` metres over the ground.
    /// Forget the map data (after a re-bake); loaded models stay cached.
    pub fn reset_data(&mut self) {
        self.data = None;
        self.children_start.clear();
        self.children_list.clear();
        self.buckets.clear();
        self.world = World::new(Path::new(&self.work).join("map"));
        self.bld_ready.clear();
        self.bld_ready_dirty = true;
        self.last_eye = Vec3::splat(f32::MAX);
    }

    pub fn place(&mut self, x: f32, y: f32, h: f32) {
        let g = self
            .data
            .as_ref()
            .and_then(|d| d.height(x, y))
            .unwrap_or(0.0);
        self.cam.eye = gl([x, y, g + h]);
        self.dirty = true;
    }

    fn start_workers(&mut self, gpu: Option<Gpu>) {
        if self.workers_started {
            return;
        }
        self.workers_started = true;
        // Warm the global `.ttpf` index once so all workers stream native GPU
        // BC1/BC3/BC5/BC7 mips directly without PNG decode or CPU BC re-encode.
        let _ = sixng_core::ttpf::global(Path::new(&self.game));
        if gpu.is_some() {
            let (dtx, drx) = mpsc::channel::<GpuModel>();
            std::thread::spawn(move || {
                mem::lower_thread_priority();
                for gm in drx {
                    drop(gm);
                }
            });
            self.dropper = Some(dtx);
        }
        let (main_tx, rx) = mpsc::channel::<LoadResult>();
        self.rx = Some(rx);
        let (tx, up_rx) = mpsc::channel::<RawLoadResult>();
        if let Some(gpu) = gpu {
            // WGPU uploads run on a dedicated normal-priority thread so model
            // creation cannot hold GPU locks while the frame is rendering.
            let tex_cache = self.tex_cache.clone();
            std::thread::spawn(move || {
                for (m, used, res) in up_rx {
                    // nothing more to the device once it is lost (the app exits)
                    if crate::gpu_lost() {
                        return;
                    }
                    let mut get_tex = |i: &glb::Image| -> Option<crate::render3d::Tex> {
                        if let Some(t) = tex_cache.lock().unwrap().get(&i.key) {
                            return Some(t.clone());
                        }
                        if !crate::render3d::has_pixels(i) {
                            return None;
                        }
                        let t = gpu.up.tex(&gpu.device, &gpu.queue, i);
                        Some(
                            tex_cache
                                .lock()
                                .unwrap()
                                .entry(i.key.clone())
                                .or_insert(t)
                                .clone(),
                        )
                    };
                    let res = res.map(|raw| match raw {
                        RawLoad::Model(model) => {
                            let tu = Instant::now();
                            let gm = gpu.up.upload_with(
                                &gpu.device,
                                &gpu.queue,
                                &model,
                                &[],
                                &mut get_tex,
                            );
                            WorkerResult::Wgpu(Loaded {
                                gm,
                                keys: model
                                    .images
                                    .iter()
                                    .map(|i| (i.key.clone(), i.bytes()))
                                    .collect(),
                                tris: model.triangles,
                                vb: model
                                    .meshes
                                    .iter()
                                    .map(|me| {
                                        me.verts.len() * std::mem::size_of::<glb::Vertex>()
                                            + me.indices.len() * 4
                                    })
                                    .sum(),
                                tb: model.images.iter().map(|i| i.bytes()).sum(),
                                nm: (
                                    model.meshes.len(),
                                    model.materials.len(),
                                    model.images.len(),
                                ),
                                up_ms: tu.elapsed().as_secs_f32() * 1000.0,
                            })
                        }
                        RawLoad::Textures(mt) => {
                            WorkerResult::WgpuTex(gpu.up.prepare_textures(&mt, &mut get_tex))
                        }
                    });
                    if main_tx.send((m, used, res)).is_err() {
                        return;
                    }
                }
            });
        } else {
            std::thread::spawn(move || {
                for (m, used, res) in up_rx {
                    let res = res.and_then(|raw| match raw {
                        RawLoad::Model(model) => Ok(WorkerResult::Cpu(model)),
                        RawLoad::Textures(_) => {
                            Err("in-place texture upgrade unsupported on CPU upload path".into())
                        }
                    });
                    if main_tx.send((m, used, res)).is_err() {
                        return;
                    }
                }
            });
        }
        {
            // size of the reduced-texture cache, so it stays under its cap
            let dir = self.cache_dir();
            glb::LOWTEX_BYTES.store(u64::MAX / 2, Ordering::Relaxed);
            glb::LOWTEX128_BYTES.store(u64::MAX / 2, Ordering::Relaxed);
            glb::BC64_BYTES.store(u64::MAX / 2, Ordering::Relaxed);
            std::thread::spawn(move || {
                let size = |d: &str| -> u64 {
                    std::fs::read_dir(dir.join(d))
                        .map(|rd| {
                            rd.filter_map(|e| e.ok()?.metadata().ok())
                                .map(|m| m.len())
                                .sum()
                        })
                        .unwrap_or(0)
                };
                glb::LOWTEX128_BYTES.store(size("lowtex128"), Ordering::Relaxed);
                glb::LOWTEX_BYTES.store(size("lowtex"), Ordering::Relaxed);
                glb::BC64_BYTES.store(size("bc64"), Ordering::Relaxed);
            });
        }
        let idx: Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let offs: OffMaps = Arc::new(Mutex::new(HashMap::new()));
        let arcs: ArcCache = Arc::new(Mutex::new(HashMap::new()));
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let n = (n * 3 / 4).clamp(2, 12);
        for _ in 0..n {
            let sh = self.shared.clone();
            let tx = tx.clone();
            let idx = idx.clone();
            let game = self.game.clone();
            let work = self.work.clone();
            let keys = self.tex_keys.clone();
            let offs = offs.clone();
            let arcs = arcs.clone();
            std::thread::spawn(move || {
                mem::lower_thread_priority();
                let ws = Workspace::new(&game, &work);
                loop {
                    // backpressure: decoded models wait in the channel until the
                    // UI uploads them; keep that backlog small.
                    while sh.unread.load(Ordering::SeqCst) > 24 && !sh.stop.load(Ordering::Relaxed)
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    let req = {
                        let mut q = sh.queue.lock().unwrap();
                        loop {
                            if sh.stop.load(Ordering::Relaxed) {
                                return;
                            }
                            if !q.is_empty() {
                                // nearest first
                                let (bi, _) =
                                    q.iter().enumerate().fold((0, f32::MAX), |a, (i, r)| {
                                        if r.prio < a.1 {
                                            (i, r.prio)
                                        } else {
                                            a
                                        }
                                    });
                                let r = q.swap_remove(bi);
                                sh.inflight.lock().unwrap().insert(r.model);
                                break r;
                            }
                            q = sh.cv.wait(q).unwrap();
                        }
                    };
                    let (lod, max_tex, textures) = {
                        // encoded in prio's companion fields would be cleaner; read from the id suffix
                        let mut it = req.id.split('|');
                        let _ = it.next();
                        let lod = it.next().and_then(|s| s.parse().ok()).unwrap_or(0usize);
                        let mt = it.next().and_then(|s| s.parse().ok()).unwrap_or(256u32);
                        let tx_on = it.next().map(|s| s == "1").unwrap_or(true);
                        (lod, mt, tx_on)
                    };
                    let id = req.id.split('|').next().unwrap_or("").to_string();
                    if sh.hard.load(Ordering::Relaxed) {
                        sh.inflight.lock().unwrap().remove(&req.model);
                        continue;
                    }
                    let max_tex = if sh.tex_over.load(Ordering::Relaxed) {
                        max_tex.min(64)
                    } else {
                        max_tex
                    };
                    // first, distant loads: base colour only (sharper reloads get all maps)
                    let opts = glb::LoadOpts {
                        max_tex,
                        skip_keys: Some(keys.clone()),
                        no_textures: !textures,
                        hide_placeholders: true,
                        small_cache: true,
                        base_only: max_tex <= FIRST_TEX,
                        bc: sh.bc.load(Ordering::Relaxed),
                    };
                    let cache_dir = Path::new(&work).join(crate::GUI_CACHE);
                    let res = if req.upgrade {
                        load_model_textures(&ws, &cache_dir, &id, lod, &opts, &idx, &offs, &arcs)
                            .map(RawLoad::Textures)
                    } else {
                        load_model(&ws, &cache_dir, &id, lod, &opts, &idx, &offs, &arcs)
                            .map(|m| RawLoad::Model(merge_meshes(m)))
                    };
                    sh.unread.fetch_add(1, Ordering::SeqCst);
                    sh.inflight.lock().unwrap().remove(&req.model);
                    let used = if textures { max_tex } else { u32::MAX };
                    if tx
                        .send((req.model, used, res.map_err(|e| format!("{e:#}"))))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    }

    /// Parent -> children lists (CSR) from the baked LOD parent links.
    fn build_children(&mut self, data: &MapData) {
        let n = data.ents.len();
        let mut count = vec![0u32; n + 1];
        for e in data.ents.iter() {
            if (e.parent as usize) < n {
                count[e.parent as usize + 1] += 1;
            }
        }
        for i in 0..n {
            count[i + 1] += count[i];
        }
        let mut fill = count.clone();
        let mut list = vec![0u32; count[n] as usize];
        for (i, e) in data.ents.iter().enumerate() {
            if (e.parent as usize) < n {
                let p = e.parent as usize;
                list[fill[p] as usize] = i as u32;
                fill[p] += 1;
            }
        }
        // buckets by level, LOD distance and size
        let t0 = Instant::now();
        let mut groups: HashMap<(usize, usize, usize), Vec<(f32, f32, u32)>> = HashMap::new();
        for (i, e) in data.ents.iter().enumerate() {
            if data.name(e.model).is_empty() {
                continue;
            }
            let linked = (e.parent as usize) < n || count[i] < count[i + 1];
            let level = e.lod.min(5) as usize;
            let rad = 0.5
                * ((e.hi[0] - e.lo[0]).powi(2)
                    + (e.hi[1] - e.lo[1]).powi(2)
                    + (e.hi[2] - e.lo[2]).powi(2))
                .sqrt();
            let size = if e.rflags & RF_BBOX_UNKNOWN != 0 && e.lod > 0 {
                SIZE_CLASSES.len() - 1
            } else {
                SIZE_CLASSES
                    .iter()
                    .position(|&u| rad <= u)
                    .unwrap_or(SIZE_CLASSES.len() - 1)
            };
            let dist = if linked {
                // furthest it draws: its own distance (kept to 1.5x while
                // its parent loads) or its parent's hand-off, which is
                // measured to the parent (0.45: the lowest LOD scale)
                let by_parent = data.ents.get(e.parent as usize).map_or(0.0, |p| {
                    let (a, b) = (centre_radius(e).0, centre_radius(p).0);
                    p.child_lod_dist + Vec3::from(a).distance(Vec3::from(b)) / 0.45
                });
                if e.lod_dist > 0.0 && level < 3 {
                    let far = (e.lod_dist * 1.5).max(by_parent);
                    DIST_CLASSES.iter().position(|&u| far <= u).unwrap_or(usize::MAX)
                } else {
                    usize::MAX
                }
            } else if level == 0 && e.lod_dist > 0.0 && own_lod_only(data.name(e.name)) {
                DIST_CLASSES
                    .iter()
                    .position(|&u| e.lod_dist <= u)
                    .unwrap_or(DIST_CLASSES.len() - 1)
            } else {
                // Unlinked placements use `band(e, rad)` (never `e.lod_dist`),
                // so bucketing by `e.lod_dist` clipped buildings/ground tiles
                // in the `lod_dist .. radii[0]*1.75` ring whenever their cell
                // was not loaded yet.
                DIST_CLASSES.len()
            };
            groups
                .entry((level, dist, size))
                .or_default()
                .push((e.pos[0], e.pos[1], i as u32));
        }
        let mut buckets: Vec<Bucket> = groups
            .into_iter()
            .map(|((level, dist, size), pts)| {
                let span = if dist < DIST_CLASSES.len() {
                    DIST_CLASSES[dist]
                } else {
                    1000.0
                };
                let cell = (span.min(SIZE_CLASSES[size] / 0.003) * 0.5).clamp(64.0, 1024.0);
                Bucket {
                    level,
                    dist,
                    size,
                    count: pts.len(),
                    grid: CsrGrid::build(cell, &pts),
                }
            })
            .collect();
        buckets.sort_by_key(|b| (b.level, b.dist, b.size));
        eprintln!(
            "[map3d] {} entity buckets in {:.0} ms",
            buckets.len(),
            t0.elapsed().as_secs_f32() * 1000.0
        );
        self.buckets = buckets;
        self.children_arc = Arc::new((count.clone(), list.clone()));
        self.children_start = count;
        self.children_list = list;
    }

    /// Recompute the visible entity set and the per-model instance lists.
    ///
    /// The bucket grids are walked row by row in parallel. Besides the
    /// entities in range now, it asks for the models that come into range
    /// where the camera is heading (loaded but not drawn yet), keeps LOD
    /// children on screen until their parent has loaded, and keeps an entity
    /// that just left its band for a short grace while the buildings around
    /// it are still loading (replacement before retire).
    fn update_visible(&mut self, data: &MapData) {
        use rayon::prelude::*;
        let t0 = Instant::now();
        if self.children_start.is_empty() {
            self.build_children(data);
        }
        let eye = rage(self.cam.eye());
        // where the camera will be in LOOKAHEAD_S at its current speed
        let ahead_v = (self.vel * LOOKAHEAD_S).clamp_length_max(LOOKAHEAD_MAX);
        let eye_a = [eye[0] + ahead_v.x, eye[1] + ahead_v.y, eye[2] + ahead_v.z];
        let look_ahead = ahead_v.length() > 20.0;
        let d = &self.detail;
        let rmax = d.radii[5].max(MAX_DRAW_DIST);
        // Game LOD distances scaled by the detail setting (1.0 at detail ~0.4).
        let k = d.radii[0] / 330.0;
        let show_proxies = self.show_proxies;
        let kinds = self.kinds;
        let lods = self.lods;
        let centre = |e: &EntRec| -> [f32; 3] {
            let (s, c) = e.yaw.sin_cos();
            let lc = [
                (e.lo[0] + e.hi[0]) * 0.5,
                (e.lo[1] + e.hi[1]) * 0.5,
                (e.lo[2] + e.hi[2]) * 0.5,
            ];
            [
                e.pos[0] + lc[0] * c - lc[1] * s,
                e.pos[1] + lc[0] * s + lc[1] * c,
                e.pos[2] + lc[2],
            ]
        };
        let dist_from = |e: &EntRec, o: [f32; 3]| -> f32 {
            let wc = centre(e);
            ((wc[0] - o[0]).powi(2) + (wc[1] - o[1]).powi(2) + (wc[2] - o[2]).powi(2)).sqrt()
        };
        let drawable = |e: &EntRec| -> bool {
            !data.name(e.model).is_empty()
                && (show_proxies || e.rflags & RF_HIDE == 0)
                && kinds[e.kind.min(5) as usize]
                && lods[e.lod.min(5) as usize]
        };
        let rad_of = |e: &EntRec| -> f32 {
            if e.rflags & RF_BBOX_UNKNOWN != 0 && e.lod > 0 {
                1.0e4 // size unknown: never size-cull
            } else {
                0.5 * ((e.hi[0] - e.lo[0]).powi(2)
                    + (e.hi[1] - e.lo[1]).powi(2)
                    + (e.hi[2] - e.lo[2]).powi(2))
                .sqrt()
            }
        };
        // band limits for placements without usable LOD links (shared with map_cells.rs)
        let band = |e: &EntRec, rad: f32| -> (f32, f32) {
            let (lo, hi) = band_unit(e, rad, d, own_lod_only(data.name(e.name)));
            (lo * k, (hi * k).min(rmax))
        };
        let outer = |e: &EntRec, rad: f32| -> f32 {
            if e.lod_dist > 0.0 {
                (e.lod_dist * k).min(rmax)
            } else {
                band(e, rad).1
            }
        };
        let ready_models: HashSet<u32> = self
            .cache
            .iter()
            .filter_map(|(&model, slot)| matches!(slot, Slot::Ready { .. }).then_some(model))
            .collect();
        let failed_models: HashSet<u32> = self
            .cache
            .iter()
            .filter_map(|(&model, slot)| matches!(slot, Slot::Failed(_)).then_some(model))
            .collect();
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
        let ready_models: HashSet<u32> =
            ready_models
                .into_iter()
                .chain(self.cache4.iter().filter_map(|(&model, slot)| {
                    matches!(slot, Slot4::Ready { .. }).then_some(model)
                }))
                .collect();
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
        let failed_models: HashSet<u32> =
            failed_models
                .into_iter()
                .chain(self.cache4.iter().filter_map(|(&model, slot)| {
                    matches!(slot, Slot4::Failed(_)).then_some(model)
                }))
                .collect();
        let ready = |model: u32| ready_models.contains(&model);
        let failed = |model: u32| failed_models.contains(&model);
        let (cs, cl) = (&self.children_start, &self.children_list);
        // frustum (widened so turning a little shows loaded models at once)
        let aspect = self.size[0] as f32 / self.size[1].max(1) as f32;
        let vp = Mat4::perspective_rh((self.cam.fov * 1.3).min(3.0), aspect.max(0.1), 0.5, 1.0e5)
            * self.cam.view();
        let planes: [glam::Vec4; 4] = [
            vp.row(3) + vp.row(0),
            vp.row(3) - vp.row(0),
            vp.row(3) + vp.row(1),
            vp.row(3) - vp.row(1),
        ]
        .map(|p| p / p.truncate().length().max(1e-6));
        let cam_eye = self.cam.eye();
        let cam_fwd = self.cam.forward();
        let in_view = |c: Vec3, r: f32| -> bool {
            (c - cam_eye).dot(cam_fwd) > -r
                && planes.iter().all(|p| p.truncate().dot(c) + p.w >= -r)
        };
        // map cells: which draw beyond the near ring (default view settings only)
        if let Some(data_arc) = self.data.clone() {
            let seen = |r: [f32; 4]| -> bool {
                let c = gl([(r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5, eye[2]]);
                in_view(c, (r[2] - r[0]) * 0.75 + 200.0)
            };
            let cs = self.children_arc.clone();
            let moving = self.vel.length() > 15.0;
            self.cells.update(
                &data_arc,
                &cs,
                d,
                &self.work,
                eye,
                moving,
                self.budget.cell_gpu_cap(),
                &seen,
            );
        }
        let cells_indexing = self.cells.is_indexing();
        let cells_near = self.cells.near_cutoff(d) * 1.15;
        let cells = self.cells.view();
        // drawn by its cell (counts as loaded for the LOD hand-off)
        let by_cell = |i: u32| {
            matches!(
                cells.use_of(i),
                crate::map_cells::USE_CELL
                    | crate::map_cells::USE_HANDOVER
                    | crate::map_cells::USE_PRELOAD
            )
        };
        let min_size = d.min_size * self.size_boost;
        let prev = &self.prev_drawn;
        let retire = &self.retire;
        let bld_ready = &self.bld_ready;
        // grace for an entity that left its band: short, and only while
        // buildings in its 128 m cell are still loading
        let grace_ok = |i: u32, e: &EntRec| -> bool {
            if !prev.contains(&i)
                || retire
                    .get(&i)
                    .is_some_and(|t| t.elapsed().as_secs_f32() > RETIRE_GRACE_S)
            {
                return false;
            }
            let c = (
                ((e.pos[0] - crate::mapbake::X0) / 128.0).floor() as i32,
                ((crate::mapbake::Y1 - e.pos[1]) / 128.0).floor() as i32,
            );
            bld_ready.get(&c).is_some_and(|&(w, l)| l < w)
        };
        // a child the size or density cut leaves out is never loaded: its
        // parent must not wait for it
        let never_asked = |i: u32, e: &EntRec, o: [f32; 3]| -> bool {
            let ms = lod_min_size(min_size, e.lod.min(5) as usize);
            if ms > 0.0 && rad_of(e) < ms * dist_from(e, o).max(1.0) {
                return true;
            }
            let dens = match e.kind {
                2 => d.prop_density,
                3 => d.veg_density,
                _ => 1.0,
            };
            dens < 1.0 && (hash32(i) as f32 / u32::MAX as f32) > dens
        };
        // 0 = in range, 1 = out of range, 2 = replaced (by its loaded parent
        // or children, or a skipped level), 3 = coverage fallback (a LOD
        // nearer than its range with nothing finer to replace it: drawn only
        // on pixels no real surface covers)
        let range = |i: u32, e: &EntRec, rad: f32, dist: f32, o: [f32; 3]| -> u8 {
            let l = e.lod.min(5) as usize;
            // a little hysteresis for what is on screen now
            let hy = if prev.contains(&i) { 1.06 } else { 1.0 };
            let has_parent = e.parent != u32::MAX;
            let has_children = cs[i as usize] < cs[i as usize + 1];
            if has_parent || has_children {
                // linked placements: game LOD hand-off
                let mut lim = outer(e, rad);
                if has_parent {
                    let p = &data.ents[e.parent as usize];
                    if drawable(p) {
                        if p.child_lod_dist > 0.0 && dist_from(p, o) < p.child_lod_dist * k {
                            // the parent's distance alone decides: a child's
                            // own can end before the parent takes over
                            lim = f32::INFINITY;
                        } else {
                            // the parent is drawn instead; until it has
                            // loaded, a child already on screen stays a
                            // little further out
                            if ready(p.model)
                                || by_cell(e.parent)
                                || !(prev.contains(&i) && ready(e.model))
                            {
                                return 2;
                            }
                            lim *= 1.5;
                        }
                    } else if d.hd_fallback {
                        // parent has no model: stay out to the parent's distance
                        lim = lim.max(outer(p, rad_of(p)));
                    }
                }
                if dist >= lim * hy {
                    return 1;
                }
                if has_children && e.child_lod_dist > 0.0 && dist < e.child_lod_dist * k {
                    // hand over only when every drawable child is loaded
                    let kids = &cl[cs[i as usize] as usize..cs[i as usize + 1] as usize];
                    if !kids.iter().any(|&c| drawable(&data.ents[c as usize])) {
                        return 3;
                    }
                    if l >= 2 {
                        // its children are replaced by their own in turn and
                        // may never load, and waiting for the last small one
                        // would keep a whole district over the streets
                        return match fb_floor_unit(d, l) {
                            Some(f) if dist >= f * k / hy => 3,
                            _ => 2,
                        };
                    }
                    let all = kids.iter().all(|&c| {
                        let ce = &data.ents[c as usize];
                        !drawable(ce)
                            || ready(ce.model)
                            || failed(ce.model)
                            || by_cell(c)
                            || never_asked(c, ce, o)
                    });
                    if all {
                        return 2;
                    }
                }
                0
            } else {
                let (lo_r, hi_r) = band(e, rad);
                if dist >= hi_r * hy {
                    return 1;
                }
                if d.hd_fallback && l == 1 {
                    // the large HD placements stand in for this level (LOD
                    // placements are many: as fallbacks they cost more
                    // draws than they fill)
                    return 2;
                }
                if dist < lo_r / hy {
                    return match fb_floor_unit(d, l) {
                        Some(f) if dist >= f * k / hy => 3,
                        _ => 1,
                    };
                }
                0
            }
        };
        let visit = |acc: &mut VisAcc, i: u32| {
            acc.visited += 1;
            let e: &EntRec = &data.ents[i as usize];
            let kind = e.kind.min(5) as usize;
            if !drawable(e) {
                if e.rflags & RF_HIDE != 0 && !data.name(e.model).is_empty() {
                    acc.hidden += 1;
                }
                return;
            }
            let cu = cells.use_of(i);
            if cu == crate::map_cells::USE_CELL {
                acc.in_cells += 1;
                return;
            }
            let l = e.lod.min(5) as usize;
            let rad = rad_of(e);
            // Compute world centre + trig once per entity (reused for look-ahead, frustum, and transform).
            let (sin_y, cos_y) = e.yaw.sin_cos();
            let lc = [
                (e.lo[0] + e.hi[0]) * 0.5,
                (e.lo[1] + e.hi[1]) * 0.5,
                (e.lo[2] + e.hi[2]) * 0.5,
            ];
            let wc_rage = [
                e.pos[0] + lc[0] * cos_y - lc[1] * sin_y,
                e.pos[1] + lc[0] * sin_y + lc[1] * cos_y,
                e.pos[2] + lc[2],
            ];
            let dist = ((wc_rage[0] - eye[0]).powi(2)
                + (wc_rage[1] - eye[1]).powi(2)
                + (wc_rage[2] - eye[2]).powi(2))
            .sqrt();
            if cu == crate::map_cells::USE_CELL_LOADING && !ready(e.model) {
                // Cached cell is reading from disk and will cover this
                // placement shortly: avoid queueing a throwaway model load.
                acc.in_cells += 1;
                return;
            }
            if cells_indexing && dist > cells_near && !ready(e.model) {
                // Wait ~200 ms for the initial cell index build instead of
                // flooding worker threads with far-ring individual models.
                return;
            }
            let mut draw = true;
            let mut dd = dist;
            let mut fb = false;
            match range(i, e, rad, dist, eye) {
                0 => {}
                3 => fb = true,
                2 => {
                    acc.handoffs += 1;
                    return;
                }
                _ => {
                    if grace_ok(i, e) {
                        acc.grace.push(i);
                    } else if look_ahead {
                        // not in range here: load it if it is where we are heading
                        let da = ((wc_rage[0] - eye_a[0]).powi(2)
                            + (wc_rage[1] - eye_a[1]).powi(2)
                            + (wc_rage[2] - eye_a[2]).powi(2))
                        .sqrt();
                        if !matches!(range(i, e, rad, da, eye_a), 0 | 3) {
                            return;
                        }
                        draw = false;
                        dd = da;
                    } else {
                        return;
                    }
                }
            }
            let ms = lod_min_size(min_size, l);
            if ms > 0.0 && dd > 1.0 && rad / dd < ms {
                return;
            }
            let dens = match kind {
                2 => d.prop_density,
                3 => d.veg_density,
                _ => 1.0,
            };
            if dens < 1.0 && (hash32(i) as f32 / u32::MAX as f32) > dens {
                return;
            }
            if cu == crate::map_cells::USE_HANDOVER {
                // the cell still draws it while its model loads; failed models do not
                // stall handover forever.
                draw = false;
                if !ready(e.model) && !failed(e.model) {
                    *acc.pend.entry(cells.cell_of(i)).or_insert(0) += 1;
                }
            } else if cu == crate::map_cells::USE_PRELOAD {
                // Cell is still outside the near-ring handover line: keep drawing the
                // cell while pre-loading structural models (roads/bridges/buildings) in
                // the background so approaching them never drops into a handover hole.
                acc.in_cells += 1;
                draw = false;
                if kind > 1 && rad < 10.0 && !ready(e.model) {
                    return;
                }
            }
            let wc = gl(wc_rage);
            let seen = draw && in_view(wc, rad.min(2000.0));
            acc.keep.insert(e.model);
            // texture size goes by this distance; SLODs carry whole-area
            // atlases with few texels per metre, so theirs is to the nearest
            // edge (inside it: full size), not to the centre
            let tex_d = if l >= 2 { (dd - rad).max(0.0) } else { dd };
            let nd = acc.near.entry(e.model).or_insert(f32::MAX);
            *nd = nd.min(tex_d);
            // load order: prioritize roads, bridges, ground tiles, and buildings (4x)
            // ahead of tiny props so highways never lag behind; on screen before off screen.
            let surf = (dd - rad.min(200.0)).max(1.0);
            let struct_mult = if kind <= 1 || rad >= 12.0 { 0.25 } else { 1.0 };
            let p = acc.prio.entry(e.model).or_insert(f32::MAX);
            *p = p.min(
                surf / rad.clamp(1.0, 400.0).powf(0.25)
                    * struct_mult
                    * if seen {
                        1.0
                    } else if draw {
                        2.0
                    } else {
                        1.5
                    },
            );
            if !seen {
                return;
            }
            acc.n_ent += 1;
            acc.per_band[l] += 1;
            let gp = gl(e.pos);
            let m = Mat4::from_cols_array(&[
                cos_y, 0.0, -sin_y, 0.0,
                0.0, 1.0, 0.0, 0.0,
                sin_y, 0.0, cos_y, 0.0,
                gp.x, gp.y, gp.z, 1.0,
            ]);
            let inst = Instance::new(m, false);
            acc.want
                .entry(e.model)
                .or_default()
                .push(if fb { inst.fallback() } else { inst });
            if fb {
                acc.n_fb += 1;
                let linked = (e.parent != u32::MAX || cs[i as usize] < cs[i as usize + 1]) as usize;
                acc.fb_lvl[linked][l] += 1;
            }
            acc.visible.push((i, e.model));
        };
        // one task per (bucket, grid row) of the query box around both eyes
        let mut tasks: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (bi, b) in self.buckets.iter().enumerate() {
            if !lods[b.level] {
                continue;
            }
            let r = b.radius(d);
            let (x0, x1) = (eye[0].min(eye_a[0]) - r, eye[0].max(eye_a[0]) + r);
            let (y0, y1) = (eye[1].min(eye_a[1]) - r, eye[1].max(eye_a[1]) + r);
            let (cx0, cx1, cy0, cy1) = b.grid.cells(x0, y0, x1, y1);
            for cy in cy0..=cy1 {
                tasks.push((bi, cy, cx0, cx1));
            }
        }
        let buckets = &self.buckets;
        let acc = tasks
            .par_iter()
            .fold(VisAcc::default, |mut acc, &(bi, cy, cx0, cx1)| {
                buckets[bi].grid.row(cy, cx0, cx1, |i| visit(&mut acc, i));
                acc
            })
            .reduce(VisAcc::default, VisAcc::merge);
        self.stats.upd_parts[0] = t0.elapsed().as_secs_f32() * 1000.0;
        let VisAcc {
            want,
            prio,
            near,
            visible,
            per_band,
            n_ent,
            keep,
            visited,
            handoffs,
            hidden,
            grace,
            pend,
            in_cells,
            n_fb,
            fb_lvl,
        } = acc;
        if self.cells.after_pass(&pend) {
            self.dirty_next = true;
        }
        self.stats.in_cells = in_cells;
        self.stats.n_fb = n_fb;
        self.stats.fb_lvl = fb_lvl;
        // grace clocks: start for new ones, forget the rest
        let now = Instant::now();
        let mut retire_new = HashMap::with_capacity(grace.len());
        for i in grace {
            retire_new.insert(i, self.retire.get(&i).copied().unwrap_or(now));
        }
        self.retire = retire_new;
        self.prev_drawn = visible.iter().map(|v| v.0).collect();
        self.last_update = Some(now);
        let d = &self.detail;
        self.stats.visited = visited;
        self.stats.handoffs = handoffs;
        self.stats.hidden = hidden;
        // requests: wanted models that are not cached or in flight, nearest first
        self.stats.upd_parts[1] = t0.elapsed().as_secs_f32() * 1000.0;
        let inflight = self.shared.inflight.lock().unwrap().clone();
        // Texture size by distance (full size within the HD band, then 1/2,
        // 1/4, 1/8) and a hard 64 px once the texture budget is used up.
        let over = self.tex_bytes as u64 > self.budget.textures || self.pressure > 0;
        let tex_for = |dist: f32| -> u32 {
            if over {
                return 64;
            }
            let r0 = d.radii[0].max(50.0);
            let div = if dist < r0 {
                1
            } else if dist < 2.5 * r0 {
                2
            } else if dist < 6.0 * r0 {
                4
            } else {
                8
            };
            (d.max_tex / div).max(64)
        };
        let tx_on = if d.textures { 1 } else { 0 };
        // Texture streaming: a model first loads with small textures (fast,
        // from the reduced copies), then reloads sharper when the camera is
        // close enough to need twice the size.
        let mut upgrades: Vec<Req> = Vec::new();
        if d.textures && !over {
            for (&m, &p) in &prio {
                let cached_texture = self
                    .cache
                    .get(&m)
                    .and_then(|slot| match slot {
                        Slot::Ready { tex, .. } => Some(*tex),
                        _ => None,
                    })
                    .or_else(|| {
                        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                        {
                            self.cache4.get(&m).and_then(|slot| match slot {
                                Slot4::Ready { tex, .. } => Some(*tex),
                                Slot4::Failed(_) => None,
                            })
                        }
                        #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
                        {
                            None
                        }
                    });
                if let Some(tex) = cached_texture {
                    let dist = near.get(&m).copied().unwrap_or(0.0);
                    let want_t = tex_for(dist);
                    if tex != u32::MAX
                        && want_t >= tex.saturating_mul(2)
                        && !inflight.contains(&m)
                        && self.pressure == 0
                    {
                        let inplace =
                            self.renderer.is_some() && !self.no_inplace_upgrade.contains(&m);
                        upgrades.push(Req {
                            model: m,
                            id: format!("{}|{}|{}|{}", data.name(m), d.drawable_lod, want_t, tx_on),
                            // Near foreground hero buildings sharpen promptly alongside
                            // distant loads instead of stalling behind 1000+ far props.
                            prio: if dist < 250.0 {
                                p * 2.0 + 35.0
                            } else {
                                p * 3.0 + 1.0
                            },
                            upgrade: inplace,
                        });
                    }
                }
            }
        }
        self.stats.upgrades = upgrades.len();
        let mut reqs: Vec<Req> = prio
            .iter()
            .filter(|(m, _)| {
                !self.cache.contains_key(*m)
                    && {
                        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                        {
                            !self.cache4.contains_key(*m)
                        }
                        #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
                        {
                            true
                        }
                    }
                    && !inflight.contains(m)
            })
            // Under memory pressure only the nearest models still load, and
            // over the hard cap nothing does.
            .filter(|(m, _)| match self.pressure {
                0 => true,
                1 => near.get(m).map_or(false, |&dd| dd < d.radii[0]),
                _ => false,
            })
            .map(|(&m, &p)| Req {
                model: m,
                id: format!(
                    "{}|{}|{}|{}",
                    data.name(m),
                    d.drawable_lod,
                    tex_for(near.get(&m).copied().unwrap_or(0.0)).min(FIRST_TEX),
                    tx_on
                ),
                prio: p,
                upgrade: false,
            })
            .collect();
        // never ask for more models than the count cap holds: past it each
        // load only evicts another wanted model, which is then asked for
        // again, and the view never settles. A full cache still takes a
        // model that comes before a resident one in load order (that one
        // makes room); the rest wait.
        let mut resident: Vec<f32> = self
            .cache
            .iter()
            .filter(|(_, s)| matches!(s, Slot::Ready { .. }))
            .map(|(m, _)| prio.get(m).copied().unwrap_or(f32::MAX))
            .collect();
        let room = self.budget.models.saturating_sub(resident.len() + inflight.len());
        let mut capped = false;
        if reqs.len() > room {
            reqs.sort_by(|a, b| {
                a.prio
                    .partial_cmp(&b.prio)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            // resident load order, last first
            resident.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
            let mut take = room;
            let mut worst = resident.into_iter();
            while take < reqs.len() {
                match worst.next() {
                    Some(w) if reqs[take].prio < w => take += 1,
                    _ => break,
                }
            }
            reqs.truncate(take);
            capped = true;
        }
        // at the cap with nothing left that may load: as complete as the
        // view gets (frames_ok)
        self.stats.capped = capped && reqs.is_empty() && inflight.is_empty();
        // Far texture reloads wait behind initial loads, while near-camera
        // (< 250 m) in-place upgrades interleave immediately so hero buildings
        // get full PBR/BC7/BC5 sharpness without stalling behind distant props.
        if !reqs.is_empty() {
            for u in &mut upgrades {
                if near.get(&u.model).copied().unwrap_or(f32::MAX) >= 250.0 {
                    u.prio += 1.0e6;
                }
            }
        }
        reqs.extend(upgrades);
        reqs.sort_by(|a, b| {
            a.prio
                .partial_cmp(&b.prio)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        // the queue holds the first 4000; the frame asks again once it drains
        self.stats.more_queued = reqs.len() > 4000;
        reqs.truncate(4000);
        let nq = reqs.len();
        *self.shared.queue.lock().unwrap() = reqs;
        self.shared.cv.notify_all();
        self.stats.entities = n_ent;
        self.stats.models_wanted = want.len();
        self.stats.queued = nq;
        self.stats.per_band = per_band;
        self.want = want;
        self.keep = keep;
        self.near_dist = near;
        self.visible = visible;
        self.stats.update_ms = t0.elapsed().as_secs_f32() * 1000.0;
    }

    fn apply_instances(&mut self, rs: &egui_wgpu::RenderState) {
        let ren = self.renderer.as_ref().unwrap();
        let mut inst_total = 0;
        let mut tris = 0;
        for (m, slot) in self.cache.iter_mut() {
            if let Slot::Ready {
                gm, used, tris: t, ..
            } = slot
            {
                match self.want.get(m) {
                    Some(v) => {
                        ren.set_instances(rs, gm, v);
                        *used = self.frame;
                        inst_total += v.len();
                        tris += *t * v.len();
                    }
                    None => {
                        gm.n_instances = 0;
                        // Keep 360°-ring models behind the camera fresh in LRU so turning
                        // 180° and back never ages or evicts high-res resident models.
                        if self.keep.contains(m) {
                            *used = self.frame;
                        }
                    }
                }
            }
        }
        self.stats.instances = inst_total;
        self.stats.tris = tris;
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn apply_instances_mtl4(&mut self, renderer: &mut Renderer3D4) {
        let mut instances = 0;
        let mut triangles = 0;
        for (&model, slot) in &mut self.cache4 {
            if let Slot4::Ready { gm, used, tris, .. } = slot {
                match self.want.get(&model) {
                    Some(values) => {
                        if let Err(error) = renderer.set_instances(gm, values) {
                            eprintln!("[map3d] MTL4 instance update for {model} failed: {error:#}");
                            *used = self.frame;
                            continue;
                        }
                        *used = self.frame;
                        instances += values.len();
                        triangles += *tris * values.len();
                    }
                    None => {
                        gm.n_instances = 0;
                        if self.keep.contains(&model) {
                            *used = self.frame;
                        }
                    }
                }
            }
        }
        self.stats.instances = instances;
        self.stats.tris = triangles;
    }

    /// Over the hard cap: discard finished loads instead of uploading them.
    fn drain_loads(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let mut any = false;
        while rx.try_recv().is_ok() {
            self.shared.unread.fetch_sub(1, Ordering::SeqCst);
            any = true;
        }
        any
    }

    /// Book in finished loads (the workers already uploaded them).
    fn poll_loads(&mut self, rs: &egui_wgpu::RenderState) -> bool {
        let Some(rx) = &self.rx else { return false };
        let t0 = Instant::now();
        let mut any = false;
        let ren = self.renderer.as_ref().unwrap();
        while t0.elapsed().as_millis() < 4 {
            let Ok((m, tex, res)) = rx.try_recv() else {
                break;
            };
            self.shared.unread.fetch_sub(1, Ordering::SeqCst);
            any = true;
            match res {
                Ok(WorkerResult::Wgpu(Loaded {
                    mut gm,
                    keys,
                    tris,
                    vb,
                    tb,
                    nm,
                    up_ms,
                })) => {
                    {
                        crate::gpu_draw::watch::at(2, 26);
                        let _done = Watch(2, 27);
                        let mut k = self.tex_keys.lock().unwrap();
                        let mut cache = self.tex_cache.lock().unwrap();
                        let mut names = Vec::with_capacity(keys.len());
                        for (key, bytes) in keys {
                            let r = self.tex_refs.entry(key.clone()).or_insert((0, 0));
                            r.0 += 1;
                            if bytes > 0 && r.1 == 0 {
                                r.1 = bytes;
                                self.tex_bytes += bytes;
                                k.insert(key.clone());
                            }
                            names.push(key);
                        }
                        if let Some(old) = self.model_texs.insert(m, names) {
                            Self::release_keys(
                                &mut self.tex_refs,
                                &mut cache,
                                &mut k,
                                &mut self.tex_bytes,
                                old,
                            );
                        }
                    }
                    if let Some(v) = self.want.get(&m) {
                        ren.set_instances(rs, &mut gm, v);
                    } else {
                        gm.n_instances = 0;
                    }
                    let td = Instant::now();
                    if let Some(Slot::Ready { gm: old, .. }) = self.cache.insert(
                        m,
                        Slot::Ready {
                            gm,
                            used: self.frame,
                            tris,
                            tex,
                        },
                    ) {
                        if let Some(d) = &self.dropper {
                            let _ = d.send(old);
                        }
                    }
                    let rest = td.elapsed().as_secs_f32() * 1000.0;
                    if up_ms + rest > self.slow_uploads.last().map_or(0.0, |s| s.0)
                        || self.slow_uploads.len() < 5
                    {
                        self.slow_uploads.push((
                            up_ms + rest,
                            up_ms,
                            rest,
                            vb,
                            tb,
                            nm.0,
                            nm.1,
                            nm.2,
                        ));
                        self.slow_uploads
                            .sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                        self.slow_uploads.truncate(5);
                    }
                }
                Ok(WorkerResult::WgpuTex(mut prep)) => {
                    let keys = std::mem::take(&mut prep.keys);
                    let applied = if let Some(Slot::Ready {
                        gm,
                        used,
                        tex: slot_tex,
                        ..
                    }) = self.cache.get_mut(&m)
                    {
                        if gm.apply_textures(prep) {
                            *used = self.frame;
                            *slot_tex = tex;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if applied {
                        crate::gpu_draw::watch::at(2, 26);
                        let _done = Watch(2, 27);
                        let mut k = self.tex_keys.lock().unwrap();
                        let mut cache = self.tex_cache.lock().unwrap();
                        let mut names = Vec::with_capacity(keys.len());
                        for (key, bytes) in keys {
                            let r = self.tex_refs.entry(key.clone()).or_insert((0, 0));
                            r.0 += 1;
                            if bytes > 0 && r.1 == 0 {
                                r.1 = bytes;
                                self.tex_bytes += bytes;
                                k.insert(key.clone());
                            }
                            names.push(key);
                        }
                        if let Some(old) = self.model_texs.insert(m, names) {
                            Self::release_keys(
                                &mut self.tex_refs,
                                &mut cache,
                                &mut k,
                                &mut self.tex_bytes,
                                old,
                            );
                        }
                    } else if self.cache.contains_key(&m) {
                        // Fallback to a full upload for non-array textures or material mismatch.
                        self.no_inplace_upgrade.insert(m);
                        self.dirty = true;
                    }
                }
                Ok(WorkerResult::Cpu(_)) => {
                    let error = "CPU model result received by the WGPU upload path".to_string();
                    eprintln!("[map3d] model {m}: {error}");
                    self.cache.insert(m, Slot::Failed(error));
                }
                Err(e) => {
                    self.cache.insert(m, Slot::Failed(e));
                }
            }
        }
        self.stats.upload_ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.shared.tex_over.store(
            self.tex_bytes as u64 > self.budget.textures || self.pressure > 0,
            Ordering::Relaxed,
        );
        any
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn poll_loads_mtl4(&mut self, renderer: &mut Renderer3D4) -> bool {
        if self.rx.is_none() {
            return false;
        }
        let t0 = Instant::now();
        let mut any = false;
        while t0.elapsed().as_millis() < 12 {
            let result = self.rx.as_ref().unwrap().try_recv();
            let Ok((model_id, tex_size, result)) = result else {
                break;
            };
            self.shared.unread.fetch_sub(1, Ordering::SeqCst);
            any = true;
            match result {
                Ok(WorkerResult::Cpu(model)) => {
                    if self.cache4.contains_key(&model_id) {
                        if let Err(error) = self.remove_model_mtl4(renderer, model_id) {
                            self.status = format!(
                                "MTL4 replacement cleanup for {model_id} failed: {error:#}"
                            );
                            eprintln!("[map3d] {}", self.status);
                            continue;
                        }
                    }

                    let upload_started = Instant::now();
                    let uploaded = renderer.upload_shared(&model, &mut self.tex_cache4);
                    let upload_ms = upload_started.elapsed().as_secs_f32() * 1000.0;
                    match uploaded {
                        Ok(mut gm) => {
                            let post_upload_started = Instant::now();
                            let mut keys = Vec::with_capacity(model.images.len());
                            for image in &model.images {
                                let byte_count = image.bytes();
                                let refs =
                                    self.tex_refs4.entry(image.key.clone()).or_insert((0, 0));
                                refs.0 += 1;
                                if byte_count > 0 && refs.1 == 0 {
                                    refs.1 = byte_count;
                                    self.tex_bytes = self.tex_bytes.saturating_add(byte_count);
                                }
                                keys.push(image.key.clone());
                            }
                            self.model_texs4.insert(model_id, keys);
                            if let Some(instances) = self.want.get(&model_id) {
                                if let Err(error) = renderer.set_instances(&mut gm, instances) {
                                    eprintln!("[map3d] MTL4 instance upload for {model_id} failed: {error:#}");
                                    gm.n_instances = 0;
                                }
                            } else {
                                gm.n_instances = 0;
                            }
                            self.cache4.insert(
                                model_id,
                                Slot4::Ready {
                                    gm,
                                    used: self.frame,
                                    tris: model.triangles,
                                    tex: tex_size,
                                },
                            );
                            let vertex_bytes = model
                                .meshes
                                .iter()
                                .map(|mesh| {
                                    mesh.verts.len() * std::mem::size_of::<glb::Vertex>()
                                        + mesh.indices.len() * 4
                                })
                                .sum::<usize>();
                            let texture_bytes = model
                                .images
                                .iter()
                                .map(|image| image.bytes())
                                .sum::<usize>();
                            let post_upload_ms =
                                post_upload_started.elapsed().as_secs_f32() * 1000.0;
                            let elapsed = upload_ms + post_upload_ms;
                            self.slow_uploads.push((
                                elapsed,
                                upload_ms,
                                post_upload_ms,
                                vertex_bytes,
                                texture_bytes,
                                model.meshes.len(),
                                model.materials.len(),
                                model.images.len(),
                            ));
                            self.slow_uploads
                                .sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                            self.slow_uploads.truncate(5);
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            eprintln!("[map3d] MTL4 upload for {model_id} failed: {message}");
                            self.cache4.insert(model_id, Slot4::Failed(message));
                        }
                    }
                }
                Ok(WorkerResult::Wgpu(_) | WorkerResult::WgpuTex(_)) => {
                    let error = "WGPU model result received by the MTL4 upload path".to_string();
                    eprintln!("[map3d] model {model_id}: {error}");
                    self.cache4.insert(model_id, Slot4::Failed(error));
                }
                Err(error) => {
                    self.cache4.insert(model_id, Slot4::Failed(error));
                }
            }
        }
        self.stats.upload_ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.shared.tex_over.store(
            self.tex_bytes as u64 > self.budget.textures || self.pressure > 0,
            Ordering::Relaxed,
        );
        any
    }

    /// Drop one reference to each texture key; free textures nobody uses.
    fn release_keys(
        refs: &mut HashMap<String, (u32, usize)>,
        cache: &mut HashMap<String, crate::render3d::Tex>,
        keys_set: &mut HashSet<String>,
        bytes: &mut usize,
        keys: Vec<String>,
    ) {
        for k in keys {
            if let Some(r) = refs.get_mut(&k) {
                r.0 = r.0.saturating_sub(1);
                if r.0 == 0 {
                    *bytes = bytes.saturating_sub(r.1);
                    refs.remove(&k);
                    cache.remove(&k);
                    keys_set.remove(&k);
                }
            }
        }
    }

    fn remove_model(&mut self, m: u32) {
        crate::gpu_draw::watch::at(2, 28);
        let _done = Watch(2, 29);
        if let (Some(Slot::Ready { gm, .. }), Some(d)) = (self.cache.remove(&m), &self.dropper) {
            let _ = d.send(gm);
        }
        if let Some(keys) = self.model_texs.remove(&m) {
            let mut k = self.tex_keys.lock().unwrap();
            let mut cache = self.tex_cache.lock().unwrap();
            Self::release_keys(
                &mut self.tex_refs,
                &mut cache,
                &mut k,
                &mut self.tex_bytes,
                keys,
            );
        }
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn remove_model_mtl4(
        &mut self,
        renderer: &mut Renderer3D4,
        model_id: u32,
    ) -> anyhow::Result<()> {
        if let Some(Slot4::Ready { gm, .. }) = self.cache4.get(&model_id) {
            renderer.release_model(gm)?;
        }
        self.cache4.remove(&model_id);
        if let Some(keys) = self.model_texs4.remove(&model_id) {
            let mut worker_keys = self.tex_keys.lock().unwrap();
            for key in keys {
                let Some((count, bytes)) = self.tex_refs4.get_mut(&key) else {
                    continue;
                };
                if *count == 1 {
                    if let Some(texture) = self.tex_cache4.get(&key) {
                        renderer.release_texture(texture)?;
                    }
                    self.tex_bytes = self.tex_bytes.saturating_sub(*bytes);
                    self.tex_refs4.remove(&key);
                    self.tex_cache4.remove(&key);
                    worker_keys.remove(&key);
                } else {
                    *count = count.saturating_sub(1);
                }
            }
        }
        Ok(())
    }

    fn ready_by_distance(&self) -> Vec<(f32, u32)> {
        let mut v: Vec<(f32, u32)> = self
            .cache
            .iter()
            .filter(|(_, s)| matches!(s, Slot::Ready { .. }))
            .map(|(m, _)| (self.near_dist.get(m).copied().unwrap_or(f32::MAX), *m))
            .collect();
        v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        v
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn ready_by_distance_mtl4(&self) -> Vec<(f32, u32)> {
        let mut values: Vec<(f32, u32)> = self
            .cache4
            .iter()
            .filter_map(|(&model, slot)| match slot {
                Slot4::Ready { .. } => Some((
                    self.near_dist.get(&model).copied().unwrap_or(f32::MAX),
                    model,
                )),
                Slot4::Failed(_) => None,
            })
            .collect();
        values.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        values
    }

    /// Keep the resident set inside the RAM-derived budget: a model-count
    /// cap (off-screen models first, then the farthest), everything off
    /// screen dropped under pressure, and over the hard cap the farthest
    /// fifth of the visible models on every check.
    fn evict(&mut self) {
        // Freeing GPU objects costs; spread big evictions over frames.
        let t0 = Instant::now();
        let out_of_time = |t0: &Instant| t0.elapsed().as_secs_f32() * 1000.0 > EVICT_MS;
        self.evict_more = false;
        let ready = self
            .cache
            .values()
            .filter(|s| matches!(s, Slot::Ready { .. }))
            .count();
        let cap = if self.pressure > 0 {
            0
        } else {
            self.budget.models
        };
        let idle_cap = if self.pressure > 0 {
            0
        } else {
            (self.budget.models / 2)
                .max(IDLE_MODEL_CAP_MIN)
                .min(self.budget.models)
        };
        let mut off: Vec<(u64, u32)> = self
            .cache
            .iter()
            .filter_map(|(m, s)| match s {
                Slot::Ready { used, .. } if !self.keep.contains(m) => Some((*used, *m)),
                _ => None,
            })
            .collect();
        let drop_total = ready.saturating_sub(cap);
        let drop_idle = off.len().saturating_sub(idle_cap);
        let n = drop_total.max(drop_idle).min(off.len());
        if n > 0 {
            off.sort_unstable();
            for (_, m) in off.into_iter().take(n) {
                if out_of_time(&t0) {
                    self.evict_more = true;
                    return;
                }
                self.remove_model(m);
            }
        }

        if self.pressure >= 2 && !self.shed_done {
            // over the hard cap: the farthest fifth of what is on screen, once per check
            self.shed_done = true;
            let vis = self.ready_by_distance();
            let n = vis.len() / 5;
            for (_, m) in vis.into_iter().take(n) {
                self.remove_model(m);
            }
        }
        let ready_now = self
            .cache
            .values()
            .filter(|s| matches!(s, Slot::Ready { .. }))
            .count();
        if ready_now > self.budget.models {
            let vis = self.ready_by_distance();
            for (_, m) in vis.into_iter().take(ready_now - self.budget.models) {
                if out_of_time(&t0) {
                    self.evict_more = true;
                    return;
                }
                self.remove_model(m);
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn evict_mtl4(&mut self, renderer: &mut Renderer3D4) {
        let start = Instant::now();
        self.evict_more = false;
        let ready_count = self
            .cache4
            .values()
            .filter(|slot| matches!(slot, Slot4::Ready { .. }))
            .count();
        let cap = if self.pressure > 0 {
            0
        } else {
            self.budget.models
        };
        let idle_cap = if self.pressure > 0 {
            0
        } else {
            (self.budget.models / 2)
                .max(IDLE_MODEL_CAP_MIN)
                .min(self.budget.models)
        };
        let mut candidates: Vec<(u64, u32)> = self
            .cache4
            .iter()
            .filter_map(|(&model, slot)| match slot {
                Slot4::Ready { used, .. } if !self.keep.contains(&model) => Some((*used, model)),
                _ => None,
            })
            .collect();
        candidates.sort_unstable();
        let drop_n = ready_count
            .saturating_sub(cap)
            .max(candidates.len().saturating_sub(idle_cap));
        let mut to_remove: Vec<u32> = candidates
            .into_iter()
            .take(drop_n)
            .map(|(_, model)| model)
            .collect();
        if self.pressure >= 2 && !self.shed_done {
            self.shed_done = true;
            to_remove.extend(
                self.ready_by_distance_mtl4()
                    .into_iter()
                    .take(ready_count / 5)
                    .map(|(_, model)| model),
            );
        }
        let remaining = ready_count.saturating_sub(to_remove.len());
        if remaining > self.budget.models {
            to_remove.extend(
                self.ready_by_distance_mtl4()
                    .into_iter()
                    .take(remaining - self.budget.models)
                    .map(|(_, model)| model),
            );
        }
        to_remove.sort_unstable();
        to_remove.dedup();
        for model in to_remove {
            if start.elapsed().as_secs_f32() * 1000.0 > EVICT_MS {
                self.evict_more = true;
                break;
            }
            if let Err(error) = self.remove_model_mtl4(renderer, model) {
                self.status = format!("MTL4 model eviction failed: {error:#}");
                eprintln!("[map3d] {}", self.status);
                break;
            }
        }
    }

    /// Sample memory twice a second; refresh the stream when the pressure
    /// level changes (and keep shedding while over the hard cap).
    fn check_memory(&mut self) {
        if self
            .mem_checked
            .map_or(false, |t| t.elapsed().as_millis() < 500)
        {
            return;
        }
        self.mem_checked = Some(Instant::now());
        self.mem = mem::query();
        // The process figure keeps memory the allocator and the graphics
        // driver hold on to after eviction, so on its own it never comes
        // back down. Judge pressure by the map's own estimate (RAM at open
        // plus GPU data, x1.6 as measured downtown), capped by the process
        // figure; the low-free-RAM guard still uses the real numbers.
        let base = *self.base_ram.get_or_insert(self.mem.process);
        // On discrete GPUs dedicated VRAM lives on the card rather than in
        // system RAM (only driver host mirrors/staging cost RAM); unified
        // memory shares physical RAM directly.
        let gpu_ram_mult = if cfg!(windows) && mem::gpu_vram_total().is_some() {
            1.0
        } else {
            1.4
        };
        let est = base + (self.gpu_bytes() as f64 * gpu_ram_mult) as u64;
        self.mem_est = est.min(self.mem.process);
        self.perf.peak_ram = self.perf.peak_ram.max(self.mem.process);
        self.perf.peak_est = self.perf.peak_est.max(self.mem_est);
        let p_ram = self.budget.pressure(&mem::MemInfo {
            process: self.mem_est,
            ..self.mem
        });
        // GPU memory: guard against transient Vulkan/WGPU staging or resize
        // shared-memory spikes falsely clamping a large GPU down to ~3 GB.
        let mut p_gpu = 0u8;
        if let Some((ded, shr)) = mem::gpu_process() {
            let shr0 = *self.gpu_shared0.get_or_insert(shr);
            let total = ded + shr;
            self.gpu_real = (ded, shr);
            self.perf.peak_gpu = self.perf.peak_gpu.max(total);
            self.perf.peak_gpu_shared = self.perf.peak_gpu_shared.max(shr.saturating_sub(shr0));
            let (pg, lowered_cap) = eval_gpu_pressure(
                ded,
                shr,
                shr0,
                mem::gpu_vram_total(),
                self.pressure,
                &mut self.gpu_cap,
                &mut self.gpu_spill_streak,
            );
            if let Some(cap) = lowered_cap {
                eprintln!(
                    "[map3d] GPU memory full ({:.1} GB dedicated, {:.1} GB spilled): GPU budget {:.1} GB",
                    mem::gb(ded),
                    mem::gb(shr.saturating_sub(shr0)),
                    mem::gb(cap)
                );
            }
            p_gpu = pg;
        }
        let p = p_ram.max(p_gpu);
        self.shed_done = false;
        self.shared.hard.store(p >= 2, Ordering::Relaxed);
        self.shared.tex_over.store(
            self.tex_bytes as u64 > self.budget.textures || p > 0,
            Ordering::Relaxed,
        );
        if p != self.pressure || p >= 2 {
            self.pressure = p;
            self.dirty = true;
        }
    }

    fn overlay_lines(&mut self, data: &MapData) -> (Vec<LineV>, Vec<LineV>) {
        let eye = self.cam.eye();
        if let Some((e, h, r, l, a, b)) = &self.lines_cache {
            if (*e - eye).length() < 40.0
                && *h == self.tod
                && *r == self.show_roads
                && *l == self.show_lights
            {
                return (a.clone(), b.clone());
            }
        }
        let er = rage(eye);
        let mut under = Vec::new();
        let top = Vec::new();
        if self.show_roads {
            let rr = 1500.0;
            data.road_grid
                .query(er[0] - rr, er[1] - rr, er[0] + rr, er[1] + rr, |i| {
                    let r = &data.roads[i as usize];
                    let c = map2d::ramp((r.speed / 35.0).clamp(0.0, 1.0));
                    let col = [c.r(), c.g(), c.b(), 255];
                    under.push(LineV {
                        pos: (gl(r.a) + Vec3::Y * 0.4).into(),
                        col,
                    });
                    under.push(LineV {
                        pos: (gl(r.b) + Vec3::Y * 0.4).into(),
                        col,
                    });
                });
        }
        if self.show_lights {
            let lr = 700.0;
            let hour = (self.tod.floor() as u32).min(23);
            data.light_grid
                .query(er[0] - lr, er[1] - lr, er[0] + lr, er[1] + lr, |i| {
                    let l = &data.lights[i as usize];
                    if l.flags & 1 != 0
                        || l.mask & (1 << hour) == 0
                        || (l.flags & 2 != 0 && (7..19).contains(&hour))
                    {
                        return;
                    }
                    let col = [l.rgb_type[0], l.rgb_type[1], l.rgb_type[2], 255];
                    let p = gl(l.pos);
                    let s = 0.25 + l.range.min(40.0) * 0.02;
                    for d in [Vec3::X, Vec3::Y, Vec3::Z] {
                        under.push(LineV {
                            pos: (p - d * s).into(),
                            col,
                        });
                        under.push(LineV {
                            pos: (p + d * s).into(),
                            col,
                        });
                    }
                });
        }
        self.lines_cache = Some((
            eye,
            self.tod,
            self.show_roads,
            self.show_lights,
            under.clone(),
            top.clone(),
        ));
        (under, top)
    }

    /// Gathers the placed exterior lights that are on at this hour: those
    /// near the camera for the shading (lights.rs grid), and coronas for
    /// those within a few kilometres. Again only when the camera has moved
    /// some metres or the hour changes.
    fn gather_lights(&mut self, data: &MapData) {
        let eye = self.cam.eye();
        let hour = (self.tod.floor() as u32).min(23);
        let on = self.placed_lights;
        if let Some((e, h, o)) = self.lights_key {
            // The shading light grid spans ±512 m (shade_r = 768 m), so 32 m
            // of travel leaves >= 480 m of shaded lights ahead of the camera
            // while cutting flythrough rebuild frequency by 4x.
            if h == hour && o == on && (e - eye).length_squared() < 32.0 * 32.0 {
                return;
            }
        }
        self.lights_key = Some((eye, hour, on));
        if !on {
            self.lights_new = Some((Vec::new(), Vec::new(), Vec::new()));
            return;
        }
        // shaded within the grid, coronas of bright lights to GLOW_FAR
        const GLOW_FAR: f32 = 3000.0;
        const GLOW_NEAR: f32 = 600.0;
        let shade_r = crate::lights::N as f32 * crate::lights::CELL * 0.75;
        let glow_far2 = GLOW_FAR * GLOW_FAR;
        let glow_near2 = GLOW_NEAR * GLOW_NEAR;
        let shade_r2 = shade_r * shade_r;
        const SMALL_GLOW_R2: f32 = 150.0 * 150.0;
        let er = rage(eye);
        static LIN_LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
        let lut = LIN_LUT.get_or_init(|| std::array::from_fn(|b| (b as f32 / 255.0).powf(2.2)));
        let mut shade = Vec::new();
        let mut glows = Vec::new();
        data.light_grid.query(er[0] - GLOW_FAR, er[1] - GLOW_FAR, er[0] + GLOW_FAR, er[1] + GLOW_FAR, |i| {
            let l = &data.lights[i as usize];
            if l.flags & 1 != 0 || l.mask & (1 << hour) == 0 || (l.flags & 2 != 0 && (7..19).contains(&hour)) {
                return;
            }
            if !(l.intensity > 0.0) || !(l.range > 0.0) {
                return;
            }
            let (dx, dy) = (l.pos[0] - er[0], l.pos[1] - er[1]);
            let d2 = dx * dx + dy * dy;
            if d2 >= glow_far2 {
                return;
            }
            let want_shade = d2 < shade_r2 && l.range >= 1.0;
            // Suppress bright placed-light billboard coronas during full daylight (8..18 h)
            // so 100,000-intensity beacons/floodlights never bloom into blinding white squares.
            let daylight = (8..18).contains(&hour);
            let want_glow = !daylight
                && (d2 < glow_near2 || l.intensity >= 50.0)
                && (d2 < SMALL_GLOW_R2 || l.range >= 3.0);
            if !want_shade && !want_glow {
                return;
            }
            let p = gl(l.pos);
            let col = [lut[l.rgb_type[0] as usize], lut[l.rgb_type[1] as usize], lut[l.rgb_type[2] as usize]];
            if want_shade {
                let shade_int = l.intensity.min(250.0);
                shade.push(crate::lights::GpuLight {
                    pos_range: [p.x, p.y, p.z, l.range.min(60.0)],
                    col_fe: [col[0] * shade_int, col[1] * shade_int, col[2] * shade_int, l.falloff_exp],
                });
            }
            // small decorative lights (range under 3 m) glow only near; clamp extreme
            // beacon intensities so night coronas stay clean without whiteout bloom squares.
            if want_glow {
                glows.push(crate::lights::Glow {
                    pos: [p.x, p.y, p.z, l.intensity.min(120.0)],
                    col: [col[0], col[1], col[2], 0.0],
                });
            }
        });
        let (lights, grid) = crate::lights::pack(eye, &shade);
        self.lights_new = Some((lights, grid, glows));
    }

    /// Ray pick against the visible entities' bboxes.
    fn pick(&self, data: &MapData, ray_o: Vec3, ray_d: Vec3) -> Option<u32> {
        let o = rage(ray_o);
        let dd = rage(ray_d);
        let mut best: Option<(f32, u32)> = None;
        for &(i, _) in &self.visible {
            let e = &data.ents[i as usize];
            // to entity-local (rotate by -yaw)
            let (s, c) = (-e.yaw).sin_cos();
            let px = o[0] - e.pos[0];
            let py = o[1] - e.pos[1];
            let lo = [px * c - py * s, px * s + py * c, o[2] - e.pos[2]];
            let ld = [dd[0] * c - dd[1] * s, dd[0] * s + dd[1] * c, dd[2]];
            let (mut t0, mut t1) = (0.0f32, f32::MAX);
            let mut hit = true;
            for k in 0..3 {
                if ld[k].abs() < 1e-9 {
                    if lo[k] < e.lo[k] || lo[k] > e.hi[k] {
                        hit = false;
                        break;
                    }
                } else {
                    let a = (e.lo[k] - lo[k]) / ld[k];
                    let b = (e.hi[k] - lo[k]) / ld[k];
                    t0 = t0.max(a.min(b));
                    t1 = t1.min(a.max(b));
                }
            }
            if hit && t0 <= t1 {
                // prefer small boxes on ties (a prop on a ground tile)
                let vol = (e.hi[0] - e.lo[0]) * (e.hi[1] - e.lo[1]) * (e.hi[2] - e.lo[2]);
                let key = t0 + vol.cbrt() * 0.05;
                if std::env::var_os("SIXNG_PICK_ALL").is_some() && t0 < 600.0 {
                    let hidden = match self.cache.get(&e.model) {
                        Some(Slot::Ready { gm, .. }) => {
                            gm.mat_summary()
                                .iter()
                                .filter(|l| l.contains("alpha 1") && l.ends_with(", 0.0]"))
                                .count()
                                .to_string()
                                + "/"
                                + &gm.mat_summary().len().to_string()
                        }
                        _ => "not loaded".into(),
                    };
                    eprintln!(
                        "  hit t {:.0} ent {} {} model {} lod {} kind {} hidden mats {}",
                        t0,
                        i,
                        data.name(e.name),
                        data.name(e.model),
                        e.lod,
                        e.kind,
                        hidden
                    );
                    if let Some(Slot::Ready { gm, tex, .. }) = self.cache.get(&e.model) {
                        eprintln!(
                            "    tex cap {tex}, cell use {}",
                            self.cells.view().use_of(i)
                        );
                        for (k, l) in gm.mat_summary().iter().enumerate() {
                            let n: u32 = gm
                                .meshes
                                .iter()
                                .filter(|m| m.material == k)
                                .map(|m| m.n_idx / 3)
                                .sum();
                            if n > 0 {
                                eprintln!("    {n} tris: {l}");
                            }
                        }
                    }
                }
                if best.map_or(true, |b| key < b.0) {
                    best = Some((key, i));
                }
            }
        }
        best.map(|b| b.1)
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        render_state: Option<&egui_wgpu::RenderState>,
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))] mut metal4_renderer: Option<
            &mut Renderer3D4,
        >,
    ) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let t_open = *self.perf.t_open.get_or_insert(now);
        if let Some(l) = self.perf.last_frame.replace(now) {
            let ms = (now - l).as_secs_f32() * 1000.0;
            self.perf.frame_ms.push_back(ms);
            if self.perf.frame_ms.len() > 240 {
                self.perf.frame_ms.pop_front();
            }
            if self.auto.fly_from.is_some() && !self.auto.fly_done {
                self.auto.fly_ms.push(ms);
                // the interval holds the previous frame's work
                let st = &self.stats;
                let (w, b) = if st.frame_upd > 0.0 {
                    (st.upd_parts[0], st.upd_parts[1])
                } else {
                    (0.0, 0.0)
                };
                self.auto.fly_slow.push((
                    ms,
                    [
                        st.phase[3],
                        st.phase[0],
                        st.frame_upd,
                        st.upload_ms,
                        st.frame_apply,
                        st.phase[1],
                        st.render_ms,
                        st.draws as f32,
                        w,
                        b,
                        st.evict_ms,
                    ],
                ));
                self.auto
                    .fly_slow
                    .sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
                self.auto.fly_slow.truncate(6);
            }
        }
        if render_state.is_none() && {
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            {
                metal4_renderer.is_none()
            }
            #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
            {
                true
            }
        } {
            ui.label("No supported 3D renderer is available.");
            return;
        }
        let Some(data) = self.data.clone() else {
            ui.label("Loading the baked map (work/map) …  Bake it first if this stays: sixng-gui --bake-map");
            ctx.request_repaint();
            return;
        };
        if self.perf.data_s.is_none() {
            self.perf.data_s = Some(t_open.elapsed().as_secs_f32());
        }
        self.frame += 1;
        if let Some(rs) = render_state {
            if self.renderer.is_none() {
                let ai = rs.adapter.get_info();
                eprintln!(
                    "[map3d] adapter {} ({:?}, {:?}) present {:?}",
                    ai.name, ai.backend, ai.device_type, rs.target_format
                );
                let mut ren = Renderer3D::new_map(rs);
                ren.shadows = !self.no_shadows;
                self.renderer = Some(ren);
                let bc = rs
                    .device
                    .features()
                    .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
                    && std::env::var_os("SIXNG_MAP_NO_BC").is_none();
                self.shared.bc.store(bc, Ordering::Relaxed);
                eprintln!(
                    "[map3d] block-compressed textures: {}",
                    if bc { "on" } else { "off" }
                );
            }
            let gpu = Gpu {
                device: rs.device.clone(),
                queue: rs.queue.clone(),
                up: self.renderer.as_ref().unwrap().uploader(),
            };
            self.cells.start(
                gpu.device.clone(),
                gpu.queue.clone(),
                gpu.up.clone(),
                &self.game,
                &self.work,
            );
            self.start_workers(Some(gpu));
        } else {
            self.shared.bc.store(false, Ordering::Relaxed);
            self.cells.on = false;
            self.start_workers(None);
        }
        // cells only with the default view settings (they bake those in)
        let cells_on = render_state.is_some()
            && self.shared.bc.load(Ordering::Relaxed)
            && self.kinds.iter().all(|&k| k)
            && self.lods.iter().all(|&l| l)
            && !self.show_proxies
            && std::env::var_os("SIXNG_MAP_NO_CELLS").is_none();
        if cells_on != self.cells.on {
            self.cells.on = cells_on;
            self.dirty = true;
        }
        if self.dirty_next {
            self.dirty_next = false;
            self.dirty = true;
        }
        if self.cells.poll() {
            self.dirty = true;
        }
        // side panel
        egui::Panel::right("map3d_side")
            .resizable(true)
            .default_size(300.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.side_ui(ui));
            });
        if self.detail_level_changed() {
            self.dirty = true;
        }
        // uploads first, then visibility
        let tph = Instant::now();
        self.check_memory();
        let got = if self.pressure >= 2 {
            self.drain_loads()
        } else if let Some(rs) = render_state {
            self.poll_loads(rs)
        } else {
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            {
                self.poll_loads_mtl4(metal4_renderer.as_deref_mut().unwrap())
            }
            #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
            {
                false
            }
        };
        self.stats.frame_upd = 0.0;
        self.stats.frame_apply = 0.0;
        self.stats.evict_ms = 0.0;
        let eye = self.cam.eye();
        // camera velocity (RAGE m/s), smoothed over ~0.3 s
        match self.vel_at {
            Some((p, t)) if t.elapsed().as_secs_f32() >= 0.1 => {
                let dt = t.elapsed().as_secs_f32();
                let v = Vec3::from(rage(eye)) - p;
                let v = if v.length() > 2000.0 {
                    Vec3::ZERO
                } else {
                    v / dt
                }; // teleports do not count
                self.vel = self.vel.lerp(v, (dt / 0.3).min(1.0));
                self.vel_at = Some((Vec3::from(rage(eye)), Instant::now()));
            }
            None => self.vel_at = Some((Vec3::from(rage(eye)), Instant::now())),
            _ => {}
        }
        // the queue held only part of the requests: ask for the rest once it
        // has drained (a still camera never reruns the update otherwise)
        if self.stats.more_queued
            && self.shared.queue.lock().unwrap().is_empty()
            && self.shared.inflight.lock().unwrap().is_empty()
        {
            self.dirty = true;
        }
        // entities on their grace time: only refresh once a grace clock actually expires
        if self
            .retire
            .values()
            .any(|t| t.elapsed().as_secs_f32() > RETIRE_GRACE_S)
        {
            self.dirty = true;
        }
        // freshly loaded models finish active cell handovers immediately instead of
        // waiting until the camera moves or a timeout fires
        if got && (self.cells.has_handover() || !self.retire.is_empty()) {
            self.dirty = true;
        }
        let moved = (eye - self.last_eye).length();
        let turned = self.cam.forward().dot(self.last_fwd) < 0.995;
        if self.dirty
            || moved > 15.0
            || turned
            || self.last_kinds != self.kinds
            || self.last_lods != self.lods
            || self.last_proxies != self.show_proxies
            || self.last_detail.as_ref() != Some(&self.detail)
        {
            let lod_changed = self.last_detail.as_ref().map_or(false, |d| {
                d.drawable_lod != self.detail.drawable_lod
                    || d.textures != self.detail.textures
                    || d.max_tex != self.detail.max_tex
            });
            if lod_changed {
                if render_state.is_some() {
                    let ids: Vec<u32> = self.cache.keys().copied().collect();
                    for model in ids {
                        self.remove_model(model);
                    }
                    self.cache.clear();
                    self.tex_cache.lock().unwrap().clear();
                    self.tex_bytes = 0;
                    self.tex_refs.clear();
                    self.model_texs.clear();
                    self.no_inplace_upgrade.clear();
                    self.tex_keys.lock().unwrap().clear();
                } else {
                    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                    if let Some(renderer) = metal4_renderer.as_deref_mut() {
                        let ids: Vec<u32> = self.cache4.keys().copied().collect();
                        for model in ids {
                            if let Err(error) = self.remove_model_mtl4(renderer, model) {
                                self.status = format!("MTL4 cache reset failed: {error:#}");
                                eprintln!("[map3d] {}", self.status);
                                break;
                            }
                        }
                    }
                }
            }
            self.update_visible(&data);
            self.bld_ready_dirty = true;
            self.stats.frame_upd = self.stats.update_ms;
            self.last_eye = eye;
            self.last_fwd = self.cam.forward();
            self.last_detail = Some(self.detail.clone());
            self.last_kinds = self.kinds;
            self.last_lods = self.lods;
            self.last_proxies = self.show_proxies;
            self.dirty = false;
            let ta = Instant::now();
            if let Some(rs) = render_state {
                self.apply_instances(rs);
                self.evict();
            } else {
                #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                if let Some(renderer) = metal4_renderer.as_deref_mut() {
                    self.apply_instances_mtl4(renderer);
                    self.evict_mtl4(renderer);
                }
            }
            let te = Instant::now();
            self.stats.evict_ms = te.elapsed().as_secs_f32() * 1000.0;
            self.govern();
            self.stats.frame_apply = ta.elapsed().as_secs_f32() * 1000.0;
        } else if got || self.evict_more {
            self.bld_ready_dirty = true;
            let ta = Instant::now();
            if self.evict_more {
                if render_state.is_some() {
                    self.evict();
                } else {
                    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                    if let Some(renderer) = metal4_renderer.as_deref_mut() {
                        self.evict_mtl4(renderer);
                    }
                }
            }
            if let Some(rs) = render_state {
                self.apply_instances(rs);
            } else {
                #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                if let Some(renderer) = metal4_renderer.as_deref_mut() {
                    self.apply_instances_mtl4(renderer);
                }
            }
            self.govern();
            self.stats.frame_apply = ta.elapsed().as_secs_f32() * 1000.0;
        }
        self.stats.phase[0] = tph.elapsed().as_secs_f32() * 1000.0;
        let tph = Instant::now();
        let er = rage(eye);
        if self.show_terrain {
            if !self.world.started() {
                let wgpu_up = render_state.map(|rs| world3d::WgpuUpload {
                    device: rs.device.clone(),
                    queue: rs.queue.clone(),
                    uploader: self.renderer.as_ref().unwrap().uploader(),
                });
                self.world.start(
                    Arc::new(data.h8.clone()),
                    Some((self.game.clone(), self.work.clone())),
                    wgpu_up,
                );
            }
            if render_state.is_some() && self.world.poll() {
                ctx.request_repaint();
            }
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            if render_state.is_none() {
                if let Some(renderer) = metal4_renderer.as_deref_mut() {
                    match self.world.poll_mtl4(renderer, 4.0) {
                        Ok(true) => ctx.request_repaint(),
                        Ok(false) => {}
                        Err(error) => {
                            self.status = format!("MTL4 terrain upload failed: {error:#}");
                            eprintln!("[map3d] {}", self.status);
                        }
                    }
                }
            }
            if self.bld_ready_dirty {
                self.update_building_readiness(&data);
                self.bld_ready_dirty = false;
            }
        }
        {
            let inflight = self.shared.inflight.lock().unwrap().len();
            let queued = self.shared.queue.lock().unwrap().len();
            self.stats.inflight = inflight + self.shared.unread.load(Ordering::SeqCst);
            self.stats.queued = queued;
            if render_state.is_some() {
                self.stats.models_ready = self
                    .cache
                    .values()
                    .filter(|s| matches!(s, Slot::Ready { .. }))
                    .count();
                self.stats.failed = self
                    .cache
                    .values()
                    .filter(|s| matches!(s, Slot::Failed(_)))
                    .count();
                self.stats.textures = self.tex_cache.lock().unwrap().len();
            } else {
                #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                {
                    self.stats.models_ready = self
                        .cache4
                        .values()
                        .filter(|s| matches!(s, Slot4::Ready { .. }))
                        .count();
                    self.stats.failed = self
                        .cache4
                        .values()
                        .filter(|s| matches!(s, Slot4::Failed(_)))
                        .count();
                    self.stats.textures = self.tex_cache4.len();
                }
            }
            self.stats.tex_gb = self.tex_bytes as f32 / (1u64 << 30) as f32;
        }

        // viewport
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
        self.cam.near = 0.5;
        self.cam.far = (self.detail.radii[5] * 1.3).max(3000.0);
        self.cam.handle(ui, &resp);
        // fly speed: the camera handler moves near*400 m/s; scale with height
        if resp.hovered() {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            let ground = data.height(er[0], er[1]).unwrap_or(0.0);
            let alt = (er[2] - ground).max(2.0);
            let sp = (alt * 0.8).clamp(8.0, 600.0)
                * self.speed
                * dt
                * if ui.input(|i| i.modifiers.shift) {
                    4.0
                } else {
                    1.0
                };
            let f = self.cam.forward();
            let right = f.cross(Vec3::Y).normalize_or_zero();
            ui.input(|i| {
                if i.key_down(egui::Key::W) || i.key_down(egui::Key::ArrowUp) {
                    self.cam.eye += f * sp;
                }
                if i.key_down(egui::Key::S) || i.key_down(egui::Key::ArrowDown) {
                    self.cam.eye -= f * sp;
                }
                if i.key_down(egui::Key::A) || i.key_down(egui::Key::ArrowLeft) {
                    self.cam.eye -= right * sp;
                }
                if i.key_down(egui::Key::D) || i.key_down(egui::Key::ArrowRight) {
                    self.cam.eye += right * sp;
                }
                if i.key_down(egui::Key::E) || i.key_down(egui::Key::PageUp) {
                    self.cam.eye += Vec3::Y * sp;
                }
                if i.key_down(egui::Key::Q) || i.key_down(egui::Key::PageDown) {
                    self.cam.eye -= Vec3::Y * sp;
                }
            });
        }
        let ppp = ctx.pixels_per_point();
        let px = [(rect.width() * ppp) as u32, (rect.height() * ppp) as u32];
        self.size = px;
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let ndc_x = (p.x - rect.left()) / rect.width() * 2.0 - 1.0;
                let ndc_y = 1.0 - (p.y - rect.top()) / rect.height() * 2.0;
                let aspect = rect.width() / rect.height();
                let inv = (self.cam.proj(aspect) * self.cam.view()).inverse();
                // reversed Z: 1 = near plane
                let a = inv.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
                let b = inv.project_point3(Vec3::new(ndc_x, ndc_y, 0.5));
                self.picked = self.pick(&data, self.cam.eye(), (b - a).normalize());
            }
        }
        let (mut under, top) = self.overlay_lines(&data);
        self.gather_lights(&data);
        if self.sectors.on {
            let e = rage(self.cam.eye());
            under.extend(self.sectors.lines3d(&data, [e[0], e[1]]));
        }
        if self.show_terrain {
            self.cam.far = 150_000.0;
            let ready = &self.bld_ready;
            let cells_ref = &self.cells;
            let ok = |r: [f32; 4]| -> bool {
                if cells_ref.has_loading_in_rect(r) {
                    return false;
                }
                let c0 = ((r[0] - crate::mapbake::X0) / 128.0).floor() as i32;
                let c1 = ((r[2] - crate::mapbake::X0) / 128.0).ceil() as i32;
                let r0 = ((crate::mapbake::Y1 - r[3]) / 128.0).floor() as i32;
                let r1 = ((crate::mapbake::Y1 - r[1]) / 128.0).ceil() as i32;
                for cy in r0..r1 {
                    for cx in c0..c1 {
                        if let Some(&(w, l)) = ready.get(&(cx, cy)) {
                            if (l as f32) < 0.9 * w as f32 {
                                return false;
                            }
                        }
                    }
                }
                true
            };
            let view = world3d::View {
                cam: &self.cam,
                aspect: rect.width() / rect.height().max(1.0),
                viewport_h: px[1] as f32,
                tau: self.world_tau,
                ground_r: self.ground_radius(),
                ground_ok: &ok,
            };
            if render_state.is_some() {
                self.world.select(&view);
            } else {
                #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                if let Some(renderer) = metal4_renderer.as_deref_mut() {
                    if let Err(error) = self.world.select_mtl4(&view, renderer) {
                        self.status = format!("MTL4 terrain eviction failed: {error:#}");
                        eprintln!("[map3d] {}", self.status);
                    }
                }
            }
        }
        self.stats.phase[1] = tph.elapsed().as_secs_f32() * 1000.0;
        // thinner fog higher up, so the whole map shows when zoomed out
        let mut look = self.look.clone();
        let alt = (er[2] - data.height(er[0], er[1]).unwrap_or(0.0)).max(1.0);
        look.fog *= (400.0 / (alt + 400.0)).min(1.0);
        let lod_k = self.detail.radii[0] / 330.0;
        let cell_list = if self.cells.on {
            let aspect = self.size[0] as f32 / self.size[1].max(1) as f32;
            let vp = self.cam.proj(aspect) * self.cam.view();
            let planes: Vec<glam::Vec4> = [
                vp.row(3) + vp.row(0),
                vp.row(3) - vp.row(0),
                vp.row(3) + vp.row(1),
                vp.row(3) - vp.row(1),
            ]
            .iter()
            .map(|p| *p / p.truncate().length().max(1e-6))
            .collect();
            let in_view = |lo: Vec3, hi: Vec3| -> bool {
                let (c, r) = ((lo + hi) * 0.5, (hi - lo).length() * 0.5);
                planes.iter().all(|p| p.truncate().dot(c) + p.w >= -r)
            };
            self.cells.draw_list(self.cam.eye(), lod_k, &in_view)
        } else {
            Vec::new()
        };
        // the game's sky and light for the weather and hour (timecycle)
        let mut sky = self.game_sky();
        if !self.clouds {
            sky.u.cloud0[0] = 0.0;
        }
        look.sun_dir = sky.key_dir;
        look.sun_intensity = 1.0;
        look.sun_col = [1.0; 3];
        look.ambient = 1.0;
        look.emissive = EMISSIVE_NITS;
        if let Some(ren) = self.renderer.as_mut() {
            ren.sky = Some(sky);
            ren.decal_bias = self.decal_bias;
            ren.cells = cell_list;
            ren.lod_k = lod_k;
            ren.map_glass = true;
        }
        let tr = Instant::now();
        if let Some(rs) = render_state {
            // the material table's pool: move a few models out of its
            // emptiest chunk (needs them mutable, so before the frame's list)
            if let Some(ren) = self.renderer.as_ref() {
                ren.compact(
                    rs,
                    self.cache.values_mut().filter_map(|s| match s {
                        Slot::Ready { gm, .. } => Some(gm),
                        _ => None,
                    }),
                );
            }
            let mut models: Vec<&GpuModel> = Vec::new();
            if self.show_terrain {
                let ren = self.renderer.as_ref().unwrap();
                models.extend(self.world.models(rs, ren));
            }
            for slot in self.cache.values() {
                if let Slot::Ready { gm, .. } = slot {
                    if gm.n_instances > 0 {
                        models.push(gm);
                    }
                }
            }
            let renderer = self.renderer.as_mut().unwrap();
            if let WaterMaps::Loading(slot) = &self.water_maps {
                let got = slot.lock().unwrap().take();
                if let Some(res) = got {
                    match res {
                        Ok(m) => {
                            // the map's 8 m heights fill the coasts the water
                            // height map leaves out (the seabed off the beaches)
                            let data = self.data.clone();
                            let ground = |x: f32, y: f32| data.as_ref().and_then(|d| d.height(x, y));
                            renderer.set_water_maps(&rs.queue, &m, Some(&ground));
                        }
                        Err(e) => eprintln!("[map3d] water maps: {e:#}"),
                    }
                    self.water_maps = WaterMaps::Done;
                }
            } else if matches!(self.water_maps, WaterMaps::Idle) && !self.game.is_empty() {
                let slot = Arc::new(Mutex::new(None));
                let (s2, ws) = (slot.clone(), sixng_core::export::Workspace::new(self.game.clone(), self.work.clone()));
                std::thread::spawn(move || {
                    let res = sixng_core::water::ViewMaps::load(&ws);
                    *s2.lock().unwrap() = Some(res);
                });
                self.water_maps = WaterMaps::Loading(slot);
            }
            if let Some((lights, grid, glows)) = self.lights_new.take() {
                renderer.set_lights(&rs.queue, &lights, &grid);
                renderer.glows = glows;
            }
            renderer.decal_bias = self.decal_bias;
            let texture_id = renderer.render(rs, px, &self.cam, &look, &models, &under, &top);
            self.stats.draws = renderer.draws;
            ui.painter().image(
                texture_id,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            if let Some(renderer) = metal4_renderer.as_deref_mut() {
                let mut models = if self.show_terrain {
                    match self.world.models_mtl4(renderer) {
                        Ok(models) => models,
                        Err(error) => {
                            self.status = format!("MTL4 terrain model creation failed: {error:#}");
                            eprintln!("[map3d] {}", self.status);
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                };
                models.extend(self.cache4.values().filter_map(|slot| match slot {
                    Slot4::Ready { gm, .. } if gm.n_instances > 0 => Some(gm),
                    _ => None,
                }));
                match renderer.render(
                    [px[0].max(1), px[1].max(1)],
                    &self.cam,
                    &look,
                    &models,
                    &under,
                    &top,
                ) {
                    Ok(texture_id) => {
                        self.stats.draws = renderer.draws;
                        ui.painter().image(
                            texture_id,
                            rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    Err(error) => {
                        self.status = format!("MTL4 map render failed: {error:#}");
                        eprintln!("[map3d] {}", self.status);
                    }
                }
            }
        }
        self.stats.render_ms = tr.elapsed().as_secs_f32() * 1000.0;
        if !self.status.is_empty() {
            ui.painter().text(
                rect.left_top() + egui::vec2(8.0, 8.0),
                egui::Align2::LEFT_TOP,
                &self.status,
                egui::FontId::proportional(12.0),
                Color32::YELLOW,
            );
        }
        // picked entity outline (bbox corners projected)
        if let Some(i) = self.picked {
            let e = &data.ents[i as usize];
            let (s, c) = e.yaw.sin_cos();
            let corner = |k: usize| {
                let lx = if k & 1 == 0 { e.lo[0] } else { e.hi[0] };
                let ly = if k & 2 == 0 { e.lo[1] } else { e.hi[1] };
                let lz = if k & 4 == 0 { e.lo[2] } else { e.hi[2] };
                gl([
                    e.pos[0] + lx * c - ly * s,
                    e.pos[1] + lx * s + ly * c,
                    e.pos[2] + lz,
                ])
            };
            let pts: Vec<Option<Pos2>> = (0..8)
                .map(|k| {
                    Renderer3D::project(&self.cam, rect.size(), corner(k))
                        .map(|p| p + rect.min.to_vec2())
                })
                .collect();
            for (a, b) in [
                (0, 1),
                (1, 3),
                (3, 2),
                (2, 0),
                (4, 5),
                (5, 7),
                (7, 6),
                (6, 4),
                (0, 4),
                (1, 5),
                (2, 6),
                (3, 7),
            ] {
                if let (Some(pa), Some(pb)) = (pts[a], pts[b]) {
                    ui.painter().line_segment(
                        [pa, pb],
                        Stroke::new(1.5_f32, Color32::from_rgb(255, 220, 40)),
                    );
                }
            }
        }
        // hint
        ui.painter().text(rect.left_bottom() + egui::vec2(8.0, -8.0), egui::Align2::LEFT_BOTTOM, "drag: look · WASD/arrows: move · Q/E: down/up · Shift: fast · right-drag: pan · click: inspect", egui::FontId::proportional(12.0), Color32::from_white_alpha(200));
        let tov = Instant::now();
        self.overlay_windows(&ctx, rect, &data);
        self.stats.phase[2] = tov.elapsed().as_secs_f32() * 1000.0;
        self.stats.phase[3] = now.elapsed().as_secs_f32() * 1000.0;
        if let Some(rs) = render_state {
            self.automation(&ctx, rs, rect);
        } else {
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            if let Some(renderer) = metal4_renderer.as_deref_mut() {
                self.automation_mtl4(&ctx, renderer);
            }
        }
        let busy = self.stats.queued > 0 || self.stats.inflight > 0;
        if busy
            || resp.hovered()
            || resp.dragged()
            || self.auto.screenshot.is_some()
            || self.auto.ui_shot.is_some()
        {
            ctx.request_repaint();
        }
    }

    /// Visible building placements per 128 m cell and how many have their
    /// model loaded: the far field switches a node to ground heights only
    /// when its buildings are on screen.
    /// Keep the drawn triangles near the budget by raising or lowering the
    /// screen-size cut.
    fn govern(&mut self) {
        // triangles and draw calls, whichever is further over its budget; use
        // wide hysteresis + a 1 s cooldown so stationary views never oscillate.
        if self
            .govern_at
            .is_some_and(|t| t.elapsed().as_secs_f32() < 1.0)
        {
            return;
        }
        let t = (self.stats.tris as f32 / self.tri_budget.max(1) as f32)
            .max(self.stats.draws as f32 / self.draw_budget.max(1) as f32);
        if t > 1.05 && self.size_boost < 16.0 {
            self.size_boost = (self.size_boost * 1.12).min(16.0);
            self.govern_at = Some(Instant::now());
            self.dirty = true;
        } else if t < 0.50 && self.size_boost > 1.0 {
            self.size_boost = (self.size_boost / 1.08).max(1.0);
            self.govern_at = Some(Instant::now());
            self.dirty = true;
        }
    }

    /// Apply a quality preset: detail, triangle budget, terrain error, texture size.
    pub fn set_quality(&mut self, q: usize) {
        let q = q.min(QUALITY.len() - 1);
        let (_, det, tris, tau, tex, draws) = QUALITY[q];
        self.draw_budget = draws;
        self.quality = q;
        self.detail_level = det;
        let keep = (
            self.detail.drawable_lod,
            self.detail.textures,
            self.detail.hd_fallback,
        );
        self.detail = Detail::from_level(det);
        self.detail.drawable_lod = keep.0;
        self.detail.textures = keep.1;
        self.detail.hd_fallback = keep.2;
        self.detail.max_tex = if q >= 2 {
            tex.max(self.detail.max_tex)
        } else {
            tex
        };
        self.tri_budget = (tris * 1.0e6) as usize;
        self.world_tau = tau;
        self.size_boost = 1.0;
        self.dirty = true;
    }

    /// The game's sky for the current weather and hour: from the timecycle
    /// once its table is loaded (`sixng daylight` cache or common.rpf),
    /// the built-in Sunny values until then.
    fn game_sky(&mut self) -> crate::atmo::Sky {
        let table = match crate::model_view::daylight_table(&self.game, &self.work, true) {
            crate::model_view::DaylightState::Ready(t) => Some(t),
            _ => None,
        };
        let from_tc = table.is_some();
        if let Some((w, h, f, sky)) = &self.sky_cache {
            if *w == self.weather && *h == self.tod && *f == from_tc {
                return *sky;
            }
        }
        let sky = table
            .as_ref()
            .and_then(|t| {
                let w = t.weather(&self.weather).or_else(|| t.weather("sunny"))?;
                Some(crate::atmo::Sky::from_timecycle(t, w, self.tod))
            })
            .unwrap_or_else(|| crate::atmo::Sky::fallback(self.tod));
        self.sky_cache = Some((self.weather.clone(), self.tod, from_tc, sky));
        sky
    }

    fn ground_radius(&self) -> f32 {
        // out to here the far field lies flat under the streamed buildings
        // and their LODs (every level up to the last-but-one band is drawn,
        // with coverage fallbacks near the camera); beyond it shows them as
        // blocks. Areas whose buildings are still loading keep the blocks
        // (not those the memory limits leave out: see update_building_readiness).
        self.detail.radii[4]
    }

    /// Per 128 m area: visible buildings, and those not waiting on a load.
    /// A building that is missing but not queued or loading (left out by
    /// the memory limits) will not arrive, so it does not hold the area's
    /// far-field blocks up: they would stand over the buildings that are
    /// drawn.
    fn update_building_readiness(&mut self, data: &MapData) {
        let pending: HashSet<u32> = {
            let q = self.shared.queue.lock().unwrap();
            let f = self.shared.inflight.lock().unwrap();
            q.iter().map(|r| r.model).chain(f.iter().copied()).collect()
        };
        // more requests than the queue holds: the rest are still to come
        let all_pending = self.stats.more_queued;
        let mut m: HashMap<(i32, i32), (u32, u32)> = HashMap::new();
        for &(i, model) in &self.visible {
            let e = &data.ents[i as usize];
            // buildings and building LODs
            if e.kind != 1 && e.kind != 4 {
                continue;
            }
            let k = (
                ((e.pos[0] - crate::mapbake::X0) / 128.0).floor() as i32,
                ((crate::mapbake::Y1 - e.pos[1]) / 128.0).floor() as i32,
            );
            let v = m.entry(k).or_insert((0, 0));
            v.0 += 1;
            let loaded = self.cache.contains_key(&model);
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            let loaded = loaded || self.cache4.contains_key(&model);
            if loaded || !(all_pending || pending.contains(&model)) {
                v.1 += 1;
            }
        }
        self.bld_ready = m;
    }

    fn detail_level_changed(&mut self) -> bool {
        false
    }

    /// Apply a RAM limit (None = automatic) and save it for next time.
    pub fn set_ram_cap(&mut self, cap: Option<f32>, save: bool) {
        self.ram_cap_gb = cap;
        let auto = mem::Budget::for_total(mem::query().total);
        self.budget = match cap {
            Some(gb) => auto.with_cap(gb),
            None => auto,
        };
        self.dirty = true;
        if save {
            let p = Path::new(&self.work).join("gui_settings.json");
            let mut j: serde_json::Value = std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            j["map3d_ram_cap_gb"] = match cap {
                Some(v) => serde_json::json!(v),
                None => serde_json::Value::Null,
            };
            let _ = sixng_core::atomic::write(&p, serde_json::to_vec_pretty(&j).unwrap_or_default());
        }
    }

    /// Load the saved RAM limit and quality preset, if any.
    pub fn load_settings(&mut self) {
        let p = Path::new(&self.work).join("gui_settings.json");
        let j = std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .unwrap_or_default();
        let cap = j["map3d_ram_cap_gb"].as_f64().map(|v| v as f32);
        if cap.is_some() {
            self.set_ram_cap(cap, false);
        }
        if let Some(q) = j["map3d_quality"]
            .as_str()
            .and_then(|q| QUALITY.iter().position(|x| x.0 == q))
        {
            self.set_quality(q);
        }
    }

    fn save_setting(&self, key: &str, v: serde_json::Value) {
        let p = Path::new(&self.work).join("gui_settings.json");
        let mut j: serde_json::Value = std::fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        j[key] = v;
        let _ = sixng_core::atomic::write(&p, serde_json::to_vec_pretty(&j).unwrap_or_default());
    }

    fn ram_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Memory");
        let total = mem::gb(self.mem.total).max(4.0);
        let mut auto = self.ram_cap_gb.is_none();
        let mut gb = self.ram_cap_gb.unwrap_or(mem::gb(self.budget.soft));
        let mut changed = false;
        ui.horizontal(|ui| {
            if ui.checkbox(&mut auto, "automatic").on_hover_text("20 % of installed RAM before streaming slows down, 30 % before distant models are dropped").changed() {
                changed = true;
            }
            ui.add_enabled_ui(!auto, |ui| {
                let r = ui.add(egui::Slider::new(&mut gb, 1.0..=(total * 0.9).floor()).step_by(0.5).suffix(" GB").text("RAM limit"));
                // only real input saves (the slider also reports a change
                // when it snaps a value set from the command line)
                if r.drag_stopped() || (r.changed() && r.has_focus()) {
                    changed = true;
                }
            });
        });
        if changed {
            self.set_ram_cap(if auto { None } else { Some(gb) }, true);
        }
        let (mi, bu) = (self.mem, self.budget);
        let frac = (self.mem_est as f32 / bu.hard.max(1) as f32).clamp(0.0, 1.0);
        let col = match self.pressure {
            0 => Color32::from_rgb(90, 170, 90),
            1 => Color32::from_rgb(220, 180, 40),
            _ => Color32::from_rgb(220, 80, 60),
        };
        ui.add(egui::ProgressBar::new(frac).fill(col).text(format!("{:.1} GB map · slows at {:.1} · drops at {:.1} GB", mem::gb(self.mem_est), mem::gb(bu.soft), mem::gb(bu.hard)))).on_hover_text(format!("Map estimate: RAM at open plus GPU data. Process total {:.1} GB (includes memory the allocator and driver keep after eviction).", mem::gb(mi.process)));
        ui.label(
            egui::RichText::new(format!(
                "{:.0} GB installed · {:.1} GB free · textures ≤ {:.1} GB · up to {} models",
                mem::gb(mi.total),
                mem::gb(mi.avail),
                mem::gb(bu.textures),
                bu.models
            ))
            .small()
            .weak(),
        );
        ui.separator();
    }

    fn side_ui(&mut self, ui: &mut egui::Ui) {
        self.ram_ui(ui);
        ui.heading("Quality");
        ui.horizontal(|ui| {
            for k in 0..QUALITY.len() {
                if ui.selectable_label(self.quality == k, QUALITY[k].0).on_hover_text("Detail, triangle and draw-call budget, far-field error and texture size together").clicked() {
                    self.set_quality(k);
                    self.save_setting("map3d_quality", serde_json::json!(QUALITY[k].0));
                }
            }
        });
        let mut tb = self.tri_budget as f32 / 1e6;
        if ui
            .add(
                egui::Slider::new(&mut tb, 1.0..=80.0)
                    .logarithmic(true)
                    .suffix(" M")
                    .text("triangle budget"),
            )
            .on_hover_text("Over this the smallest objects on screen are dropped first")
            .changed()
        {
            self.tri_budget = (tb * 1e6) as usize;
            self.dirty = true;
        }
        let mut db = self.draw_budget as f32;
        if ui
            .add(
                egui::Slider::new(&mut db, 500.0..=40000.0)
                    .logarithmic(true)
                    .text("draw-call budget"),
            )
            .on_hover_text("GPU cost grows with the number of draw calls (one per model material)")
            .changed()
        {
            self.draw_budget = db as usize;
            self.dirty = true;
        }
        ui.label(
            egui::RichText::new(format!(
                "small objects cut ×{:.1} to stay in budget",
                self.size_boost
            ))
            .small()
            .weak(),
        );
        ui.separator();
        ui.heading("Detail");
        let mut lvl = self.detail_level;
        if ui
            .add(egui::Slider::new(&mut lvl, 0.0..=1.0).text("detail"))
            .changed()
        {
            self.detail_level = lvl;
            let keep = (
                self.detail.drawable_lod,
                self.detail.textures,
                self.detail.hd_fallback,
            );
            self.detail = Detail::from_level(lvl);
            self.detail.drawable_lod = keep.0;
            self.detail.textures = keep.1;
            self.detail.hd_fallback = keep.2;
        }
        egui::CollapsingHeader::new("LOD distances (m)")
            .default_open(false)
            .show(ui, |ui| {
                for k in 0..6 {
                    let lo = if k == 0 {
                        10.0
                    } else {
                        self.detail.radii[k - 1]
                    };
                    ui.add(
                        egui::Slider::new(&mut self.detail.radii[k], lo..=12000.0)
                            .logarithmic(true)
                            .text(LOD_NAMES[k]),
                    );
                }
            });
        ui.checkbox(&mut self.detail.hd_fallback, "HD fallback for unlinked LODs").on_hover_text("Most LOD placements have no linked model yet; keep large HD models out to the LOD distance instead and skip the LOD level.");
        ui.add(egui::Slider::new(&mut self.detail.prop_density, 0.0..=1.0).text("prop density"));
        ui.add(
            egui::Slider::new(&mut self.detail.veg_density, 0.0..=1.0).text("vegetation density"),
        );
        ui.add(egui::Slider::new(&mut self.detail.min_size, 0.0..=0.03).text("min screen size"));
        ui.horizontal(|ui| {
            ui.label("drawable LOD");
            for k in 0..4 {
                ui.selectable_value(&mut self.detail.drawable_lod, k, format!("{k}"));
            }
        });
        ui.label(egui::RichText::new("Building drawables keep trim strips in LOD 1-3; the distance bands use the separate LOD/SLOD placements instead.").small().weak());
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.detail.textures, "textures");
            egui::ComboBox::from_id_salt("maxtex")
                .selected_text(format!("max {} px", self.detail.max_tex))
                .show_ui(ui, |ui| {
                    for v in [128u32, 256, 512, 1024] {
                        ui.selectable_value(&mut self.detail.max_tex, v, format!("{v} px"));
                    }
                });
        });
        ui.separator();
        ui.heading("Show");
        ui.horizontal_wrapped(|ui| {
            for k in 0..6 {
                ui.checkbox(&mut self.kinds[k], KIND_NAMES[k]);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("levels");
            for k in 0..6 {
                ui.checkbox(&mut self.lods[k], LOD_NAMES[k]);
            }
        });
        ui.checkbox(&mut self.show_terrain, "whole-map terrain").on_hover_text("Far field: the baked 8 m top surface as a streamed quadtree, with the 2D map tiles as colour. Buildings show as blocks until their models load.");
        ui.add(
            egui::Slider::new(&mut self.world_tau, 1.0..=12.0)
                .logarithmic(true)
                .text("terrain error (px)"),
        )
        .on_hover_text(
            "Screen-space error of the far field: smaller is finer and loads more tiles",
        );
        ui.checkbox(&mut self.show_roads, "roads (by speed)");
        ui.checkbox(&mut self.show_lights, "lights (exterior, by hour)");
        ui.checkbox(&mut self.clouds, "clouds (HDR)").on_hover_text("The weather's cumulus layer and its shadows");
        ui.checkbox(&mut self.placed_lights, "placed lights shine (HDR)").on_hover_text("The map's exterior lights light the scene and glow, by their hours");
        self.sectors.ui(ui);
        ui.checkbox(&mut self.show_proxies, "show proxies / placeholders").on_hover_text("Debug: also draw interior-shell, shadow, light and VFX proxies, placements without a model and degenerate models");
        ui.checkbox(&mut self.decal_bias, "decal depth bias").on_hover_text("Markings, grime, signage and terrain blend layers drawn after opaque surfaces with a depth bias, by layer order");
        ui.checkbox(&mut self.show_minimap, "minimap window");
        ui.checkbox(&mut self.show_stats, "stats window");
        ui.separator();
        ui.heading("Light");
        if ui
            .add(egui::Slider::new(&mut self.tod, 0.0..=24.0).text("time of day"))
            .changed()
        {
            self.look.set_time_of_day(self.tod);
        }
        let label = |id: &str| {
            sixng_core::daylight::WEATHERS
                .iter()
                .find(|w| w.0 == id)
                .map(|w| w.2)
                .unwrap_or("Sunny")
        };
        let before = self.weather.clone();
        egui::ComboBox::from_label("weather")
            .selected_text(label(&self.weather))
            .show_ui(ui, |ui| {
                for (id, _, l) in sixng_core::daylight::WEATHERS {
                    ui.selectable_value(&mut self.weather, id.to_string(), l);
                }
            });
        if before != self.weather {
            if let Some(r) = self.renderer.as_mut() {
                r.reset_exposure();
            }
        }
        if let Some((_, _, from_tc, sky)) = &self.sky_cache {
            let el = sky.u.sun[1].clamp(-1.0, 1.0).asin().to_degrees();
            ui.label(format!(
                "sun {el:.1}°, {}{}",
                if sky.key_is_moon { "moonlit" } else { "sunlit" },
                if *from_tc { "" } else { " (timecycle not loaded: built-in Sunny)" }
            ));
        }
        if let Some(r) = self.renderer.as_mut() {
            ui.checkbox(&mut r.shadows, "sun and moon shadows")
                .on_hover_text("four shadow cascades over the nearest 900 m");
            if r.shadows && r.shadow_draws > 0 {
                ui.label(format!("shadow draws {}", r.shadow_draws));
            }
        }
        ui.add(
            egui::Slider::new(&mut self.look.fog, 0.0..=0.002)
                .logarithmic(true)
                .text("fog"),
        );
        ui.add(egui::Slider::new(&mut self.look.exposure, 0.2..=4.0).text("exposure"));
        egui::ComboBox::from_label("packed data").selected_text(crate::model_view::RMA_ORDERS[self.look.rma_order.min(3) as usize]).show_ui(ui, |ui| {
            for (k, m) in crate::model_view::RMA_ORDERS.iter().enumerate() {
                ui.selectable_value(&mut self.look.rma_order, k as u32, *m);
            }
        }).response.on_hover_text("How the packed material-data texture is read. Its channel order is unverified; \"ignore packed\" (default) avoids mirror-like surfaces.");
        ui.add(
            egui::Slider::new(&mut self.speed, 0.1..=10.0)
                .logarithmic(true)
                .text("fly speed"),
        );
        ui.separator();
        ui.heading("Go to");
        let er = rage(self.cam.eye());
        ui.label(format!(
            "eye RAGE ({:.0}, {:.0}, {:.0})",
            er[0], er[1], er[2]
        ));
        ui.horizontal(|ui| {
            if ui.button("downtown").clicked() {
                self.place(-640.0, -60.0, 120.0);
            }
            if ui.button("street level").clicked() {
                self.place(er[0], er[1], 2.0);
                self.cam.pitch = 0.05;
            }
            if ui.button("overview").clicked() {
                self.place(er[0], er[1], 900.0);
                self.cam.pitch = 0.9;
            }
        });
    }

    fn overlay_windows(&mut self, ctx: &egui::Context, rect: egui::Rect, data: &MapData) {
        if self.show_stats {
            let st = self.stats.clone();
            let picked = self.picked;
            let mut open_model = None;
            egui::Window::new("Stream")
                .default_pos(rect.left_top() + egui::vec2(10.0, 10.0))
                .constrain_to(rect)
                .resizable(false)
                .collapsible(true)
                .show(ctx, |ui| {
                    ui.label(format!("entities {} · models {} wanted / {} loaded", st.entities, st.models_wanted, st.models_ready));
                    ui.label(format!("queue {} (sharpen {}) · loading {} · failed {}", st.queued, st.upgrades, st.inflight, st.failed));
                    ui.label(format!("instances {} · {:.1} M tris · textures {} ({:.2} GB)", st.instances, st.tris as f32 / 1e6, st.textures, st.tex_gb));
                    let cb = self.cells.drawn_per_band;
                    ui.label(format!("bands: {}", (0..6).map(|k| format!("{} {}", LOD_NAMES[k], st.per_band[k] + cb[k])).collect::<Vec<_>>().join(" · ")));
                    ui.label(format!("LOD parents handed to children {} · proxies hidden {}", st.handoffs, st.hidden));
                    let ws = self.world.stats.clone();
                    ui.label(egui::RichText::new(format!("draw calls {} · render {:.1} ms · size cut ×{:.2} (budget {:.0} M tris, {} draws)", st.draws, st.render_ms, self.size_boost, self.tri_budget as f32 / 1e6, self.draw_budget)).small().weak());
                    ui.label(format!("terrain: {} tiles drawn ({} ground) · level ≤ {} · {} resident · {} queued · {:.1} M tris", ws.drawn, ws.ground, ws.max_level, ws.resident, ws.queued, ws.tris as f32 / 1e6));
                    ui.label(egui::RichText::new(format!("update {:.1} ms ({} tested) · upload {:.1} ms", st.update_ms, st.visited, st.upload_ms)).small().weak());
                    let (mi, bu, pr) = (self.mem, self.budget, self.pressure);
                    let txt = format!("map {:.1} GB, process {:.1} GB (caps {:.1} / {:.1} of {:.0} GB) · {:.1} GB free · textures ≤ {:.1} GB · models ≤ {}", mem::gb(self.mem_est), mem::gb(mi.process), mem::gb(bu.soft), mem::gb(bu.hard), mem::gb(mi.total), mem::gb(mi.avail), mem::gb(bu.textures), bu.models);
                    match pr {
                        0 => ui.label(egui::RichText::new(txt).small().weak()),
                        1 => ui.colored_label(Color32::YELLOW, format!("{txt}\nmemory cap reached: loading only nearby models, 64 px textures")),
                        _ => ui.colored_label(Color32::LIGHT_RED, format!("{txt}\nover the hard cap: dropping distant models")),
                    };
                    if let Some(i) = picked {
                        ui.separator();
                        let e = &data.ents[i as usize];
                        ui.strong(data.name(e.name));
                        ui.label(format!("{} · {} · model {}", KIND_NAMES[e.kind.min(5) as usize], LOD_NAMES[e.lod.min(5) as usize], data.name(e.model)));
                        ui.label(format!("pos ({:.1}, {:.1}, {:.1}) · yaw {:.0}°", e.pos[0], e.pos[1], e.pos[2], e.yaw.to_degrees()));
                        ui.label(format!("bbox {:.1} × {:.1} × {:.1} m", e.hi[0] - e.lo[0], e.hi[1] - e.lo[1], e.hi[2] - e.lo[2]));
                        ui.label(format!("lod_dist {:.0} · child_lod_dist {:.0} · parent {}", e.lod_dist, e.child_lod_dist, if e.parent == u32::MAX { "none".to_string() } else { data.name(data.ents[e.parent as usize].name).to_string() }));
                        let fl = rflag_names(e.rflags);
                        if !fl.is_empty() {
                            ui.label(format!("flags: {}", fl.join(", ")));
                        }
                        if let Some(Slot::Failed(err)) = self.cache.get(&e.model) {
                            ui.colored_label(Color32::LIGHT_RED, err);
                        }
                        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                        if let Some(Slot4::Failed(error)) = self.cache4.get(&e.model) {
                            ui.colored_label(Color32::LIGHT_RED, error);
                        }
                        if ui.button("Open in model viewer").clicked() {
                            open_model = Some(data.name(e.model).to_string());
                        }
                    }
                });
            if open_model.is_some() {
                self.open_model = open_model;
            }
        }
        if self.show_minimap {
            let eye = rage(self.cam.eye());
            let fwd = rage(self.cam.forward());
            let mut teleport = None;
            egui::Window::new("Minimap")
                .default_pos(rect.right_top() + egui::vec2(-250.0, 10.0))
                .constrain_to(rect)
                .resizable(false)
                .collapsible(true)
                .show(ctx, |ui| {
                    let size = egui::vec2(230.0, 230.0);
                    let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                    let p = ui.painter_at(r);
                    p.rect_filled(r, 4.0, Color32::from_rgb(28, 32, 36));
                    let range = 900.0f32; // metres from centre to edge
                    let to_px = |x: f32, y: f32| {
                        r.center()
                            + egui::vec2(
                                (x - eye[0]) / range * size.x * 0.5,
                                -(y - eye[1]) / range * size.y * 0.5,
                            )
                    };
                    data.road_grid.query(
                        eye[0] - range,
                        eye[1] - range,
                        eye[0] + range,
                        eye[1] + range,
                        |i| {
                            let rd = &data.roads[i as usize];
                            let c = map2d::ramp((rd.speed / 35.0).clamp(0.0, 1.0));
                            p.line_segment(
                                [to_px(rd.a[0], rd.a[1]), to_px(rd.b[0], rd.b[1])],
                                Stroke::new(1.0_f32, c),
                            );
                        },
                    );
                    // HD radius and view wedge
                    p.circle_stroke(
                        r.center(),
                        self.detail.radii[0] / range * size.x * 0.5,
                        Stroke::new(1.0_f32, Color32::from_white_alpha(60)),
                    );
                    let yaw = fwd[1].atan2(fwd[0]);
                    let half = self.cam.fov * 0.5 * 1.3;
                    let len = 60.0;
                    let a = r.center() + egui::vec2((yaw - half).cos(), -(yaw - half).sin()) * len;
                    let b = r.center() + egui::vec2((yaw + half).cos(), -(yaw + half).sin()) * len;
                    p.add(egui::Shape::convex_polygon(
                        vec![r.center(), a, b],
                        Color32::from_rgba_unmultiplied(255, 220, 60, 50),
                        Stroke::new(1.0_f32, Color32::from_rgb(255, 220, 60)),
                    ));
                    p.text(
                        r.left_bottom() + egui::vec2(4.0, -4.0),
                        egui::Align2::LEFT_BOTTOM,
                        format!("±{range:.0} m · click to move"),
                        egui::FontId::proportional(10.0),
                        Color32::from_white_alpha(160),
                    );
                    if resp.clicked() {
                        if let Some(q) = resp.interact_pointer_pos() {
                            let d = q - r.center();
                            teleport = Some([
                                eye[0] + d.x / (size.x * 0.5) * range,
                                eye[1] - d.y / (size.y * 0.5) * range,
                            ]);
                        }
                    }
                });
            if let Some([x, y]) = teleport {
                let g = data.height(eye[0], eye[1]).unwrap_or(0.0);
                let alt = (eye[2] - g).max(2.0);
                self.place(x, y, alt);
            }
        }
    }

    fn automation(&mut self, ctx: &egui::Context, rs: &egui_wgpu::RenderState, rect: egui::Rect) {
        // automation runs: a memory line every 2 s (SIXNG_MAP_TICKS=1: also after the run's screenshot, while the app
        // stays open)
        static KEEP_TICKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let keep_ticks = *KEEP_TICKS.get_or_init(|| std::env::var("SIXNG_MAP_TICKS").is_ok_and(|v| v != "0"));
        if keep_ticks {
            // keep drawing frames (an idle window draws none, so it would log no ticks)
            ctx.request_repaint();
        }
        if (self.auto.screenshot.is_some() || keep_ticks)
            && self
                .perf
                .last_tick
                .map_or(true, |t| t.elapsed().as_secs_f32() >= 2.0)
        {
            self.perf.last_tick = Some(Instant::now());
            let wc = rs.device.get_internal_counters();
            let n_mesh: usize = self
                .cache
                .values()
                .map(|s| {
                    if let Slot::Ready { gm, .. } = s {
                        gm.meshes.len()
                    } else {
                        0
                    }
                })
                .sum();
            let line = format!(
                "[map3d] tick t {:.0} s | models {} ({} meshes) | textures {} | est tex {:.2} + rest {:.2} GB | GPU real {:.2} + {:.2} shared | process {:.2} GB | pressure {} | queued {} | wgpu live: {} buffers {:.2} GB, {} textures {:.2} GB, {} bind groups, {} memory blocks | render µs/frame pass|finish|submit {}",
                self.perf.t_open.map_or(0.0, |t| t.elapsed().as_secs_f32()),
                self.stats.models_ready,
                n_mesh,
                self.tex_cache.lock().unwrap().len(),
                mem::gb(self.tex_bytes as u64),
                mem::gb(self.gpu_bytes().saturating_sub(self.tex_bytes as u64)),
                mem::gb(self.gpu_real.0),
                mem::gb(self.gpu_real.1),
                mem::gb(self.mem.process),
                self.pressure,
                self.stats.queued,
                wc.hal.buffers.read(),
                wc.hal.buffer_memory.read() as f32 / (1u64 << 30) as f32,
                wc.hal.textures.read(),
                wc.hal.texture_memory.read() as f32 / (1u64 << 30) as f32,
                wc.hal.bind_groups.read(),
                wc.hal.memory_allocations.read(),
                {
                    let r = &crate::render3d::RTIME;
                    let n = r[3].swap(0, Ordering::Relaxed).max(1);
                    format!("{} {} {}", r[0].swap(0, Ordering::Relaxed) / n, r[1].swap(0, Ordering::Relaxed) / n, r[2].swap(0, Ordering::Relaxed) / n).replace(' ', "|")
                }
            );
            let line = format!("{line} | gpu ms/frame sky|shadows|main|post {}", crate::gpu_time::take_line());
            let line = format!("{line} | draws {} (shadow {}, decal/see-through {}, meshes culled [main, fb, shadow, late] {:?}){} | {} ({} placements) | {} fallbacks ({:?} draws, by level unlinked/linked {:?}) | wait: terrain idle {}, keep missing {}{}, inflight {}", self.stats.draws, self.renderer.as_ref().map_or(0, |r| r.shadow_draws), self.renderer.as_ref().map_or(0, |r| r.late_draws), crate::render3d::MESH_CULLED.each_ref().map(|a| a.load(std::sync::atomic::Ordering::Relaxed)), self.renderer.as_ref().map_or(String::new(), |r| r.gd_summary()), self.cells.summary(), self.stats.in_cells, self.stats.n_fb, self.renderer.as_ref().map_or([0, 0], |r| r.fb_draws), self.stats.fb_lvl, self.world.idle(), self.keep.iter().filter(|m| !self.cache.contains_key(m)).count(), if self.stats.capped { " (model cap full)" } else { "" }, self.stats.inflight);
            eprintln!("{line}");
            self.draw_log();
        }
        if self.perf.near_s.is_none()
            && self.frame > 5
            && !self.want.is_empty()
            && self.want.keys().all(|m| {
                self.near_dist.get(m).map_or(true, |&d| d >= 250.0) || self.cache.contains_key(m)
            })
        {
            self.perf.near_s = self.perf.t_open.map(|t| t.elapsed().as_secs_f32());
        }
        if self.perf.coarse_s.is_none()
            && self.frame > 5
            && self.stats.queued <= self.stats.upgrades
            && !self.keep.is_empty()
            && self.keep.iter().all(|m| self.cache.contains_key(m))
        {
            self.perf.coarse_s = self.perf.t_open.map(|t| t.elapsed().as_secs_f32());
        }
        // automation: frames saved at set times after open (SIXNG_MAP_SNAPS="2,4,8" seconds)
        if let (Some(path), Some(t_open)) = (self.auto.screenshot.clone(), self.perf.t_open) {
            let el = t_open.elapsed().as_secs_f32();
            let due = std::env::var("SIXNG_MAP_SNAPS").ok().and_then(|v| {
                v.split(',')
                    .filter_map(|x| x.trim().parse::<f32>().ok())
                    .filter(|&t| t <= el && t > self.auto.snap_done)
                    .fold(None, |a: Option<f32>, t| Some(a.map_or(t, |a| a.max(t))))
            });
            if let Some(t) = due {
                self.auto.snap_done = t;
                if let Some((w, h, px)) = self.renderer.as_ref().and_then(|r| r.read_back(rs)) {
                    let p = path.with_file_name(format!(
                        "{}_t{:03}.png",
                        path.file_stem().unwrap_or_default().to_string_lossy(),
                        t as u32
                    ));
                    let _ = render3d::save_png(&p, w, h, &px);
                    eprintln!(
                        "[map3d] snap {} at {:.1} s, eye {:?}",
                        p.display(),
                        el,
                        rage(self.cam.eye())
                    );
                }
            }
        }
        if let Some(path) = self.auto.screenshot.clone() {
            self.auto.frames += 1;
            let started = *self.auto.started.get_or_insert_with(Instant::now);
            let idle = self.stats.queued == 0
                && self.stats.inflight == 0
                && !self.cells.has_loading_cached()
                && self.rx.as_ref().map_or(true, |_| true);
            if idle && self.frame > 5 {
                self.auto.quiet_frames += 1;
            } else {
                self.auto.quiet_frames = 0;
            }
            let mut ready = (self.auto.quiet_frames > 20 && self.frames_ok())
                || started.elapsed().as_secs() > 900;
            if ready && self.perf.first_idle_s.is_none() {
                self.perf.first_idle_s = self.perf.t_open.map(|t| t.elapsed().as_secs_f32());
                self.perf_log("first view loaded");
            }
            if !self.auto.fly.is_empty() {
                if !self.auto.fly_done {
                    if self.auto.fly_from.is_none() && ready {
                        self.auto.fly_from = Some((self.cam.eye(), Instant::now()));
                    }
                    if let Some((from, t0)) = self.auto.fly_from {
                        let (to, secs) = self.auto.fly[self.auto.fly_leg];
                        let f = (t0.elapsed().as_secs_f32() / secs.max(0.1)).min(1.0);
                        let g = self
                            .data
                            .as_ref()
                            .and_then(|d| d.height(to[0], to[1]))
                            .unwrap_or(0.0);
                        self.cam.eye = from.lerp(gl([to[0], to[1], g + to[2]]), f);
                        self.dirty = true;
                        if let Some(data) = self.data.clone() {
                            let h = self.hole_share(&data);
                            self.auto.fly_holes.push(h);
                        }
                        if f >= 1.0 {
                            self.auto.fly_leg += 1;
                            self.auto.fly_from = Some((self.cam.eye, Instant::now()));
                        }
                        if self.auto.fly_leg >= self.auto.fly.len() {
                            self.auto.fly_done = true;
                            self.auto.fly_end = Some(Instant::now());
                            let secs: f32 = self.auto.fly.iter().map(|l| l.1).sum();
                            let (mean, p99, worst) = frame_summary(&self.auto.fly_ms);
                            let n = self.auto.fly_ms.len().max(1);
                            let slow33 = self.auto.fly_ms.iter().filter(|&&m| m > 33.4).count();
                            let slow50 = self.auto.fly_ms.iter().filter(|&&m| m > 50.0).count();
                            let hm = self.auto.fly_holes.iter().sum::<f32>()
                                / self.auto.fly_holes.len().max(1) as f32;
                            let mut hs = self.auto.fly_holes.clone();
                            hs.sort_by(|a, b| a.partial_cmp(b).unwrap());
                            let h90 = hs
                                .get((hs.len() as f32 * 0.9) as usize)
                                .copied()
                                .unwrap_or(0.0);
                            self.perf_log(&format!("fly {:.0} s ({} legs): {} frames, mean {:.1} ms ({:.0} fps), p99 {:.1} ms, worst {:.1} ms, >33 ms {} ({:.1} %), >50 ms {} | holes mean {:.1} %, p90 {:.1} %", secs, self.auto.fly.len(), n, mean, 1000.0 / mean.max(0.01), p99, worst, slow33, slow33 as f32 * 100.0 / n as f32, slow50, hm * 100.0, h90 * 100.0));
                            let slow: Vec<String> = self.auto.fly_slow.iter().map(|(ms, p)| format!("{:.0} ms [ui {:.0}, stream {:.0} (update {:.0} = walk {:.0} + book {:.0} + reqs, upload {:.0}, apply {:.0} incl. evict {:.0}), terrain {:.0}, render {:.0}, {} draws]", ms, p[0], p[1], p[2], p[8], p[9] - p[8], p[3], p[4], p[10], p[5], p[6], p[7] as u32)).collect();
                            self.perf_log(&format!("slowest fly frames: {}", slow.join("; ")));
                            let su: Vec<String> = self.slow_uploads.iter().map(|u| format!("{:.0} ms (upload {:.0}, replace {:.0}; {:.1} MB geometry, {:.1} MB textures, {} meshes, {} materials, {} images)", u.0, u.1, u.2, u.3 as f32 / 1e6, u.4 as f32 / 1e6, u.5, u.6, u.7)).collect();
                            self.perf_log(&format!("slowest uploads: {}", su.join("; ")));
                            self.auto.quiet_frames = 0;
                        }
                    }
                    ready = false;
                }
            }
            if ready {
                if let Some(t) = self.auto.fly_end.take() {
                    self.perf_log(&format!(
                        "settled {:.1} s after the fly",
                        t.elapsed().as_secs_f32()
                    ));
                }
            }
            if ready {
                let v: Vec<f32> = self.perf.frame_ms.iter().copied().collect();
                let (mean, p99, worst) = frame_summary(&v);
                self.perf_log(&format!(
                    "shot: last {} frames mean {:.1} ms ({:.0} fps), p99 {:.1}, worst {:.1} | shadows {} ({} draws, {}k model triangles)",
                    v.len(),
                    mean,
                    1000.0 / mean.max(0.01),
                    p99,
                    worst,
                    if self.renderer.as_ref().is_some_and(|r| r.shadows) { "on" } else { "off" },
                    self.renderer.as_ref().map_or(0, |r| r.shadow_draws),
                    crate::render3d::SHADOW_TRIS.load(std::sync::atomic::Ordering::Relaxed) / 1000
                ));
                if let Some(data) = self.data.clone() {
                    for f in std::mem::take(&mut self.auto.picks) {
                        let (ndc_x, ndc_y) = (f[0] * 2.0 - 1.0, 1.0 - f[1] * 2.0);
                        let inv = (self.cam.proj(rect.width() / rect.height()) * self.cam.view())
                            .inverse();
                        let a = inv.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
                        let b = inv.project_point3(Vec3::new(ndc_x, ndc_y, 0.5));
                        match self.pick(&data, self.cam.eye(), (b - a).normalize()) {
                            Some(i) => {
                                let e = &data.ents[i as usize];
                                eprintln!(
                                    "pick {:.2},{:.2}: {} model {} at {:.0},{:.0},{:.0}",
                                    f[0],
                                    f[1],
                                    data.name(e.name),
                                    data.name(e.model),
                                    e.pos[0],
                                    e.pos[1],
                                    e.pos[2]
                                );
                                if let Some(Slot::Ready { gm, .. }) = self.cache.get(&e.model) {
                                    for l in gm.mat_summary() {
                                        eprintln!("    mat {l}");
                                    }
                                }
                            }
                            None => eprintln!("pick {:.2},{:.2}: nothing", f[0], f[1]),
                        }
                        // what covers the ground there, and why it is or is not drawn
                        let (ro, rd) = (rage(self.cam.eye()), rage((b - a).normalize()));
                        // every placement whose box the ray crosses (drawn or not)
                        let vis_all: HashSet<u32> = self.visible.iter().map(|v| v.0).collect();
                        for (i, e) in data.ents.iter().enumerate() {
                            let (sn, cs) = (-e.yaw).sin_cos();
                            let (px, py) = (ro[0] - e.pos[0], ro[1] - e.pos[1]);
                            let lo = [px * cs - py * sn, px * sn + py * cs, ro[2] - e.pos[2]];
                            let ld = [rd[0] * cs - rd[1] * sn, rd[0] * sn + rd[1] * cs, rd[2]];
                            let (mut t0, mut t1) = (0.0f32, 1500.0f32);
                            for k in 0..3 {
                                if ld[k].abs() < 1e-9 {
                                    if lo[k] < e.lo[k] || lo[k] > e.hi[k] {
                                        t0 = 1e9;
                                    }
                                } else {
                                    let (p, q) =
                                        ((e.lo[k] - lo[k]) / ld[k], (e.hi[k] - lo[k]) / ld[k]);
                                    t0 = t0.max(p.min(q));
                                    t1 = t1.min(p.max(q));
                                }
                            }
                            if t0 > t1 || e.lod > 1 {
                                continue;
                            }
                            let st = match self.cache.get(&e.model) {
                                Some(Slot::Ready { .. }) => "ready".to_string(),
                                Some(Slot::Failed(m)) => {
                                    format!("FAILED {}", m.chars().take(120).collect::<String>())
                                }
                                None => "not loaded".to_string(),
                            };
                            eprintln!("  ray t {:.0} ent {i} {} model '{}' lod {} kind {} rflags {:#x} drawn {} {}", t0, data.name(e.name), data.name(e.model), e.lod, e.kind, e.rflags, vis_all.contains(&(i as u32)), st);
                        }
                        let mut t = 1.0f32;
                        let mut hit = None;
                        while t < 20000.0 {
                            let q = [ro[0] + rd[0] * t, ro[1] + rd[1] * t, ro[2] + rd[2] * t];
                            if q[2] <= data.height(q[0], q[1]).unwrap_or(0.0) {
                                hit = Some(q);
                                break;
                            }
                            t += 2.0;
                        }
                        if let Some(q) = hit {
                            let eye = rage(self.cam.eye());
                            let vis: HashSet<u32> = self.visible.iter().map(|v| v.0).collect();
                            eprintln!(
                                "  ground {:.0},{:.0},{:.0} ({:.0} m away)",
                                q[0], q[1], q[2], t
                            );
                            for (i, e) in data.ents.iter().enumerate() {
                                let (sn, cs) = (-e.yaw).sin_cos();
                                let (px, py) = (q[0] - e.pos[0], q[1] - e.pos[1]);
                                let l = [px * cs - py * sn, px * sn + py * cs];
                                if l[0] < e.lo[0] - 1.0
                                    || l[0] > e.hi[0] + 1.0
                                    || l[1] < e.lo[1] - 1.0
                                    || l[1] > e.hi[1] + 1.0
                                {
                                    continue;
                                }
                                let rad = 0.5
                                    * ((e.hi[0] - e.lo[0]).powi(2)
                                        + (e.hi[1] - e.lo[1]).powi(2)
                                        + (e.hi[2] - e.lo[2]).powi(2))
                                    .sqrt();
                                if rad > 3000.0 {
                                    continue;
                                }
                                let d = ((e.pos[0] - eye[0]).powi(2)
                                    + (e.pos[1] - eye[1]).powi(2)
                                    + (e.pos[2] - eye[2]).powi(2))
                                .sqrt();
                                let ready =
                                    matches!(self.cache.get(&e.model), Some(Slot::Ready { .. }));
                                let failed = match self.cache.get(&e.model) {
                                    Some(Slot::Failed(m)) => m.chars().take(60).collect::<String>(),
                                    _ => String::new(),
                                };
                                eprintln!("    ent {i} {} model {} lod {} kind {} rflags {} rad {:.0} dist {:.0} lod_dist {:.0} cld {:.0} parent {} children {} | drawn {} ready {} cell {} {}", data.name(e.name), data.name(e.model), e.lod, e.kind, e.rflags, rad, d, e.lod_dist, e.child_lod_dist, if e.parent == u32::MAX { -1 } else { e.parent as i64 }, self.children_start.get(i + 1).zip(self.children_start.get(i)).map_or(0, |(a, b)| a - b), vis.contains(&(i as u32)), ready, self.cells.view().use_of(i as u32), failed);
                            }
                        }
                    }
                }
                if let Some((w, h, px)) = self.renderer.as_ref().and_then(|r| r.read_back(rs)) {
                    let _ = render3d::save_png(&path, w, h, &px);
                }
                self.auto.screenshot = None;
                let ui_path = path.with_file_name(format!(
                    "{}_ui.png",
                    path.file_stem().unwrap_or_default().to_string_lossy()
                ));
                self.auto.ui_shot = Some(ui_path);
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            ctx.request_repaint();
        }
        if let Some(p) = self.auto.ui_shot.clone() {
            let shot = ctx.input(|i| {
                i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(img) = shot {
                let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                let _ = render3d::save_png(&p, img.size[0] as u32, img.size[1] as u32, &rgba);
                self.auto.ui_shot = None;
                if self.auto.exit {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            ctx.request_repaint();
        }
    }

    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    fn automation_mtl4(&mut self, ctx: &egui::Context, renderer: &mut Renderer3D4) {
        let Some(path) = self.auto.screenshot.clone() else {
            return;
        };
        self.auto.frames += 1;
        let started = *self.auto.started.get_or_insert_with(Instant::now);
        let idle = self.stats.queued == 0 && self.stats.inflight == 0;
        if idle && self.frame > 5 {
            self.auto.quiet_frames += 1;
        } else {
            self.auto.quiet_frames = 0;
        }
        let loaded = self.pressure > 0
            || self
                .keep
                .iter()
                .all(|model| matches!(self.cache4.get(model), Some(Slot4::Ready { .. })));
        let ready = (self.auto.quiet_frames > 20 && loaded) || started.elapsed().as_secs() > 900;
        if ready {
            match renderer.read_back() {
                Ok(Some((width, height, pixels))) => {
                    if let Err(error) = render3d::save_png(&path, width, height, &pixels) {
                        self.status = format!("MTL4 screenshot failed: {error:#}");
                        eprintln!("[map3d] {}", self.status);
                    } else {
                        eprintln!(
                            "[map3d] MTL4 screenshot saved to {} ({}x{})",
                            path.display(),
                            width,
                            height
                        );
                    }
                }
                Ok(None) => {
                    self.status = "MTL4 screenshot requested before the first map frame".into();
                    eprintln!("[map3d] {}", self.status);
                }
                Err(error) => {
                    self.status = format!("MTL4 screenshot failed: {error:#}");
                    eprintln!("[map3d] {}", self.status);
                }
            }
            self.auto.screenshot = None;
            if self.auto.exit {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else {
            ctx.request_repaint();
        }
    }

    /// Estimated GPU bytes: vertex, index and instance buffers plus textures.
    fn gpu_bytes(&self) -> u64 {
        let mut b = self.tex_bytes as u64;
        for s in self.cache.values() {
            if let Slot::Ready { gm, .. } = s {
                b += gm.instances.size();
                for m in &gm.meshes {
                    b += m.bytes();
                }
            }
        }
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
        for slot in self.cache4.values() {
            if let Slot4::Ready { gm, .. } = slot {
                b += gm.buffer_bytes();
            }
        }
        b + self.world.stats.gpu_bytes + self.cells.bytes
    }

    /// One line to stderr and `<work>/map3d_perf.log`.
    fn perf_log(&mut self, what: &str) {
        let m = mem::query();
        let st = &self.stats;
        let er = rage(self.cam.eye());
        let ws = self.world.stats.clone();
        let line = format!(
            "[map3d] {what} | map est {:.2} GB (peak {:.2}, process peak {:.2}) | GPU real {:.2} + {:.2} shared GB (peak {:.2}, spill peak {:.2}, budget {}) | coarse {} (near 250 m {}) | terrain {} tiles ({} ground, level <= {}, {} resident, {} queued, {:.1} M tris) | t {:.1} s (data {:.1} s, first view {}) | eye ({:.0}, {:.0}, {:.0}) | RAM {:.2} GB | GPU est {:.2} GB (textures {:.2}, far field {:.2}) | models {} | inst {} | {:.1} M tris | update {:.1} ms ({} tested) | draws {} | render cpu {:.1} ms | stream {:.1} ms | terrain {:.1} ms | windows {:.1} ms | ui total {:.1} ms | size cut x{:.2} | loads {}: lookup {:.0} ms, export {} x {:.0} ms, glb {:.0} ms avg | textures: {} small hits ({} ttpf bc), {} full decodes ({:.0} ms avg, {:.2} Mpx avg), image step {:.0} ms per model",
            mem::gb(self.mem_est),
            mem::gb(self.perf.peak_est),
            mem::gb(self.perf.peak_ram),
            mem::gb(self.gpu_real.0),
            mem::gb(self.gpu_real.1),
            mem::gb(self.perf.peak_gpu),
            mem::gb(self.perf.peak_gpu_shared),
            self.gpu_cap.map_or("-".to_string(), |c| format!("{:.1} GB", mem::gb(c))),
            self.perf.coarse_s.map_or("-".to_string(), |v| format!("{v:.1} s")),
            self.perf.near_s.map_or("-".to_string(), |v| format!("{v:.1} s")),
            ws.drawn, ws.ground, ws.max_level, ws.resident, ws.queued, ws.tris as f32 / 1e6,
            self.perf.t_open.map_or(0.0, |t| t.elapsed().as_secs_f32()),
            self.perf.data_s.unwrap_or(0.0),
            self.perf.first_idle_s.map_or("-".to_string(), |v| format!("{v:.1} s")),
            er[0], er[1], er[2],
            mem::gb(m.process),
            self.gpu_bytes() as f32 / (1u64 << 30) as f32,
            self.tex_bytes as f32 / (1u64 << 30) as f32,
            ws.gpu_bytes as f32 / (1u64 << 30) as f32,
            st.models_ready, st.instances, st.tris as f32 / 1e6, st.update_ms, st.visited, st.draws, st.render_ms, st.phase[0], st.phase[1], st.phase[2], st.phase[3], self.size_boost,
            LOAD_T[3].load(Ordering::Relaxed),
            LOAD_T[0].load(Ordering::Relaxed) as f32 / 1000.0 / LOAD_T[3].load(Ordering::Relaxed).max(1) as f32,
            LOAD_T[4].load(Ordering::Relaxed),
            LOAD_T[1].load(Ordering::Relaxed) as f32 / 1000.0 / LOAD_T[4].load(Ordering::Relaxed).max(1) as f32,
            LOAD_T[2].load(Ordering::Relaxed) as f32 / 1000.0 / LOAD_T[3].load(Ordering::Relaxed).max(1) as f32,
            glb::TEX_T[0].load(Ordering::Relaxed),
            glb::TEX_TTPF_BC.load(Ordering::Relaxed),
            glb::TEX_T[1].load(Ordering::Relaxed),
            glb::TEX_T[2].load(Ordering::Relaxed) as f32 / 1000.0 / glb::TEX_T[1].load(Ordering::Relaxed).max(1) as f32,
            glb::TEX_T[3].load(Ordering::Relaxed) as f32 / 1024.0 / glb::TEX_T[1].load(Ordering::Relaxed).max(1) as f32,
            glb::TEX_T[4].load(Ordering::Relaxed) as f32 / 1000.0 / LOAD_T[3].load(Ordering::Relaxed).max(1) as f32
        );
        let line = format!(
            "{line} | {} ({} placements) | {} fallbacks",
            self.cells.summary(),
            self.stats.in_cells,
            self.stats.n_fb
        );
        eprintln!("{line}");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(&self.work).join("map3d_perf.log"))
        {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }

    /// Share of the wanted on-screen size (bbox radius / distance) whose
    /// model is not loaded yet; children covered by a drawn parent count as
    /// covered.
    fn hole_share(&self, data: &MapData) -> f32 {
        let eye = rage(self.cam.eye());
        let (mut tot, mut miss) = (0.0f32, 0.0f32);
        let drawn: HashSet<u32> = self
            .visible
            .iter()
            .filter(|(_, m)| matches!(self.cache.get(m), Some(Slot::Ready { .. })))
            .map(|v| v.0)
            .collect();
        for &(i, m) in &self.visible {
            let e = &data.ents[i as usize];
            let r = 0.5
                * ((e.hi[0] - e.lo[0]).powi(2)
                    + (e.hi[1] - e.lo[1]).powi(2)
                    + (e.hi[2] - e.lo[2]).powi(2))
                .sqrt();
            let d = ((e.pos[0] - eye[0]).powi(2)
                + (e.pos[1] - eye[1]).powi(2)
                + (e.pos[2] - eye[2]).powi(2))
            .sqrt()
            .max(r)
            .max(1.0);
            let w = (r / d).min(1.0);
            tot += w;
            if !matches!(self.cache.get(&m), Some(Slot::Ready { .. }))
                && !(e.parent != u32::MAX && drawn.contains(&e.parent))
            {
                miss += w;
            }
        }
        if tot > 0.0 {
            miss / tot
        } else {
            0.0
        }
    }

    /// SIXNG_MAP_DRAWLOG=1: with each tick line, the models with the most
    /// draw calls per frame (main pass, then shadow pass) since the last
    /// tick: name, draws, meshes, instances.
    fn draw_log(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("SIXNG_MAP_DRAWLOG").is_ok_and(|v| v != "0")) {
            return;
        }
        let frames = (self.frame - std::mem::replace(&mut self.draw_log_frame, self.frame)).max(1) as f32;
        let Some(data) = self.data.clone() else {
            return;
        };
        let mut rows: Vec<(u32, [u32; 2], usize, u32)> = self
            .cache
            .iter()
            .filter_map(|(&m, s)| match s {
                Slot::Ready { gm, .. } => Some((
                    m,
                    [gm.drawn[0].swap(0, Relaxed), gm.drawn[1].swap(0, Relaxed)],
                    gm.meshes.len(),
                    gm.n_instances,
                )),
                _ => None,
            })
            .collect();
        for (k, what) in ["main", "shadow"].iter().enumerate() {
            let total: u32 = rows.iter().map(|r| r.1[k]).sum();
            rows.sort_by(|a, b| b.1[k].cmp(&a.1[k]));
            let top: Vec<String> = rows
                .iter()
                .take(10)
                .filter(|r| r.1[k] > 0)
                .map(|r| {
                    format!(
                        "{} {:.0} ({} meshes, {} inst)",
                        data.name(r.0),
                        r.1[k] as f32 / frames,
                        r.2,
                        r.3
                    )
                })
                .collect();
            let models = rows.iter().filter(|r| r.1[k] > 0).count();
            eprintln!(
                "[map3d] draws {what}: {:.0}/frame over {models} models; top: {}",
                total as f32 / frames,
                top.join("; ")
            );
        }
    }

    fn frames_ok(&self) -> bool {
        // under memory pressure not every wanted model will load: an empty
        // queue is as good as it gets. The map data and the terrain's
        // height pyramid must be in first: before them nothing is queued,
        // and an empty queue would pass for a loaded view.
        self.data.is_some()
            && (!self.show_terrain || self.world.ready())
            && self.sectors.idle()
            && (!self.show_terrain || self.world.idle())
            && (self.pressure > 0
                // the model-count cap is full and the nearest models are in
                || self.stats.capped
                || self.keep.iter().all(|model| {
                    self.cache.contains_key(model) || {
                        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                        {
                            matches!(
                                self.cache4.get(model),
                                Some(Slot4::Ready { .. } | Slot4::Failed(_))
                            )
                        }
                        #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
                        {
                            false
                        }
                    }
                }))
    }
}

impl Drop for Map3D {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.cv.notify_all();
    }
}

trait NanOr {
    fn nan_or(self, v: f32) -> f32;
}
impl NanOr for f32 {
    fn nan_or(self, v: f32) -> f32 {
        if self.is_nan() {
            v
        } else {
            self
        }
    }
}

/// Compact spatial grid (cell lists in one array) over the baked map box.
struct CsrGrid {
    cell: f32,
    nx: usize,
    ny: usize,
    start: Vec<u32>,
    items: Vec<u32>,
}

impl CsrGrid {
    fn build(cell: f32, pts: &[(f32, f32, u32)]) -> Self {
        let nx = (crate::mapbake::W as f32 * crate::mapbake::CELL / cell).ceil() as usize + 1;
        let ny = (crate::mapbake::H as f32 * crate::mapbake::CELL / cell).ceil() as usize + 1;
        let key = |x: f32, y: f32| -> Option<usize> {
            let cx = ((x - crate::mapbake::X0) / cell).floor();
            let cy = ((crate::mapbake::Y1 - y) / cell).floor();
            (cx >= 0.0 && cy >= 0.0 && (cx as usize) < nx && (cy as usize) < ny)
                .then(|| cy as usize * nx + cx as usize)
        };
        let mut start = vec![0u32; nx * ny + 1];
        for &(x, y, _) in pts {
            if let Some(k) = key(x, y) {
                start[k + 1] += 1;
            }
        }
        for k in 0..nx * ny {
            start[k + 1] += start[k];
        }
        let mut fill = start.clone();
        let mut items = vec![0u32; start[nx * ny] as usize];
        for &(x, y, i) in pts {
            if let Some(k) = key(x, y) {
                items[fill[k] as usize] = i;
                fill[k] += 1;
            }
        }
        CsrGrid {
            cell,
            nx,
            ny,
            start,
            items,
        }
    }

    /// Cell range (cx0, cx1, cy0, cy1) covering a box.
    fn cells(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> (usize, usize, usize, usize) {
        let cl = |v: f32, n: usize| ((v.floor().max(0.0)) as usize).min(n - 1);
        (
            cl((x0 - crate::mapbake::X0) / self.cell, self.nx),
            cl((x1 - crate::mapbake::X0) / self.cell, self.nx),
            cl((crate::mapbake::Y1 - y1) / self.cell, self.ny),
            cl((crate::mapbake::Y1 - y0) / self.cell, self.ny),
        )
    }

    /// Items of cells cx0..=cx1 in row cy.
    fn row(&self, cy: usize, cx0: usize, cx1: usize, mut f: impl FnMut(u32)) {
        let row = cy * self.nx;
        for &i in &self.items[self.start[row + cx0] as usize..self.start[row + cx1 + 1] as usize] {
            f(i);
        }
    }

    fn query(&self, x0: f32, y0: f32, x1: f32, y1: f32, mut f: impl FnMut(u32)) {
        let cl = |v: f32, n: usize| ((v.floor().max(0.0)) as usize).min(n - 1);
        let cx0 = cl((x0 - crate::mapbake::X0) / self.cell, self.nx);
        let cx1 = cl((x1 - crate::mapbake::X0) / self.cell, self.nx);
        let cy0 = cl((crate::mapbake::Y1 - y1) / self.cell, self.ny);
        let cy1 = cl((crate::mapbake::Y1 - y0) / self.cell, self.ny);
        for cy in cy0..=cy1 {
            let row = cy * self.nx;
            for &i in
                &self.items[self.start[row + cx0] as usize..self.start[row + cx1 + 1] as usize]
            {
                f(i);
            }
        }
    }
}

/// Texture size cap of a model's first load (sharper copies follow).
const FIRST_TEX: u32 = 64;

/// Upper bounds of the entity LOD-distance classes (m, at game scale).
const DIST_CLASSES: [f32; 7] = [50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, f32::INFINITY];
/// Upper bounds of the bbox-radius classes (m).
const SIZE_CLASSES: [f32; 4] = [2.0, 8.0, 32.0, f32::INFINITY];

/// Entities of one LOD level, LOD-distance class and size class, so that a
/// visibility update only visits entities that can be in range.
struct Bucket {
    level: usize,
    /// Index into DIST_CLASSES, DIST_CLASSES.len() = no own distance (LOD band),
    /// usize::MAX = linked into a LOD hierarchy (always queried to the far limit).
    dist: usize,
    size: usize,
    count: usize,
    grid: CsrGrid,
}

impl Bucket {
    /// Query radius around the eye for the current detail settings.
    fn radius(&self, d: &Detail) -> f32 {
        let rmax = d.radii[5].max(MAX_DRAW_DIST);
        let k = d.radii[0] / 330.0;
        let lim = if self.dist == usize::MAX {
            rmax
        } else if self.dist < DIST_CLASSES.len() {
            DIST_CLASSES[self.dist] * k
        } else if self.level == 0 {
            d.radii[0].max(if d.hd_fallback {
                d.radii[1].min(d.radii[0] * 1.75)
            } else {
                2800.0 * k
            })
        } else if self.level == 1 {
            d.radii[1].max(4000.0 * k)
        } else if !d.hd_fallback {
            rmax
        } else {
            d.radii[self.level]
        };
        let ms = lod_min_size(d.min_size, self.level);
        let size_lim = if self.dist == usize::MAX || ms <= 0.0 {
            f32::INFINITY
        } else {
            SIZE_CLASSES[self.size] / ms
        };
        // bbox centres sit up to one radius from the placement origin
        let margin = if self.size + 1 < SIZE_CLASSES.len() {
            SIZE_CLASSES[self.size]
        } else {
            600.0
        };
        lim.min(size_lim).min(rmax) + margin
    }
}

pub(crate) fn hash32(i: u32) -> u32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^ (x >> 16)
}

/// Export (if needed) and load one model by entry id ("levels.rpf@<hex>").
/// Loader timing totals (µs): index lookup, export, GLB + texture load; then counts.
static LOAD_T: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Archive id -> (entry offset -> entry index), built once per archive.
/// Also caches resolved archives (name -> info): resolving lists the game
/// folder each time.
pub(crate) type OffMaps = Arc<Mutex<HashMap<String, Arc<sixng_core::export::ModelResolver>>>>;
pub(crate) type ArcCache =
    Arc<Mutex<HashMap<String, (sixng_core::game::ArchiveInfo, Arc<ArchiveIndex>)>>>;

/// Merge the meshes of a model that share a material (and are not skinned)
/// into one, so each material is one draw call.
fn merge_meshes(mut m: glb::Model) -> glb::Model {
    if m.meshes.len() < 2 {
        return m;
    }
    let mut out: Vec<glb::Mesh> = Vec::new();
    let mut slot: HashMap<(Option<usize>, bool, u32), usize> = HashMap::new();
    for me in std::mem::take(&mut m.meshes) {
        if me.skinned {
            out.push(me);
            continue;
        }
        let key = (me.material, me.has_tangents, me.uv_sets as u32);
        match slot.get(&key) {
            Some(&k) if out[k].verts.len() + me.verts.len() < (1 << 24) => {
                let o = &mut out[k];
                let base = o.verts.len() as u32;
                let (n0, n1) = (o.verts.len() as f32, me.verts.len() as f32);
                let c0 = Vec3::from(o.centre);
                let c1 = Vec3::from(me.centre);
                o.centre = ((c0 * n0 + c1 * n1) / (n0 + n1).max(1.0)).into();
                o.verts.extend_from_slice(&me.verts);
                o.indices.extend(me.indices.iter().map(|i| i + base));
            }
            _ => {
                slot.insert(key, out.len());
                out.push(me);
            }
        }
    }
    m.meshes = out;
    m
}

fn resolve_glb_path(
    ws: &Workspace,
    cache: &Path,
    id: &str,
    lod: usize,
    no_textures: bool,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    offs: &OffMaps,
    arcs: &ArcCache,
) -> anyhow::Result<PathBuf> {
    let t0 = Instant::now();
    let add = |k: usize, t: Instant| {
        LOAD_T[k].fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed)
    };
    let (archive, _) = id
        .split_once('@')
        .ok_or_else(|| anyhow::anyhow!("bad model id {id}"))?;
    let got = arcs.lock().unwrap().get(archive).cloned();
    let (a, ix) = match got {
        Some(v) => v,
        None => {
            let v = model_view::index_for(ws, archive, idx)?;
            arcs.lock().unwrap().insert(archive.to_string(), v.clone());
            v
        }
    };
    let map = {
        let got = offs.lock().unwrap().get(&a.id).cloned();
        match got {
            Some(m) => m,
            None => {
                let m = Arc::new(sixng_core::export::ModelResolver::new(&ix.entries));
                offs.lock().unwrap().insert(a.id.clone(), m.clone());
                m
            }
        }
    };
    let (e, member) = map.resolve(&ix.entries, id)?;
    let selected = member
        .map(|name| sixng_core::export::member_entry(e, name))
        .transpose()?;
    let e = selected.as_ref().unwrap_or(e);
    let dir = cache
        .join("models")
        .join(sixng_core::game::index_stem(&a.id))
        .join(sixng_core::export::export_base_name(e));
    add(0, t0);
    if !dir.join("model.glb").exists() {
        let t1 = Instant::now();
        let eo = ExportOptions {
            out: cache.to_path_buf(),
            png: !no_textures,
            dds: false,
            raw: false,
            force: false,
            skip_embedded_textures: false,
            lod: sixng_core::export::LodSelection::Default,
            obj: false,
            body_shape: Vec::new(),
            head_skin: 0,
            animal_coat: 0,
            paint: None,
            tex_remap: Default::default(), ped_tints: Default::default(), part_skins: Default::default(), part_decorations: Default::default(), skin_tone: 0, part_colours: Default::default(), part_presets: Default::default(), part_flat_colours: Default::default(), part_hidden: Default::default(), part_layers: Default::default(),
        };
        let _ = sixng_core::export::export_entry(&a, e, &eo)?;
        add(1, t1);
        LOAD_T[4].fetch_add(1, Ordering::Relaxed);
    }
    let lods = model_view::lods_in(&dir);
    if lods.is_empty() {
        anyhow::bail!("{id} has no model.glb");
    }
    Ok(lods[model_view::lod_index(&lods, lod)].clone())
}

pub(crate) fn load_model(
    ws: &Workspace,
    cache: &Path,
    id: &str,
    lod: usize,
    opts: &glb::LoadOpts,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    offs: &OffMaps,
    arcs: &ArcCache,
) -> anyhow::Result<glb::Model> {
    let path = resolve_glb_path(ws, cache, id, lod, opts.no_textures, idx, offs, arcs)?;
    let t2 = Instant::now();
    let r = glb::load_with(&path, cache, opts);
    LOAD_T[2].fetch_add(t2.elapsed().as_micros() as u64, Ordering::Relaxed);
    LOAD_T[3].fetch_add(1, Ordering::Relaxed);
    r
}

fn load_model_textures(
    ws: &Workspace,
    cache: &Path,
    id: &str,
    lod: usize,
    opts: &glb::LoadOpts,
    idx: &Arc<Mutex<HashMap<String, Arc<ArchiveIndex>>>>,
    offs: &OffMaps,
    arcs: &ArcCache,
) -> anyhow::Result<glb::ModelTextures> {
    let path = resolve_glb_path(ws, cache, id, lod, opts.no_textures, idx, offs, arcs)?;
    let t2 = Instant::now();
    let ttpf = sixng_core::ttpf::try_global();
    let r = glb::load_textures(&path, cache, opts, ttpf.as_deref());
    LOAD_T[2].fetch_add(t2.elapsed().as_micros() as u64, Ordering::Relaxed);
    LOAD_T[3].fetch_add(1, Ordering::Relaxed);
    r
}

/// The water maps' loading state (see `Map3D::water_maps`).
enum WaterMaps {
    Idle,
    Loading(Arc<Mutex<Option<anyhow::Result<sixng_core::water::ViewMaps>>>>),
    Done,
}

/// Update learned VRAM budget and compute GPU memory pressure (`0..=2`).
///
/// Guards against transient Vulkan/WGPU staging or swapchain-resize shared-memory
/// spikes falsely clamping a large GPU down to a few gigabytes and causing a
/// permanent `pressure 2` eviction loop:
/// - Requires `shr - shr0 > SPILL` (1 GB) sustained for `GPU_SPILL_STREAK_REQ`
///   consecutive checks (1.5 s), AND on GPUs with known dedicated VRAM either
///   dedicated usage >= 60% of `vram_total` or spill > 2 * `SPILL`.
/// - Clamps any lowered cap to at least 50% of `vram_total` when known.
/// - On discrete GPUs, charges dedicated VRAM (plus active overflow beyond
///   `SPILL`) against `gpu_cap` rather than baseline/transient staging memory.
fn eval_gpu_pressure(
    ded: u64,
    shr: u64,
    shr0: u64,
    vram_total: Option<u64>,
    cur_pressure: u8,
    gpu_cap: &mut Option<u64>,
    spill_streak: &mut u8,
) -> (u8, Option<u64>) {
    let spilled = shr.saturating_sub(shr0);
    let vram_high = vram_total.map_or(true, |v| ded >= (v as f64 * 0.60) as u64);
    let real_spill = (spilled > SPILL && vram_high) || spilled > SPILL * 2;
    let mut lowered_cap = None;
    if real_spill {
        *spill_streak = spill_streak.saturating_add(1);
        if *spill_streak >= GPU_SPILL_STREAK_REQ {
            let raw_cap = ((ded + shr) as f64 * 0.85) as u64;
            let floor = vram_total.map_or(0, |v| (v as f64 * 0.50) as u64);
            let cap = raw_cap.max(floor);
            if gpu_cap.map_or(true, |cur| cap < cur) {
                *gpu_cap = Some(cap);
                lowered_cap = Some(cap);
            }
        }
    } else {
        *spill_streak = 0;
    }
    let used = if vram_total.is_some() {
        ded + if spilled > SPILL { spilled } else { 0 }
    } else {
        ded + shr
    };
    let p_gpu = if let Some(cap) = *gpu_cap {
        let hold = if cur_pressure > 0 { 0.92 } else { 1.0 }; // hysteresis
        if used as f64 > cap as f64 * 1.15 {
            2
        } else if used as f64 > cap as f64 * hold {
            1
        } else {
            0
        }
    } else {
        0
    };
    (p_gpu, lowered_cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn transient_staging_spike_does_not_clamp_vram_budget() {
        let vram = Some(16 * GB);
        let mut cap = Some(12 * GB);
        let mut streak = 0;
        // Repro of the v0.18.0 ultrawide bug: 3.5 GB dedicated + 0.5 GB staging spill
        for _ in 0..5 {
            let (p, lowered) = eval_gpu_pressure(
                (3.5 * GB as f64) as u64,
                (0.6 * GB as f64) as u64,
                (0.1 * GB as f64) as u64,
                vram,
                0,
                &mut cap,
                &mut streak,
            );
            assert_eq!(p, 0);
            assert_eq!(lowered, None);
            assert_eq!(cap, Some(12 * GB));
            assert_eq!(streak, 0);
        }
    }

    #[test]
    fn single_tick_large_spill_does_not_lower_cap() {
        let vram = Some(16 * GB);
        let mut cap = Some(12 * GB);
        let mut streak = 0;
        let (_, lowered1) = eval_gpu_pressure(
            11 * GB,
            (1.6 * GB as f64) as u64,
            (0.1 * GB as f64) as u64,
            vram,
            0,
            &mut cap,
            &mut streak,
        );
        assert_eq!(lowered1, None);
        assert_eq!(streak, 1);
        // Recovers on next tick -> streak resets
        let (_, lowered2) = eval_gpu_pressure(
            11 * GB,
            (0.5 * GB as f64) as u64,
            (0.1 * GB as f64) as u64,
            vram,
            0,
            &mut cap,
            &mut streak,
        );
        assert_eq!(lowered2, None);
        assert_eq!(streak, 0);
        assert_eq!(cap, Some(12 * GB));
    }

    #[test]
    fn sustained_real_spill_lowers_cap_with_floor() {
        let vram = Some(16 * GB);
        let mut cap = Some(12 * GB);
        let mut streak = 0;
        let mut lowered = None;
        for _ in 0..GPU_SPILL_STREAK_REQ {
            let (_, l) = eval_gpu_pressure(
                10 * GB,
                (1.6 * GB as f64) as u64,
                (0.1 * GB as f64) as u64,
                vram,
                0,
                &mut cap,
                &mut streak,
            );
            lowered = l;
        }
        assert!(lowered.is_some());
        let new_cap = cap.unwrap();
        assert!(new_cap >= 8 * GB && new_cap < 12 * GB);
    }

    #[test]
    fn dedicated_vram_pressure_triggers_without_spill() {
        let vram = Some(16 * GB);
        let mut cap = Some(12 * GB);
        let mut streak = 0;
        let (p1, _) = eval_gpu_pressure(
            (12.2 * GB as f64) as u64,
            (0.2 * GB as f64) as u64,
            (0.1 * GB as f64) as u64,
            vram,
            0,
            &mut cap,
            &mut streak,
        );
        assert_eq!(p1, 1);
        let (p2, _) = eval_gpu_pressure(
            14 * GB,
            (0.2 * GB as f64) as u64,
            (0.1 * GB as f64) as u64,
            vram,
            1,
            &mut cap,
            &mut streak,
        );
        assert_eq!(p2, 2);
    }

    #[test]
    fn native_lod_bands_honor_gta_ranges_and_skip_lod1_fallback_flood() {
        let d = Detail::from_level(0.4); // medium: k = 1.0
        assert!(!d.hd_fallback);
        let mk = |lod: u8, kind: u8, ld: f32, cld: f32| EntRec {
            pos: [0.0; 3],
            yaw: 0.0,
            lo: [-20.0; 3],
            hi: [20.0; 3],
            name: 0,
            model: 1,
            file: 0,
            arch: 1,
            lod,
            kind,
            rflags: 0,
            _pad: 0,
            parent: u32::MAX,
            lod_dist: ld,
            child_lod_dist: cld,
        };
        // HD structural tiles add surface radius and floor above NATIVE_LO[1] so large
        // road/highway decks (e.g. ld=86, rad=60.8) overlap cleanly with LOD1; small
        // props keep their exact authored lod_dist (60 m).
        assert_eq!(band_unit(&mk(0, 1, 171.0, 0.0), 30.0, &d, false), (0.0, 201.0));
        assert_eq!(band_unit(&mk(0, 0, 86.0, 0.0), 60.8, &d, false), (0.0, 156.0));
        assert_eq!(band_unit(&mk(0, 2, 60.0, 0.0), 1.0, &d, false), (0.0, 60.0));
        // LOD1 overlaps HD cleanly ([child_lod_dist.min(165) * 0.85, lod_dist]) and
        // does NOT flood 0..110 m as individual per-placement fallbacks
        let (lo1, hi1) = band_unit(&mk(1, 4, 450.0, 130.0), 45.0, &d, false);
        assert!((lo1 - 110.5).abs() < 0.1 && (hi1 - 450.0).abs() < 0.1);
        assert!(lo1 < 156.0, "LOD1 must overlap HD road decks with zero gap");
        assert_eq!(fb_floor_unit(&d, 1), None);
        // SLOD1..SLOD4 chain seamlessly up to 23+ km and SLOD2..4 are exempt from min_size culling
        let (lo5, hi5) = band_unit(&mk(5, 4, 20044.0, 6787.0), 150.0, &d, false);
        assert!((lo5 - 6787.0 * 0.92).abs() < 1.0 && (hi5 - 20044.0).abs() < 1.0);
        assert_eq!(lod_min_size(0.0084, 3), 0.0);
        assert_eq!(lod_min_size(0.0084, 4), 0.0);
        assert_eq!(lod_min_size(0.0084, 5), 0.0);
        assert!(fb_floor_unit(&d, 2).unwrap() > 100.0);
    }
}
