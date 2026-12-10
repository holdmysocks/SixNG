//! Opt-in self-updater for `sixng-gui`.
//!
//! Strictly offline by default (`UpdateMode::Off`): no network calls happen
//! unless the user explicitly opts in or clicks "Check now".
//!
//! Security guarantees:
//! - Strict HTTPS host allowlist (`api.github.com`, `github.com`,
//!   `objects.githubusercontent.com`, `release-assets.githubusercontent.com`)
//!   enforced on the initial URL and on every manual redirect hop.
//! - Mandatory SHA-256 verification before archive extraction (from GitHub's
//!   `asset.digest` field or the release notes' `SHA-256` line).
//! - Safe archive extraction rejecting `..`, absolute/prefix paths, zip bombs,
//!   and escaping symlinks.
//! - Pure native atomic binary/bundle swap + relaunch (no helper scripts).
//! - Never touches user data (`work/`, `out/`, `sixng-settings.json`).

use anyhow::{anyhow, bail, Context, Result};
use eframe::egui;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// GitHub repository owner/name used for release checks.
pub const REPO_SLUG: &str = "holdmysocks/SixNG";
/// Public releases page URL (safe to open in a browser).
pub const RELEASES_PAGE_URL: &str = "https://github.com/holdmysocks/SixNG/releases";
/// GitHub Releases API endpoint for the latest stable release.
const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/holdmysocks/SixNG/releases/latest";

/// Strict allowlist of HTTPS hosts permitted for update checks, downloads, and
/// browser links.
const ALLOWED_HTTPS_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Maximum number of HTTP redirects followed manually (every hop validated).
const MAX_REDIRECTS: usize = 5;
/// Hard ceiling on downloaded archive size (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// Hard ceiling on total extracted bytes (1 GiB).
const MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;
/// Hard ceiling on extracted entry count.
const MAX_EXTRACTED_FILES: usize = 4096;

/// Prefix for staging directories placed inside the install root.
const STAGING_DIR_PREFIX: &str = ".sixng-update-staging-";

/// Documentation files shipped in release archives alongside the binaries.
const RELEASE_DOC_FILES: &[&str] = &[
    "LICENSE",
    "README.md",
    "THIRD_PARTY_NOTICES.md",
    "RUST_DEPENDENCIES.txt",
];

/// Persisted user preference for automatic update checks.
#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum UpdateMode {
    /// Completely offline — never contact GitHub automatically (default).
    #[default]
    Off,
    /// Check once on startup and show a banner when a newer stable release exists.
    Notify,
    /// Check on startup, download and verify in the background, and prompt to restart.
    AutoDownload,
}

impl UpdateMode {
    pub fn label(self) -> &'static str {
        match self {
            UpdateMode::Off => "Off (stay offline)",
            UpdateMode::Notify => "Notify me about new releases",
            UpdateMode::AutoDownload => "Auto-download & stage (restart when ready)",
        }
    }
}

/// Verified metadata for a newer stable GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: (u32, u32, u32),
    pub asset_name: String,
    pub download_url: String,
    pub sha256: String,
    pub release_url: String,
    pub size: u64,
}

/// Live state of the background updater thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_version: String,
    },
    Available(ReleaseInfo),
    Downloading {
        version: String,
        bytes_done: u64,
        bytes_total: Option<u64>,
    },
    ReadyToRestart {
        version: String,
        staged_dir: PathBuf,
        release_url: String,
    },
    Error(String),
}

/// Thread-safe handle owned by `App`.
pub struct Updater {
    state: Arc<Mutex<UpdateState>>,
    /// Guard against overlapping background check/download threads.
    busy: Arc<Mutex<bool>>,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(UpdateState::Idle)),
            busy: Arc::new(Mutex::new(false)),
        }
    }

    pub fn state(&self) -> UpdateState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_busy(&self) -> bool {
        *self.busy.lock().unwrap()
    }

    /// Spawn a background release check. If `auto_download` is true and self-replace
    /// is permitted in the current install directory, automatically downloads,
    /// verifies SHA-256, and stages the update.
    pub fn check_now(&self, auto_download: bool, ctx: egui::Context) {
        {
            let mut busy = self.busy.lock().unwrap();
            if *busy {
                return;
            }
            *busy = true;
        }
        *self.state.lock().unwrap() = UpdateState::Checking;
        ctx.request_repaint();

        let state = self.state.clone();
        let busy = self.busy.clone();
        std::thread::spawn(move || {
            let result = check_latest_release_sync(current_version());
            match result {
                Ok(CheckOutcome::UpToDate(ver)) => {
                    *state.lock().unwrap() = UpdateState::UpToDate {
                        checked_version: ver,
                    };
                }
                Ok(CheckOutcome::Available(info)) => {
                    if auto_download && can_self_replace_current().is_ok() {
                        download_and_stage_worker(info, &state, &ctx);
                    } else {
                        *state.lock().unwrap() = UpdateState::Available(info);
                    }
                }
                Err(e) => {
                    *state.lock().unwrap() = UpdateState::Error(format!("{e:#}"));
                }
            }
            *busy.lock().unwrap() = false;
            ctx.request_repaint();
        });
    }

    /// Download, SHA-256 verify, and stage a previously discovered release.
    pub fn download_release(&self, info: ReleaseInfo, ctx: egui::Context) {
        {
            let mut busy = self.busy.lock().unwrap();
            if *busy {
                return;
            }
            *busy = true;
        }
        *self.state.lock().unwrap() = UpdateState::Downloading {
            version: info.tag.clone(),
            bytes_done: 0,
            bytes_total: (info.size > 0).then_some(info.size),
        };
        ctx.request_repaint();

        let state = self.state.clone();
        let busy = self.busy.clone();
        std::thread::spawn(move || {
            download_and_stage_worker(info, &state, &ctx);
            *busy.lock().unwrap() = false;
            ctx.request_repaint();
        });
    }

    /// Atomically swap the staged binaries/bundle into the current installation
    /// directory and launch the updated `sixng-gui`. On `Ok(())`, the caller
    /// should close the current window immediately.
    pub fn apply_and_relaunch(&self, staged_dir: &Path) -> Result<()> {
        let exe = std::env::current_exe().context("cannot determine current executable path")?;
        if is_cargo_dev_build(&exe) {
            bail!(
                "Self-update is disabled when running from a Cargo build directory. \
                 Download the release archive manually instead."
            );
        }
        let target = detect_install_target(&exe)?;
        apply_staged_update(&target, staged_dir)?;
        spawn_relaunched(&target)?;
        Ok(())
    }
}

/// Current crate version as `(major, minor, patch)`.
pub fn current_version() -> (u32, u32, u32) {
    parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

/// Current crate version string with leading `v` (e.g. `"v0.35.0"`).
pub fn current_version_tag() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// Clean up leftover `.old` binaries/bundles and stale `.sixng-update-staging-*`
/// directories left behind by a previous self-update. Called early on startup;
/// never fails or blocks app launch.
pub fn cleanup_old_binaries() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    cleanup_dir_artifacts(exe_dir);
    if let Some(app_bundle) = find_macos_app_bundle(&exe) {
        if let Some(parent) = app_bundle.parent() {
            cleanup_dir_artifacts(parent);
        }
    }
}

fn cleanup_dir_artifacts(dir: &Path) {
    for name in [
        "sixng-gui.exe.old",
        "sixng.exe.old",
        "sixng-gui.old",
        "sixng.old",
    ] {
        let p = dir.join(name);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    let old_app = dir.join("SixNG.app.old");
    if old_app.exists() {
        let _ = fs::remove_dir_all(&old_app);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(STAGING_DIR_PREFIX) {
                let p = entry.path();
                if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
}

/// Parse a strict stable SemVer tag (`v0.37.0` or `0.37.0`).
/// Rejects prerelease suffixes (`-rc1`, `-beta.1`), build metadata, or garbage.
pub fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let s = tag.trim();
    let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    let mut parts = s.split('.');
    let major = parse_decimal_u32(parts.next()?)?;
    let minor = parse_decimal_u32(parts.next()?)?;
    let patch = parse_decimal_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_decimal_u32(part: &str) -> Option<u32> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u32>().ok()
}

/// True iff `candidate` is strictly newer than `current` (never downgrades).
pub fn is_newer(candidate: (u32, u32, u32), current: (u32, u32, u32)) -> bool {
    candidate > current
}

/// Strict HTTPS host allowlist check.
/// Rejects non-HTTPS schemes, userinfo (`@`), non-default ports, and any host
/// outside [`ALLOWED_HTTPS_HOSTS`].
pub fn validate_https_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.len() < 8 || !trimmed[..8].eq_ignore_ascii_case("https://") {
        bail!("Refusing non-HTTPS URL: {trimmed}");
    }
    let rest = &trimmed[8..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        bail!("Refusing URL with empty host: {trimmed}");
    }
    if authority.contains('@') || authority.contains(':') || authority.contains('\\') {
        bail!("Refusing URL with userinfo, port, or backslash in host: {trimmed}");
    }
    let host = authority.to_ascii_lowercase();
    if !ALLOWED_HTTPS_HOSTS.contains(&host.as_str()) {
        bail!("Refusing URL outside GitHub release host allowlist ({host})");
    }
    Ok(())
}

/// Expected release archive filename for the current target platform.
pub fn platform_asset_name(tag: &str) -> String {
    if cfg!(windows) {
        format!("SixNG-{tag}-windows-x64.zip")
    } else if cfg!(target_os = "macos") {
        format!("SixNG-{tag}-macos-universal.tar.gz")
    } else {
        format!("SixNG-{tag}-linux-x64.tar.gz")
    }
}

/// Validate a 64-character hexadecimal SHA-256 digest and normalize to lowercase.
fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let hex = raw.trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extract the expected SHA-256 hex digest for `asset_name`.
///
/// Order of precedence:
/// 1. GitHub Releases API `asset.digest` field (`"sha256:<64-hex>"`).
/// 2. Release body line matching ``SHA-256 `<asset_name>`: `<64-hex>` ``
///    (emitted by `.github/workflows/release.yml`).
pub fn extract_sha256(
    asset_digest: Option<&str>,
    release_body: &str,
    asset_name: &str,
) -> Option<String> {
    if let Some(d) = asset_digest {
        let trimmed = d.trim();
        let hex = trimmed
            .strip_prefix("sha256:")
            .or_else(|| trimmed.strip_prefix("SHA256:"))
            .unwrap_or(trimmed);
        if let Some(norm) = normalize_sha256_hex(hex) {
            return Some(norm);
        }
    }

    // Fallback: parse lines from release body (exact release.yml format and mild variants).
    let asset_lower = asset_name.to_ascii_lowercase();
    for line in release_body.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(pos) = lower.find(&asset_lower) else {
            continue;
        };
        // Check that this line is a SHA-256 line referencing this asset.
        if !lower.contains("sha-256") && !lower.contains("sha256") {
            continue;
        }
        let after = &trimmed[pos + asset_lower.len()..];
        // Strip optional closing backtick, colon, whitespace, and opening backtick.
        let after = after.trim_start_matches(['`', ' ', '\t', ':']);
        let token = after
            .split(|c: char| c == '`' || c.is_whitespace() || c == ',' || c == ';')
            .next()
            .unwrap_or("");
        if let Some(norm) = normalize_sha256_hex(token) {
            return Some(norm);
        }
    }

    None
}

/// Detect whether `exe_path` looks like a Cargo developer build (`target/debug` or
/// `target/release` inside a Cargo workspace/package) so self-replace does not
/// clobber a developer's target directory.
pub fn is_cargo_dev_build(exe_path: &Path) -> bool {
    let Some(profile_dir) = exe_path.parent() else {
        return false;
    };
    let profile_name = profile_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !matches!(profile_name, "debug" | "release") {
        return false;
    }
    let Some(target_dir) = profile_dir.parent() else {
        return false;
    };
    // Match `<repo>/target/{debug,release}` or `<repo>/target/<triple>/{debug,release}`
    // where a `Cargo.toml` sits beside `target/`.
    let mut candidate_roots = Vec::new();
    if target_dir.file_name().and_then(|n| n.to_str()) == Some("target") {
        if let Some(root) = target_dir.parent() {
            candidate_roots.push(root);
        }
    } else if let Some(maybe_target) = target_dir.parent() {
        if maybe_target.file_name().and_then(|n| n.to_str()) == Some("target") {
            if let Some(root) = maybe_target.parent() {
                candidate_roots.push(root);
            }
        }
    }
    // Also detect external `CARGO_TARGET_DIR` layouts that contain `.rustc_info.json`
    // or `CACHEDIR.TAG` in the parent target directory.
    if target_dir.join(".rustc_info.json").is_file() || target_dir.join("CACHEDIR.TAG").is_file() {
        return true;
    }
    candidate_roots
        .into_iter()
        .any(|root| root.join("Cargo.toml").is_file())
}

/// Check whether `install_dir` is writable by creating and deleting a tiny probe file.
pub fn check_install_writable(install_dir: &Path) -> Result<()> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = install_dir.join(format!(
        ".sixng-write-probe-{}-{stamp}",
        std::process::id()
    ));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(anyhow!(
            "Install folder '{}' is not writable ({e}). \
             Move SixNG to a writable folder or download the release manually.",
            install_dir.display()
        )),
    }
}

/// Returns `Ok(())` if the current process can safely self-replace its installation.
pub fn can_self_replace_current() -> Result<()> {
    let exe = std::env::current_exe().context("cannot locate current executable")?;
    if is_cargo_dev_build(&exe) {
        bail!("Running from a Cargo build directory (self-replace disabled).");
    }
    let target = detect_install_target(&exe)?;
    check_install_writable(target.writable_root())
}

/// Detect `<parent>/SixNG.app` when running from `<parent>/SixNG.app/Contents/MacOS/<bin>`.
pub fn find_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    let ext = app_dir.extension().and_then(|e| e.to_str())?;
    if ext.eq_ignore_ascii_case("app") {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
enum InstallTarget {
    WindowsDir {
        dir: PathBuf,
        gui_exe: PathBuf,
    },
    LinuxDir {
        dir: PathBuf,
        gui_exe: PathBuf,
    },
    MacosApp {
        parent_dir: PathBuf,
        app_path: PathBuf,
    },
    MacosStandalone {
        dir: PathBuf,
        gui_exe: PathBuf,
    },
}

impl InstallTarget {
    fn writable_root(&self) -> &Path {
        match self {
            InstallTarget::WindowsDir { dir, .. }
            | InstallTarget::LinuxDir { dir, .. }
            | InstallTarget::MacosStandalone { dir, .. } => dir,
            InstallTarget::MacosApp { parent_dir, .. } => parent_dir,
        }
    }
}

fn detect_install_target(exe_path: &Path) -> Result<InstallTarget> {
    let dir = exe_path
        .parent()
        .ok_or_else(|| anyhow!("executable has no parent directory"))?
        .to_path_buf();
    if cfg!(windows) {
        Ok(InstallTarget::WindowsDir {
            dir,
            gui_exe: exe_path.to_path_buf(),
        })
    } else if cfg!(target_os = "macos") {
        if let Some(app_path) = find_macos_app_bundle(exe_path) {
            let parent_dir = app_path
                .parent()
                .ok_or_else(|| anyhow!("app bundle has no parent directory"))?
                .to_path_buf();
            Ok(InstallTarget::MacosApp {
                parent_dir,
                app_path,
            })
        } else {
            Ok(InstallTarget::MacosStandalone {
                dir,
                gui_exe: exe_path.to_path_buf(),
            })
        }
    } else {
        Ok(InstallTarget::LinuxDir {
            dir,
            gui_exe: exe_path.to_path_buf(),
        })
    }
}

// ---------------------------------------------------------------------------
// GitHub Releases API check & streaming download
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize, Debug)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum CheckOutcome {
    UpToDate(String),
    Available(ReleaseInfo),
}

fn build_http_agent() -> ureq::Agent {
    // `ring` is chosen intentionally over `aws-lc-rs` so Windows, Linux, and
    // macOS Universal cross-compile with zero OpenSSL/CMake/NASM dependencies.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn user_agent() -> String {
    format!("SixNG-Extractor/{}", env!("CARGO_PKG_VERSION"))
}

/// Perform an HTTP GET while validating the initial URL and every redirect hop
/// against [`validate_https_url`].
fn get_with_host_allowlist(
    agent: &ureq::Agent,
    initial_url: &str,
    accept: Option<&str>,
) -> Result<ureq::http::Response<ureq::Body>> {
    let mut url = initial_url.to_string();
    for _hop in 0..=MAX_REDIRECTS {
        validate_https_url(&url)?;
        let mut req = agent.get(&url).header("User-Agent", &user_agent());
        if let Some(a) = accept {
            req = req.header("Accept", a);
        }
        let resp = req
            .call()
            .with_context(|| format!("network request failed for {url}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("HTTP {status} redirect without Location header"))?;
            validate_https_url(loc)?;
            url = loc.to_string();
            continue;
        }
        if !(200..300).contains(&status) {
            bail!("GitHub returned HTTP {status} for {url}");
        }
        return Ok(resp);
    }
    bail!("Too many redirects (>{MAX_REDIRECTS}) while fetching {initial_url}");
}

fn evaluate_release(
    rel: &GhRelease,
    current: (u32, u32, u32),
    wanted_asset: &str,
) -> Result<CheckOutcome> {
    if rel.draft || rel.prerelease {
        return Ok(CheckOutcome::UpToDate(current_version_tag()));
    }
    let Some(candidate) = parse_semver(&rel.tag_name) else {
        return Ok(CheckOutcome::UpToDate(current_version_tag()));
    };
    if !is_newer(candidate, current) {
        return Ok(CheckOutcome::UpToDate(rel.tag_name.clone()));
    }
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name == wanted_asset)
        .or_else(|| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(wanted_asset)))
        .ok_or_else(|| {
            anyhow!(
                "Release {} does not include expected asset '{}'.",
                rel.tag_name,
                wanted_asset
            )
        })?;
    validate_https_url(&asset.browser_download_url)?;
    let release_url = if rel.html_url.is_empty() {
        RELEASES_PAGE_URL.to_string()
    } else {
        validate_https_url(&rel.html_url)?;
        rel.html_url.clone()
    };
    let sha256 = extract_sha256(
        asset.digest.as_deref(),
        rel.body.as_deref().unwrap_or(""),
        &asset.name,
    )
    .ok_or_else(|| {
        anyhow!(
            "Release {} asset '{}' has no verifiable SHA-256 checksum; refusing automatic download.",
            rel.tag_name,
            asset.name
        )
    })?;
    Ok(CheckOutcome::Available(ReleaseInfo {
        tag: rel.tag_name.clone(),
        version: candidate,
        asset_name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        sha256,
        release_url,
        size: asset.size,
    }))
}

fn check_latest_release_sync(current: (u32, u32, u32)) -> Result<CheckOutcome> {
    let agent = build_http_agent();
    let mut resp = get_with_host_allowlist(
        &agent,
        LATEST_RELEASE_API_URL,
        Some("application/vnd.github+json"),
    )?;
    let rel: GhRelease = resp
        .body_mut()
        .read_json()
        .context("failed to parse GitHub latest release JSON")?;
    let wanted = platform_asset_name(&rel.tag_name);
    evaluate_release(&rel, current, &wanted)
}

fn download_and_stage_worker(
    info: ReleaseInfo,
    state: &Arc<Mutex<UpdateState>>,
    ctx: &egui::Context,
) {
    match download_and_stage_sync(&info, state, ctx) {
        Ok(staged_dir) => {
            *state.lock().unwrap() = UpdateState::ReadyToRestart {
                version: info.tag,
                staged_dir,
                release_url: info.release_url,
            };
        }
        Err(e) => {
            *state.lock().unwrap() = UpdateState::Error(format!("{e:#}"));
        }
    }
    ctx.request_repaint();
}

fn download_and_stage_sync(
    info: &ReleaseInfo,
    state: &Arc<Mutex<UpdateState>>,
    ctx: &egui::Context,
) -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot determine current executable path")?;
    if is_cargo_dev_build(&exe) {
        bail!(
            "Running from a Cargo build directory; self-update staging is disabled. \
             Download the release from GitHub manually."
        );
    }
    let target = detect_install_target(&exe)?;
    let root = target.writable_root().to_path_buf();
    check_install_writable(&root)?;

    // Clean any old staging directory before creating a fresh one on the same volume.
    cleanup_dir_artifacts(&root);
    let safe_tag: String = info
        .tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let staging_root = root.join(format!("{STAGING_DIR_PREFIX}{safe_tag}"));
    if staging_root.exists() {
        let _ = fs::remove_dir_all(&staging_root);
    }
    fs::create_dir_all(&staging_root).context("failed to create update staging directory")?;

    let result = (|| -> Result<PathBuf> {
        let archive_path = staging_root.join(&info.asset_name);
        download_verified_archive(info, &archive_path, state, ctx)?;

        let extract_dir = staging_root.join("payload");
        fs::create_dir_all(&extract_dir)?;

        #[cfg(windows)]
        extract_zip_safe(&archive_path, &extract_dir)?;
        #[cfg(not(windows))]
        extract_tar_gz_safe(&archive_path, &extract_dir)?;

        // Delete downloaded archive now that verified contents are extracted.
        let _ = fs::remove_file(&archive_path);

        verify_staged_payload(&target, &extract_dir)?;
        Ok(extract_dir)
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_root);
    }
    result
}

fn download_verified_archive(
    info: &ReleaseInfo,
    dest_path: &Path,
    state: &Arc<Mutex<UpdateState>>,
    ctx: &egui::Context,
) -> Result<()> {
    validate_https_url(&info.download_url)?;
    let agent = build_http_agent();
    let resp = get_with_host_allowlist(&agent, &info.download_url, None)?;
    let content_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| (info.size > 0).then_some(info.size));

    if let Some(len) = content_len {
        if len > MAX_ARCHIVE_BYTES {
            bail!(
                "Refusing download larger than {} MiB ({len} bytes)",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            );
        }
    }

    let mut reader = resp.into_body().into_reader();
    let mut file = File::create(dest_path).context("failed to create temporary archive file")?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut done: u64 = 0;
    let mut last_ui_bytes: u64 = 0;

    loop {
        let n = reader.read(&mut buf).context("download read failed")?;
        if n == 0 {
            break;
        }
        done = done.saturating_add(n as u64);
        if done > MAX_ARCHIVE_BYTES {
            drop(file);
            let _ = fs::remove_file(dest_path);
            bail!(
                "Aborted download exceeding {} MiB limit",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            );
        }
        file.write_all(&buf[..n])
            .context("failed writing temporary archive file")?;
        hasher.update(&buf[..n]);

        if done.saturating_sub(last_ui_bytes) >= 128 * 1024 {
            last_ui_bytes = done;
            *state.lock().unwrap() = UpdateState::Downloading {
                version: info.tag.clone(),
                bytes_done: done,
                bytes_total: content_len,
            };
            ctx.request_repaint();
        }
    }
    file.flush()?;
    drop(file);

    *state.lock().unwrap() = UpdateState::Downloading {
        version: info.tag.clone(),
        bytes_done: done,
        bytes_total: content_len.or(Some(done)),
    };
    ctx.request_repaint();

    let actual = hex_lower(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(&info.sha256) {
        let _ = fs::remove_file(dest_path);
        bail!(
            "SHA-256 verification failed for {} (expected {}, got {}). Temporary download deleted.",
            info.asset_name,
            info.sha256,
            actual
        );
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Safe archive extraction (zip & tar.gz)
// ---------------------------------------------------------------------------

/// Validate a relative path inside an archive and strip an optional top-level
/// `SixNG-*` folder. Rejects `..`, root/prefix components, NUL bytes, and
/// backslashes disguised as path components.
pub fn sanitize_archive_rel_path(raw: &str, strip_top_dir: bool) -> Result<Option<PathBuf>> {
    if raw.contains('\0') {
        bail!("Archive entry contains NUL byte");
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        bail!("Archive entry uses an absolute path: {raw}");
    }
    // Reject Windows drive-letter prefixes like `C:...` even when checked on Unix.
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("Archive entry uses a Windows drive prefix: {raw}");
    }

    let mut clean_parts: Vec<&str> = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| anyhow!("Non-UTF-8 path in archive"))?;
                if !s.is_empty() {
                    clean_parts.push(s);
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Archive entry attempts path traversal: {raw}");
            }
        }
    }
    if clean_parts.is_empty() {
        return Ok(None);
    }
    if strip_top_dir && clean_parts[0].starts_with("SixNG-") {
        clean_parts.remove(0);
    }
    if clean_parts.is_empty() {
        return Ok(None);
    }
    let mut out = PathBuf::new();
    for p in clean_parts {
        out.push(p);
    }
    Ok(Some(out))
}

/// Validate a symlink target so it cannot escape `dest_root`.
/// Absolute targets and relative targets that climb above `dest_root` are rejected.
pub fn validate_symlink_target(link_rel_path: &Path, target_raw: &str) -> Result<PathBuf> {
    if target_raw.is_empty() || target_raw.contains('\0') {
        bail!("Archive symlink has empty or NUL target");
    }
    let normalized = target_raw.replace('\\', "/");
    if normalized.starts_with('/') {
        bail!("Archive symlink has absolute target: {target_raw}");
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("Archive symlink has drive-letter target: {target_raw}");
    }

    // Walk from the symlink's parent directory within the staging root.
    let mut depth: isize = link_rel_path
        .parent()
        .map(|p| {
            p.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count() as isize
        })
        .unwrap_or(0);

    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    bail!(
                        "Archive symlink '{}' escapes extraction root via '{}'",
                        link_rel_path.display(),
                        target_raw
                    );
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                bail!("Archive symlink has forbidden root/prefix target: {target_raw}");
            }
        }
    }

    Ok(PathBuf::from(normalized))
}

/// Safely extract a `.zip` archive into `dest_dir`, stripping a top-level
/// `SixNG-*` directory if present.
#[cfg(any(windows, test))]
pub fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> Result<()> {
    let file = File::open(archive_path).context("failed to open zip archive")?;
    let mut archive = zip::ZipArchive::new(file).context("invalid zip archive")?;

    if archive.len() > MAX_EXTRACTED_FILES {
        bail!("Zip archive contains too many entries ({})", archive.len());
    }

    let mut total_bytes: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.name().to_string();
        let Some(rel) = sanitize_archive_rel_path(&raw_name, true)? else {
            continue;
        };
        let out_path = dest_dir.join(&rel);

        if entry.is_symlink() {
            let mut target = String::new();
            entry.read_to_string(&mut target)?;
            validate_symlink_target(&rel, &target)?;
            // Windows release zips never rely on symlinks; reject/skip safely.
            bail!("Unexpected symlink in Windows zip archive: {raw_name}");
        }

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > MAX_EXTRACTED_BYTES {
                bail!("Extracted archive exceeds size limit");
            }
            out_file.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

/// Safely extract a `.tar.gz` archive into `dest_dir`, stripping a top-level
/// `SixNG-*` directory if present.
#[cfg(any(not(windows), test))]
pub fn extract_tar_gz_safe(archive_path: &Path, dest_dir: &Path) -> Result<()> {
    let file = File::open(archive_path).context("failed to open tar.gz archive")?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);

    let mut total_files: usize = 0;
    let mut total_bytes: u64 = 0;

    for entry_res in archive.entries().context("failed reading tar entries")? {
        let mut entry = entry_res?;
        total_files += 1;
        if total_files > MAX_EXTRACTED_FILES {
            bail!("Archive contains too many entries (>{MAX_EXTRACTED_FILES})");
        }

        let raw_path = entry
            .path()
            .context("invalid tar entry path")?
            .to_string_lossy()
            .into_owned();
        let Some(rel) = sanitize_archive_rel_path(&raw_path, true)? else {
            continue;
        };
        let out_path = dest_dir.join(&rel);
        let etype = entry.header().entry_type();

        if etype.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }

        if etype.is_symlink() {
            let link_name = entry
                .link_name()?
                .ok_or_else(|| anyhow!("tar symlink missing target"))?
                .to_string_lossy()
                .into_owned();
            let safe_target = validate_symlink_target(&rel, &link_name)?;
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            {
                if out_path.exists() || out_path.symlink_metadata().is_ok() {
                    let _ = fs::remove_file(&out_path);
                }
                std::os::unix::fs::symlink(&safe_target, &out_path)?;
            }
            #[cfg(not(unix))]
            {
                let _ = safe_target;
            }
            continue;
        }

        if etype.is_hard_link() {
            bail!("Refusing hard link in release archive: {raw_path}");
        }

        if !etype.is_file() {
            continue;
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > MAX_EXTRACTED_BYTES {
                bail!("Extracted archive exceeds size limit");
            }
            out_file.write_all(&buf[..n])?;
        }

        #[cfg(unix)]
        if let Ok(mode) = entry.header().mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode & 0o777));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Native atomic swap + relaunch (zero helper scripts)
// ---------------------------------------------------------------------------

fn verify_staged_payload(target: &InstallTarget, staged_dir: &Path) -> Result<()> {
    match target {
        InstallTarget::WindowsDir { .. } => {
            if !staged_dir.join("sixng-gui.exe").is_file() {
                bail!("Staged Windows update is missing sixng-gui.exe");
            }
        }
        InstallTarget::LinuxDir { .. } | InstallTarget::MacosStandalone { .. } => {
            if !staged_dir.join("sixng-gui").is_file() {
                bail!("Staged update is missing sixng-gui");
            }
        }
        InstallTarget::MacosApp { .. } => {
            if !staged_dir
                .join("SixNG.app")
                .join("Contents")
                .join("MacOS")
                .join("sixng-gui")
                .is_file()
            {
                bail!("Staged macOS update is missing SixNG.app/Contents/MacOS/sixng-gui");
            }
        }
    }
    Ok(())
}

fn apply_staged_update(target: &InstallTarget, staged_dir: &Path) -> Result<()> {
    verify_staged_payload(target, staged_dir)?;
    match target {
        InstallTarget::WindowsDir { dir, gui_exe } => {
            apply_staged_windows(dir, gui_exe, staged_dir)?;
        }
        InstallTarget::LinuxDir { dir, gui_exe }
        | InstallTarget::MacosStandalone { dir, gui_exe } => {
            apply_staged_unix_dir(dir, gui_exe, staged_dir)?;
        }
        InstallTarget::MacosApp {
            parent_dir,
            app_path,
        } => {
            apply_staged_macos_app(parent_dir, app_path, staged_dir)?;
        }
    }
    // Remove staging wrapper directory (`<root>/.sixng-update-staging-<tag>`).
    if let Some(staging_root) = staged_dir.parent() {
        if staging_root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(STAGING_DIR_PREFIX))
        {
            let _ = fs::remove_dir_all(staging_root);
        }
    }
    Ok(())
}

/// Native Windows atomic binary swap (no `.bat`/PowerShell scripts).
///
/// Windows allows renaming the currently running executable (`sixng-gui.exe` ->
/// `sixng-gui.exe.old`) while moving the staged binary into its original name.
/// On failure, restores any `.old` backups automatically.
fn apply_staged_windows(install_dir: &Path, current_gui_exe: &Path, staged_dir: &Path) -> Result<()> {
    let gui_name = current_gui_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sixng-gui.exe");
    let dst_gui = install_dir.join(gui_name);
    let old_gui = install_dir.join(format!("{gui_name}.old"));
    let src_gui = staged_dir.join("sixng-gui.exe");

    let dst_cli = install_dir.join("sixng.exe");
    let old_cli = install_dir.join("sixng.exe.old");
    let src_cli = staged_dir.join("sixng.exe");

    let _ = fs::remove_file(&old_gui);
    let _ = fs::remove_file(&old_cli);

    let had_gui = dst_gui.exists();
    if had_gui {
        fs::rename(&dst_gui, &old_gui)
            .with_context(|| format!("failed renaming running binary to {}", old_gui.display()))?;
    }

    if let Err(e) = move_file(&src_gui, &dst_gui) {
        if had_gui {
            let _ = fs::rename(&old_gui, &dst_gui);
        }
        return Err(e).context("failed moving staged sixng-gui.exe into place");
    }

    if src_cli.is_file() {
        let had_cli = dst_cli.exists();
        if had_cli {
            if let Err(e) = fs::rename(&dst_cli, &old_cli) {
                // Roll back GUI binary as well so both stay on the same version.
                let _ = fs::remove_file(&dst_gui);
                if had_gui {
                    let _ = fs::rename(&old_gui, &dst_gui);
                }
                return Err(e).context("failed backing up existing sixng.exe");
            }
        }
        if let Err(e) = move_file(&src_cli, &dst_cli) {
            if had_cli {
                let _ = fs::rename(&old_cli, &dst_cli);
            }
            let _ = fs::remove_file(&dst_gui);
            if had_gui {
                let _ = fs::rename(&old_gui, &dst_gui);
            }
            return Err(e).context("failed moving staged sixng.exe into place");
        }
    }

    replace_release_docs(install_dir, staged_dir, true);
    Ok(())
}

/// Native POSIX atomic binary swap (Linux & standalone macOS binary).
fn apply_staged_unix_dir(
    install_dir: &Path,
    current_gui_exe: &Path,
    staged_dir: &Path,
) -> Result<()> {
    let gui_name = current_gui_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sixng-gui");
    let dst_gui = install_dir.join(gui_name);
    let old_gui = install_dir.join(format!("{gui_name}.old"));
    let src_gui = staged_dir.join("sixng-gui");

    let dst_cli = install_dir.join("sixng");
    let old_cli = install_dir.join("sixng.old");
    let src_cli = staged_dir.join("sixng");

    set_executable_mode(&src_gui);
    if src_cli.is_file() {
        set_executable_mode(&src_cli);
    }

    let _ = fs::remove_file(&old_gui);
    let _ = fs::remove_file(&old_cli);

    let had_gui = dst_gui.exists();
    if had_gui {
        fs::rename(&dst_gui, &old_gui)
            .with_context(|| format!("failed backing up {}", dst_gui.display()))?;
    }
    if let Err(e) = move_file(&src_gui, &dst_gui) {
        if had_gui {
            let _ = fs::rename(&old_gui, &dst_gui);
        }
        return Err(e).context("failed installing staged sixng-gui");
    }

    if src_cli.is_file() {
        let had_cli = dst_cli.exists();
        if had_cli {
            if let Err(e) = fs::rename(&dst_cli, &old_cli) {
                let _ = fs::remove_file(&dst_gui);
                if had_gui {
                    let _ = fs::rename(&old_gui, &dst_gui);
                }
                return Err(e).context("failed backing up existing sixng");
            }
        }
        if let Err(e) = move_file(&src_cli, &dst_cli) {
            if had_cli {
                let _ = fs::rename(&old_cli, &dst_cli);
            }
            let _ = fs::remove_file(&dst_gui);
            if had_gui {
                let _ = fs::rename(&old_gui, &dst_gui);
            }
            return Err(e).context("failed installing staged sixng");
        }
        let _ = fs::remove_file(&old_cli);
    }
    let _ = fs::remove_file(&old_gui);

    replace_release_docs(install_dir, staged_dir, true);
    Ok(())
}

/// Native macOS `.app` bundle atomic swap.
fn apply_staged_macos_app(parent_dir: &Path, app_path: &Path, staged_dir: &Path) -> Result<()> {
    let src_app = staged_dir.join("SixNG.app");
    let app_name = app_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("SixNG.app");
    let old_app = parent_dir.join(format!("{app_name}.old"));

    set_executable_mode(&src_app.join("Contents").join("MacOS").join("sixng-gui"));
    set_executable_mode(&src_app.join("Contents").join("MacOS").join("sixng"));

    if old_app.exists() {
        let _ = fs::remove_dir_all(&old_app);
    }

    fs::rename(app_path, &old_app)
        .with_context(|| format!("failed backing up {}", app_path.display()))?;
    if let Err(e) = fs::rename(&src_app, app_path) {
        let _ = fs::rename(&old_app, app_path);
        return Err(e).context("failed moving staged SixNG.app into place");
    }

    // Refresh sibling `sixng` symlink if present (portable release folder layout).
    let sibling_cli = parent_dir.join("sixng");
    if sibling_cli.symlink_metadata().is_ok() {
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&sibling_cli);
            let _ = std::os::unix::fs::symlink(
                Path::new(app_name).join("Contents/MacOS/sixng"),
                &sibling_cli,
            );
        }
    }

    // Only refresh doc files in parent_dir if they already live there (e.g. portable
    // release folder, NOT `/Applications`).
    replace_release_docs(parent_dir, staged_dir, false);
    Ok(())
}

fn replace_release_docs(install_dir: &Path, staged_dir: &Path, create_if_missing: bool) {
    for doc in RELEASE_DOC_FILES {
        let src = staged_dir.join(doc);
        if !src.is_file() {
            continue;
        }
        let dst = install_dir.join(doc);
        if create_if_missing || dst.exists() {
            let _ = move_file(&src, &dst);
        }
    }
}

fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

#[cfg(unix)]
fn set_executable_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if path.is_file() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
}

#[cfg(not(unix))]
fn set_executable_mode(_path: &Path) {}

fn spawn_relaunched(target: &InstallTarget) -> Result<()> {
    match target {
        InstallTarget::WindowsDir { gui_exe, .. }
        | InstallTarget::LinuxDir { gui_exe, .. }
        | InstallTarget::MacosStandalone { gui_exe, .. } => {
            std::process::Command::new(gui_exe)
                .spawn()
                .with_context(|| format!("failed launching updated {}", gui_exe.display()))?;
        }
        InstallTarget::MacosApp { app_path, .. } => {
            std::process::Command::new("open")
                .arg("-n")
                .arg(app_path)
                .spawn()
                .with_context(|| format!("failed relaunching {}", app_path.display()))?;
        }
    }
    Ok(())
}

/// Human-readable byte count for download progress.
pub fn format_bytes(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sixng-updater-test-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn semver_parsing_and_ordering() {
        assert_eq!(parse_semver("v0.37.0"), Some((0, 37, 0)));
        assert_eq!(parse_semver("0.37.0"), Some((0, 37, 0)));
        assert_eq!(parse_semver("V1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("v0.37.0-rc1"), None);
        assert_eq!(parse_semver("v0.37"), None);
        assert_eq!(parse_semver("latest"), None);
        assert_eq!(parse_semver(""), None);

        assert!(is_newer((0, 37, 0), (0, 36, 0)));
        assert!(is_newer((1, 0, 0), (0, 99, 99)));
        assert!(!is_newer((0, 36, 0), (0, 36, 0)));
        assert!(!is_newer((0, 35, 9), (0, 36, 0)));
    }

    #[test]
    fn draft_prerelease_and_downgrade_are_ignored() {
        let sha = "a".repeat(64);
        let mk_rel = |tag: &str, draft: bool, prerelease: bool| GhRelease {
            tag_name: tag.into(),
            draft,
            prerelease,
            html_url: "https://github.com/holdmysocks/SixNG/releases/tag/v0.99.0".into(),
            body: Some(format!("SHA-256 `SixNG-{tag}-windows-x64.zip`: `{sha}`")),
            assets: vec![GhAsset {
                name: format!("SixNG-{tag}-windows-x64.zip"),
                browser_download_url: format!(
                    "https://github.com/holdmysocks/SixNG/releases/download/{tag}/SixNG-{tag}-windows-x64.zip"
                ),
                size: 1234,
                digest: Some(format!("sha256:{sha}")),
            }],
        };

        let cur = (0, 36, 0);
        // Draft ignored
        assert!(matches!(
            evaluate_release(&mk_rel("v0.99.0", true, false), cur, "SixNG-v0.99.0-windows-x64.zip"),
            Ok(CheckOutcome::UpToDate(_))
        ));
        // Prerelease ignored
        assert!(matches!(
            evaluate_release(&mk_rel("v0.99.0", false, true), cur, "SixNG-v0.99.0-windows-x64.zip"),
            Ok(CheckOutcome::UpToDate(_))
        ));
        // Downgrade ignored
        assert!(matches!(
            evaluate_release(&mk_rel("v0.35.0", false, false), cur, "SixNG-v0.35.0-windows-x64.zip"),
            Ok(CheckOutcome::UpToDate(_))
        ));
        // Equal version ignored
        assert!(matches!(
            evaluate_release(&mk_rel("v0.36.0", false, false), cur, "SixNG-v0.36.0-windows-x64.zip"),
            Ok(CheckOutcome::UpToDate(_))
        ));
        // Newer stable version accepted
        match evaluate_release(&mk_rel("v0.37.0", false, false), cur, "SixNG-v0.37.0-windows-x64.zip") {
            Ok(CheckOutcome::Available(info)) => {
                assert_eq!(info.tag, "v0.37.0");
                assert_eq!(info.sha256, sha);
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn sha256_extraction_api_digest_and_body_fallback() {
        let digest_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let digest_b = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let body = format!(
            "Release notes\n\
             SHA-256 `SixNG-v0.37.0-windows-x64.zip`: `{digest_b}`\n\
             SHA-256 `SixNG-v0.37.0-linux-x64.tar.gz`: `{digest_a}`\n"
        );

        // API digest wins when present and valid.
        assert_eq!(
            extract_sha256(
                Some(&format!("sha256:{}", digest_a.to_ascii_uppercase())),
                &body,
                "SixNG-v0.37.0-windows-x64.zip"
            ),
            Some(digest_a.to_string())
        );

        // Falls back to release body line for the matching asset.
        assert_eq!(
            extract_sha256(None, &body, "SixNG-v0.37.0-windows-x64.zip"),
            Some(digest_b.to_string())
        );
        assert_eq!(
            extract_sha256(Some("sha256:not-a-valid-hash"), &body, "SixNG-v0.37.0-linux-x64.tar.gz"),
            Some(digest_a.to_string())
        );

        // Missing checksum returns None (never skips verification).
        assert_eq!(
            extract_sha256(None, &body, "SixNG-v0.37.0-macos-universal.tar.gz"),
            None
        );
    }

    #[test]
    fn missing_sha256_refuses_update() {
        let rel = GhRelease {
            tag_name: "v0.37.0".into(),
            draft: false,
            prerelease: false,
            html_url: "https://github.com/holdmysocks/SixNG/releases/tag/v0.37.0".into(),
            body: Some("No checksums here.".into()),
            assets: vec![GhAsset {
                name: "SixNG-v0.37.0-windows-x64.zip".into(),
                browser_download_url:
                    "https://github.com/holdmysocks/SixNG/releases/download/v0.37.0/SixNG-v0.37.0-windows-x64.zip"
                        .into(),
                size: 100,
                digest: None,
            }],
        };
        assert!(evaluate_release(&rel, (0, 36, 0), "SixNG-v0.37.0-windows-x64.zip").is_err());
    }

    #[test]
    fn https_host_allowlist_blocks_spoofs_and_http() {
        assert!(validate_https_url("https://api.github.com/repos/holdmysocks/SixNG/releases/latest").is_ok());
        assert!(validate_https_url("https://github.com/holdmysocks/SixNG/releases/download/v0.37.0/SixNG-v0.37.0-windows-x64.zip").is_ok());
        assert!(validate_https_url("https://objects.githubusercontent.com/github-production-release-asset/123").is_ok());
        assert!(validate_https_url("https://release-assets.githubusercontent.com/asset").is_ok());

        // Non-HTTPS rejected
        assert!(validate_https_url("http://github.com/holdmysocks/SixNG").is_err());
        assert!(validate_https_url("file:///etc/passwd").is_err());
        // Host spoofing / subdomain / userinfo / port rejected
        assert!(validate_https_url("https://evil.com/github.com").is_err());
        assert!(validate_https_url("https://github.com.evil.com/x").is_err());
        assert!(validate_https_url("https://evil-github.com/x").is_err());
        assert!(validate_https_url("https://github.com@evil.com/x").is_err());
        assert!(validate_https_url("https://github.com:444/x").is_err());
        assert!(validate_https_url("https://github.com\\@evil.com/x").is_err());
    }

    #[test]
    fn archive_path_traversal_and_symlink_escape_rejected() {
        assert_eq!(
            sanitize_archive_rel_path("SixNG-v0.37.0-windows-x64/sixng-gui.exe", true).unwrap(),
            Some(PathBuf::from("sixng-gui.exe"))
        );
        assert_eq!(
            sanitize_archive_rel_path("SixNG-v0.37.0-macos-universal/SixNG.app/Contents/MacOS/sixng-gui", true)
                .unwrap(),
            Some(PathBuf::from("SixNG.app/Contents/MacOS/sixng-gui"))
        );

        assert!(sanitize_archive_rel_path("../evil.exe", true).is_err());
        assert!(sanitize_archive_rel_path("SixNG-v0.37.0/../../evil.exe", true).is_err());
        assert!(sanitize_archive_rel_path("/etc/passwd", true).is_err());
        assert!(sanitize_archive_rel_path("C:\\Windows\\evil.exe", true).is_err());
        assert!(sanitize_archive_rel_path("a\0b", true).is_err());

        // Intra-staging relative symlinks allowed (macOS bundle layout)
        assert!(validate_symlink_target(
            Path::new("sixng"),
            "SixNG.app/Contents/MacOS/sixng"
        )
        .is_ok());
        assert!(validate_symlink_target(
            Path::new("SixNG.app/Contents/Frameworks/Foo.framework/Current"),
            "../Versions/A"
        )
        .is_ok());

        // Escaping or absolute symlinks rejected
        assert!(validate_symlink_target(Path::new("sixng"), "../outside").is_err());
        assert!(validate_symlink_target(Path::new("a/b"), "../../outside").is_err());
        assert!(validate_symlink_target(Path::new("sixng"), "/bin/sh").is_err());
        assert!(validate_symlink_target(Path::new("sixng"), "C:/Windows/cmd.exe").is_err());
    }

    #[test]
    fn zip_extraction_and_zip_slip_rejection() {
        let root = temp_dir("zip");
        let good_zip = root.join("good.zip");
        {
            let f = File::create(&good_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("SixNG-v0.37.0-windows-x64/sixng-gui.exe", opts)
                .unwrap();
            zw.write_all(b"NEW-GUI").unwrap();
            zw.start_file("SixNG-v0.37.0-windows-x64/sixng.exe", opts)
                .unwrap();
            zw.write_all(b"NEW-CLI").unwrap();
            zw.finish().unwrap();
        }
        let out = root.join("out_good");
        fs::create_dir_all(&out).unwrap();
        extract_zip_safe(&good_zip, &out).unwrap();
        assert_eq!(fs::read(out.join("sixng-gui.exe")).unwrap(), b"NEW-GUI");
        assert_eq!(fs::read(out.join("sixng.exe")).unwrap(), b"NEW-CLI");

        // Malicious zip-slip archive must fail.
        let bad_zip = root.join("bad.zip");
        {
            let f = File::create(&bad_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("SixNG-v0.37.0-windows-x64/../../pwn.exe", opts)
                .unwrap();
            zw.write_all(b"BAD").unwrap();
            zw.finish().unwrap();
        }
        let out_bad = root.join("out_bad");
        fs::create_dir_all(&out_bad).unwrap();
        assert!(extract_zip_safe(&bad_zip, &out_bad).is_err());
        assert!(!root.join("pwn.exe").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tar_gz_extraction_and_escaping_symlink_rejection() {
        let root = temp_dir("targz");
        let good_tgz = root.join("good.tar.gz");
        {
            let f = File::create(&good_tgz).unwrap();
            let enc = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut tb = tar::Builder::new(enc);
            let mut h = tar::Header::new_gnu();
            let data = b"NEW-UNIX-GUI";
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            tb.append_data(&mut h, "SixNG-v0.37.0-linux-x64/sixng-gui", &data[..])
                .unwrap();
            tb.into_inner().unwrap().finish().unwrap();
        }
        let out = root.join("out_good");
        fs::create_dir_all(&out).unwrap();
        extract_tar_gz_safe(&good_tgz, &out).unwrap();
        assert_eq!(fs::read(out.join("sixng-gui")).unwrap(), b"NEW-UNIX-GUI");

        // Malicious escaping symlink in tar.gz must fail.
        let bad_tgz = root.join("bad.tar.gz");
        {
            let f = File::create(&bad_tgz).unwrap();
            let enc = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut tb = tar::Builder::new(enc);
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            tb.append_link(&mut h, "SixNG-v0.37.0-linux-x64/escape", "../../etc/passwd")
                .unwrap();
            tb.into_inner().unwrap().finish().unwrap();
        }
        let out_bad = root.join("out_bad");
        fs::create_dir_all(&out_bad).unwrap();
        assert!(extract_tar_gz_safe(&bad_tgz, &out_bad).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn windows_swap_preserves_user_data_and_cleans_old_artifacts() {
        let root = temp_dir("swap");
        let install = root.join("SixNG-v0.36.0");
        let staged = install.join(".sixng-update-staging-v0.37.0").join("payload");
        fs::create_dir_all(&staged).unwrap();
        fs::create_dir_all(install.join("work").join("index")).unwrap();
        fs::create_dir_all(install.join("out")).unwrap();

        fs::write(install.join("sixng-gui.exe"), b"OLD-GUI").unwrap();
        fs::write(install.join("sixng.exe"), b"OLD-CLI").unwrap();
        fs::write(install.join("sixng-settings.json"), b"{\"game\":\"G\"}").unwrap();
        fs::write(install.join("work").join("index").join("keep.txt"), b"USER-WORK").unwrap();
        fs::write(install.join("out").join("export.glb"), b"USER-OUT").unwrap();

        fs::write(staged.join("sixng-gui.exe"), b"NEW-GUI").unwrap();
        fs::write(staged.join("sixng.exe"), b"NEW-CLI").unwrap();
        fs::write(staged.join("README.md"), b"NEW-README").unwrap();

        let target = InstallTarget::WindowsDir {
            dir: install.clone(),
            gui_exe: install.join("sixng-gui.exe"),
        };
        apply_staged_update(&target, &staged).unwrap();

        assert_eq!(fs::read(install.join("sixng-gui.exe")).unwrap(), b"NEW-GUI");
        assert_eq!(fs::read(install.join("sixng.exe")).unwrap(), b"NEW-CLI");
        assert_eq!(fs::read(install.join("sixng-gui.exe.old")).unwrap(), b"OLD-GUI");
        assert_eq!(fs::read(install.join("README.md")).unwrap(), b"NEW-README");
        // User data completely untouched
        assert_eq!(
            fs::read(install.join("sixng-settings.json")).unwrap(),
            b"{\"game\":\"G\"}"
        );
        assert_eq!(
            fs::read(install.join("work").join("index").join("keep.txt")).unwrap(),
            b"USER-WORK"
        );
        assert_eq!(
            fs::read(install.join("out").join("export.glb")).unwrap(),
            b"USER-OUT"
        );
        // Staging dir removed
        assert!(!install.join(".sixng-update-staging-v0.37.0").exists());

        // Startup cleanup removes `.old` backups
        cleanup_dir_artifacts(&install);
        assert!(!install.join("sixng-gui.exe.old").exists());
        assert!(!install.join("sixng.exe.old").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cargo_dev_build_and_macos_bundle_detection() {
        let root = temp_dir("dev");
        fs::write(root.join("Cargo.toml"), b"[workspace]").unwrap();
        let dev_exe = root.join("target").join("release").join("sixng-gui.exe");
        fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
        fs::write(&dev_exe, b"").unwrap();
        assert!(is_cargo_dev_build(&dev_exe));

        let portable_exe = root.join("SixNG-v0.37.0").join("sixng-gui.exe");
        fs::create_dir_all(portable_exe.parent().unwrap()).unwrap();
        fs::write(&portable_exe, b"").unwrap();
        assert!(!is_cargo_dev_build(&portable_exe));

        let app_exe = root
            .join("SixNG.app")
            .join("Contents")
            .join("MacOS")
            .join("sixng-gui");
        assert_eq!(find_macos_app_bundle(&app_exe), Some(root.join("SixNG.app")));
        assert_eq!(find_macos_app_bundle(&portable_exe), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_asset_and_sha256_match_case_insensitively() {
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let rel = GhRelease {
            tag_name: "v0.45.0".into(),
            html_url: "https://github.com/holdmysocks/SixNG/releases/tag/v0.45.0".into(),
            draft: false,
            prerelease: false,
            body: Some(format!("SHA-256 `SixNG-v0.45.0-windows-x64.zip`: `{hex}`")),
            assets: vec![GhAsset {
                name: "sixng-v0.45.0-windows-x64.zip".into(),
                browser_download_url:
                    "https://github.com/holdmysocks/SixNG/releases/download/v0.45.0/sixng-v0.45.0-windows-x64.zip"
                        .into(),
                size: 12345,
                digest: None,
            }],
        };
        let out = evaluate_release(&rel, (0, 44, 3), "SixNG-v0.45.0-windows-x64.zip").unwrap();
        match out {
            CheckOutcome::Available(info) => {
                assert_eq!(info.asset_name, "sixng-v0.45.0-windows-x64.zip");
                assert_eq!(info.sha256, hex);
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }
}
