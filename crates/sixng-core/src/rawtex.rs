//! Scoped collector for exporting original unbaked source textures
//! (`--raw-textures` / GUI `+Raw tex`) into `<model_dir>/raw_textures/`
//! alongside a `manifest.json` index.
//!
//! Uses a process-scoped RAII guard ([`enter`]) readable from any thread
//! (including Rayon worker threads inside `export_many`), so export pipelines
//! can save raw source PNGs without modifying `ExportOptions` struct layouts.

use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Metadata describing where a raw source texture came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RawTexMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One entry in `raw_textures/manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ManifestEntry {
    pub category: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(flatten)]
    pub meta: RawTexMeta,
}

#[derive(Default)]
struct State {
    written_files: HashSet<String>,
    seen_entries: HashSet<(String, String, Option<String>, Option<String>, Option<String>, Option<String>)>,
    entries: Vec<ManifestEntry>,
    materials: BTreeMap<String, serde_json::Value>,
}

/// Thread-safe collector writing deduplicated raw PNGs into `<root>/<category>/`
/// and tracking their origin for `raw_textures/manifest.json`.
pub struct RawTexSink {
    root: PathBuf,
    state: Mutex<State>,
}

fn clean_segment(s: &str, fallback: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

impl RawTexSink {
    pub fn new(root: impl AsRef<Path>) -> Arc<Self> {
        Arc::new(Self {
            root: root.as_ref().to_path_buf(),
            state: Mutex::new(State::default()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Encode and save an RGBA8 buffer to `<root>/<category>/<filename>`
    /// (deduplicated on disk per unique relative path) and record it in the manifest.
    pub fn save_rgba(
        &self,
        category: &str,
        filename: &str,
        rgba: &[u8],
        width: u32,
        height: u32,
        meta: RawTexMeta,
    ) -> Result<PathBuf> {
        let cat = clean_segment(category, "misc");
        let fname = clean_segment(filename, "texture.png");
        let rel = format!("{cat}/{fname}");
        let dst = self.root.join(&cat).join(&fname);
        let need_write = {
            let mut st = self.state.lock().unwrap();
            let inserted = st.written_files.insert(rel.clone());
            Self::push_entry(&mut st, cat, rel, Some(width), Some(height), meta);
            inserted
        };
        if need_write {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            crate::texture::save_png(&dst, rgba, width, height)?;
        }
        Ok(dst)
    }

    /// Copy an already-written PNG from `src` into `<root>/<category>/<filename>`
    /// (deduplicated on disk per unique relative path) and record it in the manifest.
    pub fn copy_png(
        &self,
        category: &str,
        filename: &str,
        src: &Path,
        width: Option<u32>,
        height: Option<u32>,
        meta: RawTexMeta,
    ) -> Result<PathBuf> {
        self.copy_file(category, filename, src, width, height, meta)
    }

    /// Copy an already-written texture file (`.png`, `.dds`, etc.) from `src`
    /// into `<root>/<category>/<filename>` (deduplicated on disk per unique
    /// relative path) and record it in the manifest.
    pub fn copy_file(
        &self,
        category: &str,
        filename: &str,
        src: &Path,
        width: Option<u32>,
        height: Option<u32>,
        meta: RawTexMeta,
    ) -> Result<PathBuf> {
        let cat = clean_segment(category, "misc");
        let fname = clean_segment(filename, "texture.png");
        let rel = format!("{cat}/{fname}");
        let dst = self.root.join(&cat).join(&fname);
        let need_copy = {
            let mut st = self.state.lock().unwrap();
            let inserted = st.written_files.insert(rel.clone());
            Self::push_entry(&mut st, cat, rel, width, height, meta);
            inserted
        };
        if need_copy && src != dst {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(src, &dst)?;
        }
        Ok(dst)
    }

    /// Record a texture file already written directly to `<root>/<category>/<filename>`.
    pub fn record_existing(
        &self,
        category: &str,
        filename: &str,
        width: Option<u32>,
        height: Option<u32>,
        meta: RawTexMeta,
    ) {
        let cat = clean_segment(category, "misc");
        let fname = clean_segment(filename, "texture.png");
        let rel = format!("{cat}/{fname}");
        let mut st = self.state.lock().unwrap();
        st.written_files.insert(rel.clone());
        Self::push_entry(&mut st, cat, rel, width, height, meta);
    }

    fn push_entry(
        st: &mut State,
        category: String,
        file: String,
        width: Option<u32>,
        height: Option<u32>,
        meta: RawTexMeta,
    ) {
        let key = (
            category.clone(),
            file.clone(),
            meta.part.clone(),
            meta.material.clone(),
            meta.slot.clone(),
            meta.hash.clone(),
        );
        if st.seen_entries.insert(key) {
            st.entries.push(ManifestEntry {
                category,
                file,
                width,
                height,
                meta,
            });
        }
    }

    /// Number of unique raw texture files written.
    pub fn file_count(&self) -> usize {
        self.state.lock().unwrap().written_files.len()
    }

    /// Number of manifest references recorded (may exceed `file_count` when
    /// multiple parts/materials reference the same texture hash).
    pub fn entry_count(&self) -> usize {
        self.state.lock().unwrap().entries.len()
    }

    /// Record or merge structured per-material recipe metadata (fabric preset
    /// sub-materials, stitch parameters, active decal layers) keyed by a stable
    /// material identifier (`"<part>/<material>"` or `"<material>"`) for
    /// `raw_textures/manifest.json["materials"]`.
    pub fn record_material_recipe(&self, key: impl Into<String>, recipe: serde_json::Value) {
        let key = key.into();
        let mut st = self.state.lock().unwrap();
        match (st.materials.get_mut(&key), recipe) {
            (Some(serde_json::Value::Object(dst)), serde_json::Value::Object(src)) => {
                for (k, v) in src {
                    dst.insert(k, v);
                }
            }
            (_, val) => {
                st.materials.insert(key, val);
            }
        }
    }

    /// Number of per-material recipe records collected.
    pub fn material_count(&self) -> usize {
        self.state.lock().unwrap().materials.len()
    }

    /// Write sorted `raw_textures/manifest.json` when at least one texture or
    /// material recipe was recorded.
    pub fn write_manifest(&self) -> Result<Option<PathBuf>> {
        let (files, mut entries, materials) = {
            let st = self.state.lock().unwrap();
            if st.entries.is_empty() && st.materials.is_empty() {
                return Ok(None);
            }
            let mats: Vec<serde_json::Value> = st.materials.values().cloned().collect();
            (st.written_files.len(), st.entries.clone(), mats)
        };
        entries.sort();
        std::fs::create_dir_all(&self.root)?;
        let path = self.root.join("manifest.json");
        let mut body = serde_json::json!({
            "version": 1,
            "files": files,
            "entries": entries,
        });
        if !materials.is_empty() {
            body["materials"] = serde_json::Value::Array(materials);
        }
        crate::atomic::write(&path, serde_json::to_vec_pretty(&body)?)?;
        Ok(Some(path))
    }
}

fn active_slot() -> &'static RwLock<Option<Arc<RawTexSink>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<RawTexSink>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Active process-wide raw texture collector, if `--raw-textures` is enabled
/// for the current export operation.
pub fn current() -> Option<Arc<RawTexSink>> {
    active_slot().read().unwrap().clone()
}

/// RAII scope activating a [`RawTexSink`] at `root` and restoring any previous
/// sink when dropped.
pub struct RawTexGuard {
    sink: Arc<RawTexSink>,
    prev: Option<Arc<RawTexSink>>,
    restored: bool,
}

/// Activate raw texture collection into `root` (typically `<model_dir>/raw_textures`).
pub fn enter(root: impl AsRef<Path>) -> RawTexGuard {
    let sink = RawTexSink::new(root);
    let prev = active_slot().write().unwrap().replace(sink.clone());
    RawTexGuard {
        sink,
        prev,
        restored: false,
    }
}

impl RawTexGuard {
    pub fn sink(&self) -> &Arc<RawTexSink> {
        &self.sink
    }

    fn restore(&mut self) {
        if !self.restored {
            self.restored = true;
            *active_slot().write().unwrap() = self.prev.take();
        }
    }

    /// End the scope, write `manifest.json` if any textures were recorded, and
    /// return a concise JSON report suitable for CLI output.
    pub fn finish(mut self) -> Result<Option<serde_json::Value>> {
        self.restore();
        let Some(manifest) = self.sink.write_manifest()? else {
            return Ok(None);
        };
        Ok(Some(serde_json::json!({
            "dir": self.sink.root(),
            "manifest": manifest,
            "files": self.sink.file_count(),
            "entries": self.sink.entry_count(),
        })))
    }
}

impl Drop for RawTexGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "sixng_rawtex_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn sink_saves_deduplicated_pngs_and_sorted_manifest() {
        let root = temp_dir("sink");
        let raw_dir = root.join("raw_textures");
        let sink = RawTexSink::new(&raw_dir);
        let px = [255u8, 0, 128, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];

        let p1 = sink
            .save_rgba(
                "tattoos",
                "aabbccdd00112233.png",
                &px,
                2,
                2,
                RawTexMeta {
                    part: Some("head_000".into()),
                    slot: Some("tattoo_diffuse".into()),
                    hash: Some("aabbccdd00112233".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(p1.is_file());

        // Copying the same source PNG into `base/` for two materials deduplicates on disk
        // while keeping both material references in manifest.json.
        let src_base = root.join("orig_base.png");
        crate::texture::save_png(&src_base, &px, 2, 2).unwrap();
        let b1 = sink
            .copy_png(
                "base",
                "1122334455667788.png",
                &src_base,
                Some(2),
                Some(2),
                RawTexMeta {
                    part: Some("body_upper".into()),
                    material: Some("mat0".into()),
                    slot: Some("base_color".into()),
                    hash: Some("1122334455667788".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let b2 = sink
            .copy_png(
                "base",
                "1122334455667788.png",
                &src_base,
                Some(2),
                Some(2),
                RawTexMeta {
                    part: Some("body_lower".into()),
                    material: Some("mat1".into()),
                    slot: Some("base_color".into()),
                    hash: Some("1122334455667788".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(b1, b2);
        assert_eq!(sink.file_count(), 2);
        assert_eq!(sink.entry_count(), 3);

        let manifest = sink.write_manifest().unwrap().expect("manifest written");
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["files"], 2);
        let entries = doc["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["category"], "base");
        assert_eq!(entries[0]["file"], "base/1122334455667788.png");
        assert_eq!(entries[2]["category"], "tattoos");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn guard_restores_previous_scope_and_skips_empty_manifest() {
        let root = temp_dir("guard");
        {
            let g = enter(root.join("empty_raw"));
            assert!(current().is_some());
            let rep = g.finish().unwrap();
            assert!(rep.is_none());
            assert!(!root.join("empty_raw").exists());
        }
        assert!(current().is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn material_recipes_merge_and_serialize_into_manifest() {
        let root = temp_dir("recipes");
        let sink = RawTexSink::new(root.join("raw_textures"));
        sink.record_material_recipe(
            "jacket_test/shader_0_39ddb9ca",
            serde_json::json!({
                "part": "jacket_test",
                "material": "shader_0_39ddb9ca",
                "shader_hash": "39ddb9ca",
                "fabric": { "preset": "12345678" }
            }),
        );
        sink.record_material_recipe(
            "jacket_test/shader_0_39ddb9ca",
            serde_json::json!({
                "decals": { "layers": [{ "texture": "aabbccdd00112233" }] }
            }),
        );
        assert_eq!(sink.material_count(), 1);
        let manifest = sink.write_manifest().unwrap().expect("manifest");
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        let mats = doc["materials"].as_array().unwrap();
        assert_eq!(mats.len(), 1);
        assert_eq!(mats[0]["fabric"]["preset"], "12345678");
        assert_eq!(mats[0]["decals"]["layers"][0]["texture"], "aabbccdd00112233");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
