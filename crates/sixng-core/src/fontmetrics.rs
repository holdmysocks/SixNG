//! RAGE BMFont / SDF bitmap font metric tables (`0x8731ec16`) in `data.rpf`
//! (`sixng font-metrics`).
//!
//! Stored in both PSO (`PSIN`/`LSCH`) and `0DRPz` (`0x7a`) metadata forms.
//!
//! ## Binary layout
//! - Root struct `0x8731ec16` (`48 B`):
//!   - `+0x00` (`0x4fdc5878`, `u32`): `line_height` (pixels, e.g. `128`)
//!   - `+0x04` (`0x0ca84b94`, `u32`): `baseline` (pixels, e.g. `97..102`)
//!   - `+0x08` (`0x64610114`, `u32`): `atlas_width` (pixels, e.g. `1024`)
//!   - `+0x0c` (`0x81c53be8`, `u32`): `atlas_height` (pixels, e.g. `1024`)
//!   - `+0x10` (`0x2315b01c`, `t=0x5c` or `t=0x52` array): `glyphs` of `0xd7e9c53b`
//!   - `+0x20` (`0x571dd624`, `t=0x5c` or `t=0x52` array): `kernings` of `0xac393bcc`
//! - Glyph entry `0xd7e9c53b` (`32 B`):
//!   - `+0x00` (`0xe30a73b2`, `u32`): Unicode `codepoint`
//!   - `+0x04` (`0x4aa61533`, `f32`): atlas `x` (pixels)
//!   - `+0x08` (`0x38cf7186`, `f32`): atlas `y` (pixels)
//!   - `+0x0c` (`0x7bbecfe4`, `f32`): glyph `width` (pixels)
//!   - `+0x10` (`0xf187b0d3`, `f32`): glyph `height` (pixels)
//!   - `+0x14` (`0x8b7a3589`, `f32`): `x_offset` (left bearing, pixels)
//!   - `+0x18` (`0x217964e7`, `f32`): `y_offset` (top bearing, pixels)
//!   - `+0x1c` (`0x36303cca`, `f32`): `x_advance` (cursor advance, pixels)
//! - Kerning pair `0xac393bcc` (`12 B`):
//!   - `+0x00` (`0xa3b7a4fe`, `u32`): `first` Unicode codepoint
//!   - `+0x04` (`0xde1dab1e`, `u32`): `second` Unicode codepoint
//!   - `+0x08` (`0x028675d8`, `f32`): `amount` (horizontal kerning delta, pixels)

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::Meta;
use crate::pso;
use crate::resource::Resource;
use crate::scan;
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::fmt::Write as _;
use std::path::Path;

pub const FONT_METRICS_ROOT: u32 = 0x8731_ec16;
pub const GLYPH_METRIC_STRUCT: u32 = 0xd7e9_c53b;
pub const KERNING_PAIR_STRUCT: u32 = 0xac39_3bcc;

pub mod hashes {
    pub const LINE_HEIGHT: u32 = 0x4fdc_5878;
    pub const BASELINE: u32 = 0x0ca8_4b94;
    pub const ATLAS_WIDTH: u32 = 0x6461_0114;
    pub const ATLAS_HEIGHT: u32 = 0x81c5_3be8;
    pub const GLYPHS: u32 = 0x2315_b01c;
    pub const KERNINGS: u32 = 0x571d_d624;
}

fn ru16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn rf32(b: &[u8], o: usize) -> f32 {
    b.get(o..o + 4).map(|s| f32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0)
}

/// One Unicode glyph metric entry (`0xd7e9c53b`, `32 B`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GlyphMetric {
    pub codepoint: u32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub x_advance: f32,
}

/// One kerning pair (`0xac393bcc`, `12 B`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KerningPair {
    pub first: u32,
    pub second: u32,
    pub amount: f32,
}

/// Decoded RAGE BMFont / SDF bitmap font metric table (`0x8731ec16`).
#[derive(Debug, Clone, Serialize)]
pub struct FontMetrics {
    pub archive: String,
    pub entry_id: String,
    pub offset: String,
    /// `"pso"` or `"0x7a"`.
    pub container: &'static str,
    pub line_height: u32,
    pub baseline: u32,
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub glyph_count: usize,
    pub kerning_count: usize,
    pub codepoint_min: u32,
    pub codepoint_max: u32,
    pub glyphs: Vec<GlyphMetric>,
    pub kernings: Vec<KerningPair>,
}

/// Read an array member (`t=0x5c` count-first or `t=0x52` ptr-first) from `Meta`.
fn read_array_header(m: &Meta, struct_hash: u32, member_hash: u32, obj_off: usize, def_off: usize) -> Option<(usize, usize)> {
    let mem = m.structs.get(&struct_hash).and_then(|sd| sd.members.iter().find(|mm| mm.hash == member_hash));
    let off = obj_off + mem.map(|mm| mm.off as usize).unwrap_or(def_off);
    let ty = mem.map(|mm| mm.ty).unwrap_or(0x5c);
    let (count, ptr) = if ty == 0x52 {
        if off + 10 > m.r.sys.len() {
            return None;
        }
        (ru16(&m.r.sys, off + 8) as usize, ru64(&m.r.sys, off))
    } else {
        if off + 16 > m.r.sys.len() {
            return None;
        }
        (ru32(&m.r.sys, off) as usize, ru64(&m.r.sys, off + 8))
    };
    if count == 0 {
        return Some((0, 0));
    }
    let (_, base) = m.ptr(ptr)?;
    Some((count, base))
}

/// Parse a `0x8731ec16` font metrics table from a `Meta` view (PSO or `0x7a`).
pub fn parse_meta(archive: &str, entry_id: &str, offset: u64, container: &'static str, m: &Meta) -> Result<FontMetrics> {
    let Some(&(_, _, root_off)) = m.blocks.iter().find(|&&(h, _, o)| h == FONT_METRICS_ROOT && o != usize::MAX) else {
        bail!("missing 0x8731ec16 root block");
    };
    let r = m.r;
    if root_off + 16 > r.sys.len() {
        bail!("truncated 0x8731ec16 header");
    }
    let moff = |h: u32, def: usize| {
        m.structs
            .get(&FONT_METRICS_ROOT)
            .and_then(|sd| sd.members.iter().find(|mm| mm.hash == h))
            .map(|mm| mm.off as usize)
            .unwrap_or(def)
    };
    let line_height = ru32(&r.sys, root_off + moff(hashes::LINE_HEIGHT, 0x00));
    let baseline = ru32(&r.sys, root_off + moff(hashes::BASELINE, 0x04));
    let atlas_width = ru32(&r.sys, root_off + moff(hashes::ATLAS_WIDTH, 0x08));
    let atlas_height = ru32(&r.sys, root_off + moff(hashes::ATLAS_HEIGHT, 0x0c));

    let glyph_sz = m.structs.get(&GLYPH_METRIC_STRUCT).map(|s| s.size as usize).unwrap_or(32).max(32);
    let kern_sz = m.structs.get(&KERNING_PAIR_STRUCT).map(|s| s.size as usize).unwrap_or(12).max(12);

    let mut glyphs = Vec::new();
    if let Some((gc, gbase)) = read_array_header(m, FONT_METRICS_ROOT, hashes::GLYPHS, root_off, 0x10) {
        if gc > 200_000 {
            bail!("implausible glyph count {gc}");
        }
        glyphs.reserve(gc);
        for i in 0..gc {
            let go = gbase + i * glyph_sz;
            if go + 32 > r.sys.len() {
                break;
            }
            glyphs.push(GlyphMetric {
                codepoint: ru32(&r.sys, go),
                x: rf32(&r.sys, go + 4),
                y: rf32(&r.sys, go + 8),
                width: rf32(&r.sys, go + 12),
                height: rf32(&r.sys, go + 16),
                x_offset: rf32(&r.sys, go + 20),
                y_offset: rf32(&r.sys, go + 24),
                x_advance: rf32(&r.sys, go + 28),
            });
        }
    }

    let mut kernings = Vec::new();
    if let Some((kc, kbase)) = read_array_header(m, FONT_METRICS_ROOT, hashes::KERNINGS, root_off, 0x20) {
        if kc > 500_000 {
            bail!("implausible kerning count {kc}");
        }
        kernings.reserve(kc);
        for i in 0..kc {
            let ko = kbase + i * kern_sz;
            if ko + 12 > r.sys.len() {
                break;
            }
            kernings.push(KerningPair {
                first: ru32(&r.sys, ko),
                second: ru32(&r.sys, ko + 4),
                amount: rf32(&r.sys, ko + 8),
            });
        }
    }

    let (codepoint_min, codepoint_max) = if glyphs.is_empty() {
        (0, 0)
    } else {
        (
            glyphs.iter().map(|g| g.codepoint).min().unwrap_or(0),
            glyphs.iter().map(|g| g.codepoint).max().unwrap_or(0),
        )
    };

    Ok(FontMetrics {
        archive: archive.to_string(),
        entry_id: entry_id.to_string(),
        offset: format!("{offset:x}"),
        container,
        line_height,
        baseline,
        atlas_width,
        atlas_height,
        glyph_count: glyphs.len(),
        kerning_count: kernings.len(),
        codepoint_min,
        codepoint_max,
        glyphs,
        kernings,
    })
}

/// Format a decoded [`FontMetrics`] table as a standard AngelCode BMFont `.fnt`
/// text descriptor.
pub fn to_bmfont_fnt(f: &FontMetrics) -> String {
    let mut s = String::with_capacity(256 + f.glyphs.len() * 88 + f.kernings.len() * 44);
    let _ = writeln!(s, "info face=\"font_{}\" size={} bold=0 italic=0 charset=\"\" unicode=1 stretchH=100 smooth=1 aa=1 padding=0,0,0,0 spacing=0,0", f.offset, f.line_height);
    let _ = writeln!(s, "common lineHeight={} base={} scaleW={} scaleH={} pages=1 packed=0", f.line_height, f.baseline, f.atlas_width, f.atlas_height);
    let _ = writeln!(s, "page id=0 file=\"font_{}.png\"", f.offset);
    let _ = writeln!(s, "chars count={}", f.glyphs.len());
    for g in &f.glyphs {
        let _ = writeln!(
            s,
            "char id={} x={:.3} y={:.3} width={:.3} height={:.3} xoffset={:.3} yoffset={:.3} xadvance={:.3} page=0 chnl=15",
            g.codepoint, g.x, g.y, g.width, g.height, g.x_offset, g.y_offset, g.x_advance
        );
    }
    if !f.kernings.is_empty() {
        let _ = writeln!(s, "kernings count={}", f.kernings.len());
        for k in &f.kernings {
            let _ = writeln!(s, "kerning first={} second={} amount={:.3}", k.first, k.second, k.amount);
        }
    }
    s
}

/// Aggregate summary across all `0x8731ec16` font metric files in an archive.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FontMetricsSummary {
    pub archive: String,
    pub total_fonts: usize,
    pub pso_fonts: usize,
    pub meta7a_fonts: usize,
    pub total_glyphs: usize,
    pub total_kernings: usize,
    pub failures: usize,
}

/// Extract all `0x8731ec16` bitmap/SDF font metric files (both PSO and `0x7a`)
/// from an indexed archive (`data.rpf`).
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<(FontMetricsSummary, Vec<FontMetrics>)> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;

    let todo: Vec<&scan::Entry> = ix
        .entries
        .iter()
        .filter(|e| !e.streams.is_empty() && (e.kind == Kind::Pso || (e.kind == Kind::Resource && e.sub == "7a")))
        .collect();

    enum Hit {
        Ok(FontMetrics),
        Fail,
    }

    let hits: Vec<Hit> = todo
        .par_iter()
        .filter_map(|e| {
            if e.kind == Kind::Pso {
                let raw = scan::read_entry(&archive.path, e).ok()?;
                let p = pso::parse(&raw)?;
                let m = p.meta();
                if !m.blocks.iter().any(|&(h, _, o)| h == FONT_METRICS_ROOT && o != usize::MAX) {
                    return None;
                }
                match parse_meta(&archive.id, &e.id, e.off, "pso", &m) {
                    Ok(f) => Some(Hit::Ok(f)),
                    Err(_) => Some(Hit::Fail),
                }
            } else {
                let r = Resource::load_meta(&archive.path, e).ok()?;
                let m = Meta::parse(&r)?;
                if !m.blocks.iter().any(|&(h, _, o)| h == FONT_METRICS_ROOT && o != usize::MAX) {
                    return None;
                }
                match parse_meta(&archive.id, &e.id, e.off, "0x7a", &m) {
                    Ok(f) => Some(Hit::Ok(f)),
                    Err(_) => Some(Hit::Fail),
                }
            }
        })
        .collect();

    let mut summary = FontMetricsSummary { archive: archive.id.clone(), ..Default::default() };
    let mut fonts = Vec::new();
    for h in hits {
        match h {
            Hit::Ok(f) => {
                summary.total_fonts += 1;
                if f.container == "pso" {
                    summary.pso_fonts += 1;
                } else {
                    summary.meta7a_fonts += 1;
                }
                summary.total_glyphs += f.glyph_count;
                summary.total_kernings += f.kerning_count;
                fonts.push(f);
            }
            Hit::Fail => summary.failures += 1,
        }
    }
    fonts.sort_by(|a, b| a.offset.cmp(&b.offset));
    Ok((summary, fonts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta7a::{Member, StructDef};
    use std::collections::HashMap;

    #[test]
    fn parses_synthetic_font_metrics_and_writes_fnt() -> Result<()> {
        let mut sys = vec![0u8; 48 + 64 + 16];
        // Root 0x8731ec16 at 0..48
        sys[0..4].copy_from_slice(&128u32.to_le_bytes());
        sys[4..8].copy_from_slice(&98u32.to_le_bytes());
        sys[8..12].copy_from_slice(&1024u32.to_le_bytes());
        sys[12..16].copy_from_slice(&1024u32.to_le_bytes());
        // glyphs t=0x5c at +0x10: count=2, cap=2, ptr -> block 2 off 0
        sys[16..20].copy_from_slice(&2u32.to_le_bytes());
        sys[20..24].copy_from_slice(&2u32.to_le_bytes());
        sys[24..32].copy_from_slice(&2u64.to_le_bytes());
        // kernings t=0x5c at +0x20: count=1, cap=1, ptr -> block 3 off 0
        sys[32..36].copy_from_slice(&1u32.to_le_bytes());
        sys[36..40].copy_from_slice(&1u32.to_le_bytes());
        sys[40..48].copy_from_slice(&3u64.to_le_bytes());

        // Block 2 (glyphs at 48..112): 'A' (65) and 'V' (86)
        let write_glyph = |buf: &mut [u8], o: usize, cp: u32, x: f32, y: f32, w: f32, h: f32, xo: f32, yo: f32, xa: f32| {
            buf[o..o + 4].copy_from_slice(&cp.to_le_bytes());
            buf[o + 4..o + 8].copy_from_slice(&x.to_le_bytes());
            buf[o + 8..o + 12].copy_from_slice(&y.to_le_bytes());
            buf[o + 12..o + 16].copy_from_slice(&w.to_le_bytes());
            buf[o + 16..o + 20].copy_from_slice(&h.to_le_bytes());
            buf[o + 20..o + 24].copy_from_slice(&xo.to_le_bytes());
            buf[o + 24..o + 28].copy_from_slice(&yo.to_le_bytes());
            buf[o + 28..o + 32].copy_from_slice(&xa.to_le_bytes());
        };
        write_glyph(&mut sys, 48, 65, 10.0, 20.0, 42.5, 128.0, 2.0, 0.0, 46.5);
        write_glyph(&mut sys, 80, 86, 60.0, 20.0, 40.0, 128.0, 1.5, 0.0, 44.0);

        // Block 3 (kerning at 112..124): ('A', 'V') = -3.5
        sys[112..116].copy_from_slice(&65u32.to_le_bytes());
        sys[116..120].copy_from_slice(&86u32.to_le_bytes());
        sys[120..124].copy_from_slice(&(-3.5f32).to_le_bytes());

        let mut structs = HashMap::new();
        structs.insert(
            FONT_METRICS_ROOT,
            StructDef {
                hash: FONT_METRICS_ROOT,
                size: 48,
                members: vec![
                    Member { hash: hashes::LINE_HEIGHT, off: 0, ty: 0x14, sub: 0, reference: 0, extra: 0 },
                    Member { hash: hashes::BASELINE, off: 4, ty: 0x14, sub: 0, reference: 0, extra: 0 },
                    Member { hash: hashes::ATLAS_WIDTH, off: 8, ty: 0x14, sub: 0, reference: 0, extra: 0 },
                    Member { hash: hashes::ATLAS_HEIGHT, off: 12, ty: 0x14, sub: 0, reference: 0, extra: 0 },
                    Member { hash: hashes::GLYPHS, off: 16, ty: 0x5c, sub: 0, reference: 0, extra: 0 },
                    Member { hash: hashes::KERNINGS, off: 32, ty: 0x5c, sub: 0, reference: 0, extra: 0 },
                ],
            },
        );
        structs.insert(GLYPH_METRIC_STRUCT, StructDef { hash: GLYPH_METRIC_STRUCT, size: 32, members: vec![] });
        structs.insert(KERNING_PAIR_STRUCT, StructDef { hash: KERNING_PAIR_STRUCT, size: 12, members: vec![] });

        let res = Resource { sys, gfx: Vec::new(), gfx_base: 0 };
        let meta = Meta {
            r: &res,
            structs,
            blocks: vec![(FONT_METRICS_ROOT, 48, 0), (GLYPH_METRIC_STRUCT, 64, 48), (KERNING_PAIR_STRUCT, 12, 112)],
            pso: true,
        };

        let fm = parse_meta("data.rpf", "f0", 0x1000, "pso", &meta)?;
        assert_eq!((fm.line_height, fm.baseline, fm.atlas_width, fm.atlas_height), (128, 98, 1024, 1024));
        assert_eq!(fm.glyph_count, 2);
        assert_eq!(fm.kerning_count, 1);
        assert_eq!((fm.codepoint_min, fm.codepoint_max), (65, 86));
        assert!((fm.kernings[0].amount - (-3.5)).abs() < 1e-6);

        let fnt = to_bmfont_fnt(&fm);
        assert!(fnt.contains("common lineHeight=128 base=98 scaleW=1024 scaleH=1024"));
        assert!(fnt.contains("char id=65 x=10.000 y=20.000"));
        assert!(fnt.contains("kerning first=65 second=86 amount=-3.500"));
        Ok(())
    }
}
