//! Complete retail `Schema 18` (`Speech`) audio metadata decoder and
//! `WaveSlotsList` ambient wave-slot manifest parser (`sixng speech-meta`).
//!
//! Decodes all retail `Schema 18` (`0x045a88ea`) files across `audio.rpf`,
//! `pack/shared_minigame000/shared_minigame000.rpf`, and
//! `pack/story000/story000.rpf`, plus the plaintext NUL-delimited
//! `WaveSlotsList` manifest in `audio.rpf`.
//!
//! ## `Schema 18` (`Speech`) object families
//! 1. **Numbered bank references (`BankRef`):** `5 B` objects with `d[0] == 2`
//!    and `name_hash < 65536`: `{ u8 class=2, u32 container_hash }`. Maps a
//!    compact 16-bit bank ref ID to its audio bank container hash.
//! 2. **Voice context tables (`VoiceTable`):**
//!    - `+0x00`: `u32 n_contexts`
//!    - `+0x04`: `n_contexts × 8 B` sorted by ascending `context_hash`:
//!      `{ u32 context_hash, u16 bank_ref, u16 takes }`
//!    - `+4 + 8*n_contexts`: `u32 n_ext` (previously assumed to be a constant
//!      zero trailer; retail open-world voices carry `n_ext > 0` secondary
//!      entries!)
//!    - `+8 + 8*n_contexts`: `n_ext × 8 B`: `{ u32 context_hash, u32 count }`
//!      secondary variation / override entries.
//!    Exact byte length invariant: `len == 8 + 8 * n_contexts + 8 * n_ext`.
//! 3. **Reverse context-to-voice index lists (`ContextVoiceList`):**
//!    - `{ u8 count, count × u16 voice_index }` (`len == 1 + 2 * count`,
//!      non-numbered `name_hash >= 65536` when `len == 5 && d[0] == 2`).
//! 4. **Speech variation sets (`VariationSet`):**
//!    - `{ u8 count, count × 12 B { u32 voice_hash, u32 context_hash, u32 variation } }`
//!      (`len == 1 + 12 * count`). `voice_hash` is stored **already finalized**
//!      (canonical `VoiceTable.voice_hash`), whereas `context_hash` is the
//!      **unavalanched** lowercase joaat of the context name.
//! 5. **Speech exchange / redirect rules (`ExchangeRule` / VCM):**
//!    - `{ u32 src_voice_hash, u32 src_context_hash, u8 count, count × 12 B { u32 dst_voice_hash, u32 dst_context_hash, u32 variation } }`
//!      (`len == 9 + 12 * count`). Keyed by `joaat(format!("{}_{}_VCM", src_voice_final, ctx_final))`.
//!      Unlike `VariationSet`, both `src_voice_hash` and `targets[i].voice_hash`
//!      are stored **unavalanched** — apply [`joaat_finalize`] to obtain the
//!      canonical `VoiceTable.voice_hash`.
//! 6. **Speech 4-byte reference lists (`SpeechRefList`):**
//!    - `{ u32 voice_hash, u32 context_hash, u8 count, count × u32 ref_id }`
//!      (`len == 9 + 4 * count`).
//! 7. **Data-offset index tables (`OffsetTable`):**
//!    - Large `u32` arrays (`len >= 1024 && len % 4 == 0`) whose entries are all
//!      valid offsets (`< data_len`) into the file's object pool.
//!
//! ## Closed-form ambient subtitle & AWC stream derivation
//! Given a `VoiceTable` entry `(voice_hash, ctx_unav, variation)` (`1..=takes`):
//! 1. Optional VCM redirect ([`VcmIndex::resolve`]): look up
//!    `vcm_key_hash(voice_hash, ctx_unav)` (`joaat("%u_%u_VCM")`), verify
//!    `joaat_finalize(src_voice_unav) == voice_hash`, and if `1 <= variation <= count`
//!    replace `(voice_hash, ctx_unav, variation)` with
//!    `(joaat_finalize(dst_voice_unav), dst_ctx_unav, dst_variation)`.
//! 2. Finalize context hash: `ctx_hash = joaat_finalize(ctx_unav)`.
//! 3. Combine: `combined = if out_voice == ctx_hash { orig_voice } else { ctx_hash ^ out_voice }`.
//! 4. Format unpadded uppercase hex + 2-digit variation (`format!("{combined:X}_{variation:02}")`)
//!    and hash with lowercase unseeded joaat -> `subtitle_key` ([`ambient_subtitle_key`]).
//! 5. Resume joaat from `ctx_unav` with `format!("_{variation:02}")` and mask to
//!    29 bits -> AWC `stream_id` ([`ambient_wave_stream_id`]).
//!
//! ## `WaveSlotsList` manifest (`audio.rpf`)
//! - NUL-delimited ASCII table listing audio wave slot identifiers (such as
//!   `AMB_STREAM_*`, `WALLA_*`, `BankSizes`, `WaveSlotsList`).

use crate::audiometa::{self, MAGIC, SCHEMA_SPEECH};
use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::scan;
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

fn ru16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn ru32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// One numbered class-2 bank reference (`id -> container_hash`).
#[derive(Debug, Clone, Serialize)]
pub struct BankRef {
    pub id: u16,
    pub container_hash: String,
}

/// One primary context entry inside a voice table.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceContext {
    pub context_hash: String,
    pub bank_ref: u16,
    pub container_hash: String,
    pub takes: u16,
}

/// One secondary / extended context entry (`n_ext > 0`) inside a voice table.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceExtEntry {
    pub context_hash: String,
    pub count: u32,
}

/// Decoded Schema 18 voice table (`u32 n_ctx + n_ctx*8 + u32 n_ext + n_ext*8`).
#[derive(Debug, Clone, Serialize)]
pub struct VoiceTable {
    pub archive: String,
    pub file_offset: String,
    pub voice_hash: String,
    pub context_count: usize,
    pub ext_count: usize,
    pub total_takes: u64,
    pub contexts: Vec<VoiceContext>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ext_entries: Vec<VoiceExtEntry>,
}

/// Reverse index mapping a context hash to `u16` voice indices.
#[derive(Debug, Clone, Serialize)]
pub struct ContextVoiceList {
    pub archive: String,
    pub file_offset: String,
    pub key_hash: String,
    pub voice_indices: Vec<u16>,
}

/// One `(voice_hash, context_hash, variation)` 12-byte target tuple.
///
/// Note: in [`VariationSet`], `voice_hash` is already finalized (canonical
/// `VoiceTable.voice_hash`); in [`ExchangeRule`], `voice_hash` is stored
/// unavalanched (apply [`joaat_finalize`] to obtain the canonical voice hash).
/// In both families `context_hash` is unavalanched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpeechTarget {
    pub voice_hash: String,
    pub context_hash: String,
    pub variation: u32,
}

/// Speech variation set (`len == 1 + 12 * count`; `entries[].voice_hash` is finalized).
#[derive(Debug, Clone, Serialize)]
pub struct VariationSet {
    pub archive: String,
    pub file_offset: String,
    pub key_hash: String,
    pub entries: Vec<SpeechTarget>,
}

/// Speech exchange / VCM redirect rule (`len == 9 + 12 * count`).
///
/// Keyed by [`vcm_key_hash`]; `src_voice_hash` and `targets[].voice_hash` are
/// stored unavalanched (call [`joaat_finalize`] for the canonical voice hash).
#[derive(Debug, Clone, Serialize)]
pub struct ExchangeRule {
    pub archive: String,
    pub file_offset: String,
    pub key_hash: String,
    pub src_voice_hash: String,
    pub src_context_hash: String,
    pub targets: Vec<SpeechTarget>,
}

/// Speech 4-byte reference list (`len == 9 + 4 * count`).
#[derive(Debug, Clone, Serialize)]
pub struct SpeechRefList {
    pub archive: String,
    pub file_offset: String,
    pub key_hash: String,
    pub voice_hash: String,
    pub context_hash: String,
    pub refs: Vec<u32>,
}

/// Large `u32` data-offset index table inside a Schema 18 file.
#[derive(Debug, Clone, Serialize)]
pub struct OffsetTable {
    pub key_hash: String,
    pub entry_count: usize,
    pub byte_len: usize,
}

/// Per-file decode report for one Schema 18 `Speech` binary.
#[derive(Debug, Clone, Serialize)]
pub struct SpeechFileReport {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    pub total_objects: usize,
    pub bank_refs: usize,
    pub voices: usize,
    pub extended_voices: usize,
    pub voice_contexts: usize,
    pub voice_ext_entries: usize,
    pub voice_total_takes: u64,
    pub context_voice_lists: usize,
    pub variation_sets: usize,
    pub variation_targets: usize,
    pub exchange_rules: usize,
    pub exchange_targets: usize,
    pub ref_lists: usize,
    pub offset_tables: Vec<OffsetTable>,
    pub other_objects: usize,
}

/// Plaintext NUL-delimited `WaveSlotsList` manifest (`audio.rpf`).
#[derive(Debug, Clone, Serialize)]
pub struct WaveSlotsManifest {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    pub slot_count: usize,
    pub prefix_counts: BTreeMap<String, usize>,
    pub slots: Vec<String>,
}

/// Full decoded payload of one Schema 18 file.
pub struct DecodedSpeechFile {
    pub report: SpeechFileReport,
    pub bank_refs: Vec<BankRef>,
    pub voices: Vec<VoiceTable>,
    pub context_lists: Vec<ContextVoiceList>,
    pub variations: Vec<VariationSet>,
    pub exchanges: Vec<ExchangeRule>,
    pub ref_lists: Vec<SpeechRefList>,
}

/// ASCII-lowercased joaat per-byte loop without the final avalanche.
pub fn joaat_step(mut h: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h
}

/// Final joaat avalanche (`h += h << 3; h ^= h >> 11; h += h << 15`).
pub fn joaat_finalize(mut h: u32) -> u32 {
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Key hash of a Schema 18 `ExchangeRule` (VCM redirect) for `(voice_hash, ctx_unav)`:
/// `joaat(format!("{voice_hash}_{}_VCM", joaat_finalize(ctx_unav)))`.
pub fn vcm_key_hash(voice_hash: u32, ctx_unav: u32) -> u32 {
    let ctx_fin = joaat_finalize(ctx_unav);
    crate::meta7a::joaat(&format!("{voice_hash}_{ctx_fin}_VCM"))
}

/// Closed-form 29-bit AWC stream id for an ambient take `(ctx_unav, variation)`
/// without needing the plaintext context string.
///
/// Resumes joaat from the unavalanched `ctx_unav` with `"_{variation:02}"`,
/// finalizes, and masks to 29 bits (`& 0x1FFF_FFFF`).
pub fn ambient_wave_stream_id(ctx_unav: u32, variation: u32) -> u32 {
    let suf = format!("_{variation:02}");
    joaat_finalize(joaat_step(ctx_unav, suf.as_bytes())) & 0x1FFF_FFFF
}

/// Closed-form ambient subtitle label (`"%X_%02d"`, unpadded hex) and 32-bit
/// localized text-table key (`joaat(lowercase label)`).
///
/// Matches the engine's ambient subtitle derivation:
/// - `ctx_fin = joaat_finalize(out_ctx_unav)`
/// - `combined = if out_voice_hash == ctx_fin { orig_voice_hash } else { ctx_fin ^ out_voice_hash }`
/// - `label = format!("{combined:X}_{out_variation:02}")` (no leading-zero hex padding)
/// - `subtitle_key = joaat(label)`
pub fn ambient_subtitle_key(
    orig_voice_hash: u32,
    out_voice_hash: u32,
    out_ctx_unav: u32,
    out_variation: u32,
) -> (String, u32) {
    let ctx_fin = joaat_finalize(out_ctx_unav);
    let combined = if out_voice_hash == ctx_fin {
        orig_voice_hash
    } else {
        ctx_fin ^ out_voice_hash
    };
    let label = format!("{combined:X}_{out_variation:02}");
    let key = crate::meta7a::joaat(&label);
    (label, key)
}

/// Resolved ambient speech take (post-VCM redirect, subtitle key, and AWC stream id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedAmbientSpeech {
    pub orig_voice_hash: u32,
    pub voice_hash: u32,
    pub ctx_unav: u32,
    pub ctx_hash: u32,
    pub variation: u32,
    pub subtitle_label: String,
    pub subtitle_key: u32,
    pub stream_id: u32,
    pub redirected: bool,
}

#[derive(Debug, Clone)]
struct VcmEntry {
    src_voice_final: u32,
    targets: Vec<(u32, u32, u32)>,
}

/// Lookup index over Schema 18 `ExchangeRule` (VCM) redirect records.
#[derive(Debug, Clone, Default)]
pub struct VcmIndex {
    by_key: HashMap<u32, Vec<VcmEntry>>,
}

impl VcmIndex {
    /// Build a VCM redirect index from decoded Schema 18 [`ExchangeRule`] records.
    pub fn from_rules(rules: &[ExchangeRule]) -> Self {
        let mut by_key: HashMap<u32, Vec<VcmEntry>> = HashMap::new();
        for r in rules {
            let (Ok(kh), Ok(sv_unav)) = (
                u32::from_str_radix(&r.key_hash, 16),
                u32::from_str_radix(&r.src_voice_hash, 16),
            ) else {
                continue;
            };
            let src_voice_final = joaat_finalize(sv_unav);
            let mut targets = Vec::with_capacity(r.targets.len());
            for t in &r.targets {
                let (Ok(dv_unav), Ok(dc_unav)) = (
                    u32::from_str_radix(&t.voice_hash, 16),
                    u32::from_str_radix(&t.context_hash, 16),
                ) else {
                    targets.clear();
                    break;
                };
                targets.push((joaat_finalize(dv_unav), dc_unav, t.variation));
            }
            if !targets.is_empty() {
                by_key.entry(kh).or_default().push(VcmEntry { src_voice_final, targets });
            }
        }
        Self { by_key }
    }

    /// Resolve `(voice_hash, ctx_unav, variation)` through any matching VCM
    /// redirect and compute its closed-form subtitle key and 29-bit AWC stream id.
    pub fn resolve(&self, voice_hash: u32, ctx_unav: u32, variation: u32) -> ResolvedAmbientSpeech {
        let mut out_voice = voice_hash;
        let mut out_ctx = ctx_unav;
        let mut out_var = variation;
        let mut redirected = false;

        if variation > 0 {
            let kh = vcm_key_hash(voice_hash, ctx_unav);
            if let Some(entries) = self.by_key.get(&kh) {
                if let Some(entry) = entries.iter().find(|e| e.src_voice_final == voice_hash) {
                    if let Some(&(dv, dc, dvar)) = entry.targets.get((variation - 1) as usize) {
                        out_voice = dv;
                        out_ctx = dc;
                        out_var = dvar;
                        redirected = true;
                    }
                }
            }
        }

        let ctx_hash = joaat_finalize(out_ctx);
        let (subtitle_label, subtitle_key) = ambient_subtitle_key(voice_hash, out_voice, out_ctx, out_var);
        let stream_id = ambient_wave_stream_id(out_ctx, out_var);
        ResolvedAmbientSpeech {
            orig_voice_hash: voice_hash,
            voice_hash: out_voice,
            ctx_unav: out_ctx,
            ctx_hash,
            variation: out_var,
            subtitle_label,
            subtitle_key,
            stream_id,
            redirected,
        }
    }
}

/// Check whether a raw `bin` entry is a Schema 18 (`Speech`) audio metadata file.
pub fn is_speech_schema18(raw: &[u8]) -> bool {
    raw.len() >= 16 && ru32(raw, 0) == SCHEMA_SPEECH && ru32(raw, 8) == MAGIC
}

/// Check whether a raw `bin` entry is the plaintext `WaveSlotsList` manifest.
pub fn is_wave_slots_manifest(raw: &[u8]) -> bool {
    raw.len() >= 32
        && raw.len() <= 256 * 1024
        && raw.iter().all(|&b| b == 0 || (0x20..0x7f).contains(&b))
        && raw.windows(b"WaveSlotsList".len()).any(|w| w == b"WaveSlotsList")
}

/// Parse a plaintext NUL-delimited `WaveSlotsList` manifest.
pub fn parse_wave_slots(archive: &str, entry_id: &str, offset: u64, raw: &[u8]) -> Result<WaveSlotsManifest> {
    if !is_wave_slots_manifest(raw) {
        bail!("not a WaveSlotsList manifest");
    }
    let slots: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();
    for s in &slots {
        let prefix = s.split('_').take(2).collect::<Vec<_>>().join("_");
        *prefix_counts.entry(prefix).or_default() += 1;
    }
    Ok(WaveSlotsManifest {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: format!("{offset:x}"),
        slot_count: slots.len(),
        prefix_counts,
        slots,
    })
}

/// Parse one Schema 18 (`Speech`) binary into all constituent object families.
pub fn parse_speech_file(archive: &str, entry_id: &str, offset: u64, raw: &[u8]) -> Result<DecodedSpeechFile> {
    if !is_speech_schema18(raw) {
        bail!("not a Schema 18 Speech file");
    }
    let m = audiometa::parse(raw)?;
    let data_len = m.data_len;
    let file_off_hex = format!("{offset:x}");

    let obj_slice = |o: &audiometa::Object| -> Option<&[u8]> {
        let start = 8 + o.offset as usize;
        let end = start.checked_add(o.size as usize)?;
        raw.get(start..end)
    };

    // Pass 1: collect numbered class-2 bank refs (id < 65536, len == 5, d[0] == 2).
    let mut bank_map: HashMap<u16, u32> = HashMap::new();
    let mut bank_refs = Vec::new();
    for o in &m.objects {
        let Ok(nh) = u32::from_str_radix(&o.hash, 16) else { continue };
        let Some(d) = obj_slice(o) else { continue };
        if nh < 65536 && d.len() == 5 && d[0] == 2 {
            let id = nh as u16;
            let ch = ru32(d, 1);
            bank_map.insert(id, ch);
            bank_refs.push(BankRef { id, container_hash: format!("{ch:08x}") });
        }
    }
    bank_refs.sort_by_key(|b| b.id);

    let mut voices = Vec::new();
    let mut context_lists = Vec::new();
    let mut variations = Vec::new();
    let mut exchanges = Vec::new();
    let mut ref_lists = Vec::new();
    let mut offset_tables = Vec::new();
    let mut extended_voices = 0usize;
    let mut voice_contexts = 0usize;
    let mut voice_ext_entries = 0usize;
    let mut voice_total_takes = 0u64;
    let mut variation_targets = 0usize;
    let mut exchange_targets = 0usize;
    let mut other_objects = 0usize;

    // Pass 2: classify every object.
    for o in &m.objects {
        let Ok(nh) = u32::from_str_radix(&o.hash, 16) else {
            other_objects += 1;
            continue;
        };
        let Some(d) = obj_slice(o) else {
            other_objects += 1;
            continue;
        };

        // Magic header pseudo-object at offset 0.
        if o.offset == 0 && d.len() == 4 && ru32(d, 0) == MAGIC {
            continue;
        }

        // Already classified as numbered class-2 bank ref.
        if nh < 65536 && d.len() == 5 && d[0] == 2 {
            continue;
        }

        // 1. Voice table: u32 n_ctx + n_ctx*{u32 ctx, u16 bank_ref, u16 takes} + u32 n_ext + n_ext*{u32 ctx, u32 val}
        if d.len() >= 16 && !bank_map.is_empty() {
            let n_ctx = ru32(d, 0) as usize;
            let ext_pos = 4usize.saturating_add(n_ctx.saturating_mul(8));
            if n_ctx > 0 && n_ctx <= 50_000 && ext_pos + 4 <= d.len() {
                let n_ext = ru32(d, ext_pos) as usize;
                let expected = ext_pos + 4 + n_ext.saturating_mul(8);
                if expected == d.len() {
                    let mut ok = true;
                    let mut last_h: Option<u32> = None;
                    let mut ctxs = Vec::with_capacity(n_ctx);
                    let mut takes_sum = 0u64;
                    for k in 0..n_ctx {
                        let e = 4 + 8 * k;
                        let ch = ru32(d, e);
                        let bref = ru16(d, e + 4);
                        let takes = ru16(d, e + 6);
                        let Some(&container) = bank_map.get(&bref) else {
                            ok = false;
                            break;
                        };
                        if last_h.is_some_and(|prev| ch <= prev) {
                            ok = false;
                            break;
                        }
                        last_h = Some(ch);
                        takes_sum += takes as u64;
                        ctxs.push(VoiceContext {
                            context_hash: format!("{ch:08x}"),
                            bank_ref: bref,
                            container_hash: format!("{container:08x}"),
                            takes,
                        });
                    }
                    if ok {
                        let mut exts = Vec::with_capacity(n_ext);
                        for k in 0..n_ext {
                            let e = ext_pos + 4 + 8 * k;
                            exts.push(VoiceExtEntry {
                                context_hash: format!("{:08x}", ru32(d, e)),
                                count: ru32(d, e + 4),
                            });
                        }
                        if n_ext > 0 {
                            extended_voices += 1;
                        }
                        voice_contexts += ctxs.len();
                        voice_ext_entries += exts.len();
                        voice_total_takes += takes_sum;
                        voices.push(VoiceTable {
                            archive: archive.to_string(),
                            file_offset: file_off_hex.clone(),
                            voice_hash: o.hash.clone(),
                            context_count: ctxs.len(),
                            ext_count: exts.len(),
                            total_takes: takes_sum,
                            contexts: ctxs,
                            ext_entries: exts,
                        });
                        continue;
                    }
                }
            }
        }

        // 2. Speech exchange / redirect rule: {u32 src_voice, u32 src_ctx, u8 count, count * {u32 v, u32 c, u32 var}}
        if d.len() >= 21 && d[8] > 0 && d.len() == 9 + 12 * (d[8] as usize) {
            let n = d[8] as usize;
            let mut targets = Vec::with_capacity(n);
            let mut sane = true;
            for k in 0..n {
                let e = 9 + 12 * k;
                let var = ru32(d, e + 8);
                if var > 10_000 {
                    sane = false;
                    break;
                }
                targets.push(SpeechTarget {
                    voice_hash: format!("{:08x}", ru32(d, e)),
                    context_hash: format!("{:08x}", ru32(d, e + 4)),
                    variation: var,
                });
            }
            if sane {
                exchange_targets += targets.len();
                exchanges.push(ExchangeRule {
                    archive: archive.to_string(),
                    file_offset: file_off_hex.clone(),
                    key_hash: o.hash.clone(),
                    src_voice_hash: format!("{:08x}", ru32(d, 0)),
                    src_context_hash: format!("{:08x}", ru32(d, 4)),
                    targets,
                });
                continue;
            }
        }

        // 3. Speech variation set: {u8 count, count * {u32 v, u32 c, u32 var}}
        if d.len() >= 13 && d[0] > 0 && d.len() == 1 + 12 * (d[0] as usize) {
            let n = d[0] as usize;
            let mut entries = Vec::with_capacity(n);
            let mut sane = true;
            for k in 0..n {
                let e = 1 + 12 * k;
                let var = ru32(d, e + 8);
                if var > 10_000 {
                    sane = false;
                    break;
                }
                entries.push(SpeechTarget {
                    voice_hash: format!("{:08x}", ru32(d, e)),
                    context_hash: format!("{:08x}", ru32(d, e + 4)),
                    variation: var,
                });
            }
            if sane {
                variation_targets += entries.len();
                variations.push(VariationSet {
                    archive: archive.to_string(),
                    file_offset: file_off_hex.clone(),
                    key_hash: o.hash.clone(),
                    entries,
                });
                continue;
            }
        }

        // 4. Reverse context->voice u16 index list: {u8 count, count * u16}
        if d.len() >= 3 && d[0] > 0 && d.len() == 1 + 2 * (d[0] as usize) {
            let n = d[0] as usize;
            let voice_indices = (0..n).map(|k| ru16(d, 1 + 2 * k)).collect();
            context_lists.push(ContextVoiceList {
                archive: archive.to_string(),
                file_offset: file_off_hex.clone(),
                key_hash: o.hash.clone(),
                voice_indices,
            });
            continue;
        }

        // 5. Speech 4-byte reference list: {u32 voice, u32 ctx, u8 count, count * u32}
        if d.len() >= 13 && d[8] > 0 && d.len() == 9 + 4 * (d[8] as usize) {
            let n = d[8] as usize;
            let refs = (0..n).map(|k| ru32(d, 9 + 4 * k)).collect();
            ref_lists.push(SpeechRefList {
                archive: archive.to_string(),
                file_offset: file_off_hex.clone(),
                key_hash: o.hash.clone(),
                voice_hash: format!("{:08x}", ru32(d, 0)),
                context_hash: format!("{:08x}", ru32(d, 4)),
                refs,
            });
            continue;
        }

        // 6. Large u32 data-offset index table (all or nearly all words < data_len).
        if d.len() >= 1024 && d.len() % 4 == 0 {
            let n_words = d.len() / 4;
            let in_range = d.chunks_exact(4).filter(|c| u32::from_le_bytes((*c).try_into().unwrap()) < data_len).count();
            if in_range * 100 >= n_words * 99 {
                offset_tables.push(OffsetTable {
                    key_hash: o.hash.clone(),
                    entry_count: n_words,
                    byte_len: d.len(),
                });
                continue;
            }
        }

        other_objects += 1;
    }

    let report = SpeechFileReport {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: file_off_hex,
        total_objects: m.objects.len(),
        bank_refs: bank_refs.len(),
        voices: voices.len(),
        extended_voices,
        voice_contexts,
        voice_ext_entries,
        voice_total_takes,
        context_voice_lists: context_lists.len(),
        variation_sets: variations.len(),
        variation_targets,
        exchange_rules: exchanges.len(),
        exchange_targets,
        ref_lists: ref_lists.len(),
        offset_tables,
        other_objects,
    };

    Ok(DecodedSpeechFile {
        report,
        bank_refs,
        voices,
        context_lists,
        variations,
        exchanges,
        ref_lists,
    })
}

/// Aggregate summary across all Schema 18 files and `WaveSlotsList` in an archive.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SpeechMetaSummary {
    pub archive: String,
    pub speech_files: usize,
    pub total_objects: usize,
    pub bank_refs: usize,
    pub voices: usize,
    pub extended_voices: usize,
    pub voice_contexts: usize,
    pub voice_ext_entries: usize,
    pub voice_total_takes: u64,
    pub context_voice_lists: usize,
    pub variation_sets: usize,
    pub variation_targets: usize,
    pub exchange_rules: usize,
    pub exchange_targets: usize,
    pub ref_lists: usize,
    pub offset_tables: usize,
    pub other_objects: usize,
    pub failures: usize,
    pub wave_slot_manifests: usize,
    pub total_wave_slots: usize,
    pub files: Vec<SpeechFileReport>,
}

/// Stitch an audio metadata entry whose trailing index tables were split across
/// an uncompressed 64 KiB-multiple gap before the next `bin` entry (as occurs
/// in `pack/story000/story000.rpf`'s Schema 18 file).
fn stitch_split_entry(path: &Path, e: &scan::Entry, b: &[u8], by_off: &[&scan::Entry]) -> Option<Vec<u8>> {
    let last = e.streams.last()?;
    let end = (last[0] + last[1] + 15) & !15;
    let next = by_off.iter().find(|x| x.off >= end)?;
    let gap = next.off - end;
    if gap % 0x10000 != 0 || gap > 64 * 0x10000 || b.len() < 8 {
        return None;
    }
    let data_end = 8 + ru32(b, 4) as u64;
    if (b.len() as u64) < data_end {
        return None;
    }
    let tail = scan::read_entry(path, next).ok()?;
    let mut full = b.to_vec();
    full.resize(b.len() + gap as usize, 0);
    full.extend_from_slice(&tail);
    Some(full)
}

/// Extract all Schema 18 (`Speech`) files and `WaveSlotsList` manifests from an
/// indexed archive (`audio.rpf`, `shared_minigame000.rpf`, `story000.rpf`).
pub fn extract_from_archive(
    work: &Path,
    archive: &ArchiveInfo,
) -> Result<(SpeechMetaSummary, Vec<DecodedSpeechFile>, Vec<WaveSlotsManifest>)> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;

    let mut bins: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == Kind::Bin && !e.streams.is_empty()).collect();
    bins.sort_by_key(|e| e.off);

    let mut summary = SpeechMetaSummary { archive: archive.id.clone(), ..Default::default() };
    let mut decoded_files = Vec::new();
    let mut wave_manifests = Vec::new();

    for &e in &bins {
        let Ok(raw) = scan::read_entry(&archive.path, e) else { continue };
        if is_speech_schema18(&raw) {
            let res = parse_speech_file(&archive.id, &e.id, e.off, &raw).or_else(|err| {
                if let Some(full) = stitch_split_entry(&archive.path, e, &raw, &bins) {
                    parse_speech_file(&archive.id, &e.id, e.off, &full)
                } else {
                    Err(err)
                }
            });
            match res {
                Ok(dec) => {
                    let r = &dec.report;
                    summary.speech_files += 1;
                    summary.total_objects += r.total_objects;
                    summary.bank_refs += r.bank_refs;
                    summary.voices += r.voices;
                    summary.extended_voices += r.extended_voices;
                    summary.voice_contexts += r.voice_contexts;
                    summary.voice_ext_entries += r.voice_ext_entries;
                    summary.voice_total_takes += r.voice_total_takes;
                    summary.context_voice_lists += r.context_voice_lists;
                    summary.variation_sets += r.variation_sets;
                    summary.variation_targets += r.variation_targets;
                    summary.exchange_rules += r.exchange_rules;
                    summary.exchange_targets += r.exchange_targets;
                    summary.ref_lists += r.ref_lists;
                    summary.offset_tables += r.offset_tables.len();
                    summary.other_objects += r.other_objects;
                    summary.files.push(r.clone());
                    decoded_files.push(dec);
                }
                Err(_) => summary.failures += 1,
            }
        } else if is_wave_slots_manifest(&raw) {
            if let Ok(wm) = parse_wave_slots(&archive.id, &e.id, e.off, &raw) {
                summary.wave_slot_manifests += 1;
                summary.total_wave_slots += wm.slot_count;
                wave_manifests.push(wm);
            }
        }
    }

    Ok((summary, decoded_files, wave_manifests))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assemble a minimal valid `audiometa` Schema 18 binary from `(name_hash, bytes)` entries.
    fn build_schema18(entries: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut data = MAGIC.to_le_bytes().to_vec();
        let mut index = vec![(0x0000_0000u32, 0u32)];
        for (h, body) in entries {
            let off = data.len() as u32;
            data.extend_from_slice(body);
            index.push((*h, off));
        }
        let mut out = Vec::new();
        out.extend_from_slice(&SCHEMA_SPEECH.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        // Two empty tables (len=4, count=0)
        for v in [4u32, 0, 4, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        for (h, off) in index {
            out.extend_from_slice(&h.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_all_schema18_speech_families() -> Result<()> {
        // 1. Bank ref #7 -> container 0xc0ffee01
        let mut bank7 = vec![2u8];
        bank7.extend_from_slice(&0xc0ff_ee01u32.to_le_bytes());

        // 2. Extended voice table (2 primary contexts + 1 ext entry)
        let mut voice = Vec::new();
        voice.extend_from_slice(&2u32.to_le_bytes());
        for (ctx, takes) in [(0x1000_0001u32, 3u16), (0x2000_0002u32, 5u16)] {
            voice.extend_from_slice(&ctx.to_le_bytes());
            voice.extend_from_slice(&7u16.to_le_bytes());
            voice.extend_from_slice(&takes.to_le_bytes());
        }
        voice.extend_from_slice(&1u32.to_le_bytes());
        voice.extend_from_slice(&0x1000_0001u32.to_le_bytes());
        voice.extend_from_slice(&4u32.to_le_bytes());

        // 3. Context -> voice reverse list (2 u16 voice IDs; len == 5 && d[0] == 2, non-numbered hash!)
        let mut ctx_list = vec![2u8];
        ctx_list.extend_from_slice(&101u16.to_le_bytes());
        ctx_list.extend_from_slice(&202u16.to_le_bytes());

        // 4. Variation set (2 × 12 B targets)
        let mut var_set = vec![2u8];
        for var in [1u32, 2u32] {
            var_set.extend_from_slice(&0xaaaa_0001u32.to_le_bytes());
            var_set.extend_from_slice(&0xbbbb_0002u32.to_le_bytes());
            var_set.extend_from_slice(&var.to_le_bytes());
        }

        // 5. Exchange / redirect rule (1 × 12 B target)
        let mut exch = Vec::new();
        exch.extend_from_slice(&0xaaaa_0001u32.to_le_bytes());
        exch.extend_from_slice(&0xcccc_0003u32.to_le_bytes());
        exch.push(1u8);
        exch.extend_from_slice(&0xdddd_0004u32.to_le_bytes());
        exch.extend_from_slice(&0xeeee_0005u32.to_le_bytes());
        exch.extend_from_slice(&3u32.to_le_bytes());

        // 6. 4-byte ref list (2 × u32)
        let mut refl = Vec::new();
        refl.extend_from_slice(&0x1111_0001u32.to_le_bytes());
        refl.extend_from_slice(&0x2222_0002u32.to_le_bytes());
        refl.push(2u8);
        refl.extend_from_slice(&10u32.to_le_bytes());
        refl.extend_from_slice(&20u32.to_le_bytes());

        let raw = build_schema18(&[
            (7, bank7),
            (0xabcd_0001, voice),
            (0xabcd_0002, ctx_list),
            (0xabcd_0003, var_set),
            (0xabcd_0004, exch),
            (0xabcd_0005, refl),
        ]);

        assert!(is_speech_schema18(&raw));
        let dec = parse_speech_file("test.rpf", "e0", 0x1000, &raw)?;
        assert_eq!(dec.report.bank_refs, 1);
        assert_eq!(dec.report.voices, 1);
        assert_eq!(dec.report.extended_voices, 1);
        assert_eq!(dec.report.voice_contexts, 2);
        assert_eq!(dec.report.voice_ext_entries, 1);
        assert_eq!(dec.report.voice_total_takes, 8);
        assert_eq!(dec.voices[0].ext_entries[0].count, 4);
        assert_eq!(dec.report.context_voice_lists, 1);
        assert_eq!(dec.context_lists[0].voice_indices, vec![101, 202]);
        assert_eq!(dec.report.variation_sets, 1);
        assert_eq!(dec.variations[0].entries.len(), 2);
        assert_eq!(dec.report.exchange_rules, 1);
        assert_eq!(dec.exchanges[0].targets[0].variation, 3);
        assert_eq!(dec.report.ref_lists, 1);
        assert_eq!(dec.ref_lists[0].refs, vec![10, 20]);
        assert_eq!(dec.report.other_objects, 0);
        Ok(())
    }

    #[test]
    fn parses_wave_slots_manifest() -> Result<()> {
        let raw = b"AMB_STREAM_BED_01\0AMB_STREAM_BED_02\0WALLA_1\0BankSizes\0WaveSlotsList\0";
        assert!(is_wave_slots_manifest(raw));
        let wm = parse_wave_slots("audio.rpf", "e1", 0x7000, raw)?;
        assert_eq!(wm.slot_count, 5);
        assert_eq!(wm.prefix_counts.get("AMB_STREAM"), Some(&2));
        assert_eq!(wm.slots[0], "AMB_STREAM_BED_01");
        Ok(())
    }

    #[test]
    fn ambient_subtitle_key_stream_id_and_vcm_redirect_synthetic() {
        // 1. Partial joaat continuation matches full joaat and 29-bit stream id without plaintext context.
        let ctx_unav = joaat_step(0, b"synthetic_greet");
        assert_eq!(joaat_finalize(ctx_unav), crate::meta7a::joaat("synthetic_greet"));
        assert_eq!(
            ambient_wave_stream_id(ctx_unav, 3),
            crate::dialogue::wave_stream_id("synthetic_greet_03")
        );

        // 2. Unpadded %X_%02d when combined < 0x1000_0000 (must NOT zero-pad to 8 hex digits).
        let ctx_fin = joaat_finalize(ctx_unav);
        let voice_small_xor = ctx_fin ^ 0x00AB_CDEF;
        let (label, key) = ambient_subtitle_key(voice_small_xor, voice_small_xor, ctx_unav, 2);
        assert_eq!(label, "ABCDEF_02");
        assert_eq!(key, crate::meta7a::joaat("abcdef_02"));
        assert_ne!(key, crate::meta7a::joaat("00abcdef_02"));

        // 3. Edge case: out_voice_hash == ctx_fin uses orig_voice_hash instead of 0.
        let orig_voice = 0x1234_5678u32;
        let (eq_label, eq_key) = ambient_subtitle_key(orig_voice, ctx_fin, ctx_unav, 1);
        assert_eq!(eq_label, "12345678_01");
        assert_eq!(eq_key, crate::meta7a::joaat("12345678_01"));

        // 4. VCM ExchangeRule redirect: src_voice and dst_voice are stored unavalanched.
        let src_voice_unav = joaat_step(0, b"synthetic_voice_a");
        let src_voice_fin = joaat_finalize(src_voice_unav);
        let dst_voice_unav = joaat_step(0, b"synthetic_voice_b");
        let dst_voice_fin = joaat_finalize(dst_voice_unav);
        let dst_ctx_unav = joaat_step(0, b"synthetic_reply");
        let dst_ctx_fin = joaat_finalize(dst_ctx_unav);

        let vcm_kh = vcm_key_hash(src_voice_fin, ctx_unav);
        assert_eq!(
            vcm_kh,
            crate::meta7a::joaat(&format!("{src_voice_fin}_{ctx_fin}_VCM"))
        );
        let rule = ExchangeRule {
            archive: "synthetic.rpf".into(),
            file_offset: "1000".into(),
            key_hash: format!("{vcm_kh:08x}"),
            src_voice_hash: format!("{src_voice_unav:08x}"),
            src_context_hash: format!("{ctx_unav:08x}"),
            targets: vec![SpeechTarget {
                voice_hash: format!("{dst_voice_unav:08x}"),
                context_hash: format!("{dst_ctx_unav:08x}"),
                variation: 4,
            }],
        };
        let index = VcmIndex::from_rules(&[rule]);

        // Variation 1 hits the VCM redirect -> switches voice, context, variation, subtitle_key, and stream_id.
        let res = index.resolve(src_voice_fin, ctx_unav, 1);
        assert!(res.redirected);
        assert_eq!(res.orig_voice_hash, src_voice_fin);
        assert_eq!(res.voice_hash, dst_voice_fin);
        assert_eq!(res.ctx_unav, dst_ctx_unav);
        assert_eq!(res.ctx_hash, dst_ctx_fin);
        assert_eq!(res.variation, 4);
        assert_eq!(res.subtitle_label, format!("{:X}_04", dst_ctx_fin ^ dst_voice_fin));
        assert_eq!(res.subtitle_key, crate::meta7a::joaat(&res.subtitle_label));
        assert_eq!(res.stream_id, crate::dialogue::wave_stream_id("synthetic_reply_04"));

        // Variation 2 is out of range of the 1-entry rule -> stays unredirected.
        let res2 = index.resolve(src_voice_fin, ctx_unav, 2);
        assert!(!res2.redirected);
        assert_eq!(res2.voice_hash, src_voice_fin);
        assert_eq!(res2.ctx_unav, ctx_unav);
        assert_eq!(res2.variation, 2);
        assert_eq!(res2.stream_id, crate::dialogue::wave_stream_id("synthetic_greet_02"));
    }
}
