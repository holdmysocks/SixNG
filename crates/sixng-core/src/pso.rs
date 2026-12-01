//! PSO files (`PSIN` magic): the plain-file form of the self-describing
//! meta format of the `0x7a` resources (`meta7a.rs`).
//!
//! Two wire variants exist in retail archives (both start with `PSIN` and use
//! `magic (4) + u32 BE size (incl. header)` sections):
//! - **Little-endian `LSCH` PSO** (primary format, 17,557 retail files):
//!   - `PSIN`: instance data. Little-endian block table of N entries
//!     `{u32 struct hash (low 32 bits), u32 byte length, 8 x aa}` from +8,
//!     then the blocks, each 16-byte aligned, from the first aligned offset
//!     after the table. Pointers are pool references `(offset << 20) | block`
//!     (1-based block index).
//!   - `LSCH`: schema. Struct table of 32-byte entries `{u64 name hash, u32
//!     info (alignment/flags), u32 0, 8 x aa, u32 size, u16 0, u16 member
//!     count}`, then all members as 16-byte records in table order, the same
//!     record layout as the meta resources: `{u32 name (joaat, case-
//!     sensitive), u32 offset, u8 type, u8 sub, u16 reference, u32 extra}`.
//!     Struct references (`extra`) and block hashes use the low 32 bits of
//!     the 64-bit struct hash.
//!   - `LENM`: enum tables. 24-byte headers `{u64 enum hash, 8 x ee, u32 value
//!     count, u32 0}` followed by all values in header order as 16-byte entries
//!     `{i64 value, u32 name hash (case-sensitive joaat), u32 0}`.
//!   - `LSNS` (not decoded), `LGID`, `LRSC` (a copy of the meta resource
//!     header: `0DRPz`, at +0x10 u32 1-based root block index, at +0x38 u16
//!     struct count, u16 enum count, u16 block count), `CHKS`.
//! - **Big-endian `PMAP`/`PSCH` legacy PSO1** (62 retail files across
//!   `data.rpf`, `packs.rpf`, `anim.rpf`):
//!   - `PMAP`: `+0x00 u32 BE root_block` (1-based), `+0x08 u16 BE block_count`,
//!     `+0x10` `block_count` × 16-byte BE `{u32 hash, u32 offset, u32 0, u32 len}`
//!     pointing into `PSIN` (relative to the `PSIN` magic).
//!   - `PSCH`: `+0x00 u32 BE count`, `count` × 8-byte BE `{u32 hash, u32 off}`
//!     index into struct definitions (`kind=0`, 12 B header + 12 B BE members)
//!     and enum definitions (`kind=1`, 4 B header + 16 B BE `{u32 name_hash,
//!     u32 0, i64 value}` entries).
//!   - Pointers in `PSIN` are 8-byte hybrid pool references: `w0 = be32(p)`
//!     (`block = w0 & 0xfff`, `off_lo = w0 >> 20`), `w1 = le32(p + 4)`
//!     (`off = (w1 << 12) | off_lo`). `atString` (`0x0b`/`0x03`) supports
//!     inline SSO when byte `+15` has bit 7 set (`len = b15 & 0x7f`).

use crate::meta7a::{Member, Meta, StructDef};
use crate::resource::Resource;
use std::collections::HashMap;

/// One value in a PSO `LENM` enum definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    pub value: i64,
    /// Case-sensitive joaat hash of the enum value's identifier.
    pub name_hash: u32,
}

/// One enum table decoded from a PSO `LENM` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDef {
    pub hash64: u64,
    /// Low 32 bits of `hash64` (matches `Member::extra` in `LSCH`).
    pub hash: u32,
    pub values: Vec<EnumValue>,
}

pub struct Pso {
    pub res: Resource,
    pub structs: HashMap<u32, StructDef>,
    /// Full 64-bit struct hashes by their low 32 bits.
    pub struct64: HashMap<u32, u64>,
    /// Enum definitions from `LENM`, keyed by low 32 bits of the enum hash.
    pub enums: HashMap<u32, EnumDef>,
    pub blocks: Vec<(u32, u32, usize)>,
    /// 1-based root block, if the `LRSC` header copy is present.
    pub root: Option<usize>,
}

fn be32(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?))
}
fn be16(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map(|b| u16::from_be_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn be32_or0(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn be64(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map(|b| u64::from_be_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn bef32(d: &[u8], o: usize) -> f32 {
    f32::from_bits(be32_or0(d, o))
}
fn le32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn le16(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}
fn le64(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}

/// Section magic -> (data offset, data length).
pub fn sections(d: &[u8]) -> HashMap<[u8; 4], (usize, usize)> {
    let mut m = HashMap::new();
    let mut o = 0;
    while o + 8 <= d.len() {
        let Some(sz) = be32(d, o + 4).map(|x| x as usize) else { break };
        if sz < 8 || o + sz > d.len() {
            break;
        }
        m.insert(d[o..o + 4].try_into().unwrap(), (o + 8, sz - 8));
        o += sz;
    }
    m
}

pub fn is_pso(d: &[u8]) -> bool {
    d.starts_with(b"PSIN")
}

/// Parse the `LENM` section payload (after the 8-byte section header) into
/// enum definitions keyed by the low 32 bits of each 64-bit enum hash.
pub fn parse_lenm(e: &[u8]) -> HashMap<u32, EnumDef> {
    let mut hdrs = Vec::new();
    let mut k = 0;
    while k + 24 <= e.len() && e[k + 8..k + 16] == [0xee; 8] {
        let hash64 = le64(e, k);
        let count = le32(e, k + 16) as usize;
        hdrs.push((hash64, count));
        k += 24;
    }
    let mut enums = HashMap::with_capacity(hdrs.len());
    for (hash64, count) in hdrs {
        let mut values = Vec::with_capacity(count.min((e.len().saturating_sub(k)) / 16));
        for _ in 0..count {
            if k + 16 > e.len() {
                break;
            }
            let value = le64(e, k) as i64;
            let name_hash = le32(e, k + 8);
            values.push(EnumValue { value, name_hash });
            k += 16;
        }
        let hash = hash64 as u32;
        enums.insert(hash, EnumDef { hash64, hash, values });
    }
    enums
}

pub fn parse(d: &[u8]) -> Option<Pso> {
    let sec = sections(d);
    let &(pi, pl) = sec.get(b"PSIN")?;
    let &(si, sl) = sec.get(b"LSCH")?;
    let sys = d[pi - 8..pi + pl].to_vec();
    let s = &d[si..si + sl];
    // Schema.
    let mut ents = Vec::new();
    let mut k = 0;
    while k + 32 <= s.len() && s[k + 16..k + 24] == [0xaa; 8] {
        ents.push((le64(s, k), le32(s, k + 24), le16(s, k + 30) as usize));
        k += 32;
    }
    let mut structs = HashMap::new();
    let mut struct64 = HashMap::new();
    for (h, size, mc) in ents {
        let members = (0..mc)
            .map(|i| {
                let m = k + 16 * i;
                Member { hash: le32(s, m), off: le32(s, m + 4), ty: s.get(m + 8).copied().unwrap_or(0), sub: s.get(m + 9).copied().unwrap_or(0), reference: le16(s, m + 10), extra: le32(s, m + 12) }
            })
            .collect();
        k += 16 * mc;
        let h32 = h as u32;
        struct64.insert(h32, h);
        structs.insert(h32, StructDef { hash: h32, size, members });
    }
    let enums = sec.get(b"LENM").map(|&(ei, el)| parse_lenm(&d[ei..ei + el])).unwrap_or_default();
    // Block table, offsets relative to `sys` (which starts at the PSIN magic).
    let mut tab = Vec::new();
    let mut o = 8;
    while o + 16 <= sys.len() && sys[o + 8..o + 16] == [0xaa; 8] {
        tab.push((le32(&sys, o), le32(&sys, o + 4)));
        o += 16;
    }
    let mut blocks = Vec::new();
    for (h, len) in tab {
        o = (o + 15) & !15;
        blocks.push((h, len, if o + len as usize <= sys.len() { o } else { usize::MAX }));
        o += len as usize;
    }
    let root = sec.get(b"LRSC").and_then(|&(ri, rl)| {
        (rl >= 0x14 && d.get(ri..ri + 5) == Some(b"0DRPz"))
            .then(|| le32(d, ri + 0x10) as usize)
            .filter(|&b| b >= 1 && b <= blocks.len())
    });
    Some(Pso { res: Resource { sys, gfx: Vec::new(), gfx_base: 0 }, structs, struct64, enums, blocks, root })
}

impl Pso {
    pub fn meta(&self) -> Meta<'_> {
        Meta { r: &self.res, structs: self.structs.clone(), blocks: self.blocks.clone(), pso: true }
    }

    /// Look up an enum value's name hash from `LENM`.
    pub fn enum_value_hash(&self, enum_hash: u32, value: i64) -> Option<u32> {
        self.enums.get(&enum_hash)?.values.iter().find(|v| v.value == value).map(|v| v.name_hash)
    }

    /// Look up an enum value's resolved identifier name (via the executable's
    /// `enum_values.txt` table), if known.
    pub fn enum_value_name(&self, enum_hash: u32, value: i64) -> Option<&'static str> {
        crate::meta7a::enum_value_name(enum_hash, value)
    }

    /// The root object decoded to JSON (struct names as 64-bit hex).
    pub fn root_json(&self, depth: u32) -> Option<serde_json::Value> {
        let b = self.root?;
        let (h, _, o) = *self.blocks.get(b - 1)?;
        let mut v = self.meta().object(h, o, depth)?;
        if let Some(x) = self.struct64.get(&h) {
            v["_struct"] = serde_json::json!(format!("{x:016x}"));
        }
        Some(v)
    }
}

impl Pso {
    /// Root plus every block's objects by struct (64-bit hex keys) and any
    /// `LENM` enum definitions.
    pub fn to_json(&self) -> serde_json::Value {
        let m = self.meta();
        let mut objs = serde_json::Map::new();
        let mut hs: Vec<u32> = self.blocks.iter().map(|b| b.0).filter(|h| self.structs.contains_key(h)).collect();
        hs.sort();
        hs.dedup();
        for h in hs {
            let v: Vec<_> = m.objects(h).iter().filter_map(|&o| m.object(h, o, 0)).collect();
            if !v.is_empty() {
                objs.insert(self.struct64.get(&h).map(|x| format!("{x:016x}")).unwrap_or(format!("{h:08x}")), serde_json::Value::Array(v));
            }
        }
        if self.enums.is_empty() {
            return serde_json::json!({"root": self.root_json(0), "objects": objs});
        }
        let mut enum_list: Vec<&EnumDef> = self.enums.values().collect();
        enum_list.sort_by_key(|e| e.hash64);
        let mut enums_map = serde_json::Map::new();
        for ed in enum_list {
            let vals: Vec<_> = ed.values.iter().map(|v| {
                let mut obj = serde_json::json!({"value": v.value, "hash": format!("{:08x}", v.name_hash)});
                if let Some(name) = crate::meta7a::enum_value_name(ed.hash, v.value) {
                    obj["name"] = serde_json::json!(name);
                }
                obj
            }).collect();
            enums_map.insert(format!("{:016x}", ed.hash64), serde_json::Value::Array(vals));
        }
        serde_json::json!({"root": self.root_json(0), "objects": objs, "enums": enums_map})
    }
}

/// One field inside a legacy big-endian `PSCH` struct definition.
#[derive(Debug, Clone)]
pub struct Pso1Member {
    pub hash: u32,
    pub ty: u8,
    pub sub: u8,
    pub off: u16,
    pub ref_key: u32,
}

/// One struct definition decoded from a legacy big-endian `PSCH` section.
#[derive(Debug, Clone)]
pub struct Pso1Struct {
    pub hash: u32,
    pub size: u32,
    pub members: Vec<Pso1Member>,
}

/// Legacy big-endian RAGE PSO1 (`PSIN` + `PMAP` + `PSCH`).
pub struct Pso1 {
    /// Raw `PSIN` section bytes starting at the `PSIN` magic (`PMAP` block offsets
    /// are relative to byte 0 of this slice).
    pub psin: Vec<u8>,
    /// `PMAP` blocks: `(type_hash, psin_offset, byte_length)`.
    pub blocks: Vec<(u32, usize, usize)>,
    /// 1-based root block index from `PMAP + 0x00`.
    pub root: Option<usize>,
    pub structs: HashMap<u32, Pso1Struct>,
    pub enums: HashMap<u32, EnumDef>,
}

/// Parse a legacy big-endian `PMAP`/`PSCH` PSO1 file.
pub fn parse_pso1(d: &[u8]) -> Option<Pso1> {
    let sec = sections(d);
    let &(ii, il) = sec.get(b"PSIN")?;
    let &(pi, pl) = sec.get(b"PMAP")?;
    let &(si, sl) = sec.get(b"PSCH")?;
    if pl < 16 || sl < 4 {
        return None;
    }
    let psin = d[ii - 8..ii + il].to_vec();
    let pb = &d[pi..pi + pl];
    let root_id = be32_or0(pb, 0) as usize;
    let cnt = be16(pb, 8) as usize;
    if 16 + cnt * 16 > pl {
        return None;
    }
    let mut blocks = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let bo = 16 + i * 16;
        let nh = be32_or0(pb, bo);
        let off = be32_or0(pb, bo + 4) as usize;
        let len = be32_or0(pb, bo + 12) as usize;
        blocks.push((nh, off, len));
    }
    let root = (root_id >= 1 && root_id <= blocks.len()).then_some(root_id);

    let sb = &d[si..si + sl];
    let scnt = be32_or0(sb, 0) as usize;
    if 4 + scnt * 8 > sl {
        return None;
    }
    let mut structs = HashMap::new();
    let mut enums = HashMap::new();
    for i in 0..scnt {
        let sh = be32_or0(sb, 4 + i * 8);
        let soff = be32_or0(sb, 8 + i * 8) as usize;
        let Some(ro) = soff.checked_sub(8) else { continue };
        if ro + 4 > sl {
            continue;
        }
        match sb[ro] {
            0 => {
                if ro + 12 > sl {
                    continue;
                }
                let mc = be16(sb, ro + 2) as usize;
                let size = be32_or0(sb, ro + 4);
                let mut members = Vec::with_capacity(mc.min((sl - ro - 12) / 12));
                for mi in 0..mc {
                    let mo = ro + 12 + mi * 12;
                    if mo + 12 > sl {
                        break;
                    }
                    members.push(Pso1Member {
                        hash: be32_or0(sb, mo),
                        ty: sb[mo + 4],
                        sub: sb[mo + 5],
                        off: be16(sb, mo + 6),
                        ref_key: be32_or0(sb, mo + 8),
                    });
                }
                structs.insert(sh, Pso1Struct { hash: sh, size, members });
            }
            1 => {
                let ec = be16(sb, ro + 2) as usize;
                let mut values = Vec::with_capacity(ec.min((sl - ro - 4) / 16));
                for k in 0..ec {
                    let eo = ro + 4 + k * 16;
                    if eo + 16 > sl {
                        break;
                    }
                    let name_hash = be32_or0(sb, eo);
                    let value = be64(sb, eo + 8) as i64;
                    values.push(EnumValue { value, name_hash });
                }
                enums.insert(sh, EnumDef { hash64: sh as u64, hash: sh, values });
            }
            _ => {}
        }
    }
    Some(Pso1 { psin, blocks, root, structs, enums })
}

impl Pso1 {
    fn ptr_ref(&self, p: usize) -> Option<(u32, usize, usize)> {
        if p + 8 > self.psin.len() {
            return None;
        }
        let w0 = be32_or0(&self.psin, p);
        let w1_le = le32(&self.psin, p + 4);
        if w0 == 0 && w1_le == 0 {
            return None;
        }
        let bi = (w0 & 0xfff) as usize;
        let off = ((w1_le as usize) << 12) | ((w0 >> 20) as usize);
        let &(bh, boff, blen) = self.blocks.get(bi.checked_sub(1)?)?;
        (off < blen && boff.saturating_add(off) <= self.psin.len()).then_some((bh, boff + off, blen - off))
    }

    fn elem_size(&self, el: &Pso1Member) -> usize {
        match el.ty {
            0x00..=0x02 => 1,
            0x03 | 0x04 => 2,
            0x05..=0x07 | 0x0e => 4,
            0x08 | 0x24 => 8,
            0x09 => 12,
            0x0a | 0x14 => 16,
            0x0b => match el.sub {
                0x02 | 0x0e => 8,
                0x03 => 16,
                _ => 4,
            },
            0x0c => {
                if el.sub == 0x00 {
                    self.structs.get(&el.ref_key).map_or(0, |s| s.size as usize)
                } else {
                    8
                }
            }
            0x0d | 0x10 => 16,
            0x0f => match el.sub {
                0x01 => 2,
                0x02 => 1,
                0x04 => 8,
                _ => 4,
            },
            0x13 => 64,
            _ => 0,
        }
    }

    fn decode_val(
        &self,
        sd_mems: &[Pso1Member],
        parent_mems: Option<&[Pso1Member]>,
        m: &Pso1Member,
        p: usize,
        depth: u32,
    ) -> serde_json::Value {
        use serde_json::{json, Value};
        if depth > 16 || p >= self.psin.len() {
            return Value::Null;
        }
        let d = &self.psin;
        match m.ty {
            0x00 => json!(d[p] != 0),
            0x01 => json!(d[p] as i8),
            0x02 => json!(d[p]),
            0x03 => json!(be16(d, p) as i16),
            0x04 => json!(be16(d, p)),
            0x05 => json!(be32_or0(d, p) as i32),
            0x06 => json!(be32_or0(d, p)),
            0x07 => json!(bef32(d, p)),
            0x08 => json!([bef32(d, p), bef32(d, p + 4)]),
            0x09 => json!([bef32(d, p), bef32(d, p + 4), bef32(d, p + 8)]),
            0x0a | 0x14 => json!([bef32(d, p), bef32(d, p + 4), bef32(d, p + 8), bef32(d, p + 12)]),
            0x13 => json!((0..4).map(|c| [bef32(d, p + c * 16), bef32(d, p + c * 16 + 4), bef32(d, p + c * 16 + 8)]).collect::<Vec<_>>()),
            0x24 => json!(be64(d, p)),
            0x0e => {
                let v = be32_or0(d, p) as i32 as i64;
                if let Some(nm) = crate::meta7a::enum_value_name(m.ref_key, v) {
                    json!(nm)
                } else {
                    json!(v)
                }
            }
            0x0f => match m.sub {
                0x01 => json!(be16(d, p)),
                0x02 => json!(d[p]),
                0x04 => json!(be64(d, p)),
                _ => json!(be32_or0(d, p)),
            },
            0x0b => match m.sub {
                0x02 => match self.ptr_ref(p) {
                    Some((_, so, rem)) => {
                        let b = d.get(so..(so + rem.min(4096)).min(d.len())).unwrap_or(&[]);
                        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                        json!(String::from_utf8_lossy(&b[..end]))
                    }
                    None => Value::Null,
                },
                0x03 => {
                    if let Some(&b15) = d.get(p + 15) {
                        if b15 & 0x80 != 0 {
                            let n = ((b15 & 0x7f) as usize).min(15);
                            let b = d.get(p..p + n).unwrap_or(&[]);
                            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                            return json!(String::from_utf8_lossy(&b[..end]));
                        }
                    }
                    let ln = be16(d, p + 8) as usize;
                    match self.ptr_ref(p) {
                        Some((_, so, rem)) => {
                            let b = d.get(so..(so + rem.min(ln).min(4096)).min(d.len())).unwrap_or(&[]);
                            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                            json!(String::from_utf8_lossy(&b[..end]))
                        }
                        None => Value::Null,
                    }
                }
                0x07 | 0x08 | 0x0a => json!(be32_or0(d, p)),
                0x0e => json!(format!("{:016x}", be64(d, p))),
                _ => Value::Null,
            },
            0x0c => match m.sub {
                0x00 => self.decode_obj(m.ref_key, p, parent_mems, depth + 1).unwrap_or(Value::Null),
                0x03 | 0x04 => match self.ptr_ref(p) {
                    Some((bh, bo, _)) => {
                        let sh = if m.sub == 0x03 && m.ref_key != 0 { m.ref_key } else { bh };
                        self.decode_obj(sh, bo, None, depth + 1).unwrap_or(Value::Null)
                    }
                    None => Value::Null,
                },
                _ => Value::Null,
            },
            0x0d => {
                let el_idx = (m.ref_key & 0xffff) as usize;
                let el = sd_mems.get(el_idx).or_else(|| parent_mems.and_then(|pm| pm.get(el_idx)));
                let Some(el) = el else { return json!([]) };
                let esz = self.elem_size(el);
                if esz == 0 {
                    return json!([]);
                }
                match m.sub {
                    0x00 => {
                        let cnt = be16(d, p + 8) as usize;
                        let Some((_, base, _)) = self.ptr_ref(p) else { return json!([]) };
                        json!((0..cnt.min(50_000)).map(|i| self.decode_val(sd_mems, parent_mems, el, base + i * esz, depth + 1)).collect::<Vec<_>>())
                    }
                    0x0a => {
                        let cnt = be32_or0(d, p) as usize;
                        let Some((_, base, _)) = self.ptr_ref(p + 8) else { return json!([]) };
                        json!((0..cnt.min(50_000)).map(|i| self.decode_val(sd_mems, parent_mems, el, base + i * esz, depth + 1)).collect::<Vec<_>>())
                    }
                    0x01 | 0x04 => {
                        let cnt = (m.ref_key >> 16) as usize;
                        json!((0..cnt.min(50_000)).map(|i| self.decode_val(sd_mems, parent_mems, el, p + i * esz, depth + 1)).collect::<Vec<_>>())
                    }
                    _ => json!([]),
                }
            }
            0x10 => match m.sub {
                0x01 => {
                    let cnt = be16(d, p + 16) as usize;
                    let Some((bh, base, _)) = self.ptr_ref(p + 8) else { return json!([]) };
                    let esz = self.structs.get(&bh).map_or(0, |s| s.size as usize);
                    if esz == 0 {
                        return json!([]);
                    }
                    json!((0..cnt.min(50_000)).filter_map(|i| self.decode_obj(bh, base + i * esz, Some(sd_mems), depth + 1)).collect::<Vec<_>>())
                }
                0x03 => {
                    let groups = (be32_or0(d, p) as usize).min(4096);
                    let Some((bh, base, _)) = self.ptr_ref(p + 8) else { return json!([]) };
                    let esz = self.structs.get(&bh).map_or(0, |s| s.size as usize);
                    if esz == 0 {
                        return json!([]);
                    }
                    let gsz = 16 + 16 * esz;
                    let mut out = Vec::new();
                    for g in 0..groups {
                        let go = base + g * gsz;
                        if go + gsz > d.len() {
                            break;
                        }
                        for slot in 0..16 {
                            if d[go + slot] < 0x80 {
                                if let Some(obj) = self.decode_obj(bh, go + 16 + slot * esz, Some(sd_mems), depth + 1) {
                                    out.push(json!({
                                        "key": obj.get(crate::meta7a::field_name(0x6098_a50e)),
                                        "value": obj.get(crate::meta7a::field_name(0x063f_a3f2)),
                                    }));
                                }
                            }
                        }
                    }
                    json!(out)
                }
                _ => json!([]),
            },
            _ => Value::Null,
        }
    }

    fn decode_obj(&self, sh: u32, o: usize, parent_mems: Option<&[Pso1Member]>, depth: u32) -> Option<serde_json::Value> {
        let sd = self.structs.get(&sh)?;
        if depth > 16 || o + sd.size as usize > self.psin.len() {
            return None;
        }
        let mut map = serde_json::Map::new();
        map.insert("_struct".into(), serde_json::json!(format!("{sh:08x}")));
        if let Some(n) = crate::meta7a::struct_name(sh) {
            map.insert("_struct_name".into(), serde_json::json!(n));
        }
        for m in &sd.members {
            if m.hash == 0x100 {
                continue;
            }
            let v = self.decode_val(&sd.members, parent_mems, m, o + m.off as usize, depth);
            map.insert(crate::meta7a::field_name(m.hash), v);
        }
        Some(serde_json::Value::Object(map))
    }

    /// The root object decoded to JSON.
    pub fn root_json(&self) -> Option<serde_json::Value> {
        let b = self.root?;
        let &(h, o, _) = self.blocks.get(b - 1)?;
        self.decode_obj(h, o, None, 0)
    }

    /// Root plus every `PMAP` struct block's objects and `PSCH` enum definitions.
    pub fn to_json(&self) -> serde_json::Value {
        let mut objs = serde_json::Map::new();
        let mut hs: Vec<u32> = self.blocks.iter().map(|b| b.0).filter(|h| self.structs.contains_key(h)).collect();
        hs.sort();
        hs.dedup();
        for h in hs {
            let sz = self.structs.get(&h).map_or(0, |s| s.size as usize);
            if sz == 0 {
                continue;
            }
            let mut arr = Vec::new();
            for &(bh, bo, bl) in &self.blocks {
                if bh == h {
                    for k in 0..(bl / sz) {
                        if let Some(obj) = self.decode_obj(h, bo + k * sz, None, 0) {
                            arr.push(obj);
                        }
                    }
                }
            }
            if !arr.is_empty() {
                objs.insert(format!("{h:08x}"), serde_json::Value::Array(arr));
            }
        }
        if self.enums.is_empty() {
            return serde_json::json!({"format": "pso1", "root": self.root_json(), "objects": objs});
        }
        let mut enum_list: Vec<&EnumDef> = self.enums.values().collect();
        enum_list.sort_by_key(|e| e.hash);
        let mut enums_map = serde_json::Map::new();
        for ed in enum_list {
            let vals: Vec<_> = ed
                .values
                .iter()
                .map(|v| {
                    let mut obj = serde_json::json!({"value": v.value, "hash": format!("{:08x}", v.name_hash)});
                    if let Some(name) = crate::meta7a::enum_value_name(ed.hash, v.value) {
                        obj["name"] = serde_json::json!(name);
                    }
                    obj
                })
                .collect();
            enums_map.insert(format!("{:08x}", ed.hash), serde_json::Value::Array(vals));
        }
        serde_json::json!({"format": "pso1", "root": self.root_json(), "objects": objs, "enums": enums_map})
    }
}

/// Decode either a little-endian `LSCH` PSO or a legacy big-endian `PMAP`/`PSCH` PSO1 to JSON.
pub fn to_json_any(d: &[u8]) -> Option<serde_json::Value> {
    if let Some(p) = parse(d) {
        return Some(p.to_json());
    }
    parse_pso1(d).map(|p| p.to_json())
}

/// Decode PSO files to `<out>/pso/<archive>/<offset>.json` (root + objects
/// by struct; struct names are 64-bit hashes for `LSCH` or 32-bit hashes for
/// legacy `PMAP`/`PSCH` PSO1, field names resolve where the name dictionary
/// knows them). Returns (decoded, failed).
pub fn export(a: &crate::game::ArchiveInfo, entries: &[&crate::scan::Entry], out: &std::path::Path, progress: crate::export::Progress) -> anyhow::Result<(usize, usize)> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    let dir = out.join("pso").join(a.id.trim_end_matches(".rpf"));
    std::fs::create_dir_all(&dir)?;
    let total = entries.len() as u64;
    let done = AtomicU64::new(0);
    let (ok, bad) = (AtomicUsize::new(0), AtomicUsize::new(0));
    entries.par_iter().for_each(|e| {
        progress(&e.id, done.fetch_add(1, Ordering::Relaxed) + 1, total);
        let r = crate::scan::read_entry(&a.path, e).ok().and_then(|d| to_json_any(&d)).map(|mut v| {
            v["id"] = serde_json::json!(e.id);
            crate::atomic::write(dir.join(format!("{:x}.json", e.off)), serde_json::to_vec(&v).unwrap_or_default()).is_ok()
        });
        if r == Some(true) { &ok } else { &bad }.fetch_add(1, Ordering::Relaxed);
    });
    Ok((ok.into_inner(), bad.into_inner()))
}

/// Handling-record field hashes: handling name (u32 joaat of the lower-case
/// name, e.g. `phoenix`), second name hash (often 0), component list
/// (polymorphic sub-records: body/mass, transmission, engine, suspension, …).
pub const HANDLING_NAME: u32 = 0x93db_5464;
pub const HANDLING_BASE: u32 = 0x49a0_1a86;
pub const HANDLING_COMPONENTS: u32 = 0x41c8_dec7;

/// A label for a handling component from its resolved struct hash (`meta7a::struct_name`)
/// or fallback known fields.
fn component_label(c: &serde_json::Value) -> Option<&'static str> {
    if let Some(sh) = c.get("_struct").and_then(|v| v.as_str()).and_then(|s| u32::from_str_radix(s, 16).ok()) {
        if let Some(name) = crate::meta7a::struct_name(sh) {
            return Some(name);
        }
    }
    let has = |k: &str| c.get(k).is_some();
    Some(if has("fMass") {
        "ChassisHandlingData"
    } else if has("fGearRatios") {
        "DrivetrainHandlingData"
    } else if has("fOilVolume") {
        "EngineHandlingData"
    } else if has("fPetrolTankVolume") {
        "FuelHandlingData"
    } else if has("fSteeringLock") {
        "WheelsHandlingData"
    } else if has("fSuspensionCompDamp") {
        "SuspensionHandlingData"
    } else if has("fThrust") || has("fLiftMult") {
        "FlyingHandlingData"
    } else if has("fCollisionDamageMult") {
        "VehicleDamageHandlingData"
    } else {
        return None;
    })
}

/// Recursively attach `_struct_name` to every PSO object whose `_struct` hash
/// resolves in `meta7a::struct_name`.
fn annotate_struct_names(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            if let Some(name) = map
                .get("_struct")
                .and_then(|x| x.as_str())
                .and_then(|s| u32::from_str_radix(s, 16).ok())
                .and_then(crate::meta7a::struct_name)
            {
                map.insert("_struct_name".to_string(), serde_json::json!(name));
            }
            for child in map.values_mut() {
                annotate_struct_names(child);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                annotate_struct_names(item);
            }
        }
        _ => {}
    }
}

/// Retail aircraft landing-gear door open angles (radians) from
/// `LandingGearHandlingData` (`5ed163ea`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LandingGearDoorAngles {
    pub front: f32,
    pub rear: f32,
    pub rear2: f32,
    pub rear_mid: f32,
}

/// Extract `LandingGearHandlingData` (`5ed163ea`) door open angles from a
/// handling record's components array.
pub fn landing_gear_door_angles(components: &[serde_json::Value]) -> Option<LandingGearDoorAngles> {
    let lg = components.iter().find(|c| c.get("_struct").and_then(|v| v.as_str()) == Some("5ed163ea"))?;
    let f = |k: &str| lg.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    Some(LandingGearDoorAngles {
        front: f("fGearDoorFrontOpen"),
        rear: f("fGearDoorRearOpen"),
        rear2: f("fGearDoorRearOpen2"),
        rear_mid: f("fGearDoorRearMOpen"),
    })
}

/// `fSteeringLock` (case-sensitive joaat).
const STEERING_LOCK: u32 = 0xd9cd_734b;
/// `fSuspensionRaise` (case-sensitive joaat).
const SUSPENSION_RAISE: u32 = 0xf413_4b36;

/// Per-handling-record fields joined into `vehicles.json` for Model Viewer
/// parity: steering lock, stock suspension ride-height raise, and aircraft
/// landing-gear door open angles (`LandingGearHandlingData` `5ed163ea`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandlingSummary {
    pub steer_lock: Option<f32>,
    pub suspension_raise: Option<f32>,
    pub gear_doors: Option<LandingGearDoorAngles>,
    pub base: u32,
}

/// Extract `HandlingSummary` for every handling record in the PSO files of
/// `entries`, keyed by handling name hash. Inherited fields follow `base` via
/// [`handling_summary`].
pub fn handling_summaries(archive: &std::path::Path, entries: &[&crate::scan::Entry]) -> HashMap<u32, HandlingSummary> {
    use rayon::prelude::*;
    let (hn, hb, hc, lock, sraise) = (
        crate::meta7a::field_name(HANDLING_NAME),
        crate::meta7a::field_name(HANDLING_BASE),
        crate::meta7a::field_name(HANDLING_COMPONENTS),
        crate::meta7a::field_name(STEERING_LOCK),
        crate::meta7a::field_name(SUSPENSION_RAISE),
    );
    fn find(v: &serde_json::Value, key: &str) -> Option<f64> {
        match v {
            serde_json::Value::Object(o) => o.get(key).and_then(|x| x.as_f64()).or_else(|| o.values().find_map(|x| find(x, key))),
            serde_json::Value::Array(a) => a.iter().find_map(|x| find(x, key)),
            _ => None,
        }
    }
    entries
        .par_iter()
        .filter_map(|e| {
            let p = parse(&crate::scan::read_entry(archive, e).ok()?)?;
            let m = p.meta();
            let mut v = Vec::new();
            for (&h, sd) in &p.structs {
                let has = |x: u32| sd.members.iter().any(|mm| mm.hash == x);
                if !(has(HANDLING_NAME) && has(HANDLING_COMPONENTS)) {
                    continue;
                }
                for o in m.objects(h) {
                    let Some(ob) = m.object(h, o, 0) else { continue };
                    let n = ob.get(&hn).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let b = ob.get(&hb).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let gear_doors = ob.get(&hc).and_then(|x| x.as_array()).and_then(|a| landing_gear_door_angles(a));
                    v.push((
                        n,
                        HandlingSummary {
                            steer_lock: find(&ob, &lock).map(|x| x as f32),
                            suspension_raise: find(&ob, &sraise).map(|x| x as f32),
                            gear_doors,
                            base: b,
                        },
                    ));
                }
            }
            Some(v)
        })
        .flatten()
        .collect()
}

/// Resolve a handling name's summary fields, inheriting missing ones from its
/// `base` chain (up to 8 hops).
pub fn handling_summary(map: &HashMap<u32, HandlingSummary>, name: u32) -> Option<HandlingSummary> {
    let mut out = *map.get(&name)?;
    let mut n = out.base;
    for _ in 0..8 {
        if out.steer_lock.is_some() && out.suspension_raise.is_some() && out.gear_doors.is_some() {
            break;
        }
        let Some(&b) = map.get(&n) else { break };
        if out.steer_lock.is_none() {
            out.steer_lock = b.steer_lock;
        }
        if out.suspension_raise.is_none() {
            out.suspension_raise = b.suspension_raise;
        }
        if out.gear_doors.is_none() {
            out.gear_doors = b.gear_doors;
        }
        if b.base == n || b.base == 0 {
            break;
        }
        n = b.base;
    }
    Some(out)
}

/// The steering lock (radians, the largest angle of the steered wheels) of
/// every handling record in the PSO files of `entries`: handling name hash
/// -> (lock where the record has one, base record's name hash). A record
/// without a lock takes its base's (`steering_lock`).
pub fn steering_locks(archive: &std::path::Path, entries: &[&crate::scan::Entry]) -> HashMap<u32, (Option<f32>, u32)> {
    handling_summaries(archive, entries)
        .into_iter()
        .map(|(k, v)| (k, (v.steer_lock, v.base)))
        .collect()
}

/// The steering lock of a handling name, following base records.
pub fn steering_lock(locks: &HashMap<u32, (Option<f32>, u32)>, name: u32) -> Option<f32> {
    let mut n = name;
    for _ in 0..8 {
        let &(l, base) = locks.get(&n)?;
        if l.is_some() {
            return l;
        }
        n = base;
    }
    None
}

/// Vehicle handling (`sixng handling`): every PSO object with a handling
/// name and a component list, from every PSO in `entries`, with the name
/// resolved through `names` (joaat -> name). Writes `<out>/pso/handling.json`.
pub fn export_handling(a: &crate::game::ArchiveInfo, entries: &[&crate::scan::Entry], names: &HashMap<u32, String>, out: &std::path::Path) -> anyhow::Result<serde_json::Value> {
    use rayon::prelude::*;
    use serde_json::json;
    let hn = crate::meta7a::field_name(HANDLING_NAME);
    let hb = crate::meta7a::field_name(HANDLING_BASE);
    let hc = crate::meta7a::field_name(HANDLING_COMPONENTS);
    let mut recs: Vec<(String, serde_json::Value)> = entries
        .par_iter()
        .filter_map(|e| {
            let p = parse(&crate::scan::read_entry(&a.path, e).ok()?)?;
            let m = p.meta();
            let mut v = Vec::new();
            for (&h, sd) in &p.structs {
                let has = |x: u32| sd.members.iter().any(|mm| mm.hash == x);
                if !(has(HANDLING_NAME) && has(HANDLING_COMPONENTS)) {
                    continue;
                }
                for o in m.objects(h) {
                    let Some(mut ob) = m.object(h, o, 0) else { continue };
                    let n = ob.get(&hn).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let b = ob.get(&hb).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let mut comps = ob.get_mut(&hc).map(|x| x.take()).unwrap_or(json!([]));
                    for c in comps.as_array_mut().into_iter().flatten() {
                        annotate_struct_names(c);
                        if let Some(l) = component_label(c) {
                            c["_component"] = json!(l);
                        }
                    }
                    v.push((e.id.clone(), json!({
                        "handling": format!("{n:08x}"), "name": names.get(&n),
                        "base": format!("{b:08x}"), "base_name": names.get(&b),
                        "file": e.id, "components": comps,
                    })));
                }
            }
            Some(v)
        })
        .flatten()
        .collect();
    recs.sort_by(|x, y| (x.1["name"].as_str(), x.1["handling"].as_str()).cmp(&(y.1["name"].as_str(), y.1["handling"].as_str())));
    let named = recs.iter().filter(|r| !r.1["name"].is_null()).count();
    let dir = out.join("pso");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("handling.json");
    crate::atomic::write(&path, serde_json::to_vec_pretty(&json!({
        "note": "Vehicle handling records. Field names resolve where known (GTA V handling names, case-sensitive joaat); others are hashes. Components are typed sub-records (_struct).",
        "records": recs.iter().map(|r| &r.1).collect::<Vec<_>>(),
    }))?)?;
    Ok(json!({"records": recs.len(), "named": named, "file": path}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handling_component_structs_and_fields_resolve_by_exact_joaat() {
        let structs = [
            (0xb4e0_f8b0, "ChassisHandlingData"),
            (0xedf4_8412, "WheelsHandlingData"),
            (0x88d3_a1a3, "EngineHandlingData"),
            (0xc746_f5ed, "SuspensionHandlingData"),
            (0x6fdd_2f18, "DrivetrainHandlingData"),
            (0x7031_7f27, "FuelHandlingData"),
            (0x8e17_9807, "WatercraftHandlingData"),
            (0x76c0_1d33, "AeroHandlingData"),
            (0x4267_3d59, "ActiveAeroHandlingData"),
            (0x0da1_1ed9, "WheelsDownforceHandlingData"),
            (0x53c1_e998, "BikeHandlingData"),
            (0xac3e_2823, "PedalBikeHandlingData"),
            (0x5ed1_63ea, "LandingGearHandlingData"),
            (0x3859_8d33, "PropellerHandlingData"),
            (0xf162_038f, "FlyingHandlingData"),
            (0x1de2_9048, "HeliSkidHandlingData"),
            (0x2e6cb6a6, "DoorsHandlingData"),
            (0x20fccd1c, "VehicleCargoData"),
            (0xaba6_ff99, "ArticulatedArmHandlingData"),
            (0x34a5_584c, "TracksHandlingData"),
            (0xdd59_a158, "TrainHandlingData"),
            (0x7475_b8ea, "VehicleDamageHandlingData"),
            (0xe6e4_f038, "WatercraftEngineParams"),
            (0xbdaf_2dc0, "SuspensionInfo"),
            (0x041d_94b8, "VehicleDifferentialInfo"),
            (0x8704_72c1, "RotorDefinition"),
        ];
        for (h, name) in structs {
            assert_eq!(crate::meta7a::struct_name(h), Some(name), "struct {name}");
            let v = json!({"_struct": format!("{h:08x}")});
            assert_eq!(component_label(&v), Some(name));
        }
        let fields = [
            (0x9044_a6a6, "CentreOfMassOffset"),
            (0x95d1_533a, "InertiaMultiplier"),
            (0x858e_9437, "fTorqueCurve"),
            (0x4eff_c576, "fEngineInertia"),
            (0x1ae8_0313, "fFrontToe"),
            (0xe542_508b, "fRearToe"),
            (0x8baede6c, "fDownforceBias"),
            (0x7e7e_0b25, "fGearDoorFrontOpen"),
            (0x4a3a_57fa, "fGearDoorRearOpen"),
            (0xdbcd_0480, "fGearDoorRearOpen2"),
            (0x46ab_3abd, "fGearDoorRearMOpen"),
            (0xa183_f24f, "TyrePressure"),
        ];
        for (h, name) in fields {
            assert_eq!(crate::names::joaat_exact(name), h, "field {name}");
            assert_eq!(crate::meta7a::field_name(h), name);
        }
    }

    #[test]
    fn landing_gear_door_angles_reads_5ed163ea() {
        let mut comp = json!({
            "_struct": "5ed163ea",
            "fGearDoorFrontOpen": 1.570796,
            "fGearDoorRearOpen": 2.0,
            "fGearDoorRearOpen2": 2.0,
            "fGearDoorRearMOpen": 1.9,
        });
        annotate_struct_names(&mut comp);
        assert_eq!(comp["_struct_name"], "LandingGearHandlingData");
        let a = landing_gear_door_angles(&[comp]).unwrap();
        assert!((a.front - 1.570796).abs() < 1e-5);
        assert!((a.rear - 2.0).abs() < 1e-5);
        assert!((a.rear_mid - 1.9).abs() < 1e-5);
    }

    fn push_sec(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(body);
    }

    #[test]
    fn parses_lenm_section_and_signed_values() {
        let mut lenm = Vec::new();
        // Enum 1: hash64=0x1111_2222_3333_4444, 2 values (-1, 0)
        lenm.extend_from_slice(&0x1111_2222_3333_4444u64.to_le_bytes());
        lenm.extend_from_slice(&[0xee; 8]);
        lenm.extend_from_slice(&2u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Enum 2: hash64=0x59f5_bb8a_6269_70e3 (BlendMode: 0=Alpha, 1=Additive), 2 values
        lenm.extend_from_slice(&0x59f5_bb8a_6269_70e3u64.to_le_bytes());
        lenm.extend_from_slice(&[0xee; 8]);
        lenm.extend_from_slice(&2u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Values for Enum 1
        lenm.extend_from_slice(&(-1i64).to_le_bytes());
        lenm.extend_from_slice(&0xaaaa_0001u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        lenm.extend_from_slice(&0i64.to_le_bytes());
        lenm.extend_from_slice(&0xaaaa_0002u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        // Values for Enum 2
        lenm.extend_from_slice(&0i64.to_le_bytes());
        lenm.extend_from_slice(&0xbe14_289fu32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());
        lenm.extend_from_slice(&1i64.to_le_bytes());
        lenm.extend_from_slice(&0xb87d_4973u32.to_le_bytes());
        lenm.extend_from_slice(&0u32.to_le_bytes());

        let mut pso_bytes = Vec::new();
        push_sec(&mut pso_bytes, b"PSIN", &[]);
        push_sec(&mut pso_bytes, b"LSCH", &[]);
        push_sec(&mut pso_bytes, b"LENM", &lenm);

        let p = parse(&pso_bytes).expect("parse minimal pso with LENM");
        assert_eq!(p.enums.len(), 2);
        let e1 = &p.enums[&0x3333_4444];
        assert_eq!(e1.hash64, 0x1111_2222_3333_4444);
        assert_eq!(e1.values, vec![
            EnumValue { value: -1, name_hash: 0xaaaa_0001 },
            EnumValue { value: 0, name_hash: 0xaaaa_0002 },
        ]);
        assert_eq!(p.enum_value_hash(0x3333_4444, -1), Some(0xaaaa_0001));
        assert_eq!(p.enum_value_hash(0x6269_70e3, 0), Some(0xbe14_289f));
        assert_eq!(p.enum_value_name(0x6269_70e3, 0), Some("Alpha"));
        assert_eq!(p.enum_value_name(0x6269_70e3, 1), Some("Additive"));

        let j = p.to_json();
        assert_eq!(j["enums"]["59f5bb8a626970e3"][0]["name"], "Alpha");
    }

    #[test]
    fn handles_empty_or_truncated_lenm() {
        assert!(parse_lenm(&[]).is_empty());
        // Header claims 5 values, payload only has 1
        let mut bad = Vec::new();
        bad.extend_from_slice(&0x1234_5678u64.to_le_bytes());
        bad.extend_from_slice(&[0xee; 8]);
        bad.extend_from_slice(&5u32.to_le_bytes());
        bad.extend_from_slice(&0u32.to_le_bytes());
        bad.extend_from_slice(&7i64.to_le_bytes());
        bad.extend_from_slice(&0xdead_beefu32.to_le_bytes());
        bad.extend_from_slice(&0u32.to_le_bytes());
        let m = parse_lenm(&bad);
        assert_eq!(m[&0x1234_5678].values.len(), 1);
        assert_eq!(m[&0x1234_5678].values[0].value, 7);
    }

    #[test]
    fn parses_lrsc_root_block_from_offset_0x10() {
        let mut pso = Vec::new();

        // PSIN: 2 blocks (blk1=child u32=7, blk2=root u32=42)
        let mut psin = Vec::new();
        for (h, len) in [(0x1111_1111u32, 4u32), (0x2222_2222u32, 4u32)] {
            psin.extend_from_slice(&h.to_le_bytes());
            psin.extend_from_slice(&len.to_le_bytes());
            psin.extend_from_slice(&[0xaa; 8]);
        }
        psin.resize(40, 0);
        psin.extend_from_slice(&7u32.to_le_bytes());
        psin.resize(56, 0);
        psin.extend_from_slice(&42u32.to_le_bytes());
        push_sec(&mut pso, b"PSIN", &psin);

        // LSCH: 2 structs, 1 member each
        let mut lsch = Vec::new();
        for h64 in [0x0001_0000_1111_1111u64, 0x0002_0000_2222_2222u64] {
            lsch.extend_from_slice(&h64.to_le_bytes());
            lsch.extend_from_slice(&0u64.to_le_bytes());
            lsch.extend_from_slice(&[0xaa; 8]);
            lsch.extend_from_slice(&4u32.to_le_bytes());
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&1u16.to_le_bytes());
        }
        for mh in [0xaaaa_0001u32, 0xbbbb_0002u32] {
            lsch.extend_from_slice(&mh.to_le_bytes());
            lsch.extend_from_slice(&0u32.to_le_bytes());
            lsch.push(0x15); // u32
            lsch.push(0);
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&0u32.to_le_bytes());
        }
        push_sec(&mut pso, b"LSCH", &lsch);

        // LRSC: root block = 2 at +0x10, enum count = 1 at +0x3A (deliberately != root)
        let mut lrsc = vec![0u8; 80];
        lrsc[..5].copy_from_slice(b"0DRPz");
        lrsc[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
        lrsc[0x38..0x3A].copy_from_slice(&2u16.to_le_bytes());
        lrsc[0x3A..0x3C].copy_from_slice(&1u16.to_le_bytes());
        lrsc[0x3C..0x3E].copy_from_slice(&2u16.to_le_bytes());
        push_sec(&mut pso, b"LRSC", &lrsc);

        let parsed = parse(&pso).expect("valid synthetic PSO");
        assert_eq!(parsed.root, Some(2));
        let root_val = parsed.root_json(0).expect("root json");
        assert_eq!(root_val["_struct"], "0002000022222222");
        assert_eq!(root_val["bbbb0002"], 42);
    }

    #[test]
    fn parses_legacy_big_endian_pmap_psch_pso1() {
        // Synthetic big-endian PSO1 with:
        // - Block 1 (0x00000001): NUL-terminated string pool "long_heap_label\0"
        // - Block 2 (0x22222222, sz=24): 2 child structs { u32 id, f32 weight, atString SSO label }
        // - Block 3 (0x11111111, sz=32, ROOT): { atArray children (ptr -> blk 2 off 24, cnt=1), char* title (ptr -> blk 1 off 0), i32 enum_val }
        let mut psin_body = vec![0u8; 8]; // pad so blk1 starts at PSIN offset 0x10
        let blk1_off = 8 + psin_body.len(); // 0x10
        psin_body.extend_from_slice(b"long_heap_label\0");
        let blk1_len = 16usize;

        let blk2_off = 8 + psin_body.len(); // 0x20
        // Child 0 (24 B): id=1, weight=1.5, SSO="first"
        let mut c0 = vec![0u8; 24];
        c0[0..4].copy_from_slice(&1u32.to_be_bytes());
        c0[4..8].copy_from_slice(&1.5f32.to_bits().to_be_bytes());
        c0[8..13].copy_from_slice(b"first");
        c0[23] = 0x80 | 5;
        // Child 1 (24 B, at offset 24 in blk 2): id=2, weight=2.25, SSO="second_sso"
        let mut c1 = vec![0u8; 24];
        c1[0..4].copy_from_slice(&2u32.to_be_bytes());
        c1[4..8].copy_from_slice(&2.25f32.to_bits().to_be_bytes());
        c1[8..18].copy_from_slice(b"second_sso");
        c1[23] = 0x80 | 10;
        psin_body.extend_from_slice(&c0);
        psin_body.extend_from_slice(&c1);
        let blk2_len = 48usize;

        let blk3_off = 8 + psin_body.len(); // 0x50
        let mut root_b = vec![0u8; 32];
        // +0x00: atArray32 -> count=1, cap=1, ptr=(off=24, blk=2) => w0 = (24 << 20) | 2, w1_le = 0
        root_b[0..4].copy_from_slice(&1u32.to_be_bytes());
        root_b[4..8].copy_from_slice(&1u32.to_be_bytes());
        root_b[8..12].copy_from_slice(&(((24u32) << 20) | 2u32).to_be_bytes());
        // +0x10: char* ptr to blk 1 off 0
        root_b[16..20].copy_from_slice(&1u32.to_be_bytes());
        // +0x18: enum value = 1
        root_b[24..28].copy_from_slice(&1i32.to_be_bytes());
        psin_body.extend_from_slice(&root_b);
        let blk3_len = 32usize;

        // PMAP: root_id=3, count=3
        let mut pmap = Vec::new();
        pmap.extend_from_slice(&3u32.to_be_bytes());
        pmap.extend_from_slice(&0u32.to_be_bytes());
        pmap.extend_from_slice(&3u16.to_be_bytes());
        pmap.extend_from_slice(&[0x70; 6]);
        for (h, o, l) in [
            (0x0000_0001u32, blk1_off as u32, blk1_len as u32),
            (0x2222_2222u32, blk2_off as u32, blk2_len as u32),
            (0x1111_1111u32, blk3_off as u32, blk3_len as u32),
        ] {
            pmap.extend_from_slice(&h.to_be_bytes());
            pmap.extend_from_slice(&o.to_be_bytes());
            pmap.extend_from_slice(&0u32.to_be_bytes());
            pmap.extend_from_slice(&l.to_be_bytes());
        }

        // PSCH: 3 entries (root struct, child struct, 1 enum)
        let mut s_root = Vec::new();
        s_root.extend_from_slice(&[0, 0, 0, 4]); // kind=0, mc=4
        s_root.extend_from_slice(&32u32.to_be_bytes());
        s_root.extend_from_slice(&0u32.to_be_bytes());
        let push_m = |buf: &mut Vec<u8>, h: u32, ty: u8, sub: u8, off: u16, rk: u32| {
            buf.extend_from_slice(&h.to_be_bytes());
            buf.push(ty);
            buf.push(sub);
            buf.extend_from_slice(&off.to_be_bytes());
            buf.extend_from_slice(&rk.to_be_bytes());
        };
        push_m(&mut s_root, 0x100, 0x0c, 0x00, 0, 0x2222_2222);
        push_m(&mut s_root, 0xaaaa_0001, 0x0d, 0x0a, 0, 0);
        push_m(&mut s_root, 0xaaaa_0002, 0x0b, 0x02, 16, 0);
        push_m(&mut s_root, 0xaaaa_0003, 0x0e, 0x01, 24, 0x3333_3333);

        let mut s_child = Vec::new();
        s_child.extend_from_slice(&[0, 0, 0, 3]); // kind=0, mc=3
        s_child.extend_from_slice(&24u32.to_be_bytes());
        s_child.extend_from_slice(&0u32.to_be_bytes());
        push_m(&mut s_child, 0xbbbb_0001, 0x06, 0x00, 0, 0);
        push_m(&mut s_child, 0xbbbb_0002, 0x07, 0x00, 4, 0);
        push_m(&mut s_child, 0xbbbb_0003, 0x0b, 0x03, 8, 0);

        let mut s_enum = Vec::new();
        s_enum.extend_from_slice(&[1, 0, 0, 2]); // kind=1, count=2
        s_enum.extend_from_slice(&0xcccc_0001u32.to_be_bytes());
        s_enum.extend_from_slice(&0u32.to_be_bytes());
        s_enum.extend_from_slice(&0i64.to_be_bytes());
        s_enum.extend_from_slice(&0xcccc_0002u32.to_be_bytes());
        s_enum.extend_from_slice(&0u32.to_be_bytes());
        s_enum.extend_from_slice(&1i64.to_be_bytes());

        // PSCH offsets are relative to PSCH section start (+8 for magic+size)
        let idx_end = 8 + 4 + 3 * 8;
        let off_root = idx_end as u32;
        let off_child = off_root + s_root.len() as u32;
        let off_enum = off_child + s_child.len() as u32;
        let mut psch = Vec::new();
        psch.extend_from_slice(&3u32.to_be_bytes());
        for (h, o) in [(0x1111_1111u32, off_root), (0x2222_2222u32, off_child), (0x3333_3333u32, off_enum)] {
            psch.extend_from_slice(&h.to_be_bytes());
            psch.extend_from_slice(&o.to_be_bytes());
        }
        psch.extend_from_slice(&s_root);
        psch.extend_from_slice(&s_child);
        psch.extend_from_slice(&s_enum);

        let mut raw = Vec::new();
        push_sec(&mut raw, b"PSIN", &psin_body);
        push_sec(&mut raw, b"PMAP", &pmap);
        push_sec(&mut raw, b"PSCH", &psch);

        // Regular LSCH parse returns None; parse_pso1 & to_json_any succeed!
        assert!(parse(&raw).is_none());
        let p1 = parse_pso1(&raw).expect("valid PSO1");
        assert_eq!(p1.root, Some(3));
        assert_eq!(p1.enums[&0x3333_3333].values.len(), 2);
        let j = to_json_any(&raw).expect("to_json_any");
        assert_eq!(j["format"], "pso1");
        assert_eq!(j["root"]["aaaa0002"], "long_heap_label");
        assert_eq!(j["root"]["aaaa0003"], 1);
        let arr = j["root"]["aaaa0001"].as_array().expect("child array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["bbbb0001"], 2);
        assert_eq!(arr[0]["bbbb0002"], 2.25);
        assert_eq!(arr[0]["bbbb0003"], "second_sso");
    }

    #[test]
    fn handling_summary_inherits_missing_fields_from_base() {
        let mut map = HashMap::new();
        let base_doors = LandingGearDoorAngles { front: 1.57, rear: 2.0, rear2: 2.0, rear_mid: 1.8 };
        map.insert(1, HandlingSummary { steer_lock: Some(0.65), suspension_raise: Some(0.04), gear_doors: Some(base_doors), base: 0 });
        map.insert(2, HandlingSummary { steer_lock: Some(0.72), suspension_raise: None, gear_doors: None, base: 1 });
        let s = handling_summary(&map, 2).expect("resolved");
        assert_eq!(s.steer_lock, Some(0.72));
        assert_eq!(s.suspension_raise, Some(0.04));
        assert_eq!(s.gear_doors, Some(base_doors));
    }
}
