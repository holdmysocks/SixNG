//! Vehicle liveries as data: which stickers a brand puts where.
//!
//! A livery is a "brand": a vehicle variation record (`fc1c7000`) such as
//! `BENSON_BRAND_BAUMHARDERDAIRY`. Like any variation it gives slots with
//! weighted part options and can build on parent variations (`03ae1cb0`).
//! Some of its parts list **sticker entries** (`86cdf3df`) in their
//! modifier list (`61e1e572`). An entry names
//!
//! - a sticker record (`ed9cf5df`, vehicle library): a texture by its
//!   64-bit id in the vehicle texture stores, colours, an aspect class;
//! - a layout group and a layout in it (one PSO file of data.rpf, structs
//!   `b0dd20cb` and `e2d9c73a`): the sticker zones it covers, a position, a
//!   size, a rotation in degrees and the UV set to use.
//!
//! A vertex's sticker zone is the fourth byte of the mesh's second colour
//! stream (GLB `_COLOR1`). The two-layer vehicle shader draws a sticker
//! where its transformed UV is between 0 and 1; the size acts as a scale
//! (a larger number is a smaller sticker).
//!
//! Where a sticker lands (`game_uv`, read from the game's packer, rva
//! 0x37766a0 at 0x3777c97): the shader's transform is a 3 x 3 matrix
//! applied to the mesh UV as a row vector, built as: translate by the
//! layout's position, rotate about (0.5, 0.5) by its rotation, scale about
//! (0.5, 0.5) by its size divided by a random factor from the sticker
//! record. The shader draws where the result is between 0 and 1. The
//! layout's UV mode k (1..4) picks the mesh's UV set k - 1 (the paint
//! shader reads the record's first byte at 00d78-00dcc); most use the
//! third set. A layout names zones only; on a vehicle built from parts they
//! may lie on a fitted part (the Benson's box) rather than the body.
//!
//! A slot can have several options, each with a probability (percent): the
//! game fits one, so their stickers are alternatives, not layers. The Rhode
//! police brand inherits a slot of six decal sets at 16.7 % each.
//!
//! Not decoded: what `Location` hash names map to beyond `body_all` and their
//! zone sets, and which world spawn/scenario tables supply the runtime tag set
//! checked against `fc1c7000.b6b97572` (`Required` / `Blocked`, e.g. `police`,
//! `coastguard`) and `51019114.presetTags`.

use crate::meta7a::{self, Meta};
use crate::resource::Resource;
use anyhow::Result;
use rayon::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const VARIATION: u32 = 0xfc1c_7000;
const OWNER: u32 = 0xfb1f_80ff;
const PARENTS: u32 = 0x03ae_1cb0;
const PART: u32 = 0x0cae_f606;
const PART_LIST: u32 = 0x61e1_e572;
const ENTRY: u32 = 0x86cd_f3df;
/// `preset`: layout group name hash in `data.rpf` (`b0dd20cb.Name`).
const ENTRY_PRESET: u32 = 0xb13f_2c2f;
/// Layout `Location` hash (`1903684e`), matching `e2d9c73a.Location` (e.g.
/// `0xb10dceb2` body livery, `0xd78d6374` van side/rear doors, `0xb0d77743`
/// random bumper/window sticker packs).
const ENTRY_LOCATION: u32 = 0x1903_684e;
/// `singleSticker`: entry bool routing the sticker to the primary single slot.
const ENTRY_SINGLE_STICKER: u32 = 0xb407_fdaa;
/// `stickerPack`: sticker pack hash for random multi-sticker entries
/// (`singleSticker: false`, `sticker: 0`, `layout: 0`).
const ENTRY_STICKER_PACK: u32 = 0x9887_498b;
/// Placement probability (`a9eff306`, e.g. `0.25`) for `stickerPack` entries.
const ENTRY_PROBABILITY: u32 = 0xa9ef_f306;
/// Full-body vehicle wrap / livery modifier (`44cc9d8c`): references a
/// per-vehicle (`b07176ab`) or shared (`d62c0436`) wrap data record via
/// `data` (`5eb5e655`), plus `preset` (`b13f2c2f`), `layout` (`2f19c989`),
/// and `layer` (`b5317599`).
const WRAP_ENTRY: u32 = 0x44cc_9d8c;
const WRAP_DATA: u32 = 0x5eb5_e655;
const WRAP_DATA_VEH: u32 = 0xb071_76ab;
const WRAP_DATA_SHARED: u32 = 0xd62c_0436;
/// Layer 0 mask / tiled pattern texture (64-bit id; R 0..128 = opacity, B>>4 = slot 0..15).
const WRAP_MASK0: u32 = 0x4363_c5d0;
/// Layer 1 body mask texture (64-bit id; R 128..255 = opacity, B>>4 = slot 16..31).
const WRAP_MASK1: u32 = 0x8aa8_268c;
/// Layer 0 & Layer 1 mask tiling floats on `b07176ab`/`d62c0436`.
const WRAP_MASK0_TILING: u32 = 0x8e53_dd5e;
const WRAP_MASK1_TILING: u32 = 0x523d_6730;
/// Base/transparent slot bitmask on `b07176ab`/`d62c0436`.
const WRAP_BASE_MASK: u32 = 0x3b97_f9da;
/// 32-bit per-slot bitmask on `b07176ab`/`d62c0436` enabling the G-channel
/// 3-stop material gradient (`liveryMaterials` @ G=0, `984cb76a` @ G=128,
/// `877c2010` @ G=255) and base-mask overlay rendering when `diffuseTexture` is absent.
const WRAP_ENABLE_GRADIENT: u32 = 0x75c3_4d79;
/// Secondary (`G = 255`, `877c2010`) and mid/tertiary (`G = 128`, `984cb76a`)
/// 32-slot `825d57ab` material arrays on `b07176ab`/`d62c0436`.
const WRAP_PALETTE_HI: u32 = 0x877c_2010;
const WRAP_PALETTE_MID: u32 = 0x984c_b76a;
/// Library colour record (`f1379639`) and tint record (`ef71c095`) for resolving
/// `825d57ab.albedoPalette` hashes to linear-stored ABGR colours.
const COLOUR_REC: u32 = 0xf137_9639;
const TINT_REC: u32 = 0xef71_c095;
const COLOUR_FIELD: u32 = 0x5bdc_13e3;
const STICKER: u32 = 0xed9c_f5df;
const STICKER_TEXTURE: u32 = 0x3950_a760;
/// Material / roughness-metallic-AO texture (64-bit id in the vehicle texture
/// stores; e.g. `5a4425faa49252f3` is a 4x4 default).
const STICKER_MAT_TEXTURE: u32 = 0xaa79_df8a;
/// Tangent-space normal map texture (64-bit id in the vehicle texture stores,
/// used on embossed vehicle badges).
const STICKER_NORMAL_TEXTURE: u32 = 0xb35f_9888;
/// `sizeCategory` (exact camelCase joaat, 0..4, matching layout `SizeCategory`).
const STICKER_SIZE_CATEGORY: u32 = 0x718a_6bbb;
/// Sticker surface/finish class (`a0261f91`, 0..2, matching layout `80c88a97`:
/// 0 = standard paint/vinyl decal, 1 = raised/metallic/emblem badge,
/// 2 = surface wear/scuff/crack overlay).
const STICKER_FINISH: u32 = 0xa026_1f91;
/// Sticker pack definition record (`4ac0906e`): maps a `stickerPack` hash
/// (`name`) to its pool of `ed9cf5df` sticker hashes (`ca4ad6f8`).
const STICKER_PACK_REC: u32 = 0x4ac0_906e;
const STICKER_PACK_ITEMS: u32 = 0xca4a_d6f8;
/// Variation tag filter (`b6b97572`, struct `afed70fd`: `Required` / `Blocked`
/// tag hashes such as `police` `79fbb0c5` and `coastguard` `f0e46aee`).
const VAR_TAGS: u32 = 0xb6b9_7572;
/// `colorRed`, `colorGreen`, `colorBlue` (hashed with their capitals): the
/// colours of the texture's red, green and blue mask channels.
const STICKER_COLOURS: [u32; 3] = [0x9b5d_cd73, 0xb575_2ae0, 0x9e67_9616];
/// A fourth colour (`9dbbd803`, packed at +0x3c of the 64-byte GPU record
/// beside `glassAlpha` and `backsideAlpha`): light grey (`ffd9e0e5`) on most
/// stickers and dark charcoal on tinted rear-window decals (backside colour on
/// glass).
const STICKER_OTHER_COLOUR: u32 = 0x9dbb_d803;
/// True on the records whose texture is a three-channel colour mask (an
/// opaque picture whose red, green and blue are the cover of `colorRed`,
/// `colorGreen` and `colorBlue`); false on pictures with colours and an
/// alpha channel of their own.
const STICKER_MASK: u32 = 0x54ec_9205;
/// `emissiveRed`, `emissiveGreen`, `emissiveBlue` (packed as 3x f16 at +0x20).
const STICKER_EMISSIVE: [u32; 3] = [0x6486_dfb5, 0xf491_c702, 0x9630_d3f2];
/// `retroRed`, `retroGreen`, `retroBlue` (packed as 3x f16 at +0x10):
/// retro-reflective strength per mask channel.
const STICKER_RETRO: [u32; 3] = [0xd1d6_91e1, 0xf642_55a6, 0xa86b_0450];
/// `glassAlpha` (+0x3c -> GPU record +0x34) and `backsideAlpha` (+0x3e -> +0x38).
const STICKER_GLASS_ALPHA: u32 = 0x9e3b_a458;
const STICKER_BACKSIDE_ALPHA: u32 = 0xfeb2_332a;
/// `layer` (u8, 0..3; packed into byte 1 of GPU record +0x00): draw-order
/// layer (0 = underlay/stripes, 1 = normal, 2-3 = top overlay).
const STICKER_LAYER: u32 = 0xb531_7599;
const GROUP: u32 = 0xb0dd_20cb;
const GROUP_LAYOUTS: u32 = 0xc19c_0de4;
/// The list of groups in the layout file's root record.
const ROOT_GROUPS: u32 = 0x3274_d53f;
/// `Indices`: sticker zone ids the layout covers.
const LAYOUT_ZONES: u32 = 0x20b7_57b6;
/// `TranslationX`, `TranslationY`.
const LAYOUT_POS: [u32; 2] = [0x26ba_b388, 0x79dd_59cc];
/// `ScaleX` (+0xc, U scale) and `ScaleY` (+0xe, V scale).
const LAYOUT_SIZE: [u32; 2] = [0x9d2f_f2b1, 0x8eed_562c];
/// `minRandomScale` (+0x38) and `randomRotation` (+0x3a): the size is divided
/// by lerp(`minRandomScale`, 1, r) and the rotation moves by up to
/// `randomRotation` degrees either way, r drawn per vehicle.
const STICKER_SCALE_LO: u32 = 0x9a8a_7565;
const STICKER_TURN: u32 = 0x27cf_98d0;
/// `AspectRatio`.
const LAYOUT_ASPECT: u32 = 0x041e_bd1d;
/// `UVSet` (1..4 -> mesh UV set k - 1).
const LAYOUT_UV: u32 = 0x4d76_3aa5;
/// `80c88a97` (0..2, packed into byte 0 of GPU record +0x00; pairs with
/// sticker `a0261f91`: 0 = standard decal, 1 = raised/emblem badge,
/// 2 = surface wear/scuff/crack overlay) and `SizeCategory` (`9f8b8007`, 0..4,
/// matching sticker `sizeCategory` `718a6bbb`).
const LAYOUT_OTHER: [u32; 2] = [0x80c8_8a97, 0x9f8b_8007];

fn get<'v>(v: &'v Value, h: u32) -> Option<&'v Value> {
    v.get(meta7a::field_name(h))
}

fn named<'v>(v: &'v Value, name: &str) -> Option<&'v Value> {
    get(v, meta7a::joaat(name))
}

/// A field of the layout file: its field names are hashed with their
/// capitals (`Name`, `Location`, `Rotation`), unlike the meta resources'.
fn cased<'v>(v: &'v Value, name: &str) -> Option<&'v Value> {
    get(v, crate::names::joaat_exact(name)).or_else(|| named(v, name))
}

fn u(v: Option<&Value>) -> u32 {
    v.and_then(|x| x.as_u64()).unwrap_or(0) as u32
}

fn list(v: Option<&Value>) -> Vec<u32> {
    v.and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64().map(|x| x as u32)).collect()).unwrap_or_default()
}

fn hex(h: u32) -> String {
    format!("{h:08x}")
}

fn name_of(h: u32) -> Option<String> {
    crate::names::all(h).into_iter().next().map(|x| x.0)
}

/// One resource's records: variations, part modifier lists, sticker
/// entries, sticker records, sticker packs, full-body wrap entries/data,
/// and colour palette records, by name.
#[derive(Default)]
struct Records {
    variations: Vec<Value>,
    parts: HashMap<u32, Vec<u32>>,
    entries: HashMap<u32, Value>,
    stickers: HashMap<u32, Value>,
    sticker_packs: HashMap<u32, Vec<u32>>,
    wrap_entries: HashMap<u32, Value>,
    wrap_data: HashMap<u32, Value>,
    colours: HashMap<u32, u32>,
}

fn records(m: &Meta) -> Records {
    let dump = |h: u32, depth: u32| m.objects(h).into_iter().filter_map(|o| m.object(h, o, depth)).collect::<Vec<_>>();
    let by_name = |h: u32, depth: u32| dump(h, depth).into_iter().map(|v| (u(named(&v, "name")), v)).collect::<HashMap<u32, Value>>();
    let mut wrap_data = by_name(WRAP_DATA_VEH, 2);
    for (k, v) in by_name(WRAP_DATA_SHARED, 2) {
        wrap_data.entry(k).or_insert(v);
    }
    let mut colours = HashMap::new();
    for h in [COLOUR_REC, TINT_REC] {
        for v in dump(h, 0) {
            let k = u(named(&v, "name"));
            let c = u(get(&v, COLOUR_FIELD));
            if k != 0 && (c & 0x00ff_ffff) != 0 {
                colours.entry(k).or_insert(c);
            }
        }
    }
    Records {
        variations: dump(VARIATION, 3),
        parts: dump(PART, 0).iter().map(|p| (u(named(p, "name")), list(get(p, PART_LIST)))).filter(|(_, l)| !l.is_empty()).collect(),
        entries: by_name(ENTRY, 0),
        stickers: by_name(STICKER, 0),
        sticker_packs: dump(STICKER_PACK_REC, 0).iter().map(|p| (u(named(p, "name")), list(get(p, STICKER_PACK_ITEMS)))).filter(|(k, l)| *k != 0 && !l.is_empty()).collect(),
        wrap_entries: by_name(WRAP_ENTRY, 0),
        wrap_data,
        colours,
    }
}

fn metas(ws: &crate::export::Workspace, archive: &str) -> Result<Vec<Records>> {
    let a = ws.resolve(archive)?;
    let ix = ws.load_index(&a)?;
    Ok(ix
        .entries
        .par_iter()
        .filter(|e| e.kind == crate::classify::Kind::Resource && e.sub == "7a")
        .filter_map(|e| {
            let r = Resource::load_sys(&a.path, e).ok()?;
            let m = Meta::parse(&r)?;
            let has = |h: u32| m.structs.contains_key(&h);
            (has(VARIATION)
                || has(ENTRY)
                || has(STICKER)
                || has(STICKER_PACK_REC)
                || has(WRAP_ENTRY)
                || has(WRAP_DATA_VEH)
                || has(WRAP_DATA_SHARED)
                || has(COLOUR_REC)
                || has(TINT_REC))
            .then(|| records(&m))
        })
        .collect())
}

/// The layout groups of data.rpf: group name -> layout name -> layout.
fn layouts(ws: &crate::export::Workspace) -> Result<HashMap<u32, HashMap<u32, Value>>> {
    let a = ws.resolve("data")?;
    let ix = ws.load_index(&a)?;
    let found: Vec<Vec<Value>> = ix
        .entries
        .par_iter()
        .filter(|e| e.kind == crate::classify::Kind::Pso)
        .filter_map(|e| {
            let p = crate::pso::parse(&crate::scan::read_entry(&a.path, e).ok()?)?;
            if !p.structs.contains_key(&GROUP) {
                return None;
            }
            let m = p.meta();
            // the groups are the elements of the root record's list
            let roots: Vec<u32> = p.structs.iter().filter(|(_, sd)| sd.members.iter().any(|x| x.hash == ROOT_GROUPS)).map(|(h, _)| *h).collect();
            let mut groups = Vec::new();
            for &h in &roots {
                for o in m.objects(h) {
                    if let Some(r) = m.object(h, o, 4) {
                        groups.extend(get(&r, ROOT_GROUPS).and_then(|x| x.as_array()).cloned().unwrap_or_default());
                    }
                }
            }
            Some(groups)
        })
        .collect();
    let mut out: HashMap<u32, HashMap<u32, Value>> = HashMap::new();
    for g in found.into_iter().flatten() {
        let e = out.entry(u(cased(&g, "Name"))).or_default();
        for l in get(&g, GROUP_LAYOUTS).and_then(|x| x.as_array()).into_iter().flatten() {
            e.entry(u(cased(l, "Name"))).or_insert_with(|| l.clone());
        }
    }
    Ok(out)
}

/// Known layout `Location` names (lowercase joaat).
pub fn location_name(h: u32) -> Option<&'static str> {
    match h {
        0x820d_5550 => Some("body_all"),
        _ => None,
    }
}

fn layout_json(l: &Value) -> Value {
    let f = |h: u32| get(l, h).and_then(|x| x.as_f64()).unwrap_or(0.0);
    let loc = u(cased(l, "Location"));
    json!({
        "zones": list(get(l, LAYOUT_ZONES)),
        "position": [f(LAYOUT_POS[0]), f(LAYOUT_POS[1])],
        "size": [f(LAYOUT_SIZE[0]), f(LAYOUT_SIZE[1])],
        "rotation": cased(l, "Rotation").and_then(|x| x.as_f64()).unwrap_or(0.0),
        "uv_mode": u(get(l, LAYOUT_UV)),
        "aspect": u(get(l, LAYOUT_ASPECT)),
        "location": hex(loc),
        "location_name": location_name(loc),
        "other": [u(get(l, LAYOUT_OTHER[0])), u(get(l, LAYOUT_OTHER[1]))],
    })
}

/// The game's UV transform of a placed sticker: (a, b, c, d, ou, ov), the
/// shader drawing it where u = U*a + V*b + ou and v = U*c + V*d + ov lie
/// in 0..1 (U, V: the mesh UV of the layout's set). `r`: the game's
/// per-vehicle random draws (0..1) for the scale and the turn; 0.5 is the
/// middle of both ranges (no turn).
pub fn game_uv(pos: [f32; 2], size: [f32; 2], degrees: f32, scale_lo: f32, turn: f32, r: [f32; 2]) -> [f32; 6] {
    let k = scale_lo + (1.0 - scale_lo) * r[0];
    let (sx, sy) = (size[0] / k, size[1] / k);
    let a = (degrees + turn * (2.0 * r[1] - 1.0)).to_radians();
    let (s, c) = a.sin_cos();
    let (px, py) = (pos[0] - 0.5, pos[1] - 0.5);
    [sx * c, -sx * s, sy * s, sy * c, sx * (c * px - s * py) + 0.5, sy * (s * px + c * py) + 0.5]
}

/// A texture id as stored in a sticker record (hex, with or without `0x`).
pub fn parse_texture_id(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
}

/// Every sticker record of the vehicle library and the vehicle packs, one
/// entry per record name: `sticker` (name hash), `name` (when the game's
/// name list has it), `texture` (64-bit id in the vehicle texture stores),
/// `colours` (the record's `colorRed`, `colorGreen` and `colorBlue`, ARGB
/// as stored), `mask` (the picture is a colour mask: its red, green and
/// blue each take one of the colours), `aspect` and `record` (the record's
/// fields as read).
/// Sorted by name, records without a name last.
pub fn sticker_list(ws: &crate::export::Workspace) -> Result<Vec<Value>> {
    let mut seen: BTreeMap<u32, Value> = BTreeMap::new();
    for r in metas(ws, "data")?.iter().chain(metas(ws, "packs")?.iter()) {
        for (k, s) in &r.stickers {
            seen.entry(*k).or_insert_with(|| {
                json!({
                    "sticker": hex(*k),
                    "name": name_of(*k),
                    "texture": get(s, STICKER_TEXTURE).and_then(|x| x.as_str()),
                    "colours": STICKER_COLOURS.iter().map(|h| hex(u(get(s, *h)))).collect::<Vec<_>>(),
                    "mask": get(s, STICKER_MASK).and_then(|x| x.as_bool()).unwrap_or(false),
                    "aspect": u(cased(s, "aspectRatio")),
                    "record": s,
                })
            });
        }
    }
    let mut out: Vec<Value> = seen.into_values().collect();
    out.sort_by(|a, b| (a["name"].is_null(), a["name"].as_str(), a["sticker"].as_str()).cmp(&(b["name"].is_null(), b["name"].as_str(), b["sticker"].as_str())));
    Ok(out)
}

/// Decode one sticker texture, by its 64-bit id, from the texture stores to
/// `<dir>/<id as 16 hex digits>.png`. A file that is there is kept, so `dir`
/// works as a cache. Returns the file and the picture's size.
pub fn sticker_png(game: &std::path::Path, id: u64, dir: &std::path::Path) -> Result<(std::path::PathBuf, [u32; 2])> {
    let (store, t) = crate::ttpf::global(game).get(id).ok_or_else(|| anyhow::anyhow!("texture {id:016x} is in no texture store"))?;
    let (p, st) = crate::ttpf::write_png(store, t, dir, false)?;
    Ok((p, [st.width, st.height]))
}

/// Write `<out>/vehicles/stickers.json` (the sticker list) and, with
/// `textures`, every sticker texture as `<out>/vehicles/stickers/<id>.png`.
/// `only`: a filter on the sticker's name or name hash.
pub fn export_stickers(ws: &crate::export::Workspace, out: &std::path::Path, textures: bool, only: Option<&regex::Regex>) -> Result<Value> {
    let mut list = sticker_list(ws)?;
    if let Some(re) = only {
        list.retain(|s| re.is_match(s["name"].as_str().unwrap_or("")) || re.is_match(s["sticker"].as_str().unwrap_or("")) || re.is_match(s["texture"].as_str().unwrap_or("")));
    }
    let dir = out.join("vehicles");
    std::fs::create_dir_all(&dir)?;
    let mut ids: Vec<u64> = list.iter().filter_map(|s| parse_texture_id(s["texture"].as_str()?)).filter(|id| *id != 0).collect();
    ids.sort_unstable();
    ids.dedup();
    let (mut written, mut failed) = (0usize, Vec::new());
    if textures {
        let tdir = dir.join("stickers");
        let res: Vec<(u64, Result<[u32; 2]>)> = ids.par_iter().map(|id| (*id, sticker_png(&ws.game, *id, &tdir).map(|r| r.1))).collect();
        let sizes: HashMap<u64, [u32; 2]> = res.iter().filter_map(|(id, r)| r.as_ref().ok().map(|s| (*id, *s))).collect();
        written = sizes.len();
        failed = res.iter().filter_map(|(id, r)| r.as_ref().err().map(|e| json!({"texture": format!("{id:016x}"), "error": format!("{e:#}")}))).collect();
        for s in &mut list {
            if let Some(sz) = s["texture"].as_str().and_then(parse_texture_id).and_then(|id| sizes.get(&id)) {
                s["size"] = json!(sz);
                s["png"] = json!(format!("stickers/{:016x}.png", parse_texture_id(s["texture"].as_str().unwrap_or("")).unwrap_or(0)));
            }
        }
    }
    let stats = json!({"stickers": list.len(), "named": list.iter().filter(|s| s["name"].is_string()).count(), "textures": ids.len(), "written": written, "failed": failed.len()});
    let doc = json!({
        "format": 1,
        "note": "Sticker records of the vehicle library and packs. texture = 64-bit id in the vehicle texture stores (data/ttdb/vehicles); colours = colorRed, colorGreen, colorBlue (ARGB as stored); mask = the picture is an opaque three-channel colour mask (red, green and blue are the cover of the three colours), else a picture with its own colours and alpha; aspect = the record's aspect class; record = the record's fields as read. png and size are set when the textures were written.",
        "stats": stats,
        "failed": failed,
        "stickers": list,
    });
    crate::atomic::write(dir.join("stickers.json"), serde_json::to_vec(&doc)?)?;
    Ok(stats)
}

fn nonzero_tex(v: Option<&Value>, h: u32) -> Option<&str> {
    v.and_then(|s| get(s, h)).and_then(|x| x.as_str()).filter(|t| parse_texture_id(t).is_some_and(|id| id != 0))
}

fn var_tags_json(v: &Value) -> Option<Value> {
    let t = get(v, VAR_TAGS)?;
    let req = list(cased(t, "Required"));
    let blk = list(cased(t, "Blocked"));
    if req.is_empty() && blk.is_empty() {
        return None;
    }
    let fmt = |xs: Vec<u32>| -> Vec<Value> { xs.into_iter().map(|h| name_of(h).map_or_else(|| json!(hex(h)), |n| json!(n))).collect() };
    Some(json!({"required": fmt(req), "blocked": fmt(blk)}))
}

fn collect_liveries(library: &[Records], packs: &[Records], groups: &HashMap<u32, HashMap<u32, Value>>, models: &HashMap<u32, String>) -> (BTreeMap<String, Vec<Value>>, [usize; 3]) {
    // Combined fallback tables across both `data.rpf` (`library`) and every
    // `packs.rpf` meta resource: a variation in one pack frequently references
    // parent variations, parts, sticker entries, sticker records (`ed9cf5df`),
    // or sticker packs (`4ac0906e`) defined in a different pack resource.
    let mut all_var: HashMap<u32, &Value> = HashMap::new();
    let mut all_parts: HashMap<u32, &Vec<u32>> = HashMap::new();
    let mut all_entries: HashMap<u32, &Value> = HashMap::new();
    let mut all_stickers: HashMap<u32, &Value> = HashMap::new();
    let mut all_packs: HashMap<u32, &Vec<u32>> = HashMap::new();
    for r in library.iter().chain(packs.iter()) {
        all_var.extend(r.variations.iter().map(|v| (u(named(v, "name")), v)));
        all_parts.extend(r.parts.iter().map(|(k, v)| (*k, v)));
        all_entries.extend(r.entries.iter().map(|(k, v)| (*k, v)));
        all_stickers.extend(r.stickers.iter().map(|(k, v)| (*k, v)));
        all_packs.extend(r.sticker_packs.iter().map(|(k, v)| (*k, v)));
    }
    let mut vehicles: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for r in packs {
        let own: HashMap<u32, &Value> = r.variations.iter().map(|v| (u(named(v, "name")), v)).collect();
        for v in &r.variations {
            let owner = u(get(v, OWNER));
            if owner == 0 {
                continue;
            }
            // the variation's parts: its parents' first (a slot of the
            // child replaces the parent's), then its own
            let mut chain: Vec<&Value> = Vec::new();
            let mut todo = vec![v];
            while let Some(x) = todo.pop().filter(|_| chain.len() < 16) {
                chain.push(x);
                todo.extend(list(get(x, PARENTS)).iter().filter_map(|p| own.get(p).or_else(|| all_var.get(p)).copied()));
            }
            // slot -> its options (part, probability in percent)
            let mut slots: BTreeMap<u32, Vec<(u32, f64)>> = BTreeMap::new();
            for x in chain.iter().rev() {
                for s in named(x, "slots").and_then(|s| s.as_array()).into_iter().flatten() {
                    let mods: Vec<(u32, f64)> = named(s, "options").and_then(|o| o.as_array()).into_iter().flatten().map(|o| (u(named(o, "mod")), named(o, "probability").and_then(|p| p.as_f64()).unwrap_or(100.0))).collect();
                    slots.insert(u(named(s, "slot")), mods);
                }
            }
            let mut placed: Vec<Value> = Vec::new();
            for (slot, options) in &slots {
                for (option, (part, probability)) in options.iter().enumerate() {
                    let Some(mods) = r.parts.get(part).or_else(|| all_parts.get(part).copied()) else { continue };
                    for e in mods.iter().filter_map(|m| r.entries.get(m).or_else(|| all_entries.get(m).copied())) {
                        let (sticker, group, layout) = (u(named(e, "sticker")), u(get(e, ENTRY_PRESET)), u(named(e, "layout")));
                        let entry_location = u(get(e, ENTRY_LOCATION));
                        let sticker_pack = u(get(e, ENTRY_STICKER_PACK));
                        let pack_prob = get(e, ENTRY_PROBABILITY).and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let pack_stickers = (sticker_pack != 0).then(|| r.sticker_packs.get(&sticker_pack).or_else(|| all_packs.get(&sticker_pack).copied()).map(|xs| xs.iter().map(|x| hex(*x)).collect::<Vec<_>>())).flatten();
                        let s = r.stickers.get(&sticker).or_else(|| all_stickers.get(&sticker).copied());
                        let l = groups.get(&group).and_then(|g| g.get(&layout));
                        let f = |v: Option<&Value>, h: u32| v.and_then(|v| get(v, h)).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
                        let uv = l.map(|l| {
                            let lo = s.and_then(|s| get(s, STICKER_SCALE_LO)).and_then(|x| x.as_f64()).unwrap_or(1.0) as f32;
                            let deg = cased(l, "Rotation").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
                            game_uv([f(Some(l), LAYOUT_POS[0]), f(Some(l), LAYOUT_POS[1])], [f(Some(l), LAYOUT_SIZE[0]), f(Some(l), LAYOUT_SIZE[1])], deg, lo, f(s, STICKER_TURN), [0.5, 0.5])
                        });
                        placed.push(json!({
                            "part": hex(*part),
                            "slot": hex(*slot),
                            "option": option,
                            "options": options.len(),
                            "probability": probability,
                            "single_sticker": get(e, ENTRY_SINGLE_STICKER).and_then(|x| x.as_bool()).unwrap_or(false),
                            "entry_location": (entry_location != 0).then(|| hex(entry_location)),
                            "sticker_pack": (sticker_pack != 0).then(|| hex(sticker_pack)),
                            "pack_stickers": pack_stickers,
                            "pack_probability": (pack_prob > 0.0).then_some(pack_prob),
                            "sticker": hex(sticker),
                            "texture": s.and_then(|s| get(s, STICKER_TEXTURE)).and_then(|x| x.as_str()),
                            "material_texture": nonzero_tex(s, STICKER_MAT_TEXTURE),
                            "normal_texture": nonzero_tex(s, STICKER_NORMAL_TEXTURE),
                            "colours": s.map(|s| STICKER_COLOURS.iter().map(|h| hex(u(get(s, *h)))).collect::<Vec<_>>()),
                            "other_colour": s.map(|s| hex(u(get(s, STICKER_OTHER_COLOUR)))),
                            "layer": s.and_then(|s| get(s, STICKER_LAYER)).and_then(|x| x.as_u64()).unwrap_or(1),
                            "finish_type": s.and_then(|s| get(s, STICKER_FINISH)).and_then(|x| x.as_u64()),
                            "size_category": s.and_then(|s| get(s, STICKER_SIZE_CATEGORY)).and_then(|x| x.as_u64()),
                            "usage": s.and_then(|s| named(s, "usage")).and_then(|x| x.as_u64()),
                            "emissive": s.map(|s| STICKER_EMISSIVE.iter().map(|h| f(Some(s), *h)).collect::<Vec<_>>()),
                            "retro": s.map(|s| STICKER_RETRO.iter().map(|h| f(Some(s), *h)).collect::<Vec<_>>()),
                            "glass_alpha": s.and_then(|s| get(s, STICKER_GLASS_ALPHA)).and_then(|x| x.as_f64()).unwrap_or(1.0),
                            "backside_alpha": s.and_then(|s| get(s, STICKER_BACKSIDE_ALPHA)).and_then(|x| x.as_f64()).unwrap_or(1.0),
                            "group": hex(group),
                            "layout_name": hex(layout),
                            "layout": l.map(layout_json),
                            "mask": s.and_then(|s| get(s, STICKER_MASK)).and_then(|x| x.as_bool()),
                            "scale_lo": s.and_then(|s| get(s, STICKER_SCALE_LO)).and_then(|x| x.as_f64()),
                            "turn": s.and_then(|s| get(s, STICKER_TURN)).and_then(|x| x.as_f64()),
                            "uv": uv,
                        }));
                    }
                }
            }
            if placed.is_empty() {
                continue;
            }
            let name = u(named(v, "name"));
            let model = models.get(&owner).cloned().unwrap_or_else(|| hex(owner));
            let mut brand = json!({"brand": hex(name), "name": name_of(name), "stickers": placed});
            if let Some(tags) = var_tags_json(v) {
                brand["tags"] = tags;
            }
            vehicles.entry(model).or_default().push(brand);
        }
    }
    for b in vehicles.values_mut() {
        b.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()).then(a["brand"].as_str().cmp(&b["brand"].as_str())));
        b.dedup_by(|a, b| a["brand"] == b["brand"]);
    }
    (vehicles, [groups.len(), groups.values().map(|g| g.len()).sum::<usize>(), all_stickers.len()])
}

/// Per vehicle its brands, each with the stickers it places (see `build`),
/// and the counts of layout groups, layouts and sticker records read.
/// `models`: joaat -> model name; a vehicle not in it is keyed by its
/// name hash (8 hex digits).
pub fn liveries(ws: &crate::export::Workspace, models: &HashMap<u32, String>) -> Result<(BTreeMap<String, Vec<Value>>, [usize; 3])> {
    let library = metas(ws, "data")?;
    let packs = metas(ws, "packs")?;
    let groups = layouts(ws)?;
    Ok(collect_liveries(&library, &packs, &groups, models))
}

/// Convert a linear-stored ABGR vehicle colour (`f1379639.colour`, red in low
/// byte) to an sRGB `[r, g, b]` triple.
fn linear_abgr_to_srgb(stored: u32) -> [u8; 3] {
    let conv = |b: u32| -> u8 {
        let l = (b & 0xff) as f32 / 255.0;
        let v = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [conv(stored), conv(stored >> 8), conv(stored >> 16)]
}

/// Decoded full-body vehicle wrap (`44cc9d8c` -> `b07176ab`/`d62c0436`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WrapSpec {
    pub wrap: String,
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub layer: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffuse: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask0: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask1: Option<String>,
    /// `[diffuse_tiling, mask0_tiling, mask1_tiling]`.
    #[serde(default = "default_wrap_tiling")]
    pub tiling: [f32; 3],
    #[serde(default)]
    pub enable_diffuse: u32,
    #[serde(default)]
    pub enable_control: u32,
    #[serde(default)]
    pub base_mask: u32,
    /// 32-bit per-slot bitmask (`75c34d79`) enabling the G-channel 3-stop
    /// palette blend (`palette` @ G=0, `palette_mid` @ G=128, `palette_hi` @ G=255)
    /// and base-mask overlay rendering when `diffuse` is absent.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub enable_gradient: u32,
    /// Resolved sRGB RGB colours indexed by palette slot (`0..32`, `[r, g, b]`).
    #[serde(default)]
    pub palette: Vec<[u8; 3]>,
    /// Mid-stop (`G = 128`, `984cb76a`) sRGB palette entries indexed by slot (`0..32`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palette_mid: Vec<[u8; 3]>,
    /// High-stop (`G = 255`, `877c2010`) sRGB palette entries indexed by slot (`0..32`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palette_hi: Vec<[u8; 3]>,
    #[serde(default)]
    pub zones: Vec<u8>,
    #[serde(default = "default_wrap_uv_set")]
    pub uv_set: u8,
    #[serde(default = "default_wrap_uv")]
    pub uv: [f32; 6],
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn default_wrap_tiling() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}
fn default_wrap_uv_set() -> u8 {
    1
}
fn default_wrap_uv() -> [f32; 6] {
    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
}

fn wrap_layer_u8(e: &Value) -> u8 {
    let Some(v) = get(e, STICKER_LAYER) else { return 0 };
    v.as_u64()
        .or_else(|| v.get("tag").and_then(|t| t.as_u64()))
        .unwrap_or(0)
        .min(3) as u8
}

/// Resolve a `825d57ab` material array (`liveryMaterials`, `984cb76a`, or
/// `877c2010`) to sRGB `[r, g, b]` triples indexed by palette slot (`0..32`).
/// `b07176ab` stores a flat 32-slot array (`[0..32]`), while `d62c0436` stores
/// sparse entries tagged by `index` (`0..31`, `255` = default slot 0).
fn resolve_wrap_palette(arr: Option<&Value>, all_colours: &HashMap<u32, u32>, keep_non_empty: bool) -> Vec<[u8; 3]> {
    let mut palette = vec![[200u8, 200, 200]; 32];
    let mut max_slot = 0usize;
    if let Some(mats) = arr.and_then(|x| x.as_array()) {
        let dense = mats.len() == 32 && mats.iter().all(|m| u(named(m, "index")) == 0);
        for (i, m) in mats.iter().enumerate() {
            let slot = if dense {
                i
            } else {
                let idx = u(named(m, "index")) as usize;
                if idx == 255 { 0 } else if idx < 32 { idx } else { continue }
            };
            let ah = u(cased(m, "albedoPalette"));
            if let Some(&col) = all_colours.get(&ah) {
                palette[slot] = linear_abgr_to_srgb(col);
                max_slot = max_slot.max(slot + 1);
            }
        }
    }
    if max_slot == 0 && !keep_non_empty {
        return Vec::new();
    }
    palette.truncate(max_slot.max(1));
    palette
}

fn resolve_wrap_entry(
    e: &Value,
    all_wrap_data: &HashMap<u32, &Value>,
    all_colours: &HashMap<u32, u32>,
    groups: &HashMap<u32, HashMap<u32, Value>>,
    is_real_tex: &impl Fn(&str) -> bool,
) -> Option<WrapSpec> {
    let wrap_h = u(named(e, "name"));
    let data_h = u(get(e, WRAP_DATA).or_else(|| named(e, "data")));
    if data_h == 0 {
        return None;
    }
    let wd = all_wrap_data.get(&data_h).copied()?;
    let tex_opt = |v: Option<&Value>| -> Option<String> {
        v.and_then(|x| x.as_str())
            .filter(|t| parse_texture_id(t).is_some_and(|id| id != 0) && is_real_tex(t))
            .map(str::to_string)
    };
    let diffuse = tex_opt(cased(wd, "diffuseTexture"));
    let mask0 = tex_opt(get(wd, WRAP_MASK0));
    let mask1 = tex_opt(get(wd, WRAP_MASK1));
    if diffuse.is_none() && mask0.is_none() && mask1.is_none() {
        return None;
    }
    let f_or = |v: Option<&Value>, def: f32| -> f32 {
        let x = v.and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(def);
        if x.is_finite() && x > 0.0 { x } else { def }
    };
    let tiling = [
        f_or(cased(wd, "diffuseTiling"), 1.0),
        f_or(get(wd, WRAP_MASK0_TILING), 1.0),
        f_or(get(wd, WRAP_MASK1_TILING), 1.0),
    ];
    let enable_diffuse = u(cased(wd, "enableDiffuse"));
    let enable_control = u(cased(wd, "enableControl"));
    let base_mask = u(get(wd, WRAP_BASE_MASK));
    let enable_gradient = u(get(wd, WRAP_ENABLE_GRADIENT));
    let palette = resolve_wrap_palette(cased(wd, "liveryMaterials"), all_colours, true);
    let (palette_mid, palette_hi) = if enable_gradient != 0 {
        (
            resolve_wrap_palette(get(wd, WRAP_PALETTE_MID), all_colours, false),
            resolve_wrap_palette(get(wd, WRAP_PALETTE_HI), all_colours, false),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let group_h = u(get(e, ENTRY_PRESET));
    let layout_h = u(named(e, "layout"));
    let layout_val = groups
        .get(&group_h)
        .and_then(|g| g.get(&layout_h).or_else(|| g.values().next()));
    let (zones, uv_set, uv) = if let Some(l) = layout_val {
        let zs: Vec<u8> = list(get(l, LAYOUT_ZONES)).into_iter().filter_map(|z| u8::try_from(z).ok()).collect();
        let uv_set = (u(get(l, LAYOUT_UV)).clamp(1, 4) - 1) as u8;
        let f = |h: u32| get(l, h).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
        let deg = cased(l, "Rotation").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
        let m = game_uv([f(LAYOUT_POS[0]), f(LAYOUT_POS[1])], [f(LAYOUT_SIZE[0]), f(LAYOUT_SIZE[1])], deg, 1.0, 0.0, [0.5, 0.5]);
        let zones = if zs.is_empty() { (0u8..=62).collect() } else { zs };
        (zones, uv_set, m)
    } else {
        // Default full-body wrap mapping: UV set 1 (body wrap layout) across
        // non-glass body zones (0..=62, excluding 63 = rest of model & 93..=108 glass).
        ((0u8..=62).collect(), 1, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
    };
    Some(WrapSpec {
        wrap: hex(wrap_h),
        data: hex(data_h),
        name: name_of(wrap_h).or_else(|| name_of(data_h)),
        layer: wrap_layer_u8(e),
        diffuse,
        mask0,
        mask1,
        tiling,
        enable_diffuse,
        enable_control,
        base_mask,
        enable_gradient,
        palette,
        palette_mid,
        palette_hi,
        zones,
        uv_set,
        uv,
    })
}

/// Deterministic 64-bit cache key for a composited wrap PNG.
pub fn wrap_cache_key(spec: &WrapSpec) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(b"wrap_v2");
    for s in [&spec.diffuse, &spec.mask0, &spec.mask1] {
        mix(s.as_deref().unwrap_or("").as_bytes());
        mix(&[0xff]);
    }
    for t in spec.tiling {
        mix(&t.to_bits().to_le_bytes());
    }
    mix(&spec.enable_diffuse.to_le_bytes());
    mix(&spec.enable_control.to_le_bytes());
    mix(&spec.base_mask.to_le_bytes());
    mix(&spec.enable_gradient.to_le_bytes());
    for pal in [&spec.palette, &spec.palette_mid, &spec.palette_hi] {
        for c in pal {
            mix(c);
        }
        mix(&[0xfe]);
    }
    h
}

/// Composite a `WrapSpec` (`diffuseTexture` + optional `4363c5d0` Layer-0 and
/// `8aa8268c` Layer-1 palette masks) in pure Rust into an RGBA image.
pub fn composite_wrap_rgba(
    spec: &WrapSpec,
    diffuse: Option<&image::RgbaImage>,
    mask0: Option<&image::RgbaImage>,
    mask1: Option<&image::RgbaImage>,
) -> Option<image::RgbaImage> {
    // Ignore 4x4 / <=8x8 dummy placeholder masks.
    let m0 = mask0.filter(|im| im.width() > 8 && im.height() > 8);
    let m1 = mask1.filter(|im| im.width() > 8 && im.height() > 8);
    let diff = diffuse.filter(|im| im.width() > 8 && im.height() > 8);

    // Fast path: full-color diffuse wrap without an active mask texture.
    if let (Some(d), None, None) = (diff, m0, m1) {
        let mut out = d.clone();
        for p in out.pixels_mut() {
            p[3] = 255;
        }
        return Some(out);
    }

    let (w, h) = diff
        .map(|im| (im.width(), im.height()))
        .or_else(|| m1.map(|im| (im.width(), im.height())))
        .or_else(|| m0.map(|im| (im.width(), im.height())))?;
    let mut out = image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 0]));
    let sample_tiled = |im: &image::RgbaImage, x: u32, y: u32, tile: f32| -> [u8; 4] {
        let u = ((x as f32 + 0.5) / w as f32 * tile).rem_euclid(1.0);
        let v = ((y as f32 + 0.5) / h as f32 * tile).rem_euclid(1.0);
        let sx = ((u * im.width() as f32) as u32).min(im.width() - 1);
        let sy = ((v * im.height() as f32) as u32).min(im.height() - 1);
        im.get_pixel(sx, sy).0
    };
    let pal_rgb = |slot: usize| -> [u8; 3] {
        spec.palette
            .get(slot)
            .copied()
            .or_else(|| spec.palette.first().copied())
            .unwrap_or([200, 200, 200])
    };
    let lerp_rgb = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] {
        let t = t.clamp(0.0, 1.0);
        [
            (a[0] as f32 * (1.0 - t) + b[0] as f32 * t).round().clamp(0.0, 255.0) as u8,
            (a[1] as f32 * (1.0 - t) + b[1] as f32 * t).round().clamp(0.0, 255.0) as u8,
            (a[2] as f32 * (1.0 - t) + b[2] as f32 * t).round().clamp(0.0, 255.0) as u8,
        ]
    };
    let eval_palette = |slot: usize, g: f32| -> [u8; 3] {
        let c0 = pal_rgb(slot);
        let bit = 1u32.checked_shl(slot as u32).unwrap_or(0);
        if (spec.enable_gradient & bit) == 0 {
            return c0;
        }
        let c_mid = spec.palette_mid.get(slot).copied().unwrap_or(c0);
        let c_hi = spec.palette_hi.get(slot).copied().unwrap_or(c0);
        if g <= 128.0 {
            lerp_rgb(c0, c_mid, g / 128.0)
        } else {
            lerp_rgb(c_mid, c_hi, (g - 128.0) / 127.0)
        }
    };
    let alpha_over = |dst: &mut [u8; 4], rgb: [u8; 3], a: f32| {
        let a = a.clamp(0.0, 1.0);
        if a <= 1e-4 {
            return;
        }
        let da = dst[3] as f32 / 255.0;
        let out_a = a + da * (1.0 - a);
        if out_a <= 1e-4 {
            return;
        }
        for k in 0..3 {
            let c = (rgb[k] as f32 * a + dst[k] as f32 * da * (1.0 - a)) / out_a;
            dst[k] = c.round().clamp(0.0, 255.0) as u8;
        }
        dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    };

    let (t_diff, t0, t1) = (spec.tiling[0], spec.tiling[1], spec.tiling[2]);
    let apply_layer = |px: &mut [u8; 4], p: [u8; 4], x: u32, y: u32, slot_offset: usize, is_mask1: bool| {
        let slot = slot_offset + (p[2] >> 4) as usize;
        let bit = 1u32.checked_shl(slot as u32).unwrap_or(0);
        let is_base = (spec.base_mask & bit) != 0;
        let use_diff = diff.is_some() && (spec.enable_diffuse & bit) != 0;
        let has_grad = (spec.enable_gradient & bit) != 0;

        // Layer opacity for the slot's palette material:
        // - base_mask slots let vehicle base paint show through at R <= 128;
        // - non-base slots on mask1 are opaque (1.0), and on mask0 fade in over R = 0..128.
        let base_a = if is_base {
            0.0
        } else if is_mask1 {
            1.0
        } else {
            (p[0] as f32 / 128.0).clamp(0.0, 1.0)
        };
        let ov_a = ((p[0] as f32 - 128.0) / 127.0).clamp(0.0, 1.0);
        let pal_c = eval_palette(slot, p[1] as f32);

        if base_a > 0.01 {
            alpha_over(px, pal_c, base_a);
        }
        if ov_a > 0.01 {
            if use_diff {
                let dp = sample_tiled(diff.unwrap(), x, y, t_diff);
                alpha_over(px, [dp[0], dp[1], dp[2]], ov_a);
            } else if is_base && has_grad {
                // Multi-tone decal/outline overlay on a base-paint slot (e.g. comic outlines & text).
                alpha_over(px, pal_c, ov_a);
            }
        }
    };

    for y in 0..h {
        for x in 0..w {
            let mut px = [0u8; 4];
            if let Some(im0) = m0 {
                let p0 = sample_tiled(im0, x, y, t0);
                apply_layer(&mut px, p0, x, y, 0, false);
            }
            if let Some(im1) = m1 {
                let p1 = sample_tiled(im1, x, y, t1);
                apply_layer(&mut px, p1, x, y, 16, true);
            }
            out.put_pixel(x, y, image::Rgba(px));
        }
    }
    Some(out)
}

/// Decode and composite a full-body vehicle wrap (`WrapSpec`) to a cached PNG
/// `<dir>/wrap_<hash>.png`, returning the PNG path and dimensions `[w, h]`.
pub fn wrap_png(game: &std::path::Path, spec: &WrapSpec, dir: &std::path::Path) -> Result<(std::path::PathBuf, [u32; 2])> {
    std::fs::create_dir_all(dir)?;
    let key = wrap_cache_key(spec);
    let out_path = dir.join(format!("wrap_{key:016x}.png"));
    if out_path.is_file() {
        if let Ok((w, h)) = image::image_dimensions(&out_path) {
            return Ok((out_path, [w, h]));
        }
    }
    let raw_dir = dir.join("raw");
    let load_tex = |opt: Option<&str>| -> Option<image::RgbaImage> {
        let id = parse_texture_id(opt?)?;
        if id == 0 {
            return None;
        }
        let (p, _) = sticker_png(game, id, &raw_dir).ok()?;
        image::open(&p).ok().map(|im| im.to_rgba8())
    };
    let diff = load_tex(spec.diffuse.as_deref());
    let m0 = load_tex(spec.mask0.as_deref());
    let m1 = load_tex(spec.mask1.as_deref());
    let img = composite_wrap_rgba(spec, diff.as_ref(), m0.as_ref(), m1.as_ref())
        .ok_or_else(|| anyhow::anyhow!("wrap {} has no decodable texture in vehicle stores", spec.wrap))?;
    let (w, h) = (img.width(), img.height());
    let tmp = dir.join(format!(".wrap_{key:016x}_{}.png", std::process::id()));
    img.save(&tmp)?;
    let _ = std::fs::rename(&tmp, &out_path).or_else(|_| {
        std::fs::copy(&tmp, &out_path)?;
        let _ = std::fs::remove_file(&tmp);
        Ok::<(), std::io::Error>(())
    });
    Ok((out_path, [w, h]))
}

/// Resolve direct `86cdf3df` stickers AND `44cc9d8c` full-body wraps per mod
/// part hash (`0caef606.name`) across `data.rpf` and `packs.rpf` in one pass.
fn collect_part_liveries(
    library: &[Records],
    packs: &[Records],
    groups: &HashMap<u32, HashMap<u32, Value>>,
    is_real_tex: impl Fn(&str) -> bool,
) -> (HashMap<u32, Vec<Value>>, HashMap<u32, Vec<Value>>) {
    let mut all_parts: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut all_entries: HashMap<u32, &Value> = HashMap::new();
    let mut all_stickers: HashMap<u32, &Value> = HashMap::new();
    let mut all_wrap_entries: HashMap<u32, &Value> = HashMap::new();
    let mut all_wrap_data: HashMap<u32, &Value> = HashMap::new();
    let mut all_colours: HashMap<u32, u32> = HashMap::new();
    for r in library.iter().chain(packs.iter()) {
        for (part, mods) in &r.parts {
            let dst = all_parts.entry(*part).or_default();
            for &m in mods {
                if !dst.contains(&m) {
                    dst.push(m);
                }
            }
        }
        all_entries.extend(r.entries.iter().map(|(k, v)| (*k, v)));
        all_stickers.extend(r.stickers.iter().map(|(k, v)| (*k, v)));
        all_wrap_entries.extend(r.wrap_entries.iter().map(|(k, v)| (*k, v)));
        all_wrap_data.extend(r.wrap_data.iter().map(|(k, v)| (*k, v)));
        for (&k, &c) in &r.colours {
            all_colours.entry(k).or_insert(c);
        }
    }
    let f = |v: Option<&Value>, h: u32| v.and_then(|v| get(v, h)).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
    let mut out_stickers: HashMap<u32, Vec<Value>> = HashMap::new();
    let mut out_wraps: HashMap<u32, Vec<Value>> = HashMap::new();
    for (part, mods) in all_parts {
        let mut placed: Vec<Value> = Vec::new();
        let mut wraps: Vec<Value> = Vec::new();
        let mut seen: std::collections::HashSet<(u32, u32, u32)> = std::collections::HashSet::new();
        let mut seen_wraps: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for m in mods {
            if let Some(we) = all_wrap_entries.get(&m).copied() {
                let data_h = u(get(we, WRAP_DATA).or_else(|| named(we, "data")));
                if data_h != 0 && seen_wraps.insert(data_h) {
                    if let Some(spec) = resolve_wrap_entry(we, &all_wrap_data, &all_colours, groups, &is_real_tex) {
                        if let Ok(val) = serde_json::to_value(&spec) {
                            wraps.push(val);
                        }
                    }
                }
                continue;
            }
            let Some(e) = all_entries.get(&m).copied() else { continue };
            let (sticker, group, layout) = (u(named(e, "sticker")), u(get(e, ENTRY_PRESET)), u(named(e, "layout")));
            if sticker == 0 || group == 0 || layout == 0 || !seen.insert((sticker, group, layout)) {
                continue;
            }
            let Some(s) = all_stickers.get(&sticker).copied() else { continue };
            let Some(tex) = get(s, STICKER_TEXTURE).and_then(|x| x.as_str()).filter(|t| parse_texture_id(t).is_some_and(|id| id != 0)) else {
                continue;
            };
            let Some(l) = groups.get(&group).and_then(|g| g.get(&layout)) else { continue };
            let zones: Vec<u32> = list(get(l, LAYOUT_ZONES));
            if zones.is_empty() {
                continue;
            }
            let uv_set = u(get(l, LAYOUT_UV)).clamp(1, 4) - 1;
            let lo = get(s, STICKER_SCALE_LO).and_then(|x| x.as_f64()).unwrap_or(1.0) as f32;
            let deg = cased(l, "Rotation").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
            let uv = game_uv([f(Some(l), LAYOUT_POS[0]), f(Some(l), LAYOUT_POS[1])], [f(Some(l), LAYOUT_SIZE[0]), f(Some(l), LAYOUT_SIZE[1])], deg, lo, f(Some(s), STICKER_TURN), [0.5, 0.5]);
            let mask = get(s, STICKER_MASK).and_then(|x| x.as_bool()).unwrap_or(false);
            let layer = get(s, STICKER_LAYER).and_then(|x| x.as_u64()).unwrap_or(1).min(3) as u8;
            let colours: Vec<String> = STICKER_COLOURS.iter().map(|h| hex(u(get(s, *h)))).collect();
            let emissive: [f32; 3] = std::array::from_fn(|k| f(Some(s), STICKER_EMISSIVE[k]).clamp(0.0, 1.0));
            let glass_alpha = get(s, STICKER_GLASS_ALPHA).and_then(|x| x.as_f64()).unwrap_or(1.0).clamp(0.0, 1.0) as f32;
            let mut item = json!({
                "sticker": hex(sticker),
                "texture": tex,
                "mask": mask,
                "colours": colours,
                "layer": layer,
                "zones": zones,
                "uv_set": uv_set,
                "uv": uv,
            });
            if emissive.iter().any(|x| *x > 0.0) {
                item["emissive"] = json!(emissive);
            }
            if (glass_alpha - 1.0).abs() > 1e-4 {
                item["glass_alpha"] = json!(glass_alpha);
            }
            placed.push(item);
        }
        if !placed.is_empty() {
            placed.sort_by_key(|v| v["layer"].as_u64().unwrap_or(1));
            out_stickers.insert(part, placed);
        }
        if !wraps.is_empty() {
            wraps.sort_by_key(|v| v["layer"].as_u64().unwrap_or(0));
            out_wraps.insert(part, wraps);
        }
    }
    (out_stickers, out_wraps)
}

/// Build the per-part resolved `86cdf3df` sticker and `44cc9d8c` wrap tables
/// across `data.rpf` and `packs.rpf` in a single scan.
pub fn part_livery_tables(
    game_root: &std::path::Path,
    work: &std::path::Path,
) -> Result<(HashMap<u32, Vec<Value>>, HashMap<u32, Vec<Value>>)> {
    let ws = crate::export::Workspace::new(game_root, work);
    let library = metas(&ws, "data")?;
    let packs = metas(&ws, "packs")?;
    let groups = layouts(&ws)?;
    let global_tex = crate::ttpf::global(game_root);
    let is_real_tex = |t: &str| {
        parse_texture_id(t)
            .and_then(|id| global_tex.get(id))
            .is_some_and(|(_, tex)| tex.width > 8 && tex.height > 8)
    };
    Ok(collect_part_liveries(&library, &packs, &groups, is_real_tex))
}

/// Build the per-part resolved `86cdf3df` sticker table across `data.rpf` and `packs.rpf`.
pub fn part_stickers_table(game_root: &std::path::Path, work: &std::path::Path) -> Result<HashMap<u32, Vec<Value>>> {
    Ok(part_livery_tables(game_root, work)?.0)
}

/// Write `<out>/vehicles/liveries.json`: per vehicle its brands, each with
/// the stickers it places. `models`: joaat -> model name.
pub fn build(ws: &crate::export::Workspace, models: &HashMap<u32, String>, out: &std::path::Path) -> Result<Value> {
    let (vehicles, [n_groups, n_layouts, n_records]) = liveries(ws, models)?;
    // counted once per vehicle: a vehicle's records can sit in two packs
    let all = || vehicles.values().flatten();
    let n_brands = all().count();
    let n_stickers: usize = all().map(|b| b["stickers"].as_array().map_or(0, |s| s.len())).sum();
    let n_unplaced = all().flat_map(|b| b["stickers"].as_array().into_iter().flatten()).filter(|s| s["layout"].is_null()).count();
    let n_with_tex = all().flat_map(|b| b["stickers"].as_array().into_iter().flatten()).filter(|s| s["texture"].is_string()).count();
    let stats = json!({"vehicles": vehicles.len(), "brands": n_brands, "stickers": n_stickers, "with_texture": n_with_tex, "without_layout": n_unplaced, "layout_groups": n_groups, "layouts": n_layouts, "sticker_records": n_records});
    let doc = json!({
        "format": 7,
        "note": "Vehicle liveries. Per vehicle its brands (variation records whose parts place stickers, resolved across both data.rpf and all packs.rpf meta resources), with optional variation tag filters (tags: Required/Blocked from fc1c7000.b6b97572, e.g. police, coastguard), each with its stickers: the part that carries the entry, its slot, option (its index among the slot's options), options (how many the slot has), probability (percent), single_sticker, entry_location (1903684e, matching e2d9c73a.Location), and for random multi-sticker packs sticker_pack (stickerPack), pack_stickers (sticker hashes from 4ac0906e.ca4ad6f8), and pack_probability (a9eff306); the game fits one option per slot, picked by these weights, so a slot with several options gives the brand variants (the Rhode police brand: six decal sets at 16.7 % each). Then the sticker record (ed9cf5df): texture (64-bit id in the vehicle texture stores), material_texture (aa79df8a roughness/metallic/AO map), normal_texture (b35f9888 tangent-space normal map on embossed badges), colours (ARGB as stored: colorRed, colorGreen and colorBlue, the colours of the texture's red, green and blue mask channels; 00000000 where a channel has none), other_colour (backside colour on glass), layer (0..3 draw order: 0 underlay/stripes, 1 normal, 2-3 top), finish_type (a0261f91, 0..2: 0 standard decal, 1 raised/emblem badge, 2 wear/scuff/crack overlay), size_category (sizeCategory 0..4), usage (0 decal, 3 scuff/wear, 4 damage/crack), emissive (emissiveRed/Green/Blue), retro (retroRed/Green/Blue retro-reflective strength), glass_alpha and backside_alpha; group (preset, b13f2c2f); and the layout: zones (Indices: _COLOR1 byte 3 on body meshes, _COLOR0 byte 0 on vehicle glass and alpha shaders), position (TranslationX/Y), size (ScaleX/Y), rotation in degrees, uv_mode (UVSet k = 1..4 -> mesh UV set k - 1; 3 for most), aspect (AspectRatio), location (Location hash, e.g. 820d5550 = body_all) and other ([80c88a97, SizeCategory]). uv = the game's transform (a, b, c, d, ou, ov): the sticker is drawn where u = U*a + V*b + ou and v = U*c + V*d + ov lie in 0..1, built as translate by position, rotate about (0.5, 0.5), scale about (0.5, 0.5) by size / lerp(minRandomScale, 1, r), the rotation moved by randomRotation * (2r' - 1) degrees; r and r' are per-vehicle random draws, taken as 0.5 here. mask: the picture is a colour mask. A brand also lists the stickers of its parent variations.",
        "stats": stats,
        "vehicles": vehicles,
    });
    let dir = out.join("vehicles");
    std::fs::create_dir_all(&dir)?;
    crate::atomic::write(dir.join("liveries.json"), serde_json::to_vec(&doc)?)?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    #[test]
    fn texture_ids_parse_as_hex() {
        assert_eq!(super::parse_texture_id("112afea77897b738"), Some(0x112a_fea7_7897_b738));
        assert_eq!(super::parse_texture_id(" 0x10 "), Some(16));
        assert_eq!(super::parse_texture_id("zz"), None);
    }

    #[test]
    fn decoded_field_hashes_match_case_sensitive_joaat() {
        let j = crate::names::joaat_exact;
        assert_eq!(j("Indices"), super::LAYOUT_ZONES);
        assert_eq!([j("TranslationX"), j("TranslationY")], super::LAYOUT_POS);
        assert_eq!([j("ScaleX"), j("ScaleY")], super::LAYOUT_SIZE);
        assert_eq!(j("AspectRatio"), super::LAYOUT_ASPECT);
        assert_eq!(j("UVSet"), super::LAYOUT_UV);
        assert_eq!(j("SizeCategory"), super::LAYOUT_OTHER[1]);
        assert_eq!(j("sizeCategory"), super::STICKER_SIZE_CATEGORY);
        assert_eq!(j("minRandomScale"), super::STICKER_SCALE_LO);
        assert_eq!(j("randomRotation"), super::STICKER_TURN);
        assert_eq!([j("emissiveRed"), j("emissiveGreen"), j("emissiveBlue")], super::STICKER_EMISSIVE);
        assert_eq!([j("retroRed"), j("retroGreen"), j("retroBlue")], super::STICKER_RETRO);
        assert_eq!(j("glassAlpha"), super::STICKER_GLASS_ALPHA);
        assert_eq!(j("backsideAlpha"), super::STICKER_BACKSIDE_ALPHA);
        assert_eq!(j("layer"), super::STICKER_LAYER);
        assert_eq!(j("singleSticker"), super::ENTRY_SINGLE_STICKER);
        assert_eq!(j("preset"), super::ENTRY_PRESET);
        assert_eq!(j("stickerPack"), super::ENTRY_STICKER_PACK);
        assert_eq!([j("colorRed"), j("colorGreen"), j("colorBlue")], super::STICKER_COLOURS);
        assert_eq!(super::location_name(crate::meta7a::joaat("body_all")), Some("body_all"));
    }

    #[test]
    fn game_uv_translates_rotates_and_scales_about_the_middle() {
        let near = |a: [f32; 6], b: [f32; 6]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        // nothing moved: the mesh UV itself
        assert!(near(super::game_uv([0.0, 0.0], [1.0, 1.0], 0.0, 1.0, 0.0, [0.5, 0.5]), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
        // the sticker's middle (0.5, 0.5) lies at mesh UV 0.5 - position,
        // whatever the size and turn
        let m = super::game_uv([0.2, -0.1], [3.0, 2.0], 30.0, 1.0, 0.0, [0.5, 0.5]);
        let (u, v) = (0.3, 0.6);
        assert!((u * m[0] + v * m[1] + m[4] - 0.5).abs() < 1e-5 && (u * m[2] + v * m[3] + m[5] - 0.5).abs() < 1e-5);
        // a quarter turn, size 2 in U: U goes to v, V to -u, twice as fast in u
        assert!(near(super::game_uv([0.0, 0.0], [2.0, 1.0], 90.0, 1.0, 0.0, [0.5, 0.5]), [0.0, -2.0, 1.0, 0.0, 1.5, 0.0]));
        // the random factor: size / lerp(lo, 1, r); the turn: +-turn
        assert!(near(super::game_uv([0.0, 0.0], [1.0, 1.0], 0.0, 0.5, 0.0, [0.0, 0.5]), [2.0, 0.0, 0.0, 2.0, -0.5, -0.5]));
        assert!(near(super::game_uv([0.0, 0.0], [1.0, 1.0], 0.0, 1.0, 90.0, [0.5, 1.0]), super::game_uv([0.0, 0.0], [1.0, 1.0], 90.0, 1.0, 0.0, [0.5, 0.5])));
    }

    #[test]
    fn cross_pack_resolution_and_sticker_packs() {
        use serde_json::json;
        use std::collections::HashMap;
        let fnm = crate::meta7a::field_name;
        let owner = crate::meta7a::joaat("benson");
        let brand = 0x1111_2222u32;
        let parent = 0x3333_4444u32;
        let part = 0x5555_6666u32;
        let entry_single = 0x7777_8888u32;
        let entry_pack = 0x7777_9999u32;
        let sticker_h = 0x47d3_dd01u32;
        let pack_h = 0x4bd7_61d6u32;
        let pack_item = 0x2c1f_8e17u32;

        // Pack A holds only the child variation referencing a parent in Pack B.
        let mut pack_a = super::Records::default();
        pack_a.variations.push(json!({
            fnm(crate::meta7a::joaat("name")): brand,
            fnm(super::OWNER): owner,
            fnm(super::PARENTS): [parent],
            fnm(super::VAR_TAGS): {
                "Required": [crate::meta7a::joaat("police")],
                "Blocked": [],
            },
        }));

        // Pack B holds the parent variation, part, entries, sticker record, and 4ac0906e pack.
        let mut pack_b = super::Records::default();
        pack_b.variations.push(json!({
            fnm(crate::meta7a::joaat("name")): parent,
            fnm(crate::meta7a::joaat("slots")): [{
                fnm(crate::meta7a::joaat("slot")): 0x0000_0001u32,
                fnm(crate::meta7a::joaat("options")): [{
                    fnm(crate::meta7a::joaat("mod")): part,
                    fnm(crate::meta7a::joaat("probability")): 100.0,
                }],
            }],
        }));
        pack_b.parts.insert(part, vec![entry_single, entry_pack]);
        pack_b.entries.insert(
            entry_single,
            json!({
                fnm(crate::meta7a::joaat("name")): entry_single,
                fnm(crate::meta7a::joaat("sticker")): sticker_h,
                fnm(super::ENTRY_SINGLE_STICKER): true,
            }),
        );
        pack_b.entries.insert(
            entry_pack,
            json!({
                fnm(crate::meta7a::joaat("name")): entry_pack,
                fnm(crate::meta7a::joaat("sticker")): 0u32,
                fnm(super::ENTRY_STICKER_PACK): pack_h,
                fnm(super::ENTRY_PROBABILITY): 0.25,
            }),
        );
        pack_b.stickers.insert(
            sticker_h,
            json!({
                fnm(crate::meta7a::joaat("name")): sticker_h,
                fnm(super::STICKER_TEXTURE): "d694ad6f31540c43",
                fnm(super::STICKER_MAT_TEXTURE): "5a4425faa49252f3",
                fnm(super::STICKER_NORMAL_TEXTURE): "eedda1d17c770591",
                fnm(super::STICKER_FINISH): 2,
                fnm(super::STICKER_SIZE_CATEGORY): 3,
                fnm(crate::meta7a::joaat("usage")): 3,
                fnm(super::STICKER_MASK): false,
            }),
        );
        pack_b.sticker_packs.insert(pack_h, vec![pack_item]);

        let mut models = HashMap::new();
        models.insert(owner, "benson".to_string());
        let (vehs, [_, _, n_rec]) = super::collect_liveries(&[], &[pack_a, pack_b], &HashMap::new(), &models);
        assert_eq!(n_rec, 1);
        let brands = &vehs["benson"];
        assert_eq!(brands.len(), 1);
        assert!(brands[0]["tags"]["required"].is_array());
        let st = brands[0]["stickers"].as_array().unwrap();
        assert_eq!(st.len(), 2);
        assert_eq!(st[0]["texture"], "d694ad6f31540c43");
        assert_eq!(st[0]["material_texture"], "5a4425faa49252f3");
        assert_eq!(st[0]["normal_texture"], "eedda1d17c770591");
        assert_eq!(st[0]["finish_type"], 2);
        assert_eq!(st[0]["size_category"], 3);
        assert_eq!(st[0]["usage"], 3);
        assert_eq!(st[1]["sticker_pack"], "4bd761d6");
        assert_eq!(st[1]["pack_stickers"], json!(["2c1f8e17"]));
    }

    #[test]
    fn collect_part_stickers_resolves_direct_entries_and_sorts_by_layer() {
        use serde_json::json;
        use std::collections::HashMap;
        let fnm = crate::meta7a::field_name;
        let part = 0x1234_5678u32;
        let e_top = 0xaaaa_0001u32;
        let e_under = 0xaaaa_0002u32;
        let s_top = 0xbbbb_0001u32;
        let s_under = 0xbbbb_0002u32;
        let grp = 0xcccc_0001u32;
        let lay = 0xdddd_0001u32;

        let mut pack = super::Records::default();
        pack.parts.insert(part, vec![e_top, e_under]);
        pack.entries.insert(
            e_top,
            json!({
                fnm(crate::meta7a::joaat("name")): e_top,
                fnm(crate::meta7a::joaat("sticker")): s_top,
                fnm(super::ENTRY_PRESET): grp,
                fnm(crate::meta7a::joaat("layout")): lay,
            }),
        );
        pack.entries.insert(
            e_under,
            json!({
                fnm(crate::meta7a::joaat("name")): e_under,
                fnm(crate::meta7a::joaat("sticker")): s_under,
                fnm(super::ENTRY_PRESET): grp,
                fnm(crate::meta7a::joaat("layout")): lay,
            }),
        );
        pack.stickers.insert(
            s_top,
            json!({
                fnm(crate::meta7a::joaat("name")): s_top,
                fnm(super::STICKER_TEXTURE): "1111222233334444",
                fnm(super::STICKER_LAYER): 2,
                fnm(super::STICKER_MASK): false,
            }),
        );
        pack.stickers.insert(
            s_under,
            json!({
                fnm(crate::meta7a::joaat("name")): s_under,
                fnm(super::STICKER_TEXTURE): "5555666677778888",
                fnm(super::STICKER_LAYER): 0,
                fnm(super::STICKER_MASK): true,
                fnm(super::STICKER_COLOURS[0]): 0xffff_0000u32,
                fnm(super::STICKER_COLOURS[1]): 0xff00_ff00u32,
                fnm(super::STICKER_COLOURS[2]): 0xff00_00ffu32,
            }),
        );
        let layout_val = json!({
            fnm(super::LAYOUT_ZONES): [1u32, 2u32],
            fnm(super::LAYOUT_POS[0]): 0.0,
            fnm(super::LAYOUT_POS[1]): 0.0,
            fnm(super::LAYOUT_SIZE[0]): 1.0,
            fnm(super::LAYOUT_SIZE[1]): 1.0,
            fnm(super::LAYOUT_UV): 3u32,
        });
        let groups = HashMap::from([(grp, HashMap::from([(lay, layout_val)]))]);
        let table = super::collect_part_liveries(&[], &[pack], &groups, |_| true).0;
        let list = &table[&part];
        assert_eq!(list.len(), 2);
        // Underlay (layer 0) sorted before top (layer 2).
        assert_eq!(list[0]["texture"], "5555666677778888");
        assert_eq!(list[0]["layer"], 0);
        assert_eq!(list[0]["mask"], true);
        assert_eq!(list[0]["uv_set"], 2);
        assert_eq!(list[1]["texture"], "1111222233334444");
        assert_eq!(list[1]["layer"], 2);
    }

    #[test]
    fn collect_part_wraps_decodes_44cc9d8c_b07176ab_and_composites_palettes() {
        use serde_json::json;
        use std::collections::HashMap;
        let fnm = crate::meta7a::field_name;
        let part = 0x2222_3333u32;
        let wrap_h = 0x4444_5555u32;
        let data_h = 0x6666_7777u32;
        let col0_h = 0x8888_0001u32;
        let col1_h = 0x8888_0002u32;

        let mut lib = super::Records::default();
        // ABGR stored linear colours: col0 = pure red, col1 = pure blue
        lib.colours.insert(col0_h, 0xff00_00ff);
        lib.colours.insert(col1_h, 0xffff_0000);

        let mut pack = super::Records::default();
        pack.parts.insert(part, vec![wrap_h]);
        pack.wrap_entries.insert(
            wrap_h,
            json!({
                fnm(crate::meta7a::joaat("name")): wrap_h,
                fnm(super::WRAP_DATA): data_h,
                fnm(super::ENTRY_PRESET): 0u32,
                fnm(crate::meta7a::joaat("layout")): 0u32,
                fnm(super::STICKER_LAYER): 0u32,
            }),
        );
        pack.wrap_data.insert(
            data_h,
            json!({
                fnm(crate::meta7a::joaat("name")): data_h,
                "diffuseTexture": "0000000000000000",
                fnm(super::WRAP_MASK0): "1111222233334444",
                fnm(super::WRAP_MASK1): "0000000000000000",
                "diffuseTiling": 1.0,
                fnm(super::WRAP_MASK0_TILING): 1.0,
                fnm(super::WRAP_MASK1_TILING): 1.0,
                "enableDiffuse": 0u32,
                "enableControl": 3u32,
                "liveryMaterials": [
                    {"index": 0u32, "albedoPalette": col0_h},
                    {"index": 1u32, "albedoPalette": col1_h},
                ],
            }),
        );

        let (_, wraps) = super::collect_part_liveries(&[lib], &[pack], &HashMap::new(), |_| true);
        let list = &wraps[&part];
        assert_eq!(list.len(), 1);
        let spec: super::WrapSpec = serde_json::from_value(list[0].clone()).unwrap();
        assert_eq!(spec.mask0.as_deref(), Some("1111222233334444"));
        assert_eq!(spec.palette[0], [255, 0, 0]);
        assert_eq!(spec.palette[1], [0, 0, 255]);

        // Composite a 16x16 mask0 where top-left is R=0 (transparent), top-right is R=128 B=8 (slot 0 red),
        // bottom-left is R=128 B=24 (slot 1 blue).
        let mut mask0 = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 8, 255]));
        mask0.put_pixel(10, 2, image::Rgba([128, 0, 8, 255]));
        mask0.put_pixel(2, 10, image::Rgba([128, 0, 24, 255]));
        let comp = super::composite_wrap_rgba(&spec, None, Some(&mask0), None).unwrap();
        assert_eq!(comp.get_pixel(2, 2).0, [0, 0, 0, 0]);
        assert_eq!(comp.get_pixel(10, 2).0, [255, 0, 0, 255]);
        assert_eq!(comp.get_pixel(2, 10).0, [0, 0, 255, 255]);

        // Direct diffuse-only fast path preserves RGB and sets full alpha.
        let mut diff_spec = spec.clone();
        diff_spec.diffuse = Some("9999aaaabbbbcccc".into());
        diff_spec.mask0 = None;
        let diff = image::RgbaImage::from_pixel(16, 16, image::Rgba([42, 99, 180, 255]));
        let comp_d = super::composite_wrap_rgba(&diff_spec, Some(&diff), None, None).unwrap();
        assert_eq!(comp_d.get_pixel(4, 4).0, [42, 99, 180, 255]);
    }

    #[test]
    fn multitone_mask1_base_mask_gradient_and_dummy_filtering() {
        use serde_json::json;
        use std::collections::HashMap;
        let fnm = crate::meta7a::field_name;
        let part_multi = 0x1010_0001u32;
        let part_dummy = 0x1010_0002u32;
        let wrap_multi = 0x2020_0001u32;
        let wrap_dummy = 0x2020_0002u32;
        let data_multi = 0x3030_0001u32;
        let data_dummy = 0x3030_0002u32;
        let col_white = 0x4040_0001u32;
        let col_blue = 0x4040_0002u32;
        let col_red = 0x4040_0003u32;
        let col_dark = 0x4040_0004u32;

        let mut lib = super::Records::default();
        lib.colours.insert(col_white, 0xffff_ffff);
        lib.colours.insert(col_blue, 0xffff_0000);
        lib.colours.insert(col_red, 0xff00_00ff);
        lib.colours.insert(col_dark, 0xff01_0101);

        let mut pack = super::Records::default();
        pack.parts.insert(part_multi, vec![wrap_multi]);
        pack.parts.insert(part_dummy, vec![wrap_dummy]);
        for (wh, dh) in [(wrap_multi, data_multi), (wrap_dummy, data_dummy)] {
            pack.wrap_entries.insert(
                wh,
                json!({
                    fnm(crate::meta7a::joaat("name")): wh,
                    fnm(super::WRAP_DATA): dh,
                    fnm(super::STICKER_LAYER): 1u32,
                }),
            );
        }
        // Dense 32-slot record: slot 16 = white (non-base), slot 17 = base_mask + gradient
        // (G=0 white, G=128 dark, G=255 red), slot 18 = blue (non-base).
        let mut prim = vec![json!({"index": 0u32, "albedoPalette": 0u32}); 32];
        let mut mid = vec![json!({"index": 0u32, "albedoPalette": 0u32}); 32];
        let mut hi = vec![json!({"index": 0u32, "albedoPalette": 0u32}); 32];
        prim[16] = json!({"index": 0u32, "albedoPalette": col_white});
        prim[17] = json!({"index": 0u32, "albedoPalette": col_white});
        prim[18] = json!({"index": 0u32, "albedoPalette": col_blue});
        mid[17] = json!({"index": 0u32, "albedoPalette": col_dark});
        hi[17] = json!({"index": 0u32, "albedoPalette": col_red});
        pack.wrap_data.insert(
            data_multi,
            json!({
                fnm(crate::meta7a::joaat("name")): data_multi,
                "diffuseTexture": "0000000000000000",
                fnm(super::WRAP_MASK0): "dead000000000004",
                fnm(super::WRAP_MASK1): "1111222233335555",
                fnm(super::WRAP_BASE_MASK): (1u32 << 17),
                fnm(super::WRAP_ENABLE_GRADIENT): (1u32 << 17),
                "liveryMaterials": prim,
                fnm(super::WRAP_PALETTE_MID): mid,
                fnm(super::WRAP_PALETTE_HI): hi,
            }),
        );
        // Dummy-only base paint wrap whose only texture is a 4x4 placeholder.
        pack.wrap_data.insert(
            data_dummy,
            json!({
                fnm(crate::meta7a::joaat("name")): data_dummy,
                "diffuseTexture": "0000000000000000",
                fnm(super::WRAP_MASK0): "dead000000000004",
                fnm(super::WRAP_MASK1): "0000000000000000",
                "liveryMaterials": [{"index": 0u32, "albedoPalette": col_white}],
            }),
        );

        let (_, wraps) = super::collect_part_liveries(&[lib], &[pack], &HashMap::new(), |t| t != "dead000000000004");
        assert!(!wraps.contains_key(&part_dummy), "dummy 4x4-only base-paint wrap must be filtered out");
        let spec: super::WrapSpec = serde_json::from_value(wraps[&part_multi][0].clone()).unwrap();
        assert_eq!(spec.mask0, None, "4x4 dummy mask0 stripped");
        assert_eq!(spec.mask1.as_deref(), Some("1111222233335555"));
        assert_eq!(spec.enable_gradient, 1u32 << 17);

        let mut m1 = image::RgbaImage::from_pixel(16, 16, image::Rgba([128, 128, 24, 255]));
        // (1,1): slot 16 (non-base) R=128, G=0 -> opaque white
        m1.put_pixel(1, 1, image::Rgba([128, 0, 8, 255]));
        // (2,1): slot 18 (non-base) R=128, G=0 -> opaque blue
        m1.put_pixel(2, 1, image::Rgba([128, 0, 40, 255]));
        // (3,1): slot 17 (base_mask) R=128, G=128 -> transparent base paint
        m1.put_pixel(3, 1, image::Rgba([128, 128, 24, 255]));
        // (4,1): slot 17 (base_mask + gradient) R=255, G=0 -> opaque primary white
        m1.put_pixel(4, 1, image::Rgba([255, 0, 24, 255]));
        // (5,1): slot 17 (base_mask + gradient) R=255, G=128 -> opaque mid dark
        m1.put_pixel(5, 1, image::Rgba([255, 128, 24, 255]));
        // (6,1): slot 17 (base_mask + gradient) R=255, G=255 -> opaque hi red
        m1.put_pixel(6, 1, image::Rgba([255, 255, 24, 255]));
        // (7,1): slot 19 (base_mask without gradient) R=255 -> stays transparent
        let mut spec_base_nograd = spec.clone();
        spec_base_nograd.base_mask |= 1u32 << 19;
        m1.put_pixel(7, 1, image::Rgba([255, 128, 56, 255]));

        let comp = super::composite_wrap_rgba(&spec_base_nograd, None, None, Some(&m1)).unwrap();
        assert_eq!(comp.get_pixel(1, 1).0, [255, 255, 255, 255]);
        assert_eq!(comp.get_pixel(2, 1).0, [0, 0, 255, 255]);
        assert_eq!(comp.get_pixel(3, 1).0, [0, 0, 0, 0]);
        assert_eq!(comp.get_pixel(4, 1).0, [255, 255, 255, 255]);
        assert_eq!(comp.get_pixel(5, 1).0[3], 255);
        assert!(comp.get_pixel(5, 1).0[0] < 40, "mid stop should be dark, got {:?}", comp.get_pixel(5, 1).0);
        assert_eq!(comp.get_pixel(6, 1).0, [255, 0, 0, 255]);
        assert_eq!(comp.get_pixel(7, 1).0, [0, 0, 0, 0]);
    }
}
