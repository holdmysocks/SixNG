//! sixng-gui: manual browser / extractor over sixng-core.
#![windows_subsystem = "windows"]
use eframe::egui;
use sixng_core::classify::Kind;
use sixng_core::export::{self, ExportOptions, Filter, Progress, Workspace};
use sixng_core::game::ArchiveInfo;
use sixng_core::resource::Resource;
use sixng_core::scan::{ArchiveIndex, Entry};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod accum;
mod assemble;
mod framegen;
mod hairblur;
mod atmo;
mod bc;
mod cells;
mod fabric;
mod glb;
mod gpu_draw;
mod gpu_rt;
mod gpu_time;
mod lights;
mod livery;
mod livery_ui;
mod map2d;
mod map3d;
mod map_cells;
mod mem;
mod sector_view;
mod world3d;

/// Export cache for the viewers. Bumped when the export layout changes
/// (v2, 2026-11-20: LOD levels from the main LOD group; parts split out;
/// v3, 2026-11-20: normals without a stored normal rebuilt from the faces;
/// v4, 2026-11-20: alpha-bucket cloth with a constant colour alpha drawn opaque).
pub const GUI_CACHE: &str = "gui_cache_v4";
mod audio_view;
mod bakejob;
mod clip_picker;
mod jobs;
mod library;
mod mapbake;
#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
mod modelbakejob;
#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
mod metal4_app;
mod model_picker;
mod model_view;
mod pages;
mod ped_parts;
mod render3d;
mod scenes_view;
mod shadow;
mod siren_sound;
#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
mod render3d_metal4;
#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
mod frame_presentation_mtl4;
mod texture_view;
mod thumbs;
mod updater;
mod vehicle_db;

/// Command-line automation (verification screenshots):
/// `sixng-gui --model <id|regex|glb> [--lod N] [--mode N] [--slot N] [--rma N] [--wire] [--skeleton]
///  [--tod H] [--paint r,g,b] [--finish N] [--pearl A] [--spin R] [--door R] [--yaw R] [--pitch R] [--zoom F]
///  [--sector-grid [N]] (Map 2D / 3D: grid N of levels.rpf, default the world grid)
///  [--no-tint] [--expr face_039=1,…] [--hair hex,hex] [--hair-width MM] [--full-set] [--size WxH] --screenshot out.png --exit`
/// `--bake-model-cache [--cache-root <dir>]` (macOS + metal4-poc: offline SXMTLIO2 model cache baking)
#[derive(Default, Clone)]
struct Cli {
    args: std::collections::HashMap<String, String>,
}
impl Cli {
    fn parse() -> Self {
        let mut args = std::collections::HashMap::new();
        let v: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < v.len() {
            if let Some(k) = v[i].strip_prefix("--") {
                if i + 1 < v.len() && !v[i + 1].starts_with("--") {
                    args.insert(k.to_string(), v[i + 1].clone());
                    i += 2;
                    continue;
                }
                args.insert(k.to_string(), String::new());
            }
            i += 1;
        }
        Cli { args }
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.args.get(k).map(|s| s.as_str())
    }
    fn f(&self, k: &str) -> Option<f32> {
        self.get(k).and_then(|s| s.parse().ok())
    }
    fn u(&self, k: &str) -> Option<u32> {
        self.get(k).and_then(|s| s.parse().ok())
    }
    fn has(&self, k: &str) -> bool {
        self.args.contains_key(k)
    }
}

fn default_true() -> bool {
    true
}

/// App settings (game and work folders); see `settings_path`.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(default)]
struct AppSettings {
    game: Option<String>,
    work: Option<String>,
    /// export folder (Export / extract jobs)
    out: Option<String>,
    thumb_budget_mb: Option<u64>,
    /// the first-run setup was finished or skipped
    setup_done: bool,
    /// opt-in self-updater preference (default: Off — zero network traffic)
    update_mode: updater::UpdateMode,
    /// whether the user has already chosen an update preference
    updates_prompted: bool,
    /// persisted baked texture resolution (`0` = Auto, `2`/`4`/`8` = `2×`/`4×`/`8×`, or `1024`/`2048`/`4096`/`8192`)
    #[serde(default)]
    export_bake_res: u32,
    /// whether skin micro-detail, head micro-cavity, and fabric weave detail maps are baked on export (default `true`)
    #[serde(default = "default_true")]
    export_bake_detail: bool,
    /// optional folder of upscaled/edited `<hash>.png` source overrides (`--tex-override`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tex_override: Option<String>,
    /// preferred wgpu graphics backend (`""` = Auto, `"dx12"`, `"vulkan"`, `"metal"`, `"gl"`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    gpu_backend: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            game: None,
            work: None,
            out: None,
            thumb_budget_mb: None,
            setup_done: false,
            update_mode: updater::UpdateMode::default(),
            updates_prompted: false,
            export_bake_res: 0,
            export_bake_detail: true,
            tex_override: None,
            gpu_backend: String::new(),
        }
    }
}

/// The exe's folder for portable installs; None inside a macOS .app bundle,
/// which must not be written to (settings and work go to the user folder).
fn portable_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    (!dir.ends_with("Contents/MacOS")).then_some(dir)
}

/// `sixng-settings.json` next to the exe (portable installs), else in the
/// per-user settings folder (`sixng_core::user_settings_dir`).
fn settings_path() -> Option<PathBuf> {
    let local = portable_dir().map(|d| d.join("sixng-settings.json"));
    if let Some(l) = &local {
        if l.exists() {
            return local;
        }
    }
    let user = sixng_core::user_settings_dir().map(|d| d.join("settings.json"));
    user.clone().filter(|p| p.exists()).or(local).or(user)
}

fn load_settings() -> AppSettings {
    settings_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_settings(s: &AppSettings) -> std::io::Result<()> {
    let p = settings_path().ok_or_else(|| std::io::Error::other("no settings location"))?;
    let data = serde_json::to_vec_pretty(s).unwrap();
    match sixng_core::atomic::write(&p, &data) {
        Ok(()) => Ok(()),
        Err(_) => {
            // exe folder not writable: use the per-user settings folder
            let p = sixng_core::user_settings_dir()
                .ok_or_else(|| std::io::Error::other("no per-user settings folder"))?
                .join("settings.json");
            std::fs::create_dir_all(p.parent().unwrap())?;
            sixng_core::atomic::write(p, data)
        }
    }
}

/// Compare two filesystem paths after lexical component normalization
/// (case-insensitive on Windows).
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| -> Vec<String> {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .map(|c| {
                let s = c.as_os_str().to_string_lossy().into_owned();
                #[cfg(windows)]
                {
                    s.to_ascii_lowercase()
                }
                #[cfg(not(windows))]
                {
                    s
                }
            })
            .collect()
    };
    norm(a) == norm(b)
}

/// Default work folder when no explicit override is active: `work` next to the
/// exe (or inside the per-user settings folder for a macOS `.app`).
pub(crate) fn fallback_work_dir() -> PathBuf {
    portable_dir()
        .or_else(sixng_core::user_settings_dir)
        .map(|d| d.join("work"))
        .unwrap_or_else(|| PathBuf::from("work"))
}

/// Resolve the initial work folder: `$SIXNG_WORK`, else a still-existing saved
/// setting, else `work` next to the exe (or in the user settings folder for a
/// macOS `.app`).
///
/// Older versions persisted the auto-generated portable `<exe_dir>/work` path
/// into the per-user `settings.json`. If that saved folder was deleted (or is
/// an empty folder while the current portable install already has an indexed
/// `<exe_dir>/work/index`), fall back to the current portable/user `work`
/// folder instead of resurrecting the stale release path.
fn resolve_default_work(
    env_work: Option<String>,
    saved_work: Option<String>,
    portable: Option<&Path>,
    user: Option<&Path>,
) -> String {
    if let Some(w) = env_work.filter(|s| !s.trim().is_empty()) {
        return w;
    }
    let fallback = portable
        .or(user)
        .map(|d| d.join("work"))
        .unwrap_or_else(|| PathBuf::from("work"));
    if let Some(w) = saved_work.filter(|s| !s.trim().is_empty()) {
        let p = Path::new(&w);
        if p.is_dir() {
            let superseded_by_portable = portable.is_some()
                && !same_path(p, &fallback)
                && !p.join("index").is_dir()
                && fallback.join("index").is_dir();
            if !superseded_by_portable {
                return w;
            }
        }
    }
    fallback.display().to_string()
}

/// Work folder: $SIXNG_WORK, else the saved setting, else `work` next to the
/// exe (in the user settings folder for a macOS .app).
fn default_work() -> String {
    let portable = portable_dir();
    let user = sixng_core::user_settings_dir();
    resolve_default_work(
        std::env::var("SIXNG_WORK").ok(),
        load_settings().work,
        portable.as_deref(),
        user.as_deref(),
    )
}

/// Game folder: $SIXNG_GAME, else the saved setting, else empty (the app
/// then asks for it on start).
fn default_game() -> String {
    std::env::var("SIXNG_GAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| load_settings().game)
        .unwrap_or_default()
}

/// True in a build that can draw with the Metal 4 renderer: macOS with the
/// opt-in `metal4-poc` feature. That renderer has no path for lit vehicle
/// lamps, the occlusion of a vehicle material map or the per-pixel fabric
/// weave, so those stay off in such a build. Every other build, the normal
/// macOS one included, draws with the wgpu shader and has them.
pub(crate) const METAL4_BUILD: bool = cfg!(all(target_os = "macos", feature = "metal4-poc"));

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    if !cli.has("bake-map") && !cli.has("bake-model-cache") {
        updater::cleanup_old_binaries();
    }
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    if cli.has("metal4-window") || cli.args.is_empty() {
        match metal4_app::is_available() {
            Ok(true) => return metal4_app::run(App::new(cli)).map_err(Into::into),
            Ok(false) => {
                eprintln!("Metal 4 is unavailable on this Mac; falling back to WGPU.");
            }
            Err(error) => {
                eprintln!("Could not check Metal 4 support ({error:#}); falling back to WGPU.");
            }
        }
    }
    if cli.has("bake-map") {
        let game = default_game();
        let work = default_work();
        let only: Vec<String> = cli
            .get("bake-map")
            .unwrap_or("")
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        let b = mapbake::Baker::new(&game, &work);
        if let Err(e) = b.run(&only) {
            mapbake::log(std::path::Path::new(&work), &format!("bake failed: {e:#}"));
            std::process::exit(1);
        }
        return Ok(());
    }
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    if cli.has("bake-model-cache") {
        // 离线批量烘焙 SXMTLIO2 模型缓存：扫描 <work> 下 .glb，预生成 GPU-ready buffer。
        // 用法：sixng-gui --bake-model-cache [--cache-root <dir>] [--bake-log <file>]
        let work = PathBuf::from(default_work());
        let cache_root = cli
            .get("cache-root")
            .map(PathBuf::from)
            .unwrap_or_else(|| work.clone());
        // GUI 子进程用 --bake-log 指向 <work>/model_cache_bake.log，逐行追加进度供界面显示。
        let log_path = cli.get("bake-log").map(PathBuf::from);
        let emit = |line: &str| {
            eprintln!("[bake-model-cache] {line}");
            if let Some(path) = &log_path {
                use std::io::Write as _;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(f, "{line}");
                }
            }
        };
        match render3d_metal4::bake_model_cache_dir_with_progress(
            Path::new(&work),
            &cache_root,
            &emit,
        ) {
            Ok(stats) => {
                emit(&format!(
                    "DONE found={} baked={} skipped={} failed={} verified={}",
                    stats.found, stats.baked, stats.skipped, stats.failed, stats.verified
                ));
            }
            Err(error) => {
                emit(&format!("FAILED: {error:#}"));
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    let size = cli
        .get("size")
        .and_then(|s| s.split_once('x'))
        .and_then(|(w, h)| Some([w.parse::<f32>().ok()?, h.parse::<f32>().ok()?]))
        .unwrap_or([1400.0, 860.0]);
    let startup_settings = load_settings();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(size)
            .with_title("SixNG Extractor")
            .with_icon(app_icon()),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: wgpu_options(
            cli.has("no-vsync"),
            cli.get("gpu").map(|s| s.to_string()),
            cli.get("backend"),
            Some(startup_settings.gpu_backend.as_str()),
        ),
        ..Default::default()
    };
    GPU_LOST_DIALOG.store(!cli.has("exit"), std::sync::atomic::Ordering::Relaxed);
    exit_on_panic_after_gpu_loss();
    eframe::run_native(
        "SixNG Extractor",
        opts,
        Box::new(move |cc| {
            let mut active_gpu_backend: Option<String> = None;
            if let Some(rs) = cc.wgpu_render_state.as_ref() {
                let info = rs.adapter.get_info();
                eprintln!("[gpu] backend: {:?} ({})", info.backend, info.name);
                active_gpu_backend = Some(format!(
                    "{} ({})",
                    backend_display_name(info.backend),
                    info.name
                ));
                watch_gpu_loss(&rs.device);
            }
            apply_style(&cc.egui_ctx);
            let mut app = App::new(cli, active_gpu_backend);
            // compiling the 3D shaders takes seconds: do it before it is needed
            if let Some(rs) = cc.wgpu_render_state.as_ref() {
                app.model.warm = Some(render3d::warm_up(rs, render3d::Renderer3D::new_viewer));
                app.library.thumbs.warm = Some(render3d::warm_up(rs, render3d::Renderer3D::new));
            }
            Ok(Box::new(app))
        }),
    )?;
    Ok(())
}

/// Roomier, rounded controls with one accent colour, for dark and light.
fn apply_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 24.0;
        let accent = egui::Color32::from_rgb(56, 110, 190);
        let v = &mut s.visuals;
        v.selection.bg_fill = accent;
        v.selection.stroke.color = egui::Color32::WHITE;
        v.slider_trailing_fill = true;
        v.menu_corner_radius = 8.into();
        v.window_corner_radius = 10.into();
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            // small, or the checkboxes look like radio buttons
            w.corner_radius = 3.into();
        }
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, accent);
    });
}

/// Set once the GPU device is lost (a driver reset, or out of memory).
static GPU_LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// When the device is lost, wgpu destroys every buffer and texture, and the
/// next call on one fails validation (such as unmapping a frame-timer
/// read-back buffer) far from the cause; the default error handler then
/// panics. Say why the device was lost, and after that log the errors it
/// causes instead of panicking, so the window can ask for a restart.
fn watch_gpu_loss(device: &eframe::egui_wgpu::wgpu::Device) {
    device.set_device_lost_callback(|reason, msg| {
        eprintln!("[gpu] device lost ({reason:?}): {msg}");
        GPU_LOST.store(true, std::sync::atomic::Ordering::Release);
    });
    device.on_uncaptured_error(Arc::new(gpu_error));
}

/// Whether the GPU device has been lost.
pub(crate) fn gpu_lost() -> bool {
    GPU_LOST.load(std::sync::atomic::Ordering::Acquire)
}

/// The exit code after a device loss (a panic exits with 101).
const GPU_LOST_EXIT: i32 = 3;

/// Show the restart message box after a device loss (off with `--exit`, for
/// unattended runs).
static GPU_LOST_DIALOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// After a device loss nothing can draw any more: egui-wgpu's next frame
/// panics when its staging buffers cannot be made, and eframe gives the app
/// no way to skip that paint. So say so in a native message box, which needs
/// no GPU, and exit with [`GPU_LOST_EXIT`] before another frame is painted.
/// The first caller shows the box; any other thread that gets here waits.
fn exit_after_gpu_loss() -> ! {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let msg = "The GPU device was lost (a driver reset, or out of GPU memory), so the viewer cannot draw any more. Restart the viewer.";
        eprintln!("[gpu] {msg} Exiting with code {GPU_LOST_EXIT}.");
        if GPU_LOST_DIALOG.load(std::sync::atomic::Ordering::Relaxed) {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("SixNG Extractor")
                .set_description(msg)
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
        }
        std::process::exit(GPU_LOST_EXIT);
    });
    loop {
        std::thread::park();
    }
}

/// A panic once the device is lost (in egui-wgpu, or on a thread that still
/// uploads to the device) is the loss and not a bug: exit as
/// [`exit_after_gpu_loss`] does instead of with the panic's code.
fn exit_on_panic_after_gpu_loss() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if gpu_lost() {
            eprintln!("[gpu] after the device loss: {info}");
            exit_after_gpu_loss();
        }
        default(info);
    }));
}

/// `SIXNG_TEST_GPU_LOSS=<frames>`: destroy the device after that many frames,
/// to test the device-loss path without a driver fault.
fn test_gpu_loss(rs: Option<&eframe::egui_wgpu::RenderState>) {
    static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (Some(rs), Some(n)) = (rs, std::env::var("SIXNG_TEST_GPU_LOSS").ok().and_then(|v| v.parse::<u64>().ok())) else {
        return;
    };
    if FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 == n {
        eprintln!("[gpu] SIXNG_TEST_GPU_LOSS: destroying the device");
        // a driver fault marks the device invalid and calls the lost callback
        // in one step; destroy() calls it only once the queue has drained
        // (from a later poll), so set the flag first, as the callback would,
        // and wait for the callback to log the reason
        GPU_LOST.store(true, std::sync::atomic::Ordering::Release);
        rs.device.destroy();
        let _ = rs.device.poll(eframe::egui_wgpu::wgpu::PollType::wait_indefinitely());
    }
}

/// The uncaptured-error handler: as wgpu's default (a panic) while the
/// device works, the first error logged and the rest dropped once it is lost.
fn gpu_error(e: eframe::egui_wgpu::wgpu::Error) {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !GPU_LOST.load(std::sync::atomic::Ordering::Acquire) {
        panic!("wgpu error: {e}
");
    }
    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("[gpu] after the device loss: {e} (further errors not shown)");
    }
}

/// Normalize a saved or CLI graphics backend string into its canonical token:
/// `""` (Auto), `"dx12"`, `"vulkan"`, `"metal"`, or `"gl"`.
pub(crate) fn normalize_gpu_backend(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" | "default" => String::new(),
        "dx12" | "d3d12" | "directx12" | "directx 12" => "dx12".to_string(),
        "vulkan" | "vk" => "vulkan".to_string(),
        "metal" | "mtl" => "metal".to_string(),
        "gl" | "opengl" | "gles" => "gl".to_string(),
        _ => String::new(),
    }
}

/// Human-readable label for a canonical `gpu_backend` setting value.
pub(crate) fn gpu_backend_label(code: &str) -> &'static str {
    match normalize_gpu_backend(code).as_str() {
        "dx12" => "DirectX 12",
        "vulkan" => "Vulkan",
        "metal" => "Metal",
        "gl" => "OpenGL",
        _ => {
            if cfg!(target_os = "windows") {
                "Auto (DirectX 12)"
            } else if cfg!(target_os = "macos") {
                "Auto (Metal)"
            } else {
                "Auto"
            }
        }
    }
}

/// Platform-appropriate `(canonical_value, label)` options for Settings → Graphics Backend.
pub(crate) fn gpu_backend_choices() -> &'static [(&'static str, &'static str)] {
    #[cfg(target_os = "windows")]
    {
        &[
            ("", "Auto (DirectX 12)"),
            ("dx12", "DirectX 12"),
            ("vulkan", "Vulkan"),
            ("gl", "OpenGL"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[("", "Auto (Metal)"), ("metal", "Metal")]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[("", "Auto"), ("vulkan", "Vulkan"), ("gl", "OpenGL")]
    }
}

fn backend_display_name(b: eframe::egui_wgpu::wgpu::Backend) -> &'static str {
    use eframe::egui_wgpu::wgpu::Backend;
    match b {
        Backend::Dx12 => "DirectX 12",
        Backend::Vulkan => "Vulkan",
        Backend::Metal => "Metal",
        Backend::Gl => "OpenGL",
        Backend::BrowserWebGpu => "WebGPU",
        Backend::Noop => "Noop",
    }
}

fn parse_gpu_backend_flag(raw: &str) -> Option<eframe::egui_wgpu::wgpu::Backends> {
    use eframe::egui_wgpu::wgpu::Backends;
    match normalize_gpu_backend(raw).as_str() {
        "dx12" => Some(Backends::DX12),
        "vulkan" => Some(Backends::VULKAN),
        "metal" => Some(Backends::METAL),
        "gl" => Some(Backends::GL),
        _ => None,
    }
}

/// Resolve the `wgpu::Backends` mask with explicit precedence:
/// `WGPU_BACKEND` env > `--backend` CLI flag > `AppSettings::gpu_backend` > platform default.
///
/// On Windows, `Auto` selects `Backends::DX12` when a hardware DX12 adapter is
/// available (avoiding `vulkan-1.dll`, vendor Vulkan ICDs, and global implicit
/// Vulkan layers on startup) and falls back to `PRIMARY | GL` only if none exists.
fn resolve_wgpu_backends(
    env_backend: Option<&str>,
    cli_backend: Option<&str>,
    settings_backend: Option<&str>,
    is_windows: bool,
    has_dx12_hw: bool,
) -> eframe::egui_wgpu::wgpu::Backends {
    use eframe::egui_wgpu::wgpu::Backends;
    let default_backends = if is_windows && has_dx12_hw {
        Backends::DX12
    } else {
        Backends::PRIMARY | Backends::GL
    };
    if let Some(env) = env_backend.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = Backends::from_comma_list(env);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    if let Some(cli) = cli_backend.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(b) = parse_gpu_backend_flag(cli) {
            return b;
        }
        if matches!(cli.to_ascii_lowercase().as_str(), "auto" | "default") {
            return default_backends;
        }
    }
    if let Some(saved) = settings_backend.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(b) = parse_gpu_backend_flag(saved) {
            return b;
        }
    }
    default_backends
}

/// Probe for at least one non-CPU DirectX 12 adapter on Windows without loading
/// `vulkan-1.dll` or any Vulkan ICD/layers.
#[cfg(target_os = "windows")]
fn has_hardware_dx12_adapter() -> bool {
    use eframe::egui_wgpu::wgpu;
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let inst = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        flags: wgpu::InstanceFlags::empty(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let mut fut = std::pin::pin!(inst.enumerate_adapters(wgpu::Backends::DX12));
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(adapters) => adapters
            .iter()
            .any(|a| a.get_info().device_type != wgpu::DeviceType::Cpu),
        Poll::Pending => true,
    }
}

#[cfg(not(target_os = "windows"))]
fn has_hardware_dx12_adapter() -> bool {
    false
}

/// Decide whether to enable `wgpu::Features::EXPERIMENTAL_RAY_QUERY` on `adapter`.
///
/// On Windows AMD Vulkan (`vendor == 0x1002`), require explicit opt-in via
/// `SIXNG_RT_SHADOWS=1` so Vulkan users on AMD RDNA drivers fall back safely to
/// CSM shadows instead of hitting experimental `VK_KHR_ray_query` driver crashes.
fn allow_experimental_ray_query(
    is_windows: bool,
    backend: eframe::egui_wgpu::wgpu::Backend,
    vendor_id: u32,
    rt_env: Option<&str>,
) -> bool {
    use eframe::egui_wgpu::wgpu::Backend;
    const AMD_VENDOR_ID: u32 = 0x1002;
    let env_trimmed = rt_env.map(str::trim);
    if env_trimmed.is_some_and(|v| {
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    }) {
        return false;
    }
    if is_windows && backend == Backend::Vulkan && vendor_id == AMD_VENDOR_ID {
        return env_trimmed.is_some_and(|v| {
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        });
    }
    true
}

/// Default wgpu setup plus BC texture compression where the adapter has it
/// (the 3D map stores its textures block-compressed).
/// `gpu`: use the adapter whose name contains this text (`--gpu radeon`, to
/// keep the viewer off the card something else is using); the first adapter
/// that matches is taken, and the default choice when none does.
fn wgpu_options(
    no_vsync: bool,
    gpu: Option<String>,
    cli_backend: Option<&str>,
    settings_backend: Option<&str>,
) -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{wgpu, WgpuConfiguration, WgpuSetup};
    let mut o = WgpuConfiguration::default();
    if no_vsync {
        o.surface.present_mode = wgpu::PresentMode::AutoNoVsync;
    }
    if let WgpuSetup::CreateNew(c) = &mut o.wgpu_setup {
        let env_backend = std::env::var("WGPU_BACKEND").ok();
        let needs_dx12_probe = cfg!(target_os = "windows")
            && env_backend
                .as_deref()
                .map(|s| wgpu::Backends::from_comma_list(s.trim()).is_empty())
                .unwrap_or(true)
            && cli_backend.and_then(parse_gpu_backend_flag).is_none()
            && (cli_backend
                .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "auto" | "default"))
                .unwrap_or(false)
                || settings_backend.and_then(parse_gpu_backend_flag).is_none());
        let has_dx12_hw = needs_dx12_probe && has_hardware_dx12_adapter();
        c.instance_descriptor.backends = resolve_wgpu_backends(
            env_backend.as_deref(),
            cli_backend,
            settings_backend,
            cfg!(target_os = "windows"),
            has_dx12_hw,
        );
        // Direct3D 12's default compiler (FXC) is very slow on the 3D shaders;
        // use DXC when dxcompiler.dll lies next to the program
        let dxc = std::env::current_exe().ok().map(|p| p.with_file_name("dxcompiler.dll")).filter(|p| p.is_file());
        if let Some(p) = &dxc {
            c.instance_descriptor.backend_options.dx12.shader_compiler =
                wgpu::Dx12Compiler::DynamicDxc { dxc_path: p.display().to_string() };
        }
        let dxc = dxc.is_some();
        let base = c.device_descriptor.clone();
        c.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut d = base(adapter);
            d.required_features |= adapter.features()
                & (wgpu::Features::TEXTURE_COMPRESSION_BC
                    | wgpu::Features::DEPTH32FLOAT_STENCIL8
                    // ped glass's blend (render3d's glass pipeline)
                    | wgpu::Features::DUAL_SOURCE_BLENDING
                    | crate::gpu_time::features());
            // the 3D map's material table (gpu_draw.rs): all of its features or none
            if adapter.features().contains(crate::gpu_draw::features()) {
                d.required_features |= crate::gpu_draw::features();
                d.required_limits.max_binding_array_elements_per_shader_stage = d
                    .required_limits
                    .max_binding_array_elements_per_shader_stage
                    .max(adapter.limits().max_binding_array_elements_per_shader_stage.min(crate::gpu_draw::ARRAYS));
            }
            // optional hardware ray-traced sun shadows (gpu_rt.rs): requested only
            // when the adapter advertises EXPERIMENTAL_RAY_QUERY (Vulkan/Metal/DX12-DXC)
            // and is allowed by the platform/driver guard; non-RT adapters fall back
            // to 4-cascade CSM automatically.
            let info = adapter.get_info();
            let rt_env = std::env::var("SIXNG_RT_SHADOWS").ok();
            let rt_allowed = allow_experimental_ray_query(
                cfg!(target_os = "windows"),
                info.backend,
                info.vendor,
                rt_env.as_deref(),
            );
            // naga's HLSL writer panics on the ray query shaders
            let rt_allowed = rt_allowed && !(dxc && info.backend == wgpu::Backend::Dx12);
            if rt_allowed && adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
                let al = adapter.limits();
                d.required_features |= wgpu::Features::EXPERIMENTAL_RAY_QUERY;
                // SAFETY: EXPERIMENTAL_RAY_QUERY is guarded by adapter.features() above
                // and used only by opt-in Map 3D shadow ray queries with CSM fallback.
                d.experimental_features = unsafe { wgpu::ExperimentalFeatures::enabled() };
                d.required_limits.max_blas_primitive_count = d
                    .required_limits
                    .max_blas_primitive_count
                    .max(al.max_blas_primitive_count.min(1 << 22));
                d.required_limits.max_blas_geometry_count = d
                    .required_limits
                    .max_blas_geometry_count
                    .max(al.max_blas_geometry_count.min(1 << 16));
                d.required_limits.max_tlas_instance_count = d
                    .required_limits
                    .max_tlas_instance_count
                    .max(al.max_tlas_instance_count.min(crate::gpu_rt::MAX_TLAS_INSTANCES));
                d.required_limits.max_acceleration_structures_per_shader_stage = d
                    .required_limits
                    .max_acceleration_structures_per_shader_stage
                    .max(al.max_acceleration_structures_per_shader_stage.min(4));
            }
            // the mesh shaders read more than wgpu's default 16 textures per stage (sky, shadow cascades, hair
            // lighting tables, materials); ask for what the adapter has, up to 32
            d.required_limits.max_sampled_textures_per_shader_stage =
                d.required_limits.max_sampled_textures_per_shader_stage.max(adapter.limits().max_sampled_textures_per_shader_stage.min(32));
            // the atmosphere and scene shaders use storage buffers in compute and
            // (on adapters that support it) fragment stages; request what the
            // adapter offers so we don't trip wgpu validation on downlevel devices
            d.required_limits.max_storage_buffers_per_shader_stage = d
                .required_limits
                .max_storage_buffers_per_shader_stage
                .max(adapter.limits().max_storage_buffers_per_shader_stage.min(8));
            // smaller device-memory blocks: the 3D map frees and allocates
            // many buffers and textures of mixed sizes while it streams
            d.memory_hints = wgpu::MemoryHints::MemoryUsage;
            d
        });
        if let Some(want) = gpu {
            let want = want.to_lowercase();
            c.native_adapter_selector = Some(std::sync::Arc::new(move |adapters, _surface| {
                for a in adapters {
                    eprintln!("gpu: {} ({:?})", a.get_info().name, a.get_info().backend);
                }
                let pick = adapters.iter().find(|a| a.get_info().name.to_lowercase().contains(&want)).or_else(|| adapters.first());
                match pick {
                    Some(a) => {
                        eprintln!("gpu: using {}", a.get_info().name);
                        Ok(a.clone())
                    }
                    None => Err("no graphics adapter".to_string()),
                }
            }));
        }
    }
    o
}

/// Window / taskbar icon (the exe icon itself is embedded by build.rs).
fn app_icon() -> egui::IconData {
    let png = include_bytes!("../../../assets/logo/sixng_icon_256.png");
    match image::load_from_memory(png) {
        Ok(img) => {
            let img = img.to_rgba8();
            let (w, h) = img.dimensions();
            egui::IconData {
                rgba: img.into_raw(),
                width: w,
                height: h,
            }
        }
        Err(_) => egui::IconData::default(),
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Library,
    Jobs,
    Status,
    Settings,
    Browser,
    Model,
    Map2D,
    Map3D,
    Textures,
    Audio,
    Scenes,
}

#[derive(Default)]
struct Task {
    label: String,
    done: u64,
    total: u64,
    running: bool,
    message: Option<String>,
}

enum Preview {
    None,
    Text(String),
    Json(String),
    Textures {
        list: Vec<sixng_core::texture::TexInfo>,
        res: Arc<Resource>,
        json: String,
    },
}

struct App {
    game: String,
    work: String,
    out: String,
    archives: Vec<ArchiveInfo>,
    sel_archive: Option<usize>,
    index: Option<Arc<ArchiveIndex>>,
    filter_text: String,
    filter_kind: String,
    filter_rtype: String,
    filtered: Vec<usize>,
    filter_dirty: bool,
    selected: BTreeSet<usize>,
    focus: Option<usize>,
    preview: Preview,
    tex_sel: usize,
    tex_handle: Option<(String, egui::TextureHandle)>,
    tex_pending: Arc<Mutex<Option<(String, Result<(u32, u32, Vec<u8>), String>)>>>,
    task: Arc<Mutex<Task>>,
    loaded_index: Arc<Mutex<Option<ArchiveIndex>>>,
    tex_png: bool,
    tex_dds: bool,
    bake_res: u32,
    bake_detail: bool,
    /// Optional folder of upscaled/edited `<hash>.png` source maps (`--tex-override`).
    tex_override: String,
    /// Body shape for ped clothing exports (`gcweightbelly=0.5,...`).
    body_shape: String,
    /// Face variant for ped head exports.
    head_skin: usize,
    /// Selected LOD for Archives tab exports (`None` = All LODs, `Some(n)` = LOD `n`).
    extract_lod: Option<usize>,
    /// Also write Wavefront `.obj` + `.mtl` during Archives tab exports.
    extract_obj: bool,
    tab: Tab,
    model: model_view::ModelView,
    cli: Cli,
    cli_started: bool,
    map2d: map2d::Map2D,
    map3d: map3d::Map3D,
    textures: texture_view::TextureView,
    /// Job id of a `texture-users` job (the Textures tab reloads its index when it ends).
    texture_users_job: Option<u32>,
    audio: audio_view::AudioView,
    scenes: scenes_view::ScenesView,
    shot: Option<(PathBuf, u32, bool)>,
    map3d_start: Option<[f32; 3]>,
    bake: bakejob::BakeJob,
    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
    model_bake: modelbakejob::ModelBakeJob,
    settings_msg: String,
    library: library::Library,
    jobs: jobs::Jobs,
    setup: pages::Setup,
    status: pages::Status,
    palette: pages::Palette,
    thumb_budget_mb: u64,
    setup_done: bool,
    update_mode: updater::UpdateMode,
    updates_prompted: bool,
    updater: updater::Updater,
    update_startup_checked: bool,
    update_banner_dismissed: Option<String>,
    update_confirm_restart: Option<PathBuf>,
    update_apply_err: Option<String>,
    update_self_replace_status: Result<(), String>,
    gpu_backend: String,
    gpu_backend_initial: String,
    active_gpu_backend: Option<String>,
}

impl App {
    fn new(cli: Cli, active_gpu_backend: Option<String>) -> Self {
        let game = default_game();
        let work = default_work();
        let _ = std::fs::create_dir_all(&work);
        // shader / parameter / meta field names (<work>/names/names.json)
        sixng_core::names::set_work_dir(Path::new(&work));
        if !sixng_core::names::dict_path(Path::new(&work)).exists()
            && Path::new(game.trim()).is_dir()
        {
            // built once in the background (needs the common.rpf index; ~2 s)
            let (g, w) = (game.trim().to_string(), work.clone());
            std::thread::spawn(move || {
                let w = Path::new(&w);
                let r = sixng_core::names::build(Path::new(&g), &w.join("index"), w);
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(w.join("gui.log"))
                    .and_then(|mut f| {
                        use std::io::Write;
                        writeln!(
                            f,
                            "[names] {}",
                            match r {
                                Ok(v) => v.to_string(),
                                Err(e) => format!("not built: {e:#}"),
                            }
                        )
                    });
            });
        }
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::path::Path::new(&work).join("gui.log"))
            .and_then(|mut f| {
                use std::io::Write;
                writeln!(
                    f,
                    "[start] work = {work} (SIXNG_WORK {}, settings {:?}, file {:?}: {})",
                    std::env::var("SIXNG_WORK").is_ok(),
                    load_settings().work,
                    settings_path(),
                    settings_path()
                        .map(|p| match std::fs::read(&p) {
                            Ok(b) => match serde_json::from_slice::<AppSettings>(&b) {
                                Ok(_) => "ok".to_string(),
                                Err(e) => format!("parse error {e}"),
                            },
                            Err(e) => format!("read error {e}"),
                        })
                        .unwrap_or_default()
                )
            });
        let st = load_settings();
        let thumb_budget_mb = st.thumb_budget_mb.unwrap_or(512);
        let bake_res = sixng_core::export::normalize_bake_res(st.export_bake_res);
        let bake_detail = st.export_bake_detail;
        let gpu_backend = normalize_gpu_backend(&st.gpu_backend);
        let gpu_backend_initial = gpu_backend.clone();
        let tex_override = st
            .tex_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_default();
        let out = st
            .out
            .clone()
            .filter(|s| {
                let s = s.trim();
                if s.is_empty() {
                    return false;
                }
                let p = Path::new(s);
                p.is_dir() || p.parent().is_some_and(|parent| parent.is_dir())
            })
            .unwrap_or_else(|| Path::new(&work).join("out").display().to_string());
        // the wizard opens on first start or when the game folder is gone (not for automation runs)
        let need_game = game.trim().is_empty() || !Path::new(game.trim()).is_dir();
        let setup = pages::Setup {
            open: need_game
                || (!st.setup_done && cli.args.is_empty())
                || cli.get("tab") == Some("setup"),
            ..Default::default()
        };
        let mut a = App {
            library: library::Library::new(&game, &work, thumb_budget_mb),
            jobs: jobs::Jobs::new(&game, &work),
            setup,
            status: pages::Status::default(),
            palette: pages::Palette::default(),
            thumb_budget_mb,
            setup_done: st.setup_done,
            update_mode: st.update_mode,
            updates_prompted: st.updates_prompted,
            updater: updater::Updater::new(),
            update_startup_checked: false,
            update_banner_dismissed: None,
            update_confirm_restart: None,
            update_apply_err: None,
            update_self_replace_status: updater::can_self_replace_current()
                .map_err(|e| format!("{e:#}")),
            gpu_backend,
            gpu_backend_initial,
            active_gpu_backend,
            model: model_view::ModelView::new(&game, &work),
            map2d: map2d::Map2D::new(&game, &work),
            map3d: map3d::Map3D::new(&game, &work),
            textures: texture_view::TextureView::new(&game, &work),
            texture_users_job: None,
            audio: audio_view::AudioView::new(&game, &work),
            scenes: scenes_view::ScenesView::new(&game, &work),
            shot: None,
            map3d_start: None,
            bake: bakejob::BakeJob::default(),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            model_bake: modelbakejob::ModelBakeJob::default(),
            settings_msg: String::new(),
            tab: Tab::Library,
            cli,
            cli_started: false,
            game,
            work,
            out,
            archives: vec![],
            sel_archive: None,
            index: None,
            filter_text: String::new(),
            filter_kind: String::new(),
            filter_rtype: String::new(),
            filtered: vec![],
            filter_dirty: true,
            selected: BTreeSet::new(),
            focus: None,
            preview: Preview::None,
            tex_sel: 0,
            tex_handle: None,
            tex_pending: Arc::new(Mutex::new(None)),
            task: Arc::new(Mutex::new(Task::default())),
            loaded_index: Arc::new(Mutex::new(None)),
            tex_png: true,
            tex_dds: false,
            bake_res,
            bake_detail,
            tex_override,
            body_shape: String::new(),
            head_skin: 0,
            extract_lod: None,
            extract_obj: false,
        };
        a.model.export_bake_res = a.bake_res;
        a.model.export_bake_detail = a.bake_detail;
        a.model.export_tex_override = a.tex_override.clone();
        a.map3d.load_settings();
        a.refresh();
        a
    }

    /// Bar above the map tabs: bake / re-bake the map, progress, result.
    fn bake_bar(&mut self, ui: &mut egui::Ui) {
        let baked = Path::new(&self.work).join("map").join("meta.json").exists();
        let (req, opt) = bakejob::BakeJob::missing_inputs(&self.work);
        let ctx = ui.ctx().clone();
        egui::Panel::top("bake_bar").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.bake.running() {
                    ui.spinner();
                    ui.label(format!("Baking map ({}:{:02}) · {}", self.bake.elapsed() / 60, self.bake.elapsed() % 60, self.bake.last_line));
                    if ui.button("Cancel").clicked() {
                        self.bake.cancel();
                    }
                    ctx.request_repaint_after(std::time::Duration::from_millis(500));
                    return;
                }
                let label = if baked { "🔄 Re-bake map" } else { "🍞 Bake map" };
                let can = req.is_empty();
                let hover = if can {
                    format!(
                        "Build the map files in {}/map from the exported world data (about 2 minutes, a few GB of RAM). Runs in a separate process; the map tabs reload when it is done.{}",
                        self.work,
                        if opt.is_empty() { String::new() } else { format!("

Optional layers not exported yet (the map works without them): {}.", opt.join(", ")) }
                    )
                } else {
                    format!("Export the world data first: Status page → Export world data, or Archives → World data → {}.", req.join(", "))
                };
                if ui.add_enabled(can, egui::Button::new(label)).on_hover_text(&hover).on_disabled_hover_text(&hover).clicked() {
                    if let Err(e) = self.bake.start(&self.game, &self.work) {
                        self.bake.result = Some(e);
                    }
                }
                if !can {
                    ui.colored_label(egui::Color32::from_rgb(230, 180, 80), format!("Needs world data first: Status page → Export world data, or Archives → World data → {}", req.join(", ")));
                } else if !baked {
                    ui.label("No baked map yet.");
                } else if !opt.is_empty() {
                    ui.weak(format!("missing optional layers: {}", opt.join(", "))).on_hover_text("Export them from Archives → World data (or Jobs), then re-bake to add them.");
                }
                if let Some(r) = &self.bake.result {
                    ui.separator();
                    ui.label(r);
                }
            });
        });
    }

    fn ws(&self) -> Workspace {
        Workspace::new(&self.game, &self.work)
    }

    fn refresh(&mut self) {
        self.archives = self.ws().archives();
    }

    fn busy(&self) -> bool {
        self.task.lock().unwrap().running
    }

    fn start_task<F>(&self, label: &str, ctx: &egui::Context, f: F)
    where
        F: FnOnce(Progress) -> Result<String, String> + Send + 'static,
    {
        {
            let mut t = self.task.lock().unwrap();
            *t = Task {
                label: label.into(),
                running: true,
                ..Default::default()
            };
        }
        let task = self.task.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let t2 = task.clone();
            let c2 = ctx.clone();
            let pr: Progress = Arc::new(move |stage, d, tot| {
                let mut t = t2.lock().unwrap();
                t.done = d;
                t.total = tot;
                t.message = Some(stage.to_string());
                c2.request_repaint();
            });
            let r = f(pr);
            let mut t = task.lock().unwrap();
            t.running = false;
            t.message = Some(match r {
                Ok(m) => m,
                Err(e) => format!("error: {e}"),
            });
            ctx.request_repaint();
        });
    }

    fn open_archive(&mut self, i: usize, ctx: &egui::Context) {
        self.sel_archive = Some(i);
        self.index = None;
        self.selected.clear();
        self.focus = None;
        self.preview = Preview::None;
        let a = self.archives[i].clone();
        let ws = self.ws();
        let slot = self.loaded_index.clone();
        if ws.is_indexed(&a) {
            self.start_task(&format!("Loading index {}", a.id), ctx, move |_| {
                let ix = ws.load_index(&a).map_err(|e| e.to_string())?;
                let n = ix.entries.len();
                *slot.lock().unwrap() = Some(ix);
                Ok(format!("{} entries", n))
            });
        }
    }

    fn index_archive(&mut self, i: usize, ctx: &egui::Context) {
        let a = self.archives[i].clone();
        let ws = self.ws();
        let slot = self.loaded_index.clone();
        self.sel_archive = Some(i);
        self.start_task(&format!("Indexing {}", a.id), ctx, move |pr| {
            let ix = ws
                .ensure_index(&a, false, true, pr)
                .map_err(|e| e.to_string())?;
            let msg = format!(
                "{}: {} entries, {:.1}% coverage",
                a.id,
                ix.entries.len(),
                ix.stats.coverage * 100.0
            );
            *slot.lock().unwrap() = Some(ix);
            Ok(msg)
        });
    }

    fn apply_filter(&mut self) {
        self.filtered.clear();
        let Some(ix) = &self.index else { return };
        let re = regex::RegexBuilder::new(&self.filter_text)
            .case_insensitive(true)
            .build()
            .ok();
        for (i, e) in ix.entries.iter().enumerate() {
            if !self.filter_kind.is_empty() && e.kind.name() != self.filter_kind {
                continue;
            }
            if !self.filter_rtype.is_empty()
                && e.rtype.as_deref() != Some(self.filter_rtype.as_str())
            {
                continue;
            }
            if !self.filter_text.is_empty() {
                let hay = format!("{} {}", e.name.as_deref().unwrap_or(""), e.id);
                let ok = match &re {
                    Some(r) => r.is_match(&hay),
                    None => hay
                        .to_lowercase()
                        .contains(&self.filter_text.to_lowercase()),
                };
                if !ok {
                    continue;
                }
            }
            self.filtered.push(i);
        }
        self.filter_dirty = false;
    }

    fn focus_entry(&mut self, i: usize) {
        self.focus = Some(i);
        self.tex_sel = 0;
        self.tex_handle = None;
        let (Some(ix), Some(ai)) = (&self.index, self.sel_archive) else {
            return;
        };
        let a = &self.archives[ai];
        let e = &ix.entries[i];
        self.preview = match (e.kind, e.rtype.as_deref()) {
            (Kind::RageObj | Kind::Resource, Some("txd")) => match Resource::load(&a.path, e) {
                Ok(r) => {
                    let list = sixng_core::texture::find_textures(&r);
                    let json = serde_json::to_string_pretty(&list).unwrap_or_default();
                    Preview::Textures {
                        list,
                        res: Arc::new(r),
                        json,
                    }
                }
                Err(err) => Preview::Text(format!("error: {err}")),
            },
            (Kind::RageObj | Kind::Resource, _) => match Resource::load(&a.path, e) {
                Ok(r) => {
                    let info = sixng_core::drawable::describe(&r);
                    if !info.embedded_textures.is_empty() {
                        let list = info.embedded_textures.clone();
                        let json = serde_json::to_string_pretty(&info).unwrap_or_default();
                        Preview::Textures {
                            list,
                            res: Arc::new(r),
                            json,
                        }
                    } else {
                        Preview::Json(serde_json::to_string_pretty(&info).unwrap_or_default())
                    }
                }
                Err(err) => Preview::Text(format!("error: {err}")),
            },
            (Kind::Rbf, _) => match sixng_core::scan::read_entry(&a.path, e) {
                Ok(d) => match sixng_core::rbf::to_xml(&d) {
                    Ok((xml, _)) => {
                        let mut n = xml.len().min(256 * 1024);
                        while !xml.is_char_boundary(n) {
                            n -= 1;
                        }
                        Preview::Text(if n < xml.len() { format!("{}\n… (cut at 256 KB)", &xml[..n]) } else { xml })
                    }
                    Err(err) => Preview::Text(format!("RBF did not decode: {err}")),
                },
                Err(err) => Preview::Text(format!("error: {err}")),
            },
            _ => match sixng_core::scan::read_entry(&a.path, e) {
                Ok(d) => {
                    let n = d.len().min(256 * 1024);
                    let printable = d[..n.min(4096)]
                        .iter()
                        .filter(|&&c| c >= 0x20 || c == b'\n' || c == b'\r' || c == b'\t')
                        .count();
                    if printable * 10 > n.min(4096) * 9 {
                        Preview::Text(String::from_utf8_lossy(&d[..n]).to_string())
                    } else {
                        let mut s = String::new();
                        for (row, chunk) in d[..n.min(8192)].chunks(16).enumerate() {
                            s += &format!("{:06x}  {}\n", row * 16, sixng_core::rpf9::hex(chunk));
                        }
                        Preview::Text(s)
                    }
                }
                Err(err) => Preview::Text(format!("error: {err}")),
            },
        };
    }

    fn request_texture(&mut self, ctx: &egui::Context) {
        let Preview::Textures { list, res, .. } = &self.preview else {
            return;
        };
        let Some(t) = list.get(self.tex_sel).cloned() else {
            return;
        };
        let res = res.clone();
        let slot = self.tex_pending.clone();
        let key = format!("{}#{}", t.struct_off, t.name);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = (|| -> anyhow::Result<(u32, u32, Vec<u8>)> {
                let (fmt, lin) = sixng_core::texture::mip0_linear(&res, &t, false)?;
                let rgba = sixng_core::texture::to_rgba(fmt, &lin, t.width, t.height)?;
                Ok((t.width, t.height, rgba))
            })();
            *slot.lock().unwrap() = Some((key, r.map_err(|e| e.to_string())));
            ctx.request_repaint();
        });
    }

    fn extract(&mut self, ctx: &egui::Context, all_filtered: bool) {
        let (Some(ix), Some(ai)) = (self.index.clone(), self.sel_archive) else {
            return;
        };
        let a = self.archives[ai].clone();
        let idxs: Vec<usize> = if all_filtered {
            self.filtered.clone()
        } else {
            self.selected.iter().copied().collect()
        };
        let body_shape = match sixng_core::bodyshape::parse_spec(&self.body_shape) {
            Ok(v) => v,
            Err(e) => {
                self.settings_msg = e;
                return;
            }
        };
        let opts = ExportOptions {
            out: PathBuf::from(&self.out),
            png: self.tex_png,
            dds: self.tex_dds,
            raw: false,
            force: false,
            skip_embedded_textures: false,
            lod: match self.extract_lod {
                None => export::LodSelection::Default,
                Some(n) => export::LodSelection::Only(vec![n]),
            },
            obj: self.extract_obj,
            body_shape,
            head_skin: self.head_skin,
            animal_coat: 0,
            paint: None,
            tex_remap: Default::default(), ped_tints: Default::default(), part_skins: Default::default(), part_decorations: Default::default(), skin_tone: 0, part_colours: Default::default(), part_presets: Default::default(), part_flat_colours: Default::default(), part_hidden: Default::default(), part_layers: Default::default(),
        };
        let bake_res = self.bake_res;
        let bake_detail = self.bake_detail;
        let tex_override = model_view::tex_override_cli_arg(&self.tex_override).map(PathBuf::from);
        self.start_task(
            &format!("Extracting {} entries", idxs.len()),
            ctx,
            move |pr| {
                struct ResetExportGlobals;
                impl Drop for ResetExportGlobals {
                    fn drop(&mut self) {
                        export::set_bake_res(0);
                        export::set_bake_detail(true);
                        export::set_tex_override_dir(None);
                    }
                }
                export::set_bake_res(bake_res);
                export::set_bake_detail(bake_detail);
                export::set_tex_override_dir(tex_override);
                let _reset_export = ResetExportGlobals;
                let sel: Vec<&Entry> = idxs.iter().map(|&i| &ix.entries[i]).collect();
                let items = export::export_many_in_index(&a, &ix, &sel, &opts, pr).map_err(|e| e.to_string())?;
                let ok = items.iter().filter(|i| i.status == "ok").count();
                let sk = items.iter().filter(|i| i.status == "skipped").count();
                let er = items.iter().filter(|i| i.status == "error").count();
                Ok(format!(
                    "extracted {ok}, skipped {sk}, errors {er} -> {}",
                    opts.out.display()
                ))
            },
        );
    }
}

impl App {
    fn logic_inner(&mut self, ctx: &egui::Context) {
        self.jobs.poll();
        for (id, ok) in self.jobs.take_finished() {
            if ok && self.texture_users_job == Some(id) {
                self.textures.reload_users();
            }
            if ok {
                self.refresh();
                self.status = pages::Status::default();
            }
        }
        self.setup_tick();
        if self.bake.running() {
            if let Some(ok) = self.bake.poll(&self.work) {
                if ok {
                    self.map2d.reload();
                    self.map3d.reset_data();
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
        if self.model_bake.running() {
            let _ = self.model_bake.poll(&self.work);
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        if self.jobs.active_count() > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        // Opt-in startup update check: strictly disabled unless prompted + opted in,
        // never runs during automated CLI invocations (e.g. --screenshot / --exit).
        if !self.update_startup_checked
            && self.updates_prompted
            && !self.setup.open
            && self.cli.args.is_empty()
        {
            self.update_startup_checked = true;
            match self.update_mode {
                updater::UpdateMode::Off => {}
                updater::UpdateMode::Notify => self.updater.check_now(false, ctx.clone()),
                updater::UpdateMode::AutoDownload => self.updater.check_now(true, ctx.clone()),
            }
        }
        if self.updater.is_busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    pub(crate) fn has_active_work(&self) -> bool {
        let model_baking = {
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            {
                self.model_bake.running()
            }
            #[cfg(not(all(target_os = "macos", feature = "metal4-poc")))]
            {
                false
            }
        };
        self.jobs.active_count() > 0 || self.bake.running() || self.busy() || model_baking
    }

    pub(crate) fn request_restart_update(&mut self, staged_dir: PathBuf, ctx: &egui::Context) {
        if self.has_active_work() {
            self.update_confirm_restart = Some(staged_dir);
        } else {
            self.execute_restart_update(&staged_dir, ctx);
        }
    }

    pub(crate) fn execute_restart_update(&mut self, staged_dir: &Path, ctx: &egui::Context) {
        match self.updater.apply_and_relaunch(staged_dir) {
            Ok(()) => {
                self.update_apply_err = None;
                self.update_confirm_restart = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                self.update_apply_err = Some(format!("{e:#}"));
                self.update_confirm_restart = None;
            }
        }
    }

    fn update_banner_ui(&mut self, ui: &mut egui::Ui) {
        let state = self.updater.state();
        let ctx = ui.ctx().clone();
        match state {
            updater::UpdateState::Available(info) => {
                let key = format!("avail:{}", info.tag);
                if self.update_banner_dismissed.as_deref() == Some(key.as_str()) {
                    return;
                }
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(120, 200, 255),
                            format!(
                                "Update available: {} (current: {})",
                                info.tag,
                                updater::current_version_tag()
                            ),
                        );
                        if self.update_self_replace_status.is_ok() {
                            if ui.button("Download & stage").clicked() {
                                self.updater.download_release(info.clone(), ctx.clone());
                            }
                        } else if ui.button("Open release").clicked() {
                            ctx.open_url(egui::OpenUrl::new_tab(&info.release_url));
                        }
                        if ui.button("Release notes").clicked() {
                            ctx.open_url(egui::OpenUrl::new_tab(&info.release_url));
                        }
                        if ui.button("Dismiss").clicked() {
                            self.update_banner_dismissed = Some(key);
                        }
                    });
                });
            }
            updater::UpdateState::ReadyToRestart {
                version,
                staged_dir,
                release_url,
            } => {
                let key = format!("ready:{version}");
                if self.update_banner_dismissed.as_deref() == Some(key.as_str())
                    && self.update_apply_err.is_none()
                {
                    return;
                }
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(120, 210, 140),
                            format!("Update {version} is verified and ready to install."),
                        );
                        if ui.button("Restart & Update").clicked() {
                            self.request_restart_update(staged_dir.clone(), &ctx);
                        }
                        if ui.button("Release notes").clicked() {
                            ctx.open_url(egui::OpenUrl::new_tab(&release_url));
                        }
                        if ui.button("Later").clicked() {
                            self.update_banner_dismissed = Some(key);
                        }
                        if let Some(err) = &self.update_apply_err {
                            ui.colored_label(
                                egui::Color32::from_rgb(235, 130, 110),
                                format!("Update failed: {err}"),
                            );
                        }
                    });
                });
            }
            _ => {}
        }
    }

    fn update_modals_ui(&mut self, ctx: &egui::Context) {
        // One-time opt-in prompt for existing users upgrading to a version with the updater.
        // Strictly suppressed during setup wizard and automated CLI invocations.
        if !self.updates_prompted && !self.setup.open && self.cli.args.is_empty() {
            egui::Window::new("Check for updates?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(460.0)
                .show(ctx, |ui| {
                    ui.label(
                        "SixNG Extractor stays offline by default. Would you like it to check \
                         GitHub Releases for newer versions on startup?",
                    );
                    ui.add_space(4.0);
                    ui.weak(
                        "Only stable releases from github.com/holdmysocks/SixNG are checked. \
                         All downloads are verified with SHA-256 before extraction. You can \
                         change this anytime in Settings -> Updates.",
                    );
                    ui.add_space(10.0);
                    let mut picked: Option<updater::UpdateMode> = None;
                    if ui
                        .button("Notify me about new updates")
                        .on_hover_text("Check once on startup and show a banner when a release is available.")
                        .clicked()
                    {
                        picked = Some(updater::UpdateMode::Notify);
                    }
                    ui.add_space(4.0);
                    if ui
                        .button("Download & install automatically (restart when ready)")
                        .on_hover_text(
                            "Download and SHA-256 verify updates in the background, then prompt to restart.",
                        )
                        .clicked()
                    {
                        picked = Some(updater::UpdateMode::AutoDownload);
                    }
                    ui.add_space(4.0);
                    if ui
                        .button("No thanks — stay offline")
                        .on_hover_text("Never make automatic network requests.")
                        .clicked()
                    {
                        picked = Some(updater::UpdateMode::Off);
                    }
                    if let Some(mode) = picked {
                        self.update_mode = mode;
                        self.updates_prompted = true;
                        self.update_startup_checked = true;
                        let st = self.settings();
                        let _ = save_settings(&st);
                        match mode {
                            updater::UpdateMode::Off => {}
                            updater::UpdateMode::Notify => {
                                self.updater.check_now(false, ctx.clone());
                            }
                            updater::UpdateMode::AutoDownload => {
                                self.updater.check_now(true, ctx.clone());
                            }
                        }
                    }
                });
        }

        // Confirmation modal when the user clicks "Restart & Update" while background jobs run.
        if let Some(staged_dir) = self.update_confirm_restart.clone() {
            egui::Window::new("Background tasks are still running")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(
                        "Active background jobs or a map bake are currently running. \
                         Restarting now will interrupt them.",
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Restart & Update anyway").clicked() {
                            self.execute_restart_update(&staged_dir, ctx);
                        }
                        if ui.button("Wait until done").clicked() {
                            self.update_confirm_restart = None;
                        }
                    });
                });
        }
    }

    fn ui_inner(
        &mut self,
        ui: &mut egui::Ui,
        render_state: Option<&eframe::egui_wgpu::RenderState>,
        #[cfg(all(target_os = "macos", feature = "metal4-poc"))] mut metal4_renderer: Option<
            &mut render3d_metal4::Renderer3D4,
        >,
    ) {
        let ctx = ui.ctx().clone();
        if self.setup.open {
            if !self.cli_started && self.cli.get("tab") == Some("setup") {
                self.cli_started = true;
                if let Some(p) = self.cli.get("screenshot") {
                    self.shot = Some((PathBuf::from(p), 0, self.cli.has("exit")));
                }
            }
            self.setup_ui(ui);
            self.window_shot(&ctx);
            return;
        }
        if !self.cli_started {
            self.cli_started = true;
            self.apply_cli(&ctx);
        }
        // Drag-and-drop: dropping a .glb file (or an exported model folder / model.json)
        // anywhere on the window opens it directly in the Model viewer.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect()
        });
        if let Some(path) = dropped_glb_path(&dropped) {
            self.tab = Tab::Model;
            self.model.open(&path.display().to_string(), 0, &ctx);
        }
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_glb_overlay"),
            ));
            painter.rect_filled(screen, 0.0, egui::Color32::from_black_alpha(150));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                "Drop a .glb file or exported model folder to open in Model Viewer",
                egui::TextStyle::Heading.resolve(&ctx.global_style()),
                egui::Color32::WHITE,
            );
        }
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Library, "🏠 Library");
                ui.selectable_value(&mut self.tab, Tab::Model, "🧊 Model viewer");
                ui.selectable_value(&mut self.tab, Tab::Map2D, "🗺 Map 2D");
                ui.selectable_value(&mut self.tab, Tab::Map3D, "🌆 Map 3D");
                ui.selectable_value(&mut self.tab, Tab::Textures, "🖼 Textures");
                ui.selectable_value(&mut self.tab, Tab::Audio, "🔊 Audio");
                ui.selectable_value(&mut self.tab, Tab::Scenes, "🎬 Scenes");
                ui.separator();
                let n = self.jobs.active_count();
                let jl = if n > 0 {
                    format!("⚙ Jobs ({n})")
                } else {
                    "⚙ Jobs".to_string()
                };
                ui.selectable_value(&mut self.tab, Tab::Jobs, jl);
                ui.selectable_value(&mut self.tab, Tab::Status, "📊 Status");
                ui.selectable_value(&mut self.tab, Tab::Settings, "🔧 Settings");
                ui.selectable_value(&mut self.tab, Tab::Browser, "📦 Archives")
                    .on_hover_text("Advanced: browse raw archive entries");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                    if let Some(renderer) = metal4_renderer.as_deref_mut() {
                        let mut msaa = renderer.msaa_level();
                        egui::ComboBox::from_id_salt("metal4-msaa")
                            .selected_text(format!(
                                "MSAA {} ({})",
                                msaa,
                                if msaa > 0 && renderer.msaa_sample_count() == 1 {
                                    "1x fallback".to_string()
                                } else if renderer.msaa_sample_count() == 1 {
                                    "Off".to_string()
                                } else {
                                    format!("{}x", renderer.msaa_sample_count())
                                }
                            ))
                            .show_ui(ui, |ui| {
                                for (level, label) in [
                                    (0, "Off"),
                                    (1, "2x"),
                                    (2, "4x"),
                                    (3, "8x"),
                                    (4, "16x"),
                                ] {
                                    ui.selectable_value(&mut msaa, level, label);
                                }
                            });
                        if msaa != renderer.msaa_level() {
                            if let Err(error) = renderer.set_msaa_level(msaa) {
                                eprintln!("[metal4-msaa] failed to apply level {msaa}: {error:#}");
                            }
                        }
                        let mut mode = renderer.temporal_upscale_mode();
                        egui::ComboBox::from_id_salt("metalfx-temporal-mode")
                            .selected_text(match mode {
                                render3d_metal4::TemporalUpscaleMode::Off => "MetalFX Off",
                                render3d_metal4::TemporalUpscaleMode::Scale150 => "MetalFX 1.5x",
                                render3d_metal4::TemporalUpscaleMode::Scale200 => "MetalFX 2x",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut mode, render3d_metal4::TemporalUpscaleMode::Off, "Off");
                                ui.selectable_value(&mut mode, render3d_metal4::TemporalUpscaleMode::Scale150, "1.5x");
                                ui.selectable_value(&mut mode, render3d_metal4::TemporalUpscaleMode::Scale200, "2x");
                            });
                        renderer.set_temporal_upscale_mode(mode);
                        let mut frame_mode = renderer.frame_generation_mode();
                        egui::ComboBox::from_id_salt("metalfx-frame-generation-mode")
                            .selected_text(match frame_mode {
                                render3d_metal4::FrameGenerationMode::Off => "Frame Generation Off",
                                render3d_metal4::FrameGenerationMode::Interpolate120 => "Frame Generation 120",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut frame_mode,
                                    render3d_metal4::FrameGenerationMode::Off,
                                    "Off",
                                );
                                ui.selectable_value(
                                    &mut frame_mode,
                                    render3d_metal4::FrameGenerationMode::Interpolate120,
                                    "120fps",
                                );
                            });
                        renderer.set_frame_generation_mode(frame_mode);
                    }
                    if ui.button("🔍 Search  Ctrl+K").clicked() {
                        self.palette.open = true;
                    }
                    if self.bake.running() {
                        ui.spinner();
                        ui.weak("baking map");
                    }
                });
            });
        });
        self.update_banner_ui(ui);
        self.palette_ui(&ctx);
        self.update_modals_ui(&ctx);
        self.window_shot(&ctx);
        match self.tab {
            Tab::Library => {
                let out = self.out.clone();
                let prev_bake = self.bake_res;
                let prev_detail = self.bake_detail;
                let prev_ov = self.tex_override.clone();
                self.model.export_tex_png = self.tex_png;
                self.model.export_tex_dds = self.tex_dds;
                self.model.export_bake_res = self.bake_res;
                self.model.export_bake_detail = self.bake_detail;
                self.model.export_tex_override = self.tex_override.clone();
                let mut act = None;
                egui::CentralPanel::default().show(ui, |ui| {
                    act = self.library.ui(ui, render_state, &mut self.model, &out)
                });
                self.tex_png = self.model.export_tex_png;
                self.tex_dds = self.model.export_tex_dds;
                self.bake_res = sixng_core::export::normalize_bake_res(self.model.export_bake_res);
                self.bake_detail = self.model.export_bake_detail;
                self.tex_override = self.model.export_tex_override.clone();
                if self.bake_res != prev_bake || self.bake_detail != prev_detail || self.tex_override != prev_ov {
                    let _ = save_settings(&self.settings());
                }
                match act {
                    Some(library::Action::OpenModel(id)) => {
                        self.model.open(&id, 0, &ctx);
                        self.tab = Tab::Model;
                    }
                    Some(library::Action::ShowMap) => self.tab = Tab::Map2D,
                    Some(library::Action::ShowTextures) => self.tab = Tab::Textures,
                    Some(library::Action::ShowTexture(h)) => {
                        self.textures.show_hash(h);
                        self.tab = Tab::Textures;
                    }
                    Some(library::Action::ShowAudio) => self.tab = Tab::Audio,
                    Some(library::Action::Job(label, args)) => {
                        self.jobs.enqueue(&label, args);
                        self.tab = Tab::Jobs;
                    }
                    Some(library::Action::OpenJobs) => self.tab = Tab::Jobs,
                    Some(library::Action::OpenScenes(m)) => {
                        self.scenes.filter_character(&m);
                        self.tab = Tab::Scenes;
                    }
                    Some(library::Action::EquipShopItem(hash)) => {
                        self.model.equip_shop_item(hash, &ctx);
                        self.tab = Tab::Model;
                    }
                    Some(library::Action::AddShopItemLayer(hash)) => {
                        self.model.add_shop_item_layer(hash, &ctx);
                        self.tab = Tab::Model;
                    }
                    None => {}
                }
                return;
            }
            Tab::Jobs => {
                egui::CentralPanel::default().show(ui, |ui| self.jobs.ui(ui));
                return;
            }
            Tab::Status => {
                egui::CentralPanel::default().show(ui, |ui| self.status_ui(ui));
                return;
            }
            Tab::Settings => {
                egui::CentralPanel::default().show(ui, |ui| self.settings_ui(ui));
                return;
            }
            _ => {}
        }
        if self.tab == Tab::Model {
            let prev_bake = self.bake_res;
            let prev_detail = self.bake_detail;
            let prev_ov = self.tex_override.clone();
            self.model.out = self.out.clone();
            self.model.export_tex_png = self.tex_png;
            self.model.export_tex_dds = self.tex_dds;
            self.model.export_bake_res = self.bake_res;
            self.model.export_bake_detail = self.bake_detail;
            self.model.export_tex_override = self.tex_override.clone();
            egui::CentralPanel::default().show(ui, |ui| self.model.ui(ui, render_state));
            self.tex_png = self.model.export_tex_png;
            self.tex_dds = self.model.export_tex_dds;
            self.bake_res = sixng_core::export::normalize_bake_res(self.model.export_bake_res);
            self.bake_detail = self.model.export_bake_detail;
            self.tex_override = self.model.export_tex_override.clone();
            if self.bake_res != prev_bake || self.bake_detail != prev_detail || self.tex_override != prev_ov {
                let _ = save_settings(&self.settings());
            }
            if let Some(h) = self.model.view_texture.take() {
                self.textures.show_hash(h);
                self.tab = Tab::Textures;
            }
            if let Some(m) = self.model.open_scenes.take() {
                self.scenes.filter_character(&m);
                self.tab = Tab::Scenes;
            }
            if let Some((shop_type, store)) = self.model.open_shop.take() {
                self.library.open_shops_filter(shop_type, store);
                self.tab = Tab::Library;
            }
            if let Some((label, args)) = self.model.export_request.take() {
                self.jobs.enqueue(&label, args);
                self.tab = Tab::Jobs;
            }
            return;
        }
        if self.tab == Tab::Scenes {
            let mut act = None;
            egui::CentralPanel::default().show(ui, |ui| act = self.scenes.ui(ui));
            match act {
                Some(scenes_view::Action::Play { model, clip }) => self.play_scene_clip(&model, &clip, &ctx),
                Some(scenes_view::Action::OpenAudio(address)) => {
                    self.audio.select_stream(address);
                    self.tab = Tab::Audio;
                    ctx.request_repaint();
                }
                None => {}
            }
            return;
        }
        if self.tab == Tab::Textures {
            egui::CentralPanel::default().show(ui, |ui| self.textures.ui(ui));
            if let Some(id) = self.textures.open_model.take() {
                self.model.open(&id, 0, &ctx);
                self.tab = Tab::Model;
            }
            if std::mem::take(&mut self.textures.want_users_job) {
                self.texture_users_job = Some(self.jobs.enqueue("Texture users", vec!["texture-users".into()]));
                self.tab = Tab::Jobs;
            }
            return;
        }
        if self.tab == Tab::Audio {
            egui::CentralPanel::default().show(ui, |ui| self.audio.ui(ui));
            return;
        }
        if self.tab == Tab::Map2D || self.tab == Tab::Map3D {
            self.bake_bar(ui);
        }
        if self.tab == Tab::Map3D {
            self.map2d.ensure_loaded(&ctx);
            if self.map3d.data.is_none() {
                if let Some(d) = &self.map2d.data {
                    self.map3d.data = Some(d.clone());
                    if let Some([x, y, h]) = self.map3d_start.take() {
                        self.map3d.place(x, y, h);
                    }
                }
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    self.map3d.ui(
                        ui,
                        render_state,
                        #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
                        metal4_renderer.as_deref_mut(),
                    )
                });
            if let Some(m) = self.map3d.open_model.take() {
                self.open_from_map(&m, &ctx);
            }

            return;
        }
        if self.tab == Tab::Map2D {
            egui::CentralPanel::default().show(ui, |ui| self.map2d.ui(ui));
            if let Some(m) = self.map2d.open_model.take() {
                self.open_from_map(&m, &ctx);
            }
            return;
        }
        if let Some(ix) = self.loaded_index.lock().unwrap().take() {
            self.index = Some(Arc::new(ix));
            self.filter_dirty = true;
        }
        if self.filter_dirty {
            self.apply_filter();
        }
        let pending = self.tex_pending.lock().unwrap().take();
        if let Some((key, r)) = pending {
            match r {
                Ok((w, h, rgba)) => {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    self.tex_handle = Some((
                        key.clone(),
                        ctx.load_texture(key, img, egui::TextureOptions::LINEAR),
                    ));
                }
                Err(e) => self.preview_error(e),
            }
        }

        let mut world_req: Option<&'static str> = None;
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Game:");
                ui.add(egui::TextEdit::singleline(&mut self.game).desired_width(220.0));
                if ui.button("Browse…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.game = p.display().to_string();
                        self.refresh();
                    }
                }
                ui.label("Work:");
                ui.add(egui::TextEdit::singleline(&mut self.work).desired_width(200.0)).on_hover_text("Folder for indexes, the map bake and the model cache");
                if ui.button("Browse…").on_hover_text("Pick the work folder").clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.work = p.display().to_string();
                        self.rebuild_views();
                    }
                }
                if ui.button("💾 Save").on_hover_text("Remember these game and work folders (used from the next start, wherever the app is launched from)").clicked() {
                    self.game = self.game.trim().to_string();
                    self.work = self.work.trim().to_string();
                    let st = self.settings();
                    self.settings_msg = match save_settings(&st) {
                        Ok(()) => "Saved.".into(),
                        Err(e) => format!("Could not save settings: {e}"),
                    };
                    self.rebuild_views();
                }
                if !self.settings_msg.is_empty() {
                    ui.label(egui::RichText::new(&self.settings_msg).small());
                }
                if ui.button("Refresh").clicked() {
                    self.refresh();
                }
                ui.separator();
                ui.label("Output:");
                ui.add(egui::TextEdit::singleline(&mut self.out).desired_width(200.0));
                if ui.button("…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.out = p.display().to_string();
                    }
                }
                ui.checkbox(&mut self.tex_png, "PNG")
                    .on_hover_text("Write decoded PNG textures on export (synced with the Tex: format selector in Library and Model viewer)");
                ui.checkbox(&mut self.tex_dds, "DDS")
                    .on_hover_text("Write lossless native DX10 .dds textures on export (synced with the Tex: format selector in Library and Model viewer)");
                let prev_bake = self.bake_res;
                let prev_detail = self.bake_detail;
                let prev_ov = self.tex_override.clone();
                model_view::bake_res_combo_ui(ui, "archives_bake_res", &mut self.bake_res);
                model_view::bake_detail_checkbox_ui(ui, &mut self.bake_detail);
                model_view::tex_override_button_ui(ui, &mut self.tex_override);
                self.bake_res = sixng_core::export::normalize_bake_res(self.bake_res);
                if self.bake_res != prev_bake || self.bake_detail != prev_detail || self.tex_override != prev_ov {
                    let _ = save_settings(&self.settings());
                }
                ui.label("Body shape:").on_hover_text("Ped clothing: pose the shared ped skeleton with the game's body-shape rig, e.g. gcweightbelly=0.5,gcmusclechest=1 (gcweight* -1..1, gcmuscle* 0..1, gcbutt, gcbreasts, gcbreastheight, gcbreastspacing, gcchestheight, gccleavage, gchipheight, gchipwidth, gcbellyround, gcheadscale, gcmusclebiceps, gcmuscletriceps; allweight=v, allmuscle=v). Empty = neutral. Needs packs.rpf and anim.rpf indexed.");
                ui.add(egui::TextEdit::singleline(&mut self.body_shape).hint_text("neutral").desired_width(160.0));
                ui.label("Head skin:").on_hover_text("Ped heads: face variant (0 = first). A head gets the face the game links to it, or one of the faces of the same sex, body type and ethnicity. The model viewer has arrows to switch through them.");
                ui.add(egui::DragValue::new(&mut self.head_skin).range(0..=999));
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("World data (whole map → Output):");
                for (id, label, help) in sixng_core::world::STEPS {
                    if ui.add_enabled(!self.busy(), egui::Button::new(*label)).on_hover_text(*help).clicked() {
                        world_req = Some(*id);
                    }
                }
            });
        });
        if let Some(step) = world_req {
            let ws = self.ws();
            let out = PathBuf::from(&self.out);
            self.start_task(&format!("World data: {step}"), &ctx, move |pr| {
                sixng_core::world::run_step(&ws, step, &out, pr).map_err(|e| e.to_string())
            });
        }

        egui::Panel::bottom("status").show(ui, |ui| {
            let t = self.task.lock().unwrap();
            ui.horizontal(|ui| {
                if t.running {
                    ui.spinner();
                    ui.label(&t.label);
                    if t.total > 0 {
                        ui.add(
                            egui::ProgressBar::new(t.done as f32 / t.total as f32)
                                .desired_width(300.0)
                                .show_percentage(),
                        );
                    }
                } else if !t.label.is_empty() {
                    ui.label(format!(
                        "{} — {}",
                        t.label,
                        t.message.clone().unwrap_or_default()
                    ));
                } else {
                    ui.label("Ready");
                }
            });
        });

        let mut open_req = None;
        let mut index_req = None;
        egui::Panel::left("archives")
            .resizable(true)
            .default_size(ARCHIVES_PANEL_DEFAULT)
            .size_range(ARCHIVES_PANEL_MIN..=ARCHIVES_PANEL_MAX)
            .show(ui, |ui| {
                ui.heading("Archives");
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let ws = self.ws();
                        for (i, a) in self.archives.iter().enumerate() {
                            let indexed = ws.is_indexed(a);
                            let (open_clicked, index_clicked) = archive_row_ui(
                                ui,
                                &a.id,
                                a.size,
                                self.sel_archive == Some(i),
                                indexed,
                            );
                            if open_clicked {
                                open_req = Some(i);
                            }
                            if index_clicked {
                                index_req = Some(i);
                            }
                        }
                    });
            });
        if !self.busy() {
            if let Some(i) = index_req {
                self.index_archive(i, &ctx);
            } else if let Some(i) = open_req {
                self.open_archive(i, &ctx);
            }
        }

        let mut focus_req = None;
        let mut tex_req = false;
        egui::Panel::right("preview")
            .resizable(true)
            .default_size(540.0)
            .size_range(260.0..=900.0)
            .show(ui, |ui| {
                ui.heading("Preview");
                match &self.preview {
                    Preview::None => {
                        ui.label("Select an entry.");
                    }
                    Preview::Text(s) | Preview::Json(s) => {
                        egui::ScrollArea::both().show(ui, |ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(s.as_str()).monospace())
                                    .extend(),
                            );
                        });
                    }
                    Preview::Textures { list, json, .. } => {
                        let names: Vec<String> = list
                            .iter()
                            .map(|t| format!("{} {}x{} {}", t.name, t.width, t.height, t.format))
                            .collect();
                        let cur = names.get(self.tex_sel).cloned().unwrap_or_default();
                        egui::ComboBox::from_label("texture")
                            .selected_text(cur)
                            .width(380.0)
                            .show_ui(ui, |ui| {
                                for (i, n) in names.iter().enumerate() {
                                    if ui.selectable_value(&mut self.tex_sel, i, n).clicked() {
                                        tex_req = true;
                                    }
                                }
                            });
                        if self.tex_handle.is_none() {
                            tex_req = true;
                        }
                        if let Some((_, h)) = &self.tex_handle {
                            let size = h.size_vec2();
                            let scale = (500.0 / size.x.max(size.y)).min(1.0);
                            ui.image((h.id(), size * scale));
                        } else {
                            ui.spinner();
                        }
                        ui.collapsing("metadata", |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(300.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(json.as_str()).monospace(),
                                        )
                                        .extend(),
                                    );
                                });
                        });
                    }
                }
            });
        if tex_req && matches!(self.preview, Preview::Textures { .. }) {
            self.tex_handle = None;
            if self.tex_pending.lock().unwrap().is_none() {
                self.request_texture(&ctx);
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let Some(ix) = self.index.clone() else {
                ui.label("Pick an indexed archive on the left, or press Index (first scan of levels.rpf takes ~3 min).");
                return;
            };
            ui.horizontal(|ui| {
                ui.label("Search:");
                if ui.add(egui::TextEdit::singleline(&mut self.filter_text).hint_text("regex on name / id").desired_width(220.0)).changed() {
                    self.filter_dirty = true;
                }
                egui::ComboBox::from_label("kind").selected_text(if self.filter_kind.is_empty() { "any" } else { &self.filter_kind }).show_ui(ui, |ui| {
                    if ui.selectable_value(&mut self.filter_kind, String::new(), "any").clicked() {
                        self.filter_dirty = true;
                    }
                    for k in Kind::all() {
                        if ui.selectable_value(&mut self.filter_kind, k.name(), k.name()).clicked() {
                            self.filter_dirty = true;
                        }
                    }
                });
                egui::ComboBox::from_label("type").selected_text(if self.filter_rtype.is_empty() { "any" } else { &self.filter_rtype }).show_ui(ui, |ui| {
                    for t in ["", "txd", "dr", "ft", "dd", "td"] {
                        if ui.selectable_value(&mut self.filter_rtype, t.to_string(), if t.is_empty() { "any" } else { t }).clicked() {
                            self.filter_dirty = true;
                        }
                    }
                });
                ui.label(format!("{} / {} entries, {} selected", self.filtered.len(), ix.entries.len(), self.selected.len()));
            });
            ui.horizontal(|ui| {
                let busy = self.busy();
                if ui.add_enabled(!busy && !self.selected.is_empty(), egui::Button::new("Extract selected")).clicked() {
                    self.extract(&ctx, false);
                }
                if ui.add_enabled(!busy && !self.filtered.is_empty(), egui::Button::new(format!("Extract all {} filtered", self.filtered.len()))).clicked() {
                    self.extract(&ctx, true);
                }
                let lod_label = match self.extract_lod {
                    None => "All LODs".to_string(),
                    Some(n) => format!("LOD {n}"),
                };
                egui::ComboBox::from_id_salt("archives_extract_lod")
                    .selected_text(lod_label)
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.extract_lod, None, "All LODs");
                        for n in 0..4 {
                            ui.selectable_value(&mut self.extract_lod, Some(n), format!("LOD {n}"));
                        }
                    })
                    .response
                    .on_hover_text("LOD level to export for extracted models (0 = highest detail, 3 = lowest poly).");
                ui.checkbox(&mut self.extract_obj, "+ OBJ")
                    .on_hover_text("Also write Wavefront .obj + .mtl beside each exported .glb (mesh and materials only).");
                if ui.button("Clear selection").clicked() {
                    self.selected.clear();
                }
                if let (Some(f), Some(ai)) = (self.focus, self.sel_archive) {
                    let e = &ix.entries[f];
                    if matches!(e.rtype.as_deref(), Some("dr") | Some("ft") | None) && e.kind == Kind::RageObj && ui.button("🧊 Open in model viewer").clicked() {
                        let _ = ai;
                        let id = e.id.clone();
                        self.tab = Tab::Model;
                        self.model.open(&id, 0, &ctx);
                    }
                }
                if !ix.names_done {
                    ui.label("(names not recovered yet: re-index to get names)");
                }
            });
            ui.separator();
            let row_h = 18.0;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, self.filtered.len(), |ui, range| {
                for r in range {
                    let i = self.filtered[r];
                    let e = &ix.entries[i];
                    ui.horizontal(|ui| {
                        let mut checked = self.selected.contains(&i);
                        if ui.checkbox(&mut checked, "").changed() {
                            if checked {
                                self.selected.insert(i);
                            } else {
                                self.selected.remove(&i);
                            }
                        }
                        let text = format!(
                            "{:>10x}  {:<8} {:<4} {:>10}  {}",
                            e.off,
                            e.kind.name(),
                            e.rtype.as_deref().unwrap_or(""),
                            human(e.usize),
                            e.name.as_deref().unwrap_or("")
                        );
                        if ui.selectable_label(self.focus == Some(i), egui::RichText::new(text).monospace()).clicked() {
                            focus_req = Some(i);
                        }
                    });
                }
            });
        });
        if let Some(i) = focus_req {
            self.focus_entry(i);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if gpu_lost() {
            exit_after_gpu_loss();
        }
        self.logic_inner(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // before the 3D views, screenshots and frame timers touch the device,
        // and before egui-wgpu paints this frame
        if gpu_lost() {
            exit_after_gpu_loss();
        }
        test_gpu_loss(frame.wgpu_render_state());
        self.ui_inner(
            ui,
            frame.wgpu_render_state(),
            #[cfg(all(target_os = "macos", feature = "metal4-poc"))]
            None,
        );
        // lost while this frame drew: egui-wgpu would paint it next
        if gpu_lost() {
            exit_after_gpu_loss();
        }
    }
}

#[cfg(all(target_os = "macos", feature = "metal4-poc"))]
impl metal4_app::UiApp for App {
    fn logic(&mut self, ctx: &egui::Context) {
        self.logic_inner(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, renderer: &mut render3d_metal4::Renderer3D4) {
        self.ui_inner(ui, None, Some(renderer));
    }

    fn configure_renderer(
        &mut self,
        renderer: &mut render3d_metal4::Renderer3D4,
    ) -> anyhow::Result<()> {
        if std::env::var_os("SIXNG_ENABLE_FRAME_GENERATION").is_some() {
            renderer.set_frame_generation_mode(
                render3d_metal4::FrameGenerationMode::Interpolate120,
            );
        }
        if let Err(error) = renderer.set_texture_cache_dir(&self.work) {
            eprintln!(
                "[metal-io] texture cache disabled because {} could not be initialized: {error:#}",
                self.work
            );
        }
        if let Err(error) = renderer.set_model_cache_dir(&self.work) {
            eprintln!(
                "[metal-io] model cache disabled because {} could not be initialized: {error:#}",
                self.work
            );
        }
        Ok(())
    }
}

impl App {
    /// Full-window screenshot for --tab map2d automation: waits for the map
    /// data and tiles, then saves and optionally exits.
    fn window_shot(&mut self, ctx: &egui::Context) {
        let Some((path, frames, exit)) = self.shot.clone() else {
            return;
        };
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = shot {
            let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            let _ = render3d::save_png(&path, img.size[0] as u32, img.size[1] as u32, &rgba);
            self.shot = None;
            if exit {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        let ready = frames > 40
            && !self.bake.running()
            && match self.tab {
                Tab::Model => self.model.idle(),
                Tab::Textures => self.textures.idle(),
                Tab::Audio => self.audio.idle(),
                Tab::Scenes => self.scenes.idle(),
                _ if self.setup.open => true,
                Tab::Library => self.library.idle() && self.model.picker.loaded(),
                Tab::Status => self.status.sizes.lock().unwrap().is_some(),
                Tab::Jobs | Tab::Settings => true,
                Tab::Map2D => self.map2d.data.is_some() && self.map2d.sectors.idle(),
                _ => self.map2d.data.is_some(),
            };
        if ready && frames < 100_000 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            self.shot = Some((path, 100_000, exit));
        } else if frames < 100_000 {
            self.shot = Some((path, frames + 1, exit));
        }
        ctx.request_repaint();
    }

    /// A cast member's scene clip from the Scenes tab: open the character
    /// (unless it is open) and play the clip from the start.
    fn play_scene_clip(&mut self, model: &str, clip: &str, ctx: &egui::Context) {
        let id = format!("packs.rpf#outfit:{model}");
        let open = self.model.loaded.as_ref().is_some_and(|l| l.base.split("#look=").next() == Some(id.as_str()));
        if !open {
            self.model.open(&id, 0, ctx);
        }
        self.model.ped_clip.want = clip.to_string();
        self.model.ped_clip.pos = 0.0;
        self.model.ped_clip.playing = true;
        self.tab = Tab::Model;
    }

    /// A model picked on the map: its Library item page when the model is
    /// listed there, else straight to the viewer.
    fn open_from_map(&mut self, m: &str, ctx: &egui::Context) {
        let ml = m.to_ascii_lowercase();
        let hit = self.model.picker.items().and_then(|items| {
            items
                .iter()
                .find(|it| it.id == m || it.lname == ml)
                .map(|it| it.id.clone())
        });
        match hit {
            Some(id) => {
                self.library.show_item(&id);
                self.tab = Tab::Library;
            }
            None => {
                self.tab = Tab::Model;
                self.model.open(m, 0, ctx);
            }
        }
    }

    fn apply_cli(&mut self, ctx: &egui::Context) {
        let c = self.cli.clone();
        let page = match c.get("tab") {
            Some("library") => Some(Tab::Library),
            Some("jobs") => Some(Tab::Jobs),
            Some("status") => Some(Tab::Status),
            Some("settings") => Some(Tab::Settings),
            Some("archives") => Some(Tab::Browser),
            Some("audio") => Some(Tab::Audio),
            Some("scenes") => Some(Tab::Scenes),
            _ => None,
        };
        if let Some(t) = page {
            self.tab = t;
            if let Some(b) = c
                .get("bank")
                .and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok())
            {
                let play = c
                    .get("play")
                    .and_then(|h| u32::from_str_radix(h.trim_start_matches("0x"), 16).ok());
                self.audio.select_bank(b, play);
            }
            if let Some(id) = c.get("item") {
                self.library.show_item(id);
            }
            // --tab scenes [--scene <name words>] [--cast <words>]
            if let Some(q) = c.get("scene") {
                self.scenes.select_scene(q);
            }
            if let Some(q) = c.get("cast") {
                self.scenes.cast_q = q.to_string();
            }
            // --order mission|story: the Scenes list in mission or story order
            match c.get("order") {
                Some("mission") => self.scenes.order_mode = scenes_view::SceneOrder::Mission,
                Some("story") => self.scenes.order_mode = scenes_view::SceneOrder::Story,
                _ => {}
            }
            if c.has("palette") {
                self.palette.open = true;
                self.palette_query(c.get("palette").unwrap_or(""));
            }
            if let Some(p) = c.get("screenshot") {
                self.shot = Some((PathBuf::from(p), 0, c.has("exit")));
            }
            return;
        }
        if c.get("tab") == Some("textures") || c.get("texture").is_some() {
            self.tab = Tab::Textures;
            if let Some(h) = c
                .get("texture")
                .and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok())
            {
                self.textures.show_hash(h);
            }
        }
        if c.get("tab") == Some("map3d") {
            self.tab = Tab::Map3D;
            let m3 = &mut self.map3d;
            let (mut x, mut y) = (-640.0, -60.0);
            if let Some(v) = c.get("center") {
                let v: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                if v.len() == 2 {
                    (x, y) = (v[0], v[1]);
                }
            }
            self.map3d_start = Some([x, y, c.f("height").unwrap_or(120.0)]);
            if let Some(v) = c.f("yaw") {
                m3.cam.yaw = v.to_radians();
            }
            if let Some(v) = c.f("pitch") {
                m3.cam.pitch = v.to_radians();
            }
            if let Some(v) = c.get("pick") {
                // "x,y;x,y" as fractions of the 3D view
                m3.auto.picks = v
                    .split(';')
                    .filter_map(|p| p.split_once(','))
                    .filter_map(|(a, b)| Some([a.trim().parse().ok()?, b.trim().parse().ok()?]))
                    .collect();
            }
            if let Some(v) = c.get("quality") {
                if let Some(q) = map3d::QUALITY.iter().position(|x| x.0 == v) {
                    m3.set_quality(q);
                }
            }
            if let Some(v) = c.f("detail") {
                m3.detail_level = v;
                m3.detail = map3d::Detail::from_level(v);
            }
            if let Some(v) = c.u("max-tex") {
                m3.detail.max_tex = v as u32;
            }
            if c.has("no-textures") {
                m3.detail.textures = false;
            }
            for (key, arr) in [("kinds", &mut m3.kinds), ("lods", &mut m3.lods)] {
                if let Some(v) = c.get(key) {
                    *arr = [false; 6];
                    for k in v.split(',').filter_map(|x| x.parse::<usize>().ok()) {
                        if k < 6 {
                            arr[k] = true;
                        }
                    }
                }
            }
            if let Some(v) = c.f("ram-cap") {
                m3.set_ram_cap(Some(v), false);
            }
            m3.decal_bias = !c.has("no-decal-bias");
            m3.show_proxies = c.has("show-proxies");
            if c.has("no-hd-fallback") {
                m3.detail.hd_fallback = false;
            }
            if let Some(h) = c.f("tod") {
                m3.tod = h;
                m3.look.set_time_of_day(h);
            }
            if let Some(w) = c.get("weather") {
                m3.weather = w.trim().to_ascii_lowercase();
            }
            if c.has("no-shadows") {
                m3.no_shadows = true;
            }
            if c.has("no-clouds") {
                m3.clouds = false;
            }
            if c.has("no-placed-lights") {
                m3.placed_lights = false;
            }
            if let Some(v) = c.f("fog") {
                m3.look.fog = v;
            }
            if let Some(v) = c.f("exposure") {
                m3.look.exposure = v;
            }
            m3.show_roads = c.has("roads");
            m3.show_lights = c.has("lights");
            m3.show_terrain = !c.has("no-terrain");
            if let Some(v) = c.get("sector-grid") {
                m3.sectors.on = true;
                m3.sectors.pick = v.parse::<usize>().map_or(usize::MAX, |n| n.saturating_sub(1));
            }
            if c.has("no-windows") {
                m3.show_minimap = false;
                m3.show_stats = false;
            }
            if let Some(v) = c.get("fly") {
                // "x,y,height,seconds[;x,y,height,seconds...]"
                for leg in v.split(';') {
                    let v: Vec<f32> = leg
                        .split(',')
                        .filter_map(|x| x.trim().parse().ok())
                        .collect();
                    if v.len() == 4 {
                        m3.auto.fly.push(([v[0], v[1], v[2]], v[3]));
                    }
                }
            }
            if let Some(p) = c.get("screenshot") {
                m3.auto.screenshot = Some(PathBuf::from(p));
                m3.auto.exit = c.has("exit");
            }
            return;
        }
        if c.get("tab") == Some("map2d") {
            self.tab = Tab::Map2D;
            let mp = &mut self.map2d;
            if let Some(v) = c.get("center") {
                let v: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                if v.len() == 2 {
                    mp.cx = v[0];
                    mp.cy = v[1];
                }
            }
            if let Some(v) = c.f("mpp") {
                mp.mpp = v;
            }
            if let Some(v) = c.u("base") {
                mp.base = v as usize;
            }
            if let Some(v) = c.get("overlays") {
                for o in mp.overlays.iter_mut() {
                    o.0 = false;
                }
                for k in v.split(',').filter_map(|x| x.parse::<usize>().ok()) {
                    if k < mp.overlays.len() {
                        mp.overlays[k].0 = true;
                    }
                }
            }
            mp.show_roads = !c.has("no-roads");
            mp.show_lights = c.has("lights");
            mp.light_int = c.has("interior-lights");
            mp.show_interiors = c.has("interiors");
            if let Some(v) = c.get("sector-grid") {
                mp.sectors.on = true;
                mp.sectors.pick = v.parse::<usize>().map_or(usize::MAX, |n| n.saturating_sub(1));
            }
            if let Some(h) = c.f("hour") {
                mp.hour = h;
            }
            if let Some(v) = c.u("road-colour") {
                mp.road_colour = v as usize;
            }
            if let Some(q) = c.get("search") {
                mp.search = q.to_string();
                mp.pending_search = true;
            }
            if c.has("start-bake") {
                // automation: same as the Bake map button; --screenshot waits for it
                if let Err(e) = self.bake.start(&self.game, &self.work) {
                    self.bake.result = Some(e);
                }
            }
            if let Some(p) = c.get("screenshot") {
                self.shot = Some((PathBuf::from(p), 0, c.has("exit")));
            }
            return;
        }
        let m = &mut self.model;
        if let Some(v) = c.get("hair") {
            // grooms to show: hex offsets in packs.rpf
            m.hair.selected = v
                .split(',')
                .filter_map(|h| u64::from_str_radix(h.trim().trim_start_matches("0x"), 16).ok())
                .collect();
            if let Some(w) = c.f("hair-width") {
                m.hair.width_mm = w;
            }
        }
        if let Some(w) = c.get("weather") {
            // the game's lighting for this weather type at --tod (default 13 h)
            m.weather = w.trim().to_ascii_lowercase();
            if let Some(h) = c.f("tod") {
                m.tod = h;
            }
            m.apply_light();
        } else if let Some(h) = c.f("tod") {
            m.tod = h;
            m.look.set_time_of_day(h);
        }
        if let Some(v) = c.u("mode") {
            m.look.mode = v.min(7);
        }
        if let Some(v) = c.u("slot") {
            m.look.slot = v.min(3);
        }
        if let Some(v) = c.u("rma") {
            m.look.rma_order = v.min(3);
        }
        if let Some(v) = c.u("random-parts") {
            m.random_parts_once = true;
            m.random_parts_seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(v as u64 + 1);
        }
        if let Some(v) = c.f("wear") {
            m.look.wear = (v as f32).clamp(0.0, 1.0);
            // a set amount instead of the configuration's wear levels
            m.look.wear_from_config = false;
        }
        if c.has("primer") {
            m.look.primer_amount = 1.0;
        }
        if let Some(v) = c.f("primer-amount") {
            m.look.primer_amount = (v as f32).clamp(0.0, 1.0);
        }
        if let Some(v) = c.f("primer-set") {
            m.look.primer_set = v.clamp(0.0, 2.0) as u8;
        }
        if let Some(v) = c.f("glass-dirt") {
            m.look.glass_dirt = v.clamp(0.0, 1.0);
        }
        if let Some(v) = c.f("glass-scratch") {
            m.look.glass_scratch = v.clamp(0.0, 1.0);
        }
        if let Some(v) = c.get("fit-parts") {
            m.fit_parts_once = Some(v.to_string());
        }
        if let Some(v) = c.u("finish") {
            m.look.finish = v.min((model_view::FINISHES.len() - 1) as u32);
            m.finish_auto = false;
        }
        if let Some(v) = c.f("pearl") {
            m.look.pearl_amount = v;
        }
        if let Some(v) = c.f("exposure") {
            m.look.exposure = v;
        }
        if let Some(v) = c.f("wet") {
            m.look.wet = v;
        }
        if let Some(p) = c.get("paint") {
            let v: Vec<f32> = p.split(',').filter_map(|x| x.parse().ok()).collect();
            if v.len() == 3 {
                m.look.paint = [v[0], v[1], v[2]];
            }
        }
        // --expr name=weight,…: face expression shape keys (face_000 …) once the model loads
        if let Some(e) = c.get("expr") {
            m.expr_auto = e.split(',').filter_map(|kv| { let (k, v) = kv.split_once('=')?; Some((k.trim().to_string(), v.trim().parse().ok()?)) }).collect();
        }
        m.look.wire = c.has("wire");
        m.look.tint = !c.has("no-tint");
        m.hair.show = !c.has("no-fur");
        m.auto.find_hair = c.has("find-hair");
        m.auto.export_hair = c.has("export-hair");
        m.auto.hair_width = c.f("hair-width");
        m.auto.hair_style = c.get("hair-style").map(str::to_string);
        if c.has("hair-physics") {
            m.hair.physics_on = true;
        }
        if let Some(ctx_name) = c.get("hair-context").and_then(sixng_core::hairsim::HairContextKind::parse) {
            m.hair.physics_context = ctx_name;
            m.hair.physics_on = true;
        }
        if let Some(w) = c.get("hair-wind") {
            let mut it = w.split(',').filter_map(|x| x.trim().parse::<f32>().ok());
            if let Some(spd) = it.next() {
                m.hair.wind_speed = spd.clamp(0.0, 25.0);
                m.hair.physics_on = true;
            }
            if let Some(yaw) = it.next() {
                m.hair.wind_yaw_deg = yaw.rem_euclid(360.0);
            }
        }
        if let Some(steps) = c.get("hair-sim-steps").and_then(|s| s.trim().parse::<u32>().ok()) {
            m.hair.sim_steps_target = steps;
            m.hair.physics_on = true;
        }
        // --hair-colour r,g,b (0..255): a character's hair colour
        if let Some(v) = c.get("hair-colour") {
            let v: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect();
            if v.len() == 3 {
                m.hair.colour = [v[0] / 255.0, v[1] / 255.0, v[2] / 255.0];
                // kept over the stored colours of the character's hair
                m.auto.hair_colour = Some(m.hair.colour);
            }
        }
        // --hair-pieces "brows:r,g,b;lashes:r,g,b" (0..255): own colours per hair piece
        if let Some(v) = c.get("hair-pieces") {
            for e in v.split(';') {
                let Some((slot, rgb)) = e.split_once(':') else { continue };
                let v: Vec<f32> = rgb.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect();
                if v.len() == 3 {
                    m.auto.hair_pieces.push((slot.trim().to_string(), [v[0] / 255.0, v[1] / 255.0, v[2] / 255.0]));
                }
            }
        }
        // --pose rest|down|walk|sit|wave: a character's pose
        if let Some(p) = c.get("pose").and_then(|n| model_view::PedPose::preset(&n.replace('-', " "))) {
            m.ped_pose = p;
        }
        // --anim <dictionary>/<clip> [--anim-pos 0..1]: a game clip on a character, held at a position
        if let Some(a) = c.get("anim") {
            m.ped_clip.want = a.to_string();
            m.ped_clip.pos = c.f("anim-pos").unwrap_or(0.0).clamp(0.0, 1.0);
        }
        // --pose-head nod,turn,tilt and --pose-spine bend,twist,lean (degrees), on top of the preset
        let three = |k: &str| -> Option<[f32; 3]> {
            let v: Vec<f32> = c.get(k)?.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        };
        if let Some(v) = three("pose-head") {
            m.ped_pose.head = v;
        }
        if let Some(v) = three("pose-spine") {
            m.ped_pose.spine = v;
        }
        // --pose-joints: the other angles as name=left:right pairs, comma separated
        // (shoulder-shrug, shoulder-forward, arm-raise, arm-swing, arm-twist, elbow, forearm-twist,
        // wrist-bend, wrist-side, leg-lift, leg-spread, leg-twist, knee, ankle), and eyes=left:up
        for item in c.get("pose-joints").unwrap_or("").split(',').filter(|s| !s.is_empty()) {
            let Some((k, v)) = item.split_once('=') else { continue };
            let n: Vec<f32> = v.split(':').filter_map(|x| x.trim().parse().ok()).collect();
            let (Some(&a), Some(&b)) = (n.first(), n.get(1)) else { continue };
            let p = &mut m.ped_pose;
            match k.trim() {
                "shoulder-shrug" => (p.shoulder[0][0], p.shoulder[1][0]) = (a, b),
                "shoulder-forward" => (p.shoulder[0][1], p.shoulder[1][1]) = (a, b),
                "arm-raise" => (p.arm[0][0], p.arm[1][0]) = (a, b),
                "arm-swing" => (p.arm[0][1], p.arm[1][1]) = (a, b),
                "arm-twist" => p.arm_twist = [a, b],
                "elbow" => p.elbow = [a, b],
                "forearm-twist" => p.forearm_twist = [a, b],
                "wrist-bend" => (p.wrist[0][0], p.wrist[1][0]) = (a, b),
                "wrist-side" => (p.wrist[0][1], p.wrist[1][1]) = (a, b),
                "leg-lift" => (p.leg[0][0], p.leg[1][0]) = (a, b),
                "leg-spread" => (p.leg[0][1], p.leg[1][1]) = (a, b),
                "leg-twist" => p.leg_twist = [a, b],
                "knee" => p.knee = [a, b],
                "ankle" => p.ankle = [a, b],
                "eyes" => p.eyes = [a, b],
                _ => {}
            }
        }
        m.livery.open_once = c.get("livery").map(PathBuf::from);
        m.livery.info_once = c.get("livery-info").map(PathBuf::from);
        // the Liveries panel, and scripted steps in it (checks without a mouse)
        let pairs = |s: &str| -> Vec<[f32; 2]> { s.split(';').filter_map(|p| p.split_once(',').and_then(|(x, y)| Some([x.trim().parse().ok()?, y.trim().parse().ok()?]))).collect() };
        m.livery.ed.open = c.has("livery-panel");
        m.livery.ed.picker_open = c.has("livery-picker");
        m.livery.ed.auto_select = c.get("livery-select").and_then(|s| s.parse().ok());
        m.livery.ed.auto_add = c.get("livery-add").map(|s| s.split(',').map(str::to_string).collect()).unwrap_or_default();
        m.livery.ed.auto_click = c.get("livery-click").map(pairs).unwrap_or_default();
        m.livery.ed.auto_flat = c.has("livery-flat");
        m.livery.ed.auto_from = c.get("livery-from").and_then(crate::livery::Side::parse);
        m.livery.ed.auto_drag = c.get("livery-drag").map(pairs).and_then(|v| v.first().copied());
        m.livery.ed.auto_save = c.has("livery-save");
        m.livery.ed.auto_undo = c.get("livery-undo").and_then(|s| s.parse().ok()).unwrap_or(0);
        m.livery.ed.auto_redo = c.get("livery-redo").and_then(|s| s.parse().ok()).unwrap_or(0);
        m.livery.ed.auto_export = c.get("livery-export").map(PathBuf::from);
        m.livery.ed.auto_brand = c.get("livery-brand").map(str::to_string);
        if let Some(t) = c.get("livery-tool") {
            m.livery.ed.tool = match t {
                "zones" => crate::livery_ui::Tool::Zones,
                "move" => crate::livery_ui::Tool::Move,
                _ => crate::livery_ui::Tool::None,
            };
        }
        m.show_skeleton = c.has("skeleton");
        m.show_normals = c.has("normals");
        m.decal_bias = !c.has("no-decal-bias");
        m.wheel_spin = c.f("spin").unwrap_or(0.0);
        m.door_open = c.f("door").unwrap_or(0.0);
        // --panels-off door_dside_f,window_lf_mover,boot: panels left shut
        m.panels_off = c.get("panels-off").map(|s| s.split(',').map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()).collect()).unwrap_or_default();
        m.roof_down = c.has("roof-down");
        m.roof_fold = c.f("roof").unwrap_or(0.0);
        m.clip_pos_all = c.f("clips").unwrap_or(0.0);
        m.bonnet_open = c.f("bonnet").unwrap_or(0.0);
        m.steer = c.f("steer").unwrap_or(0.0);
        m.cfg_request = c.u("config").map(|v| v as usize);
        m.brake_heat = c.f("brake-glow").unwrap_or(0.0);
        m.windows_down = c.f("windows").unwrap_or(0.0);
        m.rotor_speed = c.f("rotor").unwrap_or(0.0).clamp(0.0, 1.0);
        m.gear_up = c.f("gear-up").unwrap_or(0.0).clamp(0.0, 1.0);
        m.flaps = c.f("flaps").unwrap_or(0.0).to_radians();
        m.ailerons = c.f("ailerons").unwrap_or(0.0).to_radians();
        m.elevators = c.f("elevators").unwrap_or(0.0).to_radians();
        m.rudder = c.f("rudder").unwrap_or(0.0).to_radians();
        m.airbrakes = c.f("airbrakes").unwrap_or(0.0).to_radians();
        m.siren = c.f("siren").unwrap_or(0.0) as usize;
        m.lamps = c.get("lights").map(model_view::Lamps::parse).unwrap_or_default();
        m.boot_open = c.f("boot").unwrap_or(0.0);
        if let Some(v) = c.f("yaw") {
            m.cam.yaw = v;
        }
        if let Some(v) = c.f("pitch") {
            m.cam.pitch = v;
        }
        m.zoom_after_load = c.f("zoom");
        // --skin-detail off: ped skin without the engine detail (also SIXNG_SKIN_DETAIL=0)
        if let Some(v) = c.get("skin-detail") {
            m.look.skin_detail = !matches!(v.to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no");
        }
        // --body <weight>,<muscle>[,<breasts>,<butt>] (-1..1, 0..1, -1..1,
        // 0..1; missing values are 0) or a --body-shape spec
        // (gcweightbelly=0.5,gcbutt=1,...): body shape of characters, kept
        // instead of the outfit's own preset
        if let Some(v) = c.get("body") {
            if v.contains('=') {
                match sixng_core::bodyshape::parse_spec(v) {
                    Ok(c) => m.set_body_shape(model_view::body_from(&c)),
                    Err(e) => eprintln!("--body: {e}"),
                }
            } else {
                let v: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if !v.is_empty() {
                    let at = |k: usize, lo: f32| v.get(k).copied().unwrap_or(0.0).clamp(lo, 1.0);
                    let mut s = model_view::NEUTRAL_BODY;
                    s[..12].fill(at(0, -1.0));
                    s[12..24].fill(at(1, 0.0));
                    s[25] = at(2, -1.0);
                    s[24] = at(3, 0.0);
                    m.set_body_shape(s);
                }
            }
        }
        if let Some(q) = c.get("model") {
            self.tab = Tab::Model;
            let lod = c.u("lod").unwrap_or(0) as usize;
            m.open(q, lod, ctx);
            m.auto.then = c.get("then").map(str::to_string);
        }
        if c.has("no-picker") {
            m.show_picker = false;
        }
        if c.has("full-set") {
            ped_parts::OPEN.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(s) = c.get("picker-search") {
            m.picker.search = s.to_string();
        }
        if let Some(s) = c.get("picker-cat") {
            m.picker.set_cat(s);
        }
        if let Some(p) = c.get("window-screenshot") {
            // whole window (picker and panels), not just the 3D view
            self.shot = Some((PathBuf::from(p), 0, c.has("exit")));
        } else if let Some(p) = c.get("screenshot") {
            m.auto.screenshot = Some(PathBuf::from(p));
            m.auto.exit = c.has("exit");
        }
    }

    fn preview_error(&mut self, e: String) {
        if let Preview::Textures { json, .. } = &mut self.preview {
            *json = format!("texture decode error: {e}\n\n{json}");
        }
    }
}

/// Name of the platform file manager, for button labels.
pub const FILE_MANAGER: &str = if cfg!(windows) {
    "Explorer"
} else if cfg!(target_os = "macos") {
    "Finder"
} else {
    "file manager"
};

/// Open a file or folder with the platform's default handler.
pub fn open_path(p: &std::path::Path) {
    let cmd = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd).arg(p).spawn();
}

/// Show a file selected in the file manager (Linux: open its folder).
pub fn reveal(p: &std::path::Path) {
    let _ = if cfg!(windows) {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", p.display()))
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg("-R").arg(p).spawn()
    } else {
        std::process::Command::new("xdg-open")
            .arg(p.parent().unwrap_or(p))
            .spawn()
    };
}

/// The SixNG banner (logo) as a texture, loaded once.
fn banner(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("sixng_banner");
    if let Some(h) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return h;
    }
    let png = include_bytes!("../../../assets/logo/sixng_banner_640.png");
    let ci = match image::load_from_memory(png) {
        Ok(img) => {
            let img = img.to_rgba8();
            let (w, h) = img.dimensions();
            egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw())
        }
        Err(_) => egui::ColorImage::new([1, 1], vec![egui::Color32::TRANSPARENT]),
    };
    let h = ctx.load_texture("sixng_banner", ci, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, h.clone()));
    h
}

fn human(n: u64) -> String {
    if n >= 10 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// Resolve the first dropped file or folder that points to an openable `.glb`:
/// - a `.glb` file directly,
/// - a `model.json` file whose directory contains `model.glb`, or
/// - a directory containing `model.glb` (or another `.glb` file).
pub(crate) fn dropped_glb_path(paths: &[PathBuf]) -> Option<PathBuf> {
    for p in paths {
        if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
            return Some(p.clone());
        }
        if p.is_file()
            && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("model.json"))
        {
            if let Some(m) = p.parent().map(|d| d.join("model.glb")).filter(|m| m.is_file()) {
                return Some(m);
            }
        }
        if p.is_dir() {
            let primary = p.join("model.glb");
            if primary.is_file() {
                return Some(primary);
            }
            if let Ok(rd) = std::fs::read_dir(p) {
                let mut glbs: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|c| c.is_file() && c.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("glb")))
                    .collect();
                glbs.sort();
                if let Some(first) = glbs.into_iter().next() {
                    return Some(first);
                }
            }
        }
    }
    None
}

#[allow(dead_code)]
fn unused(_: Filter) {}

#[cfg(test)]
mod drop_tests {
    use super::*;

    #[test]
    fn resolves_dropped_glb_model_json_and_export_dirs() {
        assert_eq!(dropped_glb_path(&[]), None);
        assert_eq!(dropped_glb_path(&[PathBuf::from("notes.txt")]), None);
        assert_eq!(
            dropped_glb_path(&[PathBuf::from("readme.md"), PathBuf::from("car.GLB")]),
            Some(PathBuf::from("car.GLB"))
        );

        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("sixng-drop-test-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mglb = dir.join("model.glb");
        let mjson = dir.join("model.json");
        std::fs::write(&mglb, b"glTF").unwrap();
        std::fs::write(&mjson, b"{}").unwrap();

        assert_eq!(dropped_glb_path(&[dir.clone()]), Some(mglb.clone()));
        assert_eq!(dropped_glb_path(&[mjson]), Some(mglb.clone()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_work_ignores_stale_or_deleted_portable_release_folder() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("sixng-work-test-{stamp}"));
        let new_release = root.join("SixNG-v0.19.2");
        let old_release = root.join("SixNG-v0.4.0");
        std::fs::create_dir_all(&new_release).unwrap();

        // 1. Deleted old portable folder: neither saved work nor its parent exists.
        let dead_old = old_release.join("work");
        let got = resolve_default_work(
            None,
            Some(dead_old.display().to_string()),
            Some(&new_release),
            None,
        );
        assert_eq!(got, new_release.join("work").display().to_string());

        // 2. Old release folder still exists, but its `work` subfolder was deleted.
        std::fs::create_dir_all(&old_release).unwrap();
        let got_deleted_work = resolve_default_work(
            None,
            Some(dead_old.display().to_string()),
            Some(&new_release),
            None,
        );
        assert_eq!(got_deleted_work, new_release.join("work").display().to_string());

        // 3. Existing shared custom work dir is preserved.
        let custom = root.join("custom_work");
        std::fs::create_dir_all(&custom).unwrap();
        let got_custom = resolve_default_work(
            None,
            Some(custom.display().to_string()),
            Some(&new_release),
            None,
        );
        assert_eq!(got_custom, custom.display().to_string());

        // 4. Empty resurrected old work dir (no `index`) yields to a populated
        //    current portable `work/index`.
        std::fs::create_dir_all(&dead_old).unwrap();
        std::fs::create_dir_all(new_release.join("work").join("index")).unwrap();
        let got_populated = resolve_default_work(
            None,
            Some(dead_old.display().to_string()),
            Some(&new_release),
            None,
        );
        assert_eq!(got_populated, new_release.join("work").display().to_string());

        // 5. Explicit SIXNG_WORK env always wins even if not yet created.
        let env_custom = root.join("env_work");
        let got_env = resolve_default_work(
            Some(env_custom.display().to_string()),
            Some(custom.display().to_string()),
            Some(&new_release),
            None,
        );
        assert_eq!(got_env, env_custom.display().to_string());

        // 6. Path comparison ignores trailing slashes / dot segments.
        assert!(same_path(
            &new_release.join("work"),
            &new_release.join(".").join("work"),
        ));

        std::fs::remove_dir_all(&root).unwrap();
    }
}

const ARCHIVES_PANEL_MIN: f32 = 220.0;
const ARCHIVES_PANEL_DEFAULT: f32 = 360.0;
const ARCHIVES_PANEL_MAX: f32 = 720.0;

/// One row in the Archives left panel: pins the `Index` action button on the
/// right edge when unindexed and truncates long archive paths inside the
/// remaining width so dragging the panel border works across the full size
/// range without clipping `Index`.
fn archive_row_ui(
    ui: &mut egui::Ui,
    id: &str,
    size: u64,
    selected: bool,
    indexed: bool,
) -> (bool, bool) {
    let mut open_clicked = false;
    let mut index_clicked = false;
    let label = format!("{id} ({:.1} GB)", size as f64 / 1e9);
    let txt = if indexed {
        label
    } else {
        format!("○ {label}")
    };
    let row_h = ui.spacing().interact_size.y;
    let row_w = ui.available_width();
    ui.allocate_ui_with_layout(
        egui::vec2(row_w, row_h),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if !indexed && ui.small_button("Index").clicked() {
                index_clicked = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let r = ui
                    .add(egui::Button::selectable(selected, txt).truncate())
                    .on_hover_text(format!("{id} ({:.2} GB)", size as f64 / 1e9));
                if r.clicked() {
                    open_clicked = true;
                }
            });
        },
    );
    (open_clicked, index_clicked)
}

#[cfg(test)]
mod gpu_loss_tests {
    use super::*;
    use eframe::egui_wgpu::wgpu;

    fn err() -> wgpu::Error {
        wgpu::Error::Validation { source: "buffer has been destroyed".into(), description: "unmap".into() }
    }

    #[test]
    fn gpu_errors_panic_until_the_device_is_lost() {
        // one test: GPU_LOST is process-wide
        assert!(std::panic::catch_unwind(|| gpu_error(err())).is_err());
        GPU_LOST.store(true, std::sync::atomic::Ordering::Release);
        gpu_error(err());
        gpu_error(err());
    }

    #[test]
    fn archives_panel_allows_full_resize_and_keeps_index_button_inside_width() {
        assert!(ARCHIVES_PANEL_MIN < ARCHIVES_PANEL_DEFAULT);
        assert!(ARCHIVES_PANEL_DEFAULT < ARCHIVES_PANEL_MAX);
        assert!(ARCHIVES_PANEL_MAX >= 600.0);

        let ctx = egui::Context::default();
        let rows = [
            ("pack/content_pack_long_name_000/content_pack_long_name_000.rpf", 12_300_000_000u64, false),
            ("pack/shared_subpack_example_001/shared_subpack_example_001.rpf", 800_000_000u64, false),
            ("levels.rpf", 42_000_000_000u64, true),
        ];

        for target_w in [ARCHIVES_PANEL_MIN, ARCHIVES_PANEL_DEFAULT, 600.0] {
            let mut panel_rect = egui::Rect::NOTHING;
            let mut row_ys = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1920.0, 1080.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let resp = egui::Panel::left(format!("archives_test_{target_w}"))
                    .resizable(true)
                    .default_size(target_w)
                    .size_range(ARCHIVES_PANEL_MIN..=ARCHIVES_PANEL_MAX)
                    .show(ui, |ui| {
                        ui.heading("Archives");
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for (idx, &(id, sz, indexed)) in rows.iter().enumerate() {
                                    let before_y = ui.cursor().min.y;
                                    archive_row_ui(ui, id, sz, idx == 0, indexed);
                                    row_ys.push(before_y);
                                }
                            });
                    });
                panel_rect = resp.response.rect;
                egui::CentralPanel::default().show(ui, |_ui| {});
            });
            out.textures_delta.clear();
            // Long archive paths must not force the panel wider than requested,
            // so dragging narrower or wider works cleanly across the whole range.
            assert!(
                (panel_rect.width() - target_w).abs() <= 16.0,
                "panel width {:.1} drifted from target {:.1}",
                panel_rect.width(),
                target_w
            );
            // Rows stack top-down cleanly without vertical centering distortion.
            assert_eq!(row_ys.len(), 3);
            assert!(row_ys[1] > row_ys[0] && row_ys[2] > row_ys[1], "{row_ys:?}");
            assert!(row_ys[2] - row_ys[0] < 120.0, "rows unexpectedly stretched: {row_ys:?}");
        }
    }

    #[test]
    fn app_settings_persists_export_bake_res_and_tex_override_round_trip() {
        let s = AppSettings {
            game: Some("/game".into()),
            work: Some("/work".into()),
            out: Some("/out".into()),
            thumb_budget_mb: Some(512),
            setup_done: true,
            update_mode: updater::UpdateMode::Off,
            updates_prompted: true,
            export_bake_res: 4,
            export_bake_detail: false,
            tex_override: Some("/upscaled/textures".into()),
            gpu_backend: "vulkan".into(),
        };
        let raw = serde_json::to_vec(&s).expect("serialize AppSettings");
        let parsed: AppSettings = serde_json::from_slice(&raw).expect("deserialize AppSettings");
        assert_eq!(parsed.export_bake_res, 4);
        assert!(!parsed.export_bake_detail);
        assert_eq!(parsed.tex_override.as_deref(), Some("/upscaled/textures"));
        assert_eq!(parsed.gpu_backend, "vulkan");

        // Legacy settings JSON without the new fields defaults cleanly (`export_bake_detail == true`, `gpu_backend == ""`).
        let legacy: AppSettings = serde_json::from_str(r#"{"game":"/game","setup_done":true}"#)
            .expect("deserialize legacy AppSettings");
        assert_eq!(legacy.export_bake_res, 0);
        assert!(legacy.export_bake_detail);
        assert_eq!(legacy.tex_override, None);
        assert_eq!(legacy.gpu_backend, "");
        assert!(AppSettings::default().export_bake_detail);
        assert_eq!(AppSettings::default().gpu_backend, "");
    }

    #[test]
    fn wgpu_backend_resolution_precedence_and_windows_dx12_default() {
        use eframe::egui_wgpu::wgpu::Backends;

        assert_eq!(normalize_gpu_backend(""), "");
        assert_eq!(normalize_gpu_backend("auto"), "");
        assert_eq!(normalize_gpu_backend("DirectX 12"), "dx12");
        assert_eq!(normalize_gpu_backend("D3D12"), "dx12");
        assert_eq!(normalize_gpu_backend("VK"), "vulkan");
        assert_eq!(normalize_gpu_backend("Metal"), "metal");
        assert_eq!(normalize_gpu_backend("OpenGL"), "gl");
        assert_eq!(normalize_gpu_backend("unknown_backend"), "");

        // 1. Platform defaults: Windows with DX12 HW -> DX12; Windows without DX12 HW -> PRIMARY | GL; non-Windows -> PRIMARY | GL.
        assert_eq!(
            resolve_wgpu_backends(None, None, None, true, true),
            Backends::DX12
        );
        assert_eq!(
            resolve_wgpu_backends(None, None, None, true, false),
            Backends::PRIMARY | Backends::GL
        );
        assert_eq!(
            resolve_wgpu_backends(None, None, None, false, false),
            Backends::PRIMARY | Backends::GL
        );

        // 2. AppSettings overrides platform default.
        assert_eq!(
            resolve_wgpu_backends(None, None, Some("vulkan"), true, true),
            Backends::VULKAN
        );
        assert_eq!(
            resolve_wgpu_backends(None, None, Some("dx12"), false, false),
            Backends::DX12
        );

        // 3. CLI `--backend` overrides AppSettings (including `--backend auto` overriding saved `vulkan`).
        assert_eq!(
            resolve_wgpu_backends(None, Some("gl"), Some("vulkan"), true, true),
            Backends::GL
        );
        assert_eq!(
            resolve_wgpu_backends(None, Some("auto"), Some("vulkan"), true, true),
            Backends::DX12
        );

        // 4. `WGPU_BACKEND` env var has highest precedence over CLI, AppSettings, and platform default.
        assert_eq!(
            resolve_wgpu_backends(Some("vulkan"), Some("dx12"), Some("gl"), true, true),
            Backends::VULKAN
        );
        assert_eq!(
            resolve_wgpu_backends(Some("dx12,vulkan"), Some("gl"), Some("gl"), true, true),
            Backends::DX12 | Backends::VULKAN
        );
    }

    #[test]
    fn windows_amd_vulkan_requires_explicit_opt_in_for_experimental_ray_query() {
        use eframe::egui_wgpu::wgpu::Backend;
        const AMD: u32 = 0x1002;
        const NVIDIA: u32 = 0x10DE;

        // Windows + AMD + Vulkan defaults OFF (falls back safely to CSM) unless explicitly opted in.
        assert!(!allow_experimental_ray_query(true, Backend::Vulkan, AMD, None));
        assert!(!allow_experimental_ray_query(true, Backend::Vulkan, AMD, Some("")));
        assert!(!allow_experimental_ray_query(true, Backend::Vulkan, AMD, Some("0")));
        assert!(allow_experimental_ray_query(true, Backend::Vulkan, AMD, Some("1")));
        assert!(allow_experimental_ray_query(true, Backend::Vulkan, AMD, Some("true")));
        assert!(allow_experimental_ray_query(true, Backend::Vulkan, AMD, Some("ON")));

        // Windows + NVIDIA + Vulkan, Windows + AMD + DX12, and Linux + AMD + Vulkan keep default ON unless explicitly disabled.
        assert!(allow_experimental_ray_query(true, Backend::Vulkan, NVIDIA, None));
        assert!(allow_experimental_ray_query(true, Backend::Dx12, AMD, None));
        assert!(allow_experimental_ray_query(false, Backend::Vulkan, AMD, None));
        assert!(!allow_experimental_ray_query(true, Backend::Vulkan, NVIDIA, Some("0")));
        assert!(!allow_experimental_ray_query(false, Backend::Vulkan, AMD, Some("false")));
        assert!(!allow_experimental_ray_query(true, Backend::Metal, 0x106B, Some("off")));
    }
}
