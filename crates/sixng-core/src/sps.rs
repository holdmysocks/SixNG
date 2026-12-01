//! RAGE `SPS1` compiled shader preset table (`common.rpf`, `sixng shader-presets`).
//!
//! ## Binary layout (little-endian, byte-exact to EOF)
//! - `+0x00`: `[u8; 4]` magic `b"SPS1"` (`0x3153_5053`)
//! - `+0x04`: `u32` preset count (`858` in retail `common.rpf`)
//! - `+0x08`: `count` packed variable-length records:
//!   - `u8 preset_len` followed by `preset_len` bytes (NUL-terminated ASCII
//!     preset path, typically prefixed with a single-character version/group
//!     digit such as `"1Structure/be_standard.sps\0"`).
//!   - `u8 shader_len` followed by `shader_len` bytes (NUL-terminated ASCII
//!     base shader effect name such as `"standard_rdp\0"`, `"normal\0"`,
//!     `"ped_standard_animal\0"`).
//!   - `u8 draw_bucket` (`0..=7`: RAGE render draw bucket).

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::joaat;
use crate::scan;
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

pub const SPS1_MAGIC: &[u8; 4] = b"SPS1";

/// Human-readable RAGE render draw-bucket name (`0..=7`).
pub fn draw_bucket_name(bucket: u8) -> &'static str {
    match bucket {
        0 => "opaque",
        1 => "alpha",
        2 => "decal",
        3 => "cutout",
        4 => "nosplash",
        5 => "nowater",
        6 => "water",
        7 => "displacement_alpha",
        _ => "unknown",
    }
}

/// One decoded `.sps` shader preset record from an `SPS1` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShaderPreset {
    /// Raw path string stored in the table (without trailing NUL).
    pub raw_preset: String,
    /// Normalized preset path (strips a leading ASCII digit prefix like `'1'` when present).
    pub preset: String,
    /// Category folder prefix before the first `/` (or `"root"` if flat).
    pub category: String,
    /// Lowercase joaat hash of the normalized preset filename stem (without `.sps`).
    pub preset_hash: String,
    /// Base shader effect name (matches `shaders.rpf` SGD5 effect names).
    pub shader: String,
    /// Lowercase joaat hash of `shader`.
    pub shader_hash: String,
    /// RAGE render draw bucket (`0..=7`).
    pub draw_bucket: u8,
    pub draw_bucket_name: &'static str,
}

/// Decoded `SPS1` shader preset database.
#[derive(Debug, Clone, Serialize)]
pub struct SpsDatabase {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    pub byte_len: usize,
    pub preset_count: usize,
    pub unique_shaders: usize,
    pub bucket_counts: BTreeMap<String, usize>,
    pub category_counts: BTreeMap<String, usize>,
    pub top_shaders: Vec<(String, usize)>,
    pub presets: Vec<ShaderPreset>,
}

/// Check whether a raw `bin` slice starts with the `SPS1` magic.
pub fn is_sps1(raw: &[u8]) -> bool {
    raw.len() >= 8 && &raw[0..4] == SPS1_MAGIC
}

/// Parse an `SPS1` binary buffer into a [`SpsDatabase`].
pub fn parse(archive: &str, entry_id: &str, offset: u64, raw: &[u8]) -> Result<SpsDatabase> {
    if !is_sps1(raw) {
        bail!("missing SPS1 magic");
    }
    let count = u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize;
    if count > 100_000 {
        bail!("implausible SPS1 preset count {count}");
    }
    let mut p = 8usize;
    let mut presets = Vec::with_capacity(count);
    let mut bucket_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut category_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut shader_counts: BTreeMap<String, usize> = BTreeMap::new();

    for i in 0..count {
        if p >= raw.len() {
            bail!("truncated SPS1 preset {i}/{count} at byte {p}");
        }
        let l1 = raw[p] as usize;
        p += 1;
        if p + l1 > raw.len() {
            bail!("truncated SPS1 preset string {i}/{count}");
        }
        let raw_preset = String::from_utf8_lossy(raw[p..p + l1].strip_suffix(&[0]).unwrap_or(&raw[p..p + l1])).into_owned();
        p += l1;

        if p >= raw.len() {
            bail!("truncated SPS1 shader length {i}/{count}");
        }
        let l2 = raw[p] as usize;
        p += 1;
        if p + l2 >= raw.len() {
            bail!("truncated SPS1 shader string or bucket {i}/{count}");
        }
        let shader = String::from_utf8_lossy(raw[p..p + l2].strip_suffix(&[0]).unwrap_or(&raw[p..p + l2])).into_owned();
        p += l2;

        let draw_bucket = raw[p];
        p += 1;

        let preset = if raw_preset.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
            && raw_preset.as_bytes().get(1).is_some_and(|b| b.is_ascii_alphabetic())
        {
            raw_preset[1..].to_string()
        } else {
            raw_preset.clone()
        };
        let category = preset.split_once('/').map(|(c, _)| c.to_string()).unwrap_or_else(|| "root".to_string());
        let stem = preset.rsplit('/').next().unwrap_or(&preset).strip_suffix(".sps").unwrap_or(&preset);
        let preset_hash = format!("{:08x}", joaat(stem));
        let shader_hash = format!("{:08x}", joaat(&shader));
        let bname = draw_bucket_name(draw_bucket);

        *bucket_counts.entry(format!("{draw_bucket}:{bname}")).or_default() += 1;
        *category_counts.entry(category.clone()).or_default() += 1;
        *shader_counts.entry(shader.clone()).or_default() += 1;

        presets.push(ShaderPreset {
            raw_preset,
            preset,
            category,
            preset_hash,
            shader,
            shader_hash,
            draw_bucket,
            draw_bucket_name: bname,
        });
    }

    if p != raw.len() {
        bail!("SPS1 trailing bytes: parsed {p} of {} bytes", raw.len());
    }

    let unique_shaders = shader_counts.len();
    let mut top_shaders: Vec<(String, usize)> = shader_counts.into_iter().collect();
    top_shaders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_shaders.truncate(20);

    Ok(SpsDatabase {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: format!("{offset:x}"),
        byte_len: raw.len(),
        preset_count: presets.len(),
        unique_shaders,
        bucket_counts,
        category_counts,
        top_shaders,
        presets,
    })
}

/// Extract all `SPS1` shader preset databases from an indexed archive (`common.rpf`).
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<Vec<SpsDatabase>> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;

    let mut out = Vec::new();
    for e in &ix.entries {
        if e.kind != Kind::Bin || e.streams.is_empty() {
            continue;
        }
        let Ok(raw) = scan::read_entry(&archive.path, e) else { continue };
        if is_sps1(&raw) {
            out.push(parse(&archive.id, &e.id, e.off, &raw)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_sps1_exact() -> Result<()> {
        let mut raw = Vec::new();
        raw.extend_from_slice(SPS1_MAGIC);
        raw.extend_from_slice(&2u32.to_le_bytes());
        for (p, s, b) in [
            (b"1Structure/test_wall.sps\0".as_slice(), b"standard_rdp\0".as_slice(), 0u8),
            (b"1Decals/test_glue.sps\0".as_slice(), b"decal\0".as_slice(), 2u8),
        ] {
            raw.push(p.len() as u8);
            raw.extend_from_slice(p);
            raw.push(s.len() as u8);
            raw.extend_from_slice(s);
            raw.push(b);
        }
        assert!(is_sps1(&raw));
        let db = parse("common.rpf", "e0", 0x650000, &raw)?;
        assert_eq!(db.preset_count, 2);
        assert_eq!(db.unique_shaders, 2);
        assert_eq!(db.presets[0].preset, "Structure/test_wall.sps");
        assert_eq!(db.presets[0].category, "Structure");
        assert_eq!(db.presets[0].shader, "standard_rdp");
        assert_eq!(db.presets[0].draw_bucket_name, "opaque");
        assert_eq!(db.presets[1].preset, "Decals/test_glue.sps");
        assert_eq!(db.presets[1].draw_bucket_name, "decal");
        Ok(())
    }
}
