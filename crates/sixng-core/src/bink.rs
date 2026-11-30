//! Bink video carving (`sixng movies`).
//!
//! `movies.rpf` stores its videos uncompressed, so the zlib-stream index
//! finds nothing in it. The videos are plain Bink 2 files (`KB2` + revision
//! letter; a few older `BIK` ones), each starting on a 4 KiB boundary, and
//! the next one starts at the first boundary after the previous one ends.
//! The public container header is enough to carve and describe them:
//!
//! | off | field |
//! |---|---|
//! | 0 | signature (`KB2n`, `BIKi` …) |
//! | 4 | file size − 8 |
//! | 8 | frame count |
//! | 12 | largest frame size |
//! | 16 | frame count again |
//! | 20, 24 | width, height |
//! | 28, 32 | fps numerator, denominator |
//! | 36 | video flags |
//! | 40 | audio track count *n* |
//! | 44 | (Bink 2 only) one more u32 |
//! | then | *n* × u32 max decoded audio size, *n* × (u16 rate, u16 flags), *n* × u32 track id |
//! | then | frame count + 1 × u32 frame offsets (bit 0 = keyframe; the last is the file size) |
//!
//! The frames are not decoded here: the files are written as they are and
//! play in any player that supports Bink 2.

use crate::export::Progress;
use anyhow::Result;
use serde::Serialize;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Serialize, Clone, Debug)]
pub struct Movie {
    pub offset: u64,
    pub offset_hex: String,
    pub size: u64,
    pub signature: String,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub fps: f64,
    pub seconds: f64,
    pub keyframes: u32,
    pub audio: Vec<AudioTrack>,
    /// Frame table checked: offsets rise and the last equals the file size.
    pub frame_table_ok: bool,
    /// 64-bit RPF9 table-of-contents file id (`COL_FILE_ID`), when the TOC is readable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// Recovered relative movie path (e.g. `category/example_video.bk2`),
    /// matched from `BINK_FILE` content XMLs against `COL_FILE_ID`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Top-level folder of `name` (e.g. `category`), when nested in a subfolder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct AudioTrack {
    pub id: u32,
    pub sample_rate: u32,
    pub stereo: bool,
    pub flags: String,
}

fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}

/// Parse a header at the start of `b` (`b` holds the first bytes of the
/// candidate: at least 64 KiB where available). `left` = bytes from here to
/// the end of the archive.
fn parse(b: &[u8], offset: u64, left: u64) -> Option<Movie> {
    let sig = b.get(0..4)?;
    let bink2 = &sig[0..3] == b"KB2";
    if !(bink2 || &sig[0..3] == b"BIK") || !sig[3].is_ascii_lowercase() {
        return None;
    }
    let size = u32le(b, 4)? as u64 + 8;
    let (frames, frames2) = (u32le(b, 8)?, u32le(b, 16)?);
    let (width, height) = (u32le(b, 20)?, u32le(b, 24)?);
    let (fnum, fden) = (u32le(b, 28)?, u32le(b, 32)?);
    let na = u32le(b, 40)? as usize;
    if size > left || size < 64 || frames == 0 || frames != frames2 || !(16..=8192).contains(&width) || !(16..=8192).contains(&height) || fnum == 0 || fden == 0 || na > 16 {
        return None;
    }
    let base = if bink2 { 48 } else { 44 };
    let mut audio = Vec::new();
    for i in 0..na {
        let rf = u32le(b, base + na * 4 + i * 4)?;
        let (rate, flags) = (rf & 0xFFFF, rf >> 16);
        audio.push(AudioTrack { id: u32le(b, base + na * 8 + i * 4)?, sample_rate: rate, stereo: flags & 0x2000 != 0, flags: format!("{flags:04x}") });
    }
    // Frame table (checked as far as the buffer reaches; the last entry only
    // when the whole table is in the buffer).
    let t = base + na * 12;
    let mut prev = 0u32;
    let mut ok = true;
    let mut keyframes = 0;
    let mut last = None;
    for i in 0..=frames as usize {
        let Some(v) = u32le(b, t + i * 4) else { break };
        let o = v & !1;
        if o < prev || o as u64 > size {
            ok = false;
            break;
        }
        if i < frames as usize && v & 1 == 1 {
            keyframes += 1;
        }
        prev = o;
        last = Some((i, o));
    }
    let first = u32le(b, t).map(|v| v & !1)? as usize;
    if first < t || first > t + (frames as usize + 1) * 4 + 64 {
        return None;
    }
    let complete = last.map(|(i, o)| i == frames as usize && o as u64 == size).unwrap_or(false);
    let fps = fnum as f64 / fden as f64;
    Some(Movie {
        offset,
        offset_hex: format!("{offset:x}"),
        size,
        signature: String::from_utf8_lossy(sig).into_owned(),
        width,
        height,
        frames,
        fps,
        seconds: frames as f64 / fps,
        keyframes,
        audio,
        frame_table_ok: ok && complete,
        file_id: None,
        name: None,
        category: None,
    })
}

/// Normalize a `BINK_FILE` XML `<filename>` (such as
/// `$(common)/movies/category/example_video.bk2`) into a clean relative
/// path (`category/example_video.bk2`).
pub fn normalize_movie_path(raw: &str) -> Option<String> {
    let s = raw.trim().replace('\\', "/");
    if s.is_empty() {
        return None;
    }
    let s = if let Some(rest) = s.strip_prefix("$(") {
        rest.split_once(")/").map(|(_, r)| r).unwrap_or(&s)
    } else {
        s.as_str()
    };
    let s = s.trim_start_matches('/');
    let lower = s.to_ascii_lowercase();
    let rel = if lower.starts_with("movies/") { &s["movies/".len()..] } else { s };
    let rel = rel.trim_start_matches('/');
    if rel.is_empty() {
        None
    } else {
        Some(rel.to_string())
    }
}

/// Top-level folder category of a normalized movie path, if it is inside a folder.
pub fn movie_category(rel: &str) -> Option<String> {
    rel.split_once('/').map(|(dir, _)| dir.to_string()).filter(|d| !d.is_empty())
}

/// Extract `.bk2` / `.bik` `<filename>` paths from a `BINK_FILE` content XML.
pub fn parse_bink_xml_paths(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<filename>") {
        let after = &rest[i + "<filename>".len()..];
        let Some(end) = after.find("</filename>") else { break };
        let val = after[..end].trim();
        let low = val.to_ascii_lowercase();
        if low.ends_with(".bk2") || low.ends_with(".bik") {
            if let Some(norm) = normalize_movie_path(val) {
                out.push(norm);
            }
        }
        rest = &after[end + "</filename>".len()..];
    }
    out
}

/// Candidate `meta7a::asset_id` hashes for a normalized movie relative path
/// (`category/example_video.bk2`). RPF9 `COL_FILE_ID` hashes the lower-case
/// archive path including the `movies/` prefix and `.bk2` extension
/// (`movies/category/example_video.bk2`).
fn path_hash_candidates(rel: &str) -> [u64; 2] {
    let low = rel.to_ascii_lowercase();
    [crate::meta7a::asset_id(&format!("movies/{low}")), crate::meta7a::asset_id(&low)]
}

/// Build a `COL_FILE_ID -> normalized relative path` lookup from candidate movie paths.
pub fn build_name_map(paths: &[String]) -> std::collections::HashMap<u64, String> {
    let mut map = std::collections::HashMap::new();
    for p in paths {
        for h in path_hash_candidates(p) {
            map.entry(h).or_insert_with(|| p.clone());
        }
    }
    map
}

/// Collect `BINK_FILE` `.bk2`/`.bik` movie paths from indexed archives (`common.rpf`,
/// `pack/story000/story000.rpf`, and any other indexed archive containing Bink XMLs).
pub fn collect_xml_paths(game_root: &Path, work_dir: &Path) -> Vec<String> {
    use std::collections::HashSet;
    let idx_dir = work_dir.join("index");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let archives = ["common.rpf", "pack/story000/story000.rpf", "pack/shared_minigame000/shared_minigame000.rpf", "data.rpf"];
    for arch in archives {
        let ixp = crate::scan::index_path(&idx_dir, arch);
        let Ok(ix) = crate::scan::load_index(&ixp) else { continue };
        let arch_path = game_root.join(arch);
        if !arch_path.exists() {
            continue;
        }
        for e in ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Xml) {
            let Ok(bytes) = crate::scan::read_entry(&arch_path, e) else { continue };
            if !bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b".bk2") || w.eq_ignore_ascii_case(b".bik")) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            for p in parse_bink_xml_paths(&text) {
                if seen.insert(p.to_ascii_lowercase()) {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

/// Attach `file_id`, `name`, and `category` to carved `movies` using the archive's
/// RPF9 table of contents (`COL_FILE_ID`) and `BINK_FILE` XML paths. Returns
/// `(with_file_id, named)` counts; silently returns `(0, 0)` when the TOC cannot
/// be read (e.g. non-Windows hosts or missing game executable).
pub fn resolve_names(game_root: &Path, work_dir: &Path, archive: &Path, movies: &mut [Movie]) -> (usize, usize) {
    let Ok(mut cipher) = crate::gamecipher::open(game_root) else { return (0, 0) };
    let Ok(mut f) = std::fs::File::open(archive) else { return (0, 0) };
    let Ok(ids) = crate::rpf9toc::file_ids(cipher.as_mut(), &mut f) else { return (0, 0) };
    let mut off_to_id = std::collections::HashMap::with_capacity(ids.len());
    for (fid, offs) in ids {
        for off in offs {
            off_to_id.insert(off, fid);
        }
    }
    let paths = collect_xml_paths(game_root, work_dir);
    let name_map = build_name_map(&paths);
    let (mut with_id, mut named) = (0usize, 0usize);
    for m in movies.iter_mut() {
        if let Some(&fid) = off_to_id.get(&m.offset) {
            m.file_id = Some(format!("{fid:016x}"));
            with_id += 1;
            if let Some(rel) = name_map.get(&fid) {
                m.category = movie_category(rel);
                m.name = Some(rel.clone());
                named += 1;
            }
        }
    }
    (with_id, named)
}

/// Find every Bink file in `archive`: check each 4 KiB boundary, skip to the
/// end of each file found. Reads the archive once, in order.
pub fn scan(archive: &Path, progress: &Progress) -> Result<Vec<Movie>> {
    const ALIGN: u64 = 4096;
    let mut f = std::fs::File::open(archive)?;
    let len = f.metadata()?.len();
    let mut out = Vec::new();
    let mut pos = 0u64;
    // Header probes need the frame table: read up to 256 KiB per candidate.
    let mut probe = vec![0u8; 256 << 10];
    // Bulk buffer for boundary checks.
    let chunk = 32u64 << 20;
    let mut buf = vec![0u8; chunk as usize];
    let mut buf_at = u64::MAX;
    let mut buf_len = 0usize;
    let mut last_report = 0u64;
    while pos + 64 <= len {
        if pos < buf_at || pos + 4 > buf_at + buf_len as u64 {
            f.seek(SeekFrom::Start(pos))?;
            buf_len = read_full(&mut f, &mut buf)?;
            buf_at = pos;
            if buf_len < 4 {
                break;
            }
        }
        let i = (pos - buf_at) as usize;
        let s = &buf[i..i + 3];
        if s == b"KB2" || s == b"BIK" {
            f.seek(SeekFrom::Start(pos))?;
            let n = read_full(&mut f, &mut probe)?;
            if let Some(m) = parse(&probe[..n], pos, len - pos) {
                pos = (pos + m.size).div_ceil(ALIGN) * ALIGN;
                out.push(m);
                continue;
            }
        }
        pos += ALIGN;
        if pos - last_report > 256 << 20 {
            last_report = pos;
            progress("scan", pos, len);
        }
    }
    progress("scan", len, len);
    Ok(out)
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = f.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

/// Copy one movie out (streamed, 8 MiB at a time).
pub fn extract(archive: &Path, m: &Movie, dest: &Path) -> Result<()> {
    let mut f = std::fs::File::open(archive)?;
    f.seek(SeekFrom::Start(m.offset))?;
    let mut w = crate::atomic::AtomicFile::create(dest)?;
    let mut left = m.size;
    let mut buf = vec![0u8; 8 << 20];
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n])?;
        w.write_all(&buf[..n])?;
        left -= n as u64;
    }
    w.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_bink2_header() {
        let mut b = vec![0u8; 48 + 12 + 3 * 4];
        b[0..4].copy_from_slice(b"KB2n");
        let size = b.len() as u32 + 100;
        b[4..8].copy_from_slice(&(size - 8).to_le_bytes());
        for (o, v) in [(8, 2u32), (16, 2), (20, 1920), (24, 1080), (28, 30), (32, 1), (40, 1)] {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[52..56].copy_from_slice(&(48000u32 | (0x2000 << 16)).to_le_bytes());
        let t = 60;
        for (i, v) in [72u32 | 1, 120, size].iter().enumerate() {
            b[t + i * 4..t + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let m = parse(&b, 0, 1 << 20).unwrap();
        assert_eq!((m.width, m.height, m.frames, m.keyframes), (1920, 1080, 2, 1));
        assert_eq!(m.audio[0].sample_rate, 48000);
        assert!(m.audio[0].stereo && m.frame_table_ok);
    }

    #[test]
    fn normalizes_bink_paths_and_categories() {
        assert_eq!(normalize_movie_path("$(common)/movies/cat_a/CLIP_01.bk2").as_deref(), Some("cat_a/CLIP_01.bk2"));
        assert_eq!(normalize_movie_path(r"$(pack)\movies\sub\dir\clip_02.BIK").as_deref(), Some("sub/dir/clip_02.BIK"));
        assert_eq!(normalize_movie_path("movies/root_clip.bk2").as_deref(), Some("root_clip.bk2"));
        assert_eq!(normalize_movie_path("   "), None);
        assert_eq!(movie_category("cat_a/CLIP_01.bk2").as_deref(), Some("cat_a"));
        assert_eq!(movie_category("root_clip.bk2"), None);
    }

    #[test]
    fn parses_bink_xml_and_matches_asset_ids() {
        let xml = r#"
            <CDataFileMgr__ContentsOfDataFileXml>
              <dataFiles>
                <Item><filename>$(common)/movies/alpha/INTRO_01.bk2</filename><fileType>BINK_FILE</fileType></Item>
                <Item><filename>$(common)/data/other.meta</filename><fileType>META_FILE</fileType></Item>
                <Item><filename>$(story)/movies/beta/CLIP_02.BIK</filename><fileType>BINK_FILE</fileType></Item>
              </dataFiles>
            </CDataFileMgr__ContentsOfDataFileXml>
        "#;
        let paths = parse_bink_xml_paths(xml);
        assert_eq!(paths, vec!["alpha/INTRO_01.bk2", "beta/CLIP_02.BIK"]);
        let map = build_name_map(&paths);
        let h1 = crate::meta7a::asset_id("movies/alpha/intro_01.bk2");
        let h2 = crate::meta7a::asset_id("movies/beta/clip_02.bik");
        assert_eq!(map.get(&h1).map(String::as_str), Some("alpha/INTRO_01.bk2"));
        assert_eq!(map.get(&h2).map(String::as_str), Some("beta/CLIP_02.BIK"));
    }
}
