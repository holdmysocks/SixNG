//! grcTexture parsing, Xbox Series (RDNA2) deswizzling and PNG / DDS export.
//!
//! Texture struct (0x70 bytes, found in TXD dictionaries and drawables):
//! ```text
//! +0x08 u32  size field (bytes / 16 for most textures)
//! +0x0C u16  bytes per element hint (0x08 = BC1/BC4, 0x10 = BC2/3/5/6/7)
//! +0x0E u16  8
//! +0x10 u32  flags (0x980)
//! +0x18 ptr  pixel data (graphics page)
//! +0x30 ptr  name block (C string at +8)
//! +0x38 u16  width, +0x3A u16 height, +0x3C u16 depth/array size
//! +0x3E u8   dimension: 1 = 2D (or array), 2 = cube, 3 = 3D (volume)
//! +0x3F u8   DXGI_FORMAT
//! +0x42 u8   mip count
//! ```
//! Pixel layout: Gfx10 `SW_4KB_S` (mips stored smallest-first with a 4 KiB
//! packed mip tail when `mips > 1`, and each non-tail mip padded to whole 4 KiB
//! tiles: `16x16` blocks for 16-byte BC formats, `32x16` blocks for 8-byte BC
//! formats). One-row tint palettes (`height == 1`) are stored linear.
use crate::resource::Resource;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TexInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Header dimension byte: 1 = 2D or 2D array, 2 = cube, 3 = volume
    /// (0 when unknown).
    #[serde(default)]
    pub dimension: u8,
    pub mips: u32,
    pub dxgi_format: u32,
    pub format: String,
    /// Offset of the texture struct in the system page.
    pub struct_off: u64,
    /// Offset of the pixel data in the graphics pages.
    pub data_off: u64,
    pub size_field: u32,
    /// "verified", "probable" or "unverified" for the deswizzle of this format.
    pub swizzle: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fmt {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc6u,
    Bc6s,
    Bc7,
    Rgba8,
    Bgra8,
    R8,
    /// A8_UNORM: white RGB for previewing the stored alpha mask.
    A8,
    Rg8,
    /// R16_FLOAT, shown as grey clamped to 0..1.
    R16f,
    /// R16_UNORM (water and sea-level height maps), shown as grey, high byte.
    R16,
    /// R16G16B16A16_UNORM.
    Rgba16,
    /// R16G16B16A16_FLOAT, clamped to 0..1.
    Rgba16f,
    /// R32_FLOAT, shown as grey clamped to 0..1.
    R32f,
    /// R16G16_FLOAT: red and green clamped to 0..1, blue 0.
    Rg16f,
    /// R10G10B10A2_UNORM: the top 8 of each 10-bit channel; 2-bit alpha.
    Rgb10a2,
    Unknown,
}

impl Fmt {
    /// Formats that store floats (see `to_floats`).
    pub fn is_float(self) -> bool {
        matches!(self, Fmt::R16f | Fmt::Rg16f | Fmt::Rgba16f | Fmt::R32f)
    }

    pub fn from_dxgi(f: u32) -> Fmt {
        match f {
            70..=72 => Fmt::Bc1,
            73..=75 => Fmt::Bc2,
            76..=78 => Fmt::Bc3,
            79..=81 => Fmt::Bc4,
            82..=84 => Fmt::Bc5,
            94 | 95 => Fmt::Bc6u,
            96 => Fmt::Bc6s,
            97..=99 => Fmt::Bc7,
            27..=29 | 30 | 31 | 32 => Fmt::Rgba8,
            87 | 88 | 90 | 91 => Fmt::Bgra8,
            60 | 61 | 62 | 63 | 64 => Fmt::R8,
            65 => Fmt::A8,
            48..=52 => Fmt::Rg8,
            54 => Fmt::R16f,
            53 | 56 | 57 => Fmt::R16,
            11 => Fmt::Rgba16,
            10 => Fmt::Rgba16f,
            39..=41 => Fmt::R32f,
            33 | 34 => Fmt::Rg16f,
            23..=25 => Fmt::Rgb10a2,
            _ => Fmt::Unknown,
        }
    }
    pub fn block_dim(&self) -> u32 {
        match self {
            Fmt::Rgba8 | Fmt::Bgra8 | Fmt::R8 | Fmt::A8 | Fmt::Rg8 | Fmt::R16f | Fmt::R16 | Fmt::Rgba16 | Fmt::Rgba16f | Fmt::R32f | Fmt::Rg16f | Fmt::Rgb10a2 | Fmt::Unknown => 1,
            _ => 4,
        }
    }
    pub fn bytes_per_elem(&self) -> u32 {
        match self {
            Fmt::Bc1 | Fmt::Bc4 => 8,
            Fmt::Bc2 | Fmt::Bc3 | Fmt::Bc5 | Fmt::Bc6u | Fmt::Bc6s | Fmt::Bc7 => 16,
            Fmt::Rgba8 | Fmt::Bgra8 | Fmt::R32f | Fmt::Rg16f | Fmt::Rgb10a2 => 4,
            Fmt::Rg8 | Fmt::R16f | Fmt::R16 => 2,
            Fmt::Rgba16 | Fmt::Rgba16f => 8,
            Fmt::R8 | Fmt::A8 => 1,
            Fmt::Unknown => 0,
        }
    }
    pub fn swizzle_status(&self) -> &'static str {
        match self {
            Fmt::Bc1
            | Fmt::Bc2
            | Fmt::Bc3
            | Fmt::Bc4
            | Fmt::Bc5
            | Fmt::Bc6u
            | Fmt::Bc6s
            | Fmt::Bc7
            | Fmt::Rgba8
            | Fmt::Bgra8
            | Fmt::R8
            | Fmt::A8
            | Fmt::Rg8
            | Fmt::R16
            | Fmt::R16f
            | Fmt::Rgba16
            | Fmt::Rgba16f
            | Fmt::R32f => "verified",
            Fmt::Rg16f | Fmt::Rgb10a2 | Fmt::Unknown => "unverified",
        }
    }
}

pub fn dxgi_name(f: u32) -> String {
    match f {
        2 => "R32G32B32A32_FLOAT".into(),
        10 => "R16G16B16A16_FLOAT".into(),
        11 => "R16G16B16A16_UNORM".into(),
        24 => "R10G10B10A2_UNORM".into(),
        26 => "R11G11B10_FLOAT".into(),
        28 => "R8G8B8A8_UNORM".into(),
        29 => "R8G8B8A8_UNORM_SRGB".into(),
        34 => "R16G16_FLOAT".into(),
        41 => "R32_FLOAT".into(),
        49 => "R8G8_UNORM".into(),
        54 => "R16_FLOAT".into(),
        56 => "R16_UNORM".into(),
        61 => "R8_UNORM".into(),
        65 => "A8_UNORM".into(),
        71 => "BC1_UNORM".into(),
        72 => "BC1_UNORM_SRGB".into(),
        74 => "BC2_UNORM".into(),
        75 => "BC2_UNORM_SRGB".into(),
        77 => "BC3_UNORM".into(),
        78 => "BC3_UNORM_SRGB".into(),
        80 => "BC4_UNORM".into(),
        81 => "BC4_SNORM".into(),
        83 => "BC5_UNORM".into(),
        84 => "BC5_SNORM".into(),
        87 => "B8G8R8A8_UNORM".into(),
        91 => "B8G8R8A8_UNORM_SRGB".into(),
        95 => "BC6H_UF16".into(),
        96 => "BC6H_SF16".into(),
        98 => "BC7_UNORM".into(),
        99 => "BC7_UNORM_SRGB".into(),
        _ => format!("DXGI_{f}"),
    }
}

fn plausible(r: &Resource, p: usize) -> Option<TexInfo> {
    if p + 0x48 > r.sys.len() {
        return None;
    }
    if r.u16(p + 0x0E) != 8 {
        return None;
    }
    let data = r.u64(p + 0x18);
    if data >> 28 != 6 {
        return None;
    }
    let w = r.u16(p + 0x38) as u32;
    let h = r.u16(p + 0x3A) as u32;
    let depth = r.u16(p + 0x3C) as u32;
    let fmt = r.sys[p + 0x3F] as u32;
    let mips = r.sys[p + 0x42] as u32;
    if w == 0 || h == 0 || w > 16384 || h > 16384 || depth == 0 || depth > 256 || mips == 0 || mips > 15 || fmt == 0 || fmt > 132 {
        return None;
    }
    let name = r.sys_off(r.u64(p + 0x30)).and_then(|o| r.cstr(o + 8)).unwrap_or_default();
    Some(TexInfo {
        name,
        width: w,
        height: h,
        depth,
        dimension: r.sys[p + 0x3E],
        mips,
        dxgi_format: fmt,
        format: dxgi_name(fmt),
        struct_off: p as u64,
        data_off: data & 0x0FFF_FFFF,
        size_field: r.u32(p + 8),
        swizzle: Fmt::from_dxgi(fmt).swizzle_status().into(),
    })
}

/// Find all texture structs in a resource's system page.
pub fn find_textures(r: &Resource) -> Vec<TexInfo> {
    let mut v = Vec::new();
    let mut p = 0;
    while p + 0x48 <= r.sys.len() {
        if let Some(t) = plausible(r, p) {
            v.push(t);
            p += 0x70;
        } else {
            p += 8;
        }
    }
    v
}

/// Store key (hash64) of a texture embedded in a resource: the struct's
/// +0x30 pointer leads to a record whose +8 is the hash that shader texture
/// references use (the same key the ttpf stores use).
pub fn embedded_hash(r: &Resource, t: &TexInfo) -> Option<u64> {
    let o = r.sys_off(r.u64(t.struct_off as usize + 0x30))?;
    (o + 16 <= r.sys.len()).then(|| r.u64(o + 8)).filter(|&h| h != 0)
}

/// Row layout of a tint palette `width` texels wide: (entries per row, rows).
/// The width is a power of two `p` plus `k` extra texels; a row holds
/// `256 >> k` entries (at most `p`). Placements pick the row with their
/// tint value (`Entity::tint_row`).
///
/// This is the game's prop mesh shader rule (MS_VS_TransformD_c5fd36bb):
/// with `k = width & 7`, a row holds `256 >> k` entries, there are
/// `width >> (8 - k)` rows, and the shader reads entry
/// `min(tint, rows - 1) * (256 >> k) + round(255 * COLOR0.b)`. When that
/// gives no whole row (width 32, 7 palettes in use: 0 rows of 256), this
/// returns one row of the whole width instead.
pub fn tint_layout(width: u32) -> (u32, u32) {
    if width == 0 {
        return (0, 0);
    }
    let k = width & 7;
    match (256u32 >> k, width >> (8 - k)) {
        (_, 0) => (width, 1),
        l => l,
    }
}

/// RGBA8 pixels of mip 0 of an embedded texture. One-row textures (the
/// per-model tint palettes) are stored linear.
pub fn embedded_rgba(r: &Resource, t: &TexInfo) -> Result<Vec<u8>> {
    let (fmt, lin) = mip0_linear(r, t, t.height == 1)?;
    to_rgba(fmt, &lin, t.width, t.height)
}

/// Dictionary name of a TXD (string following the page map), if present.
pub fn dict_name(r: &Resource) -> Option<String> {
    let pm = r.sys_off(r.u64(8))?;
    // page map is followed by NUL padding then strings
    let mut o = pm + 16;
    while o < r.sys.len() && o < pm + 0x200 {
        if r.sys[o] != 0 {
            return r.cstr(o);
        }
        o += 1;
    }
    None
}

pub fn mip_bytes(fmt: Fmt, w: u32, h: u32, m: u32) -> u64 {
    let bd = fmt.block_dim();
    let mw = (w >> m).max(1);
    let mh = (h >> m).max(1);
    let bw = mw.div_ceil(bd) as u64;
    let bh = mh.div_ceil(bd) as u64;
    bw * bh * fmt.bytes_per_elem() as u64
}

/// In-tile bit pattern (element index bit k -> coordinate bit), 16x16 tiles.
pub fn pattern(bpe: u32) -> [(bool, u32); 8] {
    // (is_x, bit)
    match bpe {
        8 => [(true, 0), (false, 0), (false, 1), (true, 1), (true, 2), (false, 2), (true, 3), (false, 3)],
        16 => [(false, 0), (false, 1), (true, 0), (true, 1), (false, 2), (true, 2), (false, 3), (true, 3)],
        _ => [(true, 0), (false, 0), (true, 1), (false, 1), (true, 2), (false, 2), (true, 3), (false, 3)],
    }
}

/// Convert a tiled mip (16x16-element tiles, row-major, padded pitch) to linear.
pub fn deswizzle(src: &[u8], ew: u32, eh: u32, bpe: u32) -> Vec<u8> {
    let bpe_us = bpe as usize;
    let tiles_x = ew.div_ceil(16);
    let pat = pattern(bpe);
    let mut lut = [(0u32, 0u32); 256];
    for (e, slot) in lut.iter_mut().enumerate() {
        let (mut x, mut y) = (0u32, 0u32);
        for (k, &(isx, bit)) in pat.iter().enumerate() {
            if e >> k & 1 == 1 {
                if isx {
                    x |= 1 << bit;
                } else {
                    y |= 1 << bit;
                }
            }
        }
        *slot = (x, y);
    }
    let mut out = vec![0u8; (ew * eh) as usize * bpe_us];
    let tiles_y = eh.div_ceil(16);
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let tile_base = ((ty * tiles_x + tx) * 256) as usize * bpe_us;
            for (e, &(lx, ly)) in lut.iter().enumerate() {
                let x = tx * 16 + lx;
                let y = ty * 16 + ly;
                if x >= ew || y >= eh {
                    continue;
                }
                let s = tile_base + e * bpe_us;
                if s + bpe_us > src.len() {
                    continue;
                }
                let d = ((y * ew + x) as usize) * bpe_us;
                out[d..d + bpe_us].copy_from_slice(&src[s..s + bpe_us]);
            }
        }
    }
    out
}

/// Gfx10 SW_4KB_S layout of an uncompressed texture: every uncompressed
/// texture in a texture dictionary is stored this way (2D, arrays and, with
/// the 3D pattern, single-mip volumes), not in the 16 x 16-element tiles of
/// [`deswizzle`]. `None` for block-compressed formats and for volumes with a
/// mip chain.
///
/// * Single-mip 2/4-byte textures (R16 height maps, RGBA8 palettes and
///   profiles, BGRA8 tiles): by neighbour smoothness over every such texture
///   of 32 x 32 or more in textures.rpf, levels.rpf, common.rpf and the
///   packs, SW_4KB_S is smoothest on 1,051 of 1,064; the rest are noise,
///   volumes (read as 2D before the dimension byte was used) and flat tiles.
///   Water height and shore tiles placed with it continue across 1,396 of
///   1,400 and 268 of 271 tile edges.
/// * Single-mip 1-byte textures: 4 x 4 A8 blanks read as one value and the
///   4 x 4 R8 dither offsets as 16 distinct levels 16 apart (rows 16 bytes
///   apart, the rest padding); a 512 x 512 R8 light-animation table reads as
///   clean per-row curves (block-scrambled with 16 x 16 tiles).
/// * Single-mip 8-byte textures: identical to 16 x 16 tiles up to 16 rows;
///   the 256 x 16 RGBA16 float identity LUT decodes exactly.
/// * Mip chains (RGBA8, R8, A8, R32 float): mip k+1 matches mip k averaged
///   2 x 2 at 41 to 67 dB on mips 0 to 1 (11 to 25 dB with 16 x 16 tiles),
///   and on down through the packed tail (40 to 68 dB on R8 and A8; exact on
///   the R32 float glow).
/// * Volumes (dimension byte 3): the 3D pattern of [`crate::gfx10::Layout::new_3d`].
///   The 33 x 33 x 33 RGBA16 float identity LUT decodes exactly.
///   The 1-, 2- and 4-byte patterns were found by search on texture dictionary
///   volumes and checked at the brick seams. The mip chain of the one 1-byte
///   volume with mips is in [`crate::gfx10::Layout::new_3d_mips`]; other
///   volumes with mips read as 2D.
fn uncompressed_layout(fmt: Fmt, t: &TexInfo) -> Option<crate::gfx10::Layout> {
    use crate::gfx10::{Layout, Swizzle};
    let bpe = fmt.bytes_per_elem();
    if fmt.block_dim() != 1 || bpe == 0 {
        return None;
    }
    if t.dimension == 3 && t.depth > 1 {
        if let Some(l) = Layout::new_3d_mips(Swizzle::S4K, t.width, t.height, t.depth, t.mips, bpe) {
            return Some(l);
        }
        if t.mips != 1 {
            return None;
        }
    }
    Layout::new(Swizzle::S4K, t.width, t.height, t.mips, bpe).map(|l| l.with_slices(t.depth))
}

/// Layout of a block-compressed volume (dimension byte 3): 4x4 blocks as
/// 16-byte elements in the 3D `SW_4KB_S` pattern, with the mip chain of
/// [`crate::gfx10::Layout::new_3d_mips`]. Measured on the one such volume
/// (BC5); `None` for 8-byte blocks (BC1, BC4), which no volume uses.
fn bc_volume_layout(fmt: Fmt, t: &TexInfo) -> Option<crate::gfx10::Layout> {
    let bd = fmt.block_dim();
    if bd == 1 || fmt.bytes_per_elem() != 16 || t.dimension != 3 || t.depth <= 1 {
        return None;
    }
    crate::gfx10::Layout::new_3d_mips(crate::gfx10::Swizzle::S4K, t.width.div_ceil(bd), t.height.div_ceil(bd), t.depth, t.mips, fmt.bytes_per_elem())
}

/// Gfx10 `SW_4KB_S` layout of a 2D, 2D-array, or cube block-compressed
/// texture in a texture dictionary (4x4 blocks as 8- or 16-byte elements,
/// per-mip texel dimensions rounded up to whole blocks).
///
/// Matches exact byte spacing and mip-to-mip consistency across all 579
/// non-square and non-power-of-two multi-mip BC textures in the install
/// (including `2048x128` `ped_stitches_d/ma/n`, `960x540` BC1, `512x1056` BC7)
/// as well as their packed 4 KiB mip tails. Arrays and cubes are stored
/// slice-major (each slice's full `SW_4KB_S` chain back to back).
fn bc_layout(fmt: Fmt, t: &TexInfo) -> Option<crate::gfx10::Layout> {
    let bd = fmt.block_dim();
    let bpe = fmt.bytes_per_elem();
    if bd <= 1 || bpe == 0 || (t.dimension == 3 && t.depth > 1) {
        return None;
    }
    let base = crate::gfx10::Layout::new_with_block_dim(crate::gfx10::Swizzle::S4K, t.width, t.height, bd, t.mips, bpe)?;
    if t.depth > 1 {
        base.with_cube_copies(t.depth, 1, Some(0))
    } else {
        Some(base)
    }
}

fn untile_mip(r: &Resource, t: &TexInfo, l: &crate::gfx10::Layout, m: usize) -> Result<Vec<u8>> {
    let start = t.data_off as usize;
    if start >= r.gfx.len() {
        return Err(anyhow!("texture data out of range"));
    }
    let end = (start + l.total.max(l.block_bytes) as usize).min(r.gfx.len());
    Ok(l.untile(&r.gfx[start..end], m))
}

/// Linear data of every slice of a texture with more than one, as
/// `[mip][slice]`: the layers of a 2D array or cube, or the depth slices of
/// each mip of a volume (half as many per mip). `None` when the texture has
/// one slice or its layout is not mapped (uncompressed arrays with mips,
/// block-compressed volumes with element sizes not measured in 3D).
///
/// Uncompressed arrays give mip 0 only. Block-compressed arrays and cubes
/// give the mips of [`exportable_mips`]: in the texture dictionaries they are
/// stored slice by slice, each slice's whole `SW_4KB_S` chain back to back
/// (unlike the bulk stores, which store them level by level). Measured on
/// the BC7 blood and crumple-normal arrays: mip 1 of every slice matches its
/// mip 0 averaged 2 x 2 at 38 to 99 dB this way, against 11 to 16 dB level
/// by level, and slice 0 equals the single-slice decode.
pub fn slices_linear(r: &Resource, t: &TexInfo) -> Result<Option<(Fmt, Vec<Vec<Vec<u8>>>)>> {
    let fmt = Fmt::from_dxgi(t.dxgi_format);
    if t.depth <= 1 || fmt == Fmt::Unknown {
        return Ok(None);
    }
    let (l, nmips) = if fmt.block_dim() == 1 {
        let Some(l) = uncompressed_layout(fmt, t) else { return Ok(None) };
        if l.block_d == 1 && t.mips > 1 {
            return Ok(None);
        }
        let n = l.mips.len();
        (l, n)
    } else if t.dimension == 3 {
        let Some(l) = bc_volume_layout(fmt, t) else { return Ok(None) };
        let n = l.mips.len();
        (l, n)
    } else {
        let Some(l) = bc_layout(fmt, t) else { return Ok(None) };
        (l, exportable_mips(t) as usize)
    };
    let volume = l.block_d > 1;
    let start = t.data_off as usize;
    let end = start + l.total.max(l.block_bytes) as usize;
    let src = r.gfx.get(start..end).ok_or_else(|| anyhow!("texture data out of range"))?;
    let mips = (0..nmips)
        .map(|m| {
            let n = if volume { (l.slices >> m).max(1) } else { l.slices };
            (0..n).map(|sl| l.untile_slice(src, m, sl)).collect()
        })
        .collect();
    Ok(Some((fmt, mips)))
}

/// Linear (deswizzled) mip-0 bytes of slice 0, in the texture's own format.
pub fn mip0_linear(r: &Resource, t: &TexInfo, linear_input: bool) -> Result<(Fmt, Vec<u8>)> {
    let fmt = Fmt::from_dxgi(t.dxgi_format);
    if fmt == Fmt::Unknown {
        return Err(anyhow!("unsupported format {}", t.format));
    }
    if !linear_input {
        if let Some(l) = uncompressed_layout(fmt, t).or_else(|| bc_volume_layout(fmt, t)).or_else(|| bc_layout(fmt, t)) {
            return untile_mip(r, t, &l, 0).map(|d| (fmt, d));
        }
    }
    let mip0_off = mip_offset(fmt, t, 0);
    let bd = fmt.block_dim();
    let ew = t.width.div_ceil(bd);
    let eh = t.height.div_ceil(bd);
    let bpe = fmt.bytes_per_elem();
    let padded = (ew.div_ceil(16) * 16 * eh.div_ceil(16) * 16 * bpe) as u64;
    let start = (t.data_off + mip0_off) as usize;
    let len = if linear_input { (ew * eh * bpe) as usize } else { padded as usize };
    let end = (start + len).min(r.gfx.len());
    if start >= r.gfx.len() {
        return Err(anyhow!("texture data out of range"));
    }
    let src = &r.gfx[start..end];
    let lin = if linear_input { src.to_vec() } else { deswizzle(src, ew, eh, bpe) };
    Ok((fmt, lin))
}

/// Byte offset (from the texture data pointer) of mip `m` of slice 0.
/// Uses the Gfx10 `SW_4KB_S` layout (tile-padded mips, smallest first; tail
/// mips return offset 0 within the tail block) when mapped, falling back to
/// the 4 KiB-aligned sum of smaller mips otherwise.
pub fn mip_offset(fmt: Fmt, t: &TexInfo, m: u32) -> u64 {
    if let Some(l) = uncompressed_layout(fmt, t).or_else(|| bc_volume_layout(fmt, t)).or_else(|| bc_layout(fmt, t)) {
        if let Some(p) = l.mips.get(m as usize) {
            return p.offset;
        }
    }
    let tail: u64 = (m + 1..t.mips).map(|k| mip_bytes(fmt, t.width, t.height, k)).sum();
    if m + 1 >= t.mips { 0 } else { (tail + 4095) & !4095 }
}

/// Number of leading mips that are safe to export. Uncompressed and 2D/array/
/// cube block-compressed mip chains are untiled whole via Gfx10 `SW_4KB_S`
/// (packed mip tail included); unmapped formats stop at levels whose element
/// grid is at least 32x32.
pub fn exportable_mips(t: &TexInfo) -> u32 {
    let fmt = Fmt::from_dxgi(t.dxgi_format);
    if t.mips > 1 && (uncompressed_layout(fmt, t).is_some() || bc_layout(fmt, t).is_some()) {
        return t.mips;
    }
    let bd = fmt.block_dim().max(1);
    let mut n = 1;
    while n < t.mips {
        let (w, h) = ((t.width >> n).max(1), (t.height >> n).max(1));
        if w.div_ceil(bd) < 32 || h.div_ceil(bd) < 32 {
            break;
        }
        n += 1;
    }
    n
}

/// Linear (untiled) data of one mip of slice 0. Uncompressed and 2D/array/cube
/// block-compressed mip chains use the Gfx10 `SW_4KB_S` layout, packed tail
/// included; other mips fall back to 16x16-element tiles.
pub fn mip_linear(r: &Resource, t: &TexInfo, m: u32) -> Result<(Fmt, Vec<u8>, u32, u32)> {
    let fmt = Fmt::from_dxgi(t.dxgi_format);
    if fmt == Fmt::Unknown {
        return Err(anyhow!("unsupported format {}", t.format));
    }
    if m == 0 {
        let (f, d) = mip0_linear(r, t, false)?;
        return Ok((f, d, t.width, t.height));
    }
    if let Some(l) = uncompressed_layout(fmt, t).or_else(|| bc_layout(fmt, t)) {
        if m as usize >= l.mips.len() {
            return Err(anyhow!("mip {m} out of range"));
        }
        let (mw, mh) = ((t.width >> m).max(1), (t.height >> m).max(1));
        return Ok((fmt, untile_mip(r, t, &l, m as usize)?, mw, mh));
    }
    let (mw, mh) = ((t.width >> m).max(1), (t.height >> m).max(1));
    let bd = fmt.block_dim();
    let (ew, eh) = (mw.div_ceil(bd), mh.div_ceil(bd));
    let bpe = fmt.bytes_per_elem();
    let start = (t.data_off + mip_offset(fmt, t, m)) as usize;
    let padded = (ew.div_ceil(16) * 16 * eh.div_ceil(16) * 16 * bpe) as usize;
    let end = (start + padded).min(r.gfx.len());
    let src = r.gfx.get(start..end).ok_or_else(|| anyhow!("mip {m} out of range"))?;
    let lin = deswizzle(src, ew, eh, bpe);
    Ok((fmt, lin, mw, mh))
}

/// Expand a little-endian RGB565 endpoint, replicating the high bits into the
/// low ones as the BC1 specification describes.
fn rgb565(v: u16) -> (u8, u8, u8) {
    (
        ((v >> 8) & 0xF8) as u8 | (v >> 13) as u8,
        ((v >> 3) & 0xFC) as u8 | ((v >> 9) & 0x03) as u8,
        (v << 3) as u8 | ((v >> 2) & 0x07) as u8,
    )
}

/// BC2 and BC3 always use four colours. texture2ddecoder decodes their colour
/// half with the BC1 block decoder, which switches to three colours when
/// `c0 <= c1`; replace only those blocks' index-2 and index-3 RGB. Alpha is
/// already correct and is preserved.
fn repair_bc23_colour(data: &[u8], w: usize, h: usize, img: &mut [u32]) {
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let mix = |a: u8, b: u8, wa: u16, wb: u16| ((a as u16 * wa + b as u16 * wb) / 3) as u8;
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * 16;
            let block = &data[off + 8..off + 16];
            let c0 = u16::from_le_bytes([block[0], block[1]]);
            let c1 = u16::from_le_bytes([block[2], block[3]]);
            if c0 > c1 {
                continue;
            }
            let (r0, g0, b0) = rgb565(c0);
            let (r1, g1, b1) = rgb565(c1);
            let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
            for y in 0..4 {
                let py = by * 4 + y;
                if py >= h {
                    break;
                }
                for x in 0..4 {
                    let px = bx * 4 + x;
                    if px >= w {
                        break;
                    }
                    let (wa, wb) = match (indices >> (2 * (y * 4 + x))) & 3 {
                        2 => (2, 1),
                        3 => (1, 2),
                        _ => continue,
                    };
                    let rgb = (mix(r0, r1, wa, wb) as u32) << 16
                        | (mix(g0, g1, wa, wb) as u32) << 8
                        | mix(b0, b1, wa, wb) as u32;
                    let pixel = &mut img[py * w + px];
                    *pixel = (*pixel & 0xFF00_0000) | rgb;
                }
            }
        }
    }
}

/// Block rows per band for a `bw` x `bh` block image, or all of them when
/// the image is too small to gain: handing a few milliseconds of work to
/// other cores costs more than it saves when they are busy. BC6H and BC7
/// decode about five times slower than the others, so they split sooner
/// (from 512 x 512 pixels; the others from 2048 x 2048). About four bands
/// per thread, so that slow and fast bands even out.
fn band_rows(fmt: Fmt, bw: usize, bh: usize) -> usize {
    let (min_blocks, band_blocks): (usize, usize) = match fmt {
        Fmt::Bc6u | Fmt::Bc6s | Fmt::Bc7 => (1 << 14, 1 << 12),
        _ => (1 << 18, 1 << 14),
    };
    if bw * bh < min_blocks {
        return bh.max(1);
    }
    let bands = rayon::current_num_threads() * 4;
    bh.div_ceil(bands).max(band_blocks.div_ceil(bw))
}

/// Decode a block-compressed image (BC1 to BC7, blocks in row order) to
/// RGBA8 in bands of `rows` block rows, each on its own core. Blocks do not
/// depend on each other, so the bands give the same bytes as one pass.
fn bc_to_rgba(fmt: Fmt, data: &[u8], w: usize, h: usize, rows: usize) -> Result<Vec<u8>, &'static str> {
    use rayon::prelude::*;
    use texture2ddecoder as td;
    let bw = w.div_ceil(4);
    let bpe = fmt.bytes_per_elem() as usize;
    // One band: block rows starting at `data`, `bh` pixel rows into `out`.
    let band = |data: &[u8], bh: usize, out: &mut [u8]| -> Result<(), &'static str> {
        let mut img = vec![0u32; w * bh];
        match fmt {
            Fmt::Bc1 => td::decode_bc1a(data, w, bh, &mut img)?,
            Fmt::Bc2 => {
                td::decode_bc2(data, w, bh, &mut img)?;
                repair_bc23_colour(data, w, bh, &mut img);
            }
            Fmt::Bc3 => {
                td::decode_bc3(data, w, bh, &mut img)?;
                repair_bc23_colour(data, w, bh, &mut img);
            }
            Fmt::Bc4 => td::decode_bc4(data, w, bh, &mut img)?,
            Fmt::Bc5 => {
                td::decode_bc5(data, w, bh, &mut img)?;
                reconstruct_bc5_z(&mut img);
            }
            Fmt::Bc6u => crate::bc6h::decode_image(data, w, bh, &mut img, false)?,
            Fmt::Bc6s => crate::bc6h::decode_image(data, w, bh, &mut img, true)?,
            Fmt::Bc7 => td::decode_bc7(data, w, bh, &mut img)?,
            _ => return Err("unsupported"),
        }
        for (o, px) in out.chunks_exact_mut(4).zip(&img) {
            // texture2ddecoder packs as 0xAARRGGBB
            o.copy_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, *px as u8, (px >> 24) as u8]);
        }
        Ok(())
    };
    let mut out = vec![0u8; w * h * 4];
    if rows * 4 >= h || w == 0 {
        band(data, h, &mut out)?;
    } else {
        out.par_chunks_mut(rows * 4 * w * 4)
            .enumerate()
            .try_for_each(|(i, o)| band(&data[i * rows * bw * bpe..], o.len() / (w * 4), o))?;
    }
    Ok(out)
}

/// Decode linear mip0 to RGBA8.
pub fn to_rgba(fmt: Fmt, data: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let (wu, hu) = (w as usize, h as usize);
    let need_blocks = (w.div_ceil(4) * h.div_ceil(4)) as usize;
    let mut buf;
    let data = if fmt.block_dim() == 4 && data.len() < need_blocks * fmt.bytes_per_elem() as usize {
        buf = data.to_vec();
        buf.resize(need_blocks * fmt.bytes_per_elem() as usize, 0);
        &buf[..]
    } else {
        data
    };
    match fmt {
        Fmt::Bc1 | Fmt::Bc2 | Fmt::Bc3 | Fmt::Bc4 | Fmt::Bc5 | Fmt::Bc6u | Fmt::Bc6s | Fmt::Bc7 => {
            let rows = band_rows(fmt, wu.div_ceil(4), hu.div_ceil(4));
            bc_to_rgba(fmt, data, wu, hu, rows).map_err(|e| anyhow!("decode: {e}"))
        }
        Fmt::Rgba8 | Fmt::Bgra8 | Fmt::R8 | Fmt::A8 | Fmt::Rg8 | Fmt::R16f | Fmt::R16 | Fmt::Rgba16 | Fmt::Rgba16f | Fmt::R32f | Fmt::Rg16f | Fmt::Rgb10a2 => {
            let bpe = fmt.bytes_per_elem() as usize;
            let mut out = vec![255u8; wu * hu * 4];
            for i in 0..wu * hu {
                let s = &data.get(i * bpe..i * bpe + bpe).unwrap_or(&[0; 8][..bpe]);
                let u16at = |k: usize| u16::from_le_bytes([s[2 * k], s[2 * k + 1]]);
                let unit = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let o = &mut out[i * 4..i * 4 + 4];
                match fmt {
                    Fmt::Rgba8 => o.copy_from_slice(s),
                    Fmt::Bgra8 => {
                        o[0] = s[2];
                        o[1] = s[1];
                        o[2] = s[0];
                        o[3] = s[3];
                    }
                    Fmt::A8 => o[3] = s[0],
                    Fmt::R8 => {
                        o[0] = s[0];
                        o[1] = s[0];
                        o[2] = s[0];
                    }
                    Fmt::R16f => {
                        let v = unit(f16(u16at(0)));
                        o[..3].fill(v);
                    }
                    Fmt::R16 => o[..3].fill((u16at(0) >> 8) as u8),
                    Fmt::Rgba16 => (0..4).for_each(|k| o[k] = (u16at(k) >> 8) as u8),
                    Fmt::Rgba16f => (0..4).for_each(|k| o[k] = unit(f16(u16at(k)))),
                    Fmt::R32f => o[..3].fill(unit(f32_or_zero(u32at(s)))),
                    Fmt::Rg16f => {
                        o[0] = unit(f16(u16at(0)));
                        o[1] = unit(f16(u16at(1)));
                        o[2] = 0;
                    }
                    Fmt::Rgb10a2 => {
                        let v = u32at(s);
                        (0..3).for_each(|k| o[k] = (v >> (10 * k + 2)) as u8);
                        o[3] = (v >> 30) as u8 * 85;
                    }
                    _ => {
                        o[0] = s[0];
                        o[1] = s[1];
                        o[2] = 0;
                    }
                }
            }
            Ok(out)
        }
        Fmt::Unknown => Err(anyhow!("decode: unsupported")),
    }
}

/// Reconstruct the tangent-space Z component into the blue channel of a decoded
/// BC5 image (`0xAARRGGBB`). `texture2ddecoder::decode_bc5` leaves B = 0, which
/// unpacks as z = -1 in glTF viewers and prevents `normal_like` detection.
/// R and G (DirectX green) are kept untouched so shaders that flip G stay consistent.
fn reconstruct_bc5_z(img: &mut [u32]) {
    for px in img.iter_mut() {
        let r = ((*px >> 16) & 0xFF) as f32 * (2.0 / 255.0) - 1.0;
        let g = ((*px >> 8) & 0xFF) as f32 * (2.0 / 255.0) - 1.0;
        let z = (1.0 - r * r - g * g).max(0.0).sqrt();
        let b = ((z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        *px = (*px & 0xFFFF_FF00) | b;
    }
}

fn encode_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec()).ok_or_else(|| anyhow!("bad image size"))?;
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::from_path(path)?)?;
    Ok(buf.into_inner())
}

pub fn save_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<()> {
    let bytes = encode_png(path, rgba, w, h)?;
    crate::atomic::write(path, bytes)?;
    Ok(())
}

#[derive(Clone)]
struct BakedEntry {
    path: PathBuf,
    norm_path: PathBuf,
    w: u32,
    h: u32,
    digest: (u64, u64),
}

#[derive(Default)]
struct BakedPngRegistry {
    by_target: std::collections::HashMap<PathBuf, Vec<BakedEntry>>,
    actual_digests: std::collections::HashMap<PathBuf, (u32, u32, (u64, u64))>,
}

fn baked_registry() -> &'static std::sync::Mutex<BakedPngRegistry> {
    static REG: std::sync::OnceLock<std::sync::Mutex<BakedPngRegistry>> = std::sync::OnceLock::new();
    REG.get_or_init(Default::default)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if matches!(out.components().next_back(), Some(std::path::Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.components().next_back(),
                    Some(std::path::Component::RootDir | std::path::Component::Prefix(_))
                ) {
                    out.push(comp);
                }
            }
            _ => out.push(comp),
        }
    }
    out
}

fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn baked_pixel_digest(rgba: &[u8], w: u32, h: u32) -> (u64, u64) {
    let dims = (w as u64) | ((h as u64) << 32);
    let mut h1 = 0xcbf2_9ce4_8422_2325u64 ^ mix64(dims);
    let mut h2 = 0x9e37_79b9_7f4a_7c15u64 ^ mix64(dims.wrapping_add(rgba.len() as u64));
    let (chunks, rem) = rgba.as_chunks::<8>();
    for ch in chunks {
        let v = u64::from_le_bytes(*ch);
        h1 = (h1 ^ v).wrapping_mul(0x100_0000_01b3);
        h2 = mix64(h2 ^ v.wrapping_mul(0x9e37_79b1_85eb_ca87));
    }
    for &b in rem {
        h1 = (h1 ^ b as u64).wrapping_mul(0x100_0000_01b3);
        h2 = mix64(h2 ^ (b as u64).wrapping_add(1));
    }
    (mix64(h1), mix64(h2))
}

fn disambiguated_png_path(target: &Path, digest: (u64, u64), attempt: usize) -> PathBuf {
    let stem = target.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = target.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".to_string());
    let tag = (digest.0 ^ (digest.0 >> 32)) as u32;
    let name = if attempt == 0 {
        format!("{stem}_{tag:08x}.{ext}")
    } else {
        format!("{stem}_{tag:08x}_{attempt}.{ext}")
    };
    target.with_file_name(name)
}

/// True if `save_baked_png` has already recorded `path` during this run.
/// Prevents same-run subsequent passes (such as later LODs) from blindly
/// treating an earlier pass's output on disk as a reusable cache hit.
pub fn baked_target_written_this_run(path: &Path) -> bool {
    let norm = normalize_path(path);
    baked_registry()
        .lock()
        .map(|reg| reg.by_target.contains_key(&norm) || reg.actual_digests.contains_key(&norm))
        .unwrap_or(false)
}

/// Save a baked PNG for `path`, preserving `path` on first write and reusing
/// any prior identical-content file written for `path` in this run. When
/// different pixel content targets the same logical `path` again (e.g. a later
/// LOD writing a distinct UV layout), disambiguates the filename instead of
/// overwriting the earlier file, and returns the path actually written/reused.
pub fn save_baked_png(path: &Path, rgba: &[u8], w: u32, h: u32) -> Result<PathBuf> {
    let expected_len = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    anyhow::ensure!(expected_len == Some(rgba.len()), "bad image size");
    let norm_target = normalize_path(path);
    let digest = baked_pixel_digest(rgba, w, h);

    if let Ok(reg) = baked_registry().lock() {
        if let Some(existing) = reg
            .by_target
            .get(&norm_target)
            .and_then(|entries| entries.iter().find(|e| e.w == w && e.h == h && e.digest == digest))
        {
            if existing.path.exists() {
                return Ok(existing.path.clone());
            }
        }
    }

    let bytes = encode_png(path, rgba, w, h)?;
    let mut reg = baked_registry().lock().unwrap_or_else(|e| e.into_inner());
    let reuse_slot = reg
        .by_target
        .get(&norm_target)
        .and_then(|entries| entries.iter().find(|e| e.w == w && e.h == h && e.digest == digest))
        .map(|e| (e.path.clone(), e.norm_path.clone()));

    let (dest, norm_dest) = match reuse_slot {
        Some((p, _)) if p.exists() => return Ok(p),
        Some((p, np)) => (p, np),
        None => {
            let target_free = !reg.by_target.contains_key(&norm_target) && !reg.actual_digests.contains_key(&norm_target);
            if target_free {
                (path.to_path_buf(), norm_target.clone())
            } else {
                let mut attempt = 0usize;
                loop {
                    let cand = disambiguated_png_path(path, digest, attempt);
                    let norm_cand = normalize_path(&cand);
                    match reg.actual_digests.get(&norm_cand) {
                        None => break (cand, norm_cand),
                        Some(&d) if d == (w, h, digest) => {
                            if cand.exists() {
                                let entries = reg.by_target.entry(norm_target).or_default();
                                if !entries.iter().any(|e| e.norm_path == norm_cand) {
                                    entries.push(BakedEntry { path: cand.clone(), norm_path: norm_cand, w, h, digest });
                                }
                                return Ok(cand);
                            }
                            break (cand, norm_cand);
                        }
                        Some(_) => attempt += 1,
                    }
                }
            }
        }
    };

    crate::atomic::write(&dest, &bytes)?;
    reg.actual_digests.insert(norm_dest.clone(), (w, h, digest));
    let entries = reg.by_target.entry(norm_target).or_default();
    if !entries.iter().any(|e| e.norm_path == norm_dest) {
        entries.push(BakedEntry { path: dest.clone(), norm_path: norm_dest, w, h, digest });
    }
    Ok(dest)
}

/// Write a DX10-header DDS with one mip (linear layout).
/// Write a DDS with a full mip chain (`mips` = linear data per level, mip 0 first).
pub fn save_dds_mips(path: &Path, t: &TexInfo, fmt: Fmt, mips: &[Vec<u8>]) -> Result<()> {
    let data: Vec<u8> = mips.concat();
    save_dds_n(path, t, fmt, &data, mips.len() as u32, mips.first().map(|m| m.len()).unwrap_or(0))
}

pub fn save_dds(path: &Path, t: &TexInfo, fmt: Fmt, data: &[u8]) -> Result<()> {
    save_dds_n(path, t, fmt, data, 1, data.len())
}

/// Write a DDS holding every slice (`mips` as `[mip][slice]` from
/// [`slices_linear`]): a 3D texture for volumes (mip by mip), a cube map
/// (array) for cubes whose slice count is a multiple of 6, otherwise a 2D
/// array (slice by slice).
pub fn save_dds_slices(path: &Path, t: &TexInfo, fmt: Fmt, mips: &[Vec<Vec<u8>>]) -> Result<()> {
    let _ = fmt;
    let n = mips.first().map_or(0, |m| m.len()) as u32;
    let mip0_len = mips.first().and_then(|m| m.first()).map_or(0, |s| s.len());
    let mut h = dds_header(t, mips.len() as u32, mip0_len, n);
    if t.dimension == 3 {
        h.extend(mips.iter().flatten().flatten());
    } else {
        for s in 0..n as usize {
            h.extend(mips.iter().flat_map(|m| &m[s]));
        }
    }
    crate::atomic::write(path, h)?;
    Ok(())
}

fn save_dds_n(path: &Path, t: &TexInfo, fmt: Fmt, data: &[u8], nmips: u32, mip0_len: usize) -> Result<()> {
    let _ = fmt;
    let mut h = dds_header(t, nmips, mip0_len, 1);
    h.extend_from_slice(data);
    crate::atomic::write(path, h)?;
    Ok(())
}

/// DDS + DX10 header. `slices` > 1 makes a volume (dimension 3), a cube map
/// (dimension 2, multiple of 6) or a 2D array.
fn dds_header(t: &TexInfo, nmips: u32, mip0_len: usize, slices: u32) -> Vec<u8> {
    let volume = slices > 1 && t.dimension == 3;
    let cube = slices > 1 && t.dimension == 2 && slices % 6 == 0;
    let complex = nmips > 1 || slices > 1;
    let mut h = Vec::with_capacity(148);
    let w32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    h.extend_from_slice(b"DDS ");
    w32(&mut h, 124);
    let mipflag = if nmips > 1 { 0x20000 } else { 0 };
    let depthflag = if volume { 0x800000 } else { 0 };
    w32(&mut h, 0x1 | 0x2 | 0x4 | 0x1000 | 0x80000 | mipflag | depthflag); // caps|height|width|pixelformat|linearsize|mipcount|depth
    w32(&mut h, t.height);
    w32(&mut h, t.width);
    w32(&mut h, mip0_len as u32);
    w32(&mut h, if volume { slices } else { 0 });
    w32(&mut h, nmips);
    for _ in 0..11 {
        w32(&mut h, 0);
    }
    // pixel format
    w32(&mut h, 32);
    w32(&mut h, 0x4); // FOURCC
    h.extend_from_slice(b"DX10");
    for _ in 0..5 {
        w32(&mut h, 0);
    }
    let mipcaps = if nmips > 1 { 0x400000 } else { 0 };
    w32(&mut h, 0x1000 | mipcaps | if complex { 0x8 } else { 0 }); // caps: texture (+mipmap, complex)
    w32(&mut h, if volume { 0x200000 } else if cube { 0xFE00 } else { 0 }); // caps2: volume, or cube map with all faces
    for _ in 0..3 {
        w32(&mut h, 0);
    }
    // DX10 header
    w32(&mut h, t.dxgi_format);
    w32(&mut h, if volume { 4 } else { 3 }); // TEXTURE3D or TEXTURE2D
    w32(&mut h, if cube { 0x4 } else { 0 }); // TEXTURECUBE
    w32(&mut h, if volume { 1 } else if cube { slices / 6 } else { slices.max(1) }); // array size
    w32(&mut h, 0);
    h
}

fn u32at(s: &[u8]) -> u32 {
    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
}

/// The stored values of a float-format image, unclamped: channels
/// interleaved, row by row. Returns the values and the channel count
/// (1, 2 or 4). None for formats that do not store floats.
pub fn to_floats(fmt: Fmt, data: &[u8], w: u32, h: u32) -> Option<(Vec<f32>, u32)> {
    let (ch, half) = match fmt {
        Fmt::R16f => (1, true),
        Fmt::Rg16f => (2, true),
        Fmt::Rgba16f => (4, true),
        Fmt::R32f => (1, false),
        _ => return None,
    };
    let n = (w as usize) * (h as usize) * ch;
    let size = if half { 2 } else { 4 };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(match data.get(i * size..i * size + size) {
            Some(s) if half => f16(u16::from_le_bytes([s[0], s[1]])),
            Some(s) => f32_or_zero(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
            None => 0.0,
        });
    }
    Some((out, ch as u32))
}

/// IEEE single float from its bits (NaN becomes 0, as in `f16`).
fn f32_or_zero(bits: u32) -> f32 {
    let v = f32::from_bits(bits);
    if v.is_nan() { 0.0 } else { v }
}

/// IEEE half float to f32 (NaN becomes 0).
pub(crate) fn f16(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1F) as i32;
    let m = (h & 0x3FF) as f32;
    s * match e {
        0 => m / 1024.0 * 2f32.powi(-14),
        31 if m == 0.0 => f32::INFINITY,
        31 => 0.0,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

#[cfg(test)]
mod alpha_tests {
    use super::*;

    #[test]
    fn floats_are_not_clamped() {
        // half floats 2.0, -0.5, 0.25, 1.0 as one RGBA texel
        let px: Vec<u8> = [0x4000u16, 0xb800, 0x3400, 0x3c00].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(to_floats(Fmt::Rgba16f, &px, 1, 1), Some((vec![2.0, -0.5, 0.25, 1.0], 4)));
        assert_eq!(to_floats(Fmt::R16f, &px, 2, 2), Some((vec![2.0, -0.5, 0.25, 1.0], 1)));
        assert_eq!(to_floats(Fmt::R32f, &3.5f32.to_le_bytes(), 1, 1), Some((vec![3.5], 1)));
        // short data reads as 0; other formats store no floats
        assert_eq!(to_floats(Fmt::Rg16f, &px[..4], 2, 1), Some((vec![2.0, -0.5, 0.0, 0.0], 2)));
        assert_eq!(to_floats(Fmt::Rgba8, &px, 1, 1), None);
    }

    #[test]
    fn a8_preview_preserves_alpha() {
        let rgba = to_rgba(Fmt::from_dxgi(65), &[0, 128, 255], 3, 1).unwrap();
        assert_eq!(rgba, [255, 255, 255, 0, 255, 255, 255, 128, 255, 255, 255, 255]);
    }

    #[test]
    fn r32_float_preview_is_clamped_grey() {
        let data: Vec<u8> = [0.0f32, 0.5, 2.0, -1.0, f32::NAN].iter().flat_map(|v| v.to_le_bytes()).collect();
        let rgba = to_rgba(Fmt::from_dxgi(41), &data, 5, 1).unwrap();
        assert_eq!(rgba, [0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn r16g16_float_preview_has_red_green() {
        // 1.0 = 0x3C00, 0.5 = 0x3800
        let rgba = to_rgba(Fmt::from_dxgi(34), &[0x00, 0x3C, 0x00, 0x38], 1, 1).unwrap();
        assert_eq!(rgba, [255, 128, 0, 255]);
    }

    #[test]
    fn r10g10b10a2_preview_keeps_high_bits() {
        let v: u32 = 0x3FF | 0x200 << 10 | 0x004 << 20 | 2 << 30;
        let rgba = to_rgba(Fmt::from_dxgi(24), &v.to_le_bytes(), 1, 1).unwrap();
        assert_eq!(rgba, [255, 128, 1, 170]);
    }

    #[test]
    fn r8_preview_stays_opaque_grey() {
        let rgba = to_rgba(Fmt::from_dxgi(61), &[0, 128, 255], 3, 1).unwrap();
        assert_eq!(rgba, [0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255]);
    }
}

#[cfg(test)]
mod bc_colour_tests {
    use super::{Fmt, to_rgba};

    /// BC1 colour block: two RGB565 endpoints and sixteen 2-bit indices.
    fn bc1_block(c0: u16, c1: u16, indices: u32) -> [u8; 8] {
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&c0.to_le_bytes());
        block[2..4].copy_from_slice(&c1.to_le_bytes());
        block[4..8].copy_from_slice(&indices.to_le_bytes());
        block
    }

    fn bc2_block(alpha: [u8; 16], colour: [u8; 8]) -> [u8; 16] {
        let mut block = [0u8; 16];
        for (i, nibble) in alpha.iter().enumerate() {
            block[i / 2] |= nibble << (4 * (i % 2));
        }
        block[8..16].copy_from_slice(&colour);
        block
    }

    /// BC3 alpha block: two endpoints and sixteen 3-bit indices.
    fn bc3_alpha(a0: u8, a1: u8, indices: [u8; 16]) -> [u8; 8] {
        let mut block = [0u8; 8];
        block[0] = a0;
        block[1] = a1;
        let mut packed = 0u64;
        for (i, index) in indices.iter().enumerate() {
            packed |= (*index as u64) << (3 * i);
        }
        block[2..8].copy_from_slice(&packed.to_le_bytes()[..6]);
        block
    }

    fn bc3_block(alpha: [u8; 8], colour: [u8; 8]) -> [u8; 16] {
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&alpha);
        block[8..16].copy_from_slice(&colour);
        block
    }

    fn px(rgba: &[u8], i: usize) -> [u8; 4] {
        rgba[i * 4..i * 4 + 4].try_into().unwrap()
    }

    #[test]
    fn bc1_three_colour_is_transparent() {
        // c0 <= c1: index 3 is transparent black, index 2 is the midpoint.
        let rgba = to_rgba(Fmt::Bc1, &bc1_block(0x0000, 0xFFFF, 0xFFFF_FFFF), 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [0, 0, 0, 0]);
        let rgba = to_rgba(Fmt::Bc1, &bc1_block(0x0000, 0xFFFF, 0xAAAA_AAAA), 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [127, 127, 127, 255]);
    }

    #[test]
    fn bc1_four_colour_is_opaque() {
        let rgba = to_rgba(Fmt::Bc1, &bc1_block(0xFFFF, 0x0000, 0xAAAA_AAAA), 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [170, 170, 170, 255]);
        let rgba = to_rgba(Fmt::Bc1, &bc1_block(0xFFFF, 0x0000, 0xFFFF_FFFF), 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [85, 85, 85, 255]);
    }

    #[test]
    fn bc2_always_uses_four_colours() {
        // Ascending palette: index 3 and index 2 are the 1/3 and 2/3 mixes.
        let block = bc2_block([0; 16], bc1_block(0x0000, 0xFFFF, 0xFFFF_FFFF));
        let rgba = to_rgba(Fmt::Bc2, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [170, 170, 170, 0]);
        let block = bc2_block([0; 16], bc1_block(0x0000, 0xFFFF, 0xAAAA_AAAA));
        let rgba = to_rgba(Fmt::Bc2, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [85, 85, 85, 0]);

        // Equal palette: every entry is c0.
        let block = bc2_block([0xF; 16], bc1_block(0x1234, 0x1234, 0xFFFF_FFFF));
        let rgba = to_rgba(Fmt::Bc2, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [16, 69, 165, 255]);

        // Alpha nibbles are replicated and preserved.
        let block = bc2_block(std::array::from_fn(|i| i as u8), bc1_block(0x0000, 0xFFFF, 0));
        let rgba = to_rgba(Fmt::Bc2, &block, 4, 4).unwrap();
        let alpha = [px(&rgba, 0)[3], px(&rgba, 1)[3], px(&rgba, 8)[3], px(&rgba, 15)[3]];
        assert_eq!(alpha, [0, 17, 136, 255]);
    }

    #[test]
    fn bc3_always_uses_four_colours() {
        let block = bc3_block(
            bc3_alpha(0, 255, [0; 16]),
            bc1_block(0x0000, 0xFFFF, 0xFFFF_FFFF),
        );
        let rgba = to_rgba(Fmt::Bc3, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [170, 170, 170, 0]);
        let block = bc3_block(
            bc3_alpha(0, 255, [0; 16]),
            bc1_block(0x0000, 0xFFFF, 0xAAAA_AAAA),
        );
        let rgba = to_rgba(Fmt::Bc3, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [85, 85, 85, 0]);

        let block = bc3_block(
            bc3_alpha(255, 255, [1; 16]),
            bc1_block(0x1234, 0x1234, 0xFFFF_FFFF),
        );
        let rgba = to_rgba(Fmt::Bc3, &block, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [16, 69, 165, 255]);
    }

    #[test]
    fn bc3_alpha_interpolation_is_preserved() {
        // a0 < a1: six interpolated values, then 0 and 255.
        let block = bc3_block(
            bc3_alpha(0, 255, std::array::from_fn(|i| (i % 8) as u8)),
            bc1_block(0x0000, 0xFFFF, 0),
        );
        let rgba = to_rgba(Fmt::Bc3, &block, 4, 4).unwrap();
        let alpha: Vec<u8> = (0..8).map(|i| px(&rgba, i)[3]).collect();
        assert_eq!(alpha, [0, 255, 51, 102, 153, 204, 0, 255]);

        // a0 > a1: seven interpolated values between the endpoints.
        let block = bc3_block(
            bc3_alpha(255, 0, std::array::from_fn(|i| (i % 8) as u8)),
            bc1_block(0x0000, 0xFFFF, 0),
        );
        let rgba = to_rgba(Fmt::Bc3, &block, 4, 4).unwrap();
        let alpha: Vec<u8> = (0..8).map(|i| px(&rgba, i)[3]).collect();
        assert_eq!(alpha, [255, 0, 218, 182, 145, 109, 72, 36]);
    }

    #[test]
    fn bc_colour_clips_partial_blocks() {
        let rgba = to_rgba(Fmt::Bc1, &bc1_block(0xFFFF, 0x0000, 0), 2, 3).unwrap();
        assert_eq!(rgba.len(), 2 * 3 * 4);
        for i in 0..6 {
            assert_eq!(px(&rgba, i), [255, 255, 255, 255]);
        }
        let ascending = bc1_block(0, 0xFFFF, 0xAAAA_AAAA);
        let other = bc1_block(0, 0xFFFF, 0xFFFF_FFFF);
        for (fmt, first, second, a0, a1) in [
            (Fmt::Bc2, bc2_block([1; 16], ascending), bc2_block([14; 16], other), 17, 238),
            (Fmt::Bc3, bc3_block(bc3_alpha(37, 0, [0; 16]), ascending),
                bc3_block(bc3_alpha(211, 0, [0; 16]), other), 37, 211),
        ] {
            let mut data = first.to_vec();
            data.extend_from_slice(&second);
            let rgba = to_rgba(fmt, &data, 5, 3).unwrap();
            assert_eq!(rgba.len(), 5 * 3 * 4);
            for y in 0..3 {
                for x in 0..5 {
                    let expected = if x < 4 { [85, 85, 85, a0] } else { [170, 170, 170, a1] };
                    assert_eq!(px(&rgba, y * 5 + x), expected);
                }
            }
        }
    }

    #[test]
    fn bc5_reconstructs_normal_z() {
        // One 4x4 BC5 block: R = 128, G = 128 everywhere (flat normal -> Z ≈ +1, B = 255).
        let mut flat = [0u8; 16];
        flat[0] = 128;
        flat[1] = 128;
        flat[8] = 128;
        flat[9] = 128;
        let rgba = to_rgba(Fmt::Bc5, &flat, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [128, 128, 255, 255]);

        // Tilted normal: R = 255 (x = +1), G = 128 (y ≈ 0) -> z = 0 -> B = 128.
        let mut tilted = [0u8; 16];
        tilted[0] = 255;
        tilted[1] = 255;
        tilted[8] = 128;
        tilted[9] = 128;
        let rgba = to_rgba(Fmt::Bc5, &tilted, 4, 4).unwrap();
        assert_eq!(px(&rgba, 0), [255, 128, 128, 255]);
    }

    #[test]
    fn swizzle_status_reflects_verified_formats() {
        for fmt in [
            Fmt::Bc1,
            Fmt::Bc2,
            Fmt::Bc3,
            Fmt::Bc4,
            Fmt::Bc5,
            Fmt::Bc6u,
            Fmt::Bc6s,
            Fmt::Bc7,
            Fmt::Rgba8,
            Fmt::Bgra8,
            Fmt::R8,
            Fmt::A8,
            Fmt::Rg8,
            Fmt::R16,
            Fmt::R16f,
            Fmt::Rgba16,
            Fmt::Rgba16f,
            Fmt::R32f,
        ] {
            assert_eq!(fmt.swizzle_status(), "verified", "{fmt:?}");
        }
        for fmt in [Fmt::Rg16f, Fmt::Rgb10a2, Fmt::Unknown] {
            assert_eq!(fmt.swizzle_status(), "unverified", "{fmt:?}");
        }
        assert_eq!(super::dxgi_name(11), "R16G16B16A16_UNORM");
        assert_eq!(super::dxgi_name(65), "A8_UNORM");
    }
}

#[cfg(test)]
mod band_tests {
    use super::{bc_to_rgba, Fmt};

    /// Every band split gives the bytes of a single pass, on random blocks
    /// and on sizes that are not whole blocks.
    #[test]
    fn bands_equal_one_pass() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for fmt in [Fmt::Bc1, Fmt::Bc2, Fmt::Bc3, Fmt::Bc4, Fmt::Bc5, Fmt::Bc6u, Fmt::Bc6s, Fmt::Bc7] {
            for (w, h) in [(64usize, 64usize), (37, 50), (4, 128), (130, 9)] {
                let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
                let data: Vec<u8> = (0..bw * bh * fmt.bytes_per_elem() as usize).map(|_| (next() >> 32) as u8).collect();
                let whole = bc_to_rgba(fmt, &data, w, h, bh).unwrap();
                assert_eq!(whole.len(), w * h * 4);
                for rows in [1, 2, 3, 5, bh - 1] {
                    assert!(bc_to_rgba(fmt, &data, w, h, rows.max(1)).unwrap() == whole, "{fmt:?} {w}x{h} in bands of {rows}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tint_tests {
    #[test]
    fn tint_layouts() {
        for (w, l) in [(13, (8, 1)), (32, (32, 1)), (37, (8, 4)), (131, (32, 4)), (256, (256, 1)), (260, (16, 16)), (513, (128, 4)), (1024, (256, 4)), (1028, (16, 64)), (8194, (64, 128))] {
            assert_eq!(super::tint_layout(w), l, "width {w}");
        }
    }

    /// Old layout (power of two plus extras, rows = p / len) for the widths
    /// it got right: the shader rule agrees with it unless k >= 6.
    #[test]
    fn tint_layout_matches_the_older_rule() {
        for p in (3..14).map(|e| 1u32 << e) {
            for k in (0..6).filter(|&k| 256 >> k <= p) {
                let len = 256 >> k;
                assert_eq!(super::tint_layout(p + k), (len, p / len), "width {}", p + k);
            }
        }
    }
}

#[cfg(test)]
mod bc_s4k_tests {
    use super::*;
    use crate::gfx10::{Layout, Swizzle};

    fn make_tex(w: u32, h: u32, mips: u32, dxgi: u32) -> TexInfo {
        TexInfo {
            name: "test".into(),
            width: w,
            height: h,
            depth: 1,
            dimension: 1,
            mips,
            dxgi_format: dxgi,
            format: dxgi_name(dxgi),
            struct_off: 0,
            data_off: 0,
            size_field: 0,
            swizzle: "verified".into(),
        }
    }

    #[test]
    fn bc_sw4kb_s_non_square_and_npot_roundtrip() {
        // Non-square 2048x128 BC7 (ped_stitches_d), 2048x128 BC1 (ped_stitches_n),
        // and non-power-of-two 960x540 BC1 (hacking_screen_1..4).
        for (w, h, mips, dxgi, expected_mip0_off) in [
            (2048u32, 128u32, 6u32, 98u32, 0x1F000u64),
            (2048, 128, 6, 71, 0x10000),
            (960, 540, 8, 71, 0x1D000),
        ] {
            let t = make_tex(w, h, mips, dxgi);
            let fmt = Fmt::from_dxgi(dxgi);
            let bpe = fmt.bytes_per_elem() as usize;
            assert_eq!(mip_offset(fmt, &t, 0), expected_mip0_off, "{w}x{h} dxgi={dxgi}");
            assert_eq!(exportable_mips(&t), mips);

            let l = Layout::new_with_block_dim(Swizzle::S4K, w, h, 4, mips, bpe as u32).unwrap();
            let mut gfx = vec![0u8; l.total as usize];
            for m in 0..mips as usize {
                let p = &l.mips[m];
                for y in 0..p.h {
                    for x in 0..p.w {
                        let a = l.addr(m, 0, x, y) as usize;
                        let tag = [(m as u8).wrapping_add(1), (x & 0xFF) as u8, (x >> 8) as u8, (y & 0xFF) as u8];
                        for k in 0..bpe {
                            gfx[a + k] = tag[k % 4];
                        }
                    }
                }
            }
            let r = Resource { sys: Vec::new(), gfx, gfx_base: 0 };
            for m in 0..mips {
                let (f, lin, mw, mh) = mip_linear(&r, &t, m).unwrap();
                assert_eq!(f, fmt);
                assert_eq!((mw, mh), ((w >> m).max(1), (h >> m).max(1)));
                let (ew, eh) = (mw.div_ceil(4) as usize, mh.div_ceil(4) as usize);
                assert_eq!(lin.len(), ew * eh * bpe);
                // Spot-check first, middle, and last block of each mip (incl. tail mips).
                for (bx, by) in [(0, 0), (ew / 2, eh / 2), (ew - 1, eh - 1)] {
                    let off = (by * ew + bx) * bpe;
                    let expected = [(m as u8).wrapping_add(1), (bx & 0xFF) as u8, (bx >> 8) as u8, (by & 0xFF) as u8];
                    assert_eq!(&lin[off..off + 4], &expected, "{w}x{h} dxgi={dxgi} mip={m} blk=({bx},{by})");
                }
            }
        }
    }
}

#[cfg(test)]
mod baked_png_tests {
    use super::*;

    #[test]
    fn save_baked_png_preserves_first_reuses_matching_and_disambiguates_conflicts() {
        let dir = std::env::temp_dir().join(format!("sixng_baked_png_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("textures").join("ttpf");
        std::fs::create_dir_all(&sub).unwrap();

        let target = sub.join("fabric_test.png");
        let dotdot_target = dir.join("textures").join("sub").join("..").join("ttpf").join("fabric_test.png");
        let px_a = [200u8, 10, 20, 255].repeat(4);
        let px_b = [10u8, 220, 30, 255].repeat(4);
        let px_c = [30u8, 40, 240, 255].repeat(4);

        assert!(!baked_target_written_this_run(&target));
        let p0 = save_baked_png(&target, &px_a, 2, 2).unwrap();
        assert_eq!(p0, target);
        assert!(baked_target_written_this_run(&dotdot_target));
        let orig_bytes = std::fs::read(&p0).unwrap();

        // Identical content (even via non-normalized `..` path) reuses the exact path.
        let p0_same = save_baked_png(&dotdot_target, &px_a, 2, 2).unwrap();
        assert_eq!(p0_same, p0);

        // Conflicting content preserves LOD0 file intact and writes a disambiguated path.
        let p1 = save_baked_png(&target, &px_b, 2, 2).unwrap();
        assert_ne!(p1, p0);
        assert_eq!(p1.parent(), p0.parent());
        assert_eq!(std::fs::read(&p0).unwrap(), orig_bytes, "LOD0 file must not be overwritten");
        assert_eq!(image::open(&p1).unwrap().to_rgba8().into_raw(), px_b);

        // Another LOD matching the conflicting content shares the disambiguated file.
        let p1_same = save_baked_png(&target, &px_b, 2, 2).unwrap();
        assert_eq!(p1_same, p1);

        // A third distinct variant gets its own file without disturbing p0 or p1.
        let p1_bytes = std::fs::read(&p1).unwrap();
        let p2 = save_baked_png(&target, &px_c, 2, 2).unwrap();
        assert_ne!(p2, p0);
        assert_ne!(p2, p1);
        assert_eq!(std::fs::read(&p0).unwrap(), orig_bytes);
        assert_eq!(std::fs::read(&p1).unwrap(), p1_bytes);
        assert_eq!(image::open(&p2).unwrap().to_rgba8().into_raw(), px_c);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
