//! Audio metadata files: the sound, game-object, curve, speech, music,
//! mixer and synth definitions that go with a pack's audio banks (plain
//! `bin` files; a content pack's text file lists them as `<pack>:<file>:
//! Speech / GameObjects / AudioConfig / Sounds / ModularSynth / Curves /
//! DynamicMixer / Music`).
//!
//! Layout (little-endian), close to the GTA V audio metadata files:
//!
//! ```text
//! u32 type (schema id: 18, 20, 25, 26, 61, 86, 166, 581 in the minigame pack)
//! u32 data length, then the data (+8): the objects, back to back
//! u32 0x045a88ea at +8 (the first data word in every file)
//! two tables, each u32 byte length L then L - 4 bytes: u32 count, then
//!   count x {u32, u32} pairs and the hashes they refer to (empty: 4, 0)
//! u32 object count, then count x {u32 name hash, u32 data offset}
//!   (the index, sorted by the hash bytes; names are not stored)
//! further offset tables (hash and container references) follow; their
//!   layout differs between schemas and is not decoded.
//! ```
//!
//! Each object starts with a u8 class id (the first byte at its offset) and
//! a u8 header flags byte; flags 0 means no header fields (most objects),
//! otherwise a second bit mask and optional fields follow (not decoded).
//! Object sizes are the distance to the next object's offset.
//!
//! **Sound files** (schema 166, the `Sounds` file of a pack). The class ids
//! follow the usual numbering (12 simple, 6 wrapper, 14 randomized, 7
//! sequential ...). References between objects are u32 indices into the
//! objects in data-offset order (not the hash-sorted index). Decoded from
//! the end of each object, so the header does not have to be parsed:
//! - simple sound (12): `container hash, wave hash, u8, u8, u8 n, n x ref`
//!   after the header. The container is the bank and the low 29 bits of the
//!   wave hash are the stream id in it (2,050 of 2,051 in the minigame pack
//!   match a stream of the pack's own banks). The trailing list points at
//!   other sounds; its role is not known (many sounds share one target).
//! - randomized (14), sequential (7) and class 8: the object ends with
//!   `u8 n, n x ref`, the child sounds (siblings come from one bank in 16
//!   of 17 multi-child groups, against 1 of 19 when read as hash order).
//! - wrapper (6): the last 12 bytes are `child, u32, ref`; the child is
//!   always a simple or wrapper sound (or none, 0xffffffff).
//! - class 15: after the header, 6 bytes, `u8 k`, k bytes, `u8 n`, then n
//!   entries of `ref, f32, u8` (70 of 70; the f32 is mostly 1.0).
//! - child refs at fixed body offsets (every object of the class in the
//!   minigame pack reads as valid indices or none, and they point at
//!   sounds): class 1 at 6; 2 at 56; 5 at 0, 4 and 8; 16 at 15; 20, 27 at
//!   0; 28 at 0 and 4; 30 at 0 and 25; 48 at 0 and 8.
//!
//! **Sound header** (sound files, every class except 17, 49, 56 and 57,
//! whose second byte is not a header). Byte 1 is a mask: each set bit `i`
//! adds one sub-mask byte (in bit order) after it. Each set bit `j` of
//! sub-mask `i` adds one field, in (i, j) order, of a fixed size: (1,0) is
//! 8 bytes of 2-bit tristate flags (`aa` = all unset); (2,4), (2,5), (3,2),
//! (4,5), (5,3) are 4 bytes; (3,7), (4,2), (4,7) are 1 byte; the others
//! 2 bytes. Fields (0,0) and (0,2) are nested u8 masks whose u16 values
//! (one per set bit) come after all other header fields. Checked on the
//! minigame pack: 4,392 of 4,395 headers decode; every simple sound's header
//! ends where its container hash starts (2,051 of 2,051) and 2,015 of 2,016
//! wrappers then have exactly their 12-byte body. Field meanings are not
//! named (2-byte fields read as i16; (1,2) looks like a volume in mB).
use anyhow::{bail, Result};
use serde::Serialize;

pub const MAGIC: u32 = 0x045a_88ea;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Object {
    /// Name hash (joaat of the object name; names are not in the install).
    pub hash: String,
    /// Offset in the data block.
    pub offset: u32,
    /// Bytes to the next object (or the end of the data).
    pub size: u32,
    /// Class id: the first byte of the object.
    pub class: u8,
    /// Sound files: the wave a simple sound plays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wave: Option<Wave>,
    /// Sound files: child sounds (name hashes) of randomized, sequential,
    /// class-8 and wrapper sounds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    /// Sound files: the trailing reference list of a simple sound (role not
    /// known), as name hashes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Sound files, after `link`: every (bank offset, stream id) this sound
    /// can play, through its children.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<(String, String)>,
    /// Sound files: header fields by "mask.bit" (nested: "mask.bit.bit"):
    /// 1-byte as u8, 2-byte as i16, 4- and 8-byte as hex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    /// Sound files: the bytes after the header (hex), when the header decodes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Decoded class fields where the layout is known. Class 16: three name
    /// hashes, the slot bit count and mask, a value and the child slots
    /// (all empty, 0xff, in the files: filled at run time). Class 54: its own
    /// name hash, a group hash, a count, an f32 weight and two optional
    /// hashes. Class 56: a count and a hash (its two refs are `children`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
}

/// Classes of the sound files that have no sound header.
const NO_HEADER: [u8; 4] = [17, 49, 56, 57];

/// Size of a sound header field (mask byte, bit); `None` for the nested
/// masks (0,0) and (0,2), handled by `sound_header`, and for unknown bits.
fn field_size(i: usize, j: usize) -> Option<usize> {
    Some(match (i, j) {
        (1, 0) => 8,
        (1, 1) | (2, 4) | (2, 5) | (3, 2) | (4, 0) | (4, 5) | (5, 1..=4) | (5, 6) | (5, 7) | (6, 0..=3) | (6, 5) | (7, 1) | (7, 4..=6) => 4,
        (0, 1) | (0, 3) => 3,
        (3, 7) | (4, 2) | (4, 6) | (4, 7) | (5, 0) => 1,
        (1, 2..=6) | (2, 0..=3) | (2, 6) | (2, 7) | (3, 0) | (3, 1) | (3, 3..=6) | (4, 1) => 2,
        _ => return None,
    })
}

/// Decode a sound header (`d` is the whole object). Returns the fields and
/// the offset where the class body starts.
pub fn sound_header(d: &[u8]) -> Option<(std::collections::BTreeMap<String, serde_json::Value>, usize)> {
    let f = *d.get(1)?;
    let masks: Vec<usize> = (0..8).filter(|i| f >> i & 1 != 0).collect();
    let mut p = 2 + masks.len();
    let mb = d.get(2..p)?;
    let mut out = std::collections::BTreeMap::new();
    let mut nested = Vec::new();
    for (&i, &m) in masks.iter().zip(mb) {
        for j in 0..8 {
            if m >> j & 1 == 0 {
                continue;
            }
            if i == 0 && (j == 0 || j == 2) {
                nested.push((j, *d.get(p)?));
                p += 1;
                continue;
            }
            let n = field_size(i, j)?;
            let v = d.get(p..p + n)?;
            out.insert(
                format!("{i}.{j}"),
                match n {
                    1 => serde_json::json!(v[0]),
                    2 => serde_json::json!(i16::from_le_bytes([v[0], v[1]])),
                    _ => serde_json::json!(v.iter().rev().map(|x| format!("{x:02x}")).collect::<String>()),
                },
            );
            p += n;
        }
    }
    for (j, m) in nested {
        for k in 0..8 {
            if m >> k & 1 != 0 {
                let v = d.get(p..p + 2)?;
                out.insert(format!("0.{j}.{k}"), serde_json::json!(i16::from_le_bytes([v[0], v[1]])));
                p += 2;
            }
        }
    }
    Some((out, p))
}

#[derive(Debug, Clone, Serialize)]
pub struct Wave {
    /// Container (bank) name hash.
    pub container: String,
    /// Stream id in the bank: the low 29 bits of the wave name hash.
    pub stream: String,
    /// Bank offset in the archive (hex), after `link`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank: Option<String>,
}

/// Schema id of the modular synthesizer metadata files (`ModularSynth` / AMP).
pub const SCHEMA_MODULAR_SYNTH: u32 = 20;
/// Schema id of the audio curve metadata files (`Curves`: piecewise bezier/linear,
/// distance attenuation, value tables).
pub const SCHEMA_CURVES: u32 = 25;
/// Schema id of the audio configuration metadata files (`AudioConfig`: bank list,
/// DSP compressor/EQ/reverb presets, float constants, hash/weighted tables).
pub const SCHEMA_AUDIO_CONFIG: u32 = 26;
/// Schema id of the audio mixing category hierarchy files (`Categories`).
pub const SCHEMA_CATEGORIES: u32 = 41;
/// Schema id of the dynamic mixer metadata files (`DynamicMixer`: mix patches,
/// mix scenes, and mix groups).
pub const SCHEMA_DYNAMIC_MIXER: u32 = 61;
/// Schema id of the music/radio metadata files (`Music`: stations, tracklists,
/// tracks, song title keys and artist keys).
pub const SCHEMA_MUSIC: u32 = 86;
/// Schema id of the sound files.
pub const SCHEMA_SOUNDS: u32 = 166;
/// Schema id of the game-object metadata files (`GameObjects`, e.g. vehicle
/// audio graphs with `cls=168` component maps, `cls=113` horns, `cls=112` sirens).
pub const SCHEMA_GAME_OBJECTS: u32 = 581;

#[derive(Debug, Clone, Serialize)]
pub struct AudioMeta {
    pub schema: u32,
    pub data_len: u32,
    /// Entry counts of the two tables before the index.
    pub table_counts: [u32; 2],
    pub objects: Vec<Object>,
    /// Objects per class id.
    pub classes: std::collections::BTreeMap<u8, usize>,
}

pub fn is_audio_meta(b: &[u8]) -> bool {
    b.len() >= 16 && u32::from_le_bytes(b[8..12].try_into().unwrap()) == MAGIC && (u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize) + 8 <= b.len()
}

pub fn parse(b: &[u8]) -> Result<AudioMeta> {
    parse_with(b, None)
}

/// `u8 n, n x u32` at the end of `d`, refs below `max`, list start at or
/// after `min_p`: every reading, shortest list first.
fn tail_lists(d: &[u8], min_p: usize, max: u32) -> Vec<(usize, Vec<u32>)> {
    let mut out = Vec::new();
    for n in 0..64usize {
        let Some(p) = d.len().checked_sub(4 * n + 1) else { break };
        if p < min_p {
            break;
        }
        if d[p] as usize == n {
            let r: Vec<u32> = (0..n).map(|i| u32::from_le_bytes(d[p + 1 + 4 * i..p + 5 + 4 * i].try_into().unwrap())).collect();
            if r.iter().all(|&x| x < max) {
                out.push((p, r));
            }
        }
    }
    out
}

/// Like `parse`; with `streams` (stream ids of the archive's banks), a
/// simple sound whose end reads two ways takes the reading whose wave is a
/// known stream.
pub fn parse_with(b: &[u8], streams: Option<&std::collections::HashSet<u32>>) -> Result<AudioMeta> {
    if !is_audio_meta(b) {
        bail!("not an audio metadata file");
    }
    let u = |o: usize| -> Result<u32> { b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).ok_or_else(|| anyhow::anyhow!("truncated at {o:#x}")) };
    let (schema, data_len) = (u(0)?, u(4)?);
    let mut p = 8 + data_len as usize;
    let mut table_counts = [0u32; 2];
    for c in &mut table_counts {
        let len = u(p)? as usize;
        if len < 4 {
            bail!("bad table length {len} at {p:#x}");
        }
        *c = u(p + 4)?;
        p += 4 + len;
    }
    let n = u(p)? as usize;
    if n > 1 << 20 || p + 4 + 8 * n > b.len() {
        bail!("bad object count {n}");
    }
    let mut idx: Vec<(u32, u32)> = (0..n).map(|i| Ok((u(p + 4 + 8 * i)?, u(p + 8 + 8 * i)?))).collect::<Result<_>>()?;
    if idx.iter().any(|&(_, o)| o >= data_len) {
        bail!("object offset past the data");
    }
    let mut offs: Vec<u32> = idx.iter().map(|x| x.1).collect();
    offs.sort_unstable();
    offs.dedup();
    idx.sort_by_key(|x| x.1);
    let objects: Vec<Object> = idx
        .iter()
        .map(|&(h, o)| {
            let next = offs.iter().find(|&&x| x > o).copied().unwrap_or(data_len);
            Object { hash: format!("{h:08x}"), offset: o, size: next - o, class: b[8 + o as usize], wave: None, children: Vec::new(), refs: Vec::new(), streams: Vec::new(), header: None, body: None, fields: None }
        })
        .collect();
    let mut objects = objects;
    if schema == SCHEMA_SOUNDS {
        // References are indices in data order; `objects` is sorted by offset.
        let order: Vec<String> = objects.iter().map(|o| o.hash.clone()).collect();
        let max = order.len() as u32;
        let name = |r: u32| order[r as usize].clone();
        let u32at = |d: &[u8], p: usize| u32::from_le_bytes(d[p..p + 4].try_into().unwrap());
        for o in objects.iter_mut() {
            let d = &b[8 + o.offset as usize..8 + (o.offset + o.size) as usize];
            let mut body_at = None;
            if o.class >= 50 && d.len() >= 5 {
                // game objects: the class byte, then 4 bytes of 2-bit flags
                // (0xaa: all unset) instead of the sound header
                o.header = Some([("flags".to_string(), serde_json::json!(format!("{:08x}", u32at(d, 1))))].into_iter().collect());
                o.body = Some(d[5..].iter().map(|x| format!("{x:02x}")).collect());
                body_at = Some(5);
            } else if !NO_HEADER.contains(&o.class) {
                if let Some((h, end)) = sound_header(d) {
                    o.header = Some(h);
                    o.body = Some(d[end..].iter().map(|x| format!("{x:02x}")).collect());
                    body_at = Some(end);
                }
            }
            if let Some(e) = body_at {
                let body = &d[e..];
                let at = |p: usize| (p + 4 <= body.len()).then(|| u32at(body, p));
                // Child refs at fixed body offsets, checked on the 242k-object
                // main sound file: >= 96% valid indices, and nearer the parent
                // in data order than chance.
                let fixed: &[usize] = match o.class {
                    1 => &[6],
                    2 => &[56],
                    3 => &[29, 33],
                    5 => &[0, 4, 8],
                    9 => &[20],
                    10 | 28 => &[0, 4],
                    19 => &[33],
                    20 | 27 | 29 | 30 | 31 | 36 | 40 | 48 => &[0],
                    35 => &[0, 4],
                    38 => &[8],
                    41 => &[0, 6, 12],
                    46 => &[9],
                    // game objects that point at sounds
                    53 => &[12, 20],
                    56 => &[6, 10],
                    61 | 62 | 64 => &[0],
                    68 => &[14],
                    _ => &[],
                };
                let mut kids: Vec<u32> = Vec::new();
                if o.class == 54 && body.len() == 23 {
                    let h = |p: usize| format!("{:08x}", u32at(body, p));
                    let opt = |p: usize| (u32at(body, p) != 0).then(|| h(p));
                    o.fields = Some(serde_json::json!({
                        "name": h(0),
                        "group": h(4),
                        "count": body[8],
                        "weight": f32::from_le_bytes(body[9..13].try_into().unwrap()),
                        "hash_a": opt(13),
                        "hash_b": opt(17),
                        "tail": u16::from_le_bytes([body[21], body[22]]),
                    }));
                }
                if o.class == 56 && body.len() == 14 {
                    o.fields = Some(serde_json::json!({"count": body[0], "hash": format!("{:08x}", u32at(body, 2))}));
                }
                if o.class == 16 && body.len() >= 23 {
                    let c = body.len().checked_sub(1).and_then(|_| (0..=40usize).find(|&c| body.len() >= c + 2 && body[body.len() - c - 1] as usize == c && body[body.len() - c - 2] == 2));
                    if let Some(c) = c {
                        let h = |p: usize| format!("{:08x}", u32at(body, p));
                        o.fields = Some(serde_json::json!({
                            "k": body[1],
                            "hashes": [h(2), h(6), h(10)],
                            "bits": body[14],
                            "mask": h(15),
                            "value": u32at(body, 19),
                            "slots": body[body.len() - c..].iter().map(|&x| if x == 0xff { serde_json::Value::Null } else { serde_json::json!(x) }).collect::<Vec<_>>(),
                        }));
                    }
                }
                let u16at = |p: usize| body.get(p..p + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize);
                if o.class == 51 {
                    // u16 count, then that many refs
                    if let Some(n) = u16at(0).filter(|&n| 2 + 4 * n == body.len()) {
                        kids = (0..n).filter_map(|i| at(2 + 4 * i)).collect();
                    }
                } else if o.class == 52 {
                    // u16, u16 count, then (ref, ref or none) pairs
                    if let Some(n) = u16at(2).filter(|&n| 4 + 8 * n == body.len()) {
                        kids = (0..2 * n).filter_map(|i| at(4 + 4 * i)).collect();
                    }
                } else if o.class == 24 {
                    // a count byte, then that many refs, at the end of the body
                    if let Some(n) = (1..=64usize).find(|&n| body.len() > 4 * n && body[body.len() - 4 * n - 1] as usize == n) {
                        let s = body.len() - 4 * n;
                        kids = (0..n).filter_map(|i| at(s + 4 * i)).collect();
                    }
                } else if o.class == 15 {
                    let mut p = 7 + *body.get(6).unwrap_or(&0) as usize;
                    let n = body.get(p).copied().unwrap_or(0) as usize;
                    p += 1;
                    if p + 9 * n == body.len() {
                        kids = (0..n).filter_map(|i| at(p + 9 * i)).collect();
                    }
                } else {
                    let v: Vec<Option<u32>> = fixed.iter().map(|&p| at(p)).collect();
                    if v.iter().all(|x| x.is_some_and(|x| x < max || x == u32::MAX)) {
                        kids = v.into_iter().flatten().collect();
                    }
                }
                if kids.iter().all(|&x| x < max || x == u32::MAX) {
                    o.children.extend(kids.into_iter().filter(|&x| x < max).map(name));
                }
            }
            match o.class {
                12 => {
                    let ts = tail_lists(d, 12, max);
                    let known = |p: usize| streams.is_some_and(|s| s.contains(&(u32at(d, p - 6) & 0x1fff_ffff)));
                    if let Some((p, r)) = ts.iter().rev().find(|(p, _)| known(*p)).or(ts.last()) {
                        o.wave = Some(Wave { container: format!("{:08x}", u32at(d, p - 10)), stream: format!("{:08x}", u32at(d, p - 6) & 0x1fff_ffff), bank: None });
                        o.refs = r.iter().map(|&x| name(x)).collect();
                    }
                }
                14 | 7 | 8 => {
                    if let Some((_, r)) = tail_lists(d, 2, max).last() {
                        o.children = r.iter().map(|&x| name(x)).collect();
                    }
                }
                6 if d.len() >= 14 => {
                    let c = u32at(d, d.len() - 12);
                    if c < max {
                        o.children = vec![name(c)];
                    }
                }
                49 if d.len() >= 7 => {
                    // SoundSet / hash-switch table: u8 49, u32 flags, u16 count,
                    // count x {u32 key_hash, u32 child_ref, u32 tag}
                    let n = u16::from_le_bytes([d[5], d[6]]) as usize;
                    if 7 + 12 * n == d.len() {
                        let kids: Vec<u32> = (0..n).map(|i| u32at(d, 7 + 12 * i + 4)).collect();
                        if kids.iter().all(|&x| x < max || x == u32::MAX) {
                            o.children = kids.into_iter().filter(|&x| x < max).map(name).collect();
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut classes = std::collections::BTreeMap::new();
    for o in &objects {
        *classes.entry(o.class).or_insert(0) += 1;
    }
    Ok(AudioMeta { schema, data_len, table_counts, objects, classes })
}

/// Extract `cls=8` (`StreamingSound`) track durations in milliseconds from a
/// `Sounds` (`schema 166`) blob. For every `cls=8` object whose sound header
/// decodes and whose body is at least 10 bytes (`u32 duration_ms, u8, u8 n, n x ref`),
/// maps its name hash to `duration_ms`.
pub fn streaming_durations_ms(b: &[u8], m: &AudioMeta) -> std::collections::HashMap<u32, u32> {
    let mut out = std::collections::HashMap::new();
    if m.schema != SCHEMA_SOUNDS {
        return out;
    }
    for o in m.objects.iter().filter(|o| o.class == 8) {
        let Ok(h) = u32::from_str_radix(&o.hash, 16) else { continue };
        let Some(d) = b.get(8 + o.offset as usize..8 + (o.offset + o.size) as usize) else { continue };
        let Some((_, end)) = sound_header(d) else { continue };
        let body = &d[end..];
        if body.len() >= 10 {
            let ms = u32::from_le_bytes(body[0..4].try_into().unwrap());
            if ms > 0 {
                out.insert(h, ms);
            }
        }
    }
    out
}

/// Fill in each wave's bank and every sound's reachable streams. `banks` is
/// (bank offset, stream ids). A container takes the bank that holds most of
/// its waves (the lowest offset on a tie; stream ids repeat across banks).
/// Returns (waves found in their bank, waves).
pub fn link(m: &mut AudioMeta, banks: &[(u64, std::collections::HashSet<u32>)]) -> (usize, usize) {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    let id = |s: &str| u32::from_str_radix(s, 16).unwrap_or(0);
    let mut by_container: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for o in &m.objects {
        if let Some(w) = &o.wave {
            by_container.entry(w.container.clone()).or_default().insert(id(&w.stream));
        }
    }
    let bank_of: HashMap<String, usize> = by_container
        .iter()
        .filter_map(|(c, ws)| {
            let (i, n) = banks.iter().enumerate().map(|(i, (off, ids))| (i, ws.iter().filter(|w| ids.contains(w)).count(), std::cmp::Reverse(*off))).max_by_key(|x| (x.1, x.2)).map(|x| (x.0, x.1))?;
            (n > 0).then(|| (c.clone(), i))
        })
        .collect();
    let (mut ok, mut all) = (0, 0);
    for o in m.objects.iter_mut() {
        if let Some(w) = &mut o.wave {
            all += 1;
            if let Some(&i) = bank_of.get(&w.container) {
                if banks[i].1.contains(&id(&w.stream)) {
                    w.bank = Some(format!("{:x}", banks[i].0));
                    ok += 1;
                }
            }
        }
    }
    // Reachable streams, depth-first through children (cycle-safe).
    let at: HashMap<String, usize> = m.objects.iter().enumerate().map(|(i, o)| (o.hash.clone(), i)).collect();
    type Set = BTreeSet<(String, String)>;
    fn walk(i: usize, m: &AudioMeta, at: &HashMap<String, usize>, memo: &mut Vec<Option<Set>>, stack: &mut Vec<usize>) -> Set {
        if let Some(s) = &memo[i] {
            return s.clone();
        }
        if stack.contains(&i) || stack.len() > 64 {
            return Set::new();
        }
        stack.push(i);
        let o = &m.objects[i];
        let mut s = Set::new();
        if let Some(w) = &o.wave {
            if let Some(b) = &w.bank {
                s.insert((b.clone(), w.stream.clone()));
            }
        }
        for c in &o.children {
            if let Some(&j) = at.get(c) {
                s.extend(walk(j, m, at, memo, stack));
            }
        }
        stack.pop();
        memo[i] = Some(s.clone());
        s
    }
    let mut memo: Vec<Option<Set>> = vec![None; m.objects.len()];
    let reach: Vec<Set> = (0..m.objects.len()).map(|i| walk(i, m, &at, &mut memo, &mut Vec::new())).collect();
    for (o, r) in m.objects.iter_mut().zip(reach) {
        o.streams = r.into_iter().collect();
    }
    (ok, all)
}

/// Per bank (archive offset), the container hashes of the linked waves that
/// lie in it, with their wave counts. A container is the bank's name hash
/// (joaat of the lower-case name, as in GTA V); one bank normally has one.
pub type BankContainers = std::collections::BTreeMap<u64, std::collections::BTreeMap<u32, usize>>;

/// Add the linked waves of `m` (after `link`) to `out`.
pub fn bank_containers(m: &AudioMeta, out: &mut BankContainers) {
    for w in m.objects.iter().filter_map(|o| o.wave.as_ref()) {
        if let (Some(Ok(b)), Ok(c)) = (w.bank.as_deref().map(|b| u64::from_str_radix(b, 16)), u32::from_str_radix(&w.container, 16)) {
            *out.entry(b).or_default().entry(c).or_default() += 1;
        }
    }
}

/// The container hash of each bank: the one with the most waves.
pub fn bank_container(c: &BankContainers) -> std::collections::BTreeMap<u64, u32> {
    c.iter().filter_map(|(b, m)| m.iter().max_by_key(|(h, n)| (**n, std::cmp::Reverse(**h))).map(|(h, _)| (*b, *h))).collect()
}

/// One entry of the bank list: a bank's container hash, its size in bytes
/// and a group hash: joaat of a category named after the bank's audio pack
/// without `core.` (`speech.ped`, `props`) or a sub-category of it
/// (`resident.combat`, `ambience.bankloaded.birds`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankListEntry {
    pub container: u32,
    pub size: u32,
    pub group: u32,
}

/// The bank list: one class-27 object in a schema-26 file (`audio.rpf` has
/// one, 5,955 entries). Layout after the object's first 8 bytes: u32 count,
/// then count x 24 bytes `{u32 container, u32 size, u32 size (a smaller
/// value in a few entries), u32 0x800 (alignment), u32 group, u32 1}`.
/// `audio.rpf`'s other schema-26 file has a second, 194-entry list of the
/// same layout. The first size equals the bank size,
/// and the entries are nearly in archive order. Returns the entries when
/// the object is exactly that long.
pub fn bank_list(file: &[u8], m: &AudioMeta) -> Option<Vec<BankListEntry>> {
    if m.schema != 26 {
        return None;
    }
    let u = |b: &[u8], o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    m.objects.iter().filter(|o| o.class == 27).find_map(|o| {
        let d = file.get(8 + o.offset as usize..8 + o.offset as usize + o.size as usize)?;
        let n = u(d, 8)? as usize;
        if d.len() != 12 + 24 * n || n == 0 {
            return None;
        }
        (0..n)
            .map(|k| {
                let e = 12 + 24 * k;
                Some(BankListEntry { container: u(d, e)?, size: u(d, e + 4)?, group: u(d, e + 16)? })
            })
            .collect()
    })
}

/// Schema id of the speech files.
pub const SCHEMA_SPEECH: u32 = 18;

/// A speech context's hash: joaat of the lower-case context name without
/// the final mix (the context of wave `GENERIC_HI_01` is `GENERIC_HI`).
pub fn context_hash(name: &str) -> u32 {
    let mut h: u32 = 0;
    for c in name.bytes() {
        h = h.wrapping_add(c.to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h
}

/// Per voice (name hash), per context ([`context_hash`]): the container of
/// the bank that holds the context's takes, and the number of takes.
pub type Voices = std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, (u32, u16)>>;

/// The voices of a speech file (schema 18). A voice object is named after
/// the voice (`jason`, `lucia`: the game's character names) and holds a u32
/// count, then count x `{u32 context hash, u16 bank ref, u16 takes}` sorted
/// by hash, followed by a trailing u32 (0 across all 3,459 retail voices). A
/// bank ref `r` names the 5-byte class-2 object whose name hash
/// is `r` (these objects are named by number), which holds the container
/// hash after its class byte. In
/// `story000.rpf`: 2,422 voices, every bank ref resolves;
/// for the 241 lines `dialogue-links` placed by a speaker's single-bank
/// lines, the speaker's voice gives the same bank in 241. Other objects
/// that read this way by chance are not voices: every entry's ref must
/// resolve and the hashes must rise.
pub fn speech_voices(file: &[u8], m: &AudioMeta) -> Voices {
    let mut out = Voices::new();
    if m.schema != SCHEMA_SPEECH {
        return out;
    }
    let data = |o: &Object| file.get(8 + o.offset as usize..8 + o.offset as usize + o.size as usize);
    let u = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let banks: std::collections::HashMap<u32, u32> = m
        .objects
        .iter()
        .filter(|o| o.class == 2 && o.size >= 5)
        .filter_map(|o| Some((u32::from_str_radix(&o.hash, 16).ok()?, u(data(o)?, 1))))
        .collect();
    for o in &m.objects {
        let (Some(d), Ok(voice)) = (data(o), u32::from_str_radix(&o.hash, 16)) else { continue };
        if d.len() < 12 {
            continue;
        }
        let n = u(d, 0) as usize;
        if n == 0 || d.len() < 4 + 8 * n || d.len() >= 12 + 8 * n {
            continue;
        }
        let mut ctx = std::collections::BTreeMap::new();
        let mut last = None;
        for k in 0..n {
            let e = 4 + 8 * k;
            let h = u(d, e);
            let r = u16::from_le_bytes([d[e + 4], d[e + 5]]);
            let takes = u16::from_le_bytes([d[e + 6], d[e + 7]]);
            let Some(&container) = banks.get(&(r as u32)) else { break };
            if last.is_some_and(|l| l >= h) {
                break;
            }
            last = Some(h);
            ctx.insert(h, (container, takes));
        }
        if ctx.len() == n {
            out.insert(voice, ctx);
        }
    }
    out
}

/// `<work>/index/audio_voices_<archive>.json`: voice hash (hex) -> context
/// hash (hex) -> [container hash (hex), takes], written by `audio-meta`.
pub fn voices_path(work: &std::path::Path, archive: &str) -> std::path::PathBuf {
    work.join("index").join(format!("audio_voices_{}.json", archive.trim_end_matches(".rpf").replace(['/', '\\'], "_")))
}

pub fn save_voices(work: &std::path::Path, archive: &str, v: &Voices) -> Result<()> {
    let j: std::collections::BTreeMap<String, std::collections::BTreeMap<String, (String, u16)>> =
        v.iter().map(|(h, c)| (format!("{h:08x}"), c.iter().map(|(k, (b, t))| (format!("{k:08x}"), (format!("{b:08x}"), *t))).collect())).collect();
    let p = voices_path(work, archive);
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::atomic::write(p, serde_json::to_vec(&j)?)?;
    Ok(())
}

pub fn load_voices(work: &std::path::Path, archive: &str) -> Option<Voices> {
    let j: std::collections::BTreeMap<String, std::collections::BTreeMap<String, (String, u16)>> = serde_json::from_slice(&std::fs::read(voices_path(work, archive)).ok()?).ok()?;
    let x = |s: &str| u32::from_str_radix(s, 16).ok();
    Some(j.into_iter().filter_map(|(h, c)| Some((x(&h)?, c.into_iter().filter_map(|(k, (b, t))| Some((x(&k)?, (x(&b)?, t)))).collect()))).collect())
}

/// How far past the last placed bank [`align_bank_list`] looks for an
/// entry's bank.
pub const LOOKAHEAD: usize = 128;

/// Give banks their bank-list entry. `banks` is (offset, size) of every
/// bank; `anchors` the containers already known (from the sound files).
/// Entries whose container is a known bank's and whose size is that bank's
/// are anchors; the longest run of them that rises in archive order is
/// kept, and the entries between two anchors go, in order, to the banks
/// between them with the same size, at most [`LOOKAHEAD`] banks after the
/// last one placed. Checked on `audio.rpf` by holding a quarter of the
/// anchors back: 901 of 928 placed right, 13 wrong. In `story000.rpf`
/// (68,784 entries, 63,861 banks, every anchor near the start) 58,512 of the
/// 59,303 entries placed go to the very next bank; about 9,500 entries match
/// no bank there. Returns bank offset -> entry.
pub fn align_bank_list(list: &[BankListEntry], banks: &[(u64, u64)], anchors: &std::collections::BTreeMap<u64, u32>) -> std::collections::BTreeMap<u64, BankListEntry> {
    let mut banks = banks.to_vec();
    banks.sort();
    let pos: std::collections::HashMap<u64, usize> = banks.iter().enumerate().map(|(i, b)| (b.0, i)).collect();
    let mut by_c: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for (off, c) in anchors {
        if let Some(&i) = pos.get(off) {
            by_c.entry(*c).or_default().push(i);
        }
    }
    let anc: Vec<(usize, usize)> = list.iter().enumerate().flat_map(|(k, e)| by_c.get(&e.container).into_iter().flatten().filter(|&&i| banks[i].1 == e.size as u64).map(move |&i| (k, i))).collect();
    // longest increasing chain of anchors (by bank index; entries already rise)
    let mut tails: Vec<usize> = Vec::new();
    let mut tail_at: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; anc.len()];
    for (j, &(_, i)) in anc.iter().enumerate() {
        let p = tails.partition_point(|&t| t < i);
        if p == tails.len() {
            tails.push(i);
            tail_at.push(j);
        } else {
            tails[p] = i;
            tail_at[p] = j;
        }
        prev[j] = p.checked_sub(1).map(|q| tail_at[q]);
    }
    let mut chain = Vec::new();
    let mut j = tail_at.last().copied();
    while let Some(x) = j {
        chain.push(anc[x]);
        j = prev[x];
    }
    chain.reverse();
    let mut out = std::collections::BTreeMap::new();
    let mut pts: Vec<(isize, isize)> = vec![(-1, -1)];
    pts.extend(chain.iter().map(|&(k, i)| (k as isize, i as isize)));
    pts.push((list.len() as isize, banks.len() as isize));
    for w in pts.windows(2) {
        let ((k0, i0), (k1, i1)) = (w[0], w[1]);
        if k1 < list.len() as isize {
            out.insert(banks[i1 as usize].0, list[k1 as usize]);
        }
        let mut i = (i0 + 1) as usize;
        for k in (k0 + 1) as usize..k1 as usize {
            // look a short way ahead only: an entry whose bank lies in another
            // archive would otherwise match a far bank of the same size and
            // skip every bank before it
            let lim = (i1 as usize).min(i + LOOKAHEAD);
            let mut j = i;
            while j < lim && banks[j].1 != list[k].size as u64 {
                j += 1;
            }
            if j < lim {
                out.insert(banks[j].0, list[k]);
                i = j + 1;
            }
        }
    }
    out
}

/// `<work>/index/audio_containers_<archive>.json`: bank offset (hex) ->
/// container hash (hex) -> waves, written by `audio-meta`.
pub fn containers_path(work: &std::path::Path, archive: &str) -> std::path::PathBuf {
    work.join("index").join(format!("audio_containers_{}.json", archive.trim_end_matches(".rpf").replace(['/', '\\'], "_")))
}

pub fn save_containers(work: &std::path::Path, archive: &str, c: &BankContainers) -> Result<()> {
    let v: std::collections::BTreeMap<String, std::collections::BTreeMap<String, usize>> = c.iter().map(|(b, m)| (format!("{b:x}"), m.iter().map(|(h, n)| (format!("{h:08x}"), *n)).collect())).collect();
    let p = containers_path(work, archive);
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::atomic::write(p, serde_json::to_vec(&v)?)?;
    Ok(())
}

/// `<work>/index/audio_bank_groups_<archive>.json`: container hash (hex) ->
/// bank-list group hash (hex), written by `audio-meta`.
pub fn groups_path(work: &std::path::Path, archive: &str) -> std::path::PathBuf {
    work.join("index").join(format!("audio_bank_groups_{}.json", archive.trim_end_matches(".rpf").replace(['/', '\\'], "_")))
}

/// Container -> group of the bank list.
pub fn bank_groups(list: &[BankListEntry]) -> std::collections::BTreeMap<u32, u32> {
    list.iter().map(|e| (e.container, e.group)).collect()
}

pub fn save_groups(work: &std::path::Path, archive: &str, g: &std::collections::BTreeMap<u32, u32>) -> Result<()> {
    let v: std::collections::BTreeMap<String, String> = g.iter().map(|(c, g)| (format!("{c:08x}"), format!("{g:08x}"))).collect();
    let p = groups_path(work, archive);
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::atomic::write(p, serde_json::to_vec(&v)?)?;
    Ok(())
}

pub fn load_groups(work: &std::path::Path, archive: &str) -> Option<std::collections::BTreeMap<u32, u32>> {
    let v: std::collections::BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(groups_path(work, archive)).ok()?).ok()?;
    Some(v.into_iter().filter_map(|(c, g)| Some((u32::from_str_radix(&c, 16).ok()?, u32::from_str_radix(&g, 16).ok()?))).collect())
}

/// `<work>/index/audio_objects_<archive>.bin`: the name hashes of every
/// decoded audio metadata object (sorted u32, little-endian), written by
/// `audio-meta`; the stream name search checks its stems against them.
pub fn objects_path(work: &std::path::Path, archive: &str) -> std::path::PathBuf {
    work.join("index").join(format!("audio_objects_{}.bin", archive.trim_end_matches(".rpf").replace(['/', '\\'], "_")))
}

pub fn save_objects(work: &std::path::Path, archive: &str, o: &std::collections::BTreeSet<u32>) -> Result<()> {
    let p = objects_path(work, archive);
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::atomic::write(p, o.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>())?;
    Ok(())
}

pub fn load_objects(work: &std::path::Path, archive: &str) -> Option<std::collections::HashSet<u32>> {
    let b = std::fs::read(objects_path(work, archive)).ok()?;
    Some(b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect())
}

pub fn load_containers(work: &std::path::Path, archive: &str) -> Option<BankContainers> {
    let v: std::collections::BTreeMap<String, std::collections::BTreeMap<String, usize>> = serde_json::from_slice(&std::fs::read(containers_path(work, archive)).ok()?).ok()?;
    Some(v.into_iter().filter_map(|(b, m)| Some((u64::from_str_radix(&b, 16).ok()?, m.into_iter().filter_map(|(h, n)| Some((u32::from_str_radix(&h, 16).ok()?, n))).collect()))).collect())
}

/// Decode every audio metadata file of an archive to
/// `<out>/audio_meta/<archive>/<offset>.json` plus `index.jsonl`.
/// Returns (decoded, failed, container hashes per bank, bank-list entries,
/// the name hashes of every decoded object, the speech files' voices).
/// `banks`: (bank offset, stream ids) of the archive's audio index, to link
/// sound files to streams (empty: not linked, no containers); `sizes`: (bank
/// offset, size), to place the bank list. Banks the sound files do not
/// reach get their container from the bank list, with 0 waves.
pub fn export(a: &crate::game::ArchiveInfo, entries: &[&crate::scan::Entry], banks: &[(u64, std::collections::HashSet<u32>)], sizes: &[(u64, u64)], out: &std::path::Path) -> Result<(usize, usize, BankContainers, Vec<BankListEntry>, std::collections::BTreeSet<u32>, Voices)> {
    let mut containers = BankContainers::new();
    let mut voices = Voices::new();
    let mut objects = std::collections::BTreeSet::new();
    let mut list: Vec<BankListEntry> = Vec::new();
    let known: std::collections::HashSet<u32> = banks.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    let dir = out.join("audio_meta").join(a.id.trim_end_matches(".rpf"));
    std::fs::create_dir_all(&dir)?;
    let (mut ok, mut bad) = (0, 0);
    let mut lines = String::new();
    let mut by_off: Vec<&crate::scan::Entry> = entries.to_vec();
    by_off.sort_by_key(|e| e.off);
    for e in entries {
        let Ok(b) = crate::scan::read_entry(&a.path, e) else { continue };
        if !is_audio_meta(&b) {
            continue;
        }
        let mut parsed = parse_with(&b, (!known.is_empty()).then_some(&known));
        let mut stitched = None;
        if parsed.is_err() {
            if let Some((full, info)) = stitch(&a.path, e, &b, &by_off) {
                if let Ok(m) = parse_with(&full, (!known.is_empty()).then_some(&known)) {
                    parsed = Ok(m);
                    stitched = Some(info);
                }
            }
        }
        match parsed {
            Ok(mut m) => {
                let linked = if m.schema == SCHEMA_SOUNDS && !banks.is_empty() { Some(link(&mut m, banks)) } else { None };
                if linked.is_some() {
                    bank_containers(&m, &mut containers);
                }
                if let Some(l) = bank_list(&b, &m) {
                    list.extend(l);
                }
                // a speech file split over two entries: its voices from the joined bytes
                if m.schema == SCHEMA_SPEECH {
                    let full = if stitched.is_some() { stitch(&a.path, e, &b, &by_off).map(|x| x.0) } else { None };
                    voices.extend(speech_voices(full.as_deref().unwrap_or(&b), &m));
                }
                objects.extend(m.objects.iter().filter_map(|o| u32::from_str_radix(&o.hash, 16).ok()));
                ok += 1;
                let file = format!("{:x}.json", e.off);
                crate::atomic::write(dir.join(&file), serde_json::to_vec_pretty(&serde_json::json!({"id": e.id, "meta": m, "stitched": stitched}))?)?;
                lines += &serde_json::json!({"id": e.id, "file": file, "schema": m.schema, "objects": m.objects.len(), "table_counts": m.table_counts, "classes": m.classes, "waves_linked": linked.map(|l| serde_json::json!({"in_bank": l.0, "waves": l.1})), "stitched": stitched}).to_string();
            }
            Err(x) => {
                bad += 1;
                lines += &serde_json::json!({"id": e.id, "error": x.to_string()}).to_string();
            }
        }
        lines.push('\n');
    }
    crate::atomic::write(dir.join("index.jsonl"), lines)?;
    if !list.is_empty() && !sizes.is_empty() {
        let anchors = bank_container(&containers);
        for (off, e) in align_bank_list(&list, sizes, &anchors) {
            containers.entry(off).or_insert_with(|| [(e.container, 0)].into_iter().collect());
        }
    }
    Ok((ok, bad, containers, list, objects, voices))
}

/// A large file can be indexed as two entries with stored (not zlib) 64 KiB
/// chunks between them, which the stream scan does not read. When `b` is cut
/// short, joins it with the next entry, the skipped chunks filled with zeros,
/// but only when the skipped bytes lie past the object data (in the hash
/// tables, of which only the lengths are read), so every object is intact.
/// Horn and siren sound references resolved from a `GameObjects` (`schema 581`)
/// metadata file for one vehicle model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VehicleAudio {
    /// `cls=113` (`VehicleHornAudioSettings`) object hash, if present.
    pub horn_settings: Option<u32>,
    /// `Sounds` (`schema 166`) hashes referenced by the vehicle's horn settings
    /// (variant list first, excluding the null synth sentinel `0xd956c703`).
    pub horn_sounds: Vec<u32>,
    /// `cls=112` (`VehicleSirenAudioSettings`) object hash, if present on the
    /// chassis (`ambulance`, `ambulance2`, `firetruk2`, `riot`).
    pub siren_settings: Option<u32>,
    /// `Sounds` (`schema 166`) hashes referenced by the vehicle's siren settings
    /// (modular-synth tones plus optional airhorn/warning waves).
    pub siren_sounds: Vec<u32>,
}

/// External reference table kind: another `GameObjects` (`schema 581`) object.
const EXT_GAME_OBJECTS: u32 = 1;
/// External reference table kind: a `Sounds` (`schema 166`) object.
const EXT_SOUNDS: u32 = 2;
/// Null/empty `cls=49` placeholder sound hash commonly stored at `cls=113 +0x0c`.
const NULL_HORN_SOUND: u32 = 0xd956_c703;

/// Parse the external reference table and external relocation data-offsets of
/// a `GameObjects` (`schema 581`) audio metadata file.
///
/// After the hash-sorted `ObjIndex`, schema 581 stores:
/// - `Sec0`: `u32 count` + `count * 12` bytes (per-object metadata)
/// - `Sec1`, `Sec2`: `u32 count` + `count * 4` bytes each
/// - `Sec3`: `u32 count` + `count * 4` bytes (internal relocation file offsets)
/// - `Sec4`: `u32 count` + `count * 8` bytes (`(hash, kind)` external table)
/// - `Sec5`: `u32 count` + `count * 4` bytes (external relocation file offsets)
///
/// Returns `(ext_table, rel_data_offsets)` where each offset in
/// `rel_data_offsets` is relative to the start of the object data block (`+8`).
pub fn parse_external_refs(b: &[u8]) -> Option<(Vec<(u32, u32)>, std::collections::HashSet<u32>)> {
    if !is_audio_meta(b) {
        return None;
    }
    let u = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    if u(0)? != SCHEMA_GAME_OBJECTS {
        return None;
    }
    let data_len = u(4)? as usize;
    let mut p = 8usize.checked_add(data_len)?;
    for _ in 0..2 {
        let len = u(p)? as usize;
        if len < 4 {
            return None;
        }
        p = p.checked_add(4)?.checked_add(len)?;
    }
    let obj_n = u(p)? as usize;
    p = p.checked_add(4)?.checked_add(obj_n.checked_mul(8)?)?;
    // Sec0 (12 B/entry), Sec1 (4 B), Sec2 (4 B), Sec3 internal relocs (4 B)
    for stride in [12usize, 4, 4, 4] {
        let c = u(p)? as usize;
        p = p.checked_add(4)?.checked_add(c.checked_mul(stride)?)?;
    }
    let ext_n = u(p)? as usize;
    p = p.checked_add(4)?;
    let ext_end = p.checked_add(ext_n.checked_mul(8)?)?;
    if ext_end > b.len() {
        return None;
    }
    let mut ext = Vec::with_capacity(ext_n);
    for i in 0..ext_n {
        ext.push((u(p + i * 8)?, u(p + i * 8 + 4)?));
    }
    p = ext_end;
    let rel_n = u(p)? as usize;
    p = p.checked_add(4)?;
    let rel_end = p.checked_add(rel_n.checked_mul(4)?)?;
    if rel_end > b.len() {
        return None;
    }
    let mut rel = std::collections::HashSet::with_capacity(rel_n);
    for i in 0..rel_n {
        let foff = u(p + i * 4)?;
        if let Some(doff) = foff.checked_sub(8) {
            if (doff as usize) + 4 <= data_len {
                rel.insert(doff);
            }
        }
    }
    Some((ext, rel))
}

/// Resolve per-vehicle horn (`cls=113`) and chassis siren (`cls=174 -> cls=112`)
/// sound hashes from one `GameObjects` (`schema 581`) metadata blob.
pub fn vehicle_audio_from_bytes(b: &[u8], models: &[u32]) -> std::collections::HashMap<u32, VehicleAudio> {
    let Ok(m) = parse(b) else { return Default::default() };
    let Some((ext, rel)) = parse_external_refs(b) else { return Default::default() };
    let data = &b[8..8 + m.data_len as usize];
    let by_hash: std::collections::HashMap<u32, usize> = m
        .objects
        .iter()
        .enumerate()
        .filter_map(|(i, o)| Some((u32::from_str_radix(&o.hash, 16).ok()?, i)))
        .collect();
    let u32_at = |off: usize| -> Option<u32> { Some(u32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?)) };
    let ext_at = |off: usize| -> Option<(u32, u32)> {
        if !rel.contains(&(off as u32)) {
            return None;
        }
        ext.get(u32_at(off)? as usize).copied()
    };
    let collect_sounds = |oi: usize, prefer_from: usize, skip_null: bool| -> Vec<u32> {
        let o = &m.objects[oi];
        let (s, e) = (o.offset as usize, (o.offset + o.size) as usize);
        let mut primary = Vec::new();
        let mut fallback = Vec::new();
        for off in (s..e.saturating_sub(3)).step_by(4) {
            if let Some((h, EXT_SOUNDS)) = ext_at(off) {
                if skip_null && h == NULL_HORN_SOUND {
                    continue;
                }
                if off - s >= prefer_from {
                    if !primary.contains(&h) {
                        primary.push(h);
                    }
                } else if !fallback.contains(&h) {
                    fallback.push(h);
                }
            }
        }
        for h in fallback {
            if !primary.contains(&h) {
                primary.push(h);
            }
        }
        primary
    };
    let horn_key = crate::meta7a::joaat("horn");
    let siren_key = crate::meta7a::joaat("siren");
    let mut out = std::collections::HashMap::new();
    for &mh in models {
        let Some(&oi) = by_hash.get(&mh) else { continue };
        // The vehicle's 53-key `cls=168` component map follows right after its
        // root (`cls=9/14/21/66/72/73/218`) and auxiliary settings objects.
        let mut c168 = None;
        for j in (oi + 1)..(oi + 10).min(m.objects.len()) {
            let cls = m.objects[j].class;
            if cls == 168 {
                c168 = Some(j);
                break;
            }
            if matches!(cls, 9 | 14 | 21 | 66 | 72 | 73 | 218) {
                break;
            }
        }
        let Some(c168) = c168 else { continue };
        let mo = &m.objects[c168];
        let (ms, me) = (mo.offset as usize, (mo.offset + mo.size) as usize);
        let find_key = |key: u32| -> Option<usize> {
            for off in (ms..me.saturating_sub(7)).step_by(4) {
                if u32_at(off) == Some(key) {
                    if let Some((h, EXT_GAME_OBJECTS)) = ext_at(off + 4) {
                        return by_hash.get(&h).copied();
                    }
                }
            }
            None
        };
        let mut va = VehicleAudio::default();
        if let Some(hi) = find_key(horn_key) {
            if m.objects[hi].class == 113 {
                va.horn_settings = u32::from_str_radix(&m.objects[hi].hash, 16).ok();
                va.horn_sounds = collect_sounds(hi, 0x28, true);
            }
        }
        if let Some(si) = find_key(siren_key) {
            let s112 = if m.objects[si].class == 112 {
                Some(si)
            } else if m.objects[si].class == 174 {
                let so = &m.objects[si];
                let (ss, se) = (so.offset as usize, (so.offset + so.size) as usize);
                (ss..se.saturating_sub(3))
                    .step_by(4)
                    .filter_map(|off| match ext_at(off) {
                        Some((h, EXT_GAME_OBJECTS)) => by_hash.get(&h).copied().filter(|&k| m.objects[k].class == 112),
                        _ => None,
                    })
                    .next()
            } else {
                None
            };
            if let Some(k) = s112 {
                va.siren_settings = u32::from_str_radix(&m.objects[k].hash, 16).ok();
                va.siren_sounds = collect_sounds(k, 0, false);
            }
        }
        if va.horn_settings.is_some() || va.siren_settings.is_some() {
            out.insert(mh, va);
        }
    }
    out
}

/// Resolve per-vehicle horn and siren audio references across all `GameObjects`
/// (`schema 581`) entries in `archive`.
pub fn vehicle_audio(archive: &std::path::Path, entries: &[&crate::scan::Entry], models: &[u32]) -> std::collections::HashMap<u32, VehicleAudio> {
    let mut out = std::collections::HashMap::new();
    for e in entries {
        let Ok(b) = crate::scan::read_entry(archive, e) else { continue };
        if !is_audio_meta(&b) || u32::from_le_bytes(b[0..4].try_into().unwrap()) != SCHEMA_GAME_OBJECTS {
            continue;
        }
        for (k, v) in vehicle_audio_from_bytes(&b, models) {
            out.entry(k).or_insert(v);
        }
    }
    out
}

/// Collect all reachable `(container, stream)` leaf waves under each requested
/// root sound hash in `want`, traversing `children` in `m` (`schema 166`).
pub fn sound_tree_waves_in(m: &AudioMeta, want: &[u32]) -> std::collections::HashMap<u32, Vec<(u32, u32)>> {
    let by_hash: std::collections::HashMap<u32, &Object> = m
        .objects
        .iter()
        .filter_map(|o| Some((u32::from_str_radix(&o.hash, 16).ok()?, o)))
        .collect();
    let mut out = std::collections::HashMap::new();
    for &root in want {
        if !by_hash.contains_key(&root) {
            continue;
        }
        let mut waves: Vec<(u32, u32)> = Vec::new();
        let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut stack: Vec<(u32, usize)> = vec![(root, 0)];
        while let Some((h, depth)) = stack.pop() {
            if depth > 10 || !seen.insert(h) {
                continue;
            }
            let Some(o) = by_hash.get(&h) else { continue };
            if let Some(w) = &o.wave {
                if let (Ok(c), Ok(s)) = (u32::from_str_radix(&w.container, 16), u32::from_str_radix(&w.stream, 16)) {
                    if !waves.contains(&(c, s)) {
                        waves.push((c, s));
                    }
                }
            }
            for ch in o.children.iter().rev() {
                if let Ok(ch_h) = u32::from_str_radix(ch, 16) {
                    stack.push((ch_h, depth + 1));
                }
            }
        }
        if !waves.is_empty() {
            out.insert(root, waves);
        }
    }
    out
}

/// Like [`sound_waves`], but traverses sound-graph wrappers (`children`) down
/// to leaf simple sounds (`cls=12`), returning every reachable `(container,
/// stream)` wave for each sound hash in `want`.
pub fn sound_tree_waves(archive: &std::path::Path, entries: &[&crate::scan::Entry], want: &[u32]) -> std::collections::HashMap<u32, Vec<(u32, u32)>> {
    let mut by_off: Vec<&crate::scan::Entry> = entries.to_vec();
    by_off.sort_by_key(|e| e.off);
    let mut out = std::collections::HashMap::new();
    for e in entries {
        let Ok(b) = crate::scan::read_entry(archive, e) else { continue };
        if !is_audio_meta(&b) || u32::from_le_bytes(b[0..4].try_into().unwrap()) != SCHEMA_SOUNDS {
            continue;
        }
        let Some(m) = parse(&b).ok().or_else(|| stitch(archive, e, &b, &by_off).and_then(|(full, _)| parse(&full).ok())) else { continue };
        for (k, v) in sound_tree_waves_in(&m, want) {
            out.entry(k).or_insert(v);
        }
    }
    out
}

/// The wave of each simple sound named in `want` (name hashes): container
/// name hash and stream id, from the sound files (schema 166) among
/// `entries`. A sound file split over two entries is read whole.
pub fn sound_waves(archive: &std::path::Path, entries: &[&crate::scan::Entry], want: &[u32]) -> std::collections::HashMap<u32, (u32, u32)> {
    let mut by_off: Vec<&crate::scan::Entry> = entries.to_vec();
    by_off.sort_by_key(|e| e.off);
    let mut out = std::collections::HashMap::new();
    for e in entries {
        let Ok(b) = crate::scan::read_entry(archive, e) else { continue };
        if !is_audio_meta(&b) || u32::from_le_bytes(b[0..4].try_into().unwrap()) != SCHEMA_SOUNDS {
            continue;
        }
        let Some(m) = parse(&b).ok().or_else(|| stitch(archive, e, &b, &by_off).and_then(|(full, _)| parse(&full).ok())) else { continue };
        for o in &m.objects {
            let (Ok(h), Some(w)) = (u32::from_str_radix(&o.hash, 16), &o.wave) else { continue };
            if let (true, Ok(c), Ok(s)) = (want.contains(&h), u32::from_str_radix(&w.container, 16), u32::from_str_radix(&w.stream, 16)) {
                out.insert(h, (c, s));
            }
        }
    }
    out
}

fn stitch(path: &std::path::Path, e: &crate::scan::Entry, b: &[u8], by_off: &[&crate::scan::Entry]) -> Option<(Vec<u8>, serde_json::Value)> {
    let last = e.streams.last()?;
    let end = (last[0] + last[1] + 15) & !15;
    let next = by_off.iter().find(|x| x.off >= end)?;
    let gap = next.off - end;
    if gap % 0x10000 != 0 || gap > 64 * 0x10000 || b.len() < 8 {
        return None;
    }
    let data_end = 8 + u32::from_le_bytes(b[4..8].try_into().ok()?) as u64;
    if (b.len() as u64) < data_end {
        return None;
    }
    let tail = crate::scan::read_entry(path, next).ok()?;
    let mut full = b.to_vec();
    full.resize(b.len() + gap as usize, 0);
    full.extend_from_slice(&tail);
    Some((full, serde_json::json!({"next": next.id, "unread_bytes": gap, "unread_at": format!("{:#x}", b.len())})))
}

#[cfg(test)]
mod tests {
    #[test]
    fn speech_voices_name_each_contexts_bank() {
        use super::*;
        assert_eq!(context_hash("GENERIC_HI"), context_hash("generic_hi"));
        // data: bank refs 1 and 2 (class 2, container), a voice of two contexts, an object that is no voice
        let mut d = Vec::new();
        let at = |d: &Vec<u8>| d.len() as u32;
        let (b1, b2) = (at(&d), 5);
        d.push(2);
        d.extend(0xc1u32.to_le_bytes());
        d.push(2);
        d.extend(0xc2u32.to_le_bytes());
        let v = at(&d);
        d.extend(2u32.to_le_bytes());
        for (h, r, t) in [(10u32, 2u16, 3u16), (20, 1, 1)] {
            d.extend(h.to_le_bytes());
            d.extend(r.to_le_bytes());
            d.extend(t.to_le_bytes());
        }
        d.extend([0; 4]);
        let junk = at(&d);
        d.extend(1u32.to_le_bytes());
        d.extend([9, 0, 0, 0, 7, 0, 1, 0]);
        let obj = |h: u32, o: u32, size: u32, class: u8| Object { hash: format!("{h:08x}"), offset: o, size, class, ..Default::default() };
        let mut file = vec![0; 8];
        file.extend(&d);
        let m = AudioMeta { schema: SCHEMA_SPEECH, data_len: d.len() as u32, table_counts: [0, 0], objects: vec![obj(1, b1, 5, 2), obj(2, b2 + b1, 5, 2), obj(0x7e, v, junk - v, 2), obj(0x7f, junk, d.len() as u32 - junk, 1)], classes: Default::default() };
        let voices = speech_voices(&file, &m);
        // the junk object's ref 7 names no bank: not a voice
        assert_eq!(voices, Voices::from([(0x7e, [(10, (0xc2, 3)), (20, (0xc1, 1))].into())]));
        assert!(speech_voices(&file, &AudioMeta { schema: 166, ..m }).is_empty());
    }

    #[test]
    fn bank_list_align() {
        use super::*;
        // a class-27 object: 8 bytes, count, then {container, size, size, 0x800, group, 1}
        let ents: [(u32, u32); 5] = [(0xa, 100), (0xb, 200), (0xc, 100), (0xd, 300), (0xe, 200)];
        let mut obj = vec![27u8, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa];
        obj.extend_from_slice(&(ents.len() as u32).to_le_bytes());
        for (c, s) in ents {
            for w in [c, s, s, 0x800, 0x77, 1] {
                obj.extend_from_slice(&w.to_le_bytes());
            }
        }
        let mut file = vec![0u8; 8];
        file.extend_from_slice(&obj);
        let o = Object { class: 27, offset: 0, size: obj.len() as u32, ..Default::default() };
        let m = AudioMeta { schema: 26, data_len: 0, table_counts: [0, 0], objects: vec![o], classes: Default::default() };
        let list = bank_list(&file, &m).unwrap();
        assert_eq!(list.len(), 5);
        assert_eq!(list[3], BankListEntry { container: 0xd, size: 300, group: 0x77 });
        assert!(bank_list(&file, &AudioMeta { schema: 166, ..m.clone() }).is_none());
        // banks in archive order with an extra bank (0x350) the list lacks;
        // 0xa and 0xd are known (anchors), the rest are placed by size
        let banks = [(0x100, 100), (0x200, 200), (0x300, 100), (0x350, 100), (0x400, 300), (0x500, 200)];
        let anchors: std::collections::BTreeMap<u64, u32> = [(0x100, 0xa), (0x400, 0xd)].into_iter().collect();
        let al = align_bank_list(&list, &banks, &anchors);
        let got: Vec<(u64, u32)> = al.iter().map(|(b, e)| (*b, e.container)).collect();
        assert_eq!(got, [(0x100, 0xa), (0x200, 0xb), (0x300, 0xc), (0x400, 0xd), (0x500, 0xe)]);
        // after the last anchor: an entry whose bank is elsewhere (size 999)
        // has a same-size bank far ahead; it must not swallow the banks
        // before that one
        let n = LOOKAHEAD + 10;
        let mut list = vec![BankListEntry { container: 1, size: 5, group: 0 }, BankListEntry { container: 2, size: 999, group: 0 }];
        let mut banks = vec![(0u64, 5u64)];
        for k in 0..n as u32 {
            list.push(BankListEntry { container: 100 + k, size: 10 + k, group: 0 });
            banks.push((1 + k as u64, 10 + k as u64));
        }
        banks.push((1 + n as u64, 999));
        let al = align_bank_list(&list, &banks, &[(0, 1)].into_iter().collect());
        assert_eq!(al.len(), 1 + n);
        assert_eq!(al[&1].container, 100);
        assert!(!al.contains_key(&(1 + n as u64)));
    }
    #[test]
    fn bank_container_pick() {
        use super::*;
        let w = |c: &str, b: Option<&str>| Object { wave: Some(Wave { container: c.into(), stream: "1".into(), bank: b.map(String::from) }), ..Default::default() };
        let m = AudioMeta { schema: SCHEMA_SOUNDS, data_len: 0, table_counts: [0, 0], objects: vec![w("0000000a", Some("100")), w("0000000a", Some("100")), w("0000000b", Some("100")), w("0000000c", Some("200")), w("0000000d", None)], classes: Default::default() };
        let mut c = BankContainers::new();
        bank_containers(&m, &mut c);
        assert_eq!(c[&0x100][&0xa], 2);
        assert!(!c.values().any(|m| m.contains_key(&0xd)));
        let one = bank_container(&c);
        assert_eq!((one[&0x100], one[&0x200]), (0xa, 0xc));
        let dir = std::env::temp_dir().join(format!("sixng_containers_{}", std::process::id()));
        save_containers(&dir, "audio.rpf", &c).unwrap();
        assert_eq!(load_containers(&dir, "audio.rpf").unwrap(), c);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn parses_minimal_file() {
        // schema 26, 8 data bytes (two objects of 4), empty tables, 2 index entries
        let mut b = Vec::new();
        for v in [26u32, 8, super::MAGIC, 0x0300_0000, 4, 0, 4, 0, 2, 0xaaaa, 0, 0xbbbb, 4] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let m = super::parse(&b).unwrap();
        assert_eq!(m.objects.len(), 2);
        assert_eq!((m.objects[0].class, m.objects[0].size), (0xea, 4));
        assert_eq!((m.objects[1].class, m.objects[1].size), (0x00, 4));
    }

    #[test]
    fn class15_children() {
        // a class-15 sound (no header fields; body: 6 bytes, k = 0, n = 2,
        // then `ref, f32, u8` x 2) pointing at two simple sounds
        let mut d: Vec<u8> = super::MAGIC.to_le_bytes().to_vec();
        d.extend_from_slice(&[15, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
        for r in [2u32, 3] {
            d.extend_from_slice(&r.to_le_bytes());
            d.extend_from_slice(&1f32.to_le_bytes());
            d.push(0);
        }
        for w in [0x11u32, 0x22] {
            d.extend_from_slice(&[12, 0]);
            d.extend_from_slice(&0xc0u32.to_le_bytes());
            d.extend_from_slice(&w.to_le_bytes());
            d.extend_from_slice(&[0, 0, 0]);
        }
        let mut b = Vec::new();
        for v in [166u32, d.len() as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&d);
        for v in [4u32, 0, 4, 0, 4, 0xa, 0, 0xb, 4, 0xc, 32, 0xd, 45] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let m = super::parse(&b).unwrap();
        assert_eq!((m.objects[1].class, m.objects[1].children.clone()), (15, vec!["0000000c".to_string(), "0000000d".to_string()]));
    }

    #[test]
    fn sound_header_fields() {
        // wrapper: masks 0, 1, 3 = 01 04 04; (0,0) nested mask 0x80, (1,2)
        // volume 600, (3,2) hash; the nested u16 (50) comes last; 12-byte body
        let d = [6u8, 0x0b, 1, 4, 4, 0x80, 0x58, 0x02, 0xfa, 0xe0, 0xff, 0xd0, 0x32, 0x00, 0xf9, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        let (h, end) = super::sound_header(&d).unwrap();
        assert_eq!(end, d.len() - 12);
        assert_eq!(h["1.2"], serde_json::json!(600));
        assert_eq!(h["3.2"], serde_json::json!("d0ffe0fa"));
        assert_eq!(h["0.0.7"], serde_json::json!(50));
    }

    #[test]
    fn sound_graph() {
        // schema 166: after the magic word, a randomized sound with children
        // 2 and 3 (data order: 0 is the magic word's "object"), then two
        // simple sounds in container 0xc0 playing waves 0x2000_0011 / 0x22
        let mut d: Vec<u8> = super::MAGIC.to_le_bytes().to_vec();
        d.extend_from_slice(&[14, 0, 2, 2, 0, 0, 0, 3, 0, 0, 0]);
        for w in [0x2000_0011u32, 0x22] {
            d.extend_from_slice(&[12, 0]);
            d.extend_from_slice(&0xc0u32.to_le_bytes());
            d.extend_from_slice(&w.to_le_bytes());
            d.extend_from_slice(&[0, 0, 0]);
        }
        let mut b = Vec::new();
        for v in [166u32, d.len() as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&d);
        for v in [4u32, 0, 4, 0, 4, 0xa, 0, 0xb, 4, 0xc, 15, 0xd, 28] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let mut m = super::parse(&b).unwrap();
        let r = &m.objects[1];
        assert_eq!((r.class, r.children.clone()), (14, vec!["0000000c".to_string(), "0000000d".to_string()]));
        assert_eq!(m.objects[2].wave.as_ref().unwrap().stream, "00000011");
        let banks = vec![(0x100u64, [0x11u32, 0x22].into_iter().collect())];
        assert_eq!(super::link(&mut m, &banks), (2, 2));
        assert_eq!(m.objects[1].streams, vec![("100".to_string(), "00000011".to_string()), ("100".to_string(), "00000022".to_string())]);
        // sound_tree_waves_in walks through the randomized parent to both leaf waves
        let tree = super::sound_tree_waves_in(&m, &[0xb]);
        assert_eq!(tree.get(&0xb), Some(&vec![(0xc0, 0x11), (0xc0, 0x22)]));
    }

    #[test]
    fn game_objects_vehicle_audio_resolves_horn_and_siren() {
        use super::*;
        let veh_h = crate::meta7a::joaat("firetruk2");
        let map_h = 0x1111_0001u32;
        let horn_h = 0x2222_0002u32;
        let siren_wrap_h = 0x3333_0003u32;
        let siren_h = 0x4444_0004u32;
        let horn_snd_a = 0xaaaa_0001u32;
        let horn_snd_b = 0xaaaa_0002u32;
        let siren_snd = 0xbbbb_0001u32;
        // Build object data block starting with MAGIC
        let mut d: Vec<u8> = MAGIC.to_le_bytes().to_vec();
        let mut rel_file_offs: Vec<u32> = Vec::new();
        let mut push_ext = |d: &mut Vec<u8>, idx: u32| {
            rel_file_offs.push(8 + d.len() as u32);
            d.extend_from_slice(&idx.to_le_bytes());
        };
        // obj 1: vehicle root (cls=9, 8 bytes)
        let veh_off = d.len() as u32;
        d.extend_from_slice(&[9, 0, 0, 0, 0, 0, 0, 0]);
        // obj 2: cls=168 component map with horn -> ext[0] (horn_h) and siren -> ext[1] (siren_wrap_h)
        let map_off = d.len() as u32;
        d.extend_from_slice(&[168, 0, 0, 0, 0, 0, 0, 0]);
        d.extend_from_slice(&crate::meta7a::joaat("horn").to_le_bytes());
        push_ext(&mut d, 0);
        d.extend_from_slice(&crate::meta7a::joaat("siren").to_le_bytes());
        push_ext(&mut d, 1);
        // obj 3: cls=113 horn settings (null placeholder at +0x0c, two real sounds at +0x28 and +0x30)
        let horn_off = d.len() as u32;
        d.extend_from_slice(&[113, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        push_ext(&mut d, 2); // +0x0c: NULL_HORN_SOUND
        d.resize(horn_off as usize + 0x28, 0);
        push_ext(&mut d, 3); // +0x28: horn_snd_a
        d.extend_from_slice(&0u32.to_le_bytes());
        push_ext(&mut d, 4); // +0x30: horn_snd_b
        // obj 4: cls=174 siren wrapper pointing to ext[5] (siren_h)
        let swrap_off = d.len() as u32;
        d.extend_from_slice(&[174, 0, 0, 0, 0, 0, 0, 0]);
        push_ext(&mut d, 5);
        // obj 5: cls=112 siren settings pointing to ext[6] (siren_snd)
        let siren_off = d.len() as u32;
        d.extend_from_slice(&[112, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        push_ext(&mut d, 6);

        let ext_table: [(u32, u32); 7] = [
            (horn_h, EXT_GAME_OBJECTS),
            (siren_wrap_h, EXT_GAME_OBJECTS),
            (NULL_HORN_SOUND, EXT_SOUNDS),
            (horn_snd_a, EXT_SOUNDS),
            (horn_snd_b, EXT_SOUNDS),
            (siren_h, EXT_GAME_OBJECTS),
            (siren_snd, EXT_SOUNDS),
        ];
        let mut b = Vec::new();
        b.extend_from_slice(&SCHEMA_GAME_OBJECTS.to_le_bytes());
        b.extend_from_slice(&(d.len() as u32).to_le_bytes());
        b.extend_from_slice(&d);
        // Two empty length-prefixed tables
        for v in [4u32, 0, 4, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        // ObjIndex (6 entries incl. magic word at offset 0)
        let idx = [(0u32, 0u32), (veh_h, veh_off), (map_h, map_off), (horn_h, horn_off), (siren_wrap_h, swrap_off), (siren_h, siren_off)];
        b.extend_from_slice(&(idx.len() as u32).to_le_bytes());
        for (h, o) in idx {
            b.extend_from_slice(&h.to_le_bytes());
            b.extend_from_slice(&o.to_le_bytes());
        }
        // Sec0..Sec3: empty
        for _ in 0..4 {
            b.extend_from_slice(&0u32.to_le_bytes());
        }
        // Sec4: external table
        b.extend_from_slice(&(ext_table.len() as u32).to_le_bytes());
        for (h, k) in ext_table {
            b.extend_from_slice(&h.to_le_bytes());
            b.extend_from_slice(&k.to_le_bytes());
        }
        // Sec5: external reloc file offsets
        b.extend_from_slice(&(rel_file_offs.len() as u32).to_le_bytes());
        for ro in rel_file_offs {
            b.extend_from_slice(&ro.to_le_bytes());
        }

        let got = vehicle_audio_from_bytes(&b, &[veh_h]);
        assert_eq!(
            got.get(&veh_h),
            Some(&VehicleAudio {
                horn_settings: Some(horn_h),
                horn_sounds: vec![horn_snd_a, horn_snd_b],
                siren_settings: Some(siren_h),
                siren_sounds: vec![siren_snd],
            })
        );
    }

    #[test]
    fn class49_and_streaming_duration() {
        let mut d = super::MAGIC.to_le_bytes().to_vec();
        let mut idx = vec![(0u32, 0u32)];
        // obj 1: cls=12 simple sound (header 0, container 0x11223344, wave 0x0000abcd, u8 0, u8 0, n=0)
        let o1 = d.len() as u32;
        idx.push((0x0000_0001, o1));
        d.extend_from_slice(&[12, 0]);
        d.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        d.extend_from_slice(&0x0000_abcdu32.to_le_bytes());
        d.extend_from_slice(&[0, 0, 0]);
        // obj 2: cls=49 sound set with 2 entries: entry 0 -> obj 1, entry 1 -> none
        let o2 = d.len() as u32;
        idx.push((0x0000_0002, o2));
        d.extend_from_slice(&[49, 0xaa, 0xaa, 0xaa, 0xaa]);
        d.extend_from_slice(&2u16.to_le_bytes());
        for (k, kid, tag) in [(0xdead_beefu32, 1u32, 0x1c0u32), (0xfeed_face, u32::MAX, 0x1c1)] {
            d.extend_from_slice(&k.to_le_bytes());
            d.extend_from_slice(&kid.to_le_bytes());
            d.extend_from_slice(&tag.to_le_bytes());
        }
        // obj 3: cls=8 streaming sound (header 0, duration 185_000 ms, u8 12, count 1, child obj 2)
        let o3 = d.len() as u32;
        idx.push((0x0000_0003, o3));
        d.extend_from_slice(&[8, 0]);
        d.extend_from_slice(&185_000u32.to_le_bytes());
        d.extend_from_slice(&[12, 1]);
        d.extend_from_slice(&2u32.to_le_bytes());

        let mut b = Vec::new();
        b.extend_from_slice(&super::SCHEMA_SOUNDS.to_le_bytes());
        b.extend_from_slice(&(d.len() as u32).to_le_bytes());
        b.extend_from_slice(&d);
        for v in [4u32, 0, 4, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&(idx.len() as u32).to_le_bytes());
        for (h, o) in idx {
            b.extend_from_slice(&h.to_le_bytes());
            b.extend_from_slice(&o.to_le_bytes());
        }

        let mut m = super::parse(&b).unwrap();
        let banks = vec![(0x4000u64, [0x0000_abcdu32].into_iter().collect())];
        let (ok, all) = super::link(&mut m, &banks);
        assert_eq!((ok, all), (1, 1));
        assert_eq!(m.objects[2].children, vec!["00000001"]);
        assert_eq!(m.objects[3].streams, vec![("4000".to_string(), "0000abcd".to_string())]);
        let durs = super::streaming_durations_ms(&b, &m);
        assert_eq!(durs.get(&3), Some(&185_000));
    }
}
