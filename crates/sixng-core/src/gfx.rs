//! Scaleform `.gfx` / Flash `.swf` movie inspection: header dimensions,
//! ActionScript 3 classes and packages from `DoABC` tags (82 / 72),
//! `SymbolClass` linkages (tag 76), and `ExportAssets` entries (tag 56).
//!
//! Plain `GFX`/`FWS` and zlib-compressed `CFX`/`CWS` headers are supported.
//! The ActionScript 3 ABC parser reads the constant pool (strings, namespaces,
//! multinames), skips `method_info` and `metadata_info`, and decodes every
//! `instance_info` class record (qualified name, package, superclass,
//! interface flag, and implemented interfaces).

use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use std::collections::BTreeSet;
use std::io::Read;

/// SWF / Scaleform tag codes decoded by this module.
pub const TAG_END: u16 = 0;
pub const TAG_EXPORT_ASSETS: u16 = 56;
pub const TAG_DO_ABC_RAW: u16 = 72;
pub const TAG_SYMBOL_CLASS: u16 = 76;
pub const TAG_DO_ABC: u16 = 82;

/// An ActionScript 3 class or interface declared in a `DoABC` tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AbcClass {
    /// Fully qualified class name (`package.Class`, or `Class` in the default package).
    pub name: String,
    /// Package namespace (empty for top-level classes).
    pub package: String,
    /// Unqualified class name.
    pub short_name: String,
    /// Superclass qualified name, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub super_class: Option<String>,
    /// True when the ABC `CONSTANT_ClassInterface` flag (`0x04`) is set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_interface: bool,
    /// Implemented interface qualified names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<String>,
}

/// A character-id to symbol-name entry from `SymbolClass` (76) or `ExportAssets` (56).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Symbol {
    /// Character id (`0` in `SymbolClass` is the movie's root document class).
    pub id: u16,
    pub name: String,
}

/// Decoded structure of a Scaleform `.gfx` / Flash `.swf` movie.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MovieInfo {
    pub magic: String,
    pub version: u8,
    /// Stage width in pixels (from the SWF `RECT` in twips).
    pub width: f32,
    /// Stage height in pixels (from the SWF `RECT` in twips).
    pub height: f32,
    /// Frame rate in frames per second (8.8 fixed-point).
    pub frame_rate: f32,
    pub frame_count: u16,
    /// Root document class (`SymbolClass` entry with `id == 0`), when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_class: Option<String>,
    /// Sorted distinct non-empty ActionScript packages declared in the movie.
    pub packages: Vec<String>,
    /// ActionScript 3 classes declared in `DoABC` tags.
    pub classes: Vec<AbcClass>,
    /// `SymbolClass` (tag 76) character-id -> class linkages.
    pub symbols: Vec<Symbol>,
    /// `ExportAssets` (tag 56) character-id -> exported asset names.
    pub exports: Vec<Symbol>,
    /// Total SWF/Scaleform tags encountered (excluding `End`).
    pub tag_count: usize,
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_ub(&mut self, n: usize) -> Result<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.bit_pos >> 3).ok_or_else(|| anyhow!("unexpected EOF in SWF RECT"))?;
            val = (val << 1) | u32::from((byte >> (7 - (self.bit_pos & 7))) & 1);
            self.bit_pos += 1;
        }
        Ok(val)
    }

    fn read_sb(&mut self, n: usize) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.read_ub(n)? as i64;
        let sign = 1i64 << (n - 1);
        Ok(if v & sign != 0 { (v - (1i64 << n)) as i32 } else { v as i32 })
    }

    fn byte_len(&self) -> usize {
        self.bit_pos.div_ceil(8)
    }
}

struct AbcReader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> AbcReader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }

    fn u8(&mut self) -> Result<u8> {
        let v = *self.b.get(self.p).ok_or_else(|| anyhow!("truncated ABC at {:#x}", self.p))?;
        self.p += 1;
        Ok(v)
    }

    fn u16(&mut self) -> Result<u16> {
        let s = self.b.get(self.p..self.p + 2).ok_or_else(|| anyhow!("truncated ABC at {:#x}", self.p))?;
        self.p += 2;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        let end = self.p.checked_add(n).ok_or_else(|| anyhow!("ABC offset overflow"))?;
        if end > self.b.len() {
            bail!("truncated ABC at {:#x} (need {n} bytes)", self.p);
        }
        self.p = end;
        Ok(())
    }

    /// Variable-length unsigned 30-bit integer (1..=5 bytes, 7 bits per byte).
    fn u30(&mut self) -> Result<usize> {
        let mut val = 0u32;
        let mut shift = 0u32;
        for _ in 0..5 {
            let byte = self.u8()?;
            val |= u32::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Ok(val as usize);
            }
            shift += 7;
        }
        Ok(val as usize)
    }

    fn string(&mut self) -> Result<String> {
        let len = self.u30()?;
        let end = self.p.checked_add(len).ok_or_else(|| anyhow!("ABC string length overflow"))?;
        let s = self.b.get(self.p..end).ok_or_else(|| anyhow!("truncated ABC string at {:#x}", self.p))?;
        self.p = end;
        Ok(String::from_utf8_lossy(s).into_owned())
    }
}

fn qualify(pkg: &str, name: &str) -> String {
    if pkg.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        pkg.to_string()
    } else {
        format!("{pkg}.{name}")
    }
}

/// Parse all `instance_info` class declarations from an ActionScript 3 ABC block.
pub fn parse_abc_classes(abc: &[u8]) -> Result<Vec<AbcClass>> {
    let mut r = AbcReader::new(abc);
    let _minor = r.u16()?;
    let _major = r.u16()?;

    // Constant pool: ints, uints, doubles
    let int_count = r.u30()?;
    for _ in 1..int_count {
        let _ = r.u30()?;
    }
    let uint_count = r.u30()?;
    for _ in 1..uint_count {
        let _ = r.u30()?;
    }
    let double_count = r.u30()?;
    if double_count > 1 {
        r.skip((double_count - 1).checked_mul(8).ok_or_else(|| anyhow!("double pool overflow"))?)?;
    }

    // Constant pool: strings (index 0 is implicit "")
    let str_count = r.u30()?;
    let mut strings = Vec::with_capacity(str_count.max(1));
    strings.push(String::new());
    for _ in 1..str_count {
        strings.push(r.string()?);
    }

    // Constant pool: namespaces (index 0 is implicit "")
    let ns_count = r.u30()?;
    let mut namespaces = Vec::with_capacity(ns_count.max(1));
    namespaces.push(String::new());
    for _ in 1..ns_count {
        let _kind = r.u8()?;
        let name_idx = r.u30()?;
        namespaces.push(strings.get(name_idx).cloned().unwrap_or_default());
    }

    // Constant pool: namespace sets
    let ns_set_count = r.u30()?;
    for _ in 1..ns_set_count {
        let cnt = r.u30()?;
        for _ in 0..cnt {
            let _ = r.u30()?;
        }
    }

    // Constant pool: multinames -> (package, short_name)
    let mn_count = r.u30()?;
    let mut multinames: Vec<(String, String)> = Vec::with_capacity(mn_count.max(1));
    multinames.push((String::new(), String::new()));
    for _ in 1..mn_count {
        let kind = r.u8()?;
        let entry = match kind {
            // QName / QNameA
            0x07 | 0x0D => {
                let ns = r.u30()?;
                let nm = r.u30()?;
                (namespaces.get(ns).cloned().unwrap_or_default(), strings.get(nm).cloned().unwrap_or_default())
            }
            // RTQName / RTQNameA
            0x0F | 0x10 => {
                let nm = r.u30()?;
                (String::new(), strings.get(nm).cloned().unwrap_or_default())
            }
            // RTQNameL / RTQNameLA
            0x11 | 0x12 => (String::new(), String::new()),
            // Multiname / MultinameA
            0x09 | 0x0E => {
                let nm = r.u30()?;
                let _ns_set = r.u30()?;
                (String::new(), strings.get(nm).cloned().unwrap_or_default())
            }
            // MultinameL / MultinameLA
            0x1B | 0x1C => {
                let _ns_set = r.u30()?;
                (String::new(), String::new())
            }
            // TypeName (e.g. Vector.<T>)
            0x1D => {
                let q = r.u30()?;
                let cnt = r.u30()?;
                for _ in 0..cnt {
                    let _ = r.u30()?;
                }
                multinames.get(q).cloned().unwrap_or_default()
            }
            other => bail!("unknown ABC multiname kind {other:#x}"),
        };
        multinames.push(entry);
    }

    // method_info
    let method_count = r.u30()?;
    for _ in 0..method_count {
        let param_count = r.u30()?;
        let _return_type = r.u30()?;
        for _ in 0..param_count {
            let _ = r.u30()?;
        }
        let _name = r.u30()?;
        let flags = r.u8()?;
        if flags & 0x08 != 0 {
            // HAS_OPTIONAL
            let opt_count = r.u30()?;
            for _ in 0..opt_count {
                let _val = r.u30()?;
                let _kind = r.u8()?;
            }
        }
        if flags & 0x80 != 0 {
            // HAS_PARAM_NAMES
            for _ in 0..param_count {
                let _ = r.u30()?;
            }
        }
    }

    // metadata_info
    let meta_count = r.u30()?;
    for _ in 0..meta_count {
        let _name = r.u30()?;
        let item_count = r.u30()?;
        for _ in 0..item_count {
            let _k = r.u30()?;
            let _v = r.u30()?;
        }
    }

    // instance_info (one per class)
    let class_count = r.u30()?;
    let mut classes = Vec::with_capacity(class_count);
    for _ in 0..class_count {
        let name_idx = r.u30()?;
        let super_idx = r.u30()?;
        let flags = r.u8()?;
        if flags & 0x08 != 0 {
            // CONSTANT_ClassProtectedNs
            let _protected_ns = r.u30()?;
        }
        let iface_count = r.u30()?;
        let mut interfaces = Vec::with_capacity(iface_count);
        for _ in 0..iface_count {
            let idx = r.u30()?;
            if let Some((ipkg, iname)) = multinames.get(idx) {
                let full = qualify(ipkg, iname);
                if !full.is_empty() {
                    interfaces.push(full);
                }
            }
        }
        let _iinit = r.u30()?;
        let trait_count = r.u30()?;
        for _ in 0..trait_count {
            let _tname = r.u30()?;
            let tkind_byte = r.u8()?;
            let tkind = tkind_byte & 0x0F;
            match tkind {
                // Slot / Const
                0 | 6 => {
                    let _slot_id = r.u30()?;
                    let _type_name = r.u30()?;
                    let vindex = r.u30()?;
                    if vindex != 0 {
                        let _vkind = r.u8()?;
                    }
                }
                // Method / Getter / Setter / Class / Function
                1..=5 => {
                    let _disp_or_slot = r.u30()?;
                    let _idx = r.u30()?;
                }
                other => bail!("unknown ABC trait kind {other}"),
            }
            if tkind_byte & 0x40 != 0 {
                // ATTR_Metadata
                let mc = r.u30()?;
                for _ in 0..mc {
                    let _ = r.u30()?;
                }
            }
        }
        let (pkg, short_name) = multinames.get(name_idx).cloned().unwrap_or_default();
        let name = qualify(&pkg, &short_name);
        let super_class = (super_idx != 0)
            .then(|| multinames.get(super_idx).map(|(sp, sn)| qualify(sp, sn)))
            .flatten()
            .filter(|s| !s.is_empty());
        classes.push(AbcClass {
            name,
            package: pkg,
            short_name,
            super_class,
            is_interface: flags & 0x04 != 0,
            interfaces,
        });
    }
    Ok(classes)
}

fn parse_symbol_table(tag: &[u8]) -> Result<Vec<Symbol>> {
    if tag.len() < 2 {
        bail!("truncated symbol table tag");
    }
    let count = u16::from_le_bytes([tag[0], tag[1]]) as usize;
    let mut p = 2;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if p + 2 > tag.len() {
            bail!("truncated symbol table entry");
        }
        let id = u16::from_le_bytes([tag[p], tag[p + 1]]);
        p += 2;
        let nul = tag[p..].iter().position(|&b| b == 0).ok_or_else(|| anyhow!("unterminated symbol name"))?;
        let name = String::from_utf8_lossy(&tag[p..p + nul]).into_owned();
        p += nul + 1;
        out.push(Symbol { id, name });
    }
    Ok(out)
}

/// Inspect a Scaleform `.gfx` / Flash `.swf` movie, extracting its header,
/// ActionScript 3 classes and packages (`DoABC`), `SymbolClass` entries, and
/// `ExportAssets` entries.
pub fn parse(movie: &[u8]) -> Result<MovieInfo> {
    if movie.len() < 8 {
        bail!("not a GFX/SWF movie");
    }
    let magic = std::str::from_utf8(&movie[..3]).unwrap_or("").to_string();
    let version = movie[3];
    let body: Vec<u8> = match &movie[..3] {
        b"GFX" | b"FWS" => movie[8..].to_vec(),
        b"CFX" | b"CWS" => {
            let mut v = Vec::new();
            flate2::read::ZlibDecoder::new(&movie[8..]).read_to_end(&mut v)?;
            v
        }
        _ => bail!("not a GFX/SWF movie"),
    };
    let mut br = BitReader::new(&body);
    let nbits = br.read_ub(5)? as usize;
    let xmin = br.read_sb(nbits)?;
    let xmax = br.read_sb(nbits)?;
    let ymin = br.read_sb(nbits)?;
    let ymax = br.read_sb(nbits)?;
    let mut p = br.byte_len();
    if p + 4 > body.len() {
        bail!("truncated SWF header");
    }
    let frame_rate = f32::from(u16::from_le_bytes([body[p], body[p + 1]])) / 256.0;
    let frame_count = u16::from_le_bytes([body[p + 2], body[p + 3]]);
    p += 4;

    let mut classes = Vec::new();
    let mut symbols = Vec::new();
    let mut exports = Vec::new();
    let mut tag_count = 0usize;

    while p + 2 <= body.len() {
        let header = u16::from_le_bytes([body[p], body[p + 1]]);
        p += 2;
        let code = header >> 6;
        let mut len = (header & 0x3F) as usize;
        if len == 0x3F {
            let b = body.get(p..p + 4).ok_or_else(|| anyhow!("truncated long SWF tag header"))?;
            len = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            p += 4;
        }
        let end = p.checked_add(len).ok_or_else(|| anyhow!("SWF tag length overflow"))?;
        let tag = body.get(p..end).ok_or_else(|| anyhow!("truncated SWF tag {code}"))?;
        p = end;
        if code == TAG_END {
            break;
        }
        tag_count += 1;
        match code {
            TAG_SYMBOL_CLASS => symbols.extend(parse_symbol_table(tag)?),
            TAG_EXPORT_ASSETS => exports.extend(parse_symbol_table(tag)?),
            TAG_DO_ABC => {
                if tag.len() < 5 {
                    bail!("truncated DoABC tag");
                }
                let nul = tag[4..].iter().position(|&b| b == 0).ok_or_else(|| anyhow!("unterminated DoABC name"))?;
                let abc = &tag[4 + nul + 1..];
                classes.extend(parse_abc_classes(abc)?);
            }
            TAG_DO_ABC_RAW => {
                classes.extend(parse_abc_classes(tag)?);
            }
            _ => {}
        }
    }

    let root_class = symbols.iter().find(|s| s.id == 0).map(|s| s.name.clone());
    let packages: Vec<String> = classes
        .iter()
        .filter(|c| !c.package.is_empty())
        .map(|c| c.package.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    Ok(MovieInfo {
        magic,
        version,
        width: (xmax - xmin) as f32 / 20.0,
        height: (ymax - ymin) as f32 / 20.0,
        frame_rate,
        frame_count,
        root_class,
        packages,
        classes,
        symbols,
        exports,
        tag_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn push_u30(out: &mut Vec<u8>, mut v: usize) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn push_tag(out: &mut Vec<u8>, code: u16, data: &[u8]) {
        if data.len() < 0x3F {
            out.extend_from_slice(&((code << 6) | data.len() as u16).to_le_bytes());
        } else {
            out.extend_from_slice(&((code << 6) | 0x3F).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        }
        out.extend_from_slice(data);
    }

    fn synthetic_abc() -> Vec<u8> {
        let mut b = Vec::new();
        // minor=16, major=46
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(&46u16.to_le_bytes());
        // empty int, uint, double pools (count 0)
        b.extend_from_slice(&[0, 0, 0]);
        // strings: 1="ui.hud", 2="Main", 3="flash.display", 4="MovieClip", 5="IWidget", 6="Helper"
        let strs = ["ui.hud", "Main", "flash.display", "MovieClip", "IWidget", "Helper"];
        push_u30(&mut b, strs.len() + 1);
        for s in strs {
            push_u30(&mut b, s.len());
            b.extend_from_slice(s.as_bytes());
        }
        // namespaces: 1=("ui.hud"), 2=("flash.display"), 3=("")
        push_u30(&mut b, 4);
        for ni in [1usize, 3, 0] {
            b.push(0x16); // PackageNamespace
            push_u30(&mut b, ni);
        }
        // empty ns_sets
        b.push(0);
        // multinames:
        // 1: ui.hud.Main (ns 1, str 2)
        // 2: flash.display.MovieClip (ns 2, str 4)
        // 3: ui.hud.IWidget (ns 1, str 5)
        // 4: Helper (ns 3, str 6)
        push_u30(&mut b, 5);
        for (ns, nm) in [(1, 2), (2, 4), (1, 5), (3, 6)] {
            b.push(0x07); // QName
            push_u30(&mut b, ns);
            push_u30(&mut b, nm);
        }
        // method_info: 0, metadata_info: 0
        b.extend_from_slice(&[0, 0]);
        // instance_info: 3 classes (Main implements IWidget, interface IWidget, top-level Helper)
        push_u30(&mut b, 3);
        // 1) ui.hud.Main extends flash.display.MovieClip implements ui.hud.IWidget, 1 slot trait
        push_u30(&mut b, 1); // name
        push_u30(&mut b, 2); // super
        b.push(0x00); // flags
        push_u30(&mut b, 1); // 1 interface
        push_u30(&mut b, 3); // IWidget
        push_u30(&mut b, 0); // iinit
        push_u30(&mut b, 1); // 1 trait (Slot with no default)
        push_u30(&mut b, 4); // trait name
        b.push(0x00); // Slot
        push_u30(&mut b, 1); // slot_id
        push_u30(&mut b, 0); // type
        push_u30(&mut b, 0); // vindex=0
        // 2) ui.hud.IWidget (interface)
        push_u30(&mut b, 3); // name
        push_u30(&mut b, 0); // super
        b.push(0x04); // CONSTANT_ClassInterface
        push_u30(&mut b, 0); // interfaces
        push_u30(&mut b, 0); // iinit
        push_u30(&mut b, 0); // traits
        // 3) top-level Helper
        push_u30(&mut b, 4); // name
        push_u30(&mut b, 0); // super
        b.push(0x00);
        push_u30(&mut b, 0);
        push_u30(&mut b, 0);
        push_u30(&mut b, 0);
        b
    }

    fn synthetic_movie(compressed: bool) -> Vec<u8> {
        let mut body = Vec::new();
        // RECT: nbits=16 (signed SB[16] holds 25600 twips = 1280px, 14400 twips = 720px)
        let mut bits = Vec::new();
        let mut push_bits = |val: u32, n: usize| {
            for i in (0..n).rev() {
                bits.push(((val >> i) & 1) as u8);
            }
        };
        push_bits(16, 5);
        push_bits(0, 16);
        push_bits(25600, 16);
        push_bits(0, 16);
        push_bits(14400, 16);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        for chunk in bits.chunks(8) {
            body.push(chunk.iter().fold(0u8, |a, &x| (a << 1) | x));
        }
        // frame_rate = 30.0 (30 << 8), frame_count = 2
        body.extend_from_slice(&(30u16 << 8).to_le_bytes());
        body.extend_from_slice(&2u16.to_le_bytes());

        // DoABC (tag 82)
        let mut abc_tag = Vec::new();
        abc_tag.extend_from_slice(&1u32.to_le_bytes());
        abc_tag.extend_from_slice(b"frame1\0");
        abc_tag.extend_from_slice(&synthetic_abc());
        push_tag(&mut body, TAG_DO_ABC, &abc_tag);

        // SymbolClass (tag 76): id 0 -> ui.hud.Main, id 7 -> ui.hud.Icon
        let mut sym = Vec::new();
        sym.extend_from_slice(&2u16.to_le_bytes());
        sym.extend_from_slice(&0u16.to_le_bytes());
        sym.extend_from_slice(b"ui.hud.Main\0");
        sym.extend_from_slice(&7u16.to_le_bytes());
        sym.extend_from_slice(b"ui.hud.Icon\0");
        push_tag(&mut body, TAG_SYMBOL_CLASS, &sym);

        // ExportAssets (tag 56): id 9 -> hud_bg
        let mut exp = Vec::new();
        exp.extend_from_slice(&1u16.to_le_bytes());
        exp.extend_from_slice(&9u16.to_le_bytes());
        exp.extend_from_slice(b"hud_bg\0");
        push_tag(&mut body, TAG_EXPORT_ASSETS, &exp);

        // End (tag 0)
        push_tag(&mut body, TAG_END, &[]);

        let total = (8 + body.len()) as u32;
        let mut out = Vec::new();
        if compressed {
            out.extend_from_slice(b"CFX");
            out.push(42);
            out.extend_from_slice(&total.to_le_bytes());
            let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
            z.write_all(&body).unwrap();
            out.extend_from_slice(&z.finish().unwrap());
        } else {
            out.extend_from_slice(b"GFX");
            out.push(42);
            out.extend_from_slice(&total.to_le_bytes());
            out.extend_from_slice(&body);
        }
        out
    }

    #[test]
    fn parses_gfx_and_cfx_classes_packages_and_symbols() {
        for compressed in [false, true] {
            let info = parse(&synthetic_movie(compressed)).unwrap();
            assert_eq!(info.magic, if compressed { "CFX" } else { "GFX" });
            assert_eq!(info.version, 42);
            assert_eq!((info.width, info.height, info.frame_rate, info.frame_count), (1280.0, 720.0, 30.0, 2));
            assert_eq!(info.root_class.as_deref(), Some("ui.hud.Main"));
            assert_eq!(info.packages, vec!["ui.hud".to_string()]);
            assert_eq!(info.classes.len(), 3);
            assert_eq!(info.classes[0], AbcClass {
                name: "ui.hud.Main".into(),
                package: "ui.hud".into(),
                short_name: "Main".into(),
                super_class: Some("flash.display.MovieClip".into()),
                is_interface: false,
                interfaces: vec!["ui.hud.IWidget".into()],
            });
            assert!(info.classes[1].is_interface);
            assert_eq!(info.classes[2].package, "");
            assert_eq!(info.classes[2].name, "Helper");
            assert_eq!(info.symbols, vec![Symbol { id: 0, name: "ui.hud.Main".into() }, Symbol { id: 7, name: "ui.hud.Icon".into() }]);
            assert_eq!(info.exports, vec![Symbol { id: 9, name: "hud_bg".into() }]);
            assert_eq!(info.tag_count, 3);
        }
        assert!(parse(b"NOTAGFX12345").is_err());
    }
}
