//! Ped clothing colours: tint palettes and the wardrobe tint bytes.
//!
//! Most ped clothing shaders bind no colour texture. Their packed data map
//! (slot `739e3d0d`) holds R = 255, G = a grey shade of the fabric and
//! B = a flat per-region value; the colour comes from a tint palette:
//!
//! * A palette is a 64 x 256 RGBA8 sRGB texture in `textures.rpf`
//!   (`ped_tint_generic_clean`, `ped_tint_vstation_generic`,
//!   `ped_tint_hair`, `animal_tint_*` …, 23 in one dictionary). It is stored
//!   in the Gfx10 `SW_4KB_S` layout (the dictionary decode, which assumes
//!   another tiling for 4-byte texels, scrambles it). Each of the 256 rows is
//!   one colour as a dark-to-light ramp in texels 2..=55; texels 0-1 are a
//!   constant border and 56-63 one grey ramp that is the same in every row.
//! * A wardrobe item (`f795e8ba`) names a palette by the joaat of its
//!   texture name (`5ecf9331`) and gives three tint bytes (`c4d75d79`,
//!   `f4fb3dec`, `ab5d2a85`): the rows of tint 0, 1 and 2. 255 means off.
//!
//! How a garment gets its tint (measured, see `resolve`): walk the item and
//! its parents (`080eec39`); the first item whose bytes are not 255,255,255
//! (inherit) or 0,0,0 (unset) gives the rows, with its own palette, or
//! `ped_tint_vstation_generic` when it names none. Against the items' own
//! colour tags (black, white, blue, red, green; 48 K tagged items of
//! packs.rpf) row tint 0 of that palette at mid shade agrees on 61 %
//! (vstation_generic 68 %, vstation_generic_desat 67 %, vstation_special
//! 71 %, generic_clean 27 %). As the default for items that name no
//! palette, `vstation_generic_desat` gives 58 % and `generic_clean` 37 %
//! overall. Only 39 % of the tagged items resolve a tint at all. The
//! generic_clean bytes look like placeholders the game fills at run time;
//! items with none of these bytes have no stored colour.
//!
//! The export colours a part as palette row `tint 0`, sampled at the data
//! map's G (texel 2 + G * 53 / 255). How the R and B channels bring in
//! tint 1 and tint 2 is not decoded, so multi-colour garments come out in
//! their main colour only.

use crate::gfx10::{Layout, Swizzle};
use crate::meta7a::joaat;
use crate::resource::Resource;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// Shader slot of the packed data map whose G channel is the shade.
pub const SHADE_PARAM: &str = "739e3d0d";
/// Palette used when the item that sets the tint bytes names none.
pub const DEFAULT_PALETTE: &str = "ped_tint_vstation_generic";
/// `ped_tint_generic_clean`: base-template placeholder palette whose `[0,0,0]`
/// rows mean unset rather than row 0.
const PALETTE_GENERIC_CLEAN: u32 = 0xa7c8_d8e0;
/// First and last texel of a row's colour ramp.
pub const RAMP: (usize, usize) = (2, 55);

/// Palette texture names (the dictionary holds them; listed here to name the
/// hashes the wardrobe uses).
pub const NAMES: &[&str] = &[
    "ped_tint_generic_clean",
    "ped_tint_generic_desaturated",
    "ped_tint_generic_vibrant",
    "ped_tint_garment_clean",
    "ped_tint_garment_desaturated",
    "ped_tint_garment_vibrant",
    "ped_tint_hair",
    "ped_tint_vstation_generic",
    "ped_tint_vstation_generic_desat",
    "ped_tint_vstation_special",
    "ped_tint_vstation_special_desat",
    "ped_tint_vstation_master1",
    "ped_tint_vstation_master2",
    "ped_tint_vstation_master3",
    "ped_tint_vstation_master4",
    "animal_tint_generic",
    "animal_tint_generic_1",
    "animal_tint_vibrant",
    "animal_tint_vibrant_1",
    "animal_tint_desaturated",
    "proxytint_palette",
];

pub fn palette_name(h: u32) -> Option<&'static str> {
    NAMES.iter().copied().find(|n| joaat(n) == h)
}

/// The tint of one wardrobe item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tint {
    /// joaat of the palette texture name.
    pub palette: u32,
    /// Rows of tint 0, 1, 2 (255 = off).
    pub rows: [u8; 3],
    /// The item that set the bytes.
    pub item: u32,
    /// The item named no palette: `DEFAULT_PALETTE`.
    pub default_palette: bool,
}

impl Tint {
    /// `outfit --tint` value: `<palette hex>:<r0>.<r1>.<r2>`.
    pub fn spec(&self) -> String {
        format!("{:08x}:{}.{}.{}", self.palette, self.rows[0], self.rows[1], self.rows[2])
    }
}

/// One item of a chain, item first, then its parents:
/// (id, palette hash, tint bytes).
pub type ChainItem = (u32, u32, [u8; 3]);

/// The tint of an item from its chain (see the module notes).
///
/// `[255, 255, 255]` means inherit from parent; `[0, 0, 0]` means unset when
/// no palette or the placeholder `ped_tint_generic_clean` (`a7c8d8e0`) is
/// named, but is a real row-0 tint (e.g. charcoal/black) when an item
/// explicitly names another palette such as `ped_tint_garment_vibrant`.
pub fn resolve(chain: &[ChainItem]) -> Option<Tint> {
    let &(item, pal, rows) = chain
        .iter()
        .find(|c| c.2 != [255; 3] && (c.2 != [0; 3] || (c.1 != 0 && c.1 != PALETTE_GENERIC_CLEAN)))?;
    let default_palette = pal == 0;
    Some(Tint { palette: if default_palette { joaat(DEFAULT_PALETTE) } else { pal }, rows, item, default_palette })
}

/// Parse `--tint` values: `<drawable>=<palette hex>:<r0>.<r1>.<r2>`.
pub fn parse_spec(s: &str) -> Result<(String, u32, [u8; 3]), String> {
    let bad = || format!("--tint wants drawable=palette:r0.r1.r2, got {s:?}");
    let (name, v) = s.split_once('=').ok_or_else(bad)?;
    let (pal, rows) = v.split_once(':').ok_or_else(bad)?;
    let pal = u32::from_str_radix(pal.trim().trim_start_matches("0x"), 16).map_err(|_| bad())?;
    let r: Vec<u8> = rows.split('.').map(|x| x.trim().parse::<u8>()).collect::<Result<_, _>>().map_err(|_| bad())?;
    let rows: [u8; 3] = r.try_into().map_err(|_| bad())?;
    Ok((name.trim().to_string(), pal, rows))
}

/// A decoded palette: `w` x `h` sRGB RGBA8, row-major.
#[derive(Debug, Clone)]
pub struct Palette {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

impl Palette {
    /// Row `row` at shade `v` (0..=255), linearly between ramp texels.
    pub fn sample(&self, row: u8, v: u8) -> [u8; 3] {
        let y = (row as usize).min(self.h - 1);
        let x = RAMP.0 as f32 + v as f32 * (RAMP.1 - RAMP.0) as f32 / 255.0;
        let (x0, f) = (x.floor() as usize, x.fract());
        let px = |x: usize| {
            let o = (y * self.w + x.min(self.w - 1)) * 4;
            [self.rgba[o], self.rgba[o + 1], self.rgba[o + 2]]
        };
        let (a, b) = (px(x0), px(x0 + 1));
        [0, 1, 2].map(|k| (a[k] as f32 + (b[k] as f32 - a[k] as f32) * f).round() as u8)
    }

    /// Row `row` at direct texture coordinate `u` in `0.0..=1.0` across the full
    /// palette width (clamp-to-edge bilinear, linear RGB), matching the game's
    /// hardware sRGB palette sample (`v = (row + 0.5)/H`, no `2..=55` remapping).
    pub fn sample_direct_f(&self, row: u8, u: f32) -> [f32; 3] {
        let y = (row as usize).min(self.h - 1);
        let x = (u.clamp(0.0, 1.0) * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let x0 = x.floor() as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let f = x - x0 as f32;
        let px = |xx: usize| {
            let o = (y * self.w + xx) * 4;
            [
                srgb_to_linear(self.rgba[o]),
                srgb_to_linear(self.rgba[o + 1]),
                srgb_to_linear(self.rgba[o + 2]),
            ]
        };
        let (a, b) = (px(x0), px(x1));
        [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * f)
    }

    /// Row `row` at direct texture coordinate `u = v / 255` across the full
    /// palette width (clamp-to-edge bilinear, linear RGB), matching the game's
    /// `ped_standard_animal` hardware sRGB palette sample (`v = (row + 0.5)/H`,
    /// no `2..=55` remapping).
    pub fn sample_direct(&self, row: u8, v: u8) -> [f32; 3] {
        self.sample_direct_f(row, v as f32 / 255.0)
    }
}

fn srgb_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Colour a linear 3-channel tint-mask texture (RGBA8) through a tint palette
/// and its three row indices `[r0, r1, r2]` (`255` = off), matching the RDNA2
/// `PS_DeferredPedTexturedNC` formula shared by `ped_standard_animal`,
/// `ped_standard`, and non-preset `ped_standard_muv` 3-channel tint masks:
/// 1. If `r0 == 255`, skip all tinting and return `mask` unchanged (with alpha
///    flattened to 255 when `!keep_alpha`).
/// 2. `col = palette(G, r0)` (linear RGB, direct `u = G` in `[0, 1]`).
/// 3. If `r1 != 255 && r1 != r0`, `col = lerp(col, palette(G, r1), R)`.
/// 4. If `r2 != 255`, `col = lerp(col, palette(G, r2), B)`.
///
/// Outputs sRGB RGBA8, preserving `mask` alpha when `keep_alpha` is true.
pub fn bake_tint_3row(mask: &[u8], pal: &Palette, rows: [u8; 3], keep_alpha: bool) -> Vec<u8> {
    if rows[0] == 255 {
        if keep_alpha {
            return mask.to_vec();
        }
        return mask.chunks_exact(4).flat_map(|px| [px[0], px[1], px[2], 255]).collect();
    }
    let build_lut = |row: u8| -> [[f32; 3]; 256] {
        std::array::from_fn(|g| pal.sample_direct(row, g as u8))
    };
    let lut0 = build_lut(rows[0]);
    let lut1 = (rows[1] != 255 && rows[1] != rows[0]).then(|| build_lut(rows[1]));
    let lut2 = (rows[2] != 255).then(|| build_lut(rows[2]));
    let mut out = Vec::with_capacity(mask.len());
    for px in mask.chunks_exact(4) {
        let g = px[1] as usize;
        let mut c = lut0[g];
        if let Some(l1) = &lut1 {
            let w = px[0] as f32 / 255.0;
            let c1 = l1[g];
            for k in 0..3 {
                c[k] += (c1[k] - c[k]) * w;
            }
        }
        if let Some(l2) = &lut2 {
            let w = px[2] as f32 / 255.0;
            let c2 = l2[g];
            for k in 0..3 {
                c[k] += (c2[k] - c[k]) * w;
            }
        }
        out.extend_from_slice(&[
            linear_to_srgb(c[0]),
            linear_to_srgb(c[1]),
            linear_to_srgb(c[2]),
            if keep_alpha { px[3] } else { 255 },
        ]);
    }
    out
}

/// Colour an sRGB `diffusetex` (e.g. `ped_standard_cutout_secmo` metallic
/// chains/jewelry stored as `BC3_UNORM_SRGB`) through a tint palette and its
/// three row indices `[r0, r1, r2]` (`255` = off), matching retail RDNA2
/// `PS_DeferredPedTextured_AlphaClipNC_Tint`: hardware sRGB-to-linear decode
/// on `R/G/B` before direct-UV 3-row palette lookup (`u = srgb_to_linear(G)`,
/// `lerp(..., srgb_to_linear(R))`, `lerp(..., srgb_to_linear(B))`).
///
/// Outputs sRGB RGBA8, preserving `mask` alpha when `keep_alpha` is true.
pub fn bake_tint_3row_srgb(mask: &[u8], pal: &Palette, rows: [u8; 3], keep_alpha: bool) -> Vec<u8> {
    if rows[0] == 255 {
        if keep_alpha {
            return mask.to_vec();
        }
        return mask.chunks_exact(4).flat_map(|px| [px[0], px[1], px[2], 255]).collect();
    }
    let build_lut = |row: u8| -> [[f32; 3]; 256] {
        std::array::from_fn(|g| pal.sample_direct_f(row, srgb_to_linear(g as u8)))
    };
    let lin_lut: [f32; 256] = std::array::from_fn(|v| srgb_to_linear(v as u8));
    let lut0 = build_lut(rows[0]);
    let lut1 = (rows[1] != 255 && rows[1] != rows[0]).then(|| build_lut(rows[1]));
    let lut2 = (rows[2] != 255).then(|| build_lut(rows[2]));
    let mut out = Vec::with_capacity(mask.len());
    for px in mask.chunks_exact(4) {
        let g = px[1] as usize;
        let mut c = lut0[g];
        if let Some(l1) = &lut1 {
            let w = lin_lut[px[0] as usize];
            let c1 = l1[g];
            for k in 0..3 {
                c[k] += (c1[k] - c[k]) * w;
            }
        }
        if let Some(l2) = &lut2 {
            let w = lin_lut[px[2] as usize];
            let c2 = l2[g];
            for k in 0..3 {
                c[k] += (c2[k] - c[k]) * w;
            }
        }
        out.extend_from_slice(&[
            linear_to_srgb(c[0]),
            linear_to_srgb(c[1]),
            linear_to_srgb(c[2]),
            if keep_alpha { px[3] } else { 255 },
        ]);
    }
    out
}

/// Whether an RGBA8 texture is overwhelmingly neutral greyscale on its opaque
/// texels (such as metallic chain/jewelry cutout diffuses authored for runtime
/// `ped_tint_*` palette tinting), rejecting already-coloured sRGB albedos.
pub fn is_neutral_greyscale_mask(rgba: &[u8]) -> bool {
    let mut n = 0usize;
    let mut neutral = 0usize;
    let mut sum_g = 0u64;
    for px in rgba.chunks_exact(4) {
        if px[3] <= 16 {
            continue;
        }
        n += 1;
        let lo = px[0].min(px[1]).min(px[2]);
        let hi = px[0].max(px[1]).max(px[2]);
        if hi - lo <= 18 {
            neutral += 1;
        }
        sum_g += px[1] as u64;
    }
    if n == 0 {
        return false;
    }
    let mean_g = sum_g as f64 / n as f64;
    neutral * 100 >= n * 95 && (16.0..=245.0).contains(&mean_g)
}

/// Colour an animal coat tint-mask texture (`diffusetex`, linear RGBA8) through
/// a tint palette and its three row indices `[r0, r1, r2]` (`255` = off),
/// preserving the mask's alpha channel.
pub fn bake_animal_tint(mask: &[u8], pal: &Palette, rows: [u8; 3]) -> Vec<u8> {
    bake_tint_3row(mask, pal, rows, true)
}

/// Untile a palette texture (Gfx10 `SW_4KB_S`, one mip, 4-byte texels).
pub fn untile(raw: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    Some(Layout::new(Swizzle::S4K, w, h, 1, 4)?.untile(raw, 0))
}

/// Colour a shade map: RGBA8 in, RGBA8 sRGB out (alpha kept opaque). With a
/// palette row, each texel is that row at the texel's G; without one, G as
/// grey.
pub fn bake(shade: &[u8], tint: Option<(&Palette, u8)>) -> Vec<u8> {
    bake_alpha(shade, tint, false)
}

/// Like [`bake`], optionally preserving each input texel's alpha channel (for
/// `ped_standard_muv_cutout*` / `ped_standard_muv_alpha*` when `shade` is
/// `speculartex`, whose alpha carries the cutout / opacity mask).
pub fn bake_alpha(shade: &[u8], tint: Option<(&Palette, u8)>, keep_alpha: bool) -> Vec<u8> {
    let mut lut = [[0u8; 3]; 256];
    for (v, c) in lut.iter_mut().enumerate() {
        *c = match tint {
            Some((p, row)) => p.sample(row, v as u8),
            None => [v as u8; 3],
        };
    }
    shade.chunks_exact(4).flat_map(|t| {
        let c = lut[t[1] as usize];
        [c[0], c[1], c[2], if keep_alpha { t[3] } else { 255 }]
    }).collect()
}

/// The colour words of the wardrobe colour tag (`e60617ae`): 18 names cover
/// 99.5 % of the tagged items. The RGB values are ours (a plain rendering of
/// the word, sRGB), not game data.
pub const COLOUR_WORDS: &[(&str, [u8; 3])] = &[
    ("black", [28, 28, 30]),
    ("blue", [52, 84, 150]),
    ("white", [235, 235, 232]),
    ("brown", [104, 72, 48]),
    ("gold", [201, 162, 74]),
    ("grey", [128, 130, 133]),
    ("khaki", [176, 158, 116]),
    ("red", [170, 36, 40]),
    ("silver", [186, 188, 192]),
    ("navy", [30, 42, 84]),
    ("pink", [224, 140, 168]),
    ("green", [56, 118, 70]),
    ("purple", [110, 62, 140]),
    ("olive", [98, 104, 58]),
    ("yellow", [224, 196, 64]),
    ("orange", [220, 120, 40]),
    ("cream", [236, 226, 198]),
    ("beige", [212, 196, 164]),
];

/// The colour word a tag value names (the joaat of the word in lower case,
/// capitalised or upper case).
pub fn colour_word(h: u32) -> Option<(&'static str, [u8; 3])> {
    COLOUR_WORDS.iter().copied().find(|(w, _)| {
        let cap: String = w[..1].to_ascii_uppercase() + &w[1..];
        [w.to_string(), cap, w.to_ascii_uppercase()].iter().any(|s| crate::names::joaat_exact(s) == h)
    })
}

/// The colour word nearest to an sRGB colour.
pub fn nearest_word(c: [u8; 3]) -> &'static str {
    COLOUR_WORDS.iter().min_by_key(|(_, w)| (0..3).map(|k| (w[k] as i32 - c[k] as i32).pow(2)).sum::<i32>()).map(|x| x.0).unwrap_or("grey")
}

/// The palettes of `textures.rpf` by name hash (cached once successfully
/// loaded; errors are never cached). Falls back to scanning `textures.rpf` in
/// memory when `textures.rpf` has not been indexed yet.
pub fn palettes(game_root: &Path) -> Result<&'static HashMap<u32, Palette>, String> {
    static P: Mutex<Option<&'static HashMap<u32, Palette>>> = Mutex::new(None);
    let mut guard = P.lock().unwrap();
    if let Some(m) = *guard {
        return Ok(m);
    }
    let arc = game_root.join("textures.rpf");
    let entries: Vec<crate::scan::Entry> = match crate::names::work_dir()
        .map(|w| crate::scan::index_path(&w.join("index"), "textures.rpf"))
        .and_then(|ixp| crate::scan::load_index(&ixp).ok())
    {
        Some(ix) => ix.entries.into_iter().filter(|e| e.rtype.as_deref() == Some("txd")).collect(),
        None if arc.is_file() => crate::scan::scan_entries_in_memory(&arc, "textures.rpf")
            .map_err(|e| format!("textures.rpf scan: {e}"))?
            .into_iter()
            .filter(|e| e.kind == crate::classify::Kind::RageObj)
            .collect(),
        None => return Err("textures.rpf not found or indexed".into()),
    };
    let want: HashMap<u32, &str> = NAMES.iter().map(|n| (joaat(n), *n)).collect();
    let mut out = HashMap::new();
    for e in &entries {
        let Ok(sys) = Resource::load_sys(&arc, e) else { continue };
        let hit = |t: &crate::texture::TexInfo| want.contains_key(&joaat(&t.name)) && t.dxgi_format == 29 && t.mips == 1;
        if !crate::texture::find_textures(&sys).iter().any(hit) {
            continue;
        }
        let Ok(r) = Resource::load(&arc, e) else { continue };
        for t in crate::texture::find_textures(&r).iter().filter(|t| hit(t)) {
            let Some(raw) = r.gfx.get(t.data_off as usize..) else { continue };
            if let Some(rgba) = untile(raw, t.width, t.height) {
                out.insert(joaat(&t.name), Palette { w: t.width as usize, h: t.height as usize, rgba });
            }
        }
    }
    if out.is_empty() {
        return Err("no ped tint palettes found in textures.rpf".into());
    }
    let leaked: &'static HashMap<u32, Palette> = Box::leak(Box::new(out));
    *guard = Some(leaked);
    Ok(leaked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_hash_as_the_wardrobe_does() {
        assert_eq!(joaat("ped_tint_generic_clean"), 0xa7c8_d8e0);
        assert_eq!(joaat(DEFAULT_PALETTE), 0x0531_7603);
        assert_eq!(palette_name(0x2071_bb12), Some("ped_tint_vstation_special"));
        assert_eq!(palette_name(1), None);
    }

    #[test]
    fn resolve_skips_inherit_and_unset() {
        let clean = joaat("ped_tint_generic_clean");
        // item inherits (255s), parent sets rows with its own palette
        let t = resolve(&[(1, 0, [255; 3]), (2, clean, [0, 156, 6]), (3, 0, [255; 3])]).unwrap();
        assert_eq!((t.item, t.palette, t.rows, t.default_palette), (2, clean, [0, 156, 6], false));
        // rows without a palette: the default palette
        let t = resolve(&[(1, 0, [19, 19, 19]), (2, clean, [0; 3])]).unwrap();
        assert_eq!((t.item, t.palette, t.default_palette), (1, joaat(DEFAULT_PALETTE), true));
        assert_eq!(t.spec(), "05317603:19.19.19");
        // all unset or inherited: no stored colour
        assert!(resolve(&[(1, clean, [0; 3]), (2, 0, [255; 3])]).is_none());
        // explicit non-placeholder palette with [0, 0, 0] keeps row-0 colour (e.g. black/charcoal)
        let vibrant = joaat("ped_tint_garment_vibrant");
        let zero = resolve(&[(10, vibrant, [0, 0, 0]), (11, clean, [0, 0, 0])]).unwrap();
        assert_eq!((zero.item, zero.palette, zero.rows, zero.default_palette), (10, vibrant, [0, 0, 0], false));
    }

    #[test]
    fn spec_round_trip() {
        assert_eq!(parse_spec("pants_full=05317603:19.1.255"), Ok(("pants_full".into(), 0x0531_7603, [19, 1, 255])));
        assert!(parse_spec("pants_full=05317603:19.1").is_err());
        assert!(parse_spec("pants_full").is_err());
    }

    /// A 64 x 2 palette: row 1 ramps red 0..=53 over the ramp texels.
    fn palette() -> Palette {
        let (w, h) = (64, 2);
        let mut rgba = vec![0u8; w * h * 4];
        for x in 0..w {
            let o = (w + x) * 4;
            rgba[o] = x.clamp(RAMP.0, RAMP.1) as u8 - RAMP.0 as u8;
            rgba[o + 3] = 255;
        }
        Palette { w, h, rgba }
    }

    #[test]
    fn sample_maps_shade_onto_the_ramp() {
        let p = palette();
        assert_eq!(p.sample(1, 0), [0, 0, 0]);
        assert_eq!(p.sample(1, 255), [53, 0, 0]);
        assert_eq!(p.sample(1, 128), [27, 0, 0]);
        // rows past the palette clamp to the last row
        assert_eq!(p.sample(200, 255), [53, 0, 0]);
    }

    #[test]
    fn bake_uses_green_as_shade() {
        let p = palette();
        let shade = [255u8, 255, 64, 127, 255, 0, 90, 0];
        assert_eq!(bake(&shade, Some((&p, 1))), vec![53, 0, 0, 255, 0, 0, 0, 255]);
        assert_eq!(bake(&shade, None), vec![255, 255, 255, 255, 0, 0, 0, 255]);
        // Cutout/alpha shaders preserve speculartex.A instead of forcing 255.
        assert_eq!(bake_alpha(&shade, Some((&p, 1)), true), vec![53, 0, 0, 127, 0, 0, 0, 0]);
        assert_eq!(bake_alpha(&shade, None, true), vec![255, 255, 255, 127, 0, 0, 0, 0]);
    }

    #[test]
    fn untile_places_the_first_texels_of_a_4k_block() {
        // SW_4KB_S, 4-byte texels: x0, x1 are the lowest element bits, then y0.
        let (w, h) = (64u32, 64u32);
        let raw: Vec<u8> = (0..(w * h * 4) as usize).map(|i| (i / 4) as u8).collect();
        let lin = untile(&raw, w, h).unwrap();
        let at = |x: usize, y: usize| lin[(y * w as usize + x) * 4];
        assert_eq!([at(0, 0), at(1, 0), at(2, 0), at(3, 0), at(0, 1)], [0, 1, 2, 3, 4]);
    }

    #[test]
    fn bake_animal_tint_follows_r0_r1_r2_order() {
        // 4 x 3 palette: row 0 = pure red, row 1 = pure green, row 2 = pure blue (constant across u)
        // except texel 3 of row 0 is white to verify direct u = G sampling past RAMP.1.
        let (w, h) = (4, 3);
        let mut rgba = vec![0u8; w * h * 4];
        for x in 0..w {
            let o0 = x * 4;
            rgba[o0..o0 + 4].copy_from_slice(&[255, 0, 0, 255]);
            let o1 = (w + x) * 4;
            rgba[o1..o1 + 4].copy_from_slice(&[0, 255, 0, 255]);
            let o2 = (2 * w + x) * 4;
            rgba[o2..o2 + 4].copy_from_slice(&[0, 0, 255, 255]);
        }
        rgba[3 * 4..3 * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
        let p = Palette { w, h, rgba };

        // 5 pixels:
        // 0: R=0,   G=0,   B=0,   A=200 -> row 0 at u=0 (red, alpha preserved)
        // 1: R=255, G=0,   B=0,   A=255 -> row 1 (green)
        // 2: R=0,   G=0,   B=255, A=128 -> row 2 (blue, alpha preserved)
        // 3: R=255, G=0,   B=255, A=255 -> r2 lerps after r1, so row 2 wins (blue)
        // 4: R=0,   G=255, B=0,   A=255 -> row 0 at u=1 hits rightmost texel (white)
        let mask = [
            0, 0, 0, 200,
            255, 0, 0, 255,
            0, 0, 255, 128,
            255, 0, 255, 255,
            0, 255, 0, 255,
        ];
        assert_eq!(
            bake_animal_tint(&mask, &p, [0, 1, 2]),
            vec![
                255, 0, 0, 200,
                0, 255, 0, 255,
                0, 0, 255, 128,
                0, 0, 255, 255,
                255, 255, 255, 255,
            ]
        );
        // r0 == 255 skips all tinting
        assert_eq!(bake_animal_tint(&mask, &p, [255, 1, 2]), mask.to_vec());
    }

    #[test]
    fn bake_tint_3row_srgb_decodes_srgb_before_palette_lookup_and_detects_greyscale() {
        // 64 x 1 palette: texels 0..56 are saturated gold [212, 170, 50],
        // texels 56..64 are neutral grey [180, 180, 180] (matching retail palette tail).
        let (w, h) = (64, 1);
        let mut rgba = vec![0u8; w * h * 4];
        for x in 0..w {
            let o = x * 4;
            if x < 56 {
                rgba[o..o + 4].copy_from_slice(&[212, 170, 50, 255]);
            } else {
                rgba[o..o + 4].copy_from_slice(&[180, 180, 180, 255]);
            }
        }
        let pal = Palette { w, h, rgba };
        // sRGB G=235 -> raw 0.922 (would overshoot into grey tail x=59),
        // whereas hardware srgb_to_linear(235) = 0.831 -> x=53.2 (stays saturated gold!).
        let chain_px = [235u8, 235, 235, 180, 173, 173, 174, 255];
        assert!(is_neutral_greyscale_mask(&chain_px));
        let out = bake_tint_3row_srgb(&chain_px, &pal, [0, 0, 0], true);
        assert_eq!(&out[0..4], &[212, 170, 50, 180]); // alpha preserved + saturated gold
        assert_eq!(&out[4..8], &[212, 170, 50, 255]);
        // Coloured sRGB diffuse is rejected by `is_neutral_greyscale_mask`.
        let coloured = [220u8, 40, 30, 255, 200, 50, 40, 255];
        assert!(!is_neutral_greyscale_mask(&coloured));
    }
}
